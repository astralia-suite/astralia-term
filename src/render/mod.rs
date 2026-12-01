//! Draws the terminal into a pixman image. Port of `render.c`. The C file's
//! statics (solid fill, boxdraw/placeholder scratch, frame image list, link
//! mask) are `Renderer` fields, reused across frames.
pub mod ffi;
pub mod font;

use astralia::boxdraw::{self, Kind, Spec};
use astralia::term::graphics::{Image, Placement, Z_UNDER_BG};
use astralia::term::grid::{CELL_SPACER, Cell, attr, color};
use astralia::term::{CursorStyle, Term, kitty_placeholder};
use ffi::*;
use font::{Fonts, Style};
use std::ops::RangeInclusive;

const BELL_FLASH_ALPHA: u16 = 0x4000; // opacity of the visual-bell overlay

/// The image a frame is drawn into: `PIXMAN_A8R8G8B8` (premultiplied) when
/// the window supports translucency, else `PIXMAN_X8R8G8B8`.
pub struct Target {
    pub pix: *mut pixman_image_t,
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub data: *mut u8, // the pixels behind pix, stride * height bytes
    /// The previously presented frame, same size and stride (it may be
    /// `data` itself), or null. Copied in when only dirty rows are drawn.
    pub prev: *const u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub struct Renderer {
    pub pad_x: i32,
    pub pad_y: i32,
    pub focused: bool,
    pub blink_off: bool, // cursor hidden during the off phase of blinking
    pub bell_on: bool,   // visual bell flash: overlays the whole frame
    pub bg_alpha: u16,   // default background opacity when the target has alpha

    last_bell_on: bool,
    frame_alpha: u16,
    last_width: i32,
    last_height: i32,
    last_cursor_row: i32,
    last_images_hash: u64, // visible non-virtual placements and their anchors
    force_full: bool,

    solid: *mut pixman_image_t,
    solid_rgb: u32,
    glyph_lut: [u8; 256],
    indexed: [u32; 256], // this frame's colors for f=8/f=16 image pixels
    mask_buf: Vec<u8>,
    placeholder_buf: Vec<u32>,
    frame_images: Vec<(Placement, i32, i32)>, // placement, anchor view row, col; sorted by (z, image id)
    links: Vec<bool>,
    row_cells: Vec<Cell>,
}

/// Premultiplied, as pixman expects for a8r8g8b8 destinations.
fn to_pixman(rgb: u32, alpha: u16) -> pixman_color_t {
    let ch = |shift: u32| (((rgb >> shift) & 0xff) * 257 * alpha as u32 / 0xffff) as u16;
    pixman_color_t {
        red: ch(16),
        green: ch(8),
        blue: ch(0),
        alpha,
    }
}

fn fill_op(
    op: pixman_op_t,
    dst: *mut pixman_image_t,
    rgb: u32,
    alpha: u16,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let c = to_pixman(rgb, alpha);
    let b = pixman_box32_t {
        x1: x,
        y1: y,
        x2: x + w,
        y2: y + h,
    };
    // SAFETY: dst is a live image; c and b outlive the call
    unsafe { pixman_image_fill_boxes(op, dst, &c, 1, &b) };
}

fn fill_alpha(dst: *mut pixman_image_t, rgb: u32, alpha: u16, x: i32, y: i32, w: i32, h: i32) {
    fill_op(PIXMAN_OP_SRC, dst, rgb, alpha, x, y, w, h);
}

fn fill(dst: *mut pixman_image_t, rgb: u32, x: i32, y: i32, w: i32, h: i32) {
    fill_alpha(dst, rgb, 0xffff, x, y, w, h);
}

fn composite(
    src: *mut pixman_image_t,
    mask: *mut pixman_image_t,
    dst: *mut pixman_image_t,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    // SAFETY: all images are live (mask may be NULL)
    unsafe { pixman_image_composite32(PIXMAN_OP_OVER, src, mask, dst, 0, 0, 0, 0, x, y, w, h) };
}

/// Wraps caller-owned pixels in a pixman image, composites it, and drops it.
fn composite_bits(
    format: pixman_format_code_t,
    bits: *mut u32,
    w: i32,
    h: i32,
    stride: i32,
    src: *mut pixman_image_t,
    dst: *mut pixman_image_t,
    x: i32,
    y: i32,
) {
    // SAFETY: bits holds h * stride bytes and outlives the image, which is
    // unreferenced before returning
    unsafe {
        let img = pixman_image_create_bits(format, w, h, bits, stride);
        if img.is_null() {
            return;
        }
        if src.is_null() {
            composite(img, std::ptr::null_mut(), dst, x, y, w, h);
        } else {
            composite(src, img, dst, x, y, w, h);
        }
        pixman_image_unref(img);
    }
}

fn default_fg(t: &Term) -> u32 {
    if t.modes.reverse_video {
        t.default_bg
    } else {
        t.default_fg
    }
}

fn default_bg(t: &Term) -> u32 {
    if t.modes.reverse_video {
        t.default_fg
    } else {
        t.default_bg
    }
}

fn resolve(t: &Term, c: u32, is_fg: bool, bold: bool) -> u32 {
    match color::tag(c) {
        color::PALETTE => {
            let mut idx = (color::value(c) & 0xff) as usize;
            if is_fg && bold && idx < 8 {
                idx += 8; // bold as bright
            }
            t.palette[idx]
        }
        color::RGB => color::value(c),
        _ if is_fg => default_fg(t),
        _ => default_bg(t),
    }
}

fn blend_half(a: u32, b: u32) -> u32 {
    ((a & 0xfefefe) >> 1) + ((b & 0xfefefe) >> 1)
}

fn cell_style(c: &Cell) -> Style {
    match (c.attrs & attr::BOLD != 0, c.attrs & attr::ITALIC != 0) {
        (true, true) => Style::BoldItalic,
        (true, false) => Style::Bold,
        (false, true) => Style::Italic,
        _ => Style::Regular,
    }
}

fn glyph_lut() -> [u8; 256] {
    let gamma = std::env::var("ASTRALIA_GLYPH_GAMMA")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.4);
    let gamma = if gamma > 0.0 { gamma } else { 1.0 };
    std::array::from_fn(|i| (255.0 * (i as f64 / 255.0).powf(1.0 / gamma) + 0.5) as u8)
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    pub fn new() -> Self {
        Renderer {
            pad_x: 0,
            pad_y: 0,
            focused: true,
            blink_off: false,
            bell_on: false,
            bg_alpha: 0xffff,
            last_bell_on: false,
            frame_alpha: 0xffff,
            last_width: 0,
            last_height: 0,
            last_cursor_row: -1,
            last_images_hash: 0,
            force_full: true,
            solid: std::ptr::null_mut(),
            solid_rgb: 0,
            glyph_lut: glyph_lut(),
            indexed: [0; 256],
            mask_buf: Vec::new(),
            placeholder_buf: Vec::new(),
            frame_images: Vec::new(),
            links: Vec::new(),
            row_cells: Vec::new(),
        }
    }

