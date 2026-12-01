//! CSI handlers: cursor, erase, insert/delete, SGR, DECSTBM, DECSET, DECRQM,
//! XTWINOPS, DA/DSR, kitty keyboard protocol push/pop/set/query.
use super::grid::{attr, color, kitty_kbd};
use super::{CursorStyle, MouseMode, Pen, SavedCursor, Term};
use crate::log_dbg;
use crate::vt::parser::Csi;

// Parses an extended color (38/48/58) starting at params[i]. Returns the index
// of the last parameter consumed and the color, 0 if the form is invalid.
fn parse_ext_color(c: &Csi, i: usize) -> (usize, u32) {
    let p = &c.params;
    if c.is_sub(i + 1) {
        // colon form: 38:5:n, 38:2:r:g:b or 38:2:colorspace:r:g:b
        let mut k = 0;
        while c.is_sub(i + 1 + k) {
            k += 1;
        }
        let kind = p[i + 1];
        let col = if kind == 5 && k >= 2 {
            color::make(color::PALETTE, p[i + 2] & 0xff)
        } else if kind == 2 && k >= 4 {
            let base = if k >= 5 { i + 3 } else { i + 2 };
            color::make(
                color::RGB,
                (p[base] & 0xff) << 16 | (p[base + 1] & 0xff) << 8 | (p[base + 2] & 0xff),
            )
        } else {
            0
        };
        return (i + k, col);
    }

    // semicolon form: 38;5;n or 38;2;r;g;b
    let n = c.nparams;
    if i + 1 >= n {
        return (i, 0);
    }
    match p[i + 1] {
        5 if i + 2 < n => (i + 2, color::make(color::PALETTE, p[i + 2] & 0xff)),
        2 if i + 4 < n => (
            i + 4,
            color::make(
                color::RGB,
                (p[i + 2] & 0xff) << 16 | (p[i + 3] & 0xff) << 8 | (p[i + 4] & 0xff),
            ),
        ),
        _ => (n - 1, 0), // malformed: stop parsing
    }
}

fn set_underline(pen: &mut Pen, style: u32) {
    pen.attrs = (pen.attrs & !attr::UNDERLINE_MASK)
        | (((style.min(5) as u16) << attr::UNDERLINE_SHIFT) & attr::UNDERLINE_MASK);
}

impl Term {
    fn sgr(&mut self, c: &Csi) {
        let pen = &mut self.pen;
        if c.nparams == 0 {
            *pen = Pen::default();
            return;
        }
        let mut i = 0;
        while i < c.nparams {
            let p = c.params[i];
            match p {
                0 => *pen = Pen::default(),
                1 => pen.attrs |= attr::BOLD,
                2 => pen.attrs |= attr::DIM,
                3 => pen.attrs |= attr::ITALIC,
                4 => {
                    if c.is_sub(i + 1) {
                        i += 1;
                        set_underline(pen, c.params[i]);
                    } else {
                        set_underline(pen, 1);
                    }
                }
                5 | 6 => pen.attrs |= attr::BLINK,
                7 => pen.attrs |= attr::REVERSE,
                8 => pen.attrs |= attr::INVISIBLE,
                9 => pen.attrs |= attr::STRIKE,
                21 => set_underline(pen, 2),
                22 => pen.attrs &= !(attr::BOLD | attr::DIM),
                23 => pen.attrs &= !attr::ITALIC,
                24 => set_underline(pen, 0),
                25 => pen.attrs &= !attr::BLINK,
                27 => pen.attrs &= !attr::REVERSE,
                28 => pen.attrs &= !attr::INVISIBLE,
                29 => pen.attrs &= !attr::STRIKE,
                30..=37 => pen.fg = color::make(color::PALETTE, p - 30),
                38 | 48 | 58 => {
                    let (last, col) = parse_ext_color(c, i);
                    i = last;
                    if col != 0 {
                        match p {
                            38 => pen.fg = col,
                            48 => pen.bg = col,
                            _ => pen.ul = col,
                        }
                    }
                }
                39 => pen.fg = 0,
                40..=47 => pen.bg = color::make(color::PALETTE, p - 40),
                49 => pen.bg = 0,
                53 => pen.attrs |= attr::OVERLINE,
                55 => pen.attrs &= !attr::OVERLINE,
                59 => pen.ul = 0,
                90..=97 => pen.fg = color::make(color::PALETTE, p - 90 + 8),
                100..=107 => pen.bg = color::make(color::PALETTE, p - 100 + 8),
                _ => {
                    // skip unknown sub-parameters along with their parent
                    while c.is_sub(i + 1) {
                        i += 1;
                    }
                    log_dbg!("csi", "unhandled SGR {p}");
                }
            }
            i += 1;
        }
    }

