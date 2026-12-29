//! Wayland backend: xdg-shell + wl_shm, keyboard via xkbcommon. Port of
//! `wayland.c`; the configure/ack sequencing and buffer handling follow
//! foot's wayland.c and shm.c (Copyright (c) 2019 Daniel Eklöf, MIT).
//!
//! Protocol objects dispatch into `State`, which collects `BackendEvent`s.
//! Everything else is released by the compositor when the connection closes.
use super::{BackendEvent, CursorShape, Keyboard, SelectionTarget, TOKEN_BASE};
use crate::event_loop::{EPOLLIN, EventLoop, Timer};
use crate::render::ffi::{
    PIXMAN_A8R8G8B8, pixman_image_create_bits, pixman_image_t, pixman_image_unref,
};
use crate::render::{DamageRect, Target};
use astralia::input::KeyAction;
use astralia::{log_err, log_info, log_warn};
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use wayland_client::backend::ReadEventsGuard;
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer,
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, WlKeyboard},
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
    zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{Mode, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use xkbcommon::xkb;

const TOKEN_DISPLAY: u64 = TOKEN_BASE;
const TOKEN_REPEAT: u64 = TOKEN_BASE + 1;
const TOKEN_PASTE: u64 = TOKEN_BASE + 2;

const MAX_BUFFERS: usize = 3;
const MIME: &str = "text/plain;charset=utf-8";
/// Wheel notches per continuous-axis scroll unit, for compositors that only
/// send `wl_pointer.axis` (touchpads, pre-v5 wheels): an approximation.
const AXIS_LINE_UNITS: f64 = 10.0;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// A `wl_shm` buffer over its own memfd mapping.
struct ShmBuf {
    wl: WlBuffer,
    data: *mut u8,
    size: usize,
    width: i32,
    height: i32,
    pix: *mut pixman_image_t,
    busy: bool, // owned by the compositor
}

impl ShmBuf {
    fn new(
        shm: &WlShm,
        qh: &QueueHandle<State>,
        slot: usize,
        width: i32,
        height: i32,
    ) -> Option<ShmBuf> {
        let stride = width * 4;
        let size = stride as usize * height as usize;
        // SAFETY: plain syscalls; the fd is owned from here on, and the
        // mapping stays alive until drop
        unsafe {
            let fd = libc::memfd_create(
                c"astralia-wl-shm".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            );
            if fd < 0 {
                log_err!(
                    "wayland",
                    "memfd_create failed: {}",
                    std::io::Error::last_os_error()
                );
                return None;
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) < 0 {
                log_err!(
                    "wayland",
                    "ftruncate failed: {}",
                    std::io::Error::last_os_error()
                );
                return None;
            }
            let data = libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if data == libc::MAP_FAILED {
                log_err!(
                    "wayland",
                    "mmap failed: {}",
                    std::io::Error::last_os_error()
                );
                return None;
            }
            let pool: WlShmPool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
            let wl =
                pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, slot);
            pool.destroy();
            let pix = pixman_image_create_bits(PIXMAN_A8R8G8B8, width, height, data.cast(), stride);
            Some(ShmBuf {
                wl,
                data: data.cast(),
                size,
                width,
                height,
                pix,
                busy: false,
            })
        }
    }
}

impl Drop for ShmBuf {
    fn drop(&mut self) {
        // SAFETY: our own image and mapping; a busy buffer stays valid for the
        // compositor after wl_buffer.destroy, it just won't be released to us
        unsafe {
            if !self.pix.is_null() {
                pixman_image_unref(self.pix);
            }
            libc::munmap(self.data.cast(), self.size);
        }
        self.wl.destroy();
    }
}

