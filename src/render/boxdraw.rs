//! Procedural U+2500..U+259F: line, dash and block rectangles, plus
//! supersampled coverage masks for arcs and diagonals. Font glyphs stop short
//! of the cell edge, so stacked rows would show gaps.

pub const FIRST: u32 = 0x2500;
pub const LAST: u32 = 0x259f;
pub const MAX_RECTS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Lines,
    Dash,
    Block,
    Arc,
    Diag,
}

pub const NONE: u8 = 0;
pub const LIGHT: u8 = 1;
pub const HEAVY: u8 = 2;
pub const DOUBLE: u8 = 3;

pub const UL: u8 = 1;
pub const UR: u8 = 2;
pub const LL: u8 = 4;
pub const LR: u8 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    pub kind: Kind,
    pub left: u8, // weights; Lines and Arc
    pub right: u8,
    pub up: u8,
    pub down: u8,
    pub dashes: u8, // Dash: segments per cell
    pub horizontal: bool,
    pub weight: u8,
    pub x0: u8, // Block: one rectangle in eighths of the cell
    pub y0: u8,
    pub x1: u8,
    pub y1: u8,
    pub quadrants: u8, // Block: union of UL/UR/LL/LR, replaces the rectangle
    pub alpha: u8,     // Block: 255 solid, less for shades
    pub diag: u8,      // Diag: 1 for U+2571, 2 for U+2572, 3 for both
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub alpha: u8,
}

/// Up to `MAX_RECTS` rectangles, no allocation.
#[derive(Default)]
pub struct Rects {
    buf: [Rect; MAX_RECTS],
    n: usize,
}

impl Rects {
    pub fn as_slice(&self) -> &[Rect] {
        &self.buf[..self.n]
    }

    fn add(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, alpha: u8) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.buf[self.n] = Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
            alpha,
        };
        self.n += 1;
    }
}

const fn w(l: u8, r: u8, u: u8, d: u8) -> u8 {
    l | r << 2 | u << 4 | d << 6
}

// U+2500..U+257F as left, right, up, down weights; 0 entries are dashes, arcs and diagonals
#[rustfmt::skip]
const LINE_TABLE: [u8; 0x80] = [
    // U+2500..U+250F
    w(1,1,0,0), w(2,2,0,0), w(0,0,1,1), w(0,0,2,2), 0, 0, 0, 0, 0, 0, 0, 0, w(0,1,0,1), w(0,2,0,1), w(0,1,0,2), w(0,2,0,2),
    // U+2510..U+251F
    w(1,0,0,1), w(2,0,0,1), w(1,0,0,2), w(2,0,0,2), w(0,1,1,0), w(0,2,1,0), w(0,1,2,0), w(0,2,2,0),
    w(1,0,1,0), w(2,0,1,0), w(1,0,2,0), w(2,0,2,0), w(0,1,1,1), w(0,2,1,1), w(0,1,2,1), w(0,1,1,2),
    // U+2520..U+252F
    w(0,1,2,2), w(0,2,2,1), w(0,2,1,2), w(0,2,2,2), w(1,0,1,1), w(2,0,1,1), w(1,0,2,1), w(1,0,1,2),
    w(1,0,2,2), w(2,0,2,1), w(2,0,1,2), w(2,0,2,2), w(1,1,0,1), w(2,1,0,1), w(1,2,0,1), w(2,2,0,1),
    // U+2530..U+253F
    w(1,1,0,2), w(2,1,0,2), w(1,2,0,2), w(2,2,0,2), w(1,1,1,0), w(2,1,1,0), w(1,2,1,0), w(2,2,1,0),
    w(1,1,2,0), w(2,1,2,0), w(1,2,2,0), w(2,2,2,0), w(1,1,1,1), w(2,1,1,1), w(1,2,1,1), w(2,2,1,1),
    // U+2540..U+254F
    w(1,1,2,1), w(1,1,1,2), w(1,1,2,2), w(2,1,2,1), w(1,2,2,1), w(2,1,1,2), w(1,2,1,2), w(2,2,2,1),
    w(2,2,1,2), w(2,1,2,2), w(1,2,2,2), w(2,2,2,2), 0, 0, 0, 0,
    // U+2550..U+255F
    w(3,3,0,0), w(0,0,3,3), w(0,3,0,1), w(0,1,0,3), w(0,3,0,3), w(3,0,0,1), w(1,0,0,3), w(3,0,0,3),
    w(0,3,1,0), w(0,1,3,0), w(0,3,3,0), w(3,0,1,0), w(1,0,3,0), w(3,0,3,0), w(0,3,1,1), w(0,1,3,3),
    // U+2560..U+256F
    w(0,3,3,3), w(3,0,1,1), w(1,0,3,3), w(3,0,3,3), w(3,3,0,1), w(1,1,0,3), w(3,3,0,3), w(3,3,1,0),
    w(1,1,3,0), w(3,3,3,0), w(3,3,1,1), w(1,1,3,3), w(3,3,3,3), 0, 0, 0,
    // U+2570..U+257F
    0, 0, 0, 0, w(1,0,0,0), w(0,0,1,0), w(0,1,0,0), w(0,0,0,1),
    w(2,0,0,0), w(0,0,2,0), w(0,2,0,0), w(0,0,0,2), w(1,2,0,0), w(0,0,1,2), w(2,1,0,0), w(0,0,2,1),
];

