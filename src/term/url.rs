//! Links: OSC 8 runs and plain-text URLs, the always-on underline mask, hover.
use super::Term;
use super::grid::{Cell, GridPoint};
use super::selection::GridRange;

const MAX_WRAP_ROWS: i32 = 8; // rows joined above and below the pointer

/// Same set the app's `open_url()` allows, so every underlined URL can open.
pub const SCHEMES: [&str; 5] = ["http://", "https://", "mailto:", "ftp://", "file://"];

fn url_char(cp: u32) -> bool {
    cp > b' ' as u32
        && cp < 0x7f
        && ((cp as u8).is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&(cp as u8)))
}

fn count(s: &[u8], c: u8) -> usize {
    s.iter().filter(|&&b| b == c).count()
}

fn scheme_at(s: &[u8]) -> usize {
    SCHEMES
        .iter()
        .find(|sch| s.starts_with(sch.as_bytes()))
        .map_or(0, |sch| sch.len())
}

/// Next plain-text URL at or after `from` in `buf` (non-URL characters are
/// ' '), as `[s, e)`. Hover and the underline both scan through this, so they
/// agree on every link's extent.
fn next_text_url(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    for i in from..buf.len() {
        if buf[i] == b' ' || (i > 0 && buf[i - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let scheme_len = scheme_at(&buf[i..]);
        if scheme_len == 0 {
            continue;
        }
        let mut end = buf[i..]
            .iter()
            .position(|&c| c == b' ')
            .map_or(buf.len(), |p| i + p);
        loop {
            let last = buf[end - 1];
            let s = &buf[i..end];
            if b".,;:!?'".contains(&last)
                || (last == b')' && count(s, b')') > count(s, b'('))
                || (last == b']' && count(s, b']') > count(s, b'['))
            {
                end -= 1;
            } else {
                break;
            }
        }
        if end - i > scheme_len {
            return Some((i, end));
        }
    }
    None
}

impl Term {
    fn cell_at(&mut self, top: i32, i: i32) -> Cell {
        let cols = self.cols;
        self.grid().cells(top + i / cols)[(i % cols) as usize]
    }

    // The soft-wrapped line around row: first row and cell count.
    fn line_bounds(&mut self, row: i32) -> (i32, i32) {
        let used = self.grid_ref().scrollback_used;
        let (mut top, mut bottom) = (row, row);
        while top > -used && row - top < MAX_WRAP_ROWS && self.grid().row(top - 1).wrapped {
            top -= 1;
        }
        while bottom < self.rows - 1
            && bottom - row < MAX_WRAP_ROWS
            && self.grid().row(bottom).wrapped
        {
            bottom += 1;
        }
        (top, (bottom - top + 1) * self.cols)
    }

    // The line as URL characters, or None if it can't hold a URL.
    fn line_text(&mut self, top: i32, n: i32) -> Option<Vec<u8>> {
        let mut colon = false;
        let buf: Vec<u8> = (0..n)
            .map(|i| {
                let cp = self.cell_at(top, i).cp;
                colon |= cp == b':' as u32;
                if url_char(cp) { cp as u8 } else { b' ' }
            })
            .collect();
        colon.then_some(buf)
    }

    // The cursor's line on the normal screen stands in for the shell's input
    // area, so output still waiting for its newline loses its links too.
    // OSC 133;B/C marks would make it exact.
    fn typing_line(&self, top: i32, n: i32) -> bool {
        let row = self.cursor.row;
        !self.modes.alt_screen && row >= top && row < top + n / self.cols
    }

    /// Marks every row of the soft-wrapped line around `row` dirty.
    pub fn url_mark_line_dirty(&mut self, row: i32) {
        let (top, n) = self.line_bounds(row);
        for r in top..top + n / self.cols {
            self.grid().row(r).dirty = true;
        }
    }

    /// Link covering live-row-relative `(row, col)`: an OSC 8 run, else a
    /// plain-text URL, soft-wrapped rows joined; none on the cursor's line of
    /// the normal screen. The range is inclusive.
    pub fn url_at(&mut self, row: i32, col: i32) -> Option<(GridRange, String)> {
        let (top, n) = self.line_bounds(row);
        if self.typing_line(top, n) {
            return None;
        }
        let p = (row - top) * self.cols + col;

        let id = self.cell_at(top, p).link();
        let (s, e, uri) = if let Some(uri) = self.hyperlinks.get(id).map(|l| l.uri.to_string()) {
            let mut s = p;
            while s > 0 && self.cell_at(top, s - 1).link() == id {
                s -= 1;
            }
            let mut e = p + 1;
            while e < n && self.cell_at(top, e).link() == id {
                e += 1;
            }
            (s, e, uri)
        } else {
            let buf = self.line_text(top, n)?;
            let mut from = 0;
            loop {
                let (s, e) = next_text_url(&buf, from).filter(|&(s, _)| s as i32 <= p)?;
                if p < e as i32 {
                    break (
                        s as i32,
                        e as i32,
                        String::from_utf8_lossy(&buf[s..e]).into_owned(),
                    );
                }
                from = e;
            }
        };

        let cols = self.cols;
        let range = GridRange {
            start: GridPoint {
                row: top + s / cols,
                col: s % cols,
            },
            end: GridPoint {
                row: top + (e - 1) / cols,
                col: (e - 1) % cols,
            },
        };
        Some((range, uri))
    }

    /// Per-column mask (`cols` entries) of cells of live-row-relative `row`
    /// that belong to any link, for the always-on underline.
    pub fn url_row_links(&mut self, row: i32, mask: &mut [bool]) {
        let (top, n) = self.line_bounds(row);
        let typing = self.typing_line(top, n);
        let cells = self.grid().cells(row);
        for (m, c) in mask.iter_mut().zip(cells.iter()) {
            *m = !typing && c.link() != 0;
        }
        if typing {
            return;
        }
        // ponytail: rescans the whole wrapped line for each of its rows; cache per-line spans if that shows up
        let Some(buf) = self.line_text(top, n) else {
            return;
        };
        let row_from = ((row - top) * self.cols) as usize;
        let row_to = row_from + self.cols as usize;
        let mut from = 0;
        while let Some((s, e)) = next_text_url(&buf, from).filter(|&(s, _)| s < row_to) {
            for i in s.max(row_from)..e.min(row_to) {
                mask[i - row_from] = true;
            }
            from = e;
        }
    }

    fn mark_range_dirty(&mut self, r: GridRange) {
        let from = r.start.row.max(-self.grid_ref().scrollback_used);
        let to = r.end.row.min(self.rows - 1);
        for row in from..=to {
            self.grid().row(row).dirty = true;
        }
    }

    /// Highlights the link at on-screen `(row, col)`, marking changed rows
    /// dirty; an off-screen position clears it.
    pub fn url_hover(&mut self, row: i32, col: i32) {
        let hit = if row >= 0 && row < self.rows && col >= 0 && col < self.cols {
            self.url_at(row - self.view_offset, col).map(|(r, _)| r)
        } else {
            None
        };
        let h = self.link_hover;
        if hit.is_some() == h.active && hit.is_none_or(|r| r == h.range) {
            return;
        }
        if h.active {
            self.mark_range_dirty(h.range);
        }
        self.link_hover.active = hit.is_some();
        if let Some(r) = hit {
            self.link_hover.range = r;
            self.mark_range_dirty(r);
        }
    }
}
