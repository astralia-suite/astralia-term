//! Terminal behavior driven through escape sequences, ported from test/term/*.c.
use super::grid::{CELL_SPACER, Cell, attr, color};
use super::selection::SelectionKind::{self, Char, Line, Word};
use super::*;

fn term(cols: i32, rows: i32) -> Term {
    Term::new(cols, rows)
}

// A row as ASCII: empty cells as ' ', spacers as '_', non-ASCII as '?'
fn cells_text(cells: &[Cell]) -> String {
    cells
        .iter()
        .map(|c| match c.cp {
            0 => ' ',
            CELL_SPACER => '_',
            cp if cp < 0x80 => cp as u8 as char,
            _ => '?',
        })
        .collect()
}

pub(super) fn row_text(t: &mut Term, r: i32) -> String {
    cells_text(t.grid().cells(r))
}

fn view_text(t: &mut Term, r: i32) -> String {
    cells_text(t.view_row(r).cells())
}

fn cell(t: &mut Term, r: i32, c: usize) -> Cell {
    t.grid().cells(r)[c]
}

fn cursor(t: &Term) -> (i32, i32) {
    (t.cursor.row, t.cursor.col)
}

fn take_reply(t: &mut Term) -> String {
    String::from_utf8(std::mem::take(&mut t.replies)).unwrap()
}

fn select(t: &mut Term, from: (i32, i32), to: Option<(i32, i32)>, kind: SelectionKind) {
    t.selection_start(from.0, from.1, kind);
    if let Some((c, r)) = to {
        t.selection_update(c, r);
    }
    t.selection_finish();
}

fn sel_text(t: &mut Term) -> Option<String> {
    t.selection_to_text()
}

// ---- grid (test_grid.c) ----

#[test]
fn print_and_wrap() {
    let mut t = term(5, 3);
    t.feed(b"abcde");
    assert_eq!(row_text(&mut t, 0), "abcde");
    assert_eq!(cursor(&t), (0, 4));
    assert!(t.cursor.wrap_pending);

    t.feed(b"f");
    assert_eq!(row_text(&mut t, 1), "f    ");
    assert!(t.grid().row(0).wrapped);
    assert_eq!(cursor(&t), (1, 1));

    // no autowrap: last column is overwritten
    t.feed(b"\x1b[?7l\x1b[3;1Hvwxyz12");
    assert_eq!(row_text(&mut t, 2), "vwxy2");
}

#[test]
fn scroll() {
    let mut t = term(3, 3);
    t.feed(b"a\r\nb\r\nc\r\nd");
    assert_eq!(row_text(&mut t, 0), "b  ");
    assert_eq!(row_text(&mut t, 1), "c  ");
    assert_eq!(row_text(&mut t, 2), "d  ");
    assert_eq!(t.grid().scrollback_used, 1);

    // scroll region rows 2..3: only those scroll
    t.feed(b"\x1b[2;3r\x1b[3;1H\nx");
    assert_eq!(row_text(&mut t, 0), "b  ");
    assert_eq!(row_text(&mut t, 1), "d  ");
    assert_eq!(row_text(&mut t, 2), "x  ");

    // reverse index at the top margin scrolls the region down
    t.feed(b"\x1b[2;1H\x1bM");
    assert_eq!(row_text(&mut t, 0), "b  ");
    assert_eq!(row_text(&mut t, 1), "   ");
    assert_eq!(row_text(&mut t, 2), "d  ");
}

#[test]
fn erase_and_edit() {
    let mut t = term(5, 2);
    t.feed(b"abcde\x1b[1;3H\x1b[K");
    assert_eq!(row_text(&mut t, 0), "ab   ");
    t.feed(b"\x1b[1;1Habcde\x1b[1;3H\x1b[1K");
    assert_eq!(row_text(&mut t, 0), "   de");
    t.feed(b"\x1b[1;1Habcde\x1b[1;2H\x1b[2P");
    assert_eq!(row_text(&mut t, 0), "ade  ");
    t.feed(b"\x1b[1;2H\x1b[2@");
    assert_eq!(row_text(&mut t, 0), "a  de");
    t.feed(b"\x1b[1;1Habcde\x1b[1;2H\x1b[3X");
    assert_eq!(row_text(&mut t, 0), "a   e");
    t.feed(b"\x1b[2J");
    assert_eq!(row_text(&mut t, 0), "     ");

    // background color erase
    t.feed(b"\x1b[41m\x1b[2K");
    assert_eq!(cell(&mut t, 0, 0).bg, color::make(color::PALETTE, 1));
}

#[test]
fn wide() {
    let mut t = term(4, 2);
    t.feed("中".as_bytes());
    assert_eq!(row_text(&mut t, 0), "?_  ");
    assert_eq!(cursor(&t), (0, 2));

    // wide char at the last column wraps
    t.feed("a中".as_bytes());
    assert_eq!(row_text(&mut t, 0), "?_a ");
    assert_eq!(row_text(&mut t, 1), "?_  ");

    // overwriting the spacer blanks the head
    t.feed(b"\x1b[1;2Hx");
    assert_eq!(row_text(&mut t, 0), " xa ");
}

#[test]
fn sgr() {
    let mut t = term(4, 1);
    t.feed(b"\x1b[1;4:3;38;5;196;48:2::1:2:3mx");
    let c = cell(&mut t, 0, 0);
    assert!(c.attrs & attr::BOLD != 0);
    assert_eq!((c.attrs & attr::UNDERLINE_MASK) >> attr::UNDERLINE_SHIFT, 3);
    assert_eq!(c.fg, color::make(color::PALETTE, 196));
    assert_eq!(c.bg, color::make(color::RGB, 0x010203));

    t.feed(b"\x1b[38;2;10;20;30;22;24my");
    let c = cell(&mut t, 0, 1);
    assert_eq!(c.fg, color::make(color::RGB, 0x0a141e));
    assert!(c.attrs & attr::BOLD == 0);
    assert!(c.attrs & attr::UNDERLINE_MASK == 0);

    t.feed(b"\x1b[mz");
    let c = cell(&mut t, 0, 2);
    assert!(c.fg == 0 && c.bg == 0 && c.attrs == 0);
}

#[test]
fn alt_screen() {
    let mut t = term(3, 2);
    t.feed(b"ab\x1b[?1049h");
    assert!(t.modes.alt_screen);
    assert_eq!(row_text(&mut t, 0), "   ");
    t.feed(b"xy\x1b[?1049l");
    assert!(!t.modes.alt_screen);
    assert_eq!(row_text(&mut t, 0), "ab ");
    assert_eq!(cursor(&t), (0, 2));
}

#[test]
fn replies() {
    let mut t = term(10, 5);
    t.feed(b"\x1b[3;4H\x1b[6n");
    assert_eq!(take_reply(&mut t), "\x1b[3;4R");
    t.feed(b"\x1b[c");
    assert_eq!(take_reply(&mut t), "\x1b[?62;22c");
    t.feed(b"\x1b[>q");
    assert!(take_reply(&mut t).contains("kitty"));
}

#[test]
fn default_cursor() {
    let mut t = term(4, 2);
    assert!(t.cursor_style == CursorStyle::Bar && t.cursor_blink);
    t.feed(b"\x1b[2 q");
    assert!(t.cursor_style == CursorStyle::Block && !t.cursor_blink);
    t.feed(b"\x1b[0 q");
    assert!(t.cursor_style == CursorStyle::Bar && t.cursor_blink);
}

#[test]
fn resize() {
    let mut t = term(4, 3);
    // The cursor sits after "cd", so at 2 columns it wraps onto its own row
    t.feed(b"a\r\nb\r\ncd");
    t.resize(2, 2);
    assert_eq!(row_text(&mut t, 0), "cd");
    assert_eq!(row_text(&mut t, 1), "  ");
    assert_eq!(cursor(&t), (1, 0));
    assert_eq!(t.grid().scrollback_used, 2);

    t.resize(5, 4);
    assert_eq!(row_text(&mut t, 0), "a    ");
    assert_eq!(row_text(&mut t, 1), "b    ");
    assert_eq!(row_text(&mut t, 2), "cd   ");
    assert_eq!(row_text(&mut t, 3), "     ");
    assert_eq!(cursor(&t), (2, 2));

    // The alternate screen truncates instead of reflowing
    t.feed(b"\x1b[?1049h\x1b[Hxyz12");
    t.resize(3, 4);
    assert_eq!(row_text(&mut t, 0), "xyz");
    assert_eq!(row_text(&mut t, 1), "   ");
}

#[test]
fn resize_clip() {
    let mut t = term(10, 3);
    // Unwrapped rows off the cursor line clip instead of wrapping, and come back
    t.feed(b"abcdefgh\r\n12345678\r\n");
    t.resize(5, 3);
    assert_eq!(row_text(&mut t, 0), "abcde");
    assert_eq!(row_text(&mut t, 1), "12345");
    assert_eq!(cursor(&t), (2, 0));
    assert_eq!(t.grid().scrollback_used, 0);
    t.resize(10, 3);
    assert_eq!(row_text(&mut t, 0), "abcdefgh  ");
    assert_eq!(row_text(&mut t, 1), "12345678  ");

    // An erase drops the hidden tail
    t.resize(5, 3);
    t.feed(b"\x1b[1;3H\x1b[K");
    t.resize(10, 3);
    assert_eq!(row_text(&mut t, 0), "ab        ");
    assert_eq!(row_text(&mut t, 1), "12345678  ");
}

#[test]
fn dec_graphics() {
    let mut t = term(3, 1);
    t.feed(b"\x1b(0q\x1b(Bq");
    assert_eq!(cell(&mut t, 0, 0).cp, 0x2500);
    assert_eq!(cell(&mut t, 0, 1).cp, 'q' as u32);
}

#[test]
fn reflow() {
    let mut t = term(10, 3);
    // A wrapped line re-wraps, and the cursor follows its text
    t.feed(b"abcdefghijKLM");
    assert_eq!(row_text(&mut t, 0), "abcdefghij");
    assert_eq!(cursor(&t), (1, 3));
    t.resize(5, 3);
    assert_eq!(row_text(&mut t, 0), "abcde");
    assert_eq!(row_text(&mut t, 1), "fghij");
    assert_eq!(row_text(&mut t, 2), "KLM  ");
    assert_eq!(cursor(&t), (2, 3));
    t.resize(10, 3);
    assert_eq!(row_text(&mut t, 0), "abcdefghij");
    assert_eq!(row_text(&mut t, 1), "KLM       ");
    assert_eq!(cursor(&t), (1, 3));

    // Growing taller pulls lines back out of scrollback
    let mut t = term(4, 2);
    t.feed(b"a\r\nb\r\nc");
    assert_eq!(t.grid().scrollback_used, 1);
    t.resize(4, 3);
    assert_eq!(t.grid().scrollback_used, 0);
    assert_eq!(row_text(&mut t, 0), "a   ");
    assert_eq!(row_text(&mut t, 1), "b   ");
    assert_eq!(row_text(&mut t, 2), "c   ");
    assert_eq!(cursor(&t), (2, 1));

    // Shrinking pushes lines into scrollback instead of dropping them
    t.resize(4, 1);
    assert_eq!(row_text(&mut t, 0), "c   ");
    assert_eq!(t.grid().scrollback_used, 2);
    assert_eq!(row_text(&mut t, -2), "a   ");

    // A wide character never splits across rows
    let mut t = term(5, 2);
    t.feed("ab中".as_bytes());
    t.resize(3, 2);
    assert_eq!(row_text(&mut t, 0), "ab ");
    assert_eq!(row_text(&mut t, 1), "?_ ");
}

#[test]
fn combining() {
    let mut t = term(5, 1);
    t.feed("e\u{301}x".as_bytes());
    assert_eq!(cursor(&t), (0, 2));
    let e_acute = cell(&mut t, 0, 0).cp;
    assert_eq!(t.composed.get(e_acute).unwrap().cps(), &['e' as u32, 0x301]);
    assert_eq!(cell(&mut t, 0, 1).cp, 'x' as u32);

    // Same chain reuses the same value; marks after a wide char go to its head
    t.feed("\re\u{301}中\u{301}".as_bytes());
    assert_eq!(cell(&mut t, 0, 0).cp, e_acute);
    let head = cell(&mut t, 0, 1).cp;
    assert_eq!(t.composed.get(head).unwrap().cps()[0], 0x4e2d);
    assert_eq!(cell(&mut t, 0, 2).cp, CELL_SPACER);
}

#[test]
fn mode_reports() {
    let mut t = term(10, 5);
    t.set_cell_size(8, 19);
    t.feed(b"\x1b[?2026$p");
    assert_eq!(take_reply(&mut t), "\x1b[?2026;2$y");
    t.feed(b"\x1b[?2026h\x1b[?2026$p");
    assert_eq!(take_reply(&mut t), "\x1b[?2026;1$y");
    assert!(t.modes.sync_updates);
    t.feed(b"\x1b[?9999$p");
    assert_eq!(take_reply(&mut t), "\x1b[?9999;0$y");
    t.feed(b"\x1b[4$p");
    assert_eq!(take_reply(&mut t), "\x1b[4;2$y");

    t.feed(b"\x1b[18t");
    assert_eq!(take_reply(&mut t), "\x1b[8;5;10t");
    t.feed(b"\x1b[14t");
    assert_eq!(take_reply(&mut t), "\x1b[4;95;80t");
    t.feed(b"\x1b[16t");
    assert_eq!(take_reply(&mut t), "\x1b[6;19;8t");

    t.feed(b"\x1b[?1004h\x1b[?2004h");
    assert!(t.modes.focus_events && t.modes.bracketed_paste);
}

#[test]
fn mouse_modes() {
    let mut t = term(10, 5);
    t.feed(b"\x1b[?1000h");
    assert_eq!(t.modes.mouse_mode, MouseMode::Normal);
    // switching tracking mode without resetting the old one first
    t.feed(b"\x1b[?1002h");
    assert_eq!(t.modes.mouse_mode, MouseMode::Button);
    // resetting a mode that isn't the active one is a no-op
    t.feed(b"\x1b[?1000l");
    assert_eq!(t.modes.mouse_mode, MouseMode::Button);
    t.feed(b"\x1b[?1002l");
    assert_eq!(t.modes.mouse_mode, MouseMode::Off);

    t.feed(b"\x1b[?1003h\x1b[?1006h\x1b[?1007h");
    assert_eq!(t.modes.mouse_mode, MouseMode::Any);
    assert!(t.modes.mouse_sgr && t.modes.mouse_alt_scroll);

    t.feed(b"\x1b[?1000$p");
    assert_eq!(take_reply(&mut t), "\x1b[?1000;2$y"); // off
    t.feed(b"\x1b[?1003$p");
    assert_eq!(take_reply(&mut t), "\x1b[?1003;1$y"); // on
    t.feed(b"\x1b[?1006$p");
    assert_eq!(take_reply(&mut t), "\x1b[?1006;1$y");
    t.feed(b"\x1b[?1007$p");
    assert_eq!(take_reply(&mut t), "\x1b[?1007;1$y");

    // DECSTR (soft reset) doesn't touch mouse tracking, matching xterm
    t.feed(b"\x1b[!p");
    assert_eq!(t.modes.mouse_mode, MouseMode::Any);
    assert!(t.modes.mouse_sgr && t.modes.mouse_alt_scroll);

    // RIS (full reset) clears everything, including mouse tracking
    t.reset();
    assert_eq!(t.modes.mouse_mode, MouseMode::Off);
    assert!(!t.modes.mouse_sgr && !t.modes.mouse_alt_scroll);
}

