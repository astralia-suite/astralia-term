//! Terminal state: grids, cursor, modes, colors, C0/ESC handling. CSI, OSC,
//! graphics, selection and links live in sibling modules as `impl Term` blocks.
pub mod composed;
mod csi;
pub mod graphics;
pub mod grid;
pub mod hyperlink;
#[rustfmt::skip] // generated
pub mod kitty_diacritics;
pub mod kitty_placeholder;
mod osc;
pub mod selection;
pub mod sixel;
pub mod url;

#[cfg(test)]
mod tests;

use crate::core::cp_width;
use crate::core::palette_file::{self, PaletteFile};
use crate::vt::parser::{Csi, Parser, Perform};
use composed::ComposedTable;
use graphics::Store;
use grid::{CELL_SPACER, Cell, Grid, GridPoint};
use hyperlink::HyperlinkTable;
use selection::{GridRange, Selection};

pub const SCROLLBACK_DEFAULT: i32 = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pen {
    pub fg: u32,
    pub bg: u32,
    pub ul: u32,
    pub attrs: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub row: i32,
    pub col: i32,
    pub wrap_pending: bool, // last column written with autowrap on
}

#[derive(Clone, Copy, Debug)]
pub struct SavedCursor {
    pub cursor: Cursor,
    pub pen: Pen,
    pub origin_mode: bool,
    pub autowrap: bool,
    pub charsets: [u8; 4],
    pub gl: usize,
}

