//! Key and mouse events encoded into pty bytes: legacy xterm, the kitty
//! keyboard protocol (`CSI ... u`), SGR/X10 mouse and wheel reports.
#[rustfmt::skip] // generated
pub mod kitty_keys;

use crate::term::Term;
use crate::term::grid::kitty_kbd;
use std::io::Write;

pub const MOD_SHIFT: u8 = 1 << 0;
pub const MOD_ALT: u8 = 1 << 1;
pub const MOD_CTRL: u8 = 1 << 2;
pub const MOD_SUPER: u8 = 1 << 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyAction {
    #[default]
    Press,
    Repeat,
    Release,
}

/// A key event as the backend reports it. The `*_cp` fields are
/// `xkb_keysym_to_utf32()` of the keysyms, precomputed by the backend so this
/// module needs no xkbcommon.
#[derive(Clone, Debug, Default)]
pub struct KeyEvent {
    pub sym: u32,
    pub sym_cp: u32,
    pub unshifted_cp: u32, // level 0 at the active layout, for the alternate key
    pub base_cp: u32,      // level 0 at layout 0, for the base-layout key
    pub mods: u8,          // MOD_*
    pub action: KeyAction,
    pub utf8: Vec<u8>, // xkb text, Ctrl transformation applied
}

/// Keysyms used directly by the core and the app's shortcuts (xkbcommon-keysyms.h).
pub mod sym {
    pub const KP_ADD: u32 = 0xffab;
    pub const KP_SUBTRACT: u32 = 0xffad;
    pub const SPACE: u32 = 0x0020;
    pub const ISO_LEFT_TAB: u32 = 0xfe20;
    pub const BACKSPACE: u32 = 0xff08;
    pub const TAB: u32 = 0xff09;
    pub const RETURN: u32 = 0xff0d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const HOME: u32 = 0xff50;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
    pub const PAGE_UP: u32 = 0xff55;
    pub const PAGE_DOWN: u32 = 0xff56;
    pub const END: u32 = 0xff57;
    pub const INSERT: u32 = 0xff63;
    pub const KP_ENTER: u32 = 0xff8d;
    pub const KP_HOME: u32 = 0xff95;
    pub const KP_LEFT: u32 = 0xff96;
    pub const KP_UP: u32 = 0xff97;
    pub const KP_RIGHT: u32 = 0xff98;
    pub const KP_DOWN: u32 = 0xff99;
    pub const KP_PAGE_UP: u32 = 0xff9a;
    pub const KP_PAGE_DOWN: u32 = 0xff9b;
    pub const KP_END: u32 = 0xff9c;
    pub const KP_INSERT: u32 = 0xff9e;
    pub const KP_DELETE: u32 = 0xff9f;
    pub const KP_0: u32 = 0xffb0;
    pub const KP_9: u32 = 0xffb9;
    pub const F1: u32 = 0xffbe;
    pub const DELETE: u32 = 0xffff;
}

// modifier parameter: 1 + shift(1) + alt(2) + ctrl(4) + super(8)
fn mod_param(mods: u8) -> u32 {
    1 + (mods & (MOD_SHIFT | MOD_ALT | MOD_CTRL | MOD_SUPER)) as u32
}

// CSI/SS3 keys with a final letter: arrows, Home, End, F1-F4
fn letter_key(out: &mut Vec<u8>, fin: char, mods: u8, ss3: bool) {
    let m = mod_param(mods);
    if m > 1 {
        let _ = write!(out, "\x1b[1;{m}{fin}");
    } else {
        let _ = write!(out, "\x1b{}{fin}", if ss3 { 'O' } else { '[' });
    }
}

// CSI n ~ keys: Insert, Delete, PgUp, PgDn, F5-F12
fn tilde_key(out: &mut Vec<u8>, n: u32, mods: u8) {
    let m = mod_param(mods);
    if m > 1 {
        let _ = write!(out, "\x1b[{n};{m}~");
    } else {
        let _ = write!(out, "\x1b[{n}~");
    }
}

