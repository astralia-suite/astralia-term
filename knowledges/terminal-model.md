# Terminal model

Cells, the grid, scrollback, selection, escape sequence replies and links. Sources: `src/term/mod.rs`, `src/term/grid.rs`, `src/term/composed.rs`, `src/term/selection.rs`, `src/term/hyperlink.rs`, `src/term/url.rs`, `src/term/csi.rs`, `src/term/osc.rs`, `src/term/tests.rs`, `src/vt/parser.rs`, `src/core/width_table.rs`.

## Cells

- An all-zero `Cell` is blank with default colors. Rows stay `None` until touched, so never give blank a nonzero encoding.
- `Cell` must stay 20 bytes, checked at compile time. Grid memory and scroll cost scale with it, so reuse fields behind an attr bit.
- `cp_width()` reads the generated `width_table.rs`, never libc `wcwidth()`. Widths must not depend on the user's locale or glibc's Unicode version.
- Bold palette colors 0–7 draw bright, and colors resolve at draw time. Resolving at write time would break `DECSCNM` and palette changes.
- A cell `cp` at or above `COMPOSED_BASE` is a `ComposedTable` index, not a codepoint. Anything reading text must resolve it through `ComposedTable::get()` first.
- The default background is always black: `apply_palette` ignores `bg=`, and OSC 11 only answers queries. The user wants one fixed translucent look.

## Screen and scrollback

- Only the normal screen reflows on resize; the alternate screen truncates. Full-screen apps redraw on `SIGWINCH`, and reflowing would corrupt their layout.
- Scrolls that push lines into history must bump `view_offset` when scrolled back. Otherwise the viewed text slides away while output keeps arriving.
- `Grid::resize()`'s `clamp_points()` clamps every tracked point into `[0, rows-1]`. A selection endpoint threaded through it loses its scrollback row when reflow pushes it above the window.

## Escape sequences

- `Term::feed` takes the parser out with `std::mem::take` to pass `self` as `Perform`. A handler must never call `feed()` re-entrantly; the parser is absent then.
- OSC replies must end with the request's terminator, BEL or ST. Some applications only parse the terminator they sent.
- The `XTVERSION` reply name must contain `kitty`. `snacks.nvim` enables image support only by matching that name, else opens images as binary.

## Links

- The open OSC 8 link lives in `Term::link`, never in `Pen`. `SGR 0` resets the whole pen and would silently close the link.
- A link handle in `tile_row`/`tile_col` is valid only with `attr::LINK` and without `attr::IMAGE`. Image cells reuse those bytes, so read them through `Cell::link()`.
