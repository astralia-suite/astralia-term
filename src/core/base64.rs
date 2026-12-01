const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn decode_char(c: u8) -> Option<u32> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    } as u32)
}

/// Strict padded decode; `None` on malformed input.
pub fn decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    decode_into(input, &mut out)?;
    Some(out)
}

/// Appends the decoded bytes to `out`; `None` (with `out` partially written) on malformed input.
pub fn decode_into(input: &[u8], out: &mut Vec<u8>) -> Option<()> {
    if input.len() % 4 != 0 {
        return None;
    }
    let last = input.len().wrapping_sub(4);
    for (i, quad) in input.chunks_exact(4).enumerate() {
        let mut v = [0u32; 4];
        let mut pad = 0;
        for j in 0..4 {
            if quad[j] == b'=' && i * 4 == last && j >= 2 {
                pad += 1;
            } else if pad > 0 {
                return None;
            } else {
                v[j] = decode_char(quad[j])?;
            }
        }
        let bits = v[0] << 18 | v[1] << 12 | v[2] << 6 | v[3];
        out.push((bits >> 16) as u8);
        if pad < 2 {
            out.push((bits >> 8) as u8);
        }
        if pad < 1 {
            out.push(bits as u8);
        }
    }
    Some(())
}

pub fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let bits = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(ALPHABET[(bits >> 18) as usize] as char);
        out.push(ALPHABET[(bits >> 12 & 63) as usize] as char);
        out.push(if c.len() > 1 {
            ALPHABET[(bits >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            ALPHABET[(bits & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        assert_eq!(decode(b"TWFu").as_deref(), Some(&b"Man"[..]));
        assert_eq!(decode(b"TWE=").as_deref(), Some(&b"Ma"[..]));
        assert_eq!(decode(b"TQ==").as_deref(), Some(&b"M"[..]));
        assert_eq!(decode(b"TQ=a"), None);
        assert_eq!(decode(b"T==="), None);
        assert_eq!(decode(b"TWF"), None);
        assert_eq!(decode(b"TQ==TWFu"), None); // padding only in the last quad
        assert_eq!(decode(b"").as_deref(), Some(&b""[..]));
        assert_eq!(encode(b"Ma"), "TWE=");
        assert_eq!(encode(b"Man"), "TWFu");
        assert_eq!(encode(b"M"), "TQ==");
    }
}
