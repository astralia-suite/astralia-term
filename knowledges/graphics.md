# Graphics

Kitty graphics commands, image placements and Unicode placeholders. Sources: `src/term/graphics.rs`, `src/term/kitty_placeholder.rs`, `src/term/kitty_diacritics.rs`, `src/term/sixel.rs`.

## Replies

- A command with no image id (`id=0`) must never get a reply, success or error. The client isn't reading, so a reply leaks into the next shell prompt.
- Every failure on a file or shared memory medium must produce the same reply. A distinct error lets a remote program probe which files exist and their size.
- Check PNG and zlib images against the quota from their dimensions before decoding. Decoding first spikes memory far past the 64 MB store limit.
- Echo only implemented keys in `e=` feature-query replies. Clients probe with `f=8` or `z` and use features the reply confirms.

## Store

- `f=8`/`f=16` images keep their raw palette indices (`Image::bpp` 1 or 2) and resolve them at draw time. Converting to RGBA on receipt quadruples their quota cost and freezes colours that must follow theme changes.
- Eviction picks transient (`N=1`) images with no placement before plain LRU. A placed transient image is still on screen, so evicting it first would blank a visible image.

## Placements

- `yazi` sends `a=T,U=1,t=s` with no `c=` or `r=`. A sizeless virtual placement must default from image and cell size, or its preview is blank.
- A non-virtual image lives in one `attr::IMAGE` anchor cell; erasing that cell removes the whole image. The anchor moves with text, whereas tile cells tore images on reflow.
- `Renderer::frame()` redraws in full whenever the visible placement hash changes. Image pixels span rows the anchor's row doesn't dirty, so they would go stale.
- `draw_row` draws non-virtual images in three `z` passes. Below `Z_UNDER_BG` (`INT32_MIN / 2`), they go after a default-background prefill, and only non-default background runs are filled over them. From there to `-1`, they go after backgrounds and before glyphs. `0` and above go after glyphs. Placeholder (`U=1`) images are drawn as text and ignore `z`, as in kitty.
- Frame images are sorted by `(z, image_id)`, and `z` is part of the placement hash. A `z` change at the same anchor must still force the full redraw.