fn with_alt(out: &mut Vec<u8>, mods: u8, s: &[u8]) {
    if mods & MOD_ALT != 0 {
        out.push(0x1b);
    }
    out.extend_from_slice(s);
}

// First code point of a short UTF-8 string; 0 if empty or malformed.
fn utf8_first_cp(s: &[u8]) -> u32 {
    let Some(&c) = s.first() else { return 0 };
    let (mut cp, extra) = match c {
        _ if c & 0x80 == 0 => (c as u32, 0),
        _ if c & 0xe0 == 0xc0 => ((c & 0x1f) as u32, 1),
        _ if c & 0xf0 == 0xe0 => ((c & 0x0f) as u32, 2),
        _ if c & 0xf8 == 0xf0 => ((c & 0x07) as u32, 3),
        _ => return 0,
    };
    if extra >= s.len() {
        return 0;
    }
    for &cc in &s[1..=extra] {
        if cc & 0xc0 != 0x80 {
            return 0;
        }
        cp = cp << 6 | (cc & 0x3f) as u32;
    }
    cp
}

fn is_printable_cp(cp: u32) -> bool {
    cp >= 0x20 && cp != 0x7f
}

// Encodes ev per the kitty keyboard protocol, using the flags active on the
// current screen. Bare modifier-key presses/releases are dropped unless
// REPORT_ALL is set. Adapted from foot's kitty_kbd_protocol().
fn kitty_encode(ev: &KeyEvent, flags: u8, out: &mut Vec<u8>) {
    let report_event = flags & kitty_kbd::REPORT_EVENT != 0;
    let report_all = flags & kitty_kbd::REPORT_ALL != 0;
    let report_alt = flags & kitty_kbd::REPORT_ALTERNATE != 0;
    let report_text = flags & kitty_kbd::REPORT_ASSOCIATED != 0;

    if ev.action == KeyAction::Release && !report_event {
        return;
    }
    let info = kitty_keys::lookup(ev.sym);
    if info.is_some_and(|i| i.is_modifier) && !report_all {
        return;
    }

    let plain_mods = ev.mods & !MOD_SHIFT == 0;
    if !report_all
        && info.is_none()
        && plain_mods
        && ev.action != KeyAction::Release
        && !ev.utf8.is_empty()
    {
        out.extend_from_slice(&ev.utf8);
        return;
    }

    let fin = info.map_or(b'u', |i| i.fin) as char;
    let mods = mod_param(ev.mods);
    let event = match ev.action {
        KeyAction::Press => 1,
        KeyAction::Repeat => 2,
        KeyAction::Release => 3,
    };
    let emit_mods = mods > 1 || (report_event && event != 1);
    let event_suffix = if report_event && event != 1 {
        format!(":{event}")
    } else {
        String::new()
    };

    let mut buf = String::new();
    if fin != 'u' && fin != '~' {
        // Arrows, Home/End, F1/F2/F4: legacy CSI form, no numeric key code
        buf = if emit_mods {
            format!("\x1b[1;{mods}{event_suffix}{fin}")
        } else {
            format!("\x1b[{fin}")
        };
    } else {
        // ev.utf8 has Ctrl's transformation applied, which would corrupt the
        // reported code point (ctrl+a -> 1, not 97); the keysym is untouched.
        let mut shifted_cp = ev.sym_cp;
        if shifted_cp == 0 && !ev.utf8.is_empty() {
            shifted_cp = utf8_first_cp(&ev.utf8);
        }
        let mut key = info.map_or(shifted_cp, |i| i.code as u32);
        if key == 0 {
            return;
        }
        if info.is_none() && ev.unshifted_cp != 0 && is_printable_cp(ev.unshifted_cp) {
            key = ev.unshifted_cp;
        }
        buf.push_str(&format!("\x1b[{key}"));

        // Only text keys have shifted/base alternates; xkb maps functional keys
        // such as Delete to control code points (U+007F) that would leak here.
        if report_alt && info.is_none() {
            let base_cp = ev.base_cp;
            let emit_alt = shifted_cp != 0 && shifted_cp != key;
            let emit_base =
                base_cp != 0 && base_cp != key && base_cp != shifted_cp && is_printable_cp(base_cp);
            if emit_alt {
                buf.push_str(&format!(":{shifted_cp}"));
            }
            if emit_base {
                buf.push_str(&format!("{}:{base_cp}", if emit_alt { "" } else { ":" }));
            }
        }

        let text_cp = if report_text
            && ev.action != KeyAction::Release
            && ev.utf8.first().is_some_and(|&c| is_printable_cp(c as u32))
        {
            utf8_first_cp(&ev.utf8)
        } else {
            0
        };
        if emit_mods {
            buf.push_str(&format!(";{mods}{event_suffix}"));
        }
        if text_cp != 0 {
            buf.push_str(&format!("{};{text_cp}", if emit_mods { "" } else { ";" }));
        }
        buf.push(fin);
    }
    out.extend_from_slice(buf.as_bytes());
}

