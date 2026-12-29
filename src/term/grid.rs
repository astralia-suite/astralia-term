use std::ops::Range;

/// Colors: tag in the top byte, value in the low 24 bits. An all-zero color
/// is the default fg/bg, so a zeroed cell is a blank default cell.
pub mod color {
    pub const DEFAULT: u32 = 0;
    pub const PALETTE: u32 = 1;
    pub const RGB: u32 = 2;

    pub const fn tag(c: u32) -> u32 {
        c >> 24
    }
    pub const fn value(c: u32) -> u32 {
        c & 0xffffff
    }
    pub const fn make(tag: u32, v: u32) -> u32 {
        tag << 24 | (v & 0xffffff)
    }
}

pub mod attr {
    pub const BOLD: u16 = 1 << 0;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    // 3 bits: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed
    pub const UNDERLINE_SHIFT: u16 = 3;
    pub const UNDERLINE_MASK: u16 = 7 << 3;
    pub const BLINK: u16 = 1 << 6;
    pub const REVERSE: u16 = 1 << 7;
    pub const INVISIBLE: u16 = 1 << 8;
    pub const STRIKE: u16 = 1 << 9;
    pub const OVERLINE: u16 = 1 << 10;
    /// Cell is inside an OSC 8 hyperlink: `tile_row`/`tile_col` hold the link
    /// handle (high/low byte).
    pub const LINK: u16 = 1 << 12;
}

/// Second half of a double-width character; outside the Unicode range.
pub const CELL_SPACER: u32 = 0x110000;

/// Kitty keyboard protocol progressive-enhancement flags (`CSI ... u`).
pub mod kitty_kbd {
    pub const DISAMBIGUATE: u8 = 1 << 0;
    pub const REPORT_EVENT: u8 = 1 << 1;
    pub const REPORT_ALTERNATE: u8 = 1 << 2;
    pub const REPORT_ALL: u8 = 1 << 3;
    pub const REPORT_ASSOCIATED: u8 = 1 << 4;
    pub const REPORT_SERIAL: u8 = 1 << 5;
    pub const SUPPORTED: u8 = DISAMBIGUATE
        | REPORT_EVENT
        | REPORT_ALTERNATE
        | REPORT_ALL
        | REPORT_ASSOCIATED
        | REPORT_SERIAL;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cell {
    pub cp: u32,
    pub fg: u32,
    pub bg: u32,
    pub ul: u32, // underline color (SGR 58/59)
    pub attrs: u16,
    pub tile_row: u8, // LINK: hyperlink handle
    pub tile_col: u8,
}
const _: () = assert!(size_of::<Cell>() == 20, "Cell must be 20 bytes");

impl Cell {
    pub const BLANK: Cell = Cell {
        cp: 0,
        fg: 0,
        bg: 0,
        ul: 0,
        attrs: 0,
        tile_row: 0,
        tile_col: 0,
    };

    /// Handle of the link a cell carries, 0 for none.
    pub fn link(&self) -> u16 {
        if self.attrs & attr::LINK == 0 {
            return 0;
        }
        (self.tile_row as u16) << 8 | self.tile_col as u16
    }

    /// Writes `handle` into a cell being created; 0 leaves it link-free.
    pub fn set_link(&mut self, handle: u16) {
        if handle == 0 {
            return;
        }
        self.attrs |= attr::LINK;
        self.tile_row = (handle >> 8) as u8;
        self.tile_col = handle as u8;
    }
}

#[derive(Default, Debug)]
pub struct Row {
    /// `None` until first touched; otherwise exactly `cols` long.
    pub cells: Option<Box<[Cell]>>,
    /// Cells clipped off the right edge by a resize, restored on widening;
    /// dropped by `fill()` and row reuse. Boxed: rare, keeps `Row` at 32 bytes.
    pub overflow: Option<Box<Vec<Cell>>>,
    pub dirty: bool,
    pub wrapped: bool, // line continues on the next row (soft wrap)
}

impl Row {
    fn alloc(cols: usize) -> Box<[Cell]> {
        vec![Cell::BLANK; cols].into_boxed_slice()
    }