    /// Requests a full redraw on the next frame (resize, font or focus change).
    pub fn invalidate(&mut self) {
        self.force_full = true;
    }

    /// True if the terminal has anything the next frame needs to draw.
    pub fn needed(&self, t: &Term) -> bool {
        if t.modes.sync_updates {
            return false;
        }
        self.force_full
            || self.bell_on != self.last_bell_on
            || t.cursor_dirty
            || t.view_changed
            || t.colors_changed
            || t.selection_changed
            || (0..t.rows).any(|i| t.grid_ref().row_ref(i).dirty)
    }

    /// Solid-color source, reused between glyphs of the same color.
    fn solid(&mut self, rgb: u32) -> *mut pixman_image_t {
        if self.solid.is_null() || self.solid_rgb != rgb {
            let c = to_pixman(rgb, 0xffff);
            // SAFETY: the old image is ours; c outlives the call
            unsafe {
                if !self.solid.is_null() {
                    pixman_image_unref(self.solid);
                }
                self.solid = pixman_image_create_solid_fill(&c);
            }
            self.solid_rgb = rgb;
        }
        self.solid
    }

    /// The cell's foreground, background, background alpha, and whether the
    /// background is the default one (which images below `Z_UNDER_BG` show through).
    fn cell_colors(
        &self,
        t: &Term,
        c: &Cell,
        block_cursor: bool,
        selected: bool,
    ) -> (u32, u32, u16, bool) {
        let mut f = resolve(t, c.fg, true, c.attrs & attr::BOLD != 0);
        let mut b = resolve(t, c.bg, false, false);

        // Only the default background is translucent
        let default_bg_shows = color::tag(c.bg) == color::DEFAULT
            && c.attrs & attr::REVERSE == 0
            && !block_cursor
            && !selected;
        let alpha = if default_bg_shows {
            self.frame_alpha
        } else {
            0xffff
        };

        let swap_or_defaults = |f: &mut u32, b: &mut u32| {
            std::mem::swap(f, b);
            if f == b {
                *f = default_bg(t);
                *b = default_fg(t);
            }
        };
        if c.attrs & attr::REVERSE != 0 {
            std::mem::swap(&mut f, &mut b);
        }
        if selected && !block_cursor {
            swap_or_defaults(&mut f, &mut b);
        }
        if c.attrs & attr::DIM != 0 {
            f = blend_half(f, b);
        }
        if block_cursor && t.cursor_color_set {
            f = b;
            b = t.cursor_color;
        } else if block_cursor {
            swap_or_defaults(&mut f, &mut b);
        }
        if c.attrs & attr::INVISIBLE != 0 {
            f = b;
        }
        (f, b, alpha, default_bg_shows)
    }

