//! OSC handlers: title, palette and fg/bg/cursor color set/query/reset, OSC 8
//! hyperlinks, OSC 52 clipboard writes (reads denied).
use super::{HostEvent, Term};
use crate::core::base64;
use crate::log_dbg;

// strtol() over the whole field: leading spaces and a sign allowed, saturating.
fn parse_long(s: &[u8]) -> Option<i64> {
    let s = s.trim_ascii_start();
    let (neg, digits) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let v = digits.iter().fold(0i64, |v, &d| {
        v.saturating_mul(10).saturating_add((d - b'0') as i64)
    });
    Some(if neg { -v } else { v })
}

// Parses n hex digits and scales them to 8 bits.
fn hex_component(s: &[u8]) -> Option<u32> {
    if s.is_empty() || s.len() > 4 {
        return None;
    }
    let mut v = 0;
    for &c in s {
        v = v << 4 | (c as char).to_digit(16)?;
    }
    let max = (1u32 << (4 * s.len())) - 1;
    Some((v * 255 + max / 2) / max)
}

// XParseColor subset: rgb:r/g/b (1-4 hex digits each) and #rgb forms.
fn parse_color(spec: &[u8]) -> Option<u32> {
    let mut c = [0u32; 3];
    if let Some(s) = spec.strip_prefix(b"rgb:") {
        let mut parts = s.splitn(3, |&b| b == b'/');
        for v in &mut c {
            *v = hex_component(parts.next()?)?;
        }
    } else if let Some(s) = spec.strip_prefix(b"#") {
        let len = s.len();
        if len == 0 || len % 3 != 0 || len > 12 {
            return None;
        }
        // Unlike rgb:, #rgb forms keep the most significant digits
        let n = len / 3;
        for (i, v) in c.iter_mut().enumerate() {
            *v = hex_component(&s[i * n..i * n + n.min(2)])?;
        }
    } else {
        return None;
    }
    Some(c[0] << 16 | c[1] << 8 | c[2])
}

// Splits at the first ';': the field and the rest, if any.
fn next_field(s: &[u8]) -> (&[u8], Option<&[u8]>) {
    match s.iter().position(|&c| c == b';') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    }
}