    /// The cells; the row must have been touched through `Grid::row()`.
    pub fn cells(&mut self) -> &mut [Cell] {
        self.cells.as_deref_mut().expect("row not allocated")
    }

    /// Fill cells `[from, to)` with `blank` and mark the row dirty. Also drops
    /// the overflow: hidden text must not reappear after an erase.
    pub fn fill(&mut self, from: usize, to: usize, blank: Cell) {
        self.overflow = None;
        if let Some(c) = self.cells.as_deref_mut() {
            c[from..to].fill(blank);
        }
        self.dirty = true;
    }

    fn overflow_len(&self) -> usize {
        self.overflow.as_ref().map_or(0, |o| o.len())
    }

    // Cell i of the cells followed by the overflow
    fn src_cell(&self, old_cols: usize, i: usize) -> Cell {
        if i < old_cols {
            return self.cells.as_ref().map_or(Cell::BLANK, |c| c[i]);
        }
        self.overflow.as_ref().unwrap()[i - old_cols]
    }

    // Index of the last non-blank cell, plus one
    fn used(&self, cols: usize) -> usize {
        self.cells.as_ref().map_or(0, |c| {
            c[..cols]
                .iter()
                .rposition(|c| *c != Cell::BLANK)
                .map_or(0, |i| i + 1)
        })
    }

    fn has_text(&self, cols: usize) -> bool {
        self.overflow.is_some() || self.used(cols) > 0
    }

    // Cells plus overflow length, or the used length without overflow
    fn content_len(&self, old_cols: usize) -> usize {
        if self.overflow.is_some() {
            old_cols + self.overflow_len()
        } else {
            self.used(old_cols)
        }
    }
}

/// A position in visible-row coordinates, tracked through `Grid::resize()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridPoint {
    pub row: i32,
    pub col: i32,
}

/// Kitty keyboard protocol flags stack; normal and alt screens each have
/// their own. All-zero (the RIS default) means the protocol is off.
#[derive(Clone, Copy, Debug, Default)]
pub struct KittyKbdStack {
    pub flags: [u8; 8],
    pub idx: usize,
}

const MAX_POINTS: usize = 4;

#[derive(Default)]
pub struct Grid {
    pub cols: i32,
    pub rows: i32,
    pub num_lines: i32, // ring capacity: rows + scrollback
    pub offset: i32,    // ring index of visible row 0
    pub scrollback_used: i32,
    lines: Vec<Row>,
    pub kitty_kbd: KittyKbdStack,
}

impl Grid {
    pub fn new(cols: i32, rows: i32, scrollback: i32) -> Self {
        let num_lines = rows + scrollback;
        Grid {
            cols,
            rows,
            num_lines,
            lines: (0..num_lines).map(|_| Row::default()).collect(),
            ..Default::default()
        }
    }

    fn idx(&self, r: i32) -> usize {
        (self.offset + r).rem_euclid(self.num_lines) as usize
    }

    /// Row `r` without allocating (0-based; down to `-scrollback_used` for history).
    pub fn row_ref(&self, r: i32) -> &Row {
        &self.lines[self.idx(r)]
    }

    /// Row `r`, allocating its cells on first use.
    pub fn row(&mut self, r: i32) -> &mut Row {
        let cols = self.cols as usize;
        let i = self.idx(r);
        let row = &mut self.lines[i];
        if row.cells.is_none() {
            row.cells = Some(Row::alloc(cols));
            row.dirty = true;
        }
        row
    }

    /// Row `r`'s cells, allocating on first use.
    pub fn cells(&mut self, r: i32) -> &mut [Cell] {
        self.row(r).cells()
    }

    /// True if live rows `rows` hold no text, other than spaces.
    pub fn is_blank(&self, rows: Range<i32>) -> bool {
        (rows.start.max(-self.scrollback_used)..rows.end.min(self.rows)).all(|r| {
            let cells = self.row_ref(r).cells.as_deref().unwrap_or(&[]);
            cells.iter().all(|c| c.cp == 0 || c.cp == ' ' as u32)
        })
    }

    pub fn mark_all_dirty(&mut self) {
        for r in 0..self.rows {
            let i = self.idx(r);
            self.lines[i].dirty = true;
        }
    }