/// Appends the bytes a key sends: legacy encoding, or the kitty keyboard
/// protocol when the active screen has flags pushed/set. Nothing for keys
/// that send nothing.
pub fn encode(ev: &KeyEvent, t: &Term, out: &mut Vec<u8>) {
    let flags = t.kitty_kbd_flags();
    if flags != 0 {
        return kitty_encode(ev, flags, out);
    }
    if ev.action == KeyAction::Release {
        return;
    }

    let mods = ev.mods;
    let app_cursor = t.modes.app_cursor_keys;
    match ev.sym {
        sym::UP | sym::KP_UP => return letter_key(out, 'A', mods, app_cursor),
        sym::DOWN | sym::KP_DOWN => return letter_key(out, 'B', mods, app_cursor),
        sym::RIGHT | sym::KP_RIGHT => return letter_key(out, 'C', mods, app_cursor),
        sym::LEFT | sym::KP_LEFT => return letter_key(out, 'D', mods, app_cursor),
        sym::HOME | sym::KP_HOME => return letter_key(out, 'H', mods, app_cursor),
        sym::END | sym::KP_END => return letter_key(out, 'F', mods, app_cursor),
        s @ sym::F1..=0xffc1 => {
            return letter_key(
                out,
                ['P', 'Q', 'R', 'S'][(s - sym::F1) as usize],
                mods,
                true,
            );
        } // F1-F4
        sym::INSERT | sym::KP_INSERT => return tilde_key(out, 2, mods),
        sym::DELETE | sym::KP_DELETE => return tilde_key(out, 3, mods),
        sym::PAGE_UP | sym::KP_PAGE_UP => return tilde_key(out, 5, mods),
        sym::PAGE_DOWN | sym::KP_PAGE_DOWN => return tilde_key(out, 6, mods),
        s @ 0xffc2..=0xffc9 => {
            return tilde_key(
                out,
                [15, 17, 18, 19, 20, 21, 23, 24][(s - 0xffc2) as usize],
                mods,
            );
        } // F5-F12
        sym::BACKSPACE => {
            return with_alt(
                out,
                mods,
                if mods & MOD_CTRL != 0 {
                    b"\x08"
                } else {
                    b"\x7f"
                },
            );
        }
        sym::ISO_LEFT_TAB => return out.extend_from_slice(b"\x1b[Z"),
        sym::TAB if mods & MOD_SHIFT != 0 => return out.extend_from_slice(b"\x1b[Z"),
        sym::TAB => return with_alt(out, mods, b"\t"),
        sym::RETURN => return with_alt(out, mods, b"\r"),
        sym::KP_ENTER if t.modes.app_keypad => return out.extend_from_slice(b"\x1bOM"),
        sym::KP_ENTER => return with_alt(out, mods, b"\r"),
        sym::ESCAPE => return with_alt(out, mods, b"\x1b"),
        sym::SPACE if mods & MOD_CTRL != 0 => return with_alt(out, mods, b"\0"),
        _ => {}
    }

    if (sym::KP_0..=sym::KP_9).contains(&ev.sym) && t.modes.app_keypad && mods & !MOD_SHIFT == 0 {
        out.extend_from_slice(&[0x1b, b'O', b'p' + (ev.sym - sym::KP_0) as u8]);
        return;
    }
    with_alt(out, mods, &ev.utf8);
}