    fn draw_decorations(
        &self,
        fonts: &Fonts,
        dst: *mut pixman_image_t,
        c: &Cell,
        fg: u32,
        x: i32,
        y: i32,
        w: i32,
        link: bool,
    ) {
        let mut ul = (c.attrs & attr::UNDERLINE_MASK) >> attr::UNDERLINE_SHIFT;
        if link && ul == 0 {
            ul = 1;
        }
        if ul != 0 {
            let thick = fonts.underline_thickness;
            let uy = (y + fonts.baseline + fonts.underline_pos - thick / 2)
                .min(y + fonts.cell_height - thick);
            fill(dst, fg, x, uy, w, thick);
            if ul == 2 {
                // double; curly/dotted/dashed draw as single for now
                fill(
                    dst,
                    fg,
                    x,
                    (uy + thick * 2).min(y + fonts.cell_height - thick),
                    w,
                    thick,
                );
            }
        }
        if c.attrs & attr::STRIKE != 0 {
            let thick = fonts.strikeout_thickness;
            fill(
                dst,
                fg,
                x,
                y + fonts.baseline + fonts.strikeout_pos - thick / 2,
                w,
                thick,
            );
        }
        if c.attrs & attr::OVERLINE != 0 {
            fill(dst, fg, x, y, w, fonts.underline_thickness);
        }
    }

    /// Light text on dark backgrounds looks thin under plain OVER, so its
    /// coverage goes through a gamma table (`ASTRALIA_GLYPH_GAMMA`, default 1.4).
    fn blit_glyph(
        &mut self,
        fonts: &Fonts,
        dst: *mut pixman_image_t,
        g: &fcft_glyph,
        fg: u32,
        x: i32,
        y: i32,
    ) {
        if g.pix.is_null() {
            return;
        }
        let gx = x + g.x;
        let gy = y + fonts.baseline - g.y;
        // SAFETY: g.pix is a live image owned by fcft's cache
        let format = unsafe { pixman_image_get_format(g.pix) };
        if g.is_color_glyph || format == PIXMAN_A8R8G8B8 {
            composite(g.pix, std::ptr::null_mut(), dst, gx, gy, g.width, g.height);
            return;
        }
        let luma = (((fg >> 16) & 0xff) * 54 + ((fg >> 8) & 0xff) * 183 + (fg & 0xff) * 19) >> 8;
        let solid = self.solid(fg);
        if luma < 128 || format != PIXMAN_A8 {
            composite(solid, g.pix, dst, gx, gy, g.width, g.height);
            return;
        }
        // SAFETY: an a8 image of w x h with stride sstride
        let (w, h, sstride, src) = unsafe {
            (
                pixman_image_get_width(g.pix),
                pixman_image_get_height(g.pix),
                pixman_image_get_stride(g.pix) as usize,
                pixman_image_get_data(g.pix) as *const u8,
            )
        };
        let dstride = (w as usize + 3) & !3;
        self.mask_buf.clear();
        self.mask_buf.resize(dstride * h as usize, 0);
        for yy in 0..h as usize {
            // SAFETY: row yy of the source holds at least w bytes
            let srow = unsafe { std::slice::from_raw_parts(src.add(yy * sstride), w as usize) };
            for (d, &s) in self.mask_buf[yy * dstride..].iter_mut().zip(srow) {
                *d = self.glyph_lut[s as usize];
            }
        }
        composite_bits(
            PIXMAN_A8,
            self.mask_buf.as_mut_ptr().cast(),
            w,
            h,
            dstride as i32,
            solid,
            dst,
            gx,
            gy,
        );
    }