    fn reset_row(&mut self, r: i32, blank: Cell) {
        let cols = self.cols as usize;
        let row = self.row(r);
        row.fill(0, cols, blank);
        row.wrapped = false;
    }

    /// Scroll rows `[top, bottom]` (inclusive) up by `n`. New rows are filled
    /// with `blank`. A full-screen scroll pushes lines into scrollback;
    /// returns the number of lines pushed.
    pub fn scroll_up(&mut self, top: i32, bottom: i32, n: i32, blank: Cell) -> i32 {
        let height = bottom - top + 1;
        if n <= 0 || height <= 0 {
            return 0;
        }
        let n = n.min(height);

        if top == 0 && bottom == self.rows - 1 {
            // Rotate the ring; the old top rows become scrollback
            self.offset = (self.offset + n) % self.num_lines;
            self.scrollback_used = (self.scrollback_used + n).min(self.num_lines - self.rows);
            for r in self.rows - n..self.rows {
                self.reset_row(r, blank);
            }
            self.mark_all_dirty();
            return if self.num_lines > self.rows { n } else { 0 };
        }

        // Rotate rows inside the region (cells move, no copy)
        for r in top..=bottom - n {
            let (a, b) = (self.idx(r), self.idx(r + n));
            self.lines.swap(a, b);
            self.lines[a].dirty = true;
        }
        for r in bottom - n + 1..=bottom {
            self.reset_row(r, blank);
        }
        0
    }

    pub fn scroll_down(&mut self, top: i32, bottom: i32, n: i32, blank: Cell) {
        let height = bottom - top + 1;
        if n <= 0 || height <= 0 {
            return;
        }
        let n = n.min(height);
        for r in (top + n..=bottom).rev() {
            let (a, b) = (self.idx(r), self.idx(r - n));
            self.lines.swap(a, b);
            self.lines[a].dirty = true;
        }
        for r in top..top + n {
            self.reset_row(r, blank);
        }
    }

    /// Resize to `cols` x `rows`. With reflow, soft-wrapped lines and the
    /// cursor's line (scrollback included) are re-wrapped to the new width;
    /// any other row is clipped into its overflow instead, so cursor-drawn
    /// layouts never tear. Without reflow, rows are truncated and history is
    /// dropped. `points[0]` (the cursor) stays on screen; every point is moved
    /// along with its text. So are `images`, the top left cells of images, but
    /// these may lie outside the grid, before and after.
    pub fn resize(
        &mut self,
        cols: i32,
        rows: i32,
        reflow: bool,
        points: &mut [GridPoint],
        images: &mut [GridPoint],
    ) {
        let n = points.len().min(MAX_POINTS);
        let points = &mut points[..n];
        // both paths rebuild the grid; keyboard mode isn't screen content
        let kitty_kbd = self.kitty_kbd;
        if reflow {
            self.resize_reflow(cols, rows, points, images);
        } else {
            self.resize_truncate(cols, rows, points, images);
        }
        self.kitty_kbd = kitty_kbd;
        self.mark_all_dirty();
    }

    fn resize_truncate(
        &mut self,
        cols: i32,
        rows: i32,
        points: &mut [GridPoint],
        images: &mut [GridPoint],
    ) {
        // Keep the cursor line on screen: drop lines from the top if needed
        let skip = match points.first() {
            Some(p) if p.row >= rows => p.row - rows + 1,
            _ => 0,
        };
        let copy = (self.rows - skip).min(rows);
        let (ucols, old_cols) = (cols as usize, self.cols as usize);

        let mut ng = Grid::new(cols, rows, self.num_lines - self.rows);
        for r in 0..copy {
            let src = &self.lines[self.idx(r + skip)];
            let Some(sc) = src.cells.as_deref() else {
                continue;
            };
            let mut dst = Row::alloc(ucols);
            let m = ucols.min(old_cols);
            dst[..m].copy_from_slice(&sc[..m]);
            // Don't leave half a wide character at the right edge
            if ucols < old_cols && dst[ucols - 1].cp != 0 && sc[ucols].cp == CELL_SPACER {
                dst[ucols - 1] = Cell::BLANK;
            }
            let wrapped = src.wrapped && cols >= self.cols;
            ng.lines[r as usize] = Row {
                cells: Some(dst),
                wrapped,
                ..Default::default()
            };
        }

        *self = ng;
        for p in points.iter_mut().chain(images) {
            p.row -= skip;
        }
        clamp_points(points, cols, rows);
    }

