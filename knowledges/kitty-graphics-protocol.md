# Terminal graphics protocol

The goal of this specification is to create a flexible and performant protocol that allows the program running in the terminal, hereafter called the client, to render arbitrary pixel (raster) graphics to the screen of the terminal emulator.

The major design goals are:
- Should not require terminal emulators to understand image formats.
- Should allow specifying graphics to be drawn at individual pixel positions.
- The graphics should integrate with the text, in particular it should be possible to draw graphics below as well as above the text, with alpha blending.
- Clean, robust, and extensible escape code design.
- As few roundtrips as possible between the terminal emulator and the client.
- Support for animations and persistence.

---

## Getting the window size

To properly size images to the terminal, a program often needs to know the window size in pixels and cells.

This can be done using the `TIOCGWINSZ` ioctl:

```c
#include <sys/ioctl.h>
#include <stdio.h>

int main(int argc, char **argv) {
    struct winsize sz;
    ioctl(0, TIOCGWINSZ, &sz);
    printf("number of rows: %i, number of columns: %i, screen width: %i, screen height: %i\n",
           sz.ws_row, sz.ws_col, sz.ws_xpixel, sz.ws_ypixel);
    return 0;
}
```

You can also use the `CSI t` escape code to get the screen size:
- Send `\x1b[14t` to `STDOUT`, and kitty will reply on `STDIN` with `\x1b[4;<height>;<width>t` where height and width are the window dimensions in pixels.
- A more precise variant is `\x1b[16t`, which replies with cell pixel dimensions (`\x1b[6;<height>;<width>t`).

---

## A minimal example

A minimal script (POSIX sh / Python snippet) to display PNG images using the graphics escape code:

```python
#!/usr/bin/env python3
import sys
from base64 import standard_b64encode

def serialize_gr_command(cmd, payload=b""):
    cmd = ','.join(f'{k}={v}' for k, v in cmd.items())
    ans = []
    w = ans.append
    w(b'\033_G')
    w(cmd.encode('ascii'))
    if payload:
        w(b';')
        w(payload)
    w(b'\033\\')
    return b''.join(ans)

def write_chunked(cmd, data):
    data = standard_b64encode(data)
    while data:
        chunk, data = data[:4096], data[4096:]
        m = 1 if data else 0
        cmd['m'] = m
        sys.stdout.buffer.write(serialize_gr_command(cmd, chunk))
        sys.stdout.buffer.flush()
        cmd.clear()

if __name__ == '__main__':
    with open(sys.argv[1], 'rb') as f:
        write_chunked({'a': 'T', 'f': 100}, f.read())
```

---

## The graphics escape code

All graphics escape codes are APC (Application Programming Command) sequences of the form:

```text
ESC _ G <control data> ; <payload> ESC \
```

