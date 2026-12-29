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
pub const MOD_HYPER: u8 = 1 << 4;
pub const MOD_META: u8 = 1 << 5;
pub const MOD_CAPS_LOCK: u8 = 1 << 6;
pub const MOD_NUM_LOCK: u8 = 1 << 7;
pub const MOD_LOCKS: u8 = MOD_CAPS_LOCK | MOD_NUM_LOCK;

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
    pub serial: u32,   // identifies the event, 1..=i32::MAX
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
    pub const MENU: u32 = 0xff67;
    pub const KP_SPACE: u32 = 0xff80;
    pub const KP_ENTER: u32 = 0xff8d;
    pub const KP_HOME: u32 = 0xff95;
    pub const KP_LEFT: u32 = 0xff96;
    pub const KP_UP: u32 = 0xff97;
    pub const KP_RIGHT: u32 = 0xff98;
    pub const KP_DOWN: u32 = 0xff99;
    pub const KP_PAGE_UP: u32 = 0xff9a;
    pub const KP_PAGE_DOWN: u32 = 0xff9b;
    pub const KP_END: u32 = 0xff9c;
    pub const KP_BEGIN: u32 = 0xff9d;
    pub const KP_INSERT: u32 = 0xff9e;
    pub const KP_DELETE: u32 = 0xff9f;
    pub const KP_0: u32 = 0xffb0;
    pub const KP_9: u32 = 0xffb9;
    pub const F1: u32 = 0xffbe;
    pub const DELETE: u32 = 0xffff;
}

