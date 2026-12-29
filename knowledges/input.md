# Input encoding

Turning keys and mouse events into pty bytes. Sources: `src/input/mod.rs`, `src/input/kitty_keys.rs`.

## Keyboard

- `KITTY_KEYMAP` must stay sorted on `sym`, with no exceptions. One out-of-order entry silently breaks binary search for unrelated keys.
- `KeyEvent::utf8` has Ctrl's transformation applied; the keysym doesn't. Derive CSI-u code points from `sym_cp`, or every Ctrl combo corrupts.
- The backend fills `sym_cp`, `unshifted_cp` and `base_cp` with `xkb::keysym_to_utf32()`. The library has no xkbcommon, so it can't compute them itself.
- A `Delete` or `BackSpace` keysym maps to a control code point in `keysym_to_utf32`. Kitty alternate-key reporting must skip functional keys, or `yazi` drops `Delete`.

- The legacy encoding applies unless flag 1 or 8 is set. Flags 2, 4, 16 and 32 alone don't disambiguate, but a repeat or release that flag 2 reports uses the `CSI` form.
- `Enter`, `Tab` and `Backspace` without modifiers stay plain bytes and send no release until flag 8 is set, so `reset` can be typed after a program crashes.
- `KeyEvent::mods` carries Caps Lock and Num Lock. Mask with `!MOD_LOCKS` before comparing for equality, or shortcuts break when a lock is on.
- Functional keys use their level-0 keysym (`Keyboard::key` in `src/backend/mod.rs`): with Shift held, xkb turns `Alt_L` into `Meta_L` and `Tab` into `ISO_Left_Tab`.
- A modifier key's event arrives before the server's modifier update. `Keyboard::ahead` replays held keys so that event includes its own effect. Never take text or other keys' modifiers from it.

## Mouse

- xterm's wire button numbering is 0-based, while `input::mouse_encode()` takes 1-based buttons. Encoding `button` instead of `button - 1` reports the wrong button to every app.