    fn draw_text(
        &mut self,
        fonts: &Fonts,
        t: &Term,
        dst: *mut pixman_image_t,
        c: &Cell,
        fg: u32,
        mut x: i32,
        y: i32,
    ) {
        let style = cell_style(c);
        let Some(chain) = t.composed.get(c.cp) else {
            if let Some(g) = fonts.glyph(c.cp, style) {
                self.blit_glyph(fonts, dst, g, fg, x, y);
            }
            return;
        };
        if let Some(glyphs) = fonts.grapheme(chain.cps(), style) {
            for g in glyphs {
                self.blit_glyph(fonts, dst, g, fg, x, y);
                x += g.advance.x;
            }
            return;
        }
        // No shaping: overlay the marks on the base glyph
        for &cp in chain.cps() {
            if let Some(g) = fonts.glyph(cp, style) {
                self.blit_glyph(fonts, dst, g, fg, x, y);
            }
        }
    }

    fn draw_boxdraw(
        &mut self,
        fonts: &Fonts,
        dst: *mut pixman_image_t,
        spec: &Spec,
        fg: u32,
        x: i32,
        y: i32,
    ) {
        let (cw, ch) = (fonts.cell_width, fonts.cell_height);
        let light = fonts.underline_thickness.max(2); // 1pt, ceil(96/72) = 2px at 96 dpi
        if matches!(spec.kind, Kind::Arc | Kind::Diag) {
            let stride = (cw as usize + 3) & !3;
            self.mask_buf.clear();
            self.mask_buf.resize(stride * ch as usize, 0);
            boxdraw::mask(spec, cw, ch, light, &mut self.mask_buf, stride);
            let solid = self.solid(fg);
            composite_bits(
                PIXMAN_A8,
                self.mask_buf.as_mut_ptr().cast(),
                cw,
                ch,
                stride as i32,
                solid,
                dst,
                x,
                y,
            );
            return;
        }
        for r in boxdraw::rects(spec, cw, ch, light).as_slice() {
            fill_op(
                PIXMAN_OP_OVER,
                dst,
                fg,
                r.alpha as u16 * 257,
                x + r.x,
                y + r.y,
                r.w,
                r.h,
            );
        }
    }

    /// Blits the (row, col)-th cell-sized slice of `plc`'s source rectangle
    /// at (x, y), nearest-neighbor sampled. `img.pixels` is straight alpha
    /// (palette indices resolve through `self.indexed`) and pixman wants
    /// premultiplied.
    fn blit_image_tile(
        &mut self,
        fonts: &Fonts,
        dst: *mut pixman_image_t,
        img: &Image,
        plc: &Placement,
        row: i32,
        col: i32,
        x: i32,
        y: i32,
    ) {
        let (cw, ch) = (fonts.cell_width, fonts.cell_height);
        let s = plc.src;
        let edge =
            |base: i32, len: i32, i: i32, n: i32| base + (len as i64 * i as i64 / n as i64) as i32;
        let (sx0, sx1) = (
            edge(s.x, s.w, col, plc.cols),
            edge(s.x, s.w, col + 1, plc.cols),
        );
        let (sy0, sy1) = (
            edge(s.y, s.h, row, plc.rows),
            edge(s.y, s.h, row + 1, plc.rows),
        );
        let (sw, sh) = (sx1 - sx0, sy1 - sy0);
        if sw <= 0 || sh <= 0 {
            return;
        }

        self.placeholder_buf.clear();
        let bpp = img.bpp as usize;
        for dy in 0..ch {
            let sy = (sy0 + dy * sh / ch) as usize;
            for dx in 0..cw {
                let sx = (sx0 + dx * sw / cw) as usize;
                let i = (sy * img.width as usize + sx) * bpp;
                let (rgb, a) = match img.pixels.get(i..i + bpp) {
                    Some(&[r, g, b, a]) => {
                        ((r as u32) << 16 | (g as u32) << 8 | b as u32, a as u32)
                    }
                    Some(&[idx, a]) => (self.indexed[idx as usize], a as u32),
                    Some(&[idx]) => (self.indexed[idx as usize], 255),
                    _ => (0, 0),
                };
                let pm = |shift: u32| ((rgb >> shift) & 0xff) * a / 255;
                self.placeholder_buf
                    .push(a << 24 | pm(16) << 16 | pm(8) << 8 | pm(0));
            }
        }
        composite_bits(
            PIXMAN_A8R8G8B8,
            self.placeholder_buf.as_mut_ptr(),
            cw,
            ch,
            cw * 4,
            std::ptr::null_mut(),
            dst,
            x,
            y,
        );
    }

