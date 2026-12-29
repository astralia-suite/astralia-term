//! Display backends. Each one registers its fds with the event loop under
//! tokens `>= TOKEN_BASE` and reports what happened as `BackendEvent`s,
//! which `main` drains after every dispatch (the C version's listener vtable).
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(feature = "x11")]
mod x11;

use crate::event_loop::EventLoop;
use crate::render::{DamageRect, Target};
use astralia::input::{self, KeyAction, KeyEvent, kitty_keys, sym};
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

const REAL_MODS: [(&str, u8); 6] = [
    (xkb::MOD_NAME_SHIFT, input::MOD_SHIFT),
    (xkb::MOD_NAME_ALT, input::MOD_ALT),
    (xkb::MOD_NAME_CTRL, input::MOD_CTRL),
    (xkb::MOD_NAME_LOGO, input::MOD_SUPER),
    (xkb::MOD_NAME_CAPS, input::MOD_CAPS_LOCK),
    (xkb::MOD_NAME_NUM, input::MOD_NUM_LOCK),
];
const VIRTUAL_MODS: [(&str, u8); 2] = [("Hyper", input::MOD_HYPER), ("Meta", input::MOD_META)];

/// The keymap and state both backends turn key events into `KeyEvent`s with.
struct Keyboard {
    keymap: xkb::Keymap,
    /// What the display server last reported; decides keysyms and text.
    state: xkb::State,
    /// `state` plus the effect of keys whose modifier update is still to come.
    /// Only for the modifiers of a modifier key's own event.
    ahead: xkb::State,
}

impl Keyboard {
    fn new(keymap: xkb::Keymap, state: xkb::State) -> Keyboard {
        let ahead = xkb::State::new(&keymap);
        let mut k = Keyboard {
            keymap,
            state,
            ahead,
        };
        k.forget_keys();
        k
    }

    /// Drops the held keys: their releases go elsewhere once focus is lost.
    fn forget_keys(&mut self) {
        let st = &self.state;
        self.ahead = xkb::State::new(&self.keymap);
        self.ahead.update_mask(
            st.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            st.serialize_mods(xkb::STATE_MODS_LATCHED),
            st.serialize_mods(xkb::STATE_MODS_LOCKED),
            st.serialize_layout(xkb::STATE_LAYOUT_DEPRESSED),
            st.serialize_layout(xkb::STATE_LAYOUT_LATCHED),
            st.serialize_layout(xkb::STATE_LAYOUT_LOCKED),
        );
    }

    /// `mods` and `groups` are depressed, latched, locked.
    fn update_mask(&mut self, mods: [u32; 3], groups: [u32; 3]) {
        for st in [&mut self.state, &mut self.ahead] {
            st.update_mask(mods[0], mods[1], mods[2], groups[0], groups[1], groups[2]);
        }
    }

    /// Current modifier state as `MOD_*` bits, for pointer events.
    fn mods(&self) -> u8 {
        self.mods_of(&self.state)
    }

    fn real_mask(&self) -> u32 {
        REAL_MODS.iter().fold(0, |m, (name, _)| {
            m | 1u32
                .checked_shl(self.keymap.mod_get_index(*name))
                .unwrap_or(0)
        })
    }

    fn mods_of(&self, st: &xkb::State) -> u8 {
        let active =
            |st: &xkb::State, name: &str| st.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
        let mut mods = REAL_MODS
            .iter()
            .filter(|(name, _)| active(st, name))
            .fold(0, |m, (_, bit)| m | bit);
        /* Keymaps often put Meta on Alt's modifier and Hyper on Super's. They
         * count only when the modifiers above don't already imply them. */
        if VIRTUAL_MODS.iter().any(|(name, _)| active(st, name)) {
            let mut real = xkb::State::new(&self.keymap);
            let mask = st.serialize_mods(xkb::STATE_MODS_EFFECTIVE) & self.real_mask();
            real.update_mask(mask, 0, 0, 0, 0, 0);
            for (name, bit) in VIRTUAL_MODS {
                if active(st, name) && !active(&real, name) {
                    mods |= bit;
                }
            }
        }
        mods
    }