impl Term {
    fn reply_color(&mut self, bel: bool, prefix: &str, rgb: u32) {
        let (r, g, b) = ((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
        self.reply_st(
            bel,
            &format!(
                "\x1b]{prefix};rgb:{:04x}/{:04x}/{:04x}",
                r * 257,
                g * 257,
                b * 257
            ),
        );
    }

    fn osc_palette(&mut self, mut args: Option<&[u8]>, bel: bool) {
        while let Some(a) = args {
            let (idx, rest) = next_field(a);
            let Some(rest) = rest else { return };
            let (spec, rest) = next_field(rest);
            if let Some(idx @ 0..256) = parse_long(idx) {
                if spec == b"?" {
                    self.reply_color(bel, &format!("4;{idx}"), self.palette[idx as usize]);
                } else if let Some(rgb) = parse_color(spec) {
                    self.palette[idx as usize] = rgb;
                    self.colors_changed = true;
                }
            }
            args = rest;
        }
    }

    // OSC 10/11/12; extra arguments apply to the following numbers.
    fn osc_dynamic_colors(&mut self, mut ps: i64, mut args: Option<&[u8]>, bel: bool) {
        while let Some(a) = args {
            if ps > 12 {
                break;
            }
            let (spec, rest) = next_field(a);
            if spec == b"?" {
                let rgb = match ps {
                    10 => self.default_fg,
                    11 => self.default_bg,
                    _ if !self.cursor_color_set => self.default_fg,
                    _ => self.cursor_color,
                };
                self.reply_color(bel, &ps.to_string(), rgb);
            } else if let Some(rgb) = parse_color(spec) {
                match ps {
                    10 => self.default_fg = rgb,
                    11 => {} // the default background is always black
                    _ => {
                        self.cursor_color = rgb;
                        self.cursor_color_set = true;
                    }
                }
                self.colors_changed = true;
                self.cursor_dirty = true;
            }
            args = rest;
            ps += 1;
        }
    }

    fn osc_reset_palette(&mut self, args: Option<&[u8]>) {
        let Some(mut a) = args.filter(|a| !a.is_empty()) else {
            self.palette = self.initial_palette;
            self.colors_changed = true;
            return;
        };
        loop {
            let (idx, rest) = next_field(a);
            if let Some(idx @ 0..256) = parse_long(idx) {
                self.palette[idx as usize] = self.initial_palette[idx as usize];
                self.colors_changed = true;
            }
            match rest {
                Some(r) => a = r,
                None => break,
            }
        }
    }

    fn osc_clipboard(&mut self, args: &[u8]) {
        let (targets, Some(data)) = next_field(args) else {
            return;
        };
        if data == b"?" {
            log_dbg!("osc", "OSC 52 clipboard read denied");
            return;
        }
        let target = targets
            .iter()
            .copied()
            .find(|c| b"cps".contains(c))
            .unwrap_or(b'c');
        match base64::decode(data) {
            Some(text) => self.events.push(HostEvent::Clipboard(target, text)),
            None => log_dbg!("osc", "OSC 52: invalid base64"),
        }
    }

    // OSC 8 ; params ; URI. An empty URI closes the link; only `id=` is read
    // from the ':'-separated params. Control characters in a URI reject the link.
    fn osc_hyperlink(&mut self, args: &[u8]) {
        let (params, uri) = next_field(args);
        let Some(uri) = uri.filter(|u| !u.is_empty()) else {
            self.link = 0;
            return;
        };
        if uri.iter().any(|&c| c < 0x20 || c == 0x7f) {
            self.link = 0;
            return;
        }
        let mut id: &[u8] = b"";
        // An empty param ends the list
        for p in params.split(|&c| c == b':').take_while(|p| !p.is_empty()) {
            if let Some(v) = p.strip_prefix(b"id=") {
                id = v;
            }
        }
        // Handles are keyed on bytes; invalid UTF-8 is kept lossily
        let (id, uri) = (String::from_utf8_lossy(id), String::from_utf8_lossy(uri));
        self.link = self.hyperlinks.intern(&id, &uri);
    }

    pub(super) fn osc_dispatch(&mut self, data: &[u8], bel: bool) {
        let (ps, args) = next_field(data);
        let Some(ps) = parse_long(ps) else { return };

        match ps {
            0 | 2 => {
                if let Some(a) = args {
                    self.events.push(HostEvent::Title(a.to_vec()));
                }
            }
            1 => {} // icon name
            4 => self.osc_palette(args, bel),
            10..=12 => self.osc_dynamic_colors(ps, args, bel),
            8 => {
                if let Some(a) = args {
                    self.osc_hyperlink(a);
                }
            }
            52 => {
                if let Some(a) = args {
                    self.osc_clipboard(a);
                }
            }
            104 => self.osc_reset_palette(args),
            110 => {
                self.default_fg = self.initial_fg;
                self.colors_changed = true;
            }
            111 => {
                self.default_bg = self.initial_bg;
                self.colors_changed = true;
            }
            112 => {
                self.cursor_color = self.initial_cursor;
                self.cursor_color_set = self.initial_cursor_set;
                self.cursor_dirty = true;
            }
            _ => log_dbg!("osc", "unhandled OSC {ps}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(parse_color(b"rgb:ff/80/00"), Some(0xff8000));
        assert_eq!(parse_color(b"rgb:f/8/0"), Some(0xff8800));
        assert_eq!(parse_color(b"rgb:ffff/0000/8080"), Some(0xff0080));
        assert_eq!(parse_color(b"#ff8000"), Some(0xff8000));
        assert_eq!(parse_color(b"#f80"), Some(0xff8800));
        assert_eq!(parse_color(b"#ffff80800000"), Some(0xff8000));
        assert_eq!(parse_color(b"rgb:ff/80"), None);
        assert_eq!(parse_color(b"red"), None);
        assert_eq!(parse_long(b" +12"), Some(12));
        assert_eq!(parse_long(b"1x"), None);
        assert_eq!(parse_long(b""), None);
    }
}