    /// Collects the visible placements and returns a hash of them: when it
    /// changes, an image appeared, vanished or moved, and rows it covers
    /// that aren't dirty would keep stale pixels, so the frame is redrawn in
    /// full.
    fn collect_frame_images(&mut self, t: &mut Term) -> u64 {
        self.frame_images.clear();
        let off = t.view_offset;
        let fi = &mut self.frame_images;
        t.each_anchor(-off, t.rows - 1 - off, |p, row, col| {
            fi.push((p.clone(), row + off, col))
        });
        // Lower z first; the lower id first at equal z, as the spec says
        fi.sort_by_key(|(p, _, _)| (p.z, p.image_id));

        let mut h: u64 = 0xcbf29ce484222325; // FNV-1a
        for (p, row, col) in &self.frame_images {
            for v in [p.handle, *row as u32, *col as u32, p.z as u32] {
                for b in v.to_le_bytes() {
                    h = (h ^ b as u64).wrapping_mul(0x100000001b3);
                }
            }
        }
        h
    }

    /// True if a placement with `z` in `zs` covers view row `row_idx`.
    fn row_has_images(&self, row_idx: i32, zs: RangeInclusive<i32>) -> bool {
        self.frame_images
            .iter()
            .any(|(p, row, _)| zs.contains(&p.z) && (0..p.rows).contains(&(row_idx - row)))
    }

    /// Draws this frame's placement slices with `z` in `zs` on view row
    /// `row_idx`; the row's clip region cuts them at the grid edge.
    fn draw_images(
        &mut self,
        fonts: &Fonts,
        t: &mut Term,
        row_idx: i32,
        zs: RangeInclusive<i32>,
        dst: *mut pixman_image_t,
    ) {
        let y = self.pad_y + row_idx * fonts.cell_height;
        let images = std::mem::take(&mut self.frame_images);
        for (plc, row, col) in &images {
            let tile_row = row_idx - row;
            if tile_row < 0 || tile_row >= plc.rows || !zs.contains(&plc.z) {
                continue;
            }
            let Some(img) = t.graphics.get(plc.image_id) else {
                continue;
            };
            for tc in 0..plc.cols.min(t.cols - col) {
                self.blit_image_tile(
                    fonts,
                    dst,
                    img,
                    plc,
                    tile_row,
                    tc,
                    self.pad_x + (col + tc) * fonts.cell_width,
                    y,
                );
            }
        }
        self.frame_images = images;
    }

    /// Resolves a placeholder cell's image, placement and tile and blits it;
    /// does nothing if any of them can't be resolved.
    fn draw_placeholder(
        &mut self,
        fonts: &Fonts,
        t: &mut Term,
        dst: *mut pixman_image_t,
        pc: &kitty_placeholder::PlaceholderCell,
        run: &mut kitty_placeholder::Run,
        c: &Cell,
        x: i32,
        y: i32,
    ) {
        let Some((row, col, msb)) = kitty_placeholder::resolve(run, pc, c.fg, c.ul) else {
            return;
        };
        let image_id = color::value(c.fg) | ((msb as u32 & 0xff) << 24);
        let placement_id = color::value(c.ul);
        let g = &t.graphics;
        let Some(plc) = g
            .placement_get(image_id, placement_id)
            .or_else(|| g.placement_get_any(image_id))
            .cloned()
        else {
            return;
        };
        if plc.cols <= 0 || plc.rows <= 0 || row >= plc.rows || col >= plc.cols {
            return;
        }
        let Some(img) = t.graphics.get(image_id) else {
            return;
        };
        self.blit_image_tile(fonts, dst, img, &plc, row, col, x, y);
    }

