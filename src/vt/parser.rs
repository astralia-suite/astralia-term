//! DEC/ANSI escape sequence parser, after Paul Williams' state machine
//! (https://vt100.net/emu/dec_ansi_parser), in UTF-8 mode: bytes >= 0x80 are
//! UTF-8 in the ground state and 8-bit C1 controls are not recognized.

pub const MAX_PARAMS: usize = 32;
pub const MAX_INTERMEDIATES: usize = 2;
pub const PARAM_MAX: u32 = 0xffffff;

const OSC_MAX_LEN: usize = 1 << 20; // OSC 52 payloads can be large
const APC_MAX_LEN: usize = 16 << 20; // kitty graphics, unchunked
const DCS_MAX_LEN: usize = 16 << 20; // sixel images, unchunked
const STR_KEEP_CAP: usize = 64 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Csi {
    pub private_marker: u8, // '?', '>', '=', '<' or 0
    pub n_inter: u8,
    pub inter: [u8; MAX_INTERMEDIATES],
    pub fin: u8,
    pub nparams: usize,
    pub params: [u32; MAX_PARAMS],
    pub sub_mask: u32, // bit i: params[i] was introduced by ':'
}

impl Csi {
    /// Parameter `i`, or `def` when missing or 0 (the usual CSI default rule).
    pub fn param(&self, i: usize, def: u32) -> u32 {
        match self.params().get(i) {
            Some(&v) if v != 0 => v,
            _ => def,
        }
    }

    pub fn is_sub(&self, i: usize) -> bool {
        i < self.nparams && self.sub_mask & (1 << i) != 0
    }

    pub fn params(&self) -> &[u32] {
        &self.params[..self.nparams]
    }

    pub fn intermediates(&self) -> &[u8] {
        &self.inter[..self.n_inter as usize]
    }
}

/// Parser output. Every method defaults to doing nothing.
#[allow(unused_variables)]
pub trait Perform {
    fn print(&mut self, cp: u32) {}
    /// A run of printable ASCII in the ground state.
    fn print_ascii(&mut self, s: &[u8]) {
        for &c in s {
            self.print(c as u32);
        }
    }
    fn execute(&mut self, c: u8) {}
    fn csi(&mut self, csi: &Csi) {}
    fn esc(&mut self, inter: &[u8], fin: u8) {}
    /// `bel`: BEL-terminated rather than ST.
    fn osc(&mut self, data: &[u8], bel: bool) {}
    fn apc(&mut self, data: &[u8]) {}
    /// `private_marker`: '<', '=', '>', '?' or 0.
    fn dcs(&mut self, private_marker: u8, params: &[u32], fin: u8, data: &[u8]) {}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    Dcs, // passthrough: buffering the DCS string body until ST
    OscString,
    ApcString,
    SosPmString,
}

