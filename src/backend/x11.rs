//! X11 backend: xcb (through x11rb's `XCBConnection`) + MIT-SHM, keyboard
//! via xkbcommon-x11. Port of `x11.c`.
use super::{BackendEvent, CursorShape, SelectionTarget, TOKEN_BASE};
use crate::event_loop::{EPOLLIN, EventLoop, Timer};
use crate::render::ffi::{
    PIXMAN_A8R8G8B8, PIXMAN_X8R8G8B8, pixman_image_create_bits, pixman_image_t, pixman_image_unref,
};
use crate::render::{DamageRect, Target};
use astralia::input::KeyAction;
use astralia::{log_err, log_info, log_warn};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ColormapAlloc, ConnectionExt as _, CreateGCAux,
    CreateWindowAux, EventMask, Gravity, ImageFormat, NotifyMode, PropMode, Property,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, VisualClass, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::xcb_ffi::XCBConnection;
use xkbcommon::xkb as xkbc;

const TOKEN_DISPLAY: u64 = TOKEN_BASE;
const TOKEN_FRAME: u64 = TOKEN_BASE + 1;
const FRAME_NS: u64 = 1_000_000_000 / 60;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        _NET_WM_NAME,
        UTF8_STRING,
        _NET_WM_PID,
        CLIPBOARD,
        TARGETS,
        INCR,
    }
}

/// A frame buffer over a memfd mapping, attached as an MIT-SHM segment when
/// the server supports it.
struct XBuf {
    data: *mut u8,
    size: usize,
    width: i32,
    height: i32,
    pix: *mut pixman_image_t,
    seg: Option<u32>,
    busy: bool, // a put_image with completion notify is in flight
}

/// The one outgoing INCR transfer.
struct IncrSend {
    requestor: Window,
    property: u32,
    target: u32,
    sel: SelectionTarget,
    sent: usize,
}

/// The one paste in flight.
struct PasteRecv {
    target: SelectionTarget,
    incr: bool,
    data: Vec<u8>,
}

pub struct X11 {
    conn: XCBConnection,
    win: Window,
    gc: u32,
    depth: u8,
    argb: bool, // 32-bit visual: translucency possible
    max_request_bytes: usize,
    atoms: Atoms,
    cursors: [u32; 2], // indexed by CursorShape; 0 if unavailable

    owned: [Option<Vec<u8>>; 2], // indexed by SelectionTarget
    incr_send: Option<IncrSend>,
    paste: Option<PasteRecv>,

    have_shm: bool,
    /// Looked ahead while collapsing an autorepeat release/press pair.
    pending_event: Option<Event>,

    keymap: xkbc::Keymap,
    xkb_state: xkbc::State,
    kbd_device: i32,

    width: i32,
    height: i32,
    bufs: [Option<XBuf>; 2],
    last: Option<usize>,     // last committed buffer
    acquired: Option<usize>, // handed out by get_buffer()
    frame: Timer,            // 60 Hz throttle in place of frame callbacks
}

fn err(what: &str) -> impl FnOnce(x11rb::errors::ReplyError) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// Xft.dpi / 96 from the resource database; 1.0 when unset or absurd.
fn xft_scale(db: &x11rb::resource_manager::Database) -> f64 {
    db.get_string("Xft.dpi", "")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|dpi| (48.0..=768.0).contains(dpi))
        .map_or(1.0, |dpi| dpi / 96.0)
}

impl X11 {
    pub fn connect(
        ev: &EventLoop,
        width: i32,
        height: i32,
        app_id: &str,
        title: &str,
        out: &mut Vec<BackendEvent>,
    ) -> Result<X11, String> {
        let (conn, screen_num) = XCBConnection::connect(None)
            .map_err(|e| format!("failed to connect to the X server: {e}"))?;
        let screen = conn.setup().roots[screen_num].clone();

        // The window is sized in pixels, so a HiDPI setup starts proportionally larger
        let db = x11rb::resource_manager::new_from_default(&conn)
            .map_err(err("failed to read X resources"))?;
        let scale = xft_scale(&db);
        let width = (width as f64 * scale).round() as i32;
        let height = (height as f64 * scale).round() as i32;

        // A 32-bit TrueColor visual, for translucency (needs a compositor)
        let argb_visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| &d.visuals)
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .map(|v| v.visual_id);
        let gen_id = || {
            conn.generate_id()
                .map_err(|e| format!("X id allocation failed: {e}"))
        };
        let (depth, visual, colormap) = match argb_visual {
            Some(v) => {
                let cm = gen_id()?;
                let _ = conn.create_colormap(ColormapAlloc::NONE, cm, screen.root, v);
                (32, v, Some(cm))
            }
            None if matches!(screen.root_depth, 24 | 32) => {
                (screen.root_depth, screen.root_visual, None)
            }
            None => return Err(format!("unsupported root depth {}", screen.root_depth)),
        };

