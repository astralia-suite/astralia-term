//! Wiring: event loop, pty, terminal, renderer and backend. Port of `main.c`.
#[cfg(not(any(feature = "wayland", feature = "x11")))]
compile_error!("enable at least one of the `wayland` and `x11` features");

mod backend;
#[path = "core/event_loop.rs"]
mod event_loop;
#[path = "core/pty.rs"]
mod pty;
mod render;

use astralia::core::log::{self, Level};
use astralia::core::palette_file::{self, PaletteFile};
use astralia::input::{self, KeyAction, KeyEvent, MOD_CTRL, MOD_LOCKS, MOD_SHIFT, sym};
use astralia::term::grid::GridPoint;
use astralia::term::selection::SelectionKind;
use astralia::term::{HostEvent, MouseMode, Term};
use astralia::{log_dbg, log_err, log_warn};
use backend::{Backend, BackendEvent, CursorShape, SelectionTarget};
use event_loop::{EPOLLHUP, EPOLLIN, EPOLLOUT, EventLoop, Signals, Timer};
use pty::Pty;
use render::font::{self, Fonts};
use render::{DamageRect, Renderer};
use std::ffi::{CString, OsString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Instant;

const APP_ID: &str = "astralia-term";
const DEFAULT_FONT: &str = "monospace:size=15";
const FONT_SIZE_MIN: f64 = 6.0;
const FONT_SIZE_MAX: f64 = 72.0;
const FONT_SIZE_STEP: f64 = 1.0;
const DEFAULT_BG_ALPHA: f64 = 0.7; // opacity of the default background
const PTY_READ_CHUNK: usize = 64 * 1024;
const PTY_READ_MAX: usize = 1024 * 1024; // per wakeup, so input stays responsive
const BLINK_NS: u64 = 500_000_000;
const BELL_NS: u64 = 100_000_000; // visual bell flash duration
const SYNC_TIMEOUT_NS: u64 = 150_000_000; // longest a 2026 update may hold frames
const SCROLL_LINES_PER_STEP: i32 = 3; // wheel notch, mouse tracking off
const DOUBLE_CLICK_NS: u64 = 400_000_000;

const TOKEN_PTY: u64 = 1;
const TOKEN_SIGNALS: u64 = 2;
const TOKEN_BLINK: u64 = 3;
const TOKEN_SYNC: u64 = 4;
const TOKEN_BELL: u64 = 5;
const TOKEN_PALETTE: u64 = 6;
const TOKEN_ANIMATION: u64 = 7;

fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts outlives the call
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

struct App {
    ev: EventLoop,
    signals: Signals,
    term: Term,
    pty: Option<Pty>,
    pty_watched: bool, // master registered with the loop
    pty_out: bool,     // EPOLLOUT in the interest set
    fonts: Fonts,
    font_base: String,   // fontconfig pattern the size is substituted into
    font_base_size: f64, // size Ctrl+0 returns to
    font_size: f64,
    font_dpi: i32,
    scale: f64, // output scale reported by the backend; 1.0 = 96 dpi
    renderer: Renderer,
    backend: Backend,
    width: i32,
    height: i32,
    frame_ready: bool,

    blink: Timer,
    blink_armed: bool,
    sync: Timer,
    sync_armed: bool,
    bell: Timer, // one-shot: ends the visual-bell flash
    animation: Timer,
    animation_due: Option<Instant>, // what `animation` is armed for

    key_serial: u32,        // of the last key event
    mouse_button_held: u32, // 0 = none, else 1-3; for 1002 drag reporting
    click_count: u32,       // consecutive same-cell left clicks: char/word/line
    last_click: GridPoint,  // screen coordinates
    last_click_ns: u64,
    pointer_seen: bool,
    pointer: GridPoint, // screen cell under the pointer, for link hover
    link_clicked: bool, // swallow the release of a Ctrl+click that opened a link

    palette_path: Option<PathBuf>,
    palette_fd: Option<OwnedFd>, // inotify on the palette directory

    quit: bool,
    exit_code: i32,

    // Reused scratch
    bev: Vec<BackendEvent>,
    seq: Vec<u8>,
    damage: Vec<DamageRect>,
    ready: Vec<(u64, i32)>,
    read_buf: Vec<u8>,
}

impl App {
    // ---- pty I/O ----

    fn pty_write(&mut self, data: &[u8]) {
        let Some(pty) = self.pty.as_mut() else { return };
        if data.is_empty() {
            return;
        }
        pty.write(data);
        self.update_pty_interest();
    }

    /// Watches EPOLLOUT exactly while writes are pending.
    fn update_pty_interest(&mut self) {
        let Some(pty) = self.pty.as_mut() else { return };
        if !self.pty_watched {
            pty.discard();
            return;
        }
        let want = pty.pending();
        if want != self.pty_out {
            self.pty_out = want;
            let events = EPOLLIN | if want { EPOLLOUT } else { 0 };
            if let Err(e) = self.ev.modify(pty.fd(), events, TOKEN_PTY) {
                log_err!("main", "failed to modify pty interest: {e}");
            }
        }
    }

    fn pty_ready(&mut self, events: i32) {
        let Some(pty) = self.pty.as_mut() else { return };
        if events & EPOLLOUT != 0 {
            pty.flush();
        }
        if events & (EPOLLIN | EPOLLHUP) != 0 {
            let mut total = 0;
            while total < PTY_READ_MAX {
                match pty.read(&mut self.read_buf) {
                    Ok(0) => {
                        /* The slave side is closed. Stop watching the pty and
                         * let SIGCHLD end the loop with the child's status. */
                        self.ev.del(pty.fd());
                        self.pty_watched = false;
                        break;
                    }
                    Ok(n) => {
                        self.term.feed(&self.read_buf[..n]);
                        total += n;
                    }
                    Err(_) => break, // drained
                }
            }
        }
        self.drain_term();
        self.update_pty_interest();
    }

    /// Hands the terminal's replies and host requests on.
    fn drain_term(&mut self) {
        if !self.term.replies.is_empty() {
            let replies = std::mem::take(&mut self.term.replies);
            self.pty_write(&replies);
            self.term.replies = replies;
            self.term.replies.clear();
        }
        for e in std::mem::take(&mut self.term.events) {
            match e {
                HostEvent::Title(t) => self.backend.set_title(&String::from_utf8_lossy(&t)),
                // 'p' primary, 'c'/'s' clipboard, the OSC 52 target fallback
                HostEvent::Clipboard(target, text) => {
                    let t = if target == b'p' {
                        SelectionTarget::Primary
                    } else {
                        SelectionTarget::Clipboard
                    };
                    self.backend.set_selection(t, &text);
                }
                // Visual bell: a repeated bell restarts the flash
                HostEvent::Bell => {
                    self.renderer.bell_on = true;
                    self.bell.set(BELL_NS, 0);
                }
            }
        }
    }

    // ---- timers ----

    fn blink_restart(&mut self) {
        self.renderer.blink_off = false;
        self.term.cursor_dirty = true;
        if self.blink_armed {
            self.blink.set(BLINK_NS, BLINK_NS);
        }
    }

    /// Arms or disarms the blink and synchronized-update timers to match state.
    fn update_timers(&mut self) {
        let t = &self.term;
        let want_blink = t.cursor_blink && t.modes.cursor_visible && self.renderer.focused;
        if want_blink != self.blink_armed {
            self.blink_armed = want_blink;
            let ns = if want_blink { BLINK_NS } else { 0 };
            self.blink.set(ns, ns);
            if !want_blink && self.renderer.blink_off {
                self.renderer.blink_off = false;
                self.term.cursor_dirty = true;
            }
        }
        if self.term.modes.sync_updates != self.sync_armed {
            self.sync_armed = self.term.modes.sync_updates;
            self.sync
                .set(if self.sync_armed { SYNC_TIMEOUT_NS } else { 0 }, 0);
        }
        self.animate();
    }

    /// Shows the image frames that are due, and arms the timer for the next one.
    fn animate(&mut self) {
        let now = Instant::now();
        let due = self.term.graphics.animate(now);
        if due != self.animation_due {
            self.animation_due = due;
            let ns = due.map_or(0, |t| (t - now).as_nanos().max(1) as u64);
            self.animation.set(ns, 0);
        }
    }

    // ---- signals ----

    fn signal(&mut self, signo: i32) {
        match signo {
            libc::SIGCHLD => loop {
                let mut status = 0;
                // SAFETY: plain syscall
                let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
                if pid <= 0 {
                    break;
                }
                // Unknown pids are xdg-open children
                if let Some(pty) = self.pty.as_mut().filter(|p| p.pid == pid) {
                    pty.pid = -1;
                    self.exit_code = if libc::WIFEXITED(status) {
                        libc::WEXITSTATUS(status)
                    } else {
                        1
                    };
                    self.quit = true;
                }
            },
            _ => self.quit = true, // SIGTERM, SIGINT
        }
    }

    // ---- geometry and fonts ----

    /// Fits the grid to the window at the current cell size; `force` also
    /// refreshes the pty's pixel size when only the cell size changed.
    fn apply_grid_size(&mut self, force: bool) {
        let (cw, ch) = (self.fonts.cell_width, self.fonts.cell_height);
        let cols = ((self.width - 2 * self.renderer.pad_x) / cw).max(1);
        let rows = ((self.height - 2 * self.renderer.pad_y) / ch).max(1);
        let changed = cols != self.term.cols || rows != self.term.rows;
        if changed {
            log_dbg!(
                "main",
                "resize: {}x{} px -> {cols}x{rows} cells",
                self.width,
                self.height
            );
            self.term.resize(cols, rows);
        }
        if changed || force {
            if let Some(pty) = &self.pty {
                pty.resize(cols, rows, cols * cw, rows * ch);
            }
        }
        self.renderer.invalidate();
    }

    /// Reloads the fonts at `size` points and `dpi`, keeping the window size;
    /// the grid absorbs the new cell size.
    fn set_font(&mut self, size: f64, dpi: i32) {
        let size = size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX);
        let Some(fonts) = Fonts::load(&font::pattern_with_size(&self.font_base, size), dpi) else {
            return;
        };
        self.fonts = fonts;
        self.font_size = size;
        self.font_dpi = dpi;
        self.term
            .set_cell_size(self.fonts.cell_width, self.fonts.cell_height);
        self.apply_grid_size(true);
    }

    /// Window pixel coordinates to a grid cell, clamped inside the grid.
    fn pixel_to_cell(&self, x: i32, y: i32) -> (i32, i32) {
        let col = ((x - self.renderer.pad_x) / self.fonts.cell_width).clamp(0, self.term.cols - 1);
        let row = ((y - self.renderer.pad_y) / self.fonts.cell_height).clamp(0, self.term.rows - 1);
        (col, row)
    }

    // ---- keyboard ----

    /// Shift+PgUp/PgDn/Home/End move the scrollback view.
    fn scrollback_key(&mut self, ev: &KeyEvent) -> bool {
        let t = &mut self.term;
        if ev.mods & !MOD_LOCKS != MOD_SHIFT || t.modes.alt_screen {
            return false;
        }
        let page = (t.rows - 1).max(1);
        match ev.sym {
            sym::PAGE_UP | sym::KP_PAGE_UP => t.scroll_view(page),
            sym::PAGE_DOWN | sym::KP_PAGE_DOWN => t.scroll_view(-page),
            sym::HOME | sym::KP_HOME => t.scroll_view(t.grid_ref().scrollback_used),
            sym::END | sym::KP_END => t.scroll_view_reset(),
            _ => return false,
        }
        true
    }

    /// Ctrl+Shift+C/V and Shift+Insert: clipboard copy/paste.
    fn clipboard_key(&mut self, ev: &KeyEvent) -> bool {
        let mods = ev.mods & !MOD_LOCKS;
        let ctrl_shift = mods == MOD_CTRL | MOD_SHIFT;
        if ctrl_shift && (ev.sym == 'C' as u32 || ev.sym == 'c' as u32) {
            if let Some(text) = self
                .term
                .selection
                .active
                .then(|| self.term.selection_to_text())
                .flatten()
            {
                self.backend
                    .set_selection(SelectionTarget::Clipboard, text.as_bytes());
            }
            return true;
        }
        if (ctrl_shift && (ev.sym == 'V' as u32 || ev.sym == 'v' as u32))
            || (mods == MOD_SHIFT && ev.sym == sym::INSERT)
        {
            self.backend
                .request_paste(&self.ev, SelectionTarget::Clipboard);
            return true;
        }
        false
    }

    /// Ctrl +/-/0 (with or without Shift): grow, shrink, reset the font size.
    fn font_key(&mut self, ev: &KeyEvent) -> bool {
        let mods = ev.mods & !MOD_LOCKS;
        if mods != MOD_CTRL && mods != MOD_CTRL | MOD_SHIFT {
            return false;
        }
        let size = match ev.sym {
            s if s == '+' as u32 || s == '=' as u32 || s == sym::KP_ADD => {
                self.font_size + FONT_SIZE_STEP
            }
            s if s == '-' as u32 || s == '_' as u32 || s == sym::KP_SUBTRACT => {
                self.font_size - FONT_SIZE_STEP
            }
            s if s == '0' as u32 || s == ')' as u32 || s == sym::KP_0 => self.font_base_size,
            _ => return false,
        };
        self.set_font(size, self.font_dpi);
        true
    }

    fn key(&mut self, ev: &KeyEvent) {
        if ev.action != KeyAction::Release && (self.scrollback_key(ev) || self.font_key(ev)) {
            return;
        }
        if ev.action == KeyAction::Press && self.clipboard_key(ev) {
            return;
        }
        let mut seq = std::mem::take(&mut self.seq);
        seq.clear();
        input::encode(ev, &self.term, &mut seq);
        if !seq.is_empty() {
            self.term.scroll_view_reset();
            if ev.action != KeyAction::Release {
                self.blink_restart();
            }
            self.pty_write(&seq);
        }
        self.seq = seq;
    }

    // ---- pointer ----

    /// Re-highlights the link under the pointer, switching to the hand cursor over one.
    fn update_link_hover(&mut self) {
        let was = self.term.link_hover.active;
        self.term.url_hover(self.pointer.row, self.pointer.col);
        if self.term.link_hover.active != was {
            self.backend
                .set_cursor_shape(if self.term.link_hover.active {
                    CursorShape::Pointer
                } else {
                    CursorShape::Text
                });
        }
    }

    fn mouse_report(
        &mut self,
        button: u32,
        pressed: bool,
        motion: bool,
        col: i32,
        row: i32,
        mods: u8,
    ) {
        let mut seq = std::mem::take(&mut self.seq);
        seq.clear();
        input::mouse_encode(
            button,
            pressed,
            motion,
            col,
            row,
            mods,
            self.term.modes.mouse_sgr,
            &mut seq,
        );
        if !motion && !seq.is_empty() {
            self.term.scroll_view_reset();
        }
        self.pty_write(&seq);
        self.seq = seq;
    }

    fn pointer_motion(&mut self, x: i32, y: i32, mods: u8) {
        self.pointer_seen = true;
        let (col, row) = self.pixel_to_cell(x, y);
        self.pointer = GridPoint { row, col };
        self.update_link_hover();

        let mode = self.term.modes.mouse_mode;
        if mode == MouseMode::Off {
            if self.mouse_button_held == 1 {
                let r = row - self.term.view_offset;
                self.term.selection_update(col, r);
            }
            return;
        }
        if mode == MouseMode::Any || (mode == MouseMode::Button && self.mouse_button_held != 0) {
            self.mouse_report(self.mouse_button_held, true, true, col, row, mods);
        }
    }

    /// Opens the link at screen cell (col, row), if any.
    fn open_link(&mut self, col: i32, row: i32) -> bool {
        let Some((_, uri)) = self.term.url_at(row - self.term.view_offset, col) else {
            return false;
        };
        open_url(&uri);
        true
    }

    /// Click/double/triple-click selection, and middle-click PRIMARY paste;
    /// only while the application hasn't taken over clicks itself.
    fn button_selection(&mut self, button: u32, pressed: bool, col: i32, row: i32) {
        match (button, pressed) {
            (1, true) => {
                let ns = now_ns();
                let cell = GridPoint { row, col };
                self.click_count = if self.click_count > 0
                    && ns - self.last_click_ns < DOUBLE_CLICK_NS
                    && cell == self.last_click
                {
                    self.click_count % 3 + 1
                } else {
                    1
                };
                self.last_click = cell;
                self.last_click_ns = ns;
                let kind = match self.click_count {
                    2 => SelectionKind::Word,
                    3 => SelectionKind::Line,
                    _ => SelectionKind::Char,
                };
                let r = row - self.term.view_offset;
                self.term.selection_start(col, r, kind);
            }
            (1, false) => self.term.selection_finish(),
            (2, true) => self
                .backend
                .request_paste(&self.ev, SelectionTarget::Primary),
            _ => {}
        }
    }

    fn pointer_button(&mut self, button: u32, pressed: bool, x: i32, y: i32, mods: u8) {
        self.mouse_button_held = if pressed { button } else { 0 };
        let (col, row) = self.pixel_to_cell(x, y);

        if button == 1 && !pressed && self.link_clicked {
            self.link_clicked = false;
            return;
        }
        // Ctrl+click opens a link instead of selecting or reporting
        if button == 1 && pressed && mods & MOD_CTRL != 0 && self.open_link(col, row) {
            self.mouse_button_held = 0;
            self.link_clicked = true;
            return;
        }
        if self.term.modes.mouse_mode == MouseMode::Off {
            self.button_selection(button, pressed, col, row);
            return;
        }
        self.mouse_report(button, pressed, false, col, row, mods);
    }

    fn scroll(&mut self, steps_x: i32, steps_y: i32, x: i32, y: i32, mods: u8) {
        let (col, row) = self.pixel_to_cell(x, y);
        let modes = self.term.modes;
        let mut seq = std::mem::take(&mut self.seq);
        seq.clear();
        if modes.mouse_mode != MouseMode::Off {
            for _ in 0..steps_y.abs() {
                input::wheel_encode(
                    if steps_y > 0 { 1 } else { 0 },
                    col,
                    row,
                    mods,
                    modes.mouse_sgr,
                    &mut seq,
                );
            }
            for _ in 0..steps_x.abs() {
                input::wheel_encode(
                    if steps_x > 0 { 3 } else { 2 },
                    col,
                    row,
                    mods,
                    modes.mouse_sgr,
                    &mut seq,
                );
            }
        } else if modes.alt_screen {
            if modes.mouse_alt_scroll {
                for _ in 0..steps_y.abs() {
                    input::encode_arrow(steps_y < 0, modes.app_cursor_keys, &mut seq);
                }
            }
        } else {
            self.term.scroll_view(-steps_y * SCROLL_LINES_PER_STEP);
        }
        self.pty_write(&seq);
        self.seq = seq;
    }

    /// Bracketed (2004) wraps the payload as-is; otherwise C0 controls other
    /// than tab/newline are stripped, so a paste can't smuggle an ESC
    /// sequence into a shell that isn't expecting one.
    fn paste(&mut self, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        let mut buf = Vec::with_capacity(text.len() + 12);
        if self.term.modes.bracketed_paste {
            buf.extend_from_slice(b"\x1b[200~");
            buf.extend_from_slice(text);
            buf.extend_from_slice(b"\x1b[201~");
        } else {
            buf.extend(
                text.iter()
                    .filter(|&&c| c >= 0x20 || c == b'\t' || c == b'\n'),
            );
        }
        self.pty_write(&buf);
    }

    fn backend_event(&mut self, e: BackendEvent) {
        match e {
            BackendEvent::Configure { width, height } => {
                self.width = width;
                self.height = height;
                self.apply_grid_size(false);
            }
            /* Fonts follow the scale (dpi = 96 * scale), and the window pixel
             * size is rescaled first, so the grid keeps its cell count
             * instead of being reflowed to the new cell size and back. */
            BackendEvent::Scale(scale) => {
                let ratio = scale / self.scale;
                self.scale = scale;
                self.width = (self.width as f64 * ratio).round() as i32;
                self.height = (self.height as f64 * ratio).round() as i32;
                self.set_font(self.font_size, (96.0 * scale).round() as i32);
            }
            BackendEvent::Frame => self.frame_ready = true,
            BackendEvent::Key(mut k) => {
                self.key_serial = self.key_serial % i32::MAX as u32 + 1;
                k.serial = self.key_serial;
                self.key(&k);
            }
            BackendEvent::Focus(focused) => {
                self.renderer.focused = focused;
                self.term.cursor_dirty = true;
                if self.term.modes.focus_events {
                    self.pty_write(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
            }
            BackendEvent::Close => self.quit = true,
            BackendEvent::Motion { x, y, mods } => self.pointer_motion(x, y, mods),
            BackendEvent::Button {
                button,
                pressed,
                x,
                y,
                mods,
            } => self.pointer_button(button, pressed, x, y, mods),
            BackendEvent::Scroll {
                steps_x,
                steps_y,
                x,
                y,
                mods,
            } => self.scroll(steps_x, steps_y, x, y, mods),
            BackendEvent::Paste(text) => self.paste(&text),
            BackendEvent::SelectionLost(SelectionTarget::Primary) => self.term.selection_clear(),
            BackendEvent::SelectionLost(SelectionTarget::Clipboard) => {}
        }
    }

    fn drain_backend(&mut self) {
        let mut bev = std::mem::take(&mut self.bev);
        for e in bev.drain(..) {
            self.backend_event(e);
        }
        self.bev = bev;
    }

    /// Runs before each poll: draws at most one frame per display refresh.
    fn render_hook(&mut self) {
        self.update_timers();
        if !self.frame_ready || !self.renderer.needed(&self.term) {
            return;
        }
        let Some(tgt) = self.backend.get_buffer(self.width, self.height) else {
            return; // all buffers busy; retried on the next wakeup
        };
        if self.pointer_seen {
            self.update_link_hover(); // the text under a still pointer may have changed
        }
        self.damage.clear();
        self.renderer
            .frame(&self.fonts, &mut self.term, &tgt, &mut self.damage);
        self.frame_ready = false;
        self.backend.commit(&self.damage);
        self.animate(); // only images that were drawn count
    }

    // ---- palette sync ----

    fn load_palette(&mut self) {
        if let Some(p) = self.palette_path.as_deref().and_then(PaletteFile::load) {
            self.term.apply_palette(&p);
        }
    }

    fn watch_palette(&mut self) {
        self.palette_path = PaletteFile::path();
        self.load_palette();
        let Some(dir) = self.palette_path.as_deref().and_then(|p| p.parent()) else {
            return;
        };
        let Ok(cdir) = CString::new(dir.as_os_str().as_bytes()) else {
            return;
        };
        // SAFETY: plain syscalls; the fd is owned from here on
        let fd = unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if fd < 0 {
                return;
            }
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: cdir outlives the call
        if unsafe {
            libc::inotify_add_watch(
                fd.as_raw_fd(),
                cdir.as_ptr(),
                libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE,
            )
        } < 0
        {
            return;
        }
        if self.ev.add(fd.as_raw_fd(), EPOLLIN, TOKEN_PALETTE).is_ok() {
            self.palette_fd = Some(fd);
        }
    }

    fn palette_ready(&mut self) {
        let Some(fd) = &self.palette_fd else { return };
        let Some(name) = self.palette_path.as_deref().and_then(|p| p.file_name()) else {
            return;
        };
        let mut changed = false;
        let mut buf = [0u64; 512]; // aligned for inotify_event
        loop {
            // SAFETY: reads into a live buffer
            let n =
                unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), size_of_val(&buf)) };
            if n <= 0 {
                break;
            }
            let bytes: Vec<u8> = buf
                .iter()
                .flat_map(|w| w.to_ne_bytes())
                .take(n as usize)
                .collect();
            changed |= inotify_names_match(&bytes, name.as_bytes());
        }
        if changed {
            self.load_palette();
        }
    }

    fn dispatch(&mut self, token: u64, events: i32) {
        match token {
            TOKEN_PTY if self.pty_watched => self.pty_ready(events),
            TOKEN_SIGNALS => {
                while let Some(s) = self.signals.next() {
                    self.signal(s);
                }
            }
            TOKEN_BLINK => {
                self.blink.ack();
                self.renderer.blink_off = !self.renderer.blink_off;
                self.term.cursor_dirty = true;
            }
            TOKEN_BELL => {
                self.bell.ack();
                self.renderer.bell_on = false;
            }
            TOKEN_SYNC => {
                self.sync.ack();
                self.sync_armed = false;
                if self.term.modes.sync_updates {
                    log_dbg!("main", "synchronized update timed out");
                    self.term.modes.sync_updates = false;
                }
            }
            TOKEN_ANIMATION => {
                self.animation.ack();
                self.animation_due = None; // render_hook() goes on from here
            }
            TOKEN_PALETTE => self.palette_ready(),
            t if t >= backend::TOKEN_BASE => {
                let mut bev = std::mem::take(&mut self.bev);
                if !self.backend.dispatch(t, events, &mut bev) {
                    log_err!("main", "display connection lost");
                    self.quit = true;
                }
                self.bev = bev;
                self.drain_backend();
            }
            _ => {}
        }
    }
}

