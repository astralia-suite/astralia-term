# Graphics

Kitty graphics commands, image placements and Unicode placeholders. Sources: `src/term/graphics.rs`, `src/term/animation.rs`, `src/term/kitty_placeholder.rs`, `src/term/kitty_diacritics.rs`, `src/term/sixel.rs`.

## Replies

- A command with no image id (`id=0`) must never get a reply, success or error. The client isn't reading, so a reply leaks into the next shell prompt.
- Every failure on a file or shared memory medium must produce the same reply. A distinct error lets a remote program probe which files exist and their size.
- Check PNG and zlib images against the quota from their dimensions before decoding. Decoding first spikes memory far past the 64 MB store limit.
- Echo only implemented keys in `e=` feature-query replies. Clients probe with `f=8` or `z` and use features the reply confirms.
- A successful `a=d` sends no reply, as in kitty. Other replies carry `p=` when the command did, except `a=q`.
- Any `a=d` drops an upload in progress before it runs. Continuation chunks without `q=` keep the first chunk's value.
- An upload over `MAX_FILE_BYTES` of base64 drops its data but stays in progress, so that its last chunk gets the one error and the rest isn't taken for a new upload.

## Files

- `t=t` is refused unless the resolved path is in a temp directory and contains `tty-graphics-protocol`. Reading and deleting both go through a checked descriptor of its directory (`/proc/self/fd/<fd>/<name>`), so a path swapped mid-way can't redirect the delete.
- `t=F` compares the metadata as text, before opening the file and again on the open descriptor. Checking only afterwards would let a program that doesn't know the file make the terminal open it.
- `a=r` always answers `EPERM`. There is no trusted program here to give a read token to, so `e=r` isn't reported as supported either.
- `o=s` and `o=p` go through `ruzstd`. It is given a buffer of exactly the expected size and refuses windows over 8 MB, so a small payload can't claim much memory. It doesn't check checksums itself.
- The release build aborts on a panic, so a decoder that panics on bad data would close the terminal. Fuzz `ruzstd` again before updating it: 0.9.1 took 26 million damaged inputs without a panic.
- Open client-named files with `O_NONBLOCK`. Opening a FIFO without it hangs the terminal.

## Store

- `f=8`/`f=16` images keep their raw palette indices (`Image::bpp` 1 or 2) and resolve them at draw time. Converting to RGBA on receipt quadruples their quota cost and freezes colours that must follow theme changes.
- Eviction picks transient (`N=1`) images with no placement before plain LRU. A placed transient image is still on screen, so evicting it first would blank a visible image.

## Deletes

- Only `d=i`, `n` and `r` may remove virtual placements. The other targets work on what is on screen, and virtual ones are not.
- `ESC[2J`, `ESC[3J` and clearing the alternate screen also free images that lose their last placement, as in kitty. Images that were never placed stay.
- An `Image::anonymous` image is freed with its last placement, whatever removed it. No command can place it again.
- `d=r` skips `Image::anonymous` images. Their internal ids are unknown to the client but can fall inside its range.

## Animation

- Frames are stored as transmitted, a rectangle over a base frame or color. Storing every frame in full would exhaust the 64 MB quota with a short GIF. `Animation::bytes` also counts the rendered current frame.
- `Image::pixels` always holds the current frame, so drawing code needs no knowledge of frames.
- Editing, composing onto or deleting a frame first renders the frames based on it (`render_all`), so they keep their look. kitty changes them along with an edited base frame.
- `Image::drawn` records the rows an image was drawn on, and `Store::animate` takes it when it shows a new frame. An animation therefore only moves on once its last frame was drawn, and one that is scrolled out, hidden or held back by a synchronized update stops without a timer.
- Draw images through `Store::draw`, which records the row. `Store::redraw_all` must run before a full redraw, or images that are gone still count as visible.
- A new frame marks `Store::stale_rows`, not `Store::dirty`, so only the rows of the image are redrawn.
- `f=8` and `f=16` images are never animated.

## Placements

- `yazi` sends `a=T,U=1,t=s` with no `c=` or `r=`. A sizeless virtual placement must default from image and cell size, or its preview is blank.
- A non-virtual placement stores its own screen, row and column. Text and erasing never touch it, except `ESC[2J`; `ESC[3J` drops the ones entirely in the scrollback. `IL`/`DL` don't move images either, as in kitty.
- Every grid scroll that images follow must go through `Term::scroll_images`. Placement rows are live rows, so a missed call leaves images behind.
- Margin clipping is kept as whole rows in `Placement::clip`, not by cutting `src`. Source pixels would round on every scroll.
- `Placement::fit` always starts from the size keys and the cell size at creation. Rescaling the current size would add up rounding errors.
- With `C=1` nothing scrolls, and an image past the last row is cut off. Otherwise `Term::place` scrolls first and adds the placement after, so its own scrolling can't move or clip it.
- `Grid::resize` tracks images apart from the cursor points: they may lie outside the grid, and must neither lengthen a line nor keep blank rows. The alternate screen's images follow its text, which moves up if the cursor would end up below the new size.
- A placeholder run wrapped by a resize goes on inheriting from the row above (`kitty_placeholder::run_before`).
- Placeholders show the whole image, letterboxed, and ignore `x`, `y`, `w`, `h`, `X` and `Y`.
- A relative placement (`P=`) stores its parent and an offset. Its own row and column are only where it was created, so anything that asks where an image is must use `Store::locate` or `Term::displayed_images`, and code that moves images must skip it (`is_root_on`).
- Parents are referred to by `Placement::uid`, since `p=` can be missing or repeated. Replacing a placement keeps its `uid`, so its children stay attached.
- Children go with their parent, and their images are freed with their last placement even for a lowercase delete, as the spec says.
- `ETOODEEP` counts the levels of children below a placement too. kitty only counts those above, which lets chains grow past the limit by giving a parent a new parent.
- A child of a virtual placement is hidden while there are no placeholders for it. Deletes then go by where it was created, as in kitty.
- Text can move placeholders, and with them relative images, without setting `Store::dirty`. The renderer therefore also redraws fully when the frame's image list changed.
- `Store::dirty` forces a full redraw. Images cover rows that aren't dirty, so they would go stale. Set it on any change to what is displayed.
- `draw_row` draws non-virtual images in three `z` passes. Below `Z_UNDER_BG` (`INT32_MIN / 2`), they go after a default-background prefill, and only non-default background runs are filled over them. From there to `-1`, they go after backgrounds and before glyphs. `0` and above go after glyphs. Placeholder (`U=1`) images are drawn as text and ignore `z`, as in kitty.
- Frame images are sorted by `(z, image_id)`.