fn block(x0: u8, y0: u8, x1: u8, y1: u8) -> Spec {
    Spec {
        kind: Kind::Block,
        x0,
        y0,
        x1,
        y1,
        alpha: 255,
        ..Spec::default()
    }
}

fn lookup_dash(cp: u32) -> Option<Spec> {
    let (i, dashes) = match cp {
        0x2504..=0x250b => (
            cp - 0x2504,
            [3, 3, 3, 3, 4, 4, 4, 4][(cp - 0x2504) as usize],
        ),
        0x254c..=0x254f => (cp - 0x254c, 2),
        _ => return None,
    };
    Some(Spec {
        kind: Kind::Dash,
        dashes,
        horizontal: i & 2 == 0,
        weight: if i & 1 != 0 { HEAVY } else { LIGHT },
        ..Spec::default()
    })
}

fn lookup_block(cp: u32) -> Spec {
    const QUADRANTS: [u8; 10] = [
        LL,
        LR,
        UL,
        UL | LL | LR,
        UL | LR,
        UL | UR | LL,
        UL | UR | LR,
        UR,
        UR | LL,
        UR | LL | LR,
    ];
    let n = (cp - 0x2580) as u8;
    match n {
        0 => block(0, 0, 8, 4),
        1..=8 => block(0, 8 - n, 8, 8),
        9..=15 => block(0, 0, 16 - n, 8),
        16 => block(4, 0, 8, 8),
        17..=19 => Spec {
            alpha: 64 * (n - 16) - 1,
            ..block(0, 0, 8, 8)
        },
        20 => block(0, 0, 8, 1),
        21 => block(7, 0, 8, 8),
        _ => Spec {
            quadrants: QUADRANTS[(n - 22) as usize],
            ..block(0, 0, 0, 0)
        },
    }
}

/// `None` when the codepoint is not drawn procedurally.
pub fn lookup(cp: u32) -> Option<Spec> {
    if !(FIRST..=LAST).contains(&cp) {
        return None;
    }
    Some(match cp {
        0x2580.. => lookup_block(cp),
        0x2571..=0x2573 => Spec {
            kind: Kind::Diag,
            diag: (cp - 0x2570) as u8,
            ..Spec::default()
        },
        0x256d..=0x2570 => {
            let right = (cp == 0x256d || cp == 0x2570) as u8;
            let down = (cp == 0x256d || cp == 0x256e) as u8;
            Spec {
                kind: Kind::Arc,
                right,
                left: 1 - right,
                down,
                up: 1 - down,
                ..Spec::default()
            }
        }
        _ => lookup_dash(cp).unwrap_or_else(|| {
            let p = LINE_TABLE[(cp - FIRST) as usize];
            Spec {
                kind: Kind::Lines,
                left: p & 3,
                right: p >> 2 & 3,
                up: p >> 4 & 3,
                down: p >> 6 & 3,
                ..Spec::default()
            }
        }),
    })
}