#[test]
fn scroll_view() {
    let mut t = term(3, 2);
    t.feed(b"1\r\n2\r\n3\r\n4");
    assert_eq!(t.grid().scrollback_used, 2);
    t.scroll_view(1);
    assert_eq!(t.view_offset, 1);
    assert_eq!(view_text(&mut t, 0), "2  ");

    // New output keeps the scrolled-back view on the same text
    t.feed(b"\r\n5");
    assert_eq!(t.view_offset, 2);
    assert_eq!(view_text(&mut t, 0), "2  ");

    t.scroll_view(100);
    assert_eq!(t.view_offset, 3);
    t.scroll_view_reset();
    assert_eq!(t.view_offset, 0);
    assert_eq!(view_text(&mut t, 1), "5  ");
}

#[test]
fn selection_click() {
    let mut t = term(20, 3);
    t.feed(b"foo bar,baz 1.2.3.4");

    // A plain click with no drag deselects (xterm-style)
    select(&mut t, (2, 0), None, Char);
    assert!(!t.selection.active);

    // Character selection: click-drag
    select(&mut t, (0, 0), Some((2, 0)), Char);
    assert!(t.selection.active);
    assert_eq!(sel_text(&mut t).as_deref(), Some("foo"));

    // Word selection: a letter selects the run of word chars, a punctuation run on its own
    select(&mut t, (5, 0), None, Word);
    assert_eq!(sel_text(&mut t).as_deref(), Some("bar"));
    select(&mut t, (7, 0), None, Word);
    assert_eq!(sel_text(&mut t).as_deref(), Some(","));
    // '.' is a word char, so an address selects whole
    select(&mut t, (14, 0), None, Word);
    assert_eq!(sel_text(&mut t).as_deref(), Some("1.2.3.4"));
    // Dragging a word selection extends a whole word at a time
    select(&mut t, (5, 0), Some((9, 0)), Word);
    assert_eq!(sel_text(&mut t).as_deref(), Some("bar,baz"));

    // Line selection spans a soft-wrapped logical line
    let mut t = term(5, 4);
    t.feed(b"abcdefghij");
    select(&mut t, (2, 1), None, Line);
    assert_eq!(sel_text(&mut t).as_deref(), Some("abcdefghij"));
}

#[test]
fn selection_extract() {
    let mut t = term(10, 2);
    t.feed(b"a\x1b[5Gb");
    // Untouched cells between real text collapse to a single space
    select(&mut t, (0, 0), Some((4, 0)), Char);
    assert_eq!(sel_text(&mut t).as_deref(), Some("a b"));
    // Trailing untouched cells at the end of a row are dropped entirely
    select(&mut t, (0, 0), Some((9, 0)), Char);
    assert_eq!(sel_text(&mut t).as_deref(), Some("a b"));

    // A composed cell's whole chain is emitted
    let mut t = term(5, 1);
    t.feed("e\u{301}x".as_bytes());
    select(&mut t, (0, 0), Some((1, 0)), Char);
    assert_eq!(sel_text(&mut t).as_deref(), Some("e\u{301}x"));
}

#[test]
fn selection_scroll_and_resize() {
    let mut t = term(5, 2);
    t.feed(b"111\r\n222");
    select(&mut t, (0, 0), Some((2, 0)), Char);
    assert_eq!(sel_text(&mut t).as_deref(), Some("111"));

    // A full-screen scroll pushes the selected line into scrollback, pinned to its content
    t.feed(b"\r\n333");
    assert!(t.selection.active);
    assert_eq!(t.selection.coords.start.row, -1);
    assert_eq!(sel_text(&mut t).as_deref(), Some("111"));

    // Scrolled far enough that the ring overwrites it: selection clears
    for _ in 0..1001 {
        t.feed(b"\r\nx");
    }
    assert!(!t.selection.active);

    // A completed selection's coordinates survive a reflow resize
    let mut t = term(10, 3);
    t.feed(b"ab\r\ncd\r\nef");
    select(&mut t, (0, 1), Some((1, 1)), Char);
    assert_eq!(sel_text(&mut t).as_deref(), Some("cd"));
    t.resize(6, 3);
    assert!(t.selection.active);
    assert_eq!(sel_text(&mut t).as_deref(), Some("cd"));

    // An in-progress drag is cancelled outright by a resize
    t.selection_start(0, 2, Char);
    assert!(t.selection.ongoing);
    t.resize(8, 3);
    assert!(!t.selection.active && !t.selection.ongoing);
}

#[test]
fn selection_cancel() {
    let mut t = term(10, 3);
    t.feed(b"abc");
    select(&mut t, (0, 0), Some((2, 0)), Char);
    assert!(t.selection.active);
    // RIS clears it
    t.feed(b"\x1bc");
    assert!(!t.selection.active);

    t.feed(b"abc");
    select(&mut t, (0, 0), Some((2, 0)), Char);
    assert!(t.selection.active);
    // Switching to the alternate screen clears it too
    t.feed(b"\x1b[?1049h");
    assert!(!t.selection.active);

    // Output on another row leaves it alone; writing to a selected row,
    // erasing it, or scrolling it within a region clears it (kitty-style)
    let mut t = term(10, 3);
    t.feed(b"abc\r\ndef\r\n");
    select(&mut t, (0, 0), Some((2, 0)), Char);
    t.feed(b"x");
    assert!(t.selection.active);
    t.feed(b"\x1b[1;5Hy");
    assert!(!t.selection.active);

    let changes: [&[u8]; 6] = [
        b"\x1b[2J",
        b"\x1b[1;1H\x1b[K",
        b"\x1b[1;1H\x1b[P",
        b"\x1b[1;1H\x1b[L",
        b"\x1b[1;1H\x1bM",
        b"\x1b[1;2r\x1b[2;1H\n",
    ];
    for change in changes {
        t.feed(b"\x1bcabc");
        select(&mut t, (0, 0), Some((2, 0)), Char);
        assert!(t.selection.active);
        t.feed(change);
        assert!(!t.selection.active, "{change:?}");
    }
}

// fastfetch output whose sixel logo once failed to advance the cursor, so its
// compensating "CSI 9 A" overshot and box labels collided with stale text.
#[test]
fn fastfetch_sixel_regression() {
    let mut t = term(187, 47);
    t.set_cell_size(10, 23);
    t.feed(include_bytes!(
        "../../testdata/fastfetch-sixel-regression.raw"
    ));
    for r in 0..t.rows {
        let text = row_text(&mut t, r);
        assert!(!text.contains("memm"), "row {r} corrupted: [{text}]");
    }

    // Shrinking then widening restores the logo and box cell-for-cell
    let before: Vec<Vec<Cell>> = (0..t.rows).map(|r| t.grid().cells(r).to_vec()).collect();
    t.resize(60, 47);
    t.resize(187, 47);
    for r in 0..t.rows {
        assert_eq!(
            t.grid().cells(r),
            &before[r as usize][..],
            "row {r} changed across resize"
        );
    }
}

// fastfetch --logo-type kitty sends an anonymous (no i=) chunked a=T: it must
// display, and must not get a reply that leaks into the next prompt.
#[test]
fn fastfetch_kitty_regression() {
    let mut t = term(92, 47);
    t.set_cell_size(10, 23);
    t.feed(include_bytes!(
        "../../testdata/fastfetch-kitty-regression.raw"
    ));
    assert!(t.replies.is_empty());
    let p = t.graphics.placements()[0];
    assert!(p.is_on(false) && (p.row, p.col) == (0, 0));
}

// ---- OSC (test_osc.c) ----

fn last_title(t: &Term) -> Option<String> {
    t.events.iter().rev().find_map(|e| match e {
        HostEvent::Title(s) => Some(String::from_utf8_lossy(s).into_owned()),
        _ => None,
    })
}

fn last_clip(t: &Term) -> Option<(u8, String)> {
    t.events.iter().rev().find_map(|e| match e {
        HostEvent::Clipboard(target, s) => Some((*target, String::from_utf8_lossy(s).into_owned())),
        _ => None,
    })
}

#[test]
fn osc_title() {
    let mut t = term(10, 2);
    t.feed(b"\x1b]0;hello\x07");
    assert_eq!(last_title(&t).as_deref(), Some("hello"));
    t.feed("\x1b]2;wörld;x\x1b\\".as_bytes());
    assert_eq!(last_title(&t).as_deref(), Some("wörld;x"));
}

#[test]
fn osc_colors() {
    let mut t = term(10, 2);
    // Queries answer with the request's terminator
    t.feed(b"\x1b]4;1;?\x07");
    assert_eq!(take_reply(&mut t), "\x1b]4;1;rgb:cccc/9393/9393\x07");
    t.feed(b"\x1b]11;?\x1b\\");
    assert_eq!(take_reply(&mut t), "\x1b]11;rgb:0000/0000/0000\x1b\\");

    t.colors_changed = false;
    t.feed(b"\x1b]4;1;rgb:ff/80/0;2;#123456\x07");
    assert_eq!(t.palette[1], 0xff8000);
    assert_eq!(t.palette[2], 0x123456);
    assert!(t.colors_changed);
    t.feed(b"\x1b]4;3;rgb:ffff/0/8080\x07");
    assert_eq!(t.palette[3], 0xff0080);

    // 10 with two arguments sets fg, and bg would be next; bg stays black
    t.feed(b"\x1b]10;#ffffff;#101010\x07");
    assert!(t.default_fg == 0xffffff && t.default_bg == 0);
    t.feed(b"\x1b]12;#00ff00\x07");
    assert!(t.cursor_color_set && t.cursor_color == 0x00ff00);

    t.feed(b"\x1b]104;1\x07");
    assert!(t.palette[1] == t.initial_palette[1] && t.palette[2] == 0x123456);
    t.feed(b"\x1b]104\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07");
    assert_eq!(t.palette[2], t.initial_palette[2]);
    assert!(t.default_fg == t.initial_fg && t.default_bg == t.initial_bg);
    assert!(!t.cursor_color_set);

    // Malformed specs are ignored
    t.feed(b"\x1b]4;1;rgb:zz/0/0\x07\x1b]4;999;#ffffff\x07");
    assert_eq!(t.palette[1], t.initial_palette[1]);
}

#[test]
fn osc_clipboard() {
    let mut t = term(10, 2);
    t.feed(b"\x1b]52;c;aGVsbG8gd29ybGQ=\x07");
    assert_eq!(last_clip(&t), Some((b'c', "hello world".into())));
    t.feed(b"\x1b]52;p;Zm9v\x1b\\");
    assert_eq!(last_clip(&t), Some((b'p', "foo".into())));

    // Reads are denied: no reply, clipboard untouched
    let n = t.events.len();
    t.feed(b"\x1b]52;c;?\x07");
    t.feed(b"\x1b]52;c;!!!\x07");
    assert!(t.replies.is_empty());
    assert_eq!(t.events.len(), n);
}

#[test]
fn osc_hyperlinks() {
    let mut t = term(10, 3);
    let link = |t: &mut Term, r, c| cell(t, r, c).link();

    // Cells written inside the link carry its handle; cells outside carry none
    t.feed(b"a\x1b]8;;https://a.example/x\x1b\\bc\x1b]8;;\x1b\\d");
    assert_eq!(link(&mut t, 0, 0), 0);
    let h = link(&mut t, 0, 1);
    assert!(h != 0 && link(&mut t, 0, 2) == h);
    assert_eq!(link(&mut t, 0, 3), 0);
    let l = t.hyperlinks.get(h).unwrap();
    assert!(&*l.uri == "https://a.example/x" && l.id.is_empty());

    // Same (id, uri) dedups; a different id does not; URIs may hold ';' and BEL terminates
    t.feed(b"\r\n\x1b]8;id=k:foo=bar;https://b.example/?q=1;2\x07E\x1b]8;;\x07");
    let h2 = link(&mut t, 1, 0);
    let l = t.hyperlinks.get(h2).unwrap();
    assert!(h2 != 0 && h2 != h && &*l.id == "k" && &*l.uri == "https://b.example/?q=1;2");
    t.feed(b"\x1b]8;id=k;https://b.example/?q=1;2\x07F\x1b]8;;\x07");
    assert_eq!(link(&mut t, 1, 1), h2);
    t.feed(b"\x1b]8;id=j;https://b.example/?q=1;2\x07G\x1b]8;;\x07");
    assert_ne!(link(&mut t, 1, 2), h2);

    // SGR reset does not close a link; erasing a cell removes it
    t.feed(b"\r\n\x1b]8;;https://a.example/x\x1b\\\x1b[0mH\x1b[0m");
    assert_eq!(link(&mut t, 2, 0), h);
    t.feed(b"\x1b]8;;\x1b\\\r\x1b[K");
    assert_eq!(link(&mut t, 2, 0), 0);

    // Survives scrolling into history
    t.feed(b"\r\n");
    assert_eq!(link(&mut t, 0, 0), h2);
    assert_eq!(link(&mut t, -1, 1), h);

    // An over-long URI is rejected and closes any open link
    let mut big = b"\x1b]8;;http://".to_vec();
    big.extend(std::iter::repeat_n(b'x', hyperlink::MAX_URI));
    big.extend_from_slice(b"\x07Z");
    t.feed(b"\x1b]8;;http://ok\x07");
    t.feed(&big);
    assert_eq!(link(&mut t, 2, 0), 0);

    // Reset drops the table and the open link
    t.feed(b"\x1b]8;;http://ok\x07\x1bc");
    assert!(t.link == 0 && t.hyperlinks.is_empty());
}

// ---- palette file (test_palette.c) ----

#[test]
fn palette_apply() {
    let mut t = term(10, 2);
    let p = PaletteFile::parse(
        b"fg=aaaaaa\nbg=111111\ncursor=00ff00\ncolor1=ff0000\ncolor2=00ff00\ncolor5=9b57f5\n",
    )
    .unwrap();
    t.colors_changed = false;
    t.apply_palette(&p);
    assert!(t.colors_changed);
    assert!(t.default_fg == 0xaaaaaa && t.default_bg == 0); // bg= is ignored: always black
    assert!(t.palette[1] == 0xff0000 && t.initial_palette[1] == 0xff0000);
    assert!(t.cursor_color_set && t.cursor_color == 0x00ff00);
    assert_eq!(t.link_fg, 0x9b57f5);

    // A program override survives a reload, but the reset target moves
    t.feed(b"\x1b]4;1;#123456\x07\x1b]11;#222222\x07\x1b]12;#333333\x07");
    let p =
        PaletteFile::parse(b"fg=bbbbbb\nbg=000000\ncursor=ffffff\ncolor1=0000ff\ncolor2=00ffff\n")
            .unwrap();
    t.apply_palette(&p);
    assert!(t.palette[1] == 0x123456 && t.initial_palette[1] == 0x0000ff);
    assert_eq!(t.palette[2], 0x00ffff);
    assert_eq!(t.default_fg, 0xbbbbbb);
    assert!(t.default_bg == 0 && t.initial_bg == 0); // OSC 11 and bg= leave it black
    assert_eq!(t.cursor_color, 0x333333);
    assert_eq!(t.link_fg, 0x9b57f5);

    t.feed(b"\x1b]104\x07\x1b]111\x07\x1b]112\x07");
    assert_eq!(t.palette[1], 0x0000ff);
    assert_eq!(t.default_bg, 0x000000);
    assert!(t.cursor_color_set && t.cursor_color == 0xffffff);
}