    fn draw_row(&mut self, fonts: &Fonts, t: &mut Term, row_idx: i32, dst: *mut pixman_image_t) {
        let (cw, ch) = (fonts.cell_width, fonts.cell_height);
        let y = self.pad_y + row_idx * ch;
        let cols = t.cols;
        let mut cells = std::mem::take(&mut self.row_cells);
        cells.clear();
        cells.extend_from_slice(t.view_row(row_idx).cells());

        let cursor_here =
            t.modes.cursor_visible && !self.blink_off && t.cursor.row + t.view_offset == row_idx;
        let cursor_col = if cursor_here { t.cursor.col } else { -1 };
        let block = cursor_here && t.cursor_style == CursorStyle::Block && self.focused;

        let live_row = row_idx - t.view_offset;
        let (sel_from, sel_to) = t.selection_row_span(live_row).unwrap_or((0, 0));
        let selected = |col: i32| col >= sel_from && col < sel_to;

        self.links.clear();
        self.links.resize(cols as usize, false);
        t.url_row_links(live_row, &mut self.links);

        let (mut hover_from, mut hover_to) = (0, 0);
        let hover = t.link_hover.range;
        if t.link_hover.active && live_row >= hover.start.row && live_row <= hover.end.row {
            hover_from = if live_row == hover.start.row {
                hover.start.col
            } else {
                0
            };
            hover_to = if live_row == hover.end.row {
                hover.end.col + 1
            } else {
                cols
            };
        }

        let mut clip = pixman_region32_t {
            extents: pixman_box32_t {
                x1: 0,
                y1: 0,
                x2: 0,
                y2: 0,
            },
            data: std::ptr::null_mut(),
        };
        // SAFETY: clip is initialized here and finalized at the end of the row
        unsafe {
            pixman_region32_init_rect(&mut clip, self.pad_x, y, (cols * cw) as u32, ch as u32);
            pixman_image_set_clip_region32(dst, &clip);
        }

        // Images below Z_UNDER_BG go over the default background and under
        // every other one: fill the row with the default, draw them, and
        // leave the default-background runs below alone.
        let under_bg = self.row_has_images(row_idx, i32::MIN..=Z_UNDER_BG - 1);
        if under_bg {
            fill_alpha(
                dst,
                default_bg(t),
                self.frame_alpha,
                self.pad_x,
                y,
                cols * cw,
                ch,
            );
            self.draw_images(fonts, t, row_idx, i32::MIN..=Z_UNDER_BG - 1, dst);
        }

        // Backgrounds, merged into runs of equal color
        let (mut run_start, mut run_bg, mut run_alpha, mut run_default) = (0, 0, 0xffff, false);
        for col in 0..=cols {
            let (mut bg, mut alpha, mut is_default) = (0, 0xffff, false);
            if col < cols {
                let c = &cells[col as usize];
                let on_cursor =
                    block && (col == cursor_col || (c.cp == CELL_SPACER && col - 1 == cursor_col));
                (_, bg, alpha, is_default) = self.cell_colors(t, c, on_cursor, selected(col));
            }
            if col == 0 {
                (run_bg, run_alpha, run_default) = (bg, alpha, is_default);
                continue;
            }
            if col == cols || bg != run_bg || alpha != run_alpha || is_default != run_default {
                if !(under_bg && run_default) {
                    fill_alpha(
                        dst,
                        run_bg,
                        run_alpha,
                        self.pad_x + run_start * cw,
                        y,
                        (col - run_start) * cw,
                        ch,
                    );
                }
                (run_start, run_bg, run_alpha, run_default) = (col, bg, alpha, is_default);
            }
        }
        self.draw_images(fonts, t, row_idx, Z_UNDER_BG..=-1, dst);

        // Glyphs and decorations
        let mut run = kitty_placeholder::Run::default();
        let wide = |col: i32| col + 1 < cols && cells[col as usize + 1].cp == CELL_SPACER;
        for col in 0..cols {
            let c = &cells[col as usize];
            if c.cp == CELL_SPACER {
                continue;
            }
            let on_cursor = block && col == cursor_col;
            let (mut fg, ..) = self.cell_colors(t, c, on_cursor, selected(col));
            if col >= hover_from
                && col < hover_to
                && !selected(col)
                && !on_cursor
                && c.attrs & attr::INVISIBLE == 0
            {
                fg = t.link_fg;
            }
            let x = self.pad_x + col * cw;
            let w = if wide(col) { 2 * cw } else { cw };

            if c.attrs & attr::IMAGE != 0 {
                run = Default::default(); // an anchor: drawn by draw_images()
            } else {
                let pc = kitty_placeholder::decode(&t.composed, c.cp);
                if pc.is_placeholder {
                    self.draw_placeholder(fonts, t, dst, &pc, &mut run, c, x, y);
                } else {
                    run = Default::default();
                    if c.attrs & attr::INVISIBLE == 0 {
                        if let Some(spec) = boxdraw::lookup(c.cp) {
                            self.draw_boxdraw(fonts, dst, &spec, fg, x, y);
                        } else if c.cp > ' ' as u32 {
                            self.draw_text(fonts, t, dst, c, fg, x, y);
                        }
                    }
                }
            }
            let link = self.links[col as usize];
            if link || c.attrs & (attr::UNDERLINE_MASK | attr::STRIKE | attr::OVERLINE) != 0 {
                self.draw_decorations(fonts, dst, c, fg, x, y, w, link);
            }
        }

        self.draw_images(fonts, t, row_idx, 0..=i32::MAX, dst);

        // Non-block cursors, and the hollow block when unfocused
        if cursor_here && !block && (0..cols).contains(&cursor_col) {
            let c = &cells[cursor_col as usize];
            let (mut fg, ..) = self.cell_colors(t, c, false, selected(cursor_col));
            if t.cursor_color_set {
                fg = t.cursor_color;
            }
            let x = self.pad_x + cursor_col * cw;
            let w = if wide(cursor_col) { 2 * cw } else { cw };
            match t.cursor_style {
                CursorStyle::Block => {
                    fill(dst, fg, x, y, w, 1);
                    fill(dst, fg, x, y + ch - 1, w, 1);
                    fill(dst, fg, x, y, 1, ch);
                    fill(dst, fg, x + w - 1, y, 1, ch);
                }
                CursorStyle::Underline => {
                    let thick = fonts.underline_thickness.max(2);
                    fill(dst, fg, x, y + ch - thick, w, thick);
                }
                CursorStyle::Bar => fill(dst, fg, x, y, (cw / 8).max(2), ch),
            }
        }

        // SAFETY: clip was initialized above
        unsafe {
            pixman_image_set_clip_region32(dst, std::ptr::null());
            pixman_region32_fini(&mut clip);
        }
        self.row_cells = cells;
    }

