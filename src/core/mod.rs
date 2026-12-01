pub mod base64;
pub mod log;
pub mod palette_file;
#[rustfmt::skip] // generated
mod width_table;

/// Display width of a codepoint: 0, 1 or 2, independent of the locale.
pub fn cp_width(cp: u32) -> u8 {
    if cp < 0x7f {
        return (cp >= 0x20) as u8;
    }
    if cp >= 0x110000 {
        return 1;
    }
    // 2-bit codes: 0 = width 1, 1 = width 0, 2 = width 2
    let byte = width_table::WIDTH_STAGE2[width_table::WIDTH_STAGE1[(cp >> 8) as usize] as usize]
        [((cp & 0xff) >> 2) as usize];
    match (byte >> ((cp & 3) * 2)) & 3 {
        0 => 1,
        1 => 0,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::cp_width;

    #[test]
    fn widths() {
        assert_eq!(cp_width('a' as u32), 1);
        assert_eq!(cp_width('\t' as u32), 0);
        assert_eq!(cp_width(0x00e9), 1); // é
        assert_eq!(cp_width(0x0301), 0); // combining acute
        assert_eq!(cp_width(0x200b), 0); // zero width space
        assert_eq!(cp_width(0x00ad), 1); // soft hyphen
        assert_eq!(cp_width(0x4e2d), 2); // 中
        assert_eq!(cp_width(0xff21), 2); // fullwidth A
        assert_eq!(cp_width(0x1f600), 2); // 😀
        assert_eq!(cp_width(0x1160), 0); // Hangul medial vowel
        assert_eq!(cp_width(0x2fffd), 2); // unassigned, plane 2
        assert_eq!(cp_width(0x2500), 1); // box drawing
        assert_eq!(cp_width(0xe000), 1); // private use
        assert_eq!(cp_width(0x110000), 1);
    }
}