impl Default for SavedCursor {
    fn default() -> Self {
        SavedCursor {
            cursor: Cursor::default(),
            pen: Pen::default(),
            origin_mode: false,
            autowrap: true,
            charsets: [b'B'; 4],
            gl: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    #[default]
    Off,
    Normal, // 1000: press/release only
    Button, // 1002: + motion while a button is held
    Any,    // 1003: + motion with no button held
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Modes {
    pub origin: bool,          // DECOM
    pub autowrap: bool,        // DECAWM
    pub insert: bool,          // IRM
    pub newline: bool,         // LNM
    pub cursor_visible: bool,  // DECTCEM
    pub app_cursor_keys: bool, // DECCKM
    pub app_keypad: bool,      // DECKPAM
    pub reverse_video: bool,   // DECSCNM
    pub alt_screen: bool,
    pub focus_events: bool,     // 1004
    pub bracketed_paste: bool,  // 2004
    pub sync_updates: bool,     // 2026
    pub mouse_mode: MouseMode,  // 1000/1002/1003
    pub mouse_sgr: bool,        // 1006
    pub mouse_alt_scroll: bool, // 1007
}

/// What the terminal asks of its host, drained by the app after `feed()`.
#[derive(Debug, PartialEq, Eq)]
pub enum HostEvent {
    Title(Vec<u8>),
    /// OSC 52; target is b'c' (clipboard), b'p' (primary) or b's' (selection)
    Clipboard(u8, Vec<u8>),
    Bell,
}

/// Link under the pointer, highlighted; live-row-relative like the selection.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkHover {
    pub active: bool,
    pub range: GridRange,
}

// DEC special graphics, 0x5f..0x7e
const DEC_SPECIAL: [u16; 32] = [
    0x00a0, 0x25c6, 0x2592, 0x2409, 0x240c, 0x240d, 0x240a, 0x00b0, 0x00b1, 0x2424, 0x240b, 0x2518,
    0x2510, 0x250c, 0x2514, 0x253c, //
    0x23ba, 0x23bb, 0x2500, 0x23bc, 0x23bd, 0x251c, 0x2524, 0x2534, 0x252c, 0x2502, 0x2264, 0x2265,
    0x03c0, 0x2260, 0x00a3, 0x00b7,
];

// Initial 16 colors
const DEFAULT_COLORS16: [u32; 16] = [
    0x222222, 0xcc9393, 0x7f9f7f, 0xd0bf8f, 0x6ca0a3, 0xdc8cc3, 0x93e0e3, 0xdcdccc, //
    0x666666, 0xdca3a3, 0xbfebbf, 0xf0dfaf, 0x8cd0d3, 0xfcace3, 0xb3ffff, 0xffffff,
];

pub struct Term {
    pub cols: i32,
    pub rows: i32,

    pub normal: Grid,
    pub alt: Grid, // active while modes.alt_screen

    pub cursor: Cursor,
    pub pen: Pen,
    pub saved: [SavedCursor; 2], // [0] normal screen, [1] alt screen

    pub scroll_top: i32, // inclusive
    pub scroll_bottom: i32,

    pub modes: Modes,

    pub charsets: [u8; 4], // G0..G3: 'B' ASCII or '0' DEC special graphics
    pub gl: usize,         // invoked into GL: 0 (SI) or 1 (SO)

    tabs: Vec<bool>,
    last_cp: u32, // for REP

    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,

    pub palette: [u32; 256],
    pub default_fg: u32,
    pub default_bg: u32,
    pub cursor_color: u32, // valid when cursor_color_set
    pub cursor_color_set: bool,
    pub initial_palette: [u32; 256], // for OSC 104/110/111 resets
    pub initial_fg: u32,
    pub initial_bg: u32,
    pub initial_cursor: u32, // valid when initial_cursor_set
    pub initial_cursor_set: bool,
    pub link_fg: u32, // hovered link color

    pub composed: ComposedTable,
    pub hyperlinks: HyperlinkTable,
    pub link: u16, // handle of the open OSC 8 link, 0 = none; not part of the pen

    pub view_offset: i32, // lines scrolled back into history; 0 = live

    pub cell_width: i32, // pixels, for XTWINOPS replies and image sizing
    pub cell_height: i32,

    pub cursor_dirty: bool,   // cursor moved or changed; consumer clears
    pub view_changed: bool,   // view_offset changed; consumer clears
    pub colors_changed: bool, // palette or default colors changed; consumer clears

    pub selection: Selection,
    pub selection_changed: bool, // selection.coords changed; consumer clears

    pub graphics: Store,
    pub link_hover: LinkHover,

    parser: Parser,

    /// Bytes for the application (replies); the consumer drains it.
    pub replies: Vec<u8>,
    pub events: Vec<HostEvent>,
}

impl Term {
    pub fn new(cols: i32, rows: i32) -> Self {
        let mut t = Term {
            cols,
            rows,
            normal: Grid::new(cols, rows, SCROLLBACK_DEFAULT),
            alt: Grid::new(cols, rows, 0),
            cursor: Cursor::default(),
            pen: Pen::default(),
            saved: [SavedCursor::default(); 2],
            scroll_top: 0,
            scroll_bottom: rows - 1,
            modes: Modes::default(),
            charsets: [b'B'; 4],
            gl: 0,
            tabs: vec![false; cols as usize],
            last_cp: 0,
            cursor_style: CursorStyle::Bar,
            cursor_blink: true,
            palette: [0; 256],
            default_fg: 0,
            default_bg: 0,
            cursor_color: 0,
            cursor_color_set: false,
            initial_palette: [0; 256],
            initial_fg: 0,
            initial_bg: 0,
            initial_cursor: 0,
            initial_cursor_set: false,
            link_fg: 0,
            composed: ComposedTable::default(),
            hyperlinks: HyperlinkTable::default(),
            link: 0,
            view_offset: 0,
            cell_width: 1,
            cell_height: 1,
            cursor_dirty: false,
            view_changed: false,
            colors_changed: false,
            selection: Selection::default(),
            selection_changed: false,
            graphics: Store::default(),
            link_hover: LinkHover::default(),
            parser: Parser::new(),
            replies: Vec::new(),
            events: Vec::new(),
        };
        t.init_initial_colors();
        t.reset_state();
        t
    }

    /// The active screen's grid.
    pub fn grid(&mut self) -> &mut Grid {
        if self.modes.alt_screen {
            &mut self.alt
        } else {
            &mut self.normal
        }
    }

    pub fn grid_ref(&self) -> &Grid {
        if self.modes.alt_screen {
            &self.alt
        } else {
            &self.normal
        }
    }

    fn init_initial_colors(&mut self) {
        self.initial_palette[..16].copy_from_slice(&DEFAULT_COLORS16);
        const LEVELS: [u32; 6] = [0, 95, 135, 175, 215, 255];
        for i in 0..216 {
            self.initial_palette[16 + i] =
                LEVELS[i / 36] << 16 | LEVELS[i / 6 % 6] << 8 | LEVELS[i % 6];
        }
        for i in 0..24 {
            let v = 8 + 10 * i as u32;
            self.initial_palette[232 + i] = v << 16 | v << 8 | v;
        }
        self.initial_fg = 0xdcdccc;
        self.initial_bg = 0x000000;
        self.initial_cursor_set = false;
        self.link_fg = 0x9b57f4;
    }

    /// Makes the file's colors the new defaults; colors a program changed
    /// through OSC 4/10/11/12 keep their value.
    pub fn apply_palette(&mut self, p: &PaletteFile) {
        for i in 0..palette_file::COLORS {
            let Some(c) = p.colors[i] else { continue };
            if self.palette[i] == self.initial_palette[i] {
                self.palette[i] = c;
            }
            self.initial_palette[i] = c;
        }
        if let Some(fg) = p.fg {
            if self.default_fg == self.initial_fg {
                self.default_fg = fg;
            }
            self.initial_fg = fg;
        }
        // p.bg is ignored: the default background is always black (at the
        // app's 0.7 opacity), whatever the theme says
        if let Some(cur) = p.cursor {
            let follows = self.cursor_color_set == self.initial_cursor_set
                && (!self.cursor_color_set || self.cursor_color == self.initial_cursor);
            self.initial_cursor = cur;
            self.initial_cursor_set = true;
            if follows {
                self.cursor_color = cur;
                self.cursor_color_set = true;
            }
        }
        if let Some(c5) = p.colors[5] {
            self.link_fg = c5;
        }
        self.colors_changed = true;
        self.cursor_dirty = true;
    }

    /// The colors `f=8`/`f=16` kitty image pixels index: 0-247 the 256-color
    /// palette, then the special colors. Selection and cursor text colors come
    /// from the cell under them here, so 250/252 fall back to the default
    /// foreground and 251/253 to the default background, as the spec says.
    pub fn indexed_colors(&self) -> [u32; 256] {
        let (fg, bg) = if self.modes.reverse_video {
            (self.default_bg, self.default_fg)
        } else {
            (self.default_fg, self.default_bg)
        };
        let cursor = if self.cursor_color_set {
            self.cursor_color
        } else {
            fg
        };
        let mut c = self.palette;
        c[248..].copy_from_slice(&[bg, fg, fg, bg, cursor, bg, self.link_fg, fg]);
        c
    }

    fn reset_colors(&mut self) {
        self.palette = self.initial_palette;
        self.default_fg = self.initial_fg;
        self.default_bg = self.initial_bg;
        self.cursor_color = self.initial_cursor;
        self.cursor_color_set = self.initial_cursor_set;
        self.colors_changed = true;
    }

    fn reset_tabs(&mut self) {
        for (i, t) in self.tabs.iter_mut().enumerate() {
            *t = i % 8 == 0 && i != 0;
        }
    }

    fn reset_state(&mut self) {
        self.cursor = Cursor::default();
        self.pen = Pen::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.modes = Modes {
            autowrap: true,
            cursor_visible: true,
            ..Modes::default()
        };
        self.charsets = [b'B'; 4];
        self.gl = 0;
        self.last_cp = 0;
        self.cursor_style = CursorStyle::Bar;
        self.cursor_blink = true;
        self.saved = [SavedCursor::default(); 2];
        self.reset_tabs();
        self.reset_colors();
        self.view_offset = 0;
        self.view_changed = true;
        self.cursor_dirty = true;
    }

    pub fn set_cell_size(&mut self, width: i32, height: i32) {
        self.cell_width = width;
        self.cell_height = height;
        self.graphics.rescale((width, height));
    }

    /// Moves the view by `delta` lines (positive = back into history).
    pub fn scroll_view(&mut self, delta: i32) {
        let max = if self.modes.alt_screen {
            0
        } else {
            self.grid_ref().scrollback_used
        };
        let offset = (self.view_offset + delta).clamp(0, max);
        if offset == self.view_offset {
            return;
        }
        self.view_offset = offset;
        self.view_changed = true;
    }

    pub fn scroll_view_reset(&mut self) {
        self.scroll_view(-self.view_offset);
    }

    /// Row `r` of what is on screen, taking the scrollback view into account.
    pub fn view_row(&mut self, r: i32) -> &mut grid::Row {
        let off = self.view_offset;
        self.grid().row(r - off)
    }

    pub fn feed(&mut self, data: &[u8]) {
        let mut parser = std::mem::take(&mut self.parser);
        parser.feed(data, self);
        self.parser = parser;
    }

    pub fn reset(&mut self) {
        self.modes.alt_screen = false;
        let cols = self.cols as usize;
        for r in 0..self.rows {
            self.normal.row(r).fill(0, cols, Cell::BLANK);
            self.alt.row(r).fill(0, cols, Cell::BLANK);
        }
        self.normal.scrollback_used = 0;
        self.normal.kitty_kbd = Default::default();
        self.alt.kitty_kbd = Default::default();
        self.composed.clear();
        self.hyperlinks.clear();
        self.link = 0;
        self.graphics.clear();
        self.link_hover.active = false;
        self.selection_clear();
        self.reset_state();
    }

    pub fn resize(&mut self, cols: i32, rows: i32) {
        if cols == self.cols && rows == self.rows {
            return;
        }

        // A drag in flight isn't tracked through reflow; cancel it outright.
        if self.selection.ongoing {
            self.selection_clear();
        }
        let sel_active = self.selection.active;

        // The live cursor belongs to the active screen; the saved cursor of
        // the normal screen is what 1049 restores, so it follows the text too.
        let alt = self.modes.alt_screen;
        let pt = |c: &Cursor| GridPoint {
            row: c.row,
            col: c.col,
        };
        let mut normal_pts = vec![pt(if alt {
            &self.saved[0].cursor
        } else {
            &self.cursor
        })];
        let mut alt_pts = vec![pt(if alt {
            &self.cursor
        } else {
            &self.saved[1].cursor
        })];
        if alt {
            alt_pts.push(pt(&self.saved[1].cursor));
        } else {
            normal_pts.push(pt(&self.saved[0].cursor));
        }
        let sel_pts = if alt { &mut alt_pts } else { &mut normal_pts };
        if sel_active {
            sel_pts.push(self.selection.coords.start);
            sel_pts.push(self.selection.coords.end);
        }

        let mut images = self.graphics.positions(false);
        self.normal
            .resize(cols, rows, true, &mut normal_pts, &mut images);
        self.graphics
            .set_positions(false, &images, self.cols, &self.normal);
        let mut images = self.graphics.positions(true);
        self.alt
            .resize(cols, rows, false, &mut alt_pts, &mut images);
        self.graphics
            .set_positions(true, &images, self.cols, &self.alt);

        if sel_active {
            let sel_pts = if alt { &alt_pts } else { &normal_pts };
            let n = sel_pts.len();
            self.selection.coords.start = sel_pts[n - 2];
            self.selection.coords.end = sel_pts[n - 1];
            self.selection_changed = true;
        }

        let set = |c: &mut Cursor, p: GridPoint| {
            c.row = p.row;
            c.col = p.col;
            c.wrap_pending = false;
        };
        if alt {
            set(&mut self.cursor, alt_pts[0]);
            set(&mut self.saved[1].cursor, alt_pts[1]);
            set(&mut self.saved[0].cursor, normal_pts[0]);
        } else {
            set(&mut self.cursor, normal_pts[0]);
            set(&mut self.saved[0].cursor, normal_pts[1]);
            set(&mut self.saved[1].cursor, alt_pts[0]);
        }

        self.cols = cols;
        self.rows = rows;
        self.view_offset = self.view_offset.min(self.grid_ref().scrollback_used);
        self.view_changed = true;

        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;

        self.tabs.resize(cols as usize, false);
        self.reset_tabs();
        self.cursor_dirty = true;
    }

    // ---- replies ----

    pub(crate) fn reply(&mut self, s: &str) {
        self.replies.extend_from_slice(s.as_bytes());
    }

    /// OSC reply, terminated like the request (BEL or ST).
    pub(crate) fn reply_st(&mut self, bel: bool, s: &str) {
        self.reply(s);
        self.reply(if bel { "\x07" } else { "\x1b\\" });
    }

    /// Graphics reply: `ESC _G <text> ESC \`.
    pub(crate) fn reply_apc(&mut self, text: &str) {
        self.reply("\x1b_G");
        self.reply_st(false, text);
    }

    /// Erase cell: current bg (BCE).
    pub(crate) fn blank(&self) -> Cell {
        Cell {
            bg: self.pen.bg,
            ..Cell::BLANK
        }
    }

    fn cur_cells(&mut self) -> &mut [Cell] {
        let r = self.cursor.row;
        self.grid().cells(r)
    }

    // ---- cursor movement ----

    fn set_cursor(&mut self, row: i32, col: i32) {
        self.cursor.row = row;
        self.cursor.col = col;
        self.cursor.wrap_pending = false;
        self.cursor_dirty = true;
    }

    /// Honors DECOM.
    pub(crate) fn cursor_to(&mut self, row: i32, col: i32) {
        let row = if self.modes.origin {
            (row + self.scroll_top).clamp(self.scroll_top, self.scroll_bottom)
        } else {
            row.clamp(0, self.rows - 1)
        };
        self.set_cursor(row, col.clamp(0, self.cols - 1));
    }

    pub(crate) fn cursor_left(&mut self, n: i32) {
        self.set_cursor(self.cursor.row, (self.cursor.col - n).max(0));
    }

    pub(crate) fn cursor_right(&mut self, n: i32) {
        self.set_cursor(self.cursor.row, (self.cursor.col + n).min(self.cols - 1));
    }

    pub(crate) fn cursor_up(&mut self, n: i32) {
        let limit = if self.cursor.row >= self.scroll_top {
            self.scroll_top
        } else {
            0
        };
        self.set_cursor((self.cursor.row - n).max(limit), self.cursor.col);
    }

    pub(crate) fn cursor_down(&mut self, n: i32) {
        let limit = if self.cursor.row <= self.scroll_bottom {
            self.scroll_bottom
        } else {
            self.rows - 1
        };
        self.set_cursor((self.cursor.row + n).min(limit), self.cursor.col);
    }

    fn has_margins(&self) -> bool {
        self.scroll_top != 0 || self.scroll_bottom != self.rows - 1
    }

    // Moves images along with the text of the margins, by `n` rows, down if positive.
    fn scroll_images(&mut self, n: i32) {
        let (top, bottom) = (self.scroll_top, self.scroll_bottom);
        let height = bottom - top + 1;
        let margins = self.has_margins().then_some((top, bottom));
        let oldest = -self.grid_ref().scrollback_used;
        let alt = self.modes.alt_screen;
        self.graphics
            .scroll(alt, margins, n.clamp(-height, height), oldest);
    }

    // Scrolls the margins up; a scrolled-back view keeps showing the same text.
    fn scroll_region_up(&mut self, n: i32) {
        let (top, bottom, blank) = (self.scroll_top, self.scroll_bottom, self.blank());
        let pushed = self.grid().scroll_up(top, bottom, n, blank);
        self.scroll_images(-n);
        if pushed == 0 {
            self.selection_on_rows(top, bottom);
        } else {
            self.selection_scroll(pushed);
            if self.view_offset > 0 {
                self.view_offset = (self.view_offset + pushed).min(self.grid_ref().scrollback_used);
                self.view_changed = true;
            }
        }
    }

    /// LF/IND: cursor down, honoring scroll margins.
    pub(crate) fn index(&mut self) {
        if self.cursor.row == self.scroll_bottom {
            self.scroll_region_up(1);
        } else if self.cursor.row < self.rows - 1 {
            self.cursor.row += 1;
        }
        self.cursor.wrap_pending = false;
        self.cursor_dirty = true;
    }

    fn reverse_index(&mut self) {
        if self.cursor.row == self.scroll_top {
            self.scroll_down(1);
        } else if self.cursor.row > 0 {
            self.cursor.row -= 1;
        }
        self.cursor.wrap_pending = false;
        self.cursor_dirty = true;
    }

    // ---- erasing and editing ----

    fn fill_row(&mut self, r: i32, from: i32, to: i32, blank: Cell) {
        self.grid().row(r).fill(from as usize, to as usize, blank);
    }

    /// ED 0/1/2/3
    pub(crate) fn erase_display(&mut self, mode: u32) {
        let blank = self.blank();
        let (row, col, rows, cols) = (self.cursor.row, self.cursor.col, self.rows, self.cols);
        match mode {
            0 => {
                self.selection_on_rows(row, rows - 1);
                self.fill_row(row, col, cols, blank);
                for r in row + 1..rows {
                    self.fill_row(r, 0, cols, blank);
                }
            }
            1 => {
                self.selection_on_rows(0, row);
                for r in 0..row {
                    self.fill_row(r, 0, cols, blank);
                }
                self.fill_row(row, 0, col + 1, blank);
            }
            2 => {
                self.selection_on_rows(0, rows - 1);
                for r in 0..rows {
                    self.fill_row(r, 0, cols, blank);
                }
                let alt = self.modes.alt_screen;
                self.graphics
                    .delete(true, |p| p.is_on(alt) && p.bottom() > 0);
            }
            3 => {
                let used = self.grid_ref().scrollback_used;
                self.selection_on_rows(-used, -1);
                self.grid().scrollback_used = 0;
                let alt = self.modes.alt_screen;
                self.graphics
                    .delete(true, |p| p.is_on(alt) && p.bottom() <= 0);
                self.scroll_view_reset();
            }
            _ => {}
        }
        self.cursor.wrap_pending = false;
    }

    /// EL 0/1/2
    pub(crate) fn erase_line(&mut self, mode: u32) {
        let blank = self.blank();
        let (row, col, cols) = (self.cursor.row, self.cursor.col, self.cols);
        self.selection_on_rows(row, row);
        match mode {
            0 => self.fill_row(row, col, cols, blank),
            1 => self.fill_row(row, 0, col + 1, blank),
            2 => self.fill_row(row, 0, cols, blank),
            _ => {}
        }
        if mode != 1 {
            self.grid().row(row).wrapped = false;
        }
        self.cursor.wrap_pending = false;
    }

    /// ECH
    pub(crate) fn erase_chars(&mut self, n: i32) {
        let end = (self.cursor.col + n).min(self.cols);
        let (row, col, blank) = (self.cursor.row, self.cursor.col, self.blank());
        self.selection_on_rows(row, row);
        self.fill_row(row, col, end, blank);
        self.cursor.wrap_pending = false;
    }

    /// ICH
    pub(crate) fn insert_chars(&mut self, n: i32) {
        let (row, col, cols, blank) = (self.cursor.row, self.cursor.col, self.cols, self.blank());
        let n = n.min(cols - col);
        self.selection_on_rows(row, row);
        self.grid().cells(row)[col as usize..cols as usize].rotate_right(n as usize);
        self.fill_row(row, col, col + n, blank);
        self.cursor.wrap_pending = false;
    }

    /// DCH
    pub(crate) fn delete_chars(&mut self, n: i32) {
        let (row, col, cols, blank) = (self.cursor.row, self.cursor.col, self.cols, self.blank());
        let n = n.min(cols - col);
        self.selection_on_rows(row, row);
        self.grid().cells(row)[col as usize..cols as usize].rotate_left(n as usize);
        self.fill_row(row, cols - n, cols, blank);
        self.cursor.wrap_pending = false;
    }

    /// IL
    pub(crate) fn insert_lines(&mut self, n: i32) {
        if self.cursor.row < self.scroll_top || self.cursor.row > self.scroll_bottom {
            return;
        }
        let (row, bottom, blank) = (self.cursor.row, self.scroll_bottom, self.blank());
        self.selection_on_rows(row, bottom);
        self.grid().scroll_down(row, bottom, n, blank);
        self.set_cursor(row, 0);
    }

    /// DL
    pub(crate) fn delete_lines(&mut self, n: i32) {
        if self.cursor.row < self.scroll_top || self.cursor.row > self.scroll_bottom {
            return;
        }
        let (row, bottom, blank) = (self.cursor.row, self.scroll_bottom, self.blank());
        self.selection_on_rows(row, bottom);
        self.grid().scroll_up(row, bottom, n, blank);
        self.set_cursor(row, 0);
    }

    /// SU, within margins
    pub(crate) fn scroll_up(&mut self, n: i32) {
        self.scroll_region_up(n);
    }

    /// SD, within margins
    pub(crate) fn scroll_down(&mut self, n: i32) {
        let (top, bottom, blank) = (self.scroll_top, self.scroll_bottom, self.blank());
        self.selection_on_rows(top, bottom);
        self.grid().scroll_down(top, bottom, n, blank);
        self.scroll_images(n);
    }

    /// DECSTBM, 0-based
    pub(crate) fn set_margins(&mut self, top: i32, bottom: i32) {
        let top = top.clamp(0, self.rows - 1);
        let bottom = bottom.clamp(0, self.rows - 1);
        if top >= bottom {
            return;
        }
        self.scroll_top = top;
        self.scroll_bottom = bottom;
        self.cursor_to(0, 0);
    }

    // ---- tabs ----

    pub(crate) fn tab_forward(&mut self, mut n: i32) {
        let mut col = self.cursor.col;
        while n > 0 {
            n -= 1;
            col += 1;
            while col < self.cols - 1 && !self.tabs[col as usize] {
                col += 1;
            }
            if col >= self.cols - 1 {
                col = self.cols - 1;
                break;
            }
        }
        self.set_cursor(self.cursor.row, col);
    }

    pub(crate) fn tab_backward(&mut self, mut n: i32) {
        let mut col = self.cursor.col;
        while n > 0 && col > 0 {
            n -= 1;
            col -= 1;
            while col > 0 && !self.tabs[col as usize] {
                col -= 1;
            }
        }
        self.set_cursor(self.cursor.row, col);
    }

    pub(crate) fn tab_clear(&mut self, mode: u32) {
        match mode {
            0 => self.tabs[self.cursor.col as usize] = false,
            3 => self.tabs.fill(false),
            _ => {}
        }
    }

    // ---- printing ----

    fn wrap_line(&mut self) {
        let r = self.cursor.row;
        self.grid().row(r).wrapped = true;
        self.cursor.col = 0;
        self.index();
    }

    // Zero-width codepoints join the character written last.
    fn attach_combining(&mut self, cp: u32) {
        let mut col = if self.cursor.wrap_pending {
            self.cursor.col
        } else {
            self.cursor.col - 1
        };
        if col < 0 {
            return;
        }
        let row = self.cursor.row;
        let cells = self.cur_cells();
        if cells[col as usize].cp == CELL_SPACER && col > 0 {
            col -= 1;
        }
        let base = cells[col as usize].cp;
        if base == 0 || base == CELL_SPACER {
            return;
        }
        let composed = self.composed.add(base, cp);
        if composed != 0 {
            self.selection_on_rows(row, row);
            let r = self.grid().row(row);
            r.cells()[col as usize].cp = composed;
            r.dirty = true;
        }
    }

    pub(crate) fn print(&mut self, cp: u32) {
        let cp = if (0x5f..=0x7e).contains(&cp) && self.charsets[self.gl] == b'0' {
            DEC_SPECIAL[(cp - 0x5f) as usize] as u32
        } else {
            cp
        };

        let w = cp_width(cp) as i32;
        if w == 0 {
            self.attach_combining(cp);
            return;
        }

        if self.cursor.wrap_pending {
            if self.modes.autowrap {
                self.wrap_line();
            }
            self.cursor.wrap_pending = false;
        }

        if w == 2 && self.cursor.col == self.cols - 1 {
            if self.cols < 2 {
                return;
            }
            if self.modes.autowrap {
                let (row, col, cols, blank) =
                    (self.cursor.row, self.cursor.col, self.cols, self.blank());
                self.selection_on_rows(row, row);
                self.fill_row(row, col, cols, blank);
                self.wrap_line();
            } else {
                self.cursor.col = self.cols - 2;
            }
        }

        if self.modes.insert {
            self.insert_chars(w);
        }

        let row = self.cursor.row;
        self.selection_on_rows(row, row);
        let (col, cols, pen, link) = (
            self.cursor.col as usize,
            self.cols as usize,
            self.pen,
            self.link,
        );
        let r = self.grid().row(row);
        let cells = r.cells();

        // Writing w cells at col may split a wide character; blank the orphan.
        if cells[col].cp == CELL_SPACER && col > 0 {
            cells[col - 1].cp = 0;
        }
        let last = col + w as usize - 1;
        if last + 1 < cols && cells[last + 1].cp == CELL_SPACER {
            cells[last + 1].cp = 0;
        }

        let mut c = Cell {
            cp,
            fg: pen.fg,
            bg: pen.bg,
            ul: pen.ul,
            attrs: pen.attrs,
            tile_row: 0,
            tile_col: 0,
        };
        c.set_link(link);
        cells[col] = c;
        if w == 2 {
            cells[col + 1] = Cell {
                cp: CELL_SPACER,
                ..c
            };
        }
        r.dirty = true;
        self.last_cp = cp;

        let col = col as i32 + w;
        if col >= self.cols {
            self.cursor.col = self.cols - 1;
            self.cursor.wrap_pending = self.modes.autowrap;
        } else {
            self.cursor.col = col;
        }
        self.cursor_dirty = true;
    }

    // ---- cursor save/restore, alt screen ----

    pub(crate) fn save_cursor(&mut self) {
        let s = &mut self.saved[self.modes.alt_screen as usize];
        s.cursor = self.cursor;
        s.pen = self.pen;
        s.origin_mode = self.modes.origin;
        s.autowrap = self.modes.autowrap;
        s.charsets = self.charsets;
        s.gl = self.gl;
    }

    pub(crate) fn restore_cursor(&mut self) {
        let s = self.saved[self.modes.alt_screen as usize];
        self.cursor = s.cursor;
        self.cursor.row = self.cursor.row.clamp(0, self.rows - 1);
        self.cursor.col = self.cursor.col.clamp(0, self.cols - 1);
        self.pen = s.pen;
        self.modes.origin = s.origin_mode;
        self.modes.autowrap = s.autowrap;
        self.charsets = s.charsets;
        self.gl = s.gl;
        self.cursor_dirty = true;
    }

    pub(crate) fn set_alt_screen(&mut self, enable: bool, save_cursor: bool, clear: bool) {
        if enable == self.modes.alt_screen {
            return;
        }
        self.scroll_view_reset();
        self.selection_clear();
        if clear {
            self.graphics.delete(true, |p| p.is_on(true));
        }

        let cols = self.cols as usize;
        if enable {
            if save_cursor {
                self.save_cursor();
            }
            self.modes.alt_screen = true;
            if clear {
                let blank = self.blank();
                for r in 0..self.rows {
                    self.alt.row(r).fill(0, cols, blank);
                }
            }
        } else {
            if clear {
                for r in 0..self.rows {
                    self.alt.row(r).fill(0, cols, Cell::BLANK);
                }
            }
            self.modes.alt_screen = false;
            if save_cursor {
                self.restore_cursor();
            }
        }
        self.grid().mark_all_dirty();
        self.cursor_dirty = true;
    }

    // ---- C0 and ESC ----

    fn exec(&mut self, c: u8) {
        match c {
            0x07 => self.events.push(HostEvent::Bell),
            0x08 => {
                if self.cursor.col > 0 {
                    self.set_cursor(self.cursor.row, self.cursor.col - 1);
                } else {
                    self.cursor.wrap_pending = false;
                }
            }
            b'\t' => self.tab_forward(1),
            b'\n' | 0x0b | 0x0c => {
                self.index();
                if self.modes.newline {
                    self.cursor.col = 0;
                }
            }
            b'\r' => self.set_cursor(self.cursor.row, 0),
            0x0e => self.gl = 1, // SO
            0x0f => self.gl = 0, // SI
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, inter: &[u8], fin: u8) {
        match inter {
            [] => match fin {
                b'7' => self.save_cursor(),
                b'8' => self.restore_cursor(),
                b'D' => self.index(),
                b'E' => {
                    self.cursor.col = 0;
                    self.index();
                }
                b'H' => self.tabs[self.cursor.col as usize] = true,
                b'M' => self.reverse_index(),
                b'c' => self.reset(),
                b'=' => self.modes.app_keypad = true,
                b'>' => self.modes.app_keypad = false,
                b'\\' => {} // ST, already handled by the parser
                _ => crate::log_dbg!("term", "unhandled ESC {}", fin as char),
            },
            [i @ (b'(' | b')' | b'*' | b'+')] => {
                self.charsets[(i - b'(') as usize] = if fin == b'0' { b'0' } else { b'B' }
            }
            [b'#'] => {
                if fin == b'8' {
                    // DECALN
                    let e = Cell {
                        cp: 'E' as u32,
                        ..Cell::BLANK
                    };
                    self.selection_on_rows(0, self.rows - 1);
                    for r in 0..self.rows {
                        self.fill_row(r, 0, self.cols, e);
                    }
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                    self.set_cursor(0, 0);
                }
            }
            _ => crate::log_dbg!(
                "term",
                "unhandled ESC {}{}",
                String::from_utf8_lossy(inter),
                fin as char
            ),
        }
    }

    // ---- DCS ----

    // Sixel is the only DCS shape in scope: no private marker, final 'q'. Its
    // "Pi;Pa;Pv" header params are accepted by the parser but not acted on;
    // every other DCS use (DECRQSS, tmux passthrough, ReGIS, ...) is a no-op.
    fn dcs_dispatch(&mut self, private_marker: u8, fin: u8, data: &[u8]) {
        if private_marker != 0 || fin != b'q' {
            return;
        }
        let Some(img) = sixel::decode(data) else {
            return;
        };
        if img.rgba.len() > graphics::QUOTA_BYTES {
            return;
        }
        self.show_image(img.rgba, img.width, img.height);
    }
}

impl Perform for Term {
    fn print(&mut self, cp: u32) {
        Term::print(self, cp);
    }
    fn execute(&mut self, c: u8) {
        self.exec(c);
    }
    fn csi(&mut self, csi: &Csi) {
        self.csi_dispatch(csi);
    }
    fn esc(&mut self, inter: &[u8], fin: u8) {
        self.esc_dispatch(inter, fin);
    }
    fn osc(&mut self, data: &[u8], bel: bool) {
        self.osc_dispatch(data, bel);
    }
    fn apc(&mut self, data: &[u8]) {
        self.apc_dispatch(data);
    }
    fn dcs(&mut self, private_marker: u8, _params: &[u32], fin: u8, data: &[u8]) {
        self.dcs_dispatch(private_marker, fin, data);
    }
}