/// True if a buffer of `inotify_event`s has a create/move of `name`.
fn inotify_names_match(bytes: &[u8], name: &[u8]) -> bool {
    const HDR: usize = 16; // wd, mask, cookie, len
    let mut p = 0;
    let mut found = false;
    while p + HDR <= bytes.len() {
        let field =
            |o: usize| u32::from_ne_bytes(bytes[p + o..p + o + 4].try_into().unwrap_or_default());
        let (mask, len) = (field(4), field(12) as usize);
        let raw = bytes.get(p + HDR..p + HDR + len).unwrap_or(&[]);
        let ev_name = raw.split(|&b| b == 0).next().unwrap_or(&[]);
        if mask & (libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE) != 0 && ev_name == name {
            found = true;
        }
        p += HDR + len;
    }
    found
}

/// Fire-and-forget xdg-open of an allow-listed URI: it came from whatever
/// wrote to the pty. SIGCHLD reaps the child.
fn open_url(uri: &str) {
    let allowed = astralia::term::url::SCHEMES
        .iter()
        .any(|s| uri.len() >= s.len() && uri[..s.len()].eq_ignore_ascii_case(s));
    if !allowed {
        log_warn!("main", "not opening link with unsupported scheme");
        return;
    }
    use std::process::{Command, Stdio};
    if let Err(e) = Command::new("xdg-open")
        .arg(uri)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        log_warn!("main", "cannot run xdg-open: {e}");
    }
}

