# Rendering

Frame pacing, CPU drawing, glyphs and scale changes. Sources: `src/render/mod.rs`, `src/render/ffi.rs`, `src/render/font.rs`, `src/render/boxdraw.rs`, `src/main.rs`.

## Frame pacing

- Draw only when `frame_ready && Renderer::needed()`. That caps output at one frame per display refresh regardless of pty throughput.
- `get_buffer()` returning `None` just skips the frame. All buffers busy is normal, and the next wakeup retries.
- While mode `2026` is set, `needed()` returns false; a 150 ms timer ends it. A client that never resets it would otherwise freeze the display.

## Drawing

- Only the default background is translucent, and fills are premultiplied. Explicit backgrounds stay opaque, and unpremultiplied colors glow on `a8r8g8b8` buffers.
- Draw `U+2500..U+259F` procedurally via `boxdraw`, never from font glyphs. Font glyphs stop short of the cell edge, so stacked rows show gaps.
- Every visual-bell frame and the one after it must be a full redraw. The overlay is baked into the buffer, and the next frame copies it.
- Glyph alpha of light-on-dark text is remapped in `blit_glyph`, not blended straight. `ASTRALIA_GLYPH_GAMMA`, default `1.4`, thickens strokes; color glyphs and `boxdraw` masks skip it.
- A frame without images allocates nothing: scratch masks, tiles and row copies are `Renderer` fields. `pixman` images over them are created and unreferenced per blit.

## Fonts

- `fcft` glyphs belong to its cache; `Fonts::glyph()` borrows them for the `Fonts`' lifetime. Never free one, and drop every `Fonts` before `font::fini()`.

## Scale changes

- Rescale `App::width`/`height` before reloading fonts on a scale change. Otherwise the grid reflows to the new cell size and back, losing alternate-screen content.