fn mouse_mod_bits(mods: u8) -> u32 {
    (if mods & MOD_SHIFT != 0 { 4 } else { 0 })
        | (if mods & MOD_ALT != 0 { 8 } else { 0 })
        | (if mods & MOD_CTRL != 0 { 16 } else { 0 })
}

fn x10(out: &mut Vec<u8>, cb: u32, col: i32, row: i32) {
    let cx = (col + 1).min(223) as u32;
    let cy = (row + 1).min(223) as u32;
    out.extend_from_slice(&[
        0x1b,
        b'[',
        b'M',
        (cb + 32) as u8,
        (cx + 32) as u8,
        (cy + 32) as u8,
    ]);
}

/// Mouse press/release/motion: X10 (`CSI M ...`) or SGR (`CSI < ... M/m`).
/// `button`: 0 = none (a no-button motion report), 1-3 = left/middle/right.
pub fn mouse_encode(
    button: u32,
    pressed: bool,
    motion: bool,
    col: i32,
    row: i32,
    mods: u8,
    sgr: bool,
    out: &mut Vec<u8>,
) {
    // The wire encoding is 0-based with 3 as its own "no button" sentinel.
    let mut cb = if sgr || pressed {
        if button == 0 { 3 } else { button - 1 }
    } else {
        3
    };
    cb |= (if motion { 32 } else { 0 }) | mouse_mod_bits(mods);
    if sgr {
        let _ = write!(
            out,
            "\x1b[<{cb};{};{}{}",
            col + 1,
            row + 1,
            if pressed { 'M' } else { 'm' }
        );
    } else {
        x10(out, cb, col, row);
    }
}

/// Wheel: buttons 64-67. `dir`: 0=up, 1=down, 2=left, 3=right.
pub fn wheel_encode(dir: u32, col: i32, row: i32, mods: u8, sgr: bool, out: &mut Vec<u8>) {
    let cb = 64 + dir + mouse_mod_bits(mods);
    if sgr {
        let _ = write!(out, "\x1b[<{cb};{};{}M", col + 1, row + 1);
    } else {
        x10(out, cb, col, row);
    }
}

/// Plain Up/Down arrow, for 1007 alternate-scroll's fallback.
pub fn encode_arrow(up: bool, app_cursor: bool, out: &mut Vec<u8>) {
    letter_key(out, if up { 'A' } else { 'B' }, 0, app_cursor);
}

#[cfg(test)]
mod tests {
    use super::*;

    const XK_A: u32 = 0x41;
    const XK_E: u32 = 0x45;
    const XK_LOWER_A: u32 = 0x61;
    const XK_LOWER_E: u32 = 0x65;

    fn key(sym: u32, sym_cp: u32, mods: u8, utf8: &[u8], action: KeyAction) -> KeyEvent {
        KeyEvent {
            sym,
            sym_cp,
            mods,
            action,
            utf8: utf8.to_vec(),
            ..Default::default()
        }
    }

    fn enc(ev: &KeyEvent, t: &Term) -> Vec<u8> {
        let mut out = Vec::new();
        encode(ev, t, &mut out);
        out
    }

    #[test]
    fn keymap_sorted() {
        // lookup() binary-searches; one out-of-order entry breaks unrelated keys
        for w in kitty_keys::KITTY_KEYMAP.windows(2) {
            assert!(w[0].sym < w[1].sym);
        }
        assert_eq!(kitty_keys::lookup(sym::UP).unwrap().fin, b'A');
    }