/// What the compositor's events update.
struct State {
    out: Vec<BackendEvent>,

    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    wm_base: Option<XdgWmBase>,
    decoration_manager: Option<ZxdgDecorationManagerV1>,
    cursor_shape_manager: Option<WpCursorShapeManagerV1>,
    viewporter: Option<WpViewporter>,
    fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    data_device_manager: Option<WlDataDeviceManager>,
    primary_selection_manager: Option<ZwpPrimarySelectionDeviceManagerV1>,

    frame_cb: Option<WlCallback>,
    scale: f64,
    width: i32, // logical (surface) size
    height: i32,
    pending_width: i32,
    pending_height: i32,
    configured: bool,

    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    cursor_shape_device: Option<WpCursorShapeDeviceV1>,
    enter_serial: u32, // of the last wl_pointer.enter; cursor-shape needs it
    shape: CursorShape,
    last_serial: u32, // last key or button event; needed to claim a selection

    data_device: Option<WlDataDevice>,
    primary_device: Option<ZwpPrimarySelectionDeviceV1>,
    owned: [Vec<u8>; 2], // text offered per target, indexed by SelectionTarget
    clipboard_source: Option<WlDataSource>,
    primary_source: Option<ZwpPrimarySelectionSourceV1>,
    clipboard_offer: Option<WlDataOffer>,
    primary_offer: Option<ZwpPrimarySelectionOfferV1>,

    // Last pointer position: button/axis events carry none.
    ptr_x: i32,
    ptr_y: i32,
    // Axis accumulators, [0] vertical, [1] horizontal; reconciled per frame
    axis_v120: [i32; 2],
    axis_discrete: [i32; 2],
    axis_cont: [f64; 2],
    axis_remainder: [f64; 2],
    axis_touched: [bool; 2],

    xkb_ctx: xkb::Context,
    xkb: Option<Keyboard>, // from the compositor's keymap

    // Key repeat is client-side on Wayland
    repeat: Timer,
    repeat_rate: i32,
    repeat_delay: i32,
    repeat_key: u32, // xkb keycode; 0 when not repeating

    bufs: [Option<ShmBuf>; MAX_BUFFERS],
}

impl State {
    fn to_pixels(&self, logical: i32) -> i32 {
        (logical as f64 * self.scale).round() as i32
    }

    fn mods(&self) -> u8 {
        self.xkb.as_ref().map_or(0, Keyboard::mods)
    }

    fn emit_key(&mut self, code: u32, action: KeyAction) {
        if let Some(k) = &mut self.xkb {
            self.out.push(BackendEvent::Key(k.key(code, action)));
        }
    }

    fn repeat_stop(&mut self) {
        self.repeat_key = 0;
        self.repeat.set(0, 0);
    }

    fn apply_cursor_shape(&self) {
        if let Some(dev) = &self.cursor_shape_device {
            dev.set_shape(
                self.enter_serial,
                if self.shape == CursorShape::Pointer {
                    Shape::Pointer
                } else {
                    Shape::Text
                },
            );
        }
    }

    /// Without a pending frame callback nothing would wake the app to draw.
    fn frame_if_idle(&mut self) {
        if self.frame_cb.is_none() {
            self.out.push(BackendEvent::Frame);
        }
    }

    fn set_pointer(&mut self, x: f64, y: f64) {
        self.ptr_x = (x * self.scale).round() as i32;
        self.ptr_y = (y * self.scale).round() as i32;
    }

    fn setup_data_devices(&mut self, qh: &QueueHandle<State>) {
        let Some(seat) = &self.seat else { return };
        if let (Some(m), None) = (&self.data_device_manager, &self.data_device) {
            self.data_device = Some(m.get_data_device(seat, qh, ()));
        }
        if let (Some(m), None) = (&self.primary_selection_manager, &self.primary_device) {
            self.primary_device = Some(m.get_device(seat, qh, ()));
        }
    }
}

/// Writes all of `text` to a receiving client's fd.
fn send_text(text: &[u8], fd: OwnedFd) {
    let _ = std::fs::File::from(fd).write_all(text);
}