// ---- links (test_url.c) ----

// URI at (row, col) compared with want (None = no link); range checked if found.
fn link_is(
    t: &mut Term,
    row: i32,
    col: i32,
    want: Option<&str>,
    r0: i32,
    c0: i32,
    r1: i32,
    c1: i32,
) -> bool {
    let got = t.url_at(row, col);
    match (want, &got) {
        (None, None) => true,
        (Some(w), Some((r, uri))) => {
            uri == w && (r.start.row, r.start.col, r.end.row, r.end.col) == (r0, c0, r1, c1)
        }
        _ => {
            eprintln!("  at {row},{col}: got {:?}", got.map(|g| g.1));
            false
        }
    }
}

#[test]
fn url_osc8() {
    let mut t = term(20, 3);
    t.feed(b"a \x1b]8;id=1;file:///x;y\x1b\\link\x1b[0m\x1b]8;;\x1b\\ b\r\n");
    assert!(link_is(&mut t, 0, 0, None, 0, 0, 0, 0));
    assert!(link_is(&mut t, 0, 2, Some("file:///x;y"), 0, 2, 0, 5));
    assert!(link_is(&mut t, 0, 5, Some("file:///x;y"), 0, 2, 0, 5)); // SGR 0 keeps the link
    assert!(link_is(&mut t, 0, 7, None, 0, 0, 0, 0));
    let mut mask = [false; 20];
    t.url_row_links(0, &mut mask);
    assert!(!mask[1] && mask[2] && mask[5] && !mask[6]);

    t.feed(b"\x1b[1;3H\x1b[K\r\n"); // erase drops it
    assert!(link_is(&mut t, 0, 3, None, 0, 0, 0, 0));
}

#[test]
fn url_text() {
    let mut t = term(20, 4);
    // Soft-wraps after "c_(", so the URL continues on row 1
    t.feed(b"see (https://a.b/c_(d)).\r\n");
    assert!(link_is(
        &mut t,
        0,
        10,
        Some("https://a.b/c_(d)"),
        0,
        5,
        1,
        1
    ));
    assert!(link_is(&mut t, 1, 0, Some("https://a.b/c_(d)"), 0, 5, 1, 1));
    assert!(link_is(&mut t, 1, 2, None, 0, 0, 0, 0)); // unbalanced ')' trimmed
    assert!(link_is(&mut t, 0, 4, None, 0, 0, 0, 0));

    t.feed(b"xhttps://q foo:bar\r\nmailto:x@y, https://");
    let mut mask = [false; 20];
    assert!(link_is(&mut t, 3, 2, None, 0, 0, 0, 0)); // the cursor's line: still being typed
    t.url_row_links(3, &mut mask);
    assert!(!mask[0]);
    // Full-screen apps have no typing line. The C test flipped the mode flag
    // alone; here the active grid follows it, so draw the line on the alt screen.
    t.feed(b"\x1b[?1047h\x1b[4;1Hmailto:x@y, https://");
    assert!(link_is(&mut t, 3, 2, Some("mailto:x@y"), 3, 0, 3, 9));
    t.feed(b"\x1b[?1047l");

    t.feed(b"\x1b[3;1H"); // cursor off the line, as after Enter
    assert!(link_is(&mut t, 2, 3, None, 0, 0, 0, 0));
    assert!(link_is(&mut t, 2, 12, None, 0, 0, 0, 0));
    assert!(link_is(&mut t, 3, 2, Some("mailto:x@y"), 3, 0, 3, 9));
    assert!(link_is(&mut t, 3, 14, None, 0, 0, 0, 0)); // scheme alone

    t.url_row_links(0, &mut mask);
    assert!(!mask[4] && mask[5] && mask[19]);
    t.url_row_links(1, &mut mask);
    assert!(mask[0] && mask[1] && !mask[2]);
    t.url_row_links(3, &mut mask);
    assert!(mask[0] && mask[9] && !mask[10] && !mask[19]);

    t.url_hover(3, 2);
    assert!(t.link_hover.active && t.link_hover.range.end.col == 9);
    t.url_hover(3, 11);
    assert!(!t.link_hover.active);
}

// ---- kitty graphics (test_graphics.c) ----

mod gfx {
    use super::*;
    use crate::core::base64;
    use graphics::QUOTA_BYTES;
    use std::time::{Duration, Instant};

    // One full "ESC _G <ctrl>;<payload> ESC \" command; returns the reply.
    fn send_apc(t: &mut Term, ctrl: &str, payload: &[u8]) -> String {
        t.replies.clear();
        t.feed(format!("\x1b_G{ctrl};").as_bytes());
        t.feed(base64::encode(payload).as_bytes());
        t.feed(b"\x1b\\");
        take_reply(t)
    }

    fn ok(id: u32) -> String {
        format!("\x1b_Gi={id};OK\x1b\\")
    }

    fn ok_p(id: u32, placement: u32) -> String {
        format!("\x1b_Gi={id},p={placement};OK\x1b\\")
    }

    fn rgba(t: &mut Term, id: u32) -> Option<Vec<u8>> {
        t.graphics.find(id).map(|i| i.pixels.to_vec())
    }

    fn has(t: &mut Term, id: u32) -> bool {
        t.graphics.find(id).is_some()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        miniz_oxide::deflate::compress_to_vec_zlib(data, 6)
    }

    fn png_rgba(w: u32, h: u32, px: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(px).unwrap();
        out
    }

    // The newest placement on the active screen whose top left cell is (r, c)
    fn nonvirtual_at(t: &Term, r: i32, c: i32) -> Option<graphics::Placement> {
        let alt = t.modes.alt_screen;
        let mut all = t.graphics.placements().iter().rev().copied();
        all.find(|p| p.is_on(alt) && (p.row, p.col) == (r, c))
    }

    fn is_image(t: &Term, r: i32, c: i32) -> bool {
        nonvirtual_at(t, r, c).is_some()
    }

    fn placed(t: &Term) -> graphics::Placement {
        *t.graphics.placements().last().unwrap()
    }

    // Transmits image `id`, w x h px of 0, and places it with `keys` at (row, col).
    fn put(t: &mut Term, id: u32, (w, h): (usize, usize), (row, col): (i32, i32), keys: &str) {
        t.cursor.row = row;
        t.cursor.col = col;
        let ctrl = format!("a=T,f=8,s={w},v={h},i={id},{keys}");
        assert!(send_apc(t, &ctrl, &vec![0; w * h]).contains("OK"));
    }

    // A path unique to this process, so parallel test runs don't collide
    fn tmp(name: &str) -> String {
        format!("/tmp/astralia-rs-test-{}-{name}", std::process::id())
    }

    #[test]
    fn transmit_rgba() {
        let mut t = term(10, 2);
        let px: Vec<u8> = (0..16).collect();
        assert_eq!(send_apc(&mut t, "f=32,s=2,v=2,i=1,a=T", &px), ok(1));
        let img = t.graphics.find(1).unwrap();
        assert!(img.width == 2 && img.height == 2 && **img.pixels == px[..]);
    }

    #[test]
    fn transmit_rgb24_expands_alpha() {
        let mut t = term(10, 2);
        let px = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        assert_eq!(send_apc(&mut t, "f=24,s=2,v=2,i=2,a=T", &px), ok(2));
        let got = rgba(&mut t, 2).unwrap();
        for i in 0..4 {
            assert_eq!(
                &got[4 * i..4 * i + 4],
                &[px[3 * i], px[3 * i + 1], px[3 * i + 2], 0xff]
            );
        }
    }

    #[test]
    fn quiet_modes() {
        let mut t = term(10, 2);
        let px = [1, 2, 3, 4];
        // q=1 suppresses the OK reply on success.
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=1,i=3,a=T,q=1", &px), "");
        assert!(has(&mut t, 3));
        // q=2 suppresses the error reply on failure (bad format here).
        assert_eq!(send_apc(&mut t, "f=7,s=1,v=1,i=4,a=T,q=2", &px), "");
        assert!(!has(&mut t, 4));
        // q=2 suppresses the OK reply as well, as kitty does.
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=1,i=5,a=T,q=2", &px), "");
        assert!(has(&mut t, 5));
        // Default (q=0) reports both.
        assert!(send_apc(&mut t, "f=7,s=1,v=1,i=4,a=T", &px).starts_with("\x1b_Gi=4;EINVAL"));
    }

    #[test]
    fn query_does_not_store() {
        let mut t = term(10, 2);
        assert_eq!(
            send_apc(&mut t, "f=32,s=1,v=1,i=9,a=q", &[5, 6, 7, 8]),
            ok(9)
        );
        assert!(!has(&mut t, 9));
    }

    #[test]
    fn delete() {
        let mut t = term(10, 2);
        let px = [0; 4];
        send_apc(&mut t, "f=32,s=1,v=1,i=11,a=T", &px);
        send_apc(&mut t, "f=32,s=1,v=1,i=12,a=T", &px);
        assert!(has(&mut t, 11) && has(&mut t, 12));

        // Lowercase deletes placements only; the image data stays.
        assert_eq!(send_apc(&mut t, "a=d,d=i,i=11", b""), "");
        assert!(has(&mut t, 11));
        assert!(!is_image(&t, 0, 0));

        assert_eq!(send_apc(&mut t, "a=d,d=I,i=11", b""), "");
        assert!(!has(&mut t, 11) && has(&mut t, 12));

        send_apc(&mut t, "a=d,d=a", b"");
        assert!(has(&mut t, 12));
        send_apc(&mut t, "a=d,d=A", b""); // it had no placement left to remove
        assert!(has(&mut t, 12));
        send_apc(&mut t, "a=p,i=12", b"");
        send_apc(&mut t, "a=d,d=A", b"");
        assert!(!has(&mut t, 12));
        assert!(send_apc(&mut t, "a=d,d=k,i=12", b"").starts_with("\x1b_Gi=12;EINVAL"));
    }

    #[test]
    fn chunked_transmission() {
        let mut t = term(10, 2);
        let px: Vec<u8> = (0..16).map(|i| i * 3).collect();
        let b64 = base64::encode(&px);
        let split = (b64.len() / 2) & !3; // keep the first part a multiple of 4

        t.feed(b"\x1b_Gf=32,s=2,v=2,i=20,a=T,m=1;");
        t.feed(&b64.as_bytes()[..split]);
        t.feed(b"\x1b\\");
        assert!(t.replies.is_empty()); // no reply until the final chunk

        t.feed(b"\x1b_Gm=0;");
        t.feed(&b64.as_bytes()[split..]);
        t.feed(b"\x1b\\");
        assert_eq!(take_reply(&mut t), ok(20));
        assert_eq!(rgba(&mut t, 20).unwrap(), px);
    }

    #[test]
    fn zlib_compressed() {
        let mut t = term(10, 2);
        let px: Vec<u8> = (0..64u32).map(|i| (i * 7 + 1) as u8).collect();
        assert_eq!(
            send_apc(&mut t, "f=32,s=4,v=4,i=30,a=T,o=z", &zlib(&px)),
            ok(30)
        );
        assert_eq!(rgba(&mut t, 30).unwrap(), px);
    }

    #[test]
    fn png_roundtrip() {
        let mut t = term(10, 2);
        let px: Vec<u8> = (0..24u32).map(|i| (i * 11 + 5) as u8).collect();
        assert_eq!(
            send_apc(&mut t, "f=100,i=40,a=T", &png_rgba(3, 2, &px)),
            ok(40)
        );
        let img = t.graphics.find(40).unwrap();
        assert!(img.width == 3 && img.height == 2 && **img.pixels == px[..]);
    }

    // A single image over the quota is rejected outright (ENOSPC), and the
    // least-recently-used image is evicted once the total exceeds it.
    #[test]
    fn quota() {
        let mut t = term(10, 2);
        let (over_w, over_h) = (8192, 2050); // 64 MiB + 64 KiB
        let comp = zlib(&vec![0; over_w * over_h * 4]);
        assert!(
            send_apc(
                &mut t,
                &format!("f=32,s={over_w},v={over_h},i=50,a=T,o=z"),
                &comp
            )
            .starts_with("\x1b_Gi=50;ENOSPC")
        );
        assert!(!has(&mut t, 50));

        // 40 MiB + 30 MiB exceed the quota: the older is evicted once the newer is stored.
        let a = zlib(&vec![0; 4096 * 2560 * 4]);
        let b = zlib(&vec![0; 4096 * 1920 * 4]);
        assert_eq!(
            send_apc(&mut t, "f=32,s=4096,v=2560,i=51,a=T,o=z", &a),
            ok(51)
        );
        assert!(has(&mut t, 51));
        assert_eq!(
            send_apc(&mut t, "f=32,s=4096,v=1920,i=52,a=T,o=z", &b),
            ok(52)
        );
        assert!(!has(&mut t, 51)); // evicted
        assert!(has(&mut t, 52));
        assert!(t.graphics.total_bytes() <= QUOTA_BYTES);
    }

    // N=1: an unplaced transient image is evicted before an older plain one;
    // once it has a placement, plain LRU order applies again.
    #[test]
    fn transient_evicted_first() {
        let mut t = term(10, 2);
        let mb20 = zlib(&vec![0; 4096 * 1280 * 4]);
        let mb30 = zlib(&vec![0; 4096 * 1920 * 4]);
        assert_eq!(send_apc(&mut t, "f=32,s=4096,v=1280,i=1,o=z", &mb20), ok(1));
        assert_eq!(
            send_apc(&mut t, "f=32,s=4096,v=1280,i=2,o=z,N=1", &mb20),
            ok(2)
        );
        assert_eq!(send_apc(&mut t, "f=32,s=4096,v=1920,i=3,o=z", &mb30), ok(3));
        assert!(has(&mut t, 1) && !has(&mut t, 2) && has(&mut t, 3));

        let mut t = term(10, 2);
        send_apc(&mut t, "f=32,s=4096,v=1280,i=1,o=z", &mb20);
        send_apc(&mut t, "f=32,s=4096,v=1280,i=2,o=z,N=1,a=T", &mb20); // placed
        send_apc(&mut t, "f=32,s=4096,v=1920,i=3,o=z", &mb30);
        assert!(!has(&mut t, 1) && has(&mut t, 2) && has(&mut t, 3));
    }

    // f=8/f=16 keep the raw palette indices at 1 or 2 bytes per pixel.
    #[test]
    fn indexed_formats() {
        let mut t = term(10, 2);
        assert_eq!(
            send_apc(&mut t, "f=8,s=2,v=2,i=1", &[1, 2, 248, 254]),
            ok(1)
        );
        let img = t.graphics.find(1).unwrap();
        assert!(img.bpp == 1 && **img.pixels == [1, 2, 248, 254]);
        assert_eq!(send_apc(&mut t, "f=16,s=2,v=1,i=2", &[7, 255, 9, 0]), ok(2));
        let img = t.graphics.find(2).unwrap();
        assert!(img.bpp == 2 && **img.pixels == [7, 255, 9, 0]);
        assert_eq!(t.graphics.total_bytes(), 4 + 4);
        assert_eq!(
            send_apc(&mut t, "f=16,s=2,v=1,i=3", &[7, 255, 9]),
            "\x1b_Gi=3;EINVAL:pixel data size mismatch\x1b\\"
        );
        assert_eq!(
            send_apc(&mut t, "f=8,s=2,v=1,i=4,o=z", &zlib(&[3, 4])),
            ok(4)
        );
        assert_eq!(**t.graphics.find(4).unwrap().pixels, [3, 4]);
    }