fn thickness(weight: u8, light: i32) -> i32 {
    match weight {
        LIGHT => light,
        HEAVY => light * 2,
        DOUBLE => light * 3,
        _ => 0,
    }
}

// Where perpendicular arms meet: the span all strokes cross
fn structure_span(len: i32, ta: i32, tb: i32) -> (i32, i32) {
    let (mut lo, mut hi) = (len / 2, len / 2);
    let mut have = false;
    for t in [ta, tb] {
        if t == 0 {
            continue;
        }
        let s = (len - t) / 2;
        lo = if have { lo.min(s) } else { s };
        hi = if have { hi.max(s + t) } else { s + t };
        have = true;
    }
    (lo, hi)
}

fn line_rects(s: &Spec, cw: i32, ch: i32, light: i32, out: &mut Rects) {
    let (tl, tr) = (thickness(s.left, light), thickness(s.right, light));
    let (tu, td) = (thickness(s.up, light), thickness(s.down, light));
    let (vx0, vx1) = structure_span(cw, tu, td);
    let (hy0, hy1) = structure_span(ch, tl, tr);
    let vdouble = s.up == DOUBLE || s.down == DOUBLE;
    let hdouble = s.left == DOUBLE || s.right == DOUBLE;

    // A double arm meeting a double structure stops its inner stroke at the corner
    for k in 0..2 {
        let x = (cw - 3 * light) / 2 + 2 * light * k;
        let side_h = if k == 0 { s.left } else { s.right };
        let side_v = if k == 0 { s.up } else { s.down };
        if s.up == DOUBLE {
            let inner = hdouble && side_h != 0;
            out.add(x, 0, x + light, if inner { hy0 + light } else { hy1 }, 255);
        }
        if s.down == DOUBLE {
            let inner = hdouble && side_h != 0;
            out.add(x, if inner { hy1 - light } else { hy0 }, x + light, ch, 255);
        }
        let y = (ch - 3 * light) / 2 + 2 * light * k;
        if s.left == DOUBLE {
            let inner = vdouble && side_v != 0;
            out.add(0, y, if inner { vx0 + light } else { vx1 }, y + light, 255);
        }
        if s.right == DOUBLE {
            let inner = vdouble && side_v != 0;
            out.add(if inner { vx1 - light } else { vx0 }, y, cw, y + light, 255);
        }
    }

    if s.up != DOUBLE {
        let x = (cw - tu) / 2;
        out.add(x, 0, x + tu, hy1, 255);
    }
    if s.down != DOUBLE {
        let x = (cw - td) / 2;
        out.add(x, hy0, x + td, ch, 255);
    }
    if s.left != DOUBLE {
        let y = (ch - tl) / 2;
        out.add(0, y, vx1, y + tl, 255);
    }
    if s.right != DOUBLE {
        let y = (ch - tr) / 2;
        out.add(vx0, y, cw, y + tr, 255);
    }
}

fn dash_rects(s: &Spec, cw: i32, ch: i32, light: i32, out: &mut Rects) {
    let len = if s.horizontal { cw } else { ch };
    let t = thickness(s.weight, light);
    let n = s.dashes as i32;
    let gap = (len / (2 * n)).max(1);
    let (g0, g1) = (gap / 2, gap - gap / 2);
    for i in 0..n {
        let a = i * len / n + g0;
        let b = (i + 1) * len / n - g1;
        if s.horizontal {
            out.add(a, (ch - t) / 2, b, (ch - t) / 2 + t, 255);
        } else {
            out.add((cw - t) / 2, a, (cw - t) / 2 + t, b, 255);
        }
    }
}