pub struct Wayland {
    conn: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    st: State,
    surface: WlSurface,
    toplevel: XdgToplevel,
    viewport: Option<WpViewport>, // with fractional scale, or neither
    _fractional_scale: Option<WpFractionalScaleV1>,
    _decoration: Option<ZxdgToplevelDecorationV1>,
    guard: Option<ReadEventsGuard>,
    acquired: Option<usize>,   // slot handed out by get_buffer()
    last: Option<usize>,       // slot of the last committed buffer
    paste_fd: Option<OwnedFd>, // one paste in flight
    paste_buf: Vec<u8>,
}

impl Wayland {
    pub fn connect(
        ev: &EventLoop,
        width: i32,
        height: i32,
        app_id: &str,
        title: &str,
        out: &mut Vec<BackendEvent>,
    ) -> Result<Wayland, String> {
        let conn = Connection::connect_to_env()
            .map_err(|e| format!("failed to connect to the Wayland compositor: {e}"))?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let repeat = Timer::new().map_err(|e| format!("failed to create the repeat timer: {e}"))?;
        let mut st = State {
            out: Vec::new(),
            compositor: None,
            shm: None,
            seat: None,
            wm_base: None,
            decoration_manager: None,
            cursor_shape_manager: None,
            viewporter: None,
            fractional_scale_manager: None,
            data_device_manager: None,
            primary_selection_manager: None,
            frame_cb: None,
            scale: 1.0,
            width,
            height,
            pending_width: 0,
            pending_height: 0,
            configured: false,
            keyboard: None,
            pointer: None,
            cursor_shape_device: None,
            enter_serial: 0,
            shape: CursorShape::Text,
            last_serial: 0,
            data_device: None,
            primary_device: None,
            owned: Default::default(),
            clipboard_source: None,
            primary_source: None,
            clipboard_offer: None,
            primary_offer: None,
            ptr_x: 0,
            ptr_y: 0,
            axis_v120: [0; 2],
            axis_discrete: [0; 2],
            axis_cont: [0.0; 2],
            axis_remainder: [0.0; 2],
            axis_touched: [false; 2],
            xkb_ctx: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            xkb: None,
            repeat,
            repeat_rate: 25,
            repeat_delay: 600,
            repeat_key: 0,
            bufs: Default::default(),
        };

        let rt = |q: &mut EventQueue<State>, st: &mut State| {
            q.roundtrip(st)
                .map_err(|e| format!("Wayland roundtrip failed: {e}"))
        };
        conn.display().get_registry(&qh, ());
        rt(&mut queue, &mut st)?; // globals
        let (Some(compositor), Some(wm_base), true) =
            (st.compositor.clone(), st.wm_base.clone(), st.shm.is_some())
        else {
            return Err("compositor lacks wl_compositor v4, wl_shm or xdg_wm_base".into());
        };
        if st.seat.is_none() {
            log_warn!("wayland", "no wl_seat v5+; keyboard input unavailable");
        }
        rt(&mut queue, &mut st)?; // seat capabilities, keymap
        st.setup_data_devices(&qh);

        let surface = compositor.create_surface(&qh, ());
        let (viewport, fractional_scale) = match (&st.viewporter, &st.fractional_scale_manager) {
            (Some(vp), Some(fs)) => (
                Some(vp.get_viewport(&surface, &qh, ())),
                Some(fs.get_fractional_scale(&surface, &qh, ())),
            ),
            _ => {
                log_warn!(
                    "wayland",
                    "no fractional-scale/viewporter; rendering at scale 1.0"
                );
                (None, None)
            }
        };
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(title.into());
        let decoration = st.decoration_manager.as_ref().map(|m| {
            let d = m.get_toplevel_decoration(&toplevel, &qh, ());
            d.set_mode(Mode::ServerSide);
            d
        });
        if decoration.is_none() {
            log_warn!(
                "wayland",
                "no xdg-decoration; window will have no decorations"
            );
        }
        // Initial commit without a buffer; the compositor answers with configure
        surface.commit();

        let reg = |fd, token| {
            ev.add(fd, EPOLLIN, token)
                .map_err(|e| format!("failed to watch the Wayland fds: {e}"))
        };
        reg(conn.as_fd().as_raw_fd(), TOKEN_DISPLAY)?;
        reg(st.repeat.fd(), TOKEN_REPEAT)?;

        out.append(&mut st.out);
        log_info!("wayland", "Wayland backend");
        Ok(Wayland {
            conn,
            queue,
            qh,
            st,
            surface,
            toplevel,
            viewport,
            _fractional_scale: fractional_scale,
            _decoration: decoration,
            guard: None,
            acquired: None,
            last: None,
            paste_fd: None,
            paste_buf: Vec::new(),
        })
    }