    #[test]
    fn indexed_colors_special_slots() {
        let mut t = term(10, 2);
        t.palette[5] = 0x123456;
        (t.default_fg, t.default_bg, t.link_fg) = (0xeeeeee, 0x111111, 0xaa00aa);
        t.cursor_color_set = false;
        let c = t.indexed_colors();
        assert_eq!(c[5], 0x123456);
        assert_eq!(
            c[248..],
            [
                0x111111, 0xeeeeee, 0xeeeeee, 0x111111, 0xeeeeee, 0x111111, 0xaa00aa, 0xeeeeee
            ]
        );
        (t.cursor_color, t.cursor_color_set) = (0x00ff00, true);
        assert_eq!(t.indexed_colors()[252], 0x00ff00);
        t.modes.reverse_video = true;
        let c = t.indexed_colors();
        assert!(c[248] == 0xeeeeee && c[249] == 0x111111);
    }

    // z is signed and kept on the placement; d=z/Z and d=q/Q select by it.
    #[test]
    fn z_index_and_delete() {
        let mut t = term(10, 6);
        t.set_cell_size(10, 10);
        let px = [0; 16];
        send_apc(&mut t, "f=32,s=2,v=2,i=1,a=T,c=2,r=2,z=-1073741825", &px); // rows 0-1
        assert_eq!(nonvirtual_at(&t, 0, 0).unwrap().z, -1073741825);
        t.cursor.row = 0;
        t.cursor.col = 0;
        send_apc(&mut t, "a=p,i=1,p=2,c=2,r=2,z=5", b""); // same cells, z=5
        assert_eq!(nonvirtual_at(&t, 0, 0).unwrap().z, 5);
        t.cursor.row = 3;
        t.cursor.col = 0;
        send_apc(&mut t, "f=32,s=2,v=2,i=2,a=T,c=2,r=2,z=-1", &px); // rows 3-4
        let count = |t: &Term| t.graphics.placements().len();

        // d=q: only the z=5 placement over cell (1, 1)
        send_apc(&mut t, "a=d,d=q,x=1,y=1,z=5", b"");
        assert_eq!(count(&t), 2);
        assert_eq!(nonvirtual_at(&t, 0, 0).unwrap().z, -1073741825);

        // d=z: the z=-1 layer only; lowercase keeps the data
        send_apc(&mut t, "a=d,d=z,z=-1", b"");
        assert_eq!(count(&t), 1);
        assert!(has(&mut t, 2));

        // d=Z frees image data no placement references any more
        send_apc(&mut t, "a=d,d=Z,z=-1073741825", b"");
        assert_eq!(count(&t), 0);
        assert!(!has(&mut t, 1));
    }

    #[test]
    fn virtual_placement() {
        let mut t = term(10, 2);
        let px = [0; 16];
        assert_eq!(send_apc(&mut t, "f=32,s=2,v=2,i=60,a=T", &px), ok(60));
        assert_eq!(send_apc(&mut t, "a=p,U=1,i=60,c=3,r=2", b""), ok(60));
        let p = t.graphics.placement_get(60, 0).unwrap();
        assert!(p.cols == 3 && p.rows == 2);

        // Combined a=T + U=1: transmit and place in one command.
        assert_eq!(
            send_apc(&mut t, "f=32,s=2,v=2,i=61,a=T,U=1,c=4,r=5,p=9", &px),
            ok_p(61, 9)
        );
        let p2 = t.graphics.placement_get(61, 9).unwrap().clone();
        assert!(p2.cols == 4 && p2.rows == 5);
        assert_eq!(t.graphics.placement_get_any(61), Some(&p2));
    }

    #[test]
    fn virtual_placement_defaults() {
        let mut t = term(10, 2);
        send_apc(&mut t, "f=32,s=1,v=1,i=70,a=T", &[0; 4]);
        // Unknown image id.
        assert!(send_apc(&mut t, "a=p,U=1,i=71,c=1,r=1", b"").starts_with("\x1b_Gi=71;ENOENT"));

        // Missing columns/rows default from the image's pixel size, so yazi's bare "a=T,U=1" works.
        t.set_cell_size(10, 20);
        let cur = cursor(&t);
        assert_eq!(
            send_apc(&mut t, "f=32,s=25,v=41,i=72,a=T,U=1,p=4", &[0; 25 * 41 * 4]),
            ok_p(72, 4)
        );
        let v = t.graphics.placement_get(72, 4).unwrap();
        assert!(v.cols == 3 && v.rows == 3);
        assert_eq!(cursor(&t), cur); // virtual: nothing drawn

        assert_eq!(send_apc(&mut t, "a=p,U=1,i=70", b""), ok(70));
        assert!(t.graphics.placement_get(70, 0).is_some());
    }