#[derive(Default)]
pub struct Parser {
    state: State,
    csi: Csi,
    param_overflow: bool,
    utf8_cp: u32,
    utf8_min: u32,
    utf8_left: u8,
    str: Vec<u8>, // OSC / APC / DCS payload
    str_overflow: bool,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, buf: &[u8], p: &mut impl Perform) {
        let mut i = 0;
        while i < buf.len() {
            if self.state == State::Ground && self.utf8_left == 0 {
                let start = i;
                while i < buf.len() && (0x20..0x7f).contains(&buf[i]) {
                    i += 1;
                }
                if i > start {
                    p.print_ascii(&buf[start..i]);
                    continue;
                }
            }
            self.byte(buf[i], p);
            i += 1;
        }
    }

    fn clear(&mut self) {
        self.csi.private_marker = 0;
        self.csi.n_inter = 0;
        self.csi.nparams = 0;
        self.csi.sub_mask = 0;
        self.param_overflow = false;
    }

    fn collect(&mut self, c: u8) {
        if (self.csi.n_inter as usize) < MAX_INTERMEDIATES {
            self.csi.inter[self.csi.n_inter as usize] = c;
            self.csi.n_inter += 1;
        } else {
            self.param_overflow = true;
        }
    }

    fn param_digit(&mut self, c: u8) {
        if self.csi.nparams == 0 {
            self.csi.nparams = 1;
            self.csi.params[0] = 0;
        }
        if self.param_overflow {
            return;
        }
        let v = &mut self.csi.params[self.csi.nparams - 1];
        *v = (*v * 10 + (c - b'0') as u32).min(PARAM_MAX);
    }

    fn param_sep(&mut self, sub: bool) {
        if self.csi.nparams == 0 {
            self.csi.nparams = 1;
            self.csi.params[0] = 0;
        }
        if self.csi.nparams >= MAX_PARAMS {
            self.param_overflow = true;
            return;
        }
        let i = self.csi.nparams;
        self.csi.nparams += 1;
        self.csi.params[i] = 0;
        if sub {
            self.csi.sub_mask |= 1 << i;
        }
    }

    fn csi_dispatch(&mut self, fin: u8, p: &mut impl Perform) {
        self.csi.fin = fin;
        p.csi(&self.csi);
        self.state = State::Ground;
    }

    fn esc_dispatch(&mut self, fin: u8, p: &mut impl Perform) {
        if !self.param_overflow {
            p.esc(self.csi.intermediates(), fin);
        }
        self.state = State::Ground;
    }

    fn str_start(&mut self, state: State) {
        self.state = state;
        self.str.clear();
        self.str_overflow = false;
    }

    fn str_put(&mut self, c: u8) {
        let max = match self.state {
            State::ApcString => APC_MAX_LEN,
            State::Dcs => DCS_MAX_LEN,
            _ => OSC_MAX_LEN,
        };
        if self.str_overflow {
            return;
        }
        if self.str.len() + 1 >= max {
            self.str_overflow = true;
            crate::log_warn!("vt", "string sequence exceeds {max} bytes, discarding");
            return;
        }
        self.str.push(c);
    }

    // Called whenever an OSC/APC/DCS string ends (BEL, ST, or a new ESC).
    fn str_end(&mut self, bel: bool, p: &mut impl Perform) {
        if !self.str_overflow {
            match self.state {
                State::OscString => p.osc(&self.str, bel),
                State::ApcString => p.apc(&self.str),
                State::Dcs => p.dcs(
                    self.csi.private_marker,
                    self.csi.params(),
                    self.csi.fin,
                    &self.str,
                ),
                _ => {}
            }
        }
        // Don't hold on to a huge buffer after a large transfer
        if self.str.capacity() > STR_KEEP_CAP {
            self.str = Vec::new();
        }
        self.str.clear();
    }

    fn utf8_start(&mut self, c: u8, p: &mut impl Perform) {
        let (cp, left, min) = match c {
            0xc2..=0xdf => (c & 0x1f, 1, 0x80),
            0xe0..=0xef => (c & 0x0f, 2, 0x800),
            0xf0..=0xf4 => (c & 0x07, 3, 0x10000),
            _ => return p.print(0xfffd),
        };
        self.utf8_cp = cp as u32;
        self.utf8_left = left;
        self.utf8_min = min;
    }

    // Returns true if c was consumed as a continuation byte.
    fn utf8_continue(&mut self, c: u8, p: &mut impl Perform) -> bool {
        if c & 0xc0 != 0x80 {
            self.utf8_left = 0;
            p.print(0xfffd);
            return false;
        }
        self.utf8_cp = self.utf8_cp << 6 | (c & 0x3f) as u32;
        self.utf8_left -= 1;
        if self.utf8_left > 0 {
            return true;
        }
        let cp = self.utf8_cp;
        let bad = cp < self.utf8_min || cp > 0x10ffff || (0xd800..=0xdfff).contains(&cp);
        p.print(if bad { 0xfffd } else { cp });
        true
    }

    fn ground(&mut self, c: u8, p: &mut impl Perform) {
        match c {
            0..0x20 => p.execute(c),
            0x20..0x7f => p.print(c as u32),
            0x7f => {}
            _ => self.utf8_start(c, p),
        }
    }

    fn escape(&mut self, c: u8, p: &mut impl Perform) {
        match c {
            0..0x20 => p.execute(c),
            0x20..0x30 => {
                self.collect(c);
                self.state = State::EscapeIntermediate;
            }
            b'[' => self.state = State::CsiEntry,
            b']' => self.str_start(State::OscString),
            b'_' => self.str_start(State::ApcString),
            b'P' => self.state = State::DcsEntry,
            b'X' | b'^' => self.state = State::SosPmString,
            0x30..0x7f => self.esc_dispatch(c, p),
            0x7f => {}
            _ => {
                self.state = State::Ground;
                self.ground(c, p);
            }
        }
    }

    fn escape_intermediate(&mut self, c: u8, p: &mut impl Perform) {
        match c {
            0..0x20 => p.execute(c),
            0x20..0x30 => self.collect(c),
            0x30..0x7f => self.esc_dispatch(c, p),
            0x7f => {}
            _ => self.state = State::Ground,
        }
    }

    fn csi_param(&mut self, c: u8, p: &mut impl Perform) {
        match c {
            0..0x20 => p.execute(c),
            0x20..0x30 => {
                self.collect(c);
                self.state = State::CsiIntermediate;
            }
            b'0'..=b'9' => {
                self.param_digit(c);
                self.state = State::CsiParam;
            }
            b';' | b':' => {
                self.param_sep(c == b':');
                self.state = State::CsiParam;
            }
            // private marker; only valid as the first byte
            0x3c..0x40 if self.state == State::CsiEntry => {
                self.csi.private_marker = c;
                self.state = State::CsiParam;
            }
            0x3c..0x40 => self.state = State::CsiIgnore,
            0x40..0x7f => self.csi_dispatch(c, p),
            0x7f => {}
            _ => self.state = State::CsiIgnore,
        }
    }

    fn csi_intermediate(&mut self, c: u8, p: &mut impl Perform) {
        match c {
            0..0x20 => p.execute(c),
            0x20..0x30 => self.collect(c),
            0x30..0x40 => self.state = State::CsiIgnore,
            0x40..0x7f => self.csi_dispatch(c, p),
            _ => {}
        }
    }

    // Ps;Ps;... params + optional private marker, ended by a final byte that
    // enters DCS string passthrough. No intermediates/ignore-state
    // distinction: sixel headers ("Pi;Pa;Pv q") never use them.
    fn dcs_header(&mut self, c: u8) {
        match c {
            0..0x20 => {} // C0 controls are ignored in the DCS header
            0x20..0x30 => self.collect(c),
            b'0'..=b'9' => {
                self.param_digit(c);
                self.state = State::DcsParam;
            }
            b';' | b':' => {
                self.param_sep(c == b':');
                self.state = State::DcsParam;
            }
            0x3c..0x40 => {
                if self.state == State::DcsEntry {
                    self.csi.private_marker = c;
                    self.state = State::DcsParam;
                }
            }
            0x40..0x7f => {
                self.csi.fin = c;
                self.str_start(State::Dcs);
            }
            _ => {} // malformed
        }
    }

    fn csi_ignore(&mut self, c: u8, p: &mut impl Perform) {
        match c {
            0..0x20 => p.execute(c),
            0x40..0x7f => self.state = State::Ground,
            _ => {}
        }
    }

    fn string(&mut self, c: u8, p: &mut impl Perform) {
        if c == 0x07 && self.state == State::OscString {
            // BEL terminates OSC
            self.str_end(true, p);
            self.state = State::Ground;
        } else if c >= 0x20 {
            self.str_put(c);
        }
        // other C0 controls are ignored inside strings
    }

    fn in_string(&self) -> bool {
        matches!(self.state, State::OscString | State::ApcString | State::Dcs)
    }

    fn byte(&mut self, c: u8, p: &mut impl Perform) {
        if self.utf8_left > 0 && self.utf8_continue(c, p) {
            return;
        }

        // "anywhere" transitions
        if c == 0x18 || c == 0x1a {
            if self.in_string() {
                self.str.clear();
            }
            p.execute(c);
            self.state = State::Ground;
            return;
        }
        if c == 0x1b {
            if self.in_string() {
                self.str_end(false, p);
            }
            self.clear();
            self.state = State::Escape;
            return;
        }

        match self.state {
            State::Ground => self.ground(c, p),
            State::Escape => self.escape(c, p),
            State::EscapeIntermediate => self.escape_intermediate(c, p),
            State::CsiEntry | State::CsiParam => self.csi_param(c, p),
            State::CsiIntermediate => self.csi_intermediate(c, p),
            State::CsiIgnore => self.csi_ignore(c, p),
            State::OscString | State::ApcString | State::Dcs => self.string(c, p),
            State::DcsEntry | State::DcsParam => self.dcs_header(c),
            State::SosPmString => {} // swallowed until ST
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    // Records every callback as text, e.g. "P(41)X(0a)C(?25h)"
    #[derive(Default)]
    struct Log(String);

    impl Perform for Log {
        fn print(&mut self, cp: u32) {
            write!(self.0, "P({cp:x})").unwrap();
        }
        fn execute(&mut self, c: u8) {
            write!(self.0, "X({c:02x})").unwrap();
        }
        fn csi(&mut self, c: &Csi) {
            self.0.push_str("C(");
            if c.private_marker != 0 {
                self.0.push(c.private_marker as char);
            }
            for (i, v) in c.params().iter().enumerate() {
                let sep = if i == 0 {
                    ""
                } else if c.is_sub(i) {
                    ":"
                } else {
                    ";"
                };
                write!(self.0, "{sep}{v}").unwrap();
            }
            for &i in c.intermediates() {
                self.0.push(i as char);
            }
            write!(self.0, "{})", c.fin as char).unwrap();
        }
        fn esc(&mut self, inter: &[u8], fin: u8) {
            write!(
                self.0,
                "E({}{})",
                String::from_utf8_lossy(inter),
                fin as char
            )
            .unwrap();
        }
        fn osc(&mut self, data: &[u8], bel: bool) {
            write!(
                self.0,
                "O({}{})",
                String::from_utf8_lossy(data),
                if bel { "|bel" } else { "" }
            )
            .unwrap();
        }
        fn apc(&mut self, data: &[u8]) {
            write!(self.0, "A({})", String::from_utf8_lossy(data)).unwrap();
        }
    }

    // Whole buffer at once, then one byte at a time to exercise state carried across reads
    fn expect(input: &[u8], expected: &str) {
        let mut log = Log::default();
        Parser::new().feed(input, &mut log);
        assert_eq!(log.0, expected, "input {input:?}");

        let mut log = Log::default();
        let mut parser = Parser::new();
        for b in input {
            parser.feed(std::slice::from_ref(b), &mut log);
        }
        assert_eq!(log.0, expected, "(bytewise) input {input:?}");
    }

    #[test]
    fn text_and_c0() {
        expect(b"ab", "P(61)P(62)");
        expect(b"a\r\nb", "P(61)X(0d)X(0a)P(62)");
    }

    #[test]
    fn utf8() {
        expect(b"\xc3\xa9", "P(e9)");
        expect(b"\xe4\xb8\xad", "P(4e2d)");
        expect(b"\xf0\x9f\x98\x80", "P(1f600)");
        expect(b"\xc0\xaf", "P(fffd)P(fffd)"); // invalid lead byte
        expect(b"\xe0\x80\xaf", "P(fffd)"); // overlong
        expect(b"\xed\xa0\x80", "P(fffd)"); // surrogate
        expect(b"\xc3a", "P(fffd)P(61)"); // truncated sequence
        expect(b"\xe4\xb8\x1b[m", "P(fffd)C(m)"); // ESC interrupts UTF-8
    }

    #[test]
    fn csi() {
        expect(b"\x1b[H", "C(H)");
        expect(b"\x1b[12;34H", "C(12;34H)");
        expect(b"\x1b[;5H", "C(0;5H)");
        expect(b"\x1b[?25l", "C(?25l)");
        expect(b"\x1b[?1049;2004h", "C(?1049;2004h)");
        expect(b"\x1b[38:2::10:20:30m", "C(38:2:0:10:20:30m)");
        expect(b"\x1b[4:3m", "C(4:3m)");
        expect(b"\x1b[2 q", "C(2 q)");
        expect(b"\x1b[>c", "C(>c)");
        expect(b"\x1b[1\n2H", "X(0a)C(12H)"); // C0 executes inside CSI
        expect(b"\x1b[1?2Hx", "P(78)"); // misplaced marker: ignored
        expect(b"\x1b[99999999999A", "C(16777215A)"); // clamped
    }

    #[test]
    fn esc() {
        expect(b"\x1b7\x1b8", "E(7)E(8)");
        expect(b"\x1b(0", "E((0)");
        expect(b"\x1b#8", "E(#8)");
    }

    #[test]
    fn strings() {
        expect(b"\x1b]0;title\x07", "O(0;title|bel)");
        expect("\x1b]2;té\x1b\\".as_bytes(), "O(2;té)E(\\)");
        expect(b"\x1b_Gf=24;AAAA\x1b\\x", "A(Gf=24;AAAA)E(\\)P(78)");
        // DCS (not logged here) and SOS/PM are swallowed
        expect(b"\x1bPq#0;1\x1b\\z", "E(\\)P(7a)");
        expect(b"\x1b^hidden\x1b\\z", "E(\\)P(7a)");
    }

    #[test]
    fn can_aborts() {
        expect(b"\x1b[12\x18a", "X(18)P(61)");
        expect(b"\x1b]0;x\x18a", "X(18)P(61)");
    }

    #[test]
    fn dcs_header() {
        struct D(Vec<(u8, Vec<u32>, u8, Vec<u8>)>);
        impl Perform for D {
            fn dcs(&mut self, m: u8, params: &[u32], fin: u8, data: &[u8]) {
                self.0.push((m, params.to_vec(), fin, data.to_vec()));
            }
        }
        let mut d = D(Vec::new());
        Parser::new().feed(b"\x1bP0;1;0q#0;2;0;0;0\x1b\\", &mut d);
        assert_eq!(d.0, vec![(0, vec![0, 1, 0], b'q', b"#0;2;0;0;0".to_vec())]);
    }
}