    fn dispatch_queue(&mut self, out: &mut Vec<BackendEvent>) -> bool {
        let ok = match self.queue.dispatch_pending(&mut self.st) {
            Ok(_) => true,
            Err(e) => {
                log_err!("wayland", "dispatch failed: {e}");
                false
            }
        };
        out.append(&mut self.st.out);
        ok
    }

    pub fn dispatch(&mut self, token: u64, events: i32, out: &mut Vec<BackendEvent>) -> bool {
        match token {
            TOKEN_DISPLAY => {
                if events & (libc::EPOLLHUP | libc::EPOLLERR) != 0 {
                    log_err!("wayland", "lost connection to the Wayland compositor");
                    return false;
                }
                if let Some(g) = self.guard.take() {
                    if let Err(e) = g.read() {
                        if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
                        {
                            log_err!("wayland", "lost connection to the Wayland compositor: {e}");
                            return false;
                        }
                    }
                }
                self.dispatch_queue(out)
            }
            TOKEN_REPEAT => {
                let count = self.st.repeat.ack();
                if self.st.repeat_key != 0 {
                    for _ in 0..count.min(64) {
                        self.st.emit_key(self.st.repeat_key, KeyAction::Repeat);
                    }
                }
                out.append(&mut self.st.out);
                true
            }
            TOKEN_PASTE => {
                self.paste_ready(out);
                true
            }
            _ => true,
        }
    }

    pub fn dispatch_pending(&mut self, out: &mut Vec<BackendEvent>) -> bool {
        self.dispatch_queue(out)
    }

    /// Flushes requests and arms the read guard for the coming poll.
    pub fn before_poll(&mut self) {
        if let Err(e) = self.conn.flush() {
            if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
            {
                log_err!("wayland", "failed to flush Wayland requests: {e}");
            }
        }
        if self.guard.is_none() {
            self.guard = self.queue.prepare_read();
        }
    }

    pub fn get_buffer(&mut self, width: i32, height: i32) -> Option<Target> {
        let st = &mut self.st;
        /* Attaching a buffer before the first configure is acked is a
         * protocol error; the configure wakes the app to draw. */
        if !st.configured {
            return None;
        }
        // Size change: drop every buffer
        for slot in st.bufs.iter_mut() {
            if slot
                .as_ref()
                .is_some_and(|b| b.width != width || b.height != height)
            {
                *slot = None;
            }
        }
        if self.last.is_some_and(|i| st.bufs[i].is_none()) {
            self.last = None;
        }
        let i = match st
            .bufs
            .iter()
            .position(|b| b.as_ref().is_some_and(|b| !b.busy))
        {
            Some(i) => i,
            None => {
                let i = st.bufs.iter().position(Option::is_none)?;
                st.bufs[i] = Some(ShmBuf::new(st.shm.as_ref()?, &self.qh, i, width, height)?);
                i
            }
        };
        let b = st.bufs[i].as_ref()?;
        if b.pix.is_null() {
            return None;
        }
        self.acquired = Some(i);
        let prev = self
            .last
            .and_then(|l| st.bufs[l].as_ref())
            .map_or(std::ptr::null(), |p| p.data.cast_const());
        Some(Target {
            pix: b.pix,
            width,
            height,
            stride: width * 4,
            data: b.data,
            prev,
        })
    }