/// Points stderr at `$XDG_STATE_HOME/astralia-term/astralia-term.log`.
fn log_to_state_file() {
    let Some(dir) = palette_file::state_dir().map(|d| d.join("astralia-term")) else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(f) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.join("astralia-term.log"))
    else {
        return;
    };
    // SAFETY: dup2 onto stderr; f closes its own copy on drop
    unsafe { libc::dup2(f.as_raw_fd(), 2) };
}

fn ensure_utf8_locale() {
    // SAFETY: called before any other thread exists
    unsafe {
        libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        let cs = libc::nl_langinfo(libc::CODESET);
        if !cs.is_null() && std::ffi::CStr::from_ptr(cs) == c"UTF-8" {
            return;
        }
        if libc::setlocale(libc::LC_CTYPE, c"C.UTF-8".as_ptr()).is_null() {
            log_warn!(
                "main",
                "no UTF-8 locale available; wide characters may render wrong"
            );
        }
    }
}

fn usage(prog: &str) {
    print!(
        "Usage: {prog} [OPTIONS] [-e] [COMMAND [ARGS...]]\n\n\
         \x20 -f, --font=PATTERN     fontconfig pattern (default: {DEFAULT_FONT})\n\
         \x20 -b, --backend=NAME     wayland or x11 (default: auto)\n\
         \x20 -e                     run COMMAND instead of $SHELL\n\
         \x20 -F, --foreground       stay attached to the launching terminal and log to it\n\
         \x20 -d, --debug            verbose logging (implies --foreground)\n\
         \x20 -v, --version          print version and exit\n\
         \x20 -h, --help             print this help and exit\n"
    );
}

