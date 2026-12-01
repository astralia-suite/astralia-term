//! Font set: regular face plus lazily loaded bold/italic, and cell metrics.
//! Port of `font.c`. Glyphs live in fcft's cache and are borrowed for as long
//! as the `Fonts` they came from.
use super::ffi::*;
use std::cell::Cell;
use std::ffi::{CStr, CString};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

const STYLE_ATTRS: [&str; 4] = [
    "",
    "weight=bold",
    "slant=italic",
    "weight=bold:slant=italic",
];

pub fn init() -> bool {
    // SAFETY: plain library init
    unsafe { fcft_init(FCFT_LOG_COLORIZE_AUTO, false, FCFT_LOG_CLASS_WARNING) }
}

pub fn fini() {
    // SAFETY: every Fonts has been dropped by then
    unsafe { fcft_fini() }
}

pub struct Fonts {
    name: CString,
    dpi: i32,
    face: [Cell<*mut fcft_font>; 4],
    face_failed: [Cell<bool>; 4],

    pub cell_width: i32,
    pub cell_height: i32,
    pub baseline: i32,      // ascent: y offset of the baseline in a cell
    pub underline_pos: i32, // from the baseline, downwards
    pub underline_thickness: i32,
    pub strikeout_pos: i32,
    pub strikeout_thickness: i32,
}

fn load_face(name: &CStr, dpi: i32, style: Style) -> *mut fcft_font {
    let extra = STYLE_ATTRS[style as usize];
    let attrs = CString::new(format!(
        "dpi={dpi}{}{extra}",
        if extra.is_empty() { "" } else { ":" }
    ))
    .unwrap_or_default();
    let names = [name.as_ptr()];
    // SAFETY: names and attrs outlive the call
    unsafe { fcft_from_name(1, names.as_ptr(), attrs.as_ptr()) }
}

impl Fonts {
    /// `name` is a fontconfig pattern such as `monospace:size=10`.
    pub fn load(name: &str, dpi: i32) -> Option<Fonts> {
        let dpi = if dpi > 0 { dpi } else { 96 };
        let cname = CString::new(name).ok()?;
        let regular = load_face(&cname, dpi, Style::Regular);
        if regular.is_null() {
            astralia::log_err!("font", "failed to load font '{name}'");
            return None;
        }
        let mut f = Fonts {
            name: cname,
            dpi,
            face: Default::default(),
            face_failed: Default::default(),
            cell_width: 0,
            cell_height: 0,
            baseline: 0,
            underline_pos: 0,
            underline_thickness: 0,
            strikeout_pos: 0,
            strikeout_thickness: 0,
        };
        f.face[0].set(regular);

        // SAFETY: regular is a live font; the glyph belongs to its cache
        let r = unsafe { &*regular };
        // Cell width from a typical glyph: max_advance is inflated by odd ones
        let m =
            unsafe { fcft_rasterize_char_utf32(regular, 'M' as u32, FCFT_SUBPIXEL_NONE).as_ref() };
        f.cell_width = m
            .map(|m| m.advance.x)
            .filter(|&x| x > 0)
            .unwrap_or(r.max_advance.x);
        f.cell_height = r.height.max(r.ascent + r.descent);
        f.baseline = r.ascent;
        f.underline_thickness = r.underline.thickness.max(1);
        f.underline_pos = -r.underline.position;
        f.strikeout_thickness = r.strikeout.thickness.max(1);
        f.strikeout_pos = -r.strikeout.position;

        if f.cell_width <= 0 || f.cell_height <= 0 {
            astralia::log_err!("font", "font '{name}' has invalid metrics");
            return None;
        }
        // SAFETY: fcft's name is NUL-terminated or NULL
        let shown = if r.name.is_null() {
            name.into()
        } else {
            unsafe { CStr::from_ptr(r.name) }.to_string_lossy()
        };
        astralia::log_info!("font", "{shown}: cell {}x{}", f.cell_width, f.cell_height);
        Some(f)
    }

    fn face_for(&self, style: Style) -> *mut fcft_font {
        let i = style as usize;
        if self.face[i].get().is_null() && !self.face_failed[i].get() {
            let face = load_face(&self.name, self.dpi, style);
            if face.is_null() {
                astralia::log_warn!(
                    "font",
                    "no {} face for '{}'; using regular",
                    STYLE_ATTRS[i],
                    self.name.to_string_lossy()
                );
                self.face_failed[i].set(true);
            }
            self.face[i].set(face);
        }
        let face = self.face[i].get();
        if face.is_null() {
            self.face[0].get()
        } else {
            face
        }
    }

    pub fn glyph(&self, cp: u32, style: Style) -> Option<&fcft_glyph> {
        // SAFETY: the glyph lives in the face's cache until the face is destroyed in drop()
        unsafe { fcft_rasterize_char_utf32(self.face_for(style), cp, FCFT_SUBPIXEL_NONE).as_ref() }
    }

    /// Shaped glyphs for a base character plus combining marks; `None` when
    /// fcft lacks grapheme shaping or shaping failed.
    pub fn grapheme(&self, cps: &[u32], style: Style) -> Option<impl Iterator<Item = &fcft_glyph>> {
        // SAFETY: as glyph(); fcft's glyph pointers in a grapheme are non-null
        unsafe {
            if fcft_capabilities() & FCFT_CAPABILITY_GRAPHEME_SHAPING == 0 {
                return None;
            }
            let g = fcft_rasterize_grapheme_utf32(
                self.face_for(style),
                cps.len(),
                cps.as_ptr(),
                FCFT_SUBPIXEL_NONE,
            )
            .as_ref()?;
            Some(
                std::slice::from_raw_parts(g.glyphs, g.count)
                    .iter()
                    .map(|&p| &*p),
            )
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in &self.face {
            // SAFETY: fcft_destroy accepts NULL; no glyph borrow outlives &mut self
            unsafe { fcft_destroy(f.get()) };
        }
    }
}

/// Point size of a pattern's `size=` token, or `fallback` when it has none.
pub fn pattern_size(pattern: &str, fallback: f64) -> f64 {
    pattern
        .split(':')
        .find_map(|t| t.strip_prefix("size="))
        .and_then(|v| {
            let end = v
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(v.len());
            v[..end].parse::<f64>().ok()
        })
        .filter(|&v| v > 0.0)
        .unwrap_or(fallback)
}

/// `pattern` with its `size=`/`pixelsize=` tokens replaced by `size`.
pub fn pattern_with_size(pattern: &str, size: f64) -> String {
    let mut out: Vec<&str> = pattern
        .split(':')
        .filter(|t| !t.is_empty() && !t.starts_with("size=") && !t.starts_with("pixelsize="))
        .collect();
    let s = format!("size={size}");
    out.push(&s);
    out.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_sizes() {
        assert_eq!(pattern_size("monospace:size=15", 1.0), 15.0);
        assert_eq!(pattern_size("Fira Code:pixelsize=20", 12.0), 12.0);
        assert_eq!(pattern_size("monospace", 12.0), 12.0);
        assert_eq!(
            pattern_with_size("monospace:size=15:weight=bold", 16.0),
            "monospace:weight=bold:size=16"
        );
        assert_eq!(pattern_with_size("mono:pixelsize=20", 9.5), "mono:size=9.5");
        assert_eq!(pattern_with_size("", 10.0), "size=10");
    }
}
