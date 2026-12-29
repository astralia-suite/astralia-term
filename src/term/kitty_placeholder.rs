//! Kitty graphics Unicode placeholders: diacritic decoding and the
//! left-neighbor inheritance rule for omitted diacritics.
use super::composed::ComposedTable;
use super::grid::Grid;
use super::kitty_diacritics;

/// Placeholder base codepoint (U+10EEEE).
pub const PLACEHOLDER_CP: u32 = 0x10EEEE;

/// Row/column/MSB diacritics of one placeholder cell; `None` where omitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaceholderCell {
    pub is_placeholder: bool,
    pub row: Option<i32>,
    pub col: Option<i32>,
    pub msb: Option<i32>,
}

/// Decodes a cell's `cp` as the placeholder base plus any attached diacritics.
/// `is_placeholder` is false, and every other field `None`, otherwise.
pub fn decode(composed: &ComposedTable, cp: u32) -> PlaceholderCell {
    let chain = composed.get(cp);
    let base = chain.map_or(cp, |c| c.cps()[0]);
    let mut pc = PlaceholderCell::default();
    if base != PLACEHOLDER_CP {
        return pc;
    }
    pc.is_placeholder = true;
    let Some(chain) = chain else { return pc };
    for (i, &d) in chain.cps().iter().enumerate().skip(1).take(3) {
        let Some(idx) = kitty_diacritics::index(d) else {
            continue;
        };
        let slot = match i {
            1 => &mut pc.row,
            2 => &mut pc.col,
            _ => &mut pc.msb,
        };
        *slot = Some(idx as i32);
    }
    pc
}

/// Left-to-right scan state for one screen row. Reset (default) before the
/// first cell of a row.
#[derive(Clone, Copy, Debug, Default)]
pub struct Run {
    valid: bool,
    fg: u32,
    ul: u32,
    row: i32,
    col: i32,
    msb: i32,
}

/// Resolves `pc` against `run` (the previous placeholder cell in this row),
/// applying the protocol's diacritic-omission rules, and advances `run`.
/// `fg`/`ul` are the cell's raw colors. Returns `(row, col, msb)`, or `None`
/// if row/col can't be determined (the run is then invalidated, so a broken
/// run doesn't propagate bad inheritance further right).
pub fn resolve(run: &mut Run, pc: &PlaceholderCell, fg: u32, ul: u32) -> Option<(i32, i32, i32)> {
    let (mut row, mut col, mut msb) = (pc.row, pc.col, pc.msb);
    let same = run.valid && run.fg == fg && run.ul == ul;

    match (row, col, msb) {
        (None, None, None) if same => {
            row = Some(run.row);
            col = Some(run.col + 1);
            msb = Some(run.msb);
        }
        (Some(r), None, None) => {
            if same && run.row == r {
                col = Some(run.col + 1);
                msb = Some(run.msb);
            } else {
                // No matching predecessor: a fresh run starting at this row. The
                // protocol's worked example (row given, column omitted, on the
                // first cell of each line) only renders if column defaults to 0.
                col = Some(0);
                msb = Some(0);
            }
        }
        (Some(r), Some(c), None) if same && run.row == r && run.col + 1 == c => msb = Some(run.msb),
        _ => {}
    }

    let (Some(row), Some(col)) = (row, col) else {
        run.valid = false;
        return None;
    };
    let msb = msb.unwrap_or(0);
    *run = Run {
        valid: true,
        fg,
        ul,
        row,
        col,
        msb,
    };
    Some((row, col, msb))
}

/// The state live row `row` starts with: a resize can wrap a run of placeholders,
/// which goes on inheriting from the row above then.
pub fn run_before(composed: &ComposedTable, grid: &Grid, row: i32) -> Run {
    let cells = |r: i32| grid.row_ref(r).cells.as_deref().unwrap_or(&[]);
    let continues = |r: i32| {
        r > -grid.scrollback_used
            && grid.row_ref(r - 1).wrapped
            && cells(r - 1)
                .last()
                .is_some_and(|c| decode(composed, c.cp).is_placeholder)
    };
    let mut first = row;
    while continues(first) {
        first -= 1;
    }
    let mut run = Run::default();
    for c in (first..row).flat_map(cells) {
        let pc = decode(composed, c.cp);
        if pc.is_placeholder {
            resolve(&mut run, &pc, c.fg, c.ul);
        } else {
            run = Run::default();
        }
    }
    run
}
