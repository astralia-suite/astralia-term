# `astralia-term` index

## Rule

- One-line, no break.
- Grouped by `directory`, one `##` heading per directory.
- Entry format: `file`: Purpose (≤ 20 words).
- Reflect current structure and function of each file in the code base.
- No mentions of past fixes.

## src

- `lib.rs`: Library root `astralia` with `forbid(unsafe_code)`: `core`, `vt`, `term`, `input`, and `boxdraw` via `#[path]`.
- `main.rs`: Binary wiring: arguments, `daemon()` detach and state-dir log, token dispatch, pty I/O, `Term` drain, keys, mouse, selection, links, fonts, timers, palette watch.

## src/core

- `mod.rs`: Library `core` module and table-driven `cp_width()`.
- `log.rs`: Level-filtered `log_err!`/`log_warn!`/`log_info!`/`log_dbg!` macros writing `level: module: message` to stderr.
- `base64.rs`: Base64 decode and encode for OSC 52 and kitty graphics payloads.
- `palette_file.rs`: Parses the shared palette file (`fg`, `bg`, `cursor`, `color0..15`) and resolves `$XDG_STATE_HOME`.
- `width_table.rs`: Generated two-level codepoint width table (0/1/2); do not edit.
- `event_loop.rs`: Binary only: `epoll` token registry, `Signals` over `signalfd`, `timerfd` `Timer`s.
- `pty.rs`: Binary only: `posix_openpt` spawn with pre-fork argv/env, `TIOCSWINSZ` resize, buffered non-blocking writes.

## src/vt

- `mod.rs`: `vt` module root.
- `parser.rs`: Paul Williams DEC state machine with UTF-8 fast path, `:` sub-parameters, DCS header capture, `Perform` trait dispatch.

## src/term

- `mod.rs`: `Term` state, C0/ESC handlers, combining attach, scrollback view, reflowing resize, reset, palette apply, `replies`/`events` host queues.
- `csi.rs`: CSI handlers: cursor, erase, insert/delete, `SGR`, `DECSTBM`, `DECSET` modes, `DECRQM`, `XTWINOPS`, DA/DSR, kitty keyboard protocol.
- `osc.rs`: OSC handlers: title, palette and fg/cursor color set/query/reset, OSC 8 hyperlinks, OSC 52 clipboard writes.
- `grid.rs`: 20-byte `Cell`, tagged colors, attrs, lazy rows with `overflow`, scrollback ring, reflowing resize tracking `GridPoint`s, kitty keyboard flag stacks.
- `composed.rs`: Hash-deduplicated table of base plus combining codepoint chains; cells store `COMPOSED_BASE + index`.
- `hyperlink.rs`: Hash-deduplicated `(id, uri)` table for OSC 8; cells store a 16-bit handle behind `attr::LINK`.
- `url.rs`: Link under a cell (OSC 8 or wrapped plain-text URL), per-row link mask, hover range, allowed `SCHEMES`.
- `selection.rs`: Character/word/line selection, drag extension, row spans, UTF-8 extraction, scroll and resize adjustment, clearing on overwrite.
- `animation.rs`: Kitty animation frames: storage, composition and timing.
- `graphics.rs`: Kitty graphics APC: control data, chunking, direct/file/verified file/temp/shm media, formats 8/16/24/32/100, `o=z`/`s`/`p`, 64 MB store with transient-first LRU eviction, placements with their own position, scrolling, resizing and `z`.
- `kitty_placeholder.rs`: Unicode-placeholder diacritic decode and left-neighbor inheritance for virtual placements.
- `kitty_diacritics.rs`: Generated kitty placeholder diacritic table; do not edit.
- `sixel.rs`: Sixel DCS body decoder (raster attributes, RGB/HLS registers, repeats, bands) into a straight-alpha RGBA image.
- `tests.rs`: Terminal tests: wrapping, scrolling, erase, modes, replies, reflow, selection, OSC, links, graphics, sixel, fastfetch regressions.

## src/input

- `mod.rs`: Legacy xterm and kitty keyboard protocol encoding of `KeyEvent`, SGR/X10 mouse and wheel encoding, `sym` keysym constants.
- `kitty_keys.rs`: Generated `KITTY_KEYMAP` key code and legacy-final table, adapted from foot; must stay sorted on `sym`.