    #[test]
    fn keys() {
        let mut t = Term::new(80, 24);
        let a_press = key(XK_LOWER_A, 'a' as u32, 0, b"a", KeyAction::Press);
        let ctrl_a = key(XK_LOWER_A, 'a' as u32, MOD_CTRL, b"\x01", KeyAction::Press);
        let up = key(sym::UP, 0, 0, b"", KeyAction::Press);
        let a_release = key(XK_LOWER_A, 'a' as u32, 0, b"a", KeyAction::Release);

        // ---- legacy (kitty protocol off) ----
        assert_eq!(enc(&a_press, &t), b"a");
        assert_eq!(enc(&ctrl_a, &t), b"\x01");
        assert_eq!(enc(&up, &t), b"\x1b[A");
        t.modes.app_cursor_keys = true;
        assert_eq!(enc(&up, &t), b"\x1bOA");
        t.modes.app_cursor_keys = false;
        assert_eq!(
            enc(&key(sym::UP, 0, MOD_SHIFT, b"", KeyAction::Press), &t),
            b"\x1b[1;2A"
        );
        assert_eq!(enc(&a_release, &t), b"");
        assert_eq!(
            enc(&key(0xffbf, 0, 0, b"", KeyAction::Press), &t),
            b"\x1bOQ"
        ); // F2
        assert_eq!(
            enc(&key(0xffc9, 0, MOD_CTRL, b"", KeyAction::Press), &t),
            b"\x1b[24;5~"
        ); // ctrl+F12

        // ---- kitty protocol: CSI > / < / = / ? u wired through the parser ----
        t.feed(b"\x1b[>1u"); // push, disambiguate
        assert_eq!(t.kitty_kbd_flags(), kitty_kbd::DISAMBIGUATE);
        t.feed(b"\x1b[?u"); // query
        assert_eq!(t.replies, b"\x1b[?1u");
        t.feed(b"\x1b[=6;2u"); // set: OR in report-event|report-alt
        assert_eq!(
            t.kitty_kbd_flags(),
            kitty_kbd::DISAMBIGUATE | kitty_kbd::REPORT_EVENT | kitty_kbd::REPORT_ALTERNATE
        );
        t.feed(b"\x1b[=1u"); // set: replace with disambiguate only
        assert_eq!(t.kitty_kbd_flags(), kitty_kbd::DISAMBIGUATE);

        // ---- kitty encoding, disambiguate only ----
        assert_eq!(enc(&a_press, &t), b"a"); // plain text still passes through as text
        assert_eq!(enc(&ctrl_a, &t), b"\x1b[97;5u");
        assert_eq!(enc(&up, &t), b"\x1b[A"); // legacy final, no params needed
        assert_eq!(
            enc(&key(sym::UP, 0, MOD_CTRL, b"", KeyAction::Press), &t),
            b"\x1b[1;5A"
        );
        let enter = key(sym::RETURN, '\r' as u32, 0, b"\r", KeyAction::Press);
        assert_eq!(enc(&enter, &t), b"\x1b[13u"); // disambiguated from a literal CR
        assert_eq!(
            enc(
                &key(sym::RETURN, '\r' as u32, MOD_CTRL, b"\r", KeyAction::Press),
                &t
            ),
            b"\x1b[13;5u"
        );
        assert_eq!(enc(&a_release, &t), b""); // report-event is off: releases are silent

        // ---- kitty encoding, disambiguate + report events ----
        t.feed(b"\x1b[=3u");
        assert_eq!(enc(&ctrl_a, &t), b"\x1b[97;5u"); // press: event type 1 stays implicit
        assert_eq!(
            enc(
                &key(
                    XK_LOWER_A,
                    'a' as u32,
                    MOD_CTRL,
                    b"\x01",
                    KeyAction::Release
                ),
                &t
            ),
            b"\x1b[97;5:3u"
        );
        assert_eq!(
            enc(
                &key(XK_LOWER_A, 'a' as u32, MOD_CTRL, b"\x01", KeyAction::Repeat),
                &t
            ),
            b"\x1b[97;5:2u"
        );
        let ctrl_shift_e = KeyEvent {
            unshifted_cp: XK_LOWER_E,
            ..key(
                XK_E,
                'E' as u32,
                MOD_CTRL | MOD_SHIFT,
                b"\x05",
                KeyAction::Press,
            )
        };
        assert_eq!(enc(&ctrl_shift_e, &t), b"\x1b[101;6u"); // nvim's flags: must differ from ctrl+e

        // a window resize (tiling a neighbour) must not wipe the keyboard mode
        t.resize(60, 20);
        assert_eq!(enc(&ctrl_shift_e, &t), b"\x1b[101;6u");
        t.resize(80, 24);

        // ---- report-alternate: functional keys carry no alternates ----
        t.feed(b"\x1b[=7u");
        // xkb maps Delete/BackSpace to U+007F/U+0008, which must not leak as ":127"
        let del = KeyEvent {
            unshifted_cp: 0x7f,
            base_cp: 0x7f,
            ..key(sym::DELETE, 0x7f, 0, b"\x7f", KeyAction::Press)
        };
        assert_eq!(enc(&del, &t), b"\x1b[3~");
        let bksp = KeyEvent {
            unshifted_cp: 0x08,
            base_cp: 0x08,
            ..key(sym::BACKSPACE, 0x08, 0, b"\x08", KeyAction::Press)
        };
        assert_eq!(enc(&bksp, &t), b"\x1b[127u");

        t.feed(b"\x1b[<u"); // pop back to the never-touched base level
        assert_eq!(t.kitty_kbd_flags(), 0);

        // RIS clears the whole stack
        t.reset();
        assert_eq!(t.kitty_kbd_flags(), 0);
        assert_eq!(enc(&a_press, &t), b"a");
        let _ = XK_A;
    }