    /// The event for xkb keycode `code`.
    fn key(&mut self, code: u32, action: KeyAction) -> KeyEvent {
        let code = xkb::Keycode::new(code);
        let st = &self.state;
        let layout = st.key_get_layout(code);
        let level0 = |layout: u32| {
            let syms = self.keymap.key_get_syms_by_level(code, layout, 0);
            syms.first().copied().unwrap_or_default()
        };
        let unshifted = if layout != xkb::LAYOUT_INVALID {
            level0(layout)
        } else {
            Default::default()
        };

        /* A functional key keeps its identity under modifiers, where xkb may
         * give another keysym (Shift+Alt_L is Meta_L). Exempt are the keypad,
         * which Num Lock switches, and level shifts we don't report. */
        let mut sym = st.key_get_one_sym(code);
        let keypad = (sym::KP_SPACE..=sym::KP_9).contains(&sym.raw());
        let level_shift = st.key_get_consumed_mods(code)
            & st.serialize_mods(xkb::STATE_MODS_EFFECTIVE)
            & !self.real_mask();
        if !keypad && level_shift == 0 && kitty_keys::lookup(unshifted.raw()).is_some() {
            sym = unshifted;
        }

        let mut ev = KeyEvent {
            sym: sym.raw(),
            sym_cp: xkb::keysym_to_utf32(sym),
            unshifted_cp: xkb::keysym_to_utf32(unshifted),
            base_cp: xkb::keysym_to_utf32(level0(0)),
            mods: self.mods(),
            action,
            utf8: st.key_get_utf8(code).into_bytes(),
            serial: 0,
        };
        match action {
            KeyAction::Press => self.ahead.update_key(code, xkb::KeyDirection::Down),
            KeyAction::Release => self.ahead.update_key(code, xkb::KeyDirection::Up),
            KeyAction::Repeat => 0,
        };
        if kitty_keys::lookup(ev.sym).is_some_and(|k| k.is_modifier) {
            ev.mods = self.mods_of(&self.ahead);
        }
        ev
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

#[cfg(test)]
mod tests {
    use super::*;
    use astralia::input::*;

    // evdev keycodes + 8
    const LEFT_CTRL: u32 = 37;
    const LEFT_SHIFT: u32 = 50;
    const LEFT_ALT: u32 = 64;
    const CAPS: u32 = 66;
    const RIGHT_CTRL: u32 = 105;
    const TAB: u32 = 23;
    const KEY_A: u32 = 38;
    const KEY_2: u32 = 11;

    fn us(options: &str) -> Keyboard {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
        let km = xkb::Keymap::new_from_names(&ctx, "", "", "us", "", Some(options.into()), flags)
            .unwrap();
        let st = xkb::State::new(&km);
        Keyboard::new(km, st)
    }

    /// A key event, then the server's modifier update, as both backends see them.
    fn tap(k: &mut Keyboard, server: &mut xkb::State, code: u32, action: KeyAction) -> KeyEvent {
        let ev = k.key(code, action);
        let dir = if action == KeyAction::Release {
            xkb::KeyDirection::Up
        } else {
            xkb::KeyDirection::Down
        };
        server.update_key(xkb::Keycode::new(code), dir);
        let m = |c| server.serialize_mods(c);
        k.update_mask(
            [
                m(xkb::STATE_MODS_DEPRESSED),
                m(xkb::STATE_MODS_LATCHED),
                m(xkb::STATE_MODS_LOCKED),
            ],
            [0; 3],
        );
        ev
    }

    #[test]
    fn modifier_keys_include_their_own_effect() {
        use KeyAction::{Press, Release};
        let mut k = us("");
        let mut server = xkb::State::new(&k.keymap);
        let mut mods = |code, action| tap(&mut k, &mut server, code, action).mods;
        assert_eq!(mods(LEFT_CTRL, Press), MOD_CTRL);
        assert_eq!(mods(RIGHT_CTRL, Press), MOD_CTRL);
        assert_eq!(mods(LEFT_CTRL, Release), MOD_CTRL);
        assert_eq!(mods(RIGHT_CTRL, Release), 0);

        assert_eq!(mods(CAPS, Press), MOD_CAPS_LOCK);
        assert_eq!(mods(CAPS, Release), MOD_CAPS_LOCK);
        assert_eq!(mods(KEY_A, Press), MOD_CAPS_LOCK);
        assert_eq!(mods(KEY_A, Release), MOD_CAPS_LOCK);
        assert_eq!(mods(CAPS, Press), MOD_CAPS_LOCK);
        assert_eq!(mods(CAPS, Release), 0);
    }

    #[test]
    fn functional_keys_keep_their_keysym() {
        use KeyAction::Press;
        let mut k = us("");
        let mut server = xkb::State::new(&k.keymap);
        tap(&mut k, &mut server, LEFT_SHIFT, Press);
        assert_eq!(k.key(TAB, Press).sym, sym::TAB); // not ISO_Left_Tab
        assert_eq!(k.key(KEY_A, Press).sym, 'A' as u32);
        let alt = tap(&mut k, &mut server, LEFT_ALT, Press);
        assert_eq!(alt.sym, 0xffe9); // Alt_L, not Meta_L
        assert_eq!(alt.mods, MOD_SHIFT | MOD_ALT); // Meta shares Alt's modifier
    }

    #[test]
    fn hyper_and_text() {
        use KeyAction::Press;
        let mut k = us("caps:hyper");
        let hyper = k.key(CAPS, Press);
        assert_eq!((hyper.sym, hyper.mods), (0xffed, MOD_HYPER));

        let mut k = us("");
        let mut server = xkb::State::new(&k.keymap);
        tap(&mut k, &mut server, LEFT_CTRL, Press);
        assert_eq!(k.key(KEY_2, Press).utf8, b"\0");
        k.forget_keys();
        assert_eq!(k.key(KEY_A, Press).mods, MOD_CTRL);
    }
}