    fn decset(&mut self, mode: u32, enable: bool) {
        let mouse = |cur: MouseMode, m: MouseMode| {
            if enable {
                m
            } else if cur == m {
                MouseMode::Off
            } else {
                cur
            }
        };
        match mode {
            1 => self.modes.app_cursor_keys = enable,
            5 => {
                if self.modes.reverse_video != enable {
                    self.modes.reverse_video = enable;
                    self.grid().mark_all_dirty();
                }
            }
            6 => {
                self.modes.origin = enable;
                self.cursor_to(0, 0);
            }
            7 => self.modes.autowrap = enable,
            12 => {
                self.cursor_blink = enable;
                self.cursor_dirty = true;
            }
            25 => {
                self.modes.cursor_visible = enable;
                self.cursor_dirty = true;
            }
            1000 => self.modes.mouse_mode = mouse(self.modes.mouse_mode, MouseMode::Normal),
            1002 => self.modes.mouse_mode = mouse(self.modes.mouse_mode, MouseMode::Button),
            1003 => self.modes.mouse_mode = mouse(self.modes.mouse_mode, MouseMode::Any),
            1006 => self.modes.mouse_sgr = enable,
            1007 => self.modes.mouse_alt_scroll = enable,
            47 => self.set_alt_screen(enable, false, false),
            1047 => self.set_alt_screen(enable, false, !enable),
            1048 => {
                if enable {
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            1049 => self.set_alt_screen(enable, true, true),
            1004 => self.modes.focus_events = enable,
            2004 => self.modes.bracketed_paste = enable,
            2026 => self.modes.sync_updates = enable,
            _ => log_dbg!(
                "csi",
                "unhandled DEC mode {mode} ({})",
                if enable { "set" } else { "reset" }
            ),
        }
    }

    // ---- kitty keyboard protocol (CSI ... u); see input/ ----

    /// The flags active on the current screen.
    pub fn kitty_kbd_flags(&self) -> u8 {
        let k = &self.grid_ref().kitty_kbd;
        k.flags[k.idx]
    }

    // Push is a ring buffer, not a bounded stack: a push past the end evicts
    // the oldest entry by wrapping the index back to 0.
    fn kitty_kbd_push(&mut self, flags: u32) {
        let k = &mut self.grid().kitty_kbd;
        let idx = if k.idx + 1 >= k.flags.len() {
            0
        } else {
            k.idx + 1
        };
        k.flags[idx] = flags as u8 & kitty_kbd::SUPPORTED;
        k.idx = idx;
    }

    fn kitty_kbd_pop(&mut self, n: u32) {
        let k = &mut self.grid().kitty_kbd;
        let len = k.flags.len();
        let mut idx = k.idx;
        for _ in 0..(n as usize).min(len) {
            k.flags[idx] = 0; // also covers over-popping past the base
            idx = if idx == 0 { len - 1 } else { idx - 1 };
        }
        k.idx = idx;
    }

    fn kitty_kbd_set(&mut self, flags: u32, mode: u32) {
        let k = &mut self.grid().kitty_kbd;
        let cur = &mut k.flags[k.idx];
        let flags = flags as u8 & kitty_kbd::SUPPORTED;
        match mode {
            2 => *cur |= flags,
            3 => *cur &= !flags,
            _ => *cur = flags,
        }
    }

    // DECRQM status: 1 set, 2 reset, 0 not recognized
    fn dec_mode_status(&self, mode: u32) -> u32 {
        let m = &self.modes;
        let v = match mode {
            1 => m.app_cursor_keys,
            5 => m.reverse_video,
            6 => m.origin,
            7 => m.autowrap,
            12 => self.cursor_blink,
            25 => m.cursor_visible,
            47 | 1047 | 1049 => m.alt_screen,
            1000 => m.mouse_mode == MouseMode::Normal,
            1002 => m.mouse_mode == MouseMode::Button,
            1003 => m.mouse_mode == MouseMode::Any,
            1006 => m.mouse_sgr,
            1007 => m.mouse_alt_scroll,
            1004 => m.focus_events,
            2004 => m.bracketed_paste,
            2026 => m.sync_updates,
            _ => return 0,
        };
        if v { 1 } else { 2 }
    }

    fn ansi_mode_status(&self, mode: u32) -> u32 {
        match mode {
            4 => 2 - self.modes.insert as u32,
            20 => 2 - self.modes.newline as u32,
            _ => 0,
        }
    }

    fn xtwinops(&mut self, c: &Csi) {
        match c.param(0, 0) {
            14 => self.reply(&format!(
                "\x1b[4;{};{}t",
                self.rows * self.cell_height,
                self.cols * self.cell_width
            )),
            16 => self.reply(&format!("\x1b[6;{};{}t", self.cell_height, self.cell_width)),
            18 => self.reply(&format!("\x1b[8;{};{}t", self.rows, self.cols)),
            p => log_dbg!("csi", "unhandled XTWINOPS {p}"),
        }
    }

    fn ansi_mode(&mut self, mode: u32, enable: bool) {
        match mode {
            4 => self.modes.insert = enable,
            20 => self.modes.newline = enable,
            _ => log_dbg!("csi", "unhandled ANSI mode {mode}"),
        }
    }

    fn decscusr(&mut self, style: u32) {
        let (s, blink) = match style {
            0 => (CursorStyle::Bar, true),
            1 => (CursorStyle::Block, true),
            2 => (CursorStyle::Block, false),
            3 => (CursorStyle::Underline, true),
            4 => (CursorStyle::Underline, false),
            5 => (CursorStyle::Bar, true),
            6 => (CursorStyle::Bar, false),
            _ => (self.cursor_style, self.cursor_blink),
        };
        self.cursor_style = s;
        self.cursor_blink = blink;
        self.cursor_dirty = true;
    }

    fn soft_reset(&mut self) {
        self.modes.cursor_visible = true;
        self.modes.insert = false;
        self.modes.origin = false;
        self.modes.autowrap = true;
        self.modes.app_cursor_keys = false;
        self.modes.app_keypad = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.charsets = [b'B'; 4];
        self.gl = 0;
        self.pen = Pen::default();
        self.saved[self.modes.alt_screen as usize] = SavedCursor::default();
    }

    // Cursor row relative to the origin (DECOM)
    fn origin_row(&self) -> i32 {
        self.cursor.row
            - if self.modes.origin {
                self.scroll_top
            } else {
                0
            }
    }

    fn csi_plain(&mut self, c: &Csi) {
        let n = c.param(0, 1) as i32;
        match c.fin {
            b'@' => self.insert_chars(n),
            b'A' => self.cursor_up(n),
            b'B' => self.cursor_down(n),
            b'C' | b'a' => self.cursor_right(n),
            b'D' => self.cursor_left(n),
            b'E' => {
                self.cursor_down(n);
                self.cursor_left(self.cols);
            }
            b'F' => {
                self.cursor_up(n);
                self.cursor_left(self.cols);
            }
            b'G' | b'`' => self.cursor_to(self.origin_row(), n - 1),
            b'H' | b'f' => self.cursor_to(c.param(0, 1) as i32 - 1, c.param(1, 1) as i32 - 1),
            b'I' => self.tab_forward(n),
            b'J' => self.erase_display(c.param(0, 0)),
            b'K' => self.erase_line(c.param(0, 0)),
            b'L' => self.insert_lines(n),
            b'M' => self.delete_lines(n),
            b'P' => self.delete_chars(n),
            b'S' => self.scroll_up(n),
            b'T' => {
                if c.nparams <= 1 {
                    self.scroll_down(n);
                }
            }
            b'X' => self.erase_chars(n),
            b'Z' => self.tab_backward(n),
            b'b' => {
                if self.last_cp != 0 {
                    for _ in 0..n.min(65535) {
                        self.print(self.last_cp);
                    }
                }
            }
            b'c' => {
                if c.param(0, 0) == 0 {
                    self.reply("\x1b[?62;22c");
                }
            }
            b'd' => self.cursor_to(n - 1, self.cursor.col),
            b'e' => self.cursor_down(n),
            b'g' => self.tab_clear(c.param(0, 0)),
            b'h' | b'l' => {
                for &m in c.params() {
                    self.ansi_mode(m, c.fin == b'h');
                }
            }
            b'm' => self.sgr(c),
            b'n' => match c.param(0, 0) {
                5 => self.reply("\x1b[0n"),
                6 => self.reply(&format!(
                    "\x1b[{};{}R",
                    self.origin_row() + 1,
                    self.cursor.col + 1
                )),
                _ => {}
            },
            b'r' => self.set_margins(
                c.param(0, 1) as i32 - 1,
                c.param(1, self.rows as u32) as i32 - 1,
            ),
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b't' => self.xtwinops(c),
            f => log_dbg!("csi", "unhandled CSI {}", f as char),
        }
    }

    fn csi_private(&mut self, c: &Csi) {
        match c.fin {
            b'h' | b'l' => {
                for &m in c.params() {
                    self.decset(m, c.fin == b'h');
                }
            }
            b'J' => self.erase_display(c.param(0, 0)), // DECSED
            b'K' => self.erase_line(c.param(0, 0)),    // DECSEL
            b'n' => {
                if c.param(0, 0) == 6 {
                    self.reply(&format!(
                        "\x1b[?{};{}R",
                        self.origin_row() + 1,
                        self.cursor.col + 1
                    ));
                }
            }
            b'u' => self.reply(&format!("\x1b[?{}u", self.kitty_kbd_flags())),
            f => log_dbg!("csi", "unhandled CSI ? {}", f as char),
        }
    }

    pub(super) fn csi_dispatch(&mut self, c: &Csi) {
        match (c.intermediates(), c.private_marker, c.fin) {
            ([], 0, _) => self.csi_plain(c),
            ([], b'?', _) => self.csi_private(c),
            ([], b'>', b'c') => self.reply("\x1b[>1;10;0c"),
            ([], b'>', b'q') => self.reply("\x1bP>|astralia-kitty\x1b\\"),
            ([], b'>', b'u') => self.kitty_kbd_push(c.param(0, 0)),
            ([], b'<', b'u') => self.kitty_kbd_pop(c.param(0, 1)),
            ([], b'=', b'u') => self.kitty_kbd_set(c.param(0, 0), c.param(1, 1)),
            ([], b'>' | b'<' | b'=', _) => {}
            ([b'$'], m, b'p') => {
                // DECRQM
                let mode = c.param(0, 0);
                match m {
                    b'?' => self.reply(&format!("\x1b[?{mode};{}$y", self.dec_mode_status(mode))),
                    0 => self.reply(&format!("\x1b[{mode};{}$y", self.ansi_mode_status(mode))),
                    _ => {}
                }
            }
            ([b' '], 0, b'q') => self.decscusr(c.param(0, 0)),
            ([b'!'], 0, b'p') => self.soft_reset(),
            _ => log_dbg!(
                "csi",
                "unhandled CSI {}{}{}",
                if c.private_marker != 0 {
                    c.private_marker as char
                } else {
                    ' '
                },
                String::from_utf8_lossy(c.intermediates()),
                c.fin as char
            ),
        }
    }
}