    /// Draws what changed into `tgt` and appends the redrawn area to
    /// `damage` (row runs merged). Clears the term's dirty flags.
    pub fn frame(
        &mut self,
        fonts: &Fonts,
        t: &mut Term,
        tgt: &Target,
        damage: &mut Vec<DamageRect>,
    ) {
        /* The flash overlay is baked into the frame, and the next frame
         * copies this one, so both the flash and the frame after it redraw
         * everything. */
        let images_hash = self.collect_frame_images(t);
        self.indexed = t.indexed_colors();
        let full = self.force_full
            || tgt.prev.is_null()
            || tgt.width != self.last_width
            || tgt.height != self.last_height
            || t.colors_changed
            || t.view_changed
            || t.selection_changed
            || self.bell_on
            || self.last_bell_on
            || images_hash != self.last_images_hash;
        if !full && tgt.prev != tgt.data.cast_const() {
            // SAFETY: the backend guarantees both hold stride * height bytes
            unsafe {
                std::ptr::copy_nonoverlapping(
                    tgt.prev,
                    tgt.data,
                    (tgt.stride * tgt.height) as usize,
                )
            };
        }

        // SAFETY: tgt.pix is a live image
        let format = unsafe { pixman_image_get_format(tgt.pix) };
        self.frame_alpha = if format == PIXMAN_A8R8G8B8 {
            self.bg_alpha
        } else {
            0xffff
        };

        if full {
            fill_alpha(
                tgt.pix,
                default_bg(t),
                self.frame_alpha,
                0,
                0,
                tgt.width,
                tgt.height,
            );
            t.grid().mark_all_dirty();
            damage.push(DamageRect {
                x: 0,
                y: 0,
                w: tgt.width,
                h: tgt.height,
            });
        }

        // Dirty flags track live rows; a scrolled-back view redraws everything
        let all_rows = full || t.view_offset > 0;
        if !all_rows {
            let (last, now) = (self.last_cursor_row, t.cursor.row);
            if (0..t.rows).contains(&last) {
                if last != now {
                    // Links on the lines the cursor left and entered switch on/off
                    t.url_mark_line_dirty(last);
                    t.url_mark_line_dirty(now);
                } else {
                    t.grid().row(last).dirty = true;
                }
            }
            t.grid().row(now).dirty = true;
        }

        let ch = fonts.cell_height;
        let width = t.cols * fonts.cell_width;
        let rows = t.rows.min((tgt.height - self.pad_y) / ch);
        for i in 0..t.rows {
            let row = t.grid().row(i);
            let draw = all_rows || row.dirty;
            row.dirty = false;
            if !draw || i >= rows {
                continue;
            }
            self.draw_row(fonts, t, i, tgt.pix);
            if full {
                continue;
            }
            let r = DamageRect {
                x: self.pad_x,
                y: self.pad_y + i * ch,
                w: width,
                h: ch,
            };
            match damage.last_mut() {
                Some(d) if d.x == r.x && d.w == r.w && d.y + d.h == r.y => d.h += ch,
                _ => damage.push(r),
            }
        }

        if self.bell_on {
            fill_op(
                PIXMAN_OP_OVER,
                tgt.pix,
                default_fg(t),
                BELL_FLASH_ALPHA,
                0,
                0,
                tgt.width,
                tgt.height,
            );
        }
        self.last_bell_on = self.bell_on;

        t.cursor_dirty = false;
        t.view_changed = false;
        t.colors_changed = false;
        t.selection_changed = false;
        self.last_cursor_row = t.cursor.row + t.view_offset;
        self.last_width = tgt.width;
        self.last_height = tgt.height;
        self.last_images_hash = images_hash;
        self.force_full = false;
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if !self.solid.is_null() {
            // SAFETY: our own reference
            unsafe { pixman_image_unref(self.solid) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiply() {
        let c = to_pixman(0xff8000, 0x8000);
        assert_eq!(
            (c.red, c.green, c.blue, c.alpha),
            (0x8000, 0x4040, 0, 0x8000)
        );
        assert_eq!(blend_half(0xffffff, 0), 0x7f7f7f);
    }

    /// Draws a frame into a plain pixman image: no fonts needed for a
    /// blank screen plus a box-drawing cell, since only text goes to fcft.
    #[test]
    fn frame_damage_merges_dirty_rows() {
        let mut t = Term::new(4, 3);
        t.feed("\u{2500}\r\n\u{2500}".as_bytes());
        if !font::init() {
            return;
        }
        let Some(fonts) = Fonts::load("monospace:size=10", 96) else {
            return;
        };
        let (w, h) = (4 * fonts.cell_width, 3 * fonts.cell_height);
        let mut px = vec![0u32; (w * h) as usize];
        // SAFETY: px outlives the image
        let pix =
            unsafe { pixman_image_create_bits(PIXMAN_X8R8G8B8, w, h, px.as_mut_ptr(), w * 4) };
        let mut r = Renderer::new();
        let mut damage = Vec::new();
        let data: *mut u8 = px.as_mut_ptr().cast();
        let tgt = Target {
            pix,
            width: w,
            height: h,
            stride: w * 4,
            data,
            prev: std::ptr::null(),
        };
        r.frame(&fonts, &mut t, &tgt, &mut damage);
        assert_eq!(damage, [DamageRect { x: 0, y: 0, w, h }]);
        assert!(
            px.iter().any(|&p| p & 0xffffff == 0xdcdccc),
            "box line drawn in the default fg"
        );

        damage.clear();
        t.feed(b"\x1b[1;1Hx\x1b[2;1Hy");
        let tgt = Target { prev: data, ..tgt };
        r.frame(&fonts, &mut t, &tgt, &mut damage);
        assert_eq!(
            damage,
            [DamageRect {
                x: 0,
                y: 0,
                w,
                h: 2 * fonts.cell_height
            }]
        );
        // SAFETY: our own image
        unsafe { pixman_image_unref(pix) };
        drop(fonts);
        font::fini();
    }
}