- **`ESC _ G`** (`\x1b_G`): Introduces the graphics command.
- **`<control data>`**: A comma-separated list of `key=value` pairs configuring the command.
- **`;`**: Separates control headers from the payload.
- **`<payload>`**: Base64-encoded binary image or chunk data.
- **`ESC \`** (`\x1b\\`): String Terminator (ST).

Most terminal emulators safely ignore unknown APC sequences.

---

## Transferring pixel data

### Supported Formats (`f`)
- **`f=24`**: 24-bit RGB (3 bytes per pixel).
- **`f=32`**: 32-bit RGBA (4 bytes per pixel, default).
- **`f=100`**: PNG format (direct compressed container data).
- **`f=8`**: Palette indices, 1 byte per pixel, fully opaque, drawn with the terminal's current colors (kitty `0.50.0`).
- **`f=16`**: Palette index plus alpha, 2 bytes per pixel (kitty `0.50.0`).
- Indices 0–247 are the 256-color palette. 248 is the default background (always opaque), 249 the default foreground, 250/251 the selection background/foreground, 252/253 the cursor and cursor-text colors, 254 the hovered-URL color, and 255 is reserved (default foreground). A selection or cursor color that is taken from the cell falls back to the default foreground for 250/252 and the default background for 251/253. Animation is never allowed on these formats.

### Usage hints (`N`)
- **`N=1`**: Transient. The terminal may evict the image's data first when it has no visible placement and storage is short. It is set at transmission and has no effect on placement commands.

### Chunked Transmission (`m`)
For large payloads, data is broken into chunks of up to 4096 base64-encoded bytes:
- **`m=1`**: More data follows for this image.
- **`m=0`**: Last chunk of the payload.
- Only the first chunk has the full control data. Later ones have `m`, optionally `q`, and `a=f` when they belong to an animation frame.
- Every chunk but the last has a multiple of 4 bytes. Any delete command aborts an unfinished upload.

### Compression (`o`)
- **`o=z`**: Data is compressed using zlib / DEFLATE. PNG data then also needs its size in `S`.
- **`o=s`**: Pixels compressed with Zstandard (kitty `1.0.0`). Not for `f=100`.
- **`o=p`**: Like `o=s`, after the planar filter (kitty `1.0.0`). Only for `f=24` and `f=32`. The filter subtracts green from red and blue, splits the pixels into one plane per channel, then subtracts from each byte the one in the row above.
- Zstandard windows should not exceed 8 MB, and the result must be exactly the size given by `s` and `v`.

### Transmission Medium (`t`)
- **`t=d`**: Direct in-band transfer via terminal escape sequence payload (default).
- **`t=f`**: A regular file path on disk (must be readable by the terminal process).
- **`t=F`**: A verified file (kitty `1.0.0`). The payload is `size:mtime:ctime:inode:path`, with the times in nanoseconds. All four values must match exactly, before the file is opened and once it is open.
- **`t=t`**: A temporary file that the terminal will delete after reading. Its resolved path must be in a temporary directory and contain `tty-graphics-protocol`.
- **`t=s`**: POSIX shared memory object (`shm_open`). Names without a leading `/` must be accepted and passed through unmodified.

Every failure to read an image file or shared memory object must produce one identical error, so that replies reveal nothing about files the client cannot read.

### Feature queries (`e`)
A query action with `e=<action>` asks which features are supported, for example `a=q,i=31,e=T,U=1`. The reply has `e` when the action is supported, plus every queried key with a non-default value that is supported for it, such as `i=31,e=T,U=1;OK`. `a`, `i`, `I`, `m` and `q` are never echoed. The query needs `i`, transmits no data, and does not affect a chunked transfer in progress.

---

## Displaying images on screen

### Controlling displayed image layout
- **Position**: Images are placed at the current cursor position starting at the top-left of the cell.
- **Source rectangle**: `x`, `y`, `w` and `h` select the part of the image to show, in pixels.
- **Placement id (`p`)**: Placing an image again with the same `i` and `p` replaces the placement.
- **Offsets**: Extra pixel offsets inside the starting cell can be specified with `X=<pixels>` and `Y=<pixels>`.
- **Dimensions (`c`, `r`)**: Specify dimensions in character cells (`c` columns, `r` rows):
  - Without either, the image is shown at its size in pixels.
  - If only one of `c` or `r` is provided, the other dimension is computed based on source aspect ratio.
  - If both are specified, the image is stretched to fill them. Only Unicode placeholder images are letterboxed.
- **Sampling (`k`)**: `0` is linear filtering (default), `1` is linear without blending in pixels outside the source rectangle, `2` is nearest neighbor.
- **Cursor**: It moves to after the image, unless `C=1` is given or the placement is virtual or relative.
- **Z-Index (`z`)**: Controls stacking order:
  - `z >= 0`: Placed over text.
  - `z < 0`: Placed under text (allows transparent graphics behind terminal characters).
  - `z < -1,073,741,824` (`INT32_MIN / 2`): Rendered beneath non-default background colors.
  - Overlapping images with the same `z` stack by image id, lower id below.

### Unicode placeholders
A virtual placement (`U=1`) isn't shown itself. The text shows it instead, with the character `U+10EEEE`: the foreground color holds the image id, the underline color the placement id, and combining diacritics the row, the column and the highest byte of the image id. Omitted diacritics are inherited from the cell to the left. Such images move, wrap and scroll with the text. The image is centered in the placement's cells, as large as fits.

### Relative placements
- **`P`, `Q`**: Image id and placement id of the parent. The placement moves with its parent and is deleted with it, along with its image if that has no other placements.
- **`H`, `V`**: Offset from the parent's top left cell, in columns and rows. Can be negative.
- The parent can be relative itself, in chains of at least 8, or virtual. A virtual parent is where its placeholders are: at their smallest row and smallest column.
- Errors: `ENOPARENT` (no such parent), `ECYCLE`, `ETOODEEP`, and `EINVAL` for a virtual placement with a parent.

### Scrolling, erasing and resizing
- Images scroll with the text. Inside scroll margins, only images entirely within them move, and they are clipped there.
- Text and erasing don't affect images, except that `ESC[2J` and a reset delete them.
- When the screen is resized and its text is wrapped again, a placement moves with the cell its top left corner is in. It keeps its size in cells. Where text isn't wrapped again, as on the alternate screen, placements don't move.
- An image that would be cut off at the right edge by a resize is moved left to fit, if its rows have no text. It returns when there is room.
- When the cell size changes, placements stay in their cells: those with `c` or `r` keep them, others are scaled to cover no more cells than before.

---

## Actions and Control Data (`a`)

Actions are case-sensitive: `t` and `T` differ, and the others have no uppercase form.

| Action (`a`) | Description |
| :--- | :--- |
| **`t`** | Transmit image data without displaying it (default). |
| **`T`** | Transmit image data and display it. |
| **`q`** | Query terminal support for graphics protocol / formats. |
| **`d`** | Delete images or placements from memory and screen. |
| **`p`** | Place an already transmitted image onto the screen. |
| **`f`** | Transmit animation frame. |
| **`a`** | Control animation playback. |
| **`c`** | Compose a part of one animation frame onto another. |
| **`r`** | Read image data (kitty `1.0.0`). Needs a token from the terminal, otherwise the answer is `EPERM`. |

---

## Deleting images (`a=d`)

Deletion criteria are controlled via the `d` parameter. Apart from `f`, lowercase values delete placements only. Uppercase ones also free images that thereby have none left. A successful delete gets no reply.

| Value of `d` | Meaning |
| :--- | :--- |
| **`a` / `A`** | Delete all placements visible on screen. |
| **`i` / `I`** | Delete by image ID specified with the `i` key (or specific placement via `p`). |
| **`n` / `N`** | Delete newest image with number specified via `I`. |
| **`f` / `F`** | Delete the animation frame given by `r`. `F` deletes the image if it has a single frame. |
| **`c` / `C`** | Delete all placements intersecting the current cursor position. |
| **`p` / `P`** | Delete placements intersecting cell coordinates `(x, y)`. |
| **`q` / `Q`** | Delete placements intersecting cell `(x, y)` with matching `z`-index. |
| **`r` / `R`** | Delete images whose ID is in the range `x <= id <= y`. |
| **`x` / `X`** | Delete placements intersecting a given column `x`. |
| **`y` / `Y`** | Delete placements intersecting a given row `y`. |
| **`z` / `Z`** | Delete placements matching a specific `z`-index. |

---

## Animation

The image itself is frame 1. Frame numbers start from 1. Animation is not possible for `f=8` and `f=16` images.

- **Frames (`a=f`)**: Pixels are sent as for images, for the `s` x `v` rectangle at `x`, `y`.
  - `r` is the frame to edit. Without it, or if it is past the last, a new frame is added.
  - `c` is the frame a new one is drawn over. Without it, that is the color `Y`, as `0xRRGGBBAA`, transparent by default.
  - `X=1` replaces pixels instead of blending them.
  - `z` is the gap until the next frame in milliseconds, `40` by default. A negative one makes the frame gapless: it is skipped.
  - The reply has the number of the frame in `r`.
- **Playback (`a=a`)**: Gets no reply unless it fails.
  - `s=1` stops, `s=2` runs but waits for new frames after the last one, `s=3` runs in a loop.
  - `v=1` loops forever, and a larger `v` loops `v - 1` times.
  - `c` shows a frame. `r` with `z` sets the gap of a frame, which the first one lacks.
- **Composing (`a=c`)**: Draws the `w` x `h` rectangle at `X`, `Y` in frame `r` at `x`, `y` in frame `c`. `C=1` replaces pixels instead of blending them.
  - `ENOENT` means there is no such image or frame. `EINVAL` means a rectangle is out of bounds, or both overlap in the same frame.

---

## Image persistence and storage quotas

- Terminals should have a quota for image data that fits at least a few full screens. When a new image exceeds it, older ones are deleted, preferably those without placements.
- Images stay in the scrollback, and are dropped when their last row leaves it.