// modifier parameter: 1 + the MOD_* bits
fn mod_param(mods: u8) -> u32 {
    1 + mods as u32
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

fn is_printable_cp(cp: u32) -> bool {
    cp >= 0x20 && !(0x7f..=0x9f).contains(&cp)
}

/// The text a key produces: none with modifiers other than Shift and the
/// locks, on release, or for control codes.
fn key_text(ev: &KeyEvent) -> &str {
    if ev.action == KeyAction::Release || ev.mods & !(MOD_SHIFT | MOD_LOCKS) != 0 {
        return "";
    }
    let s = std::str::from_utf8(&ev.utf8).unwrap_or("");
    if s.chars().all(|c| is_printable_cp(c as u32)) {
        s
    } else {
        ""
    }
}

/// The main-block key a keypad key stands for while keys aren't disambiguated.
fn without_keypad(s: u32) -> u32 {
    match s {
        sym::KP_ENTER => sym::RETURN,
        sym::KP_HOME => sym::HOME,
        sym::KP_LEFT => sym::LEFT,
        sym::KP_UP => sym::UP,
        sym::KP_RIGHT => sym::RIGHT,
        sym::KP_DOWN => sym::DOWN,
        sym::KP_PAGE_UP => sym::PAGE_UP,
        sym::KP_PAGE_DOWN => sym::PAGE_DOWN,
        sym::KP_END => sym::END,
        sym::KP_INSERT => sym::INSERT,
        sym::KP_DELETE => sym::DELETE,
        _ => s,
    }
}

/// The kitty `CSI` form. `mods` is what to report; `s` the keysym to report.
fn csi_key(ev: &KeyEvent, s: u32, mods: u8, flags: u8, out: &mut Vec<u8>) {
    let info = kitty_keys::lookup(s);
    let key = match info {
        Some(i) => i.code as u32,
        None if ev.unshifted_cp != 0 && is_printable_cp(ev.unshifted_cp) => ev.unshifted_cp,
        None => ev.sym_cp,
    };
    if key == 0 {
        return;
    }
    let event = match ev.action {
        KeyAction::Repeat if flags & kitty_kbd::REPORT_EVENT != 0 => ":2",
        KeyAction::Release => ":3",
        _ => "",
    };
    let text = if flags & kitty_kbd::REPORT_ASSOCIATED != 0 {
        key_text(ev)
    } else {
        ""
    };
    let serial = flags & kitty_kbd::REPORT_SERIAL != 0;
    let has_mods = mods != 0 || !event.is_empty();
    let has_fields = has_mods || !text.is_empty() || serial;

    out.extend_from_slice(b"\x1b[");
    if key != 1 || has_fields {
        let _ = write!(out, "{key}");
    }
    // Only text keys have alternates: xkb maps functional keys such as Delete
    // to control code points (U+007F) that would leak here
    if flags & kitty_kbd::REPORT_ALTERNATE != 0 && info.is_none() {
        let shifted = mods & MOD_SHIFT != 0 && ev.sym_cp != 0 && ev.sym_cp != key;
        if shifted {
            let _ = write!(out, ":{}", ev.sym_cp);
        }
        if ev.base_cp != 0 && ev.base_cp != key && is_printable_cp(ev.base_cp) {
            let _ = write!(out, "{}:{}", if shifted { "" } else { ":" }, ev.base_cp);
        }
    }
    if has_fields {
        out.push(b';');
        if has_mods || serial {
            let _ = write!(out, "{}{event}", mod_param(mods));
        }
    }
    for (i, c) in text.chars().enumerate() {
        let _ = write!(out, "{}{}", if i == 0 { ';' } else { ':' }, c as u32);
    }
    if serial {
        let _ = write!(
            out,
            "{};{}",
            if text.is_empty() { ";" } else { "" },
            ev.serial
        );
    }
    out.push(info.map_or(b'u', |i| i.fin));
}

/// The legacy encoding of a key that produces no plain text; false if it has none.
fn legacy_key(ev: &KeyEvent, s: u32, mods: u8, t: &Term, out: &mut Vec<u8>) -> bool {
    let app_cursor = t.modes.app_cursor_keys;
    let ctrl = mods & MOD_CTRL != 0;
    match s {
        sym::UP => letter_key(out, 'A', mods, app_cursor),
        sym::DOWN => letter_key(out, 'B', mods, app_cursor),
        sym::RIGHT => letter_key(out, 'C', mods, app_cursor),
        sym::LEFT => letter_key(out, 'D', mods, app_cursor),
        sym::KP_BEGIN => letter_key(out, 'E', mods, app_cursor),
        sym::HOME => letter_key(out, 'H', mods, app_cursor),
        sym::END => letter_key(out, 'F', mods, app_cursor),
        // F1-F4
        sym::F1..=0xffc1 => {
            let fin = ['P', 'Q', 'R', 'S'][(s - sym::F1) as usize];
            letter_key(out, fin, mods, true)
        }
        sym::INSERT => tilde_key(out, 2, mods),
        sym::DELETE => tilde_key(out, 3, mods),
        sym::PAGE_UP => tilde_key(out, 5, mods),
        sym::PAGE_DOWN => tilde_key(out, 6, mods),
        sym::MENU => tilde_key(out, 29, mods),
        // F5-F12
        0xffc2..=0xffc9 => {
            let n = [15, 17, 18, 19, 20, 21, 23, 24][(s - 0xffc2) as usize];
            tilde_key(out, n, mods)
        }
        sym::BACKSPACE => with_alt(out, mods, if ctrl { b"\x08" } else { b"\x7f" }),
        sym::TAB | sym::ISO_LEFT_TAB if mods & MOD_SHIFT != 0 => with_alt(out, mods, b"\x1b[Z"),
        sym::TAB => with_alt(out, mods, b"\t"),
        sym::RETURN if ev.sym == sym::KP_ENTER && t.modes.app_keypad => {
            out.extend_from_slice(b"\x1bOM")
        }
        sym::RETURN => with_alt(out, mods, b"\r"),
        sym::ESCAPE => with_alt(out, mods, b"\x1b"),
        _ if kitty_keys::lookup(s).is_some() && ev.utf8.is_empty() => return false,
        _ if mods & (MOD_SUPER | MOD_HYPER | MOD_META) != 0 => return false,
        sym::SPACE if ctrl => with_alt(out, mods, b"\0"),
        _ => {
            // Ctrl drops the case of a letter, so Shift would be lost
            let letter = |cp| char::from_u32(cp).is_some_and(char::is_alphabetic);
            if ctrl && mods & MOD_SHIFT != 0 && letter(ev.unshifted_cp) && letter(ev.sym_cp) {
                return false;
            }
            if !ev.utf8.is_empty() {
                with_alt(out, mods, &ev.utf8);
            }
        }
    }
    true
}

/// Appends the bytes a key sends: its text, its legacy encoding, or the kitty
/// keyboard protocol's `CSI` form, by the flags active on the current screen.
/// Nothing for keys that send nothing.
pub fn encode(ev: &KeyEvent, t: &Term, out: &mut Vec<u8>) {
    let flags = t.kitty_kbd_flags();
    let report_all = flags & kitty_kbd::REPORT_ALL != 0;
    let released = ev.action == KeyAction::Release;
    if released && flags & kitty_kbd::REPORT_EVENT == 0 {
        return;
    }
    let is_modifier = kitty_keys::lookup(ev.sym).is_some_and(|i| i.is_modifier);
    if is_modifier && !report_all {
        return;
    }

    if !report_all {
        let text = key_text(ev);
        if !text.is_empty() {
            return out.extend_from_slice(text.as_bytes());
        }
    }

    let plain_mods = ev.mods & !MOD_LOCKS;
    let disambiguate = report_all || flags & kitty_kbd::DISAMBIGUATE != 0;
    let s = if disambiguate {
        ev.sym
    } else {
        without_keypad(ev.sym)
    };
    // These keep their bytes, so `reset` can be typed after a crash
    if !report_all && plain_mods == 0 && matches!(s, sym::RETURN | sym::TAB | sym::BACKSPACE) {
        if !released {
            legacy_key(ev, s, 0, t, out);
        }
        return;
    }
    let report_event = ev.action != KeyAction::Press && flags & kitty_kbd::REPORT_EVENT != 0;
    if !disambiguate && !report_event && legacy_key(ev, s, plain_mods, t, out) {
        return;
    }
    // Alternates and serials only add to a CSI form, they don't change its modifiers
    let mods = if flags & !(kitty_kbd::REPORT_ALTERNATE | kitty_kbd::REPORT_SERIAL) == 0 {
        plain_mods
    } else {
        ev.mods
    };
    csi_key(ev, s, mods, flags, out);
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
        assert_eq!(enc(&enter, &t), b"\r"); // so `reset` can still be typed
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
        assert_eq!(enc(&bksp, &t), b"\x7f");

        t.feed(b"\x1b[<u"); // pop back to the never-touched base level
        assert_eq!(t.kitty_kbd_flags(), 0);

        // RIS clears the whole stack
        t.reset();
        assert_eq!(t.kitty_kbd_flags(), 0);
        assert_eq!(enc(&a_press, &t), b"a");
        let _ = XK_A;
    }

    fn term(flags: u8) -> Term {
        let mut t = Term::new(80, 24);
        t.feed(format!("\x1b[={flags}u").as_bytes());
        assert_eq!(t.kitty_kbd_flags(), flags);
        t
    }

    fn letter(shifted: bool, mods: u8, action: KeyAction) -> KeyEvent {
        let c = if shifted { b'A' } else { b'a' };
        KeyEvent {
            unshifted_cp: 'a' as u32,
            base_cp: 'a' as u32,
            ..key(c as u32, c as u32, mods, &[c], action)
        }
    }

    #[test]
    fn enter_tab_backspace() {
        use KeyAction::*;
        for (s, byte) in [
            (sym::RETURN, b'\r'),
            (sym::TAB, b'\t'),
            (sym::BACKSPACE, 0x7f),
        ] {
            for flags in [0, 1, 2, 3, 7, 0b10111, 0b100011] {
                for mods in [0, MOD_NUM_LOCK, MOD_CAPS_LOCK] {
                    let k = |action| key(s, byte as u32, mods, &[byte], action);
                    assert_eq!(enc(&k(Press), &term(flags)), [byte]);
                    assert_eq!(enc(&k(Repeat), &term(flags)), [byte]);
                    assert_eq!(enc(&k(Release), &term(flags)), b"");
                }
            }
        }
        let enter = |mods, action| key(sym::RETURN, 13, mods, b"\r", action);
        assert_eq!(enc(&enter(0, Press), &term(8)), b"\x1b[13u");
        assert_eq!(enc(&enter(0, Release), &term(10)), b"\x1b[13;1:3u");
        assert_eq!(enc(&enter(MOD_SHIFT, Press), &term(1)), b"\x1b[13;2u");
        // control codes are never reported as text
        assert_eq!(enc(&enter(0, Press), &term(24)), b"\x1b[13u");
    }

    #[test]
    fn keypad() {
        let kp5 = key(0xffb5, '5' as u32, MOD_NUM_LOCK, b"5", KeyAction::Press);
        for flags in [0, 1, 7, 0b110111] {
            assert_eq!(enc(&kp5, &term(flags)), b"5");
        }
        assert_eq!(enc(&kp5, &term(8)), b"\x1b[57404;129u");
        assert_eq!(enc(&kp5, &term(24)), b"\x1b[57404;129;53u");
        let home = key(sym::KP_HOME, 0, 0, b"", KeyAction::Press);
        assert_eq!(enc(&home, &term(0)), b"\x1b[H");
        assert_eq!(enc(&home, &term(1)), b"\x1b[57423u");
        let begin = key(sym::KP_BEGIN, 0, 0, b"", KeyAction::Press);
        assert_eq!(enc(&begin, &term(0)), b"\x1b[E");
        assert_eq!(enc(&begin, &term(1)), b"\x1b[E");
    }

    #[test]
    fn flags_do_not_imply_disambiguate() {
        use KeyAction::*;
        let ctrl_a = |action| KeyEvent {
            utf8: vec![1],
            ..letter(false, MOD_CTRL, action)
        };
        let esc = |action| key(sym::ESCAPE, 0x1b, 0, b"\x1b", action);
        let up = |action| key(sym::UP, 0, 0, b"", action);
        for flags in [2, 4, 16, 32, 0b110110] {
            let mut t = term(flags);
            t.modes.app_cursor_keys = true;
            assert_eq!(enc(&ctrl_a(Press), &t), b"\x01");
            assert_eq!(enc(&esc(Press), &t), b"\x1b");
            assert_eq!(enc(&up(Press), &t), b"\x1bOA");
        }
        assert_eq!(enc(&ctrl_a(Repeat), &term(4)), b"\x01");
        assert_eq!(enc(&ctrl_a(Repeat), &term(2)), b"\x1b[97;5:2u");
        assert_eq!(enc(&ctrl_a(Release), &term(2)), b"\x1b[97;5:3u");
        assert_eq!(enc(&up(Release), &term(2)), b"\x1b[1;1:3A");
        assert_eq!(enc(&esc(Release), &term(2)), b"\x1b[27;1:3u");
        assert_eq!(enc(&esc(Press), &term(1)), b"\x1b[27u");
    }

    #[test]
    fn alternates_and_text() {
        use KeyAction::*;
        let t = term(0b1100);
        assert_eq!(enc(&letter(true, MOD_SHIFT, Press), &t), b"\x1b[97:65;2u");
        // Caps Lock alone also yields 'A', but Shift isn't held
        let caps = letter(true, MOD_CAPS_LOCK, Press);
        assert_eq!(enc(&caps, &t), b"\x1b[97;65u");
        let cyrillic = KeyEvent {
            unshifted_cp: 0x441,
            base_cp: 'c' as u32,
            ..key(0x6d3, 0x441, MOD_CTRL, b"\x03", Press)
        };
        assert_eq!(enc(&cyrillic, &t), b"\x1b[1089::99;5u");

        let t = term(0b11000);
        assert_eq!(enc(&letter(true, MOD_SHIFT, Press), &t), b"\x1b[97;2;65u");
        assert_eq!(enc(&letter(false, 0, Press), &t), b"\x1b[97;;97u");
        assert_eq!(enc(&letter(false, MOD_ALT, Press), &t), b"\x1b[97;3u");
        let two = KeyEvent {
            utf8: "e\u{301}".into(),
            ..letter(false, 0, Press)
        };
        assert_eq!(enc(&two, &t), b"\x1b[97;;101:769u");
    }

    #[test]
    fn legacy_modifiers() {
        use KeyAction::Press;
        let t = term(0);
        let tab = |mods| key(sym::TAB, 9, mods, b"\t", Press);
        assert_eq!(enc(&tab(MOD_SHIFT), &t), b"\x1b[Z");
        assert_eq!(enc(&tab(MOD_SHIFT | MOD_ALT), &t), b"\x1b\x1b[Z");
        assert_eq!(enc(&key(0xfe51, 0, MOD_ALT, b"", Press), &t), b""); // dead_acute

        let ctrl_shift_a = KeyEvent {
            utf8: vec![1],
            ..letter(true, MOD_CTRL | MOD_SHIFT | MOD_NUM_LOCK, Press)
        };
        assert_eq!(enc(&ctrl_shift_a, &t), b"\x1b[97;6u");
        let ctrl_underscore = KeyEvent {
            unshifted_cp: '-' as u32,
            ..key('_' as u32, '_' as u32, MOD_CTRL | MOD_SHIFT, b"\x1f", Press)
        };
        assert_eq!(enc(&ctrl_underscore, &t), b"\x1f");
        assert_eq!(enc(&letter(false, MOD_ALT, Press), &t), b"\x1ba");
        assert_eq!(enc(&letter(false, MOD_SUPER, Press), &t), b"\x1b[97;9u");

        // locks: absent from legacy forms, present in the enhanced ones
        let up = key(sym::UP, 0, MOD_NUM_LOCK, b"", Press);
        assert_eq!(enc(&up, &t), b"\x1b[A");
        assert_eq!(enc(&up, &term(1)), b"\x1b[1;129A");
        let caps_a = letter(true, MOD_CAPS_LOCK, Press);
        assert_eq!(enc(&caps_a, &term(1)), b"A");
        let hyper_up = key(sym::UP, 0, MOD_HYPER | MOD_META, b"", Press);
        assert_eq!(enc(&hyper_up, &t), b"\x1b[1;49A");
    }

    #[test]
    fn extra_functional_keys() {
        let press = |s| key(s, 0, 0, b"", KeyAction::Press);
        assert_eq!(enc(&press(0xffca), &term(1)), b"\x1b[57376u"); // F13
        assert_eq!(enc(&press(0xffe0), &term(0)), b"\x1b[57398u"); // F35, no legacy form
        assert_eq!(enc(&press(0x1008ff13), &term(1)), b"\x1b[57439u"); // raise volume
        assert_eq!(enc(&press(sym::MENU), &term(0)), b"\x1b[29~");
        assert_eq!(enc(&press(sym::MENU), &term(1)), b"\x1b[57363u");
        // modifier keys, locks included, only with report-all
        let shift = key(0xffe1, 0, MOD_SHIFT, b"", KeyAction::Press);
        assert_eq!(enc(&shift, &term(7)), b"");
        assert_eq!(enc(&shift, &term(8)), b"\x1b[57441;2u");
        assert_eq!(enc(&press(0xff7f), &term(1)), b"");
        assert_eq!(enc(&press(0xfe03), &term(8)), b"\x1b[57453u");
    }

    #[test]
    fn serials() {
        let with = |ev: KeyEvent, serial| KeyEvent { serial, ..ev };
        let press = KeyAction::Press;
        let ctrl_a = with(letter(false, MOD_CTRL, press), 4711);
        assert_eq!(enc(&ctrl_a, &term(33)), b"\x1b[97;5;;4711u");
        let up = with(key(sym::UP, 0, 0, b"", press), 4712);
        assert_eq!(enc(&up, &term(33)), b"\x1b[1;1;;4712A");
        let page_up = with(key(sym::PAGE_UP, 0, MOD_SHIFT, b"", press), 4713);
        assert_eq!(enc(&page_up, &term(33)), b"\x1b[5;2;;4713~");
        let a = with(letter(false, 0, press), 4714);
        assert_eq!(enc(&a, &term(56)), b"\x1b[97;1;97;4714u");
        assert_eq!(enc(&a, &term(33)), b"a");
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