struct Options {
    font: String,
    backend: Option<String>,
    foreground: bool,
    cmd: Option<Vec<OsString>>,
}

/// getopt_long with `+`: options stop at `-e` or the first non-option.
// ponytail: no clustered short flags (-Fd); add if anyone types them
fn parse_args(args: Vec<OsString>) -> Result<Options, i32> {
    let prog = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_else(|| APP_ID.into());
    let mut o = Options {
        font: DEFAULT_FONT.into(),
        backend: None,
        foreground: false,
        cmd: None,
    };
    let mut it = args.into_iter().skip(1).peekable();
    while let Some(arg) = it.peek().map(|a| a.to_string_lossy().into_owned()) {
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        it.next();
        if arg == "--" || arg == "-e" {
            break;
        }
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ if !arg.starts_with("--") && arg.len() > 2 => {
                (arg[..2].to_string(), Some(arg[2..].to_string()))
            }
            _ => (arg.clone(), None),
        };
        let value = |it: &mut std::iter::Peekable<_>| -> Result<String, i32> {
            inline
                .clone()
                .or_else(|| Iterator::next(it).map(|v: OsString| v.to_string_lossy().into_owned()))
                .ok_or_else(|| {
                    eprintln!("{prog}: option '{key}' requires an argument");
                    usage(&prog);
                    2
                })
        };
        match key.as_str() {
            "-f" | "--font" => o.font = value(&mut it)?,
            "-b" | "--backend" => o.backend = Some(value(&mut it)?),
            "-F" | "--foreground" => o.foreground = true,
            "-d" | "--debug" => {
                o.foreground = true;
                log::set_level(Level::Dbg);
            }
            "-v" | "--version" => {
                println!("astralia-term {}", env!("CARGO_PKG_VERSION"));
                return Err(0);
            }
            "-h" | "--help" => {
                usage(&prog);
                return Err(0);
            }
            _ => {
                eprintln!("{prog}: unrecognized option '{arg}'");
                usage(&prog);
                return Err(2);
            }
        }
    }
    let rest: Vec<OsString> = it.collect();
    o.cmd = (!rest.is_empty()).then_some(rest);
    Ok(o)
}