fn block_rects(s: &Spec, cw: i32, ch: i32, out: &mut Rects) {
    if s.quadrants == 0 {
        let e = |v: u8, len: i32| len * v as i32 / 8;
        out.add(e(s.x0, cw), e(s.y0, ch), e(s.x1, cw), e(s.y1, ch), s.alpha);
        return;
    }
    let (xm, ym) = (cw / 2, ch / 2);
    for (q, x0, y0, x1, y1) in [
        (UL, 0, 0, xm, ym),
        (UR, xm, 0, cw, ym),
        (LL, 0, ym, xm, ch),
        (LR, xm, ym, cw, ch),
    ] {
        if s.quadrants & q != 0 {
            out.add(x0, y0, x1, y1, 255);
        }
    }
}

/// Rectangles for a Lines, Dash or Block spec; empty for Arc and Diag.
pub fn rects(s: &Spec, cw: i32, ch: i32, light: i32) -> Rects {
    let mut out = Rects::default();
    match s.kind {
        Kind::Lines => line_rects(s, cw, ch, light, &mut out),
        Kind::Dash => dash_rects(s, cw, ch, light, &mut out),
        Kind::Block => block_rects(s, cw, ch, &mut out),
        Kind::Arc | Kind::Diag => {}
    }
    out
}

const SUPERSAMPLE: i32 = 4;

struct Stroke<'a> {
    spec: &'a Spec,
    cw: f64,
    ch: f64,
    half: f64,
    cx: f64, // where the two stroke centerlines meet
    cy: f64,
    ex: f64, // +1 or -1: direction of the horizontal and vertical arms
    ey: f64,
    radius: f64,
}

impl Stroke<'_> {
    // Circular corner of radius min(cx, cy), joined to straight arms
    fn arc_covers(&self, x: f64, y: f64) -> bool {
        let (u, v) = ((x - self.cx) * self.ex, (y - self.cy) * self.ey);
        let r = self.radius;
        let dist = if u >= r && v >= r {
            return false;
        } else if u >= r {
            v
        } else if v >= r {
            u
        } else {
            (u - r).hypot(v - r) - r
        };
        dist.abs() <= self.half
    }

    fn diag_covers(&self, x: f64, y: f64) -> bool {
        let norm = self.cw.hypot(self.ch);
        (self.spec.diag & 1 != 0
            && (self.ch * x + self.cw * y - self.cw * self.ch).abs() / norm <= self.half)
            || (self.spec.diag & 2 != 0 && (self.ch * x - self.cw * y).abs() / norm <= self.half)
    }
}

