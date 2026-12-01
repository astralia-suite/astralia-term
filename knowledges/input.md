# Input encoding

Turning keys and mouse events into pty bytes. Sources: `src/input/mod.rs`, `src/input/kitty_keys.rs`.

## Keyboard

- `KITTY_KEYMAP` must stay sorted on `sym`, with no exceptions. One out-of-order entry silently breaks binary search for unrelated keys.
- `KeyEvent::utf8` has Ctrl's transformation applied; the keysym doesn't. Derive CSI-u code points from `sym_cp`, or every Ctrl combo corrupts.
- The backend fills `sym_cp`, `unshifted_cp` and `base_cp` with `xkb::keysym_to_utf32()`. The library has no xkbcommon, so it can't compute them itself.
- A `Delete` or `BackSpace` keysym maps to a control code point in `keysym_to_utf32`. Kitty alternate-key reporting must skip functional keys, or `yazi` drops `Delete`.

## Mouse

- xterm's wire button numbering is 0-based, while `input::mouse_encode()` takes 1-based buttons. Encoding `button` instead of `button - 1` reports the wrong button to every app.