    pub fn commit(&mut self, damage: &[DamageRect]) {
        let Some(i) = self.acquired.take() else {
            return;
        };
        let Some(b) = self.st.bufs[i].as_mut() else {
            return;
        };
        self.surface.attach(Some(&b.wl), 0, 0);
        if let Some(vp) = &self.viewport {
            vp.set_destination(self.st.width, self.st.height);
        }
        for d in damage {
            self.surface.damage_buffer(d.x, d.y, d.w, d.h);
        }
        if self.st.frame_cb.is_none() {
            self.st.frame_cb = Some(self.surface.frame(&self.qh, ()));
        }
        self.surface.commit();
        b.busy = true;
        self.last = Some(i);
    }

    pub fn set_title(&mut self, title: &str) {
        self.toplevel.set_title(title.into());
    }

    pub fn set_cursor_shape(&mut self, shape: CursorShape) {
        if self.st.shape != shape {
            self.st.shape = shape;
            self.st.apply_cursor_shape();
        }
    }

    pub fn set_selection(&mut self, target: SelectionTarget, text: &[u8]) {
        let st = &mut self.st;
        st.owned[target as usize] = text.to_vec();
        match target {
            SelectionTarget::Clipboard => {
                let (Some(dev), Some(m)) = (&st.data_device, &st.data_device_manager) else {
                    return;
                };
                let src = m.create_data_source(&self.qh, ());
                src.offer(MIME.into());
                dev.set_selection(Some(&src), st.last_serial);
                st.clipboard_source = Some(src);
            }
            SelectionTarget::Primary => {
                let (Some(dev), Some(m)) = (&st.primary_device, &st.primary_selection_manager)
                else {
                    return;
                };
                let src = m.create_source(&self.qh, ());
                src.offer(MIME.into());
                dev.set_selection(Some(&src), st.last_serial);
                st.primary_source = Some(src);
            }
        }
    }

    pub fn request_paste(&mut self, ev: &EventLoop, target: SelectionTarget) {
        if self.paste_fd.is_some() {
            return; // one paste in flight at a time
        }
        let mut fds = [0; 2];
        // SAFETY: fds receives two new descriptors, owned below
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } < 0 {
            log_err!(
                "wayland",
                "pipe2 failed: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let (rd, wr) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        match target {
            SelectionTarget::Clipboard => match &self.st.clipboard_offer {
                Some(o) => o.receive(MIME.into(), wr.as_fd()),
                None => return, // nothing to paste; no Paste event follows
            },
            SelectionTarget::Primary => match &self.st.primary_offer {
                Some(o) => o.receive(MIME.into(), wr.as_fd()),
                None => return,
            },
        }
        drop(wr); // the request holds its own copy
        if ev.add(rd.as_raw_fd(), EPOLLIN, TOKEN_PASTE).is_ok() {
            self.paste_buf.clear();
            self.paste_fd = Some(rd);
        }
    }

    fn paste_ready(&mut self, out: &mut Vec<BackendEvent>) {
        let Some(fd) = &self.paste_fd else { return };
        let mut f =
            std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd.as_raw_fd()) });
        let mut buf = [0u8; 4096];
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.paste_buf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return, // more later
                Err(_) => break, // the transfer is over either way
            }
        }
        self.paste_fd = None; // closing also drops it from epoll
        if !self.paste_buf.is_empty() {
            out.push(BackendEvent::Paste(std::mem::take(&mut self.paste_buf)));
        }
    }
}