    // a=p without U=1: drawn at the cursor, which advances as printed text would.
    #[test]
    fn nonvirtual_placement() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 20);
        assert_eq!(send_apc(&mut t, "f=32,s=4,v=4,i=90,a=T", &[0; 64]), ok(90));
        t.cursor.row = 1;
        t.cursor.col = 2;
        assert_eq!(send_apc(&mut t, "a=p,i=90,c=3,r=2,p=5", b""), ok_p(90, 5));

        let p = nonvirtual_at(&t, 1, 2).unwrap();
        assert!(p.image_id == 90 && p.placement_id == 5 && p.cols == 3 && p.rows == 2);
        assert_eq!(cursor(&t), (2, 5)); // start row + rows - 1, start col + cols
    }

    #[test]
    fn nonvirtual_placement_default_size() {
        let mut t = term(20, 5);
        t.set_cell_size(8, 16);
        assert_eq!(
            send_apc(&mut t, "f=32,s=20,v=33,i=91,a=T", &[0; 20 * 33 * 4]),
            ok(91)
        );
        assert_eq!(send_apc(&mut t, "a=p,i=91,p=6", b""), ok_p(91, 6));
        let p = nonvirtual_at(&t, 0, 0).unwrap();
        assert!(p.cols == 3 && p.rows == 3);
    }

    // a=T without U=1 displays; a plain a=t with the same keys must not touch the grid.
    #[test]
    fn nonvirtual_placement_via_transmit() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        let px = [0; 16];
        assert_eq!(
            send_apc(&mut t, "f=32,s=2,v=2,i=92,a=T,c=2,r=2,p=7", &px),
            ok_p(92, 7)
        );
        assert!(is_image(&t, 0, 0));
        assert_eq!(cursor(&t), (1, 2));

        send_apc(&mut t, "f=32,s=2,v=2,i=93,c=2,r=2,p=8", &px); // a omitted: plain transmit
        assert!(!is_image(&t, 2, 0));
        assert!(has(&mut t, 93));
    }

    #[test]
    fn placement_cleared_with_image() {
        let mut t = term(10, 2);
        send_apc(&mut t, "f=32,s=1,v=1,i=80,a=T,U=1,c=1,r=1", &[0; 4]);
        assert!(t.graphics.placement_get(80, 0).is_some());
        send_apc(&mut t, "a=d,d=I,i=80", b"");
        assert!(!has(&mut t, 80));
        assert!(t.graphics.placement_get(80, 0).is_none());
        assert!(t.graphics.placement_get_any(80).is_none());
    }

    // a=T with no i= key (fastfetch's kitty logo): kitty never replies, and a
    // reply would leak onto the pty and into the next prompt.
    #[test]
    fn anonymous_transmit_no_reply() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        let px = [0; 16];
        assert_eq!(send_apc(&mut t, "f=32,s=2,v=2,a=T,c=2,r=2,p=7", &px), "");
        assert!(is_image(&t, 0, 0));
        assert_eq!(cursor(&t), (1, 2));

        // A second anonymous transmit is its own image with its own placement.
        assert_eq!(send_apc(&mut t, "f=32,s=2,v=2,a=T,c=2,r=2,p=8", &px), "");
        let id = |r, c| nonvirtual_at(&t, r, c).unwrap().image_id;
        assert_ne!(id(0, 0), id(1, 2));
    }

    // a=p with no i= key places the image transmitted last, silently.
    #[test]
    fn anonymous_placement_no_reply() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        assert_eq!(send_apc(&mut t, "f=32,s=2,v=2", &[0; 16]), "");
        assert_eq!(send_apc(&mut t, "a=p,c=2,r=2,p=9", b""), "");
        assert!(is_image(&t, 0, 0));
    }

    // Placement IDs are only unique per image: two images may both use p=1.
    #[test]
    fn placement_ids_are_per_image() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        let px = [0; 16];
        send_apc(&mut t, "f=32,s=2,v=2,i=1,a=T,c=1,r=1,p=1", &px);
        send_apc(&mut t, "f=32,s=2,v=2,i=2,a=T,c=1,r=1,p=1", &px);
        assert_eq!(nonvirtual_at(&t, 0, 0).unwrap().image_id, 1);
        assert_eq!(nonvirtual_at(&t, 0, 1).unwrap().image_id, 2);

        // Re-placing (image 1, p=1) replaces the old placement.
        t.cursor.row = 3;
        t.cursor.col = 0;
        send_apc(&mut t, "a=p,i=1,p=1,c=1,r=1", b"");
        assert!(!is_image(&t, 0, 0));
        assert!(is_image(&t, 0, 1)); // image 2 untouched
        assert!(is_image(&t, 3, 0));
    }

    fn parse_id_num(reply: &str) -> (u32, u32) {
        let body = reply
            .strip_prefix("\x1b_Gi=")
            .and_then(|r| r.strip_suffix(";OK\x1b\\"))
            .unwrap();
        let (id, num) = body.split_once(",I=").unwrap();
        (id.parse().unwrap(), num.parse().unwrap())
    }

    #[test]
    fn image_numbers() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        let px = [1, 2, 3, 4];
        // The terminal picks the id and reports it together with the number.
        let (id, num) = parse_id_num(&send_apc(&mut t, "f=32,s=1,v=1,I=7", &px));
        assert!(id != 0 && num == 7);
        assert!(has(&mut t, id));

        // A newer image with the same number takes it over.
        let (id2, _) = parse_id_num(&send_apc(&mut t, "f=32,s=1,v=1,I=7", &px));
        assert_ne!(id2, id);

        let (placed, _) = parse_id_num(&send_apc(&mut t, "a=p,I=7,c=1,r=1", b""));
        assert_eq!(placed, id2);
        assert_eq!(nonvirtual_at(&t, 0, 0).unwrap().image_id, id2);

        send_apc(&mut t, "a=d,d=N,I=7", b"");
        assert!(!has(&mut t, id2));
        // d=N targets only the newest image with that number (the C test's second
        // check re-read id2: sscanf had overwritten `id` with the a=p reply)
        assert!(has(&mut t, id));
    }

    #[test]
    fn source_rectangle() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        // Crop 20x10 px at (5, 6); no c=/r=, so the size follows the crop: 2x1 cells.
        send_apc(
            &mut t,
            "f=32,s=40,v=30,i=1,a=T,x=5,y=6,w=20,h=10",
            &[0; 40 * 30 * 4],
        );
        let p = nonvirtual_at(&t, 0, 0).unwrap();
        assert_eq!(
            p.src,
            graphics::Rect {
                x: 5,
                y: 6,
                w: 20,
                h: 10
            }
        );
        assert!(p.cols == 2 && p.rows == 1);

        // An oversized rectangle is clamped to the image; a virtual placement
        // always shows all of it.
        send_apc(&mut t, "a=p,i=1,p=3,x=30,y=20,w=99,h=99", b"");
        let rect = |x, y, w, h| graphics::Rect { x, y, w, h };
        assert_eq!(placed(&t).src, rect(30, 20, 10, 10));
        send_apc(&mut t, "a=p,i=1,U=1,p=3,x=30,y=20,w=99,h=99", b"");
        assert_eq!(placed(&t).src, rect(0, 0, 40, 30));
    }

    #[test]
    fn cursor_stays_with_c1() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        t.cursor.row = 1;
        t.cursor.col = 3;
        send_apc(&mut t, "f=32,s=2,v=2,i=1,a=T,c=2,r=2,C=1", &[0; 16]);
        assert!(is_image(&t, 1, 3));
        assert_eq!(cursor(&t), (1, 3));

        // Nothing scrolls at the bottom either, the image is just cut off.
        t.cursor.row = 4;
        t.cursor.col = 0;
        send_apc(&mut t, "a=p,i=1,c=2,r=2,C=1", b"");
        assert_eq!(cursor(&t), (4, 0));
        assert!(is_image(&t, 4, 0) && is_image(&t, 1, 3));
    }

    #[test]
    fn delete_by_position() {
        let mut t = term(10, 6);
        t.set_cell_size(10, 10);
        let px = [0; 16];
        send_apc(&mut t, "f=32,s=2,v=2,i=1,a=T,c=2,r=2", &px); // rows 0-1, cols 0-1
        t.cursor.row = 3;
        t.cursor.col = 5;
        send_apc(&mut t, "f=32,s=2,v=2,i=2,a=T,c=2,r=2", &px); // rows 3-4, cols 5-6

        // d=p: the placement covering column 2, row 2 (1-based), off its anchor.
        send_apc(&mut t, "a=d,d=p,x=2,y=2", b"");
        assert!(!is_image(&t, 0, 0));
        assert!(is_image(&t, 3, 5));
        assert!(has(&mut t, 1)); // lowercase keeps the data

        // d=X: column 7 crosses image 2 right of its anchor; uppercase frees its data.
        send_apc(&mut t, "a=d,d=X,x=7", b"");
        assert!(!is_image(&t, 3, 5));
        assert!(!has(&mut t, 2));

        // d=c: the cell under the cursor.
        t.cursor.row = 0;
        t.cursor.col = 0;
        send_apc(&mut t, "a=T,f=32,s=2,v=2,i=3,c=2,r=2", &px);
        t.cursor.row = 1;
        t.cursor.col = 1;
        send_apc(&mut t, "a=d,d=C", b"");
        assert!(!is_image(&t, 0, 0));
        assert!(!has(&mut t, 3));
    }

    #[test]
    fn text_and_erasing_leave_images_alone() {
        let mut t = term(10, 5);
        t.set_cell_size(10, 10);
        put(&mut t, 1, (30, 20), (1, 2), "p=1");
        t.feed(b"\x1b[H\x1b[J\x1b[2;1H0123456789\x1b[2K\x1b[3X\x1b[2P\x1b[2@\x1b[L\x1b[M\x1b#8");
        assert!(is_image(&t, 1, 2));
        t.feed(b"\x1b[3J");
        assert!(is_image(&t, 1, 2));

        // ESC[2J clears what is on the screen, not what is above it
        t.feed(b"\x1b[5;1H\n\n\n");
        put(&mut t, 2, (10, 10), (0, 0), "p=1");
        t.feed(b"\x1b[2J");
        assert!(is_image(&t, -2, 2) && !has(&mut t, 2));
        t.feed(b"\x1b[3J");
        assert!(t.graphics.placements().is_empty() && !has(&mut t, 1));
    }

    #[test]
    fn each_screen_has_its_own_images() {
        let mut t = term(10, 5);
        put(&mut t, 1, (1, 1), (1, 1), "z=3");
        t.feed(b"\x1b[?1049h");
        put(&mut t, 2, (1, 1), (1, 1), "z=3");
        send_apc(&mut t, "a=d,d=z,z=3", b"");
        assert_eq!(placed(&t).image_id, 1);
        put(&mut t, 2, (1, 1), (4, 1), "z=3");
        t.feed(b"\n\x1b[2J");
        assert_eq!(placed(&t).image_id, 1);
        put(&mut t, 2, (1, 1), (1, 1), "z=3");
        t.feed(b"\x1b[?1049l");
        assert_eq!(t.graphics.placements().len(), 1);
        assert!(is_image(&t, 1, 1));
    }

    #[test]
    fn images_scroll_with_the_text() {
        let mut t = term(10, 4);
        t.set_cell_size(10, 10);
        put(&mut t, 1, (10, 30), (3, 0), ""); // pushes two lines up
        assert_eq!((placed(&t).row, cursor(&t)), (1, (3, 1)));
        t.feed(b"\n\n\x1b[H\x1bM");
        assert_eq!(placed(&t).row, 0);

        // dropped once the last row leaves the scrollback
        t.feed(b"\x1b[4;1H");
        for _ in 0..SCROLLBACK_DEFAULT + 2 {
            t.feed(b"\n");
        }
        assert_eq!(placed(&t).row, -SCROLLBACK_DEFAULT - 2);
        t.feed(b"\n");
        assert!(t.graphics.placements().is_empty() && has(&mut t, 1));
    }

    // An image the client can't refer to is freed along with its last placement.
    #[test]
    fn anonymous_images_are_freed() {
        let mut t = term(10, 2);
        t.feed(b"\x1bPq#0;2;100;0;0~\x1b\\");
        assert!(t.graphics.total_bytes() > 0);
        t.feed(b"\x1b[2J");
        assert_eq!(t.graphics.total_bytes(), 0);
    }

    #[test]
    fn margins_move_and_clip_only_images_inside() {
        let mut t = term(10, 8);
        t.set_cell_size(10, 10);
        put(&mut t, 1, (10, 30), (2, 0), "C=1"); // rows 2-4
        put(&mut t, 2, (10, 30), (0, 5), "C=1"); // rows 0-2, crosses the top margin
        t.feed(b"\x1b[2;6r\x1b[2S"); // rows 1-5
        assert!(is_image(&t, 0, 5));
        let p = nonvirtual_at(&t, 1, 0).unwrap();
        assert_eq!((p.clip, p.bottom()), ((1, 0), 3));
        // What was cut off doesn't come back
        t.feed(b"\x1b[4T");
        let p = nonvirtual_at(&t, 5, 0).unwrap();
        assert_eq!((p.clip, p.bottom()), ((1, 1), 6));
        t.feed(b"\x1b[T");
        assert_eq!(t.graphics.placements().len(), 1);

        // Placed at the bottom margin, the image scrolls what is inside
        put(&mut t, 1, (10, 70), (5, 0), "");
        let p = nonvirtual_at(&t, 1, 0).unwrap();
        assert_eq!((p.clip, p.bottom()), ((2, 0), 6));
    }

    #[test]
    fn pixel_size_and_offsets() {
        let mut t = term(40, 20);
        t.set_cell_size(10, 20);
        send_apc(&mut t, "f=8,s=40,v=30,i=1", &[0; 1200]);
        let rect = |x, y, w, h| graphics::Rect { x, y, w, h };
        for (keys, size, dest) in [
            ("", (4, 2), rect(0, 0, 40, 30)),
            ("X=1,Y=11", (5, 3), rect(1, 11, 40, 30)),
            ("X=99,Y=99", (5, 3), rect(9, 19, 40, 30)),
            ("c=4,r=4", (4, 4), rect(0, 0, 40, 80)),
            ("c=4,r=4,X=5,Y=6", (4, 4), rect(5, 6, 35, 74)),
            ("c=8", (8, 3), rect(0, 0, 80, 60)),
            ("r=3,Y=30", (6, 3), rect(0, 19, 55, 41)),
        ] {
            send_apc(&mut t, &format!("a=p,i=1,C=1,{keys}"), b"");
            let p = placed(&t);
            assert_eq!(((p.cols, p.rows), p.dest), (size, dest), "{keys}");
        }
        send_apc(&mut t, "a=p,i=1,c=4294967295,C=1", b"");
        assert!(placed(&t).cols == 10_000 && placed(&t).rows <= 10_000);

        assert_eq!(
            send_apc(&mut t, "a=q,i=2,e=p,X=1,Y=2,k=2", b""),
            "\x1b_Gi=2,e=p,X=1,Y=2,k=2;OK\x1b\\"
        );
        assert_eq!(
            send_apc(&mut t, "a=q,i=2,e=p,k=3", b""),
            "\x1b_Gi=2,e=p;OK\x1b\\"
        );
    }

    // Where the images are displayed: (image, row, column), by image.
    fn shown(t: &Term) -> Vec<(u32, i32, i32)> {
        let mut all: Vec<_> = t
            .displayed_images()
            .map(|p| (p.image_id, p.row, p.col))
            .collect();
        all.sort();
        all
    }

    #[test]
    fn relative_placements_follow_their_parent() {
        let mut t = term(40, 10);
        put(&mut t, 1, (1, 1), (5, 5), "p=1,C=1");
        put(&mut t, 2, (1, 1), (0, 0), "p=1,P=1,Q=1,H=3,V=-2");
        assert_eq!((t.cursor.row, t.cursor.col), (0, 0));
        put(&mut t, 3, (1, 1), (0, 0), "P=2,H=-1,V=1");
        assert_eq!(shown(&t), [(1, 5, 5), (2, 3, 8), (3, 4, 7)]);

        t.feed(b"\x1b[10;1H\n");
        assert_eq!(shown(&t), [(1, 4, 5), (2, 2, 8), (3, 3, 7)]);
        // Replacing the parent moves the children along
        t.feed(b"\x1b[8;11H");
        send_apc(&mut t, "a=p,i=1,p=1,C=1", b"");
        assert_eq!(shown(&t), [(1, 7, 10), (2, 5, 13), (3, 6, 12)]);
        t.resize(40, 12);
        assert_eq!(shown(&t).len(), 3);
        // Positional deletes go by where the image is displayed
        send_apc(&mut t, "a=d,d=p,x=1,y=1", b"");
        assert_eq!(shown(&t).len(), 3);
        let (_, row, col) = shown(&t)[2];
        let del = format!("a=d,d=p,x={},y={}", col + 1, row + 1);
        send_apc(&mut t, &del, b"");
        assert_eq!(shown(&t).len(), 2);
        assert!(has(&mut t, 3));

        // They are displayed on the screen of their parent
        t.feed(b"\x1b[?1049h");
        assert_eq!(shown(&t), []);
        send_apc(&mut t, "a=p,i=3,P=1,H=2147483647,V=-2147483648", b"");
        assert_eq!(shown(&t), []);
        t.feed(b"\x1b[?1049l");
        assert_eq!(shown(&t).len(), 3);
    }

    #[test]
    fn relative_placements_die_with_their_parent() {
        for del in [
            "\x1b_Ga=d,d=i,i=1\x1b\\",
            "\x1b_Ga=t,f=8,s=1,v=1,i=1;AA==\x1b\\",
        ] {
            let mut t = term(40, 10);
            put(&mut t, 1, (1, 1), (5, 5), "C=1");
            put(&mut t, 2, (1, 1), (0, 0), "P=1");
            put(&mut t, 3, (1, 1), (0, 0), "P=2");
            put(&mut t, 4, (1, 1), (0, 0), "P=3");
            put(&mut t, 4, (1, 1), (0, 0), "C=1");
            put(&mut t, 5, (1, 1), (0, 0), "P=1");
            send_apc(&mut t, "a=p,i=5,C=1", b"");
            t.feed(del.as_bytes());
            // Images are freed with their last placement
            let left: Vec<u32> = (1..6).filter(|&i| has(&mut t, i)).collect();
            assert_eq!(left, [1, 4, 5]);
            assert_eq!(shown(&t), [(4, 0, 0), (5, 0, 0)]);
        }
        // Also when the parent leaves the scrollback
        let mut t = term(10, 2);
        t.normal = Grid::new(10, 2, 3);
        put(&mut t, 1, (1, 1), (0, 0), "C=1");
        put(&mut t, 2, (1, 1), (0, 0), "P=1,V=1");
        t.feed(b"\n\n\n\n");
        assert_eq!(shown(&t).len(), 2);
        t.feed(b"\n");
        assert_eq!(shown(&t), []);
        assert!(has(&mut t, 1) && !has(&mut t, 2));
    }

    #[test]
    fn relative_placement_errors() {
        let mut t = term(40, 10);
        let fails = |t: &mut Term, keys: &str, code: &str| {
            let r = send_apc(t, keys, b"");
            assert!(r.contains(&format!(";{code}:")), "{keys}: {r}");
        };
        for id in 1..=12 {
            send_apc(&mut t, &format!("a=t,f=8,s=1,v=1,i={id}"), &[0]);
        }
        fails(&mut t, "a=p,i=1,p=1,P=99", "ENOPARENT");
        fails(&mut t, "a=p,i=1,p=1,P=2", "ENOPARENT"); // has no placements
        assert_eq!(shown(&t), []);
        send_apc(&mut t, "a=p,i=1,p=1,C=1", b"");
        fails(&mut t, "a=p,i=2,p=1,P=1,Q=5", "ENOPARENT");
        fails(&mut t, "a=p,i=2,p=1,P=1,U=1", "EINVAL");
        fails(&mut t, "a=p,i=1,p=1,P=1,Q=1", "EINVAL");
        for id in 2..=9 {
            let r = send_apc(&mut t, &format!("a=p,i={id},p=1,P={},Q=1,H=1", id - 1), b"");
            assert_eq!(r, ok_p(id, 1)); // 8 levels of parents
        }
        fails(&mut t, "a=p,i=10,p=1,P=9,Q=1", "ETOODEEP");
        fails(&mut t, "a=p,i=1,p=1,P=3,Q=1", "ECYCLE");
        // The children of a placement count too
        send_apc(&mut t, "a=p,i=11,p=1,C=1", b"");
        fails(&mut t, "a=p,i=1,p=1,P=11,Q=1", "ETOODEEP");
        assert_eq!(shown(&t)[8], (9, 0, 8));
        // A refused command leaves the placement it would have replaced alone
        assert_eq!(shown(&t).len(), 10);
    }

    // ---- animation ----

    // Image 1, 2x1 px of RGB `a` and `b`, and its frames as they are shown.
    fn animated() -> Term {
        let mut t = term(10, 5);
        assert_eq!(send_apc(&mut t, "f=24,s=2,v=1,i=1", b"aaabbb"), ok(1));
        t
    }

    fn frame(t: &mut Term, keys: &str, data: &[u8]) -> String {
        let r = send_apc(t, &format!("a=f,f=24,i=1,{keys}"), data);
        let r = r.strip_prefix("\x1b_Gi=1,r=").unwrap();
        r.strip_suffix("\x1b\\").unwrap().to_string()
    }

    // Shows frame `n` and returns it, with alpha 255 left out.
    fn show(t: &mut Term, n: usize) -> String {
        assert_eq!(send_apc(t, &format!("a=a,i=1,c={n}"), b""), "");
        let px = rgba(t, 1).unwrap();
        let px = px.chunks(4).map(|p| match p[3] {
            255 => String::from_utf8_lossy(&p[..3]).into_owned(),
            _ => format!("{p:?}"),
        });
        px.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn frames_are_composed() {
        let mut t = animated();
        assert_eq!(frame(&mut t, "s=2,v=1", b"cccddd"), "2;OK");
        assert_eq!(frame(&mut t, "s=1,v=1,x=1", b"eee"), "3;OK");
        assert_eq!(frame(&mut t, "s=1,v=1,c=2", b"fff"), "4;OK");
        assert_eq!(frame(&mut t, "s=1,v=1,x=1,Y=1668247807", b"ggg"), "5;OK");
        assert_eq!(show(&mut t, 1), "aaa bbb");
        assert_eq!(show(&mut t, 2), "ccc ddd");
        assert_eq!(show(&mut t, 3), "[0, 0, 0, 0] eee");
        assert_eq!(show(&mut t, 4), "fff ddd");
        assert_eq!(show(&mut t, 5), "cop ggg");
        assert_eq!(show(&mut t, 6), "cop ggg"); // there is none

        // Editing: the frame is the background, and frames based on it stay as they are
        assert_eq!(frame(&mut t, "s=1,v=1,r=2", b"hhh"), "2;OK");
        assert_eq!(show(&mut t, 2), "hhh ddd");
        assert_eq!(show(&mut t, 4), "fff ddd");
        // Data outside the image is cut off
        assert_eq!(frame(&mut t, "s=2,v=1,x=1,r=1", b"iiijjj"), "1;OK");
        assert_eq!(frame(&mut t, "s=1,v=1,x=9,y=9,r=1", b"kkk"), "1;OK");
        assert_eq!(show(&mut t, 1), "aaa iii");
        assert_eq!(frame(&mut t, "s=1,v=1,r=99,c=1", b"lll"), "6;OK"); // a new one
        assert_eq!(show(&mut t, 6), "lll iii");

        // Blending, and replacing
        send_apc(&mut t, "a=f,i=1,s=1,v=1,c=1", &[255, 0, 0, 51]);
        send_apc(&mut t, "a=f,i=1,s=1,v=1,c=1,X=1", &[255, 0, 0, 51]);
        send_apc(&mut t, "a=f,i=1,s=1,v=1,Y=65408", &[255, 0, 0, 128]);
        show(&mut t, 7);
        assert_eq!(rgba(&mut t, 1).unwrap()[..4], [129, 78, 78, 255]);
        assert_eq!(show(&mut t, 8), "[255, 0, 0, 51] iii");
        assert_eq!(show(&mut t, 9), "[170, 0, 85, 192] [0, 0, 255, 128]");

        // A long chain of frames
        let mut t = animated();
        for i in 0..20 {
            let keys = format!("s=1,v=1,x={},c={}", i % 2, i + 1);
            frame(&mut t, &keys, &[b'A' + i as u8; 3]);
        }
        assert_eq!(show(&mut t, 21), "SSS TTT");
        assert_eq!(show(&mut t, 2), "AAA bbb");
    }

    #[test]
    fn frame_errors() {
        let mut t = animated();
        assert_eq!(
            send_apc(&mut t, "a=f,i=9,f=24,s=1,v=1", b"abc"),
            "\x1b_Gi=9;ENOENT:no image with that id\x1b\\"
        );
        assert_eq!(send_apc(&mut t, "a=f,f=24,s=1,v=1", b"abc"), "");
        assert_eq!(send_apc(&mut t, "a=a,s=3", b""), "");
        assert!(send_apc(&mut t, "a=a,i=9,s=3", b"").contains("ENOENT"));
        assert!(frame(&mut t, "s=3,v=1", b"aaabbbccc").starts_with("2;EINVAL"));
        assert!(frame(&mut t, "s=2,v=1", b"aaa").starts_with("2;EINVAL"));
        assert!(frame(&mut t, "s=1,v=1,c=2", b"aaa").starts_with("2;EINVAL")); // on itself
        assert!(send_apc(&mut t, "a=f,i=1,f=8,s=1,v=1", b"a").contains("EINVAL"));
        send_apc(&mut t, "f=8,s=1,v=1,i=2", b"a");
        assert!(send_apc(&mut t, "a=f,i=2,f=24,s=1,v=1", b"aaa").contains("EINVAL"));
        assert!(send_apc(&mut t, "a=c,i=2,r=1,c=1", b"").contains("EINVAL"));
        assert_eq!(show(&mut t, 2), "aaa bbb"); // no frame was added

        // In chunks, with a placement in between
        let mut chunk = |keys: &str, data: &[u8]| send_apc(&mut t, keys, data);
        assert_eq!(chunk("a=f,i=1,f=24,s=2,v=1,m=1", b"ccc"), "");
        assert_eq!(chunk("a=a,i=1,s=1", b""), "");
        assert_eq!(chunk("a=f,m=0", b"ddd"), "\x1b_Gi=1,r=2;OK\x1b\\");
        assert_eq!(show(&mut t, 2), "ccc ddd");
    }

    #[test]
    fn frames_can_be_composed_by_command() {
        let mut t = animated();
        frame(&mut t, "s=2,v=1", b"cccddd");
        frame(&mut t, "s=1,v=1,c=2", b"eee");
        assert_eq!(send_apc(&mut t, "a=c,i=1,r=1,c=2,w=1,x=1", b""), ok(1));
        assert_eq!(show(&mut t, 2), "ccc aaa");
        assert_eq!(show(&mut t, 3), "eee ddd"); // based on frame 2
        assert_eq!(send_apc(&mut t, "a=c,i=1,r=3,c=3,w=1,X=1", b""), ok(1));
        assert_eq!(show(&mut t, 3), "ddd ddd");
        assert_eq!(send_apc(&mut t, "a=c,i=1,r=1,c=3", b""), ok(1));
        assert_eq!(show(&mut t, 3), "aaa bbb");
        for (keys, code) in [
            ("r=4,c=1", "ENOENT"),
            ("r=1", "ENOENT"),
            ("r=1,c=2,x=1", "EINVAL"),
            ("r=1,c=2,w=1,X=2", "EINVAL"),
            ("r=1,c=2,w=4294967295,X=4294967295", "EINVAL"),
            ("r=1,c=1", "EINVAL"),
        ] {
            let r = send_apc(&mut t, &format!("a=c,i=1,{keys}"), b"");
            assert!(r.contains(code), "{keys}: {r}");
        }
    }

    #[test]
    fn frame_deletion() {
        let mut t = animated();
        frame(&mut t, "s=2,v=1", b"cccddd");
        frame(&mut t, "s=1,v=1,c=2", b"eee");
        frame(&mut t, "s=2,v=1", b"fffggg");
        show(&mut t, 2);
        assert_eq!(send_apc(&mut t, "a=d,d=f,i=1,r=2", b""), "");
        assert_eq!(show(&mut t, 0), "eee ddd"); // the next one is shown instead
        send_apc(&mut t, "a=d,d=f,i=1", b"");
        assert_eq!(show(&mut t, 0), "eee ddd");
        assert_eq!(show(&mut t, 2), "fff ggg");
        send_apc(&mut t, "a=d,d=F,i=1,r=99", b""); // the last one
        assert_eq!(show(&mut t, 0), "eee ddd");
        send_apc(&mut t, "a=d,d=f,i=1", b"");
        assert!(has(&mut t, 1));
        assert_eq!(t.graphics.total_bytes(), 8);
        send_apc(&mut t, "a=d,d=F,i=1", b"");
        assert!(!has(&mut t, 1) && t.graphics.total_bytes() == 0);
    }

    #[test]
    fn frames_count_against_the_quota() {
        let mut t = term(10, 5);
        let px = vec![0; 2048 * 1024 * 3]; // 8 MB as RGBA
        send_apc(&mut t, "f=24,s=2048,v=1024,i=2", &px);
        send_apc(&mut t, "f=24,s=2048,v=1024,i=1", &px);
        for _ in 0..5 {
            let r = send_apc(&mut t, "a=f,i=1,f=24,s=2048,v=1024", &px);
            assert!(r.contains("OK"));
            assert!(t.graphics.total_bytes() <= QUOTA_BYTES);
        }
        assert!(!has(&mut t, 2)); // evicted
        let r = send_apc(&mut t, "a=f,i=1,f=24,s=2048,v=1024", &px);
        assert!(r.contains("r=7;ENOSPC"), "{r}");
        // Rendering the frames based on a deleted one doesn't fit either
        for c in ["c=1", "c=1", "c=1"] {
            send_apc(&mut t, &format!("a=f,i=1,f=24,s=1,v=1,{c}"), b"aaa");
        }
        let before = t.graphics.total_bytes();
        send_apc(&mut t, "a=d,d=f,i=1,r=1", b"");
        assert_eq!(t.graphics.total_bytes(), before);
        send_apc(&mut t, "f=24,s=1,v=1,i=1", b"aaa");
        assert_eq!(t.graphics.total_bytes(), 4);
    }

    #[test]
    fn animations_run() {
        let ms = Duration::from_millis;
        // Red shows the time of the frame's turn
        let start = |keys: &str| {
            let mut t = animated();
            frame(&mut t, "s=2,v=1,z=30", b"222222");
            frame(&mut t, "s=2,v=1,z=-1", b"333333"); // gapless
            frame(&mut t, "s=2,v=1", b"444444"); // 40 ms
            send_apc(&mut t, "a=a,i=1,r=1,z=20", b"");
            send_apc(&mut t, &format!("a=a,i=1,{keys}"), b"");
            t
        };
        // The frames shown when drawn at `times`, and if there's another one to come
        let play = |t: &mut Term, times: &[u64]| {
            let t0 = Instant::now();
            let mut seen = String::new();
            let mut due = None;
            for &at in times {
                t.graphics.draw(1, 0);
                t.graphics.animate(t0 + ms(at));
                let img = t.graphics.draw(1, 0).unwrap();
                seen.push(img.pixels[0] as char);
                due = t.graphics.animate(t0 + ms(at));
            }
            (seen, due.is_some())
        };
        let mut t = start("s=3");
        let times = [0, 19, 21, 49, 51, 89, 91, 111, 141];
        assert_eq!(play(&mut t, &times), ("aa2244a24".into(), true));
        assert_eq!(play(&mut start("s=3,v=1"), &[21, 51, 91, 111]).0, "24a2");
        // v=2 plays once, and ends on the last frame
        let mut t = start("s=3,v=2");
        assert_eq!(play(&mut t, &[21, 51, 91, 999]), ("2444".into(), false));
        send_apc(&mut t, "a=a,i=1,s=3", b""); // resets the count
        assert_eq!(play(&mut t, &[0]).1, true);
        // Loading: waits for more
        let mut t = start("s=2");
        assert_eq!(play(&mut t, &[21, 51, 91]), ("244".into(), false));
        frame(&mut t, "s=2,v=1", b"555555");
        assert_eq!(play(&mut t, &[141]), ("5".into(), false));
        // Stopped, or without gaps
        assert_eq!(play(&mut start("s=1"), &[99]), ("a".into(), false));
        let mut t = animated();
        frame(&mut t, "s=2,v=1,z=-1", b"222222");
        send_apc(&mut t, "a=a,i=1,s=3", b"");
        assert_eq!(play(&mut t, &[99]), ("a".into(), false));

        // Only while drawn; a new frame has to be drawn first
        let mut t = start("s=3");
        let late = Instant::now() + ms(9999);
        assert_eq!(t.graphics.animate(late), None);
        assert_eq!(rgba(&mut t, 1).unwrap()[0], b'a');
        t.graphics.draw(1, 2);
        t.graphics.draw(1, 3);
        assert_eq!(t.graphics.animate(late), None);
        assert_eq!(t.graphics.stale_rows, Some((2, 3)));
        assert_eq!(t.graphics.animate(late + ms(9999)), None);
        assert_eq!(rgba(&mut t, 1).unwrap()[0], b'2');
        t.graphics.draw(1, 2);
        assert_eq!(t.graphics.animate(late), Some(late + ms(30)));
    }

    #[test]
    fn placeholder_images_are_letterboxed() {
        let mut t = term(40, 20);
        send_apc(&mut t, "f=8,s=40,v=10,i=1,a=T,U=1,c=4,r=4", &[0; 400]);
        let p = placed(&t);
        let img = t.graphics.find(1).unwrap();
        let rect = |x, y, w, h| graphics::Rect { x, y, w, h };
        assert_eq!(p.letterbox(img, 10, 20), rect(0, 35, 40, 10));
        assert_eq!(p.letterbox(img, 40, 10), rect(0, 0, 160, 40));
        assert_eq!(p.letterbox(img, 80, 10), rect(80, 0, 160, 40));
    }

    #[test]
    fn cell_size_change_rescales() {
        let mut t = term(40, 20);
        t.set_cell_size(10, 20);
        put(&mut t, 1, (45, 30), (0, 0), "C=1,X=5,Y=10");
        put(&mut t, 2, (40, 40), (0, 10), "C=1,c=4");
        let before: Vec<_> = t.graphics.placements().to_vec();
        for size in [(7, 13), (21, 50), (3, 5)] {
            t.set_cell_size(size.0, size.1);
            for (p, old) in t.graphics.placements().iter().zip(&before) {
                assert!(p.cols <= old.cols && p.rows <= old.rows + 1);
            }
        }
        t.set_cell_size(20, 30);
        let rect = |x, y, w, h| graphics::Rect { x, y, w, h };
        // the smaller ratio, 1.5; the offsets follow their own axis
        assert_eq!(t.graphics.placements()[0].dest, rect(10, 15, 67, 45));
        assert_eq!(t.graphics.placements()[1].dest, rect(0, 0, 80, 80));
        t.set_cell_size(10, 20);
        assert_eq!(t.graphics.placements(), before);
    }

    #[test]
    fn resize_moves_images_with_their_cell() {
        let mut t = term(10, 6);
        t.feed(b"0123456789abcdef\r\n\r\nend\r\n"); // rows 0-1 wrapped, 2 blank, 3
        for (id, at) in [(1, (1, 2)), (2, (1, 8)), (3, (2, 4)), (4, (5, 3))] {
            let cur = t.cursor;
            put(&mut t, id, (1, 1), at, "C=1");
            t.cursor = cur;
        }
        let at = |t: &Term| -> Vec<(i32, i32)> {
            let all = t.graphics.placements().iter();
            all.map(|p| (p.row, p.col)).collect()
        };
        t.resize(7, 6);
        // rows 0-2 hold the wrapped line, which "ef" ends, and row 4 is "end"
        assert_eq!(at(&t), [(1, 5), (2, 4), (3, 4), (6, 3)]);
        t.resize(10, 6);
        assert_eq!(at(&t), [(1, 2), (1, 8), (2, 4), (5, 3)]);
        t.resize(20, 6);
        // "c", two past "f", the blank row, and two rows below "end"
        assert_eq!(at(&t), [(0, 12), (0, 18), (1, 4), (4, 3)]);
        t.resize(7, 6); // now a single row, which is cut off instead of wrapped
        assert_eq!(at(&t)[2..], [(1, 4), (4, 3)]);
        assert_eq!(at(&t)[0].0, 0);
    }

    #[test]
    fn narrow_screens_keep_images_in_view() {
        let mut t = term(20, 6);
        t.set_cell_size(1, 1);
        put(&mut t, 1, (4, 2), (1, 8), "C=1"); // centred on blank rows
        put(&mut t, 2, (4, 1), (3, 8), "C=1"); // next to text
        put(&mut t, 3, (4, 1), (4, 18), "C=1"); // cut off already
        t.feed(b"\x1b[4;1Hx\x1b[H");
        let cols =
            |t: &Term| -> Vec<i32> { t.graphics.placements().iter().map(|p| p.col).collect() };
        t.resize(10, 6);
        assert_eq!(cols(&t), [6, 8, 18]);
        t.feed(b"\x1b[2;1Hy\x1b[H"); // stays in view with text next to it
        t.resize(3, 6);
        assert_eq!(cols(&t), [0, 8, 18]);
        t.resize(20, 6);
        assert_eq!(cols(&t), [8, 8, 18]);
    }

    #[test]
    fn alternate_screen_resize_keeps_images() {
        let mut t = term(20, 6);
        t.feed(b"\x1b[?1049h");
        put(&mut t, 1, (4, 1), (5, 15), "C=1");
        t.cursor.row = 0;
        t.resize(10, 3);
        assert!(is_image(&t, 5, 15));
        t.resize(20, 6);
        assert!(is_image(&t, 5, 15));
    }

    #[test]
    fn placing_between_chunks() {
        let mut t = term(10, 5);
        send_apc(&mut t, "f=32,s=1,v=1,i=1", &[0; 4]);
        send_apc(&mut t, "f=32,s=1,v=1,i=2,m=1", &[1, 2, 3]);
        assert_eq!(send_apc(&mut t, "a=p,i=1", b""), ok(1));
        assert_eq!(send_apc(&mut t, "m=0", &[4]), ok(2));
        assert_eq!(rgba(&mut t, 2).unwrap(), [1, 2, 3, 4]);
    }

    #[test]
    fn temp_file_medium() {
        let mut t = term(10, 5);
        let path = tmp("tty-graphics-protocol.rgba");
        let px = [9, 8, 7, 6, 5, 4, 3, 2];
        std::fs::write(&path, px).unwrap();
        assert_eq!(
            send_apc(&mut t, "f=32,s=2,v=1,i=1,t=t", path.as_bytes()),
            ok(1)
        );
        assert_eq!(rgba(&mut t, 1).unwrap(), px);
        assert!(!std::path::Path::new(&path).exists()); // the terminal deleted it

        // A plain t=f file is never deleted, and S=/O= select a slice of it.
        let path = tmp("plain.rgba");
        std::fs::write(&path, [&b"xxxx"[..], &px, b"yyyy"].concat()).unwrap();
        assert_eq!(
            send_apc(&mut t, "f=32,s=2,v=1,i=2,t=f,O=4,S=8", path.as_bytes()),
            ok(2)
        );
        assert_eq!(rgba(&mut t, 2).unwrap(), px);
        assert!(std::path::Path::new(&path).exists());
        std::fs::remove_file(&path).unwrap();

        // Device and pseudo-filesystem paths are refused outright.
        assert!(
            send_apc(&mut t, "f=32,s=1,v=1,i=3,t=f", b"/dev/zero").starts_with("\x1b_Gi=3;EBADF")
        );
        assert!(!has(&mut t, 3));
    }

    const FILE_ERROR: &str = "EBADF:cannot read image data\x1b\\";

    #[test]
    fn temp_file_must_really_be_one() {
        let mut t = term(10, 5);
        let mut refused = |path: &str| {
            send_apc(&mut t, "f=32,s=1,v=1,i=1,t=t", path.as_bytes()).ends_with(FILE_ERROR)
        };
        let exists = |path: &str| std::fs::symlink_metadata(path).is_ok();

        // no marker in the name
        let plain = tmp("unmarked.rgba");
        std::fs::write(&plain, [0; 4]).unwrap();
        assert!(refused(&plain) && exists(&plain));
        std::fs::remove_file(&plain).unwrap();

        // outside the temp directories: directly, through "..", a file
        // symlink and a directory symlink
        let outside = std::env::current_dir().unwrap().join(format!(
            "target/tty-graphics-protocol-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        let file = outside.join("x");
        std::fs::write(&file, [0; 4]).unwrap();
        let file = file.to_str().unwrap();
        let link = tmp("tty-graphics-protocol-link");
        let dir_link = tmp("tty-graphics-protocol-dir");
        std::os::unix::fs::symlink(file, &link).unwrap();
        std::os::unix::fs::symlink(&outside, &dir_link).unwrap();
        for path in [
            file.to_string(),
            format!("/tmp/..{file}"),
            link.clone(),
            format!("{dir_link}/x"),
        ] {
            assert!(refused(&path), "{path}");
            assert!(exists(file) && exists(&link));
        }
        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(dir_link).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn special_files_are_refused_without_blocking() {
        let mut t = term(10, 5);
        let name = format!("tty-graphics-protocol-fifo-{}", std::process::id());
        let fifo = format!("/dev/shm/{name}");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        for (medium, path) in [("f", &fifo), ("t", &fifo), ("s", &name)] {
            let ctrl = format!("f=32,s=1,v=1,i=1,t={medium}");
            assert!(send_apc(&mut t, &ctrl, path.as_bytes()).ends_with(FILE_ERROR));
        }
        let _ = std::fs::remove_file(&fifo);

        let link = tmp("to-proc");
        std::os::unix::fs::symlink("/proc/self/environ", &link).unwrap();
        assert!(send_apc(&mut t, "f=8,s=1,v=1,i=1,t=f", link.as_bytes()).ends_with(FILE_ERROR));
        std::fs::remove_file(link).unwrap();
    }

    #[test]
    fn quiet_persists_across_chunks() {
        let mut t = term(10, 5);
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=1,i=1,m=1,q=1", &[1, 2, 3]), "");
        assert_eq!(send_apc(&mut t, "m=0", &[4]), "");
        assert!(has(&mut t, 1));
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=1,i=1,m=1", &[1, 2, 3]), "");
        assert_eq!(send_apc(&mut t, "m=0,q=1", &[4]), "");
    }

    #[test]
    fn delete_aborts_an_upload() {
        let mut t = term(10, 5);
        send_apc(&mut t, "f=32,s=1,v=1,i=1,a=T", &[0; 4]);
        send_apc(&mut t, "f=32,s=1,v=2,i=2,m=1", &[1; 6]);
        assert_eq!(send_apc(&mut t, "a=d,d=I,i=1", b""), "");
        assert!(!has(&mut t, 1)); // the delete itself ran
        // what follows is a new command, not the rest of image 2
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=1,i=3", &[2; 4]), ok(3));
        assert!(!has(&mut t, 2));
    }

    #[test]
    fn delete_all_is_limited_to_the_screen() {
        let mut t = term(10, 3);
        t.set_cell_size(10, 10);
        let px = [0; 4];
        send_apc(&mut t, "f=32,s=1,v=1,i=1,a=T,c=1,r=1", &px);
        t.feed(b"\r\n\n\n\n"); // image 1 is in the scrollback now
        send_apc(&mut t, "f=32,s=1,v=1,i=2,a=T,U=1,c=1,r=1", &px);
        send_apc(&mut t, "f=32,s=1,v=1,i=3", &px); // never placed
        send_apc(&mut t, "f=32,s=1,v=1,i=4,a=T,c=1,r=1", &px);
        send_apc(&mut t, "a=d,d=A", b"");
        assert!(has(&mut t, 1) && has(&mut t, 2) && has(&mut t, 3) && !has(&mut t, 4));
        assert_eq!(t.graphics.placements().len(), 2);
    }

    #[test]
    fn deletes_spare_virtual_placements() {
        let mut t = term(10, 3);
        send_apc(&mut t, "f=32,s=1,v=1,i=1,a=T,U=1,c=9,r=3,z=4", &[0; 4]);
        for d in [
            "a",
            "A",
            "c",
            "C",
            "p,x=1,y=1",
            "Q,x=1,y=1,z=4",
            "x,x=1",
            "Y,y=1",
            "z,z=4",
            "Z,z=4",
        ] {
            assert_eq!(send_apc(&mut t, &format!("a=d,d={d}"), b""), "");
            assert!(t.graphics.placement_get(1, 0).is_some(), "d={d}");
        }
        send_apc(&mut t, "a=d,d=i,i=1", b"");
        assert!(t.graphics.placement_get(1, 0).is_none());
    }

    #[test]
    fn delete_range() {
        let mut t = term(20, 3);
        for id in 1..=5 {
            send_apc(&mut t, &format!("f=32,s=1,v=1,i={id},a=T,c=1,r=1"), &[0; 4]);
        }
        send_apc(&mut t, "f=32,s=1,v=1,a=T,c=1,r=1", &[0; 4]); // anonymous
        send_apc(&mut t, "a=d,d=r,x=2,y=3", b"");
        assert_eq!(t.graphics.placements().len(), 4);
        assert!((1..=5).all(|id| has(&mut t, id)));
        send_apc(&mut t, "a=d,d=R,x=3,y=4294967295", b"");
        assert!(has(&mut t, 1) && has(&mut t, 2));
        assert!((3..=5).all(|id| !has(&mut t, id)));
        assert_eq!(t.graphics.placements().len(), 2); // image 1 and the anonymous one
        assert_eq!(
            send_apc(&mut t, "a=q,i=9,e=d,d=R,x=1,y=2", b""),
            "\x1b_Gi=9,e=d,d=R,x=1,y=2;OK\x1b\\"
        );
    }

    #[test]
    fn reply_keys() {
        let mut t = term(10, 5);
        let px = [0; 4];
        let r = send_apc(&mut t, "f=32,s=1,v=1,i=1,I=2", &px);
        assert!(r.starts_with("\x1b_Gi=1,I=2;EINVAL:"));
        assert!(!has(&mut t, 1));
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=1,i=1,p=3,a=q", &px), ok(1));
        let r = send_apc(&mut t, "a=p,i=1,p=3", b"");
        assert!(r.starts_with("\x1b_Gi=1,p=3;ENOENT:"));
    }

    #[test]
    fn one_dimension_keeps_aspect_ratio() {
        let mut t = term(40, 20);
        t.set_cell_size(10, 20);
        send_apc(&mut t, "f=8,s=100,v=50,i=1", &[0; 5000]);
        for (keys, size) in [
            ("c=20", (20, 5)), // 200x100 px
            ("r=5", (20, 5)),
            ("c=3", (3, 1)), // 30x15 px
            ("c=3,r=9", (3, 9)),
            ("x=50,c=10", (10, 5)),     // the 50x50 px crop, at 100x100 px
            ("x=50,c=20,U=1", (20, 5)), // placeholders show the whole image
        ] {
            send_apc(&mut t, &format!("a=p,i=1,C=1,{keys}"), b"");
            let p = placed(&t);
            assert_eq!((p.cols, p.rows), size, "{keys}");
        }
    }

    #[test]
    fn file_errors_are_uniform() {
        let mut t = term(10, 5);
        let path = tmp("uniform.bin");
        std::fs::write(&path, b"abcd").unwrap();
        let missing = tmp("does-not-exist");
        let cases = [
            ("f=24,s=1,v=1,i=1,t=f", &missing, 1),
            ("f=32,s=2,v=1,i=2,t=f", &path, 2),
            ("f=24,s=1,v=1,i=3,t=f,O=99", &path, 3),
            ("f=24,s=1,v=1,i=4,t=f,S=99", &path, 4),
            ("f=100,i=5,t=f", &path, 5),
            ("f=24,s=1,v=1,i=6,t=f,o=z", &path, 6),
            ("f=7,s=1,v=1,i=7,t=f", &path, 7),
        ];
        for (ctrl, p, id) in cases {
            assert_eq!(
                send_apc(&mut t, ctrl, p.as_bytes()),
                format!("\x1b_Gi={id};EBADF:cannot read image data\x1b\\"),
                "{ctrl}"
            );
            assert!(!has(&mut t, id));
        }

        // A file larger than the image needs is read up to the size it needs.
        assert_eq!(
            send_apc(&mut t, "f=24,s=1,v=1,i=8,t=f", path.as_bytes()),
            ok(8)
        );
        assert_eq!(rgba(&mut t, 8).unwrap(), b"abc\xff");
        std::fs::remove_file(&path).unwrap();

        // Direct data belongs to the client, so its errors stay specific.
        assert_eq!(
            send_apc(&mut t, "f=32,s=2,v=1,i=9", b"abcd"),
            "\x1b_Gi=9;EINVAL:pixel data size mismatch\x1b\\"
        );
    }

    // Compressed by libzstd, filtered by another implementation of the filter.
    const PLANAR_RGB: &str =
        "28b52ffd242dc5000070cecececece0032394047161f320004100025e196521401d6134372";
    const PLANAR_RGBA: &str =
        "28b52ffd243cfd0000a0cecececece0032394047161f3200969da4ab7a1f051000a5ea022bb08003082f44dc";

    fn unhex(s: &str) -> Vec<u8> {
        let digits = |i| u8::from_str_radix(&s[i..i + 2], 16).unwrap();
        (0..s.len()).step_by(2).map(digits).collect()
    }

    #[test]
    fn zstd_compression() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        let zstd = |data: &[u8]| compress_to_vec(data, CompressionLevel::Fastest);
        let mut t = term(10, 5);
        for (i, f, size) in [(1, 8, 2000), (2, 16, 4000), (3, 32, 8000)] {
            let px: Vec<u8> = (0..size).map(|i| (i / 7) as u8).collect();
            let r = send_apc(&mut t, &format!("f={f},s=50,v=40,i={i},o=s"), &zstd(&px));
            assert_eq!(r, ok(i));
            assert_eq!(rgba(&mut t, i).unwrap(), px);
        }
        let px = |x: usize, y: usize, c: usize| (x * 7 + y * 31 + c * 50 + x / 4 * 200) as u8;
        for (f, data) in [(24, PLANAR_RGB), (32, PLANAR_RGBA)] {
            let r = send_apc(&mut t, &format!("f={f},s=5,v=3,i=4,o=p"), &unhex(data));
            assert_eq!(r, ok(4));
            let expected: Vec<u8> = (0..60)
                .map(|i| match i % 4 {
                    3 if f == 24 => 255,
                    c => px(i / 4 % 5, i / 20, c),
                })
                .collect();
            assert_eq!(rgba(&mut t, 4).unwrap(), expected);
        }
        // Also for frames
        let r = send_apc(&mut t, "a=f,f=24,s=5,v=3,i=4,o=p", &unhex(PLANAR_RGB));
        assert_eq!(r, "\x1b_Gi=4,r=2;OK\x1b\\");

        let mut bad_sum = unhex(PLANAR_RGB);
        *bad_sum.last_mut().unwrap() ^= 1;
        let mut big_window = unhex(PLANAR_RGB);
        big_window.splice(4..6, [0x04, 14 << 3]); // 16 MB
        for (keys, data) in [
            ("f=24,s=5,v=3,o=p", bad_sum),
            ("f=24,s=5,v=3,o=p", big_window),
            ("f=24,s=5,v=2,o=p", unhex(PLANAR_RGB)), // more than the image needs
            ("f=24,s=5,v=4,o=p", unhex(PLANAR_RGB)),
            ("f=24,s=5,v=3,o=s", unhex(PLANAR_RGB)[..20].to_vec()),
            ("f=24,s=5,v=3,o=s", vec![0; 45]),
            ("f=8,s=5,v=3,o=p", zstd(&[0; 15])),
            ("f=100,o=s", zstd(&png_rgba(1, 1, &[0; 4]))),
            ("f=24,s=5,v=3,o=x", vec![0; 45]),
        ] {
            let r = send_apc(&mut t, &format!("i=5,{keys}"), &data);
            assert!(r.contains("EINVAL"), "{keys}: {r}");
        }
        let r = send_apc(&mut t, "f=32,s=65535,v=65535,i=5,o=s", &zstd(&[0; 99]));
        assert!(r.contains("ENOSPC"));
        assert!(!has(&mut t, 5));
    }

    #[test]
    fn verified_files() {
        use std::os::unix::fs::MetadataExt;
        let mut t = term(10, 5);
        let path = tmp("verified:with:colons");
        let link = tmp("verified-link");
        std::fs::write(&path, b"abc").unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let m = std::fs::metadata(&path).unwrap();
        let ns = |s: i64, ns: i64| s * 1_000_000_000 + ns;
        let good = [
            m.len() as i64,
            ns(m.mtime(), m.mtime_nsec()),
            ns(m.ctime(), m.ctime_nsec()),
            m.ino() as i64,
        ];
        let payload = |f: [i64; 4], path: &str| {
            format!("{}:{}:{}:{}:{path}", f[0], f[1], f[2], f[3]).into_bytes()
        };
        let mut send = |data: &[u8]| send_apc(&mut t, "f=24,s=1,v=1,i=1,t=F", data);
        assert_eq!(send(&payload(good, &path)), ok(1));
        assert_eq!(send(&payload(good, &link)), ok(1));

        let refused = "\x1b_Gi=1;EBADF:cannot read image data\x1b\\";
        for i in 0..4 {
            let mut bad = good;
            bad[i] += 1;
            assert_eq!(send(&payload(bad, &path)), refused);
        }
        let mut padded = b"0".to_vec();
        padded.extend(payload(good, &path));
        assert_eq!(send(&padded), refused);
        assert_eq!(send(path.as_bytes()), refused);
        assert_eq!(send(b"3:1:2"), refused);
        assert_eq!(send(&payload(good, "/dev/zero")), refused);
        std::fs::write(&path, b"abcd").unwrap(); // changed since
        assert_eq!(send(&payload(good, &path)), refused);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&link).unwrap();
        assert_eq!(send(&payload(good, &path)), refused);
    }

    #[test]
    fn endless_uploads_are_cut_off() {
        let mut t = term(10, 5);
        let chunk = format!("\x1b_Gm=1;{}\x1b\\", "A".repeat(14 << 20));
        send_apc(&mut t, "f=100,i=1,m=1", b"");
        for _ in 0..7 {
            t.feed(chunk.as_bytes());
        }
        assert_eq!(
            send_apc(&mut t, "m=0", b""),
            "\x1b_Gi=1;ENOSPC:too much image data\x1b\\"
        );
        assert_eq!(send_apc(&mut t, "f=24,s=1,v=1,i=1", b"abc"), ok(1));
    }

    #[test]
    fn reading_images_is_refused() {
        let mut t = term(10, 5);
        send_apc(&mut t, "f=24,s=2,v=1,i=1,m=1", b"abc");
        let r = send_apc(&mut t, "a=r,i=1", b"token");
        assert!(r.starts_with("\x1b_Gi=1;EPERM:"), "{r}");
        assert_eq!(send_apc(&mut t, "a=r,i=1,q=2", b""), "");
        assert_eq!(send_apc(&mut t, "m=0", b"def"), ok(1)); // the upload goes on
    }

    #[test]
    fn feature_query() {
        let mut t = term(10, 5);
        assert_eq!(
            send_apc(&mut t, "a=q,i=31,e=T,U=1,C=1", b""),
            "\x1b_Gi=31,e=T,C=1,U=1;OK\x1b\\"
        );
        assert!(!has(&mut t, 31));
        assert_eq!(
            send_apc(&mut t, "a=q,i=32,e=t,t=f,o=z,f=100,U=1", b""),
            "\x1b_Gi=32,e=t,t=f,o=z,f=100;OK\x1b\\"
        );

        for keys in ["e=t,t=F,o=s", "e=f,t=F,o=p"] {
            let r = send_apc(&mut t, &format!("a=q,i=32,{keys}"), b"");
            assert_eq!(r, format!("\x1b_Gi=32,{keys};OK\x1b\\"));
        }

        // Unimplemented actions and values are simply left out of the reply.
        assert_eq!(send_apc(&mut t, "a=q,i=33,e=r", b""), ok(33));
        for (query, reply) in [
            (
                "e=f,f=8,c=1,r=2,x=3,y=4,X=1,Y=5,z=-1",
                "e=f,c=1,r=2,x=3,y=4,Y=5,X=1,z=-1",
            ),
            ("e=f,X=2", "e=f"),
            ("e=a,s=3,v=2,c=1,r=4,z=9", "e=a,c=1,r=4,s=3,v=2,z=9"),
            (
                "e=c,c=1,r=2,x=3,y=4,X=5,Y=6,w=7,h=8,C=1",
                "e=c,c=1,r=2,x=3,y=4,Y=6,X=5,w=7,h=8,C=1",
            ),
        ] {
            let r = send_apc(&mut t, &format!("a=q,i=33,{query}"), b"");
            assert_eq!(r, format!("\x1b_Gi=33,{reply};OK\x1b\\"));
        }
        assert_eq!(
            send_apc(&mut t, "a=q,i=34,e=T,f=16,z=-1,N=1,P=1,Q=2,H=-3,V=4", b""),
            "\x1b_Gi=34,e=T,f=16,N=1,P=1,Q=2,z=-1,H=-3,V=4;OK\x1b\\"
        );
        assert_eq!(
            send_apc(&mut t, "a=q,i=35,e=d,d=f", b""),
            "\x1b_Gi=35,e=d,d=f;OK\x1b\\"
        );
        assert_eq!(
            send_apc(&mut t, "a=q,i=35,e=d,d=Z,z=2", b""),
            "\x1b_Gi=35,e=d,d=Z,z=2;OK\x1b\\"
        );
        assert_eq!(
            send_apc(&mut t, "a=q,i=35,e=t,f=8", b""),
            "\x1b_Gi=35,e=t,f=8;OK\x1b\\"
        );
        assert_eq!(
            send_apc(&mut t, "a=q,i=36,e=d,d=I,p=7", b""),
            "\x1b_Gi=36,e=d,d=I,p=7;OK\x1b\\"
        );

        // Default values are never echoed.
        assert_eq!(
            send_apc(&mut t, "a=q,i=37,e=t,f=32,t=d", b""),
            "\x1b_Gi=37,e=t;OK\x1b\\"
        );
        assert_eq!(send_apc(&mut t, "a=q,e=T,U=1", b""), "");
        assert_eq!(send_apc(&mut t, "a=q,i=38,e=T,q=1", b""), "");

        // A query between chunks leaves the transfer intact.
        let px = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(send_apc(&mut t, "f=32,s=1,v=2,i=5,m=1", &px[..6]), "");
        assert_eq!(
            send_apc(&mut t, "a=q,i=39,e=T,U=1", b""),
            "\x1b_Gi=39,e=T,U=1;OK\x1b\\"
        );
        assert_eq!(send_apc(&mut t, "m=0", &px[6..]), ok(5));
        assert_eq!(rgba(&mut t, 5).unwrap(), px);
    }

    #[test]
    fn shared_memory_medium() {
        let mut t = term(10, 5);
        let name = format!("astralia-rs-test-shm-{}", std::process::id());
        let px = [1, 2, 3, 4, 5, 6, 7, 8];
        std::fs::write(format!("/dev/shm/{name}"), px).unwrap();
        assert_eq!(
            send_apc(
                &mut t,
                "f=32,s=1,v=2,i=1,t=s",
                format!("/{name}").as_bytes()
            ),
            ok(1)
        );
        assert_eq!(rgba(&mut t, 1).unwrap(), px);
        assert!(!std::path::Path::new(&format!("/dev/shm/{name}")).exists()); // ownership passed on

        // A name that escapes /dev/shm is refused like any unreadable object.
        assert_eq!(
            send_apc(&mut t, "f=32,s=1,v=1,i=2,t=s", b"/../tmp/x"),
            "\x1b_Gi=2;EBADF:cannot read image data\x1b\\"
        );
    }

    #[test]
    fn compressed_png() {
        let mut t = term(10, 5);
        let px: Vec<u8> = (0..16).map(|i| i * 9).collect();
        assert_eq!(
            send_apc(&mut t, "f=100,i=1,o=z", &zlib(&png_rgba(2, 2, &px))),
            ok(1)
        );
        let img = t.graphics.find(1).unwrap();
        assert!(img.width == 2 && **img.pixels == px[..]);
    }

    #[test]
    fn malformed_apc_is_ignored() {
        let mut t = term(10, 2);
        t.feed(b"\x1b_Xnot-a-graphics-command\x1b\\");
        assert!(t.replies.is_empty());
        // The parser must still work normally afterwards.
        t.feed(b"A");
        assert_eq!(cell(&mut t, 0, 0).cp, 'A' as u32);
    }
}

// ---- kitty Unicode placeholders (test_kitty_placeholder.c) ----

mod placeholder {
    use super::*;
    use kitty_placeholder::{PLACEHOLDER_CP, PlaceholderCell, Run, decode, resolve};

    // Prints a placeholder cell (base + up to 3 diacritics); 0 omits a slot.
    fn feed_placeholder(t: &mut Term, diacritics: [u32; 3]) {
        let s: String = std::iter::once(PLACEHOLDER_CP)
            .chain(diacritics.into_iter().filter(|&d| d != 0))
            .map(|c| char::from_u32(c).unwrap())
            .collect();
        t.feed(s.as_bytes());
    }

    fn decode_at(t: &mut Term, col: usize) -> (PlaceholderCell, Cell) {
        let c = cell(t, 0, col);
        (decode(&t.composed, c.cp), c)
    }

    #[test]
    fn placeholders_can_be_parents() {
        let shown = |t: &Term| -> Vec<_> { t.displayed_images().map(|p| (p.row, p.col)).collect() };
        let print = |t: &mut Term, at: &str| {
            t.feed(format!("\x1b[{at}H\x1b[38;5;1m").as_bytes());
            feed_placeholder(t, [0x305, 0x305, 0]);
            t.feed(b"\x1b[m");
        };
        let mut t = term(20, 5);
        t.feed(b"\x1b_Ga=T,U=1,f=8,s=1,v=1,i=1,c=1,r=1;AA==\x1b\\");
        t.feed(b"\x1b_Ga=T,f=8,s=1,v=1,i=2,P=1,H=2,V=1;AA==\x1b\\");
        assert_eq!(shown(&t), []);
        print(&mut t, "3;6");
        assert_eq!(shown(&t), [(3, 7)]);
        print(&mut t, "2;9"); // the smallest row and column, each on its own
        assert_eq!(shown(&t), [(2, 7)]);
        t.feed(b"\x1b[5;1H\n\n\n");
        assert_eq!(shown(&t), [(-1, 7)]);
        t.feed(b"\x1b_Ga=d,d=y,y=1\x1b\\");
        assert_eq!(shown(&t).len(), 1);
        t.feed(b"\x1b[3J");
        assert_eq!(shown(&t), []);
        assert!(t.graphics.find(2).is_some()); // waits for new placeholders
        t.feed(b"\x1b[2J");
        assert!(t.graphics.find(1).is_some() && t.graphics.find(2).is_none());
    }

    // U+0305/U+030D/U+030E are the spec's own worked-example diacritics for 0/1/2
    #[test]
    fn diacritic_table_matches_spec_examples() {
        assert_eq!(kitty_diacritics::index(0x305), Some(0));
        assert_eq!(kitty_diacritics::index(0x30D), Some(1));
        assert_eq!(kitty_diacritics::index(0x30E), Some(2));
        assert_eq!(kitty_diacritics::index('A' as u32), None);
    }

    #[test]
    fn decode_cells() {
        let mut t = term(10, 2);
        t.feed(b"A");
        assert!(!decode_at(&mut t, 0).0.is_placeholder);

        // Row 1, column 2, MSB byte 0: diacritic indices 1, 2, 0.
        let mut t = term(10, 2);
        feed_placeholder(&mut t, [0x30D, 0x30E, 0x305]);
        assert_eq!(
            decode_at(&mut t, 0).0,
            PlaceholderCell {
                is_placeholder: true,
                row: Some(1),
                col: Some(2),
                msb: Some(0)
            }
        );

        let mut t = term(10, 2);
        feed_placeholder(&mut t, [0; 3]);
        assert_eq!(
            decode_at(&mut t, 0).0,
            PlaceholderCell {
                is_placeholder: true,
                ..Default::default()
            }
        );
    }

    // The spec's 2x2 example, every cell fully specified.
    #[test]
    fn inheritance_full_2x2_example() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[38;5;42m");
        feed_placeholder(&mut t, [0x305, 0x305, 0]);
        feed_placeholder(&mut t, [0x305, 0x30D, 0]);
        t.feed(b"\x1b[39m");
        let mut run = Run::default();
        for (i, want) in [(0, 0), (0, 1)].into_iter().enumerate() {
            let (pc, c) = decode_at(&mut t, i);
            let (r, col, _) = resolve(&mut run, &pc, c.fg, c.ul).unwrap();
            assert_eq!((r, col), want);
        }
    }

    // The spec's omission example: only the first cell of a line carries a
    // row diacritic; the rest inherit the row and increment the column.
    #[test]
    fn inheritance_row_then_omitted() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[38;5;42m");
        feed_placeholder(&mut t, [0x305, 0, 0]); // row 0, column omitted -> fresh run, col 0
        feed_placeholder(&mut t, [0; 3]);
        feed_placeholder(&mut t, [0; 3]);
        t.feed(b"\x1b[39m");
        let mut run = Run::default();
        for i in 0..3 {
            let (pc, c) = decode_at(&mut t, i);
            assert_eq!(
                resolve(&mut run, &pc, c.fg, c.ul).map(|r| (r.0, r.1)),
                Some((0, i as i32))
            );
        }
    }

    // Rewrapped to a narrower screen, a run goes on in the next row.
    #[test]
    fn inheritance_survives_rewrapping() {
        let mut t = term(10, 4);
        t.feed(b"\x1b[38;5;42m");
        feed_placeholder(&mut t, [0x30D, 0, 0]);
        for _ in 1..8 {
            feed_placeholder(&mut t, [0; 3]);
        }
        t.resize(3, 4);
        for (row, want) in [(0, 0), (1, 3), (2, 6)] {
            let mut run = kitty_placeholder::run_before(&t.composed, &t.normal, row);
            let c = cell(&mut t, row, 0);
            let pc = decode(&t.composed, c.cp);
            let got = resolve(&mut run, &pc, c.fg, c.ul);
            assert_eq!(got, Some((1, want, 0)), "row {row}");
        }
    }

    // A color change breaks the run.
    #[test]
    fn inheritance_breaks_on_color_change() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[38;5;42m");
        feed_placeholder(&mut t, [0x305, 0x305, 0]);
        t.feed(b"\x1b[38;5;43m");
        feed_placeholder(&mut t, [0; 3]);
        t.feed(b"\x1b[39m");
        let mut run = Run::default();
        let (pc, c) = decode_at(&mut t, 0);
        assert!(resolve(&mut run, &pc, c.fg, c.ul).is_some());
        let (pc, c) = decode_at(&mut t, 1);
        assert!(resolve(&mut run, &pc, c.fg, c.ul).is_none());
    }

    // Image ID rides the foreground color, placement ID the underline color.
    #[test]
    fn ids_ride_fg_and_underline_color() {
        let mut t = term(10, 2);
        t.feed(b"\x1b[38;5;42m\x1b[58;5;7m");
        feed_placeholder(&mut t, [0x305, 0x305, 0]);
        t.feed(b"\x1b[39m\x1b[59m");
        let c = cell(&mut t, 0, 0);
        assert!(color::tag(c.fg) == color::PALETTE && color::value(c.fg) == 42);
        assert!(color::tag(c.ul) == color::PALETTE && color::value(c.ul) == 7);
    }
}

// ---- sixel (test_sixel.c) ----

mod sixel_decode {
    use super::sixel::{SixelImage, decode};

    fn px(img: &SixelImage, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        img.rgba[i..i + 4].try_into().unwrap()
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const CLEAR: [u8; 4] = [0; 4];

    // Raster hint 3x6, register 0 pure red, three fully-set columns.
    #[test]
    fn raster_and_rgb_color() {
        let img = decode(b"\"1;1;3;6#0;2;100;0;0~~~").unwrap();
        assert_eq!((img.width, img.height), (3, 6));
        for y in 0..6 {
            for x in 0..3 {
                assert_eq!(px(&img, x, y), RED);
            }
        }
    }

    // HLS: hue=0 is sixel-blue (rotated +240 from standard HSL).
    #[test]
    fn hls_color() {
        let img = decode(b"#0;1;0;50;100~").unwrap();
        assert_eq!((img.width, img.height), (1, 6));
        for y in 0..6 {
            assert_eq!(px(&img, 0, y), [0, 0, 255, 255]);
        }
    }

    #[test]
    fn repeat_count() {
        let img = decode(b"#0;2;0;100;0!5~").unwrap();
        assert_eq!((img.width, img.height), (5, 6));
        for y in 0..6 {
            for x in 0..5 {
                assert_eq!(px(&img, x, y), [0, 255, 0, 255]);
            }
        }
    }

    // Define once, reselect later by index alone.
    #[test]
    fn color_reuse() {
        let img = decode(b"#0;2;100;0;0~#0~").unwrap();
        assert_eq!((img.width, img.height), (2, 6));
        for y in 0..6 {
            assert_eq!(px(&img, 0, y), RED);
            assert_eq!(px(&img, 1, y), RED);
        }
    }

    // $ carriage return and - graphical newline, checked pixel-for-pixel.
    #[test]
    fn band_transitions_reference_image() {
        let img = decode(b"\"1;1;2;12#0;2;100;0;0@?$?-?~").unwrap();
        assert_eq!((img.width, img.height), (2, 12));
        assert_eq!(px(&img, 0, 0), RED);
        for y in 1..6 {
            assert_eq!(px(&img, 0, y), CLEAR);
        }
        for y in 0..6 {
            assert_eq!(px(&img, 1, y), CLEAR);
        }
        assert_eq!(px(&img, 0, 6), CLEAR);
        for y in 6..12 {
            assert_eq!(px(&img, 1, y), RED);
        }
        assert_eq!(img.rgba.len(), 2 * 12 * 4);
    }

    #[test]
    fn empty_input() {
        assert!(decode(b"").is_none());
        assert!(decode(b"\"1;1;0;0").is_none()); // raster hint alone, no pixels
    }
}