    fn resize_reflow(
        &mut self,
        cols: i32,
        rows: i32,
        points: &mut [GridPoint],
        images: &mut [GridPoint],
    ) {
        let old_cols = self.cols as usize;
        let ucols = cols as usize;
        let mut out: Vec<Row> = Vec::new();
        let new_row = |out: &mut Vec<Row>| {
            out.push(Row {
                cells: Some(Row::alloc(ucols)),
                ..Default::default()
            });
            out.len() - 1
        };
        let mut out_pt = [GridPoint::default(); MAX_POINTS];
        let mut found = [false; MAX_POINTS];

        // Images below all text keep their distance from the last row of it
        let first = -self.scrollback_used;
        let last_text = (first..self.rows)
            .rev()
            .find(|&r| self.row_ref(r).has_text(old_cols))
            .unwrap_or(first - 1);
        let mut out_img: Vec<GridPoint> = images
            .iter()
            .map(|im| GridPoint {
                row: im.row - first,
                col: im.col,
            })
            .collect();
        // image, cell of the line it follows, columns right of that cell
        let mut follow: Vec<(usize, usize, i32)> = Vec::new();

        // Walk logical lines: runs of rows joined by the wrapped flag
        let mut r = first;
        while r < self.rows {
            let mut e = r;
            while e < self.rows - 1 && self.row_ref(e).wrapped {
                e += 1;
            }

            // Only soft-wrapped text and the cursor's line re-wrap; cursor-drawn
            // rows are clipped so they never tear.
            let has_cursor = points.first().is_some_and(|p| p.row >= r && p.row <= e);
            if r == e && !has_cursor {
                let di = new_row(&mut out);
                clip_row(&mut out[di], self.row_ref(r), old_cols, ucols);
                for (p, pt) in points.iter().enumerate() {
                    if pt.row == r {
                        out_pt[p] = GridPoint {
                            row: di as i32,
                            col: pt.col.min(cols - 1),
                        };
                        found[p] = true;
                    }
                }
                for (im, o) in images.iter().zip(&mut out_img) {
                    if im.row == r {
                        o.row = di as i32;
                    }
                }
                r = e + 1;
                continue;
            }

            // Only the last row's overflow joins the line; a middle row's is lost
            let last_len = self.row_ref(e).content_len(old_cols);
            let mut len = (e - r) as usize * old_cols + last_len;
            let mut offs = [-1i64; MAX_POINTS];
            for (p, pt) in points.iter().enumerate() {
                if pt.row >= r && pt.row <= e {
                    offs[p] = ((pt.row - r) as usize * old_cols) as i64 + pt.col as i64;
                    len = len.max(offs[p] as usize + 1);
                }
            }

            let mut di = new_row(&mut out);
            follow.clear();
            for (n, im) in images.iter().enumerate() {
                if im.row < r || im.row > e {
                    continue;
                }
                out_img[n].row = di as i32;
                // Right of the text it follows the last cell of the text
                let text_end = if im.row == e { last_len } else { old_cols } as i32;
                let past = (im.col - text_end + 1).max(0);
                let cell = (im.row - r) * old_cols as i32 + im.col - past;
                if cell >= 0 {
                    follow.push((n, cell as usize, past));
                }
            }
            let mut col = 0usize;
            for i in 0..len {
                let k = (r + (i / old_cols) as i32).min(e);
                let src = self.row_ref(k);
                let sc = i - (k - r) as usize * old_cols;
                let src_len = if k == e { last_len } else { old_cols };
                let mut c = if sc < src_len {
                    src.src_cell(old_cols, sc)
                } else {
                    Cell::BLANK
                };
                if c.cp == CELL_SPACER {
                    continue; // placed together with its head
                }
                let mut w = if sc + 1 < src_len && src.src_cell(old_cols, sc + 1).cp == CELL_SPACER
                {
                    2
                } else {
                    1
                };
                if w > ucols {
                    c = Cell::BLANK;
                    w = 1;
                }
                if col + w > ucols {
                    out[di].wrapped = true;
                    di = new_row(&mut out);
                    col = 0;
                }
                let cells = out[di].cells();
                cells[col] = c;
                if w == 2 {
                    cells[col + 1] = Cell {
                        cp: CELL_SPACER,
                        ..c
                    };
                }
                for p in 0..points.len() {
                    if offs[p] >= i as i64 && offs[p] < (i + w) as i64 {
                        out_pt[p] = GridPoint {
                            row: di as i32,
                            col: (col as i64 + offs[p] - i as i64) as i32,
                        };
                        found[p] = true;
                    }
                }
                for &(n, cell, past) in &follow {
                    if (i..i + w).contains(&cell) {
                        out_img[n] = GridPoint {
                            row: di as i32,
                            col: (col + cell - i) as i32 + past,
                        };
                    }
                }
                col += w;
            }
            for p in 0..points.len() {
                if offs[p] >= 0 && !found[p] {
                    out_pt[p] = GridPoint {
                        row: di as i32,
                        col: (col as i32).min(cols - 1),
                    };
                    found[p] = true;
                }
            }
            r = e + 1;
        }

        // Drop trailing blank rows below the content and the tracked points
        let mut keep = out
            .iter()
            .rposition(|row| row.has_text(ucols))
            .map_or(0, |i| i as i32 + 1);
        for (im, o) in images.iter().zip(&mut out_img) {
            if im.row > last_text {
                *o = GridPoint {
                    row: keep - 1 + im.row - last_text,
                    col: im.col,
                };
            }
        }
        for p in 0..points.len() {
            if found[p] {
                keep = keep.max(out_pt[p].row + 1);
            }
        }

        let mut top = (keep - rows).max(0);
        if !points.is_empty() && found[0] {
            top = top.min(out_pt[0].row);
        }
        let history_cap = self.num_lines - self.rows;
        let start = (top - history_cap).max(0);
        let end = keep.min(top + rows);

        let mut ng = Grid::new(cols, rows, history_cap);
        for (i, row) in out.into_iter().enumerate() {
            let i = i as i32;
            if i >= start && i < end {
                let idx = ng.idx(i - top);
                ng.lines[idx] = row;
            }
        }
        ng.scrollback_used = top - start;

        *self = ng;
        for (im, o) in images.iter_mut().zip(out_img) {
            *im = GridPoint {
                row: o.row - top,
                ..o
            };
        }
        for p in 0..points.len() {
            if found[p] {
                points[p] = GridPoint {
                    row: out_pt[p].row - top,
                    col: out_pt[p].col,
                };
            }
        }
        clamp_points(points, cols, rows);
    }
}

