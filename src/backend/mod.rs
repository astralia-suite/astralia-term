//! Display backends. Each one registers its fds with the event loop under
//! tokens `>= TOKEN_BASE` and reports what happened as `BackendEvent`s,
//! which `main` drains after every dispatch (the C version's listener vtable).
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(feature = "x11")]
mod x11;

use crate::event_loop::EventLoop;
use crate::render::{DamageRect, Target};
use astralia::input::{KeyAction, KeyEvent};
use xkbcommon::xkb;

pub const TOKEN_BASE: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionTarget {
    Primary,
    Clipboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Text,
    Pointer,
}

/// Coordinates are buffer pixels, the same space as `Configure`.
#[derive(Debug)]
#[allow(dead_code)] // Focus etc. are constructed per enabled backend
pub enum BackendEvent {
    Configure {
        width: i32,
        height: i32,
    },
    /// Ready for a new frame.
    Frame,
    Key(KeyEvent),
    Focus(bool),
    Close,
    /// Output scale (1.0 = 96 dpi): Wayland fractional scale, X11 `Xft.dpi` / 96.
    /// May come before the first `Configure`; on Wayland a change is followed
    /// by a `Configure` with the rescaled pixel size.
    Scale(f64),
    Motion {
        x: i32,
        y: i32,
        mods: u8,
    },
    /// button: 1 left, 2 middle, 3 right
    Button {
        button: u32,
        pressed: bool,
        x: i32,
        y: i32,
        mods: u8,
    },
    /// Positive is right/down; the magnitude is a notch count.
    Scroll {
        steps_x: i32,
        steps_y: i32,
        x: i32,
        y: i32,
        mods: u8,
    },
    /// Reply to `request_paste()`; never sent for an empty or missing selection.
    Paste(Vec<u8>),
    /// Another client claimed the target. Losing PRIMARY clears the highlight.
    SelectionLost(SelectionTarget),
}

/// Current modifier state as `MOD_*` bits, for key and pointer events alike.
fn xkb_mods(st: &xkb::State) -> u8 {
    use astralia::input::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
    [
        (xkb::MOD_NAME_SHIFT, MOD_SHIFT),
        (xkb::MOD_NAME_ALT, MOD_ALT),
        (xkb::MOD_NAME_CTRL, MOD_CTRL),
        (xkb::MOD_NAME_LOGO, MOD_SUPER),
    ]
    .iter()
    .filter(|(name, _)| st.mod_name_is_active(*name, xkb::STATE_MODS_EFFECTIVE))
    .fold(0, |m, (_, bit)| m | bit)
}

/// The key event for xkb keycode `code` in the current state.
fn xkb_key(st: &xkb::State, km: &xkb::Keymap, code: u32, action: KeyAction) -> KeyEvent {
    let code = xkb::Keycode::new(code);
    let sym = st.key_get_one_sym(code);
    let level0 = |layout: u32| {
        km.key_get_syms_by_level(code, layout, 0)
            .first()
            .map_or(0, |&s| xkb::keysym_to_utf32(s))
    };
    let layout = st.key_get_layout(code);
    KeyEvent {
        sym: sym.raw(),
        sym_cp: xkb::keysym_to_utf32(sym),
        unshifted_cp: if layout != xkb::LAYOUT_INVALID {
            level0(layout)
        } else {
            0
        },
        base_cp: level0(0),
        mods: xkb_mods(st),
        action,
        utf8: st.key_get_utf8(code).into_bytes(),
    }
}

pub enum Backend {
    #[cfg(feature = "wayland")]
    Wayland(wayland::Wayland),
    #[cfg(feature = "x11")]
    X11(x11::X11),
}

/// Forwards a method call to whichever backend is active.
macro_rules! each {
    ($self:expr, $b:ident => $e:expr) => {
        match $self {
            #[cfg(feature = "wayland")]
            Backend::Wayland($b) => $e,
            #[cfg(feature = "x11")]
            Backend::X11($b) => $e,
        }
    };
}

impl Backend {
    /// Picks `name`, else Wayland when `WAYLAND_DISPLAY` is set, else X11
    /// when `DISPLAY` is; connects and maps the window. Early events (such as
    /// the scale) are pushed to `out`.
    pub fn connect(
        name: Option<&str>,
        ev: &EventLoop,
        width: i32,
        height: i32,
        app_id: &str,
        title: &str,
        out: &mut Vec<BackendEvent>,
    ) -> Result<Backend, String> {
        let env = |v: &str| std::env::var_os(v).is_some();
        let kind = match name {
            Some(n) => n.to_ascii_lowercase(),
            None if cfg!(feature = "wayland") && env("WAYLAND_DISPLAY") => "wayland".into(),
            None if cfg!(feature = "x11") && env("DISPLAY") => "x11".into(),
            None => return Err("neither WAYLAND_DISPLAY nor DISPLAY is set".into()),
        };
        match kind.as_str() {
            #[cfg(feature = "wayland")]
            "wayland" => wayland::Wayland::connect(ev, width, height, app_id, title, out)
                .map(Backend::Wayland),
            #[cfg(feature = "x11")]
            "x11" => x11::X11::connect(ev, width, height, app_id, title, out).map(Backend::X11),
            _ => Err(format!("unknown or disabled backend '{kind}'")),
        }
    }

    /// Handles readiness on one of the backend's tokens; false when the
    /// display connection is gone.
    pub fn dispatch(&mut self, token: u64, events: i32, out: &mut Vec<BackendEvent>) -> bool {
        each!(self, b => b.dispatch(token, events, out))
    }

    /// Handles events already read from the connection; runs before drawing.
    pub fn dispatch_pending(&mut self, out: &mut Vec<BackendEvent>) -> bool {
        each!(self, b => b.dispatch_pending(out))
    }

    /// Flushes requests before the loop blocks; runs after drawing.
    pub fn before_poll(&mut self) {
        each!(self, b => b.before_poll())
    }

    /// A free buffer of the given size, or `None` while all are busy.
    pub fn get_buffer(&mut self, width: i32, height: i32) -> Option<Target> {
        each!(self, b => b.get_buffer(width, height))
    }

    /// Presents the buffer from the last `get_buffer()`; `Frame` follows when
    /// the next one may be drawn.
    pub fn commit(&mut self, damage: &[DamageRect]) {
        each!(self, b => b.commit(damage))
    }

    pub fn set_title(&mut self, title: &str) {
        each!(self, b => b.set_title(title))
    }

    pub fn set_cursor_shape(&mut self, shape: CursorShape) {
        each!(self, b => b.set_cursor_shape(shape))
    }

    /// Copies `text` and claims ownership of `target`.
    pub fn set_selection(&mut self, target: SelectionTarget, text: &[u8]) {
        each!(self, b => b.set_selection(target, text))
    }

    /// Asynchronous; `Paste` arrives once the data does.
    pub fn request_paste(&mut self, ev: &EventLoop, target: SelectionTarget) {
        each!(self, b => b.request_paste(ev, target))
    }
}
