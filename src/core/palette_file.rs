use std::path::PathBuf;

pub const COLORS: usize = 16;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct PaletteFile {
    pub colors: [Option<u32>; COLORS],
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub cursor: Option<u32>,
}

fn parse_hex(s: &[u8]) -> Option<u32> {
    let s = s.strip_prefix(b"#").unwrap_or(s);
    if s.len() < 6 || !(s.len() == 6 || s[6] == b'\r') {
        return None;
    }
    let mut v = 0;
    for &c in &s[..6] {
        v = v << 4 | (c as char).to_digit(16)?;
    }
    Some(v)
}

impl PaletteFile {
    /// `key=RRGGBB` lines (fg, bg, cursor, color0..color15); unknown or malformed lines are skipped. `None` when no key was read.
    pub fn parse(text: &[u8]) -> Option<Self> {
        let mut p = Self::default();
        let mut any = false;
        for line in text.split(|&c| c == b'\n') {
            let Some(eq) = line.iter().position(|&c| c == b'=') else {
                continue;
            };
            let (key, val) = (&line[..eq], &line[eq + 1..]);
            if key.len() >= 16 {
                continue;
            }
            let Some(rgb) = parse_hex(val) else { continue };
            let slot = match key {
                b"fg" => &mut p.fg,
                b"bg" => &mut p.bg,
                b"cursor" => &mut p.cursor,
                _ => match key
                    .strip_prefix(b"color")
                    .and_then(|n| std::str::from_utf8(n).ok()?.parse::<usize>().ok())
                {
                    Some(i) if i < COLORS => &mut p.colors[i],
                    _ => continue,
                },
            };
            *slot = Some(rgb);
            any = true;
        }
        any.then_some(p)
    }

    pub fn load(path: &std::path::Path) -> Option<Self> {
        use std::io::Read;
        let mut buf = Vec::with_capacity(1023);
        std::fs::File::open(path)
            .ok()?
            .take(1023)
            .read_to_end(&mut buf)
            .ok()?;
        Self::parse(&buf)
    }

    /// `$XDG_STATE_HOME/astralia/palette`, else `$HOME/.local/state/astralia/palette`.
    pub fn path() -> Option<PathBuf> {
        state_dir().map(|d| d.join("astralia/palette"))
    }
}

/// `$XDG_STATE_HOME` when absolute, else `$HOME/.local/state`.
pub fn state_dir() -> Option<PathBuf> {
    match std::env::var_os("XDG_STATE_HOME") {
        Some(s) if s.as_encoded_bytes().first() == Some(&b'/') => Some(s.into()),
        _ => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".local/state")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        let p = PaletteFile::parse(
            b"fg=ddeeff\nbg=#102030\ncursor=9b57f4\ncolor0=000001\ncolor15=fffffe\n",
        )
        .unwrap();
        assert_eq!(p.fg, Some(0xddeeff));
        assert_eq!(p.bg, Some(0x102030));
        assert_eq!(p.cursor, Some(0x9b57f4));
        assert_eq!(p.colors[0], Some(0x000001));
        assert_eq!(p.colors[15], Some(0xfffffe));
        assert_eq!(p.colors[7], None);

        assert_eq!(PaletteFile::parse(b""), None);
        assert_eq!(
            PaletteFile::parse(
                b"garbage\nfg=12345\nfg=zzzzzz\ncolor16=ffffff\ncolor-1=ffffff\nbogus=ffffff\n"
            ),
            None
        );

        // A bad line does not hide the good ones around it
        let p = PaletteFile::parse(b"bg=nothex\nfg=010203\ncolorx=ffffff\ncolor3=040506").unwrap();
        assert_eq!((p.fg, p.bg), (Some(0x010203), None));
        assert_eq!(p.colors[3], Some(0x040506));

        assert_eq!(
            PaletteFile::parse(b"fg=010203\r\n").unwrap().fg,
            Some(0x010203)
        );
        assert_eq!(PaletteFile::parse(b"fg=0102031\n"), None);
    }
}