fn clamp_points(points: &mut [GridPoint], cols: i32, rows: i32) {
    for p in points {
        p.row = p.row.clamp(0, rows - 1);
        p.col = p.col.clamp(0, cols - 1);
    }
}

/// Copies `src` into `dst` (cols wide, blank) up to the right edge and stashes
/// the rest, trailing blanks trimmed, in `dst`'s overflow.
fn clip_row(dst: &mut Row, src: &Row, old_cols: usize, cols: usize) {
    let mut len = src.content_len(old_cols);
    while len > 0 && src.src_cell(old_cols, len - 1) == Cell::BLANK {
        len -= 1;
    }
    let cells = dst.cells();
    for (i, c) in cells.iter_mut().enumerate().take(len.min(cols)) {
        *c = src.src_cell(old_cols, i);
    }
    if len > cols {
        let mut ov: Vec<Cell> = (cols..len).map(|i| src.src_cell(old_cols, i)).collect();
        // Don't leave half a wide character at the right edge; it is lost
        if ov[0].cp == CELL_SPACER {
            cells[cols - 1] = Cell::BLANK;
            ov[0] = Cell::BLANK;
        }
        dst.overflow = Some(Box::new(ov));
    }
    dst.wrapped = src.wrapped;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_is_32_bytes() {
        assert_eq!(size_of::<Row>(), 32);
    }
}