// ---- registry ----

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        st: &mut Self,
        reg: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" if version >= 4 => st.compositor = Some(reg.bind(name, 4, qh, ())),
            "wl_shm" => st.shm = Some(reg.bind(name, 1, qh, ())),
            // first seat only; v5 for release requests, v8 for axis_value120
            "wl_seat" if st.seat.is_none() && version >= 5 => {
                st.seat = Some(reg.bind(name, version.min(8), qh, ()))
            }
            "xdg_wm_base" => st.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "zxdg_decoration_manager_v1" => st.decoration_manager = Some(reg.bind(name, 1, qh, ())),
            "wp_cursor_shape_manager_v1" => {
                st.cursor_shape_manager = Some(reg.bind(name, 1, qh, ()))
            }
            "wp_viewporter" => st.viewporter = Some(reg.bind(name, 1, qh, ())),
            "wp_fractional_scale_manager_v1" => {
                st.fractional_scale_manager = Some(reg.bind(name, 1, qh, ()))
            }
            // v1 only: no drag-and-drop, so no v3 action negotiation
            "wl_data_device_manager" => st.data_device_manager = Some(reg.bind(name, 1, qh, ())),
            "zwp_primary_selection_device_manager_v1" => {
                st.primary_selection_manager = Some(reg.bind(name, 1, qh, ()))
            }
            _ => {}
        }
    }
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: WlDataDeviceManager);
delegate_noop!(State: ZwpPrimarySelectionDeviceManagerV1);
delegate_noop!(State: ZxdgDecorationManagerV1);
delegate_noop!(State: WpCursorShapeManagerV1);
delegate_noop!(State: WpCursorShapeDeviceV1);
delegate_noop!(State: WpViewporter);
delegate_noop!(State: WpViewport);
delegate_noop!(State: WpFractionalScaleManagerV1);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore ZxdgToplevelDecorationV1);
delegate_noop!(State: ignore WlDataOffer);
delegate_noop!(State: ignore ZwpPrimarySelectionOfferV1);

// ---- buffers and frames ----

impl Dispatch<WlBuffer, usize> for State {
    fn event(
        st: &mut Self,
        buf: &WlBuffer,
        event: wl_buffer::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            if let Some(b) = st.bufs[*slot].as_mut().filter(|b| &b.wl == buf) {
                b.busy = false;
            }
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        st: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            st.frame_cb = None;
            st.out.push(BackendEvent::Frame);
        }
    }
}

// ---- xdg-shell ----

impl Dispatch<XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(
        st: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                st.pending_width = width;
                st.pending_height = height;
            }
            xdg_toplevel::Event::Close => st.out.push(BackendEvent::Close),
            _ => {}
        }
    }
}

/// `xdg_surface.configure` ends a configure sequence: ack it, then the next
/// commit carries a buffer of the new size.
impl Dispatch<XdgSurface, ()> for State {
    fn event(
        st: &mut Self,
        xs: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        xs.ack_configure(serial);
        let width = if st.pending_width > 0 {
            st.pending_width
        } else {
            st.width
        };
        let height = if st.pending_height > 0 {
            st.pending_height
        } else {
            st.height
        };
        if !st.configured || width != st.width || height != st.height {
            st.configured = true;
            st.width = width;
            st.height = height;
            let (w, h) = (st.to_pixels(width), st.to_pixels(height));
            st.out.push(BackendEvent::Configure {
                width: w,
                height: h,
            });
        }
        st.frame_if_idle();
    }
}

/// The scale is in 120ths. A change after the first configure re-sends the
/// buffer size, since the logical size stays the same.
impl Dispatch<WpFractionalScaleV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
            return;
        };
        let scale = scale as f64 / 120.0;
        if scale == st.scale {
            return;
        }
        st.scale = scale;
        st.out.push(BackendEvent::Scale(scale));
        if st.configured {
            let (w, h) = (st.to_pixels(st.width), st.to_pixels(st.height));
            st.out.push(BackendEvent::Configure {
                width: w,
                height: h,
            });
            st.frame_if_idle();
        }
    }
}