## src/render

- `mod.rs`: Binary only: `Renderer` draws dirty rows, glyphs, selection, cursor, link underline/hover, images and bell into a `Target`; damage rects.
- `ffi.rs`: Binary only: hand-written `fcft` and `pixman` bindings, exactly the functions the renderer calls.
- `font.rs`: Binary only: `Fonts` loads a fontconfig pattern per style at a dpi; glyph/grapheme lookup, cell metrics, pattern size helpers.
- `boxdraw.rs`: Library: procedural `U+2500..U+259F` rectangles and supersampled arc/diagonal masks; no `pixman` dependency.

## src/backend

- `mod.rs`: `Backend` enum over enabled backends, `BackendEvent`s, selection and cursor types, backend choice, shared xkb key-event helpers.
- `wayland.rs`: `xdg_toplevel` window, three `wl_shm` buffers, fractional scale plus viewporter, frame callbacks, client-side key repeat, pointer axes, cursor-shape, clipboard and primary selection.
- `x11.rs`: `x11rb` window on a 32-bit ARGB visual, `Xft.dpi` scale, MIT-SHM `put_image`, `xkbcommon-x11` keyboard with autorepeat collapsing, 60 Hz throttle, `INCR` clipboard.

## testdata

- `fastfetch-sixel-regression.raw`: Captured fastfetch output with a sixel logo, replayed by `src/term/tests.rs`.
- `fastfetch-kitty-regression.raw`: Captured fastfetch output with a kitty graphics logo, replayed by `src/term/tests.rs`.

## root

- `Cargo.toml`: Crate manifest: library plus binary, `wayland`/`x11` features with optional dependencies, release profile (`opt-level = "s"`, LTO, abort).
- `Cargo.lock`: Locked dependency versions.
- `build.sh`: `<empty>`/`setup`/`test`/`install`/`restart`/`run`/`uninstall`; installs the binary and desktop entry with `sudo`; `ASTRALIA_TERM_BUILD_JOBS` sets jobs.
- `.gitignore`: Ignores `target`.
- `CLAUDE.md`: Project instructions for Claude Code.
- `LICENSE`: Project license.

## misc

- `astralia-term.desktop`: Freedesktop desktop entry (`Exec=astralia-term`, `Icon=utilities-terminal`), installed by `build.sh install`.

## knowledges

- `readme.md`: Rules for the topic files: layout, entry format, no overlap, and backend tags.
- `index.md`: Index of every source, test, and build file.
- `convention.md`: Language, safety, commenting, formatting, file-structure, logging, dependency and testing rules.
- `kitty-graphics-protocol.md`: Local summary of the kitty graphics protocol; `~/references/kitty/docs/graphics-protocol.rst` is authoritative.
- `event-loop.md`: Loop order, token dispatch, `EINTR` and timers.
- `processes-and-pty.md`: Forked children, `SIGCHLD`, environment scrubbing and pty writes.
- `rendering.md`: Frame pacing, CPU drawing, glyph alpha, font lifetimes and scale changes.
- `backends.md`: Wayland and X11 buffers, protocol details and raw input events.
- `terminal-model.md`: Cells, reflow, scrollback, selection points, escape replies and links.
- `graphics.md`: Kitty graphics replies, the store and indexed formats, placements, `z` layering and redraw rules.
- `input.md`: Keyboard and mouse encoding into pty bytes.
- `build-and-testing.md`: Cargo features, memory measurement and safe manual testing.

## local

- `local/`: Planning and design docs, not part of the shipped repo.
- `implementation_plan.md`: The Rust rewrite plan: decisions, dependencies, memory rules, milestones, acceptance, risks.
- `task.md`: Milestone checklist for the rewrite.
- `system_architecture.md`: Crate layout, queue-instead-of-callback design, FFI boundary, backend contract, memory decisions.
- `rust_rewrite_baseline.md`: C memory baseline and the Rust results against the 5% gate.
- `bench_rss.sh`: Measures `VmRSS`/`VmHWM` idle, after scrolling and with an image, per backend.
- `send_png.py`: Sends a generated PNG with the kitty graphics protocol for `bench_rss.sh`.