fn run(opts: Options) -> i32 {
    let fail = |what: &str, e: std::io::Error| {
        log_err!("main", "{what}: {e}");
        1
    };
    let ev = match EventLoop::new() {
        Ok(ev) => ev,
        Err(e) => return fail("failed to create epoll fd", e),
    };
    let signals = match Signals::new(&[libc::SIGCHLD, libc::SIGTERM, libc::SIGINT]) {
        Ok(s) => s,
        Err(e) => return fail("failed to set up signals", e),
    };
    let (Ok(blink), Ok(sync), Ok(bell), Ok(animation)) =
        (Timer::new(), Timer::new(), Timer::new(), Timer::new())
    else {
        log_err!("main", "failed to create timers");
        return 1;
    };
    for (fd, token) in [
        (signals.fd(), TOKEN_SIGNALS),
        (blink.fd(), TOKEN_BLINK),
        (sync.fd(), TOKEN_SYNC),
        (bell.fd(), TOKEN_BELL),
        (animation.fd(), TOKEN_ANIMATION),
    ] {
        if let Err(e) = ev.add(fd, EPOLLIN, token) {
            return fail("failed to register fd", e);
        }
    }

    let font_base_size = font::pattern_size(&opts.font, 15.0);
    let Some(fonts) = Fonts::load(&opts.font, 96) else {
        return 1;
    };
    let mut renderer = Renderer::new();
    renderer.bg_alpha = (DEFAULT_BG_ALPHA * 0xffff as f64) as u16;

    let (cols, rows) = (80, 24);
    let width = cols * fonts.cell_width + 2 * renderer.pad_x;
    let height = rows * fonts.cell_height + 2 * renderer.pad_y;
    let mut term = Term::new(cols, rows);
    term.set_cell_size(fonts.cell_width, fonts.cell_height);

    let mut bev = Vec::new();
    let backend = match Backend::connect(
        opts.backend.as_deref(),
        &ev,
        width,
        height,
        APP_ID,
        "astralia-term",
        &mut bev,
    ) {
        Ok(b) => b,
        Err(e) => {
            log_err!("main", "{e}");
            return 1;
        }
    };

    let mut app = App {
        ev,
        signals,
        term,
        pty: None,
        pty_watched: false,
        pty_out: false,
        fonts,
        font_base: opts.font,
        font_base_size,
        font_size: font_base_size,
        font_dpi: 96,
        scale: 1.0,
        renderer,
        backend,
        width,
        height,
        frame_ready: true,
        blink,
        blink_armed: false,
        sync,
        sync_armed: false,
        bell,
        animation,
        animation_due: None,
        key_serial: 0,
        mouse_button_held: 0,
        click_count: 0,
        last_click: GridPoint::default(),
        last_click_ns: 0,
        pointer_seen: false,
        pointer: GridPoint::default(),
        link_clicked: false,
        palette_path: None,
        palette_fd: None,
        quit: false,
        exit_code: 1,
        bev,
        seq: Vec::new(),
        damage: Vec::new(),
        ready: Vec::new(),
        read_buf: vec![0; PTY_READ_CHUNK],
    };
    app.watch_palette();
    app.drain_backend(); // a scale from connect() may already have resized the grid

    let (cw, ch) = (app.fonts.cell_width, app.fonts.cell_height);
    let (cols, rows) = (app.term.cols, app.term.rows);
    let pty = match Pty::spawn(
        opts.cmd.as_deref(),
        "xterm-256color",
        cols,
        rows,
        cols * cw,
        rows * ch,
    ) {
        Ok(p) => p,
        Err(e) => return fail("failed to spawn the shell", e),
    };
    if let Err(e) = app.ev.add(pty.fd(), EPOLLIN, TOKEN_PTY) {
        return fail("failed to watch the pty", e);
    }
    app.pty = Some(pty);
    app.pty_watched = true;
    /* Setup frees a lot (X11 cursor themes alone parse ~600 KB); hand the
     * pages back instead of letting glibc keep them resident. */
    // SAFETY: plain libc call
    unsafe { libc::malloc_trim(0) };

    app.exit_code = 0;
    while !app.quit {
        let mut bev = std::mem::take(&mut app.bev);
        if !app.backend.dispatch_pending(&mut bev) {
            log_err!("main", "display connection lost");
            break;
        }
        app.bev = bev;
        app.drain_backend();
        app.render_hook();
        app.backend.before_poll();
        let mut ready = std::mem::take(&mut app.ready);
        ready.clear();
        match app.ev.wait() {
            Ok(it) => ready.extend(it),
            Err(e) => {
                log_err!("main", "epoll_wait failed: {e}");
                break;
            }
        }
        for &(token, events) in &ready {
            app.dispatch(token, events);
        }
        app.ready = ready;
    }
    app.exit_code
}