/// 8-bit coverage of an Arc or Diag spec into a cw x ch mask.
pub fn mask(s: &Spec, cw: i32, ch: i32, light: i32, mask: &mut [u8], stride: usize) {
    let (sx0, sy0) = ((cw - light) / 2, (ch - light) / 2);
    let (cx, cy) = (
        sx0 as f64 + light as f64 / 2.0,
        sy0 as f64 + light as f64 / 2.0,
    );
    let k = Stroke {
        spec: s,
        cw: cw as f64,
        ch: ch as f64,
        half: light as f64 / 2.0,
        cx,
        cy,
        ex: if s.right != 0 { 1.0 } else { -1.0 },
        ey: if s.down != 0 { 1.0 } else { -1.0 },
        radius: cx.min(cy),
    };
    let ss = SUPERSAMPLE as f64;
    for py in 0..ch {
        for px in 0..cw {
            let mut hits = 0;
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let x = px as f64 + (sx as f64 + 0.5) / ss;
                    let y = py as f64 + (sy as f64 + 0.5) / ss;
                    hits += if s.kind == Kind::Arc {
                        k.arc_covers(x, y)
                    } else {
                        k.diag_covers(x, y)
                    } as i32;
                }
            }
            mask[py as usize * stride + px as usize] =
                (hits * 255 / (SUPERSAMPLE * SUPERSAMPLE)) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CW: i32 = 11;
    const CH: i32 = 23;
    const L: i32 = 2; // light stroke width

    struct Px([[u8; CW as usize]; CH as usize]);

    impl Px {
        fn at(&self, y: i32, x: i32) -> u8 {
            self.0[y as usize][x as usize]
        }
        fn on(&self, y: i32, x: i32) -> bool {
            self.at(y, x) != 0
        }
        fn count(&self) -> i32 {
            self.0.iter().flatten().filter(|&&p| p != 0).count() as i32
        }
        fn column_full(&self, x: i32) -> bool {
            (0..CH).all(|y| self.on(y, x))
        }
        fn row_full(&self, y: i32) -> bool {
            (0..CW).all(|x| self.on(y, x))
        }
    }

    fn render(cp: u32) -> Px {
        let mut px = Px([[0; CW as usize]; CH as usize]);
        let s = lookup(cp).unwrap();
        if matches!(s.kind, Kind::Arc | Kind::Diag) {
            let mut m = [0u8; (CH * 12) as usize];
            mask(&s, CW, CH, L, &mut m, 12);
            for y in 0..CH as usize {
                px.0[y].copy_from_slice(&m[y * 12..y * 12 + CW as usize]);
            }
            return px;
        }
        for r in rects(&s, CW, CH, L).as_slice() {
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    assert!(x >= 0 && x < CW && y >= 0 && y < CH);
                    px.0[y as usize][x as usize] = r.alpha;
                }
            }
        }
        px
    }

    #[test]
    fn range() {
        assert!(lookup('a' as u32).is_none());
        assert!(lookup(0x24ff).is_none());
        assert!(lookup(0x25a0).is_none());
        for cp in FIRST..=LAST {
            let s = lookup(cp).unwrap();
            if s.kind == Kind::Lines {
                assert!(s.left | s.right | s.up | s.down != 0, "{cp:x}");
            }
        }
    }

    #[test]
    fn lines() {
        let p = render(0x2502);
        assert_eq!(p.count(), L * CH);
        assert!(p.column_full((CW - L) / 2));
        assert_eq!(render(0x2503).count(), L * 2 * CH);
        let p = render(0x2500);
        assert_eq!(p.count(), L * CW);
        assert!(p.row_full((CH - L) / 2));

        let p = render(0x253c);
        assert!(p.column_full((CW - L) / 2) && p.row_full((CH - L) / 2));
        assert_eq!(p.count(), L * CH + L * CW - L * L);

        let p = render(0x250c);
        assert!(
            !p.on(0, CW / 2) && p.on(CH - 1, CW / 2) && !p.on(CH / 2, 0) && p.on(CH / 2, CW - 1)
        );
        assert!(p.on((CH - L) / 2, (CW - L) / 2));

        let p = render(0x2574);
        assert!(p.on(CH / 2, 0) && !p.on(CH / 2, CW - 1));
    }

    #[test]
    fn double() {
        let (hy, vx) = ((CH - 3 * L) / 2, (CW - 3 * L) / 2);
        let p = render(0x2551);
        assert!(p.column_full(vx) && p.column_full(vx + 2 * L) && !p.column_full(vx + L));
        let p = render(0x2550);
        assert!(p.row_full(hy) && p.row_full(hy + 2 * L) && !p.row_full(hy + L));

        let p = render(0x2554);
        assert!(p.on(hy, vx) && p.on(hy, CW - 1) && p.on(CH - 1, vx));
        assert!(!p.on(hy + L, vx + L) && !p.on(hy + L, CW - 1));
        assert!(p.on(hy + 2 * L, vx + 2 * L) && p.on(CH - 1, vx + 2 * L));
        assert!(!p.on(hy + 2 * L, vx + L) && !p.on(hy + L, vx + 2 * L));

        let p = render(0x256c);
        assert!(!p.on(hy + L, 0) && !p.on(0, vx + L));
        assert!(!p.on(hy + L, vx + L));
        assert!(p.on(hy, 0) && p.on(0, vx) && p.on(CH - 1, vx + 2 * L) && p.on(hy + 2 * L, CW - 1));

        let p = render(0x256b);
        assert!(p.row_full((CH - L) / 2) && p.column_full(vx) && p.column_full(vx + 2 * L));
    }

    #[test]
    fn dashes() {
        let p = render(0x2504);
        let y = (CH - L) / 2;
        let runs = (0..CW)
            .filter(|&x| p.on(y, x) && (x == 0 || !p.on(y, x - 1)))
            .count();
        assert_eq!(runs, 3);
        let lead = (0..CW).take_while(|&x| !p.on(y, x)).count() as i32;
        let first_end = lead + (lead..CW).take_while(|&x| p.on(y, x)).count() as i32;
        let second_start = first_end + (first_end..CW).take_while(|&x| !p.on(y, x)).count() as i32;
        let trail = (0..CW).take_while(|&i| !p.on(y, CW - 1 - i)).count() as i32;
        assert_eq!(lead + trail, second_start - first_end); // seams match the inner gaps

        let p = render(0x254e);
        let x = (CW - L) / 2;
        let runs = (0..CH)
            .filter(|&yy| p.on(yy, x) && (yy == 0 || !p.on(yy - 1, x)))
            .count();
        assert_eq!(runs, 2);
        assert!(!p.on(0, x) && !p.on(CH - 1, x));
    }

    #[test]
    fn blocks() {
        assert_eq!(render(0x2588).count(), CW * CH);
        let p = render(0x2580);
        assert!(p.count() == CW * (CH / 2) && p.on(0, 0) && !p.on(CH / 2, 0));
        let p = render(0x2584);
        assert!(p.count() == CW * (CH - CH * 4 / 8) && !p.on(0, 0) && p.on(CH - 1, 0));
        let p = render(0x258f);
        assert!(p.on(0, 0) && !p.on(0, CW / 8 + 1));

        let p = render(0x2591);
        assert!(p.count() == CW * CH && p.at(0, 0) < 128 && p.at(0, 0) > 0);
        assert!(render(0x2593).at(0, 0) > p.at(0, 0));

        let p = render(0x2599);
        assert!(p.on(0, 0) && !p.on(0, CW - 1) && p.on(CH - 1, 0) && p.on(CH - 1, CW - 1));
        let p = render(0x259a);
        assert!(p.on(0, 0) && !p.on(0, CW - 1) && !p.on(CH - 1, 0) && p.on(CH - 1, CW - 1));
    }

    #[test]
    fn arcs_and_diagonals() {
        let (cx, cy) = ((CW - L) / 2, (CH - L) / 2);
        let p = render(0x256d);
        assert!(p.at(CH - 1, cx) > 128 && p.at(cy, CW - 1) > 128);
        assert!(p.at(0, 0) == 0 && p.at(0, CW - 1) == 0 && p.at(CH - 1, 0) == 0);
        let p = render(0x256f);
        assert!(p.at(0, cx) > 128 && p.at(cy, 0) > 128 && p.at(CH - 1, CW - 1) == 0);

        let p = render(0x2571);
        assert!(p.on(0, CW - 1) && p.on(CH - 1, 0) && !p.on(0, 0) && !p.on(CH - 1, CW - 1));
        let slash = p.count();
        let p = render(0x2572);
        assert!(p.on(0, 0) && p.on(CH - 1, CW - 1) && !p.on(0, CW - 1));
        assert_eq!(p.count(), slash);
        let p = render(0x2573);
        assert!(p.on(0, 0) && p.on(0, CW - 1) && p.on(CH - 1, 0) && p.on(CH - 1, CW - 1));
    }
}