    #[test]
    fn mouse() {
        let m = |button, pressed, motion, col, row, mods, sgr| {
            let mut out = Vec::new();
            mouse_encode(button, pressed, motion, col, row, mods, sgr, &mut out);
            out
        };
        // SGR: xterm's button numbering is 0-based (left=0), this API's 1-based
        assert_eq!(m(1, true, false, 5, 10, 0, true), b"\x1b[<0;6;11M");
        assert_eq!(m(1, false, false, 5, 10, 0, true), b"\x1b[<0;6;11m");
        assert_eq!(m(1, true, true, 5, 10, 0, true), b"\x1b[<32;6;11M");
        assert_eq!(
            m(2, true, false, 0, 0, MOD_SHIFT | MOD_CTRL, true),
            b"\x1b[<21;1;1M"
        );
        // no-button motion (any-event mode, nothing held): cb forced to xterm's 3
        assert_eq!(m(0, true, true, 0, 0, 0, true), b"\x1b[<35;1;1M");
        // X10: cb+32/col+32/row+32 as raw bytes; release always reports cb=3
        assert_eq!(m(1, true, false, 0, 0, 0, false), b"\x1b[M !!");
        assert_eq!(m(1, false, false, 0, 0, 0, false), b"\x1b[M#!!");
        // clamped at 223 to stay a single byte
        assert_eq!(m(1, true, false, 500, 500, 0, false), b"\x1b[M \xff\xff");

        let w = |dir, mods, sgr| {
            let mut out = Vec::new();
            wheel_encode(dir, 0, 0, mods, sgr, &mut out);
            out
        };
        assert_eq!(w(0, 0, true), b"\x1b[<64;1;1M");
        assert_eq!(w(1, 0, true), b"\x1b[<65;1;1M");
        assert_eq!(w(2, 0, true), b"\x1b[<66;1;1M");
        assert_eq!(w(3, MOD_SHIFT, true), b"\x1b[<71;1;1M");
        assert_eq!(w(0, 0, false), b"\x1b[M`!!");

        let mut out = Vec::new();
        encode_arrow(true, false, &mut out);
        assert_eq!(out, b"\x1b[A");
        out.clear();
        encode_arrow(false, true, &mut out);
        assert_eq!(out, b"\x1bOB");
    }
}