        let have_shm = conn
            .extension_information(x11rb::protocol::shm::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .is_some()
            && conn
                .shm_query_version()
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 2));
        if !have_shm {
            log_warn!("x11", "MIT-SHM 1.2 unavailable; drawing will be slower");
        }

        // Keyboard
        let (mut maj, mut min, mut base_ev, mut base_err) = (0, 0, 0, 0);
        if !xkbc::x11::setup_xkb_extension(
            &conn,
            xkbc::x11::MIN_MAJOR_XKB_VERSION,
            xkbc::x11::MIN_MINOR_XKB_VERSION,
            xkbc::x11::SetupXkbExtensionFlags::NoFlags,
            &mut maj,
            &mut min,
            &mut base_ev,
            &mut base_err,
        ) {
            return Err("XKB extension not available".into());
        }
        let kbd_device = xkbc::x11::get_core_keyboard_device_id(&conn);
        if kbd_device < 0 {
            return Err("no core keyboard device".into());
        }
        let ctx = xkbc::Context::new(xkbc::CONTEXT_NO_FLAGS);
        let (keymap, xkb_state) =
            load_keymap(&ctx, &conn, kbd_device).ok_or("failed to load keymap")?;
        // Follow keymap and modifier-state changes (from xkbcommon's examples)
        let nkn = xkb::NKNDetail::KEYCODES;
        let state_parts = xkb::StatePart::MODIFIER_BASE
            | xkb::StatePart::MODIFIER_LATCH
            | xkb::StatePart::MODIFIER_LOCK
            | xkb::StatePart::GROUP_BASE
            | xkb::StatePart::GROUP_LATCH
            | xkb::StatePart::GROUP_LOCK;
        let details = xkb::SelectEventsAux::new()
            .new_keyboard_notify(xkb::SelectEventsAuxNewKeyboardNotify {
                affect_new_keyboard: nkn,
                new_keyboard_details: nkn,
            })
            .state_notify(xkb::SelectEventsAuxStateNotify {
                affect_state: state_parts,
                state_details: state_parts,
            });
        // MapNotify has no detail switch: select it with all map parts
        let _ = conn.xkb_select_events(
            kbd_device as u16,
            xkb::EventType::from(0u16),
            xkb::EventType::MAP_NOTIFY,
            xkb::MapPart::from(0u16),
            xkb::MapPart::from(0u16),
            &details,
        );

        let atoms = Atoms::new(&conn)
            .map_err(|e| e.to_string())
            .and_then(|c| c.reply().map_err(|e| e.to_string()))
            .map_err(|e| format!("failed to intern atoms: {e}"))?;

        let win = gen_id()?;
        let events = EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::FOCUS_CHANGE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::PROPERTY_CHANGE;
        // Border pixel and colormap are required when the visual differs from the parent's
        let mut aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .bit_gravity(Gravity::NORTH_WEST)
            .event_mask(events);
        if let Some(cm) = colormap {
            aux = aux.colormap(cm);
        }
        let _ = conn.create_window(
            depth,
            win,
            screen.root,
            0,
            0,
            width as u16,
            height as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        );
        let gc = gen_id()?;
        let _ = conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0));

        let wm_class: Vec<u8> = [app_id.as_bytes(), b"\0", app_id.as_bytes(), b"\0"].concat();
        let _ = conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            &wm_class,
        );
        let _ = conn.change_property32(
            PropMode::REPLACE,
            win,
            atoms.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[atoms.WM_DELETE_WINDOW],
        );
        let _ = conn.change_property32(
            PropMode::REPLACE,
            win,
            atoms._NET_WM_PID,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        );

        let mut cursors = [0; 2];
        if let Ok(h) = x11rb::cursor::Handle::new(&conn, screen_num, &db)
            .map_err(|e| e.to_string())
            .and_then(|c| c.reply().map_err(|e| e.to_string()))
        {
            let load = |name| h.load_cursor(&conn, name).unwrap_or(0);
            cursors[CursorShape::Text as usize] = load("xterm");
            cursors[CursorShape::Pointer as usize] = match load("pointer") {
                0 => load("hand2"),
                c => c,
            };
            if cursors[0] != 0 {
                let _ = conn.change_window_attributes(
                    win,
                    &ChangeWindowAttributesAux::new().cursor(cursors[0]),
                );
            }
        }

        let frame = Timer::new().map_err(|e| format!("failed to create the frame timer: {e}"))?;
        let mut x = X11 {
            max_request_bytes: conn.maximum_request_bytes(),
            conn,
            win,
            gc,
            depth,
            argb: argb_visual.is_some(),
            atoms,
            cursors,
            owned: Default::default(),
            incr_send: None,
            paste: None,
            have_shm,
            pending_event: None,
            keymap,
            xkb_state,
            kbd_device,
            width,
            height,
            bufs: Default::default(),
            last: None,
            acquired: None,
            frame,
        };
        x.set_title(title);
        let _ = x.conn.map_window(win);
        let _ = x.conn.flush();

        let reg = |fd, token| {
            ev.add(fd, EPOLLIN, token)
                .map_err(|e| format!("failed to watch the X11 fds: {e}"))
        };
        reg(x.conn.as_raw_fd(), TOKEN_DISPLAY)?;
        reg(x.frame.fd(), TOKEN_FRAME)?;

        log_info!(
            "x11",
            "X11 backend (MIT-SHM {}, scale {scale:.2})",
            if have_shm { "enabled" } else { "disabled" }
        );
        if scale != 1.0 {
            out.push(BackendEvent::Scale(scale));
        }
        Ok(x)
    }

    fn mods(&self) -> u8 {
        super::xkb_mods(&self.xkb_state)
    }

    fn emit_key(&self, code: u32, action: KeyAction, out: &mut Vec<BackendEvent>) {
        out.push(BackendEvent::Key(super::xkb_key(
            &self.xkb_state,
            &self.keymap,
            code,
            action,
        )));
    }

    fn sel_atom(&self, t: SelectionTarget) -> u32 {
        match t {
            SelectionTarget::Primary => AtomEnum::PRIMARY.into(),
            SelectionTarget::Clipboard => self.atoms.CLIPBOARD,
        }
    }

    fn sel_target(&self, atom: u32) -> SelectionTarget {
        if atom == self.atoms.CLIPBOARD {
            SelectionTarget::Clipboard
        } else {
            SelectionTarget::Primary
        }
    }

    /// Largest property chunk that fits one request.
    fn chunk(&self) -> usize {
        if self.max_request_bytes > 64 {
            self.max_request_bytes - 64
        } else {
            4096
        }
    }

    // ---- buffers ----

    fn alloc_buf(&mut self, width: i32, height: i32) -> Option<XBuf> {
        let stride = width * 4;
        let size = stride as usize * height as usize;
        // SAFETY: plain syscalls; the mapping lives until free_buf()
        let (fd, data) = unsafe {
            let fd = libc::memfd_create(c"astralia-x11-shm".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                log_err!(
                    "x11",
                    "memfd_create failed: {}",
                    std::io::Error::last_os_error()
                );
                return None;
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) < 0 {
                log_err!(
                    "x11",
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
                log_err!("x11", "mmap failed: {}", std::io::Error::last_os_error());
                return None;
            }
            (fd, data.cast::<u8>())
        };
        let mut seg = None;
        if self.have_shm {
            match self.conn.generate_id() {
                Ok(id) if self.conn.shm_attach_fd(id, fd, true).is_ok() => seg = Some(id),
                _ => {
                    log_warn!(
                        "x11",
                        "failed to attach shared memory; falling back to put_image"
                    );
                    self.have_shm = false;
                }
            }
        }
        let format = if self.argb {
            PIXMAN_A8R8G8B8
        } else {
            PIXMAN_X8R8G8B8
        };
        // SAFETY: data holds stride * height bytes and outlives the image
        let pix = unsafe { pixman_image_create_bits(format, width, height, data.cast(), stride) };
        Some(XBuf {
            data,
            size,
            width,
            height,
            pix,
            seg,
            busy: false,
        })
    }

    fn free_buf(&mut self, i: usize) {
        let Some(b) = self.bufs[i].take() else { return };
        if let Some(seg) = b.seg {
            let _ = self.conn.shm_detach(seg);
        }
        // SAFETY: our own image and mapping
        unsafe {
            if !b.pix.is_null() {
                pixman_image_unref(b.pix);
            }
            libc::munmap(b.data.cast(), b.size);
        }
        if self.last == Some(i) {
            self.last = None;
        }
    }

    fn put_box(&mut self, i: usize, d: DamageRect, notify: bool) {
        let Some(b) = self.bufs[i].as_mut() else {
            return;
        };
        let (x, y) = (d.x.max(0), d.y.max(0));
        let w = (d.x + d.w).min(b.width) - x;
        let h = (d.y + d.h).min(b.height) - y;
        if w <= 0 || h <= 0 {
            return;
        }
        let fmt = ImageFormat::Z_PIXMAP.into();
        if let Some(seg) = b.seg {
            let (bw, bh) = (b.width as u16, b.height as u16);
            let _ = self.conn.shm_put_image(
                self.win, self.gc, bw, bh, x as u16, y as u16, w as u16, h as u16, x as i16,
                y as i16, self.depth, fmt, notify, seg, 0,
            );
            b.busy |= notify;
            return;
        }
        // No MIT-SHM: full-width stripes, split to fit the request limit
        let stride = b.width as usize * 4;
        let rows_per_req = ((self.max_request_bytes.saturating_sub(64)) / stride).max(1) as i32;
        // SAFETY: the buffer holds height * stride bytes
        let pixels = unsafe { std::slice::from_raw_parts(b.data, b.size) };
        let mut row = y;
        while row < y + h {
            let n = rows_per_req.min(y + h - row);
            let bytes = &pixels[row as usize * stride..(row + n) as usize * stride];
            let _ = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.win,
                self.gc,
                b.width as u16,
                n as u16,
                0,
                row as i16,
                0,
                self.depth,
                bytes,
            );
            row += n;
        }
    }

    pub fn get_buffer(&mut self, width: i32, height: i32) -> Option<Target> {
        if self.bufs[0]
            .as_ref()
            .is_none_or(|b| b.width != width || b.height != height)
        {
            for i in 0..2 {
                self.free_buf(i);
                self.bufs[i] = Some(self.alloc_buf(width, height)?);
            }
        }
        let i = self
            .bufs
            .iter()
            .position(|b| b.as_ref().is_some_and(|b| !b.busy && !b.pix.is_null()))?;
        let b = self.bufs[i].as_ref()?;
        self.acquired = Some(i);
        let prev = self
            .last
            .and_then(|l| self.bufs[l].as_ref())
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
        for (k, d) in damage.iter().enumerate() {
            self.put_box(i, *d, k + 1 == damage.len());
        }
        self.last = Some(i);
        self.frame.set(FRAME_NS, 0);
    }

    // ---- clipboard ----

    pub fn set_title(&mut self, title: &str) {
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            self.win,
            self.atoms._NET_WM_NAME,
            self.atoms.UTF8_STRING,
            title.as_bytes(),
        );
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            self.win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        );
    }

    pub fn set_cursor_shape(&mut self, shape: CursorShape) {
        let c = self.cursors[shape as usize];
        if c != 0 {
            let _ = self
                .conn
                .change_window_attributes(self.win, &ChangeWindowAttributesAux::new().cursor(c));
        }
    }

    pub fn set_selection(&mut self, target: SelectionTarget, text: &[u8]) {
        self.owned[target as usize] = Some(text.to_vec());
        let _ = self
            .conn
            .set_selection_owner(self.win, self.sel_atom(target), x11rb::CURRENT_TIME);
    }

    pub fn request_paste(&mut self, _ev: &EventLoop, target: SelectionTarget) {
        if self.paste.is_some() {
            return; // one paste in flight at a time
        }
        self.paste = Some(PasteRecv {
            target,
            incr: false,
            data: Vec::new(),
        });
        let sel = self.sel_atom(target);
        let _ = self.conn.convert_selection(
            self.win,
            sel,
            self.atoms.UTF8_STRING,
            sel,
            x11rb::CURRENT_TIME,
        );
    }

    fn notify(&self, requestor: Window, selection: u32, target: u32, property: u32, time: u32) {
        let ev = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time,
            requestor,
            selection,
            target,
            property,
        };
        let _ = self
            .conn
            .send_event(false, requestor, EventMask::NO_EVENT, ev);
    }

    fn selection_request(&mut self, e: x11rb::protocol::xproto::SelectionRequestEvent) {
        let none: u32 = AtomEnum::NONE.into();
        let string: u32 = AtomEnum::STRING.into();
        let property = if e.property != none {
            e.property
        } else {
            e.target
        };
        let reply = |s: &Self, prop| s.notify(e.requestor, e.selection, e.target, prop, e.time);

        if e.target == self.atoms.TARGETS {
            let targets = [self.atoms.TARGETS, self.atoms.UTF8_STRING, string];
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                e.requestor,
                property,
                AtomEnum::ATOM,
                &targets,
            );
            return reply(self, property);
        }
        let sel = self.sel_target(e.selection);
        let Some(text) = self.owned[sel as usize]
            .as_deref()
            .filter(|_| e.target == self.atoms.UTF8_STRING || e.target == string)
        else {
            return reply(self, none);
        };
        if text.len() <= self.chunk() {
            let _ = self.conn.change_property8(
                PropMode::REPLACE,
                e.requestor,
                property,
                e.target,
                text,
            );
            return reply(self, property);
        }
        if self.incr_send.is_some() {
            return reply(self, none);
        }
        let len = text.len() as u32;
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            e.requestor,
            property,
            self.atoms.INCR,
            &[len],
        );
        // The requestor deletes the property to ask for each chunk
        let _ = self.conn.change_window_attributes(
            e.requestor,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        );
        self.incr_send = Some(IncrSend {
            requestor: e.requestor,
            property,
            target: e.target,
            sel,
            sent: 0,
        });
        reply(self, property);
    }

    fn incr_send_chunk(&mut self) {
        let Some(s) = self.incr_send.as_mut() else {
            return;
        };
        let text = self.owned[s.sel as usize].as_deref().unwrap_or(&[]);
        let start = s.sent.min(text.len());
        let n = (text.len() - start).min(if self.max_request_bytes > 64 {
            self.max_request_bytes - 64
        } else {
            4096
        });
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            s.requestor,
            s.property,
            s.target,
            &text[start..start + n],
        );
        s.sent += n;
        if n == 0 {
            self.incr_send = None;
        }
    }

    /// Reads and deletes a property on our window.
    fn take_property(&self, atom: u32) -> Option<x11rb::protocol::xproto::GetPropertyReply> {
        let r = self
            .conn
            .get_property(false, self.win, atom, AtomEnum::ANY, 0, u32::MAX / 4)
            .ok()?
            .reply()
            .ok()?;
        let _ = self.conn.delete_property(self.win, atom);
        Some(r)
    }

    fn paste_deliver(&mut self, out: &mut Vec<BackendEvent>) {
        if let Some(p) = self.paste.take().filter(|p| !p.data.is_empty()) {
            out.push(BackendEvent::Paste(p.data));
        }
    }

    fn selection_notify(&mut self, e: SelectionNotifyEvent, out: &mut Vec<BackendEvent>) {
        if self.paste.is_none() || e.requestor != self.win {
            return;
        }
        if e.property == u32::from(AtomEnum::NONE) {
            return self.paste_deliver(out);
        }
        let Some(r) = self.take_property(e.property) else {
            return self.paste_deliver(out);
        };
        let Some(p) = self.paste.as_mut() else { return };
        if r.type_ == self.atoms.INCR {
            p.incr = true; // chunks follow as property changes
        } else {
            p.data = r.value;
            self.paste_deliver(out);
        }
    }

    fn property_notify(
        &mut self,
        e: x11rb::protocol::xproto::PropertyNotifyEvent,
        out: &mut Vec<BackendEvent>,
    ) {
        let incoming = self
            .paste
            .as_ref()
            .is_some_and(|p| p.incr && e.atom == self.sel_atom(p.target));
        if e.window == self.win && incoming && e.state == Property::NEW_VALUE {
            let Some(r) = self.take_property(e.atom) else {
                return;
            };
            if r.value.is_empty() {
                self.paste_deliver(out);
            } else if let Some(p) = self.paste.as_mut() {
                p.data.extend_from_slice(&r.value);
            }
            return;
        }
        if self
            .incr_send
            .as_ref()
            .is_some_and(|s| s.requestor == e.window && s.property == e.atom)
            && e.state == Property::DELETE
        {
            self.incr_send_chunk();
        }
    }

    // ---- events ----

    fn reload_keymap(&mut self) {
        let ctx = xkbc::Context::new(xkbc::CONTEXT_NO_FLAGS);
        match load_keymap(&ctx, &self.conn, self.kbd_device) {
            Some((km, st)) => (self.keymap, self.xkb_state) = (km, st),
            None => log_err!("x11", "failed to load keymap"),
        }
    }

    /// X11 without detectable autorepeat reports a held key as a release
    /// immediately followed by a press with the same timestamp; that pair
    /// becomes one Repeat.
    fn key_release(&mut self, code: u8, time: u32, out: &mut Vec<BackendEvent>) {
        let next = self.conn.poll_for_event().ok().flatten();
        if let Some(Event::KeyPress(p)) = &next {
            if p.detail == code && p.time == time {
                return self.emit_key(code.into(), KeyAction::Repeat, out);
            }
        }
        self.emit_key(code.into(), KeyAction::Release, out);
        self.pending_event = next;
    }

    /// False when the window was closed.
    fn handle(&mut self, ev: Event, out: &mut Vec<BackendEvent>) -> bool {
        match ev {
            Event::Error(e) => log_warn!(
                "x11",
                "X error {:?} (request {}.{})",
                e.error_kind,
                e.major_opcode,
                e.minor_opcode
            ),
            Event::ShmCompletion(e) => {
                for b in self
                    .bufs
                    .iter_mut()
                    .flatten()
                    .filter(|b| b.seg == Some(e.shmseg))
                {
                    b.busy = false;
                }
            }
            Event::XkbNewKeyboardNotify(e) if i32::from(e.device_id) == self.kbd_device => {
                if e.changed.contains(xkb::NKNDetail::KEYCODES) {
                    self.reload_keymap();
                }
            }
            Event::XkbMapNotify(e) if i32::from(e.device_id) == self.kbd_device => {
                self.reload_keymap()
            }
            Event::XkbStateNotify(e) if i32::from(e.device_id) == self.kbd_device => {
                self.xkb_state.update_mask(
                    u16::from(e.base_mods).into(),
                    u16::from(e.latched_mods).into(),
                    u16::from(e.locked_mods).into(),
                    e.base_group as u32,
                    e.latched_group as u32,
                    u8::from(e.locked_group).into(),
                );
            }
            Event::Expose(e) => {
                if let Some(i) = self.last {
                    self.put_box(
                        i,
                        DamageRect {
                            x: e.x.into(),
                            y: e.y.into(),
                            w: e.width.into(),
                            h: e.height.into(),
                        },
                        false,
                    );
                }
            }
            Event::ConfigureNotify(e) => {
                let (w, h) = (e.width as i32, e.height as i32);
                if (w, h) != (self.width, self.height) {
                    (self.width, self.height) = (w, h);
                    out.push(BackendEvent::Configure {
                        width: w,
                        height: h,
                    });
                }
            }
            Event::KeyPress(e) => self.emit_key(e.detail.into(), KeyAction::Press, out),
            Event::KeyRelease(e) => self.key_release(e.detail, e.time, out),
            // The wheel is buttons 4-7; only the press means anything
            Event::ButtonPress(e) => {
                let (x, y, mods) = (e.event_x.into(), e.event_y.into(), self.mods());
                let scroll = |steps_x, steps_y| BackendEvent::Scroll {
                    steps_x,
                    steps_y,
                    x,
                    y,
                    mods,
                };
                match e.detail {
                    1..=3 => out.push(BackendEvent::Button {
                        button: e.detail.into(),
                        pressed: true,
                        x,
                        y,
                        mods,
                    }),
                    4 => out.push(scroll(0, -1)),
                    5 => out.push(scroll(0, 1)),
                    6 => out.push(scroll(-1, 0)),
                    7 => out.push(scroll(1, 0)),
                    _ => {} // side/extra buttons: out of scope
                }
            }
            Event::ButtonRelease(e) if (1..=3).contains(&e.detail) => {
                out.push(BackendEvent::Button {
                    button: e.detail.into(),
                    pressed: false,
                    x: e.event_x.into(),
                    y: e.event_y.into(),
                    mods: self.mods(),
                });
            }
            Event::MotionNotify(e) => out.push(BackendEvent::Motion {
                x: e.event_x.into(),
                y: e.event_y.into(),
                mods: self.mods(),
            }),
            Event::FocusIn(e) | Event::FocusOut(e)
                if e.mode != NotifyMode::GRAB && e.mode != NotifyMode::UNGRAB =>
            {
                out.push(BackendEvent::Focus(
                    e.response_type & 0x7f == x11rb::protocol::xproto::FOCUS_IN_EVENT,
                ));
            }
            Event::ClientMessage(e)
                if e.type_ == self.atoms.WM_PROTOCOLS
                    && e.data.as_data32()[0] == self.atoms.WM_DELETE_WINDOW =>
            {
                out.push(BackendEvent::Close);
                return false;
            }
            Event::SelectionClear(e) => {
                let t = self.sel_target(e.selection);
                self.owned[t as usize] = None;
                if t == SelectionTarget::Primary {
                    out.push(BackendEvent::SelectionLost(SelectionTarget::Primary));
                }
            }
            Event::SelectionRequest(e) => self.selection_request(e),
            Event::SelectionNotify(e) => self.selection_notify(e, out),
            Event::PropertyNotify(e) => self.property_notify(e, out),
            _ => {}
        }
        true
    }

    fn drain(&mut self, out: &mut Vec<BackendEvent>) -> bool {
        let mut ok = true;
        loop {
            let ev = match self.pending_event.take() {
                Some(ev) => ev,
                None => match self.conn.poll_for_event() {
                    Ok(Some(ev)) => ev,
                    Ok(None) => break,
                    Err(e) => {
                        log_err!("x11", "lost connection to the X server: {e}");
                        return false;
                    }
                },
            };
            ok &= self.handle(ev, out);
        }
        ok
    }

    pub fn dispatch(&mut self, token: u64, events: i32, out: &mut Vec<BackendEvent>) -> bool {
        match token {
            TOKEN_DISPLAY if events & (libc::EPOLLHUP | libc::EPOLLERR) != 0 => {
                log_err!("x11", "X server connection closed");
                false
            }
            TOKEN_DISPLAY => self.drain(out),
            TOKEN_FRAME => {
                self.frame.ack();
                out.push(BackendEvent::Frame);
                true
            }
            _ => true,
        }
    }

    /// Events can sit in xcb's queue without the fd being readable (read
    /// while waiting for a reply).
    pub fn dispatch_pending(&mut self, out: &mut Vec<BackendEvent>) -> bool {
        self.drain(out)
    }

    pub fn before_poll(&mut self) {
        let _ = self.conn.flush();
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        for i in 0..2 {
            self.free_buf(i);
        }
        let _ = self.conn.destroy_window(self.win);
        let _ = self.conn.flush();
    }
}

fn load_keymap(
    ctx: &xkbc::Context,
    conn: &XCBConnection,
    device: i32,
) -> Option<(xkbc::Keymap, xkbc::State)> {
    let km = xkbc::x11::keymap_new_from_device(ctx, conn, device, xkbc::KEYMAP_COMPILE_NO_FLAGS);
    if km.get_raw_ptr().is_null() {
        std::mem::forget(km); // a null keymap must not be unreferenced
        return None;
    }
    let st = xkbc::x11::state_new_from_device(&km, conn, device);
    if st.get_raw_ptr().is_null() {
        std::mem::forget(st);
        return None;
    }
    Some((km, st))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_scale() {
        let db = |s: &str| x11rb::resource_manager::Database::new_from_data(s.as_bytes());
        assert_eq!(xft_scale(&db("Xft.dpi: 192\n")), 2.0);
        assert_eq!(xft_scale(&db("Xft.dpi:\t144.0\nXft.antialias: 1\n")), 1.5);
        assert_eq!(xft_scale(&db("Xft.dpi: 9000\n")), 1.0);
        assert_eq!(xft_scale(&db("")), 1.0);
    }
}
