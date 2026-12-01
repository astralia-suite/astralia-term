//! Character/word/line selection in live-row-relative coordinates.
use super::Term;
use super::grid::{CELL_SPACER, GridPoint};

// ASCII punctuation that counts as part of a word, kitty's select_by_word_characters
// default plus '_', so IPs, paths and URLs select whole on double-click.
const WORD_CHARS: &[u8] = b"@-./_~?&=%+#";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionKind {
    #[default]
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridRange {
    pub start: GridPoint,
    pub end: GridPoint,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Selection {
    pub kind: SelectionKind,
    pub active: bool,      // coords holds something to highlight/extract
    pub ongoing: bool,     // mouse button still held
    pub pivot: GridRange,  // anchor: click point (char), or the word/line under it
    pub coords: GridRange, // current effective range, start <= end in reading order
}

#[derive(PartialEq, Eq)]
enum CharClass {
    Blank,
    Word,
    Delim,
}

fn classify(cp: u32) -> CharClass {
    if cp == 0 {
        CharClass::Blank
    } else if cp >= 0x80 || (cp as u8).is_ascii_alphanumeric() || WORD_CHARS.contains(&(cp as u8)) {
        CharClass::Word
    } else {
        CharClass::Delim
    }
}

fn key(p: GridPoint) -> (i32, i32) {
    (p.row, p.col)
}

fn push_cp(out: &mut String, cp: u32) {
    out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
}

impl Term {
    fn resolve_cp(&mut self, row: i32, col: i32) -> u32 {
        let cells = self.grid().cells(row);
        let mut cp = cells[col as usize].cp;
        if cp == CELL_SPACER && col > 0 {
            cp = cells[col as usize - 1].cp;
        }
        self.composed.get(cp).map_or(cp, |c| c.cps()[0])
    }

    fn wrapped(&mut self, row: i32) -> bool {
        self.grid().row(row).wrapped
    }

    // Word (or run of mixed punctuation) under (row, col), crossing into a
    // neighboring row only where the row being left is soft-wrapped.
    fn word_range_at(&mut self, row: i32, col: i32) -> GridRange {
        let cls = classify(self.resolve_cp(row, col));

        let mut start = GridPoint { row, col };
        loop {
            if start.col > 0 {
                if classify(self.resolve_cp(start.row, start.col - 1)) != cls {
                    break;
                }
                start.col -= 1;
            } else if start.row - 1 >= -self.grid_ref().scrollback_used
                && self.wrapped(start.row - 1)
            {
                if classify(self.resolve_cp(start.row - 1, self.cols - 1)) != cls {
                    break;
                }
                start.row -= 1;
                start.col = self.cols - 1;
            } else {
                break;
            }
        }

        let mut end = GridPoint { row, col };
        loop {
            if end.col < self.cols - 1 {
                if classify(self.resolve_cp(end.row, end.col + 1)) != cls {
                    break;
                }
                end.col += 1;
            } else if end.row < self.rows - 1 && self.wrapped(end.row) {
                if classify(self.resolve_cp(end.row + 1, 0)) != cls {
                    break;
                }
                end.row += 1;
                end.col = 0;
            } else {
                break;
            }
        }
        GridRange { start, end }
    }

    // The full soft-wrapped logical line through row, as reflow joins it.
    fn line_range_at(&mut self, row: i32) -> GridRange {
        let mut top = row;
        while top - 1 >= -self.grid_ref().scrollback_used && self.wrapped(top - 1) {
            top -= 1;
        }
        let mut bottom = row;
        while bottom < self.rows - 1 && self.wrapped(bottom) {
            bottom += 1;
        }
        GridRange {
            start: GridPoint { row: top, col: 0 },
            end: GridPoint {
                row: bottom,
                col: self.cols - 1,
            },
        }
    }

    fn range_for_point(&mut self, row: i32, col: i32, kind: SelectionKind) -> GridRange {
        match kind {
            SelectionKind::Word => self.word_range_at(row, col),
            SelectionKind::Line => self.line_range_at(row),
            SelectionKind::Char => GridRange {
                start: GridPoint { row, col },
                end: GridPoint { row, col },
            },
        }
    }

    pub fn selection_start(&mut self, col: i32, row: i32, kind: SelectionKind) {
        let r = self.range_for_point(row, col, kind);
        self.selection = Selection {
            kind,
            active: true,
            ongoing: true,
            pivot: r,
            coords: r,
        };
        self.selection_changed = true;
    }

    /// Extend while dragging.
    pub fn selection_update(&mut self, col: i32, row: i32) {
        if !self.selection.ongoing {
            return;
        }
        let cur = self.range_for_point(row, col, self.selection.kind);
        let p = self.selection.pivot;
        let next = GridRange {
            start: if key(p.start) <= key(cur.start) {
                p.start
            } else {
                cur.start
            },
            end: if key(p.end) >= key(cur.end) {
                p.end
            } else {
                cur.end
            },
        };
        if next != self.selection.coords {
            self.selection.coords = next;
            self.selection_changed = true;
        }
    }

    /// Button released.
    pub fn selection_finish(&mut self) {
        if !self.selection.ongoing {
            return;
        }
        self.selection.ongoing = false;
        if self.selection.kind == SelectionKind::Char
            && self.selection.coords.start == self.selection.coords.end
        {
            self.selection.active = false;
        }
        self.selection_changed = true;
    }

    /// Cancel outright.
    pub fn selection_clear(&mut self) {
        if !self.selection.active && !self.selection.ongoing {
            return;
        }
        self.selection = Selection::default();
        self.selection_changed = true;
    }

    /// Rows top..bottom are about to change: clear the selection if it touches them.
    pub fn selection_on_rows(&mut self, top: i32, bottom: i32) {
        if !self.selection.active && !self.selection.ongoing {
            return;
        }
        if self.selection.coords.start.row <= bottom && self.selection.coords.end.row >= top {
            self.selection_clear();
        }
    }

    /// Column span `[from, to)` of live-row-relative `row` within the selection.
    pub fn selection_row_span(&self, row: i32) -> Option<(i32, i32)> {
        let s = &self.selection;
        if !s.active || row < s.coords.start.row || row > s.coords.end.row {
            return None;
        }
        let f = if row == s.coords.start.row {
            s.coords.start.col
        } else {
            0
        };
        let e = if row == s.coords.end.row {
            s.coords.end.col + 1
        } else {
            self.cols
        };
        (f < e).then_some((f, e))
    }

    /// Text of the current selection, or `None` if none.
    pub fn selection_to_text(&mut self) -> Option<String> {
        if !self.selection.active {
            return None;
        }
        let s = self.selection;
        let mut out = String::new();
        for row in s.coords.start.row..=s.coords.end.row {
            let from = if row == s.coords.start.row {
                s.coords.start.col
            } else {
                0
            };
            let to = if row == s.coords.end.row {
                s.coords.end.col + 1
            } else {
                self.cols
            };
            // Disjoint field borrows: the grid's cells and the composed table
            let grid = if self.modes.alt_screen {
                &mut self.alt
            } else {
                &mut self.normal
            };
            let r = grid.row(row);
            let wrapped = r.wrapped;
            let cells = r.cells();
            let mut empty_run = 0;
            for col in from..to {
                let cp = cells[col as usize].cp;
                if cp == CELL_SPACER {
                    continue;
                }
                if cp == 0 {
                    empty_run += 1;
                    continue;
                }
                if empty_run > 0 {
                    out.push(' ');
                    empty_run = 0;
                }
                match self.composed.get(cp) {
                    Some(chain) => chain.cps().iter().for_each(|&c| push_cp(&mut out, c)),
                    None => push_cp(&mut out, cp),
                }
            }
            if row < s.coords.end.row && !wrapped {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// A full-screen scroll pushed `n` lines into scrollback: shift stored
    /// rows by `-n`, clearing the selection once it scrolls out of the ring.
    pub fn selection_scroll(&mut self, n: i32) {
        if !self.selection.active && !self.selection.ongoing {
            return;
        }
        let used = self.grid_ref().scrollback_used;
        let s = &mut self.selection;
        s.pivot.start.row -= n;
        s.pivot.end.row -= n;
        s.coords.start.row -= n;
        s.coords.end.row -= n;
        if s.coords.end.row < -used {
            self.selection_clear();
            return;
        }
        self.selection_changed = true;
    }
}