// ---- seat, keyboard, pointer ----

impl Dispatch<WlSeat, ()> for State {
    fn event(
        st: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        let has_kbd = caps.contains(wl_seat::Capability::Keyboard);
        if has_kbd && st.keyboard.is_none() {
            st.keyboard = Some(seat.get_keyboard(qh, ()));
        } else if !has_kbd {
            if let Some(k) = st.keyboard.take() {
                st.repeat_stop();
                k.release();
            }
        }
        let has_ptr = caps.contains(wl_seat::Capability::Pointer);
        if has_ptr && st.pointer.is_none() {
            let p = seat.get_pointer(qh, ());
            st.cursor_shape_device = st
                .cursor_shape_manager
                .as_ref()
                .map(|m| m.get_pointer(&p, qh, ()));
            st.pointer = Some(p);
        } else if !has_ptr {
            if let Some(d) = st.cursor_shape_device.take() {
                d.destroy();
            }
            if let Some(p) = st.pointer.take() {
                p.release();
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        st: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                // SAFETY: the compositor's keymap fd, mapped privately by xkbcommon
                let km = unsafe {
                    xkb::Keymap::new_from_fd(
                        &st.xkb_ctx,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                };
                match km {
                    Ok(Some(km)) => {
                        let state = xkb::State::new(&km);
                        st.xkb = Some(Keyboard::new(km, state));
                    }
                    _ => log_err!("wayland", "failed to compile keymap"),
                }
            }
            wl_keyboard::Event::Enter { .. } => st.out.push(BackendEvent::Focus(true)),
            wl_keyboard::Event::Leave { .. } => {
                st.repeat_stop();
                if let Some(k) = &mut st.xkb {
                    k.forget_keys();
                }
                st.out.push(BackendEvent::Focus(false));
            }
            wl_keyboard::Event::Key {
                serial, key, state, ..
            } => {
                st.last_serial = serial;
                if st.xkb.is_none() {
                    return;
                }
                let code = key + 8;
                if state == WEnum::Value(wl_keyboard::KeyState::Released) {
                    if code == st.repeat_key {
                        st.repeat_stop();
                    }
                    st.emit_key(code, KeyAction::Release);
                    return;
                }
                st.emit_key(code, KeyAction::Press);
                let repeats = st
                    .xkb
                    .as_ref()
                    .is_some_and(|k| k.keymap.key_repeats(xkb::Keycode::new(code)));
                if st.repeat_rate > 0 && repeats {
                    st.repeat_key = code;
                    st.repeat.set(
                        st.repeat_delay.max(1) as u64 * 1_000_000,
                        1_000_000_000 / st.repeat_rate as u64,
                    );
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(k) = &mut st.xkb {
                    k.update_mask([mods_depressed, mods_latched, mods_locked], [0, 0, group]);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                st.repeat_rate = rate;
                st.repeat_delay = delay;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        st: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let axis_idx = |a: WEnum<wl_pointer::Axis>| match a {
            WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(0),
            WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(1),
            _ => None,
        };
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                st.set_pointer(surface_x, surface_y);
                st.enter_serial = serial;
                st.apply_cursor_shape();
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                st.set_pointer(surface_x, surface_y);
                let (x, y, mods) = (st.ptr_x, st.ptr_y, st.mods());
                st.out.push(BackendEvent::Motion { x, y, mods });
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state,
                ..
            } => {
                st.last_serial = serial;
                let button = match button {
                    BTN_LEFT => 1,
                    BTN_MIDDLE => 2,
                    BTN_RIGHT => 3,
                    _ => return, // side/extra buttons: out of scope
                };
                let pressed = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
                let (x, y, mods) = (st.ptr_x, st.ptr_y, st.mods());
                st.out.push(BackendEvent::Button {
                    button,
                    pressed,
                    x,
                    y,
                    mods,
                });
            }
            // axis/axis_discrete/axis_value120 accumulate; frame reconciles
            // them once it's known which of the three the compositor sends
            wl_pointer::Event::Axis { axis, value, .. } => {
                if let Some(a) = axis_idx(axis) {
                    st.axis_cont[a] += value;
                    st.axis_touched[a] = true;
                }
            }
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                if let Some(a) = axis_idx(axis) {
                    st.axis_discrete[a] += discrete;
                    st.axis_touched[a] = true;
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                if let Some(a) = axis_idx(axis) {
                    st.axis_v120[a] += value120;
                    st.axis_touched[a] = true;
                }
            }
            wl_pointer::Event::AxisStop { axis, .. } => {
                if let Some(a) = axis_idx(axis) {
                    st.axis_remainder[a] = 0.0; // no stale remainder into the next scroll
                }
            }
            wl_pointer::Event::Frame => {
                let mut steps = [0; 2]; // [0] vertical (+down), [1] horizontal (+right)
                for a in 0..2 {
                    if !st.axis_touched[a] {
                        continue;
                    }
                    if st.axis_v120[a] != 0 {
                        steps[a] = st.axis_v120[a] / 120;
                    } else if st.axis_discrete[a] != 0 {
                        steps[a] = st.axis_discrete[a];
                    } else {
                        let accum = st.axis_remainder[a] + st.axis_cont[a];
                        steps[a] = (accum / AXIS_LINE_UNITS).trunc() as i32;
                        st.axis_remainder[a] = accum - steps[a] as f64 * AXIS_LINE_UNITS;
                    }
                    st.axis_v120[a] = 0;
                    st.axis_discrete[a] = 0;
                    st.axis_cont[a] = 0.0;
                    st.axis_touched[a] = false;
                }
                if steps != [0, 0] {
                    let (x, y, mods) = (st.ptr_x, st.ptr_y, st.mods());
                    st.out.push(BackendEvent::Scroll {
                        steps_x: steps[1],
                        steps_y: steps[0],
                        x,
                        y,
                        mods,
                    });
                }
            }
            _ => {}
        }
    }
}

// ---- clipboard ----

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        st: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id } = event {
            if let Some(old) = std::mem::replace(&mut st.clipboard_offer, id) {
                old.destroy();
            }
        }
    }

