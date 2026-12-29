# `astralia-term` developing conventions

## Language

- Rust, edition 2024, one crate: the library `astralia` (`src/lib.rs`) and the binary (`src/main.rs`).
- No GPU/OpenGL path; all rendering is CPU-side through `pixman`.
- No AVX or anything newer than SSE4.2. Builds use rustc's default generic x86-64 target, with no `target-cpu` override.

## Safety

- The library carries `#![forbid(unsafe_code)]`. Parser, terminal model, graphics, input encoding and `boxdraw` stay safe Rust.
- `unsafe` lives only in the binary: FFI (`fcft`, `pixman`), syscalls (`epoll`, pty, `mmap`) and the backends. Every `unsafe` block gets a `// SAFETY:` line.
- No panics on input from the pty or the display. Index untrusted data with `get()`; `panic = "abort"` would kill the terminal.

## Commenting

- Comments are sparse: `///` for item docs, `//` for one-liners, `/* */` only for comments spanning several lines.
- Allowed:
  - A doc comment on a public item when the name alone doesn't say it (e.g. `/// Returns false when the display connection is gone`).
  - Comments that group constants or tables (e.g. `// DEC special graphics, 0x5f..0x7e`).
  - Section dividers inside long files (e.g. `// ---- clipboard ----`).
  - A short "why" where the code would otherwise look wrong.
  - License/attribution notices for code taken from foot.
- No comments narrating what the next line does, and no mentions of past fixes.

## Formatting

- Command: `cargo fmt` with rustfmt's defaults (there is no `rustfmt.toml`). Its output is authoritative; run it on every change.
- Generated modules (`width_table`, `kitty_diacritics`, `kitty_keys`) carry `#[rustfmt::skip]` on their `mod` declaration and are never edited by hand.

## File structure

- `src/` is grouped by subsystem into `core/`, `vt/`, `term/`, `input/`, `render/`, `backend/`. Tests are `#[cfg(test)] mod tests` inside the module they cover; `src/term/tests.rs` holds the terminal's.
- The library (`core/{width_table,base64,palette_file,log}`, `vt`, `term`, `input`, `render/boxdraw.rs`) must stay free of display, font and pty dependencies.
- The binary declares `core/event_loop.rs` and `core/pty.rs` with `#[path]`, so they sit beside the library's `core` files but outside its `forbid(unsafe_code)`.
- `Term` never calls its host. Replies queue in `Term::replies` and requests in `Term::events`, and `main.rs` drains both after every `feed()`.
- Backends talk to the rest of the program only through `src/backend/mod.rs`: `Backend` methods and `BackendEvent`s. Nothing outside `backend/` uses `wayland-client` or `x11rb`.
- `main.rs` wires subsystems together and owns no terminal, rendering or protocol logic.

## Logging

- Log with `log_err!`/`log_warn!`/`log_info!`/`log_dbg!`, passing the module name first (e.g. `log_err!("pty", ...)`). In the binary they are `astralia::log_*!`.

## Dependencies

- Allowed: `libc`, `miniz_oxide`, `ruzstd`, `png`, `xkbcommon`, `wayland-client` and `wayland-protocols` (feature `wayland`), `x11rb` (feature `x11`), and the system libraries `fcft`, `pixman`, `libxkbcommon`, `libxcb` through FFI.
- `fcft` and `pixman` bindings are hand-written in `src/render/ffi.rs`, with no `bindgen`. Add a function there only when it's called.
- Ruled out: `winit`, `softbuffer`, `smithay-client-toolkit`, `tokio`/`async-io`, `calloop`, `image`, `fontdue`/`swash`, `vte`, and any GPU path.
- Code copied or adapted from foot keeps its MIT copyright notice.

## Testing

- `./build.sh` builds the release binary; `./build.sh test` runs `cargo test --release`.
- Each change ends with `cargo test` passing and `cargo build --release` producing no warnings.