fn main() {
    let opts = match parse_args(std::env::args_os().collect()) {
        Ok(o) => o,
        Err(code) => std::process::exit(code),
    };
    // Keep the cwd: the shell inherits it. Stdio goes to /dev/null, then
    // stderr to the state-dir log file.
    if !opts.foreground {
        // SAFETY: no threads exist yet
        if unsafe { libc::daemon(1, 0) } < 0 {
            log_err!("main", "daemon failed: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
        log_to_state_file();
    }
    ensure_utf8_locale();

    if !font::init() {
        std::process::exit(1);
    }
    let code = run(opts); // drops every Fonts before fini
    font::fini();
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn options() {
        let o = parse_args(args(&[
            "at",
            "-f",
            "mono:size=9",
            "--backend=x11",
            "-F",
            "-e",
            "htop",
            "-d",
        ]))
        .ok()
        .unwrap();
        assert_eq!(o.font, "mono:size=9");
        assert_eq!(o.backend.as_deref(), Some("x11"));
        assert!(o.foreground);
        assert_eq!(o.cmd, Some(args(&["htop", "-d"])));

        let o = parse_args(args(&["at", "-fmono", "vim", "-F"]))
            .ok()
            .unwrap();
        assert_eq!(o.font, "mono");
        assert!(!o.foreground);
        assert_eq!(o.cmd, Some(args(&["vim", "-F"])));

        assert_eq!(parse_args(args(&["at", "--nope"])).err(), Some(2));
        assert_eq!(parse_args(args(&["at", "-f"])).err(), Some(2));
    }

    #[test]
    fn inotify_parse() {
        let mut b = Vec::new();
        for (mask, name) in [
            (libc::IN_CLOSE_WRITE, &b"other\0\0\0"[..]),
            (libc::IN_MOVED_TO, &b"palette\0"[..]),
        ] {
            for v in [1u32, mask, 0, name.len() as u32] {
                b.extend_from_slice(&v.to_ne_bytes());
            }
            b.extend_from_slice(name);
        }
        assert!(inotify_names_match(&b, b"palette"));
        assert!(!inotify_names_match(&b[..24], b"palette"));
    }
}