    event_created_child!(State, WlDataDevice, [wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())]);
}

impl Dispatch<ZwpPrimarySelectionDeviceV1, ()> for State {
    fn event(
        st: &mut Self,
        _: &ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_device_v1::Event::Selection { id } = event {
            if let Some(old) = std::mem::replace(&mut st.primary_offer, id) {
                old.destroy();
            }
        }
    }

    event_created_child!(State, ZwpPrimarySelectionDeviceV1, [zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ())]);
}

impl Dispatch<WlDataSource, ()> for State {
    fn event(
        st: &mut Self,
        src: &WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => {
                send_text(&st.owned[SelectionTarget::Clipboard as usize], fd)
            }
            wl_data_source::Event::Cancelled => {
                if st.clipboard_source.as_ref() == Some(src) {
                    st.clipboard_source = None;
                    st.owned[SelectionTarget::Clipboard as usize] = Vec::new();
                }
                src.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpPrimarySelectionSourceV1, ()> for State {
    fn event(
        st: &mut Self,
        src: &ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { fd, .. } => {
                send_text(&st.owned[SelectionTarget::Primary as usize], fd)
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
                // Our own re-claim cancels the old source too: only the
                // current one being cancelled means another client took it
                if st.primary_source.as_ref() == Some(src) {
                    st.primary_source = None;
                    st.owned[SelectionTarget::Primary as usize] = Vec::new();
                    st.out
                        .push(BackendEvent::SelectionLost(SelectionTarget::Primary));
                }
                src.destroy();
            }
            _ => {}
        }
    }
}
