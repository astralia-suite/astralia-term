//! Kitty keyboard protocol key codes and legacy final bytes, adapted from
//! foot's kitty-keymap.h (Copyright (c) 2019 Daniel Eklöf, MIT; see LICENSE).
//! `fin` is the CSI final byte kept for backward compatibility ('~' or a
//! letter); 'u' means the key has no legacy form. Sorted on `sym`.

pub struct KittyKey {
    pub sym: u32,
    pub code: u16,
    pub fin: u8,
    pub is_modifier: bool,
}

#[rustfmt::skip]
pub static KITTY_KEYMAP: [KittyKey; 62] = [
    KittyKey { sym: 0xfe20, code: 9, fin: b'u', is_modifier: false }, // ISO_Left_Tab
    KittyKey { sym: 0xff08, code: 127, fin: b'u', is_modifier: false }, // BackSpace
    KittyKey { sym: 0xff09, code: 9, fin: b'u', is_modifier: false }, // Tab
    KittyKey { sym: 0xff0d, code: 13, fin: b'u', is_modifier: false }, // Return
    KittyKey { sym: 0xff1b, code: 27, fin: b'u', is_modifier: false }, // Escape
    KittyKey { sym: 0xff50, code: 1, fin: b'H', is_modifier: false }, // Home
    KittyKey { sym: 0xff51, code: 1, fin: b'D', is_modifier: false }, // Left
    KittyKey { sym: 0xff52, code: 1, fin: b'A', is_modifier: false }, // Up
    KittyKey { sym: 0xff53, code: 1, fin: b'C', is_modifier: false }, // Right
    KittyKey { sym: 0xff54, code: 1, fin: b'B', is_modifier: false }, // Down
    KittyKey { sym: 0xff55, code: 5, fin: b'~', is_modifier: false }, // Page_Up
    KittyKey { sym: 0xff56, code: 6, fin: b'~', is_modifier: false }, // Page_Down
    KittyKey { sym: 0xff57, code: 1, fin: b'F', is_modifier: false }, // End
    KittyKey { sym: 0xff63, code: 2, fin: b'~', is_modifier: false }, // Insert
    KittyKey { sym: 0xff8d, code: 57414, fin: b'u', is_modifier: false }, // KP_Enter
    KittyKey { sym: 0xff95, code: 57423, fin: b'u', is_modifier: false }, // KP_Home
    KittyKey { sym: 0xff96, code: 57417, fin: b'u', is_modifier: false }, // KP_Left
    KittyKey { sym: 0xff97, code: 57419, fin: b'u', is_modifier: false }, // KP_Up
    KittyKey { sym: 0xff98, code: 57418, fin: b'u', is_modifier: false }, // KP_Right
    KittyKey { sym: 0xff99, code: 57420, fin: b'u', is_modifier: false }, // KP_Down
    KittyKey { sym: 0xff9a, code: 57421, fin: b'u', is_modifier: false }, // KP_Page_Up
    KittyKey { sym: 0xff9b, code: 57422, fin: b'u', is_modifier: false }, // KP_Page_Down
    KittyKey { sym: 0xff9c, code: 57424, fin: b'u', is_modifier: false }, // KP_End
    KittyKey { sym: 0xff9e, code: 57425, fin: b'u', is_modifier: false }, // KP_Insert
    KittyKey { sym: 0xff9f, code: 57426, fin: b'u', is_modifier: false }, // KP_Delete
    KittyKey { sym: 0xffaa, code: 57411, fin: b'u', is_modifier: false }, // KP_Multiply
    KittyKey { sym: 0xffab, code: 57413, fin: b'u', is_modifier: false }, // KP_Add
    KittyKey { sym: 0xffad, code: 57412, fin: b'u', is_modifier: false }, // KP_Subtract
    KittyKey { sym: 0xffae, code: 57409, fin: b'u', is_modifier: false }, // KP_Decimal
    KittyKey { sym: 0xffaf, code: 57410, fin: b'u', is_modifier: false }, // KP_Divide
    KittyKey { sym: 0xffb0, code: 57399, fin: b'u', is_modifier: false }, // KP_0
    KittyKey { sym: 0xffb1, code: 57400, fin: b'u', is_modifier: false }, // KP_1
    KittyKey { sym: 0xffb2, code: 57401, fin: b'u', is_modifier: false }, // KP_2
    KittyKey { sym: 0xffb3, code: 57402, fin: b'u', is_modifier: false }, // KP_3
    KittyKey { sym: 0xffb4, code: 57403, fin: b'u', is_modifier: false }, // KP_4
    KittyKey { sym: 0xffb5, code: 57404, fin: b'u', is_modifier: false }, // KP_5
    KittyKey { sym: 0xffb6, code: 57405, fin: b'u', is_modifier: false }, // KP_6
    KittyKey { sym: 0xffb7, code: 57406, fin: b'u', is_modifier: false }, // KP_7
    KittyKey { sym: 0xffb8, code: 57407, fin: b'u', is_modifier: false }, // KP_8
    KittyKey { sym: 0xffb9, code: 57408, fin: b'u', is_modifier: false }, // KP_9
    KittyKey { sym: 0xffbe, code: 1, fin: b'P', is_modifier: false }, // F1
    KittyKey { sym: 0xffbf, code: 1, fin: b'Q', is_modifier: false }, // F2
    KittyKey { sym: 0xffc0, code: 13, fin: b'~', is_modifier: false }, // F3
    KittyKey { sym: 0xffc1, code: 1, fin: b'S', is_modifier: false }, // F4
    KittyKey { sym: 0xffc2, code: 15, fin: b'~', is_modifier: false }, // F5
    KittyKey { sym: 0xffc3, code: 17, fin: b'~', is_modifier: false }, // F6
    KittyKey { sym: 0xffc4, code: 18, fin: b'~', is_modifier: false }, // F7
    KittyKey { sym: 0xffc5, code: 19, fin: b'~', is_modifier: false }, // F8
    KittyKey { sym: 0xffc6, code: 20, fin: b'~', is_modifier: false }, // F9
    KittyKey { sym: 0xffc7, code: 21, fin: b'~', is_modifier: false }, // F10
    KittyKey { sym: 0xffc8, code: 23, fin: b'~', is_modifier: false }, // F11
    KittyKey { sym: 0xffc9, code: 24, fin: b'~', is_modifier: false }, // F12
    KittyKey { sym: 0xffe1, code: 57441, fin: b'u', is_modifier: true }, // Shift_L
    KittyKey { sym: 0xffe2, code: 57447, fin: b'u', is_modifier: true }, // Shift_R
    KittyKey { sym: 0xffe3, code: 57442, fin: b'u', is_modifier: true }, // Control_L
    KittyKey { sym: 0xffe4, code: 57448, fin: b'u', is_modifier: true }, // Control_R
    KittyKey { sym: 0xffe5, code: 57358, fin: b'u', is_modifier: true }, // Caps_Lock
    KittyKey { sym: 0xffe9, code: 57443, fin: b'u', is_modifier: true }, // Alt_L
    KittyKey { sym: 0xffea, code: 57449, fin: b'u', is_modifier: true }, // Alt_R
    KittyKey { sym: 0xffeb, code: 57444, fin: b'u', is_modifier: true }, // Super_L
    KittyKey { sym: 0xffec, code: 57450, fin: b'u', is_modifier: true }, // Super_R
    KittyKey { sym: 0xffff, code: 3, fin: b'~', is_modifier: false }, // Delete
];

pub fn lookup(sym: u32) -> Option<&'static KittyKey> {
    KITTY_KEYMAP.binary_search_by_key(&sym, |k| k.sym).ok().map(|i| &KITTY_KEYMAP[i])
}
