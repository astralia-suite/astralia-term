//! Sixel body decoder, adapted from foot's sixel.c decode algorithm
//! (Copyright (c) 2019 Daniel Eklöf, MIT; see LICENSE) and its hsl.c color
//! conversion. A pure buffer-in/pixmap-out function: no incremental streaming
//! and no grid coupling (scroll/erase come from the graphics anchor cell), and
//! no Pan/Pad pixel-doubling: the aspect-ratio parameters are accepted but
//! ignored, since real-world producers leave them at their 1:1 default.

pub const MAX_COLORS: usize = 1024;
pub const MAX_WIDTH: i32 = 4096;
pub const MAX_HEIGHT: i32 = 4096;

pub struct SixelImage {
    pub rgba: Vec<u8>, // width * height * 4, straight alpha, row-major
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Main,
    Raster,
    Repeat,
    Color,
}

struct Decoder {
    rgba: Vec<u8>,                   // width * rows_alloc * 4
    width: i32,                      // current pixel width; grows to fit as needed
    height: i32,                     // highest row touched by a sixel char, + 1
    rows_alloc: i32,                 // allocated rows (>= height), grows in bands of 6
    col: i32,                        // cursor, in pixels
    row: i32,                        // top of the current band
    palette: Box<[u32; MAX_COLORS]>, // packed 0x00RRGGBB, opaque
    color_idx: usize,
    color: u32,
    repeat_count: u32,
    params: [u32; 5],
    nparams: usize,
    param: u32,
    state: State,
    error: bool,
}

fn accum_digit(v: u32, c: u8) -> u32 {
    (v * 10 + (c - b'0') as u32).min(0xffffff)
}

// Sixel's HLS hues run blue=0/red=120/green=240, rotated from "standard" HSL
// (red=0/green=120/blue=240); adapted from foot's hsl_to_rgb().
fn hls_to_rgb(hue: i32, lum: i32, sat: i32) -> u32 {
    let hue = (hue + 240) % 360;
    let (l, s) = (lum as f64 / 100.0, sat as f64 / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((hue as f64 / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match hue {
        ..=60 => (c, x, 0.0),
        61..=120 => (x, c, 0.0),
        121..=180 => (0.0, c, x),
        181..=240 => (0.0, x, c),
        241..=300 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let q = |v: f64| ((v + m) * 255.0).round() as u32;
    q(r) << 16 | q(g) << 8 | q(b)
}

impl Decoder {
    fn ensure_width(&mut self, min_width: i32) -> bool {
        if min_width <= self.width {
            return true;
        }
        if min_width > MAX_WIDTH {
            return false;
        }
        if self.rows_alloc > 0 {
            let (old, new) = (self.width as usize * 4, min_width as usize * 4);
            let mut rgba = vec![0; new * self.rows_alloc as usize];
            for y in 0..self.rows_alloc as usize {
                rgba[y * new..y * new + old].copy_from_slice(&self.rgba[y * old..y * old + old]);
            }
            self.rgba = rgba;
        }
        self.width = min_width;
        true
    }

    fn ensure_height(&mut self, min_height: i32) -> bool {
        if min_height <= self.height {
            return true;
        }
        if min_height > MAX_HEIGHT {
            return false;
        }
        let new_rows_alloc = (min_height + 5) / 6 * 6;
        if new_rows_alloc > self.rows_alloc {
            self.rgba
                .resize(self.width as usize * 4 * new_rows_alloc as usize, 0);
            self.rows_alloc = new_rows_alloc;
        }
        self.height = min_height;
        true
    }

    fn draw_sixel_run(&mut self, bits: u8, count: u32) {
        if self.error {
            return;
        }
        let count = count.max(1) as i32;
        if !self.ensure_width(self.col + count) || !self.ensure_height(self.row + 6) {
            self.error = true;
            return;
        }
        let [_, r, g, b] = self.color.to_be_bytes();
        for x in self.col..self.col + count {
            for bit in 0..6 {
                if bits & (1 << bit) != 0 {
                    let i = ((self.row + bit) as usize * self.width as usize + x as usize) * 4;
                    self.rgba[i..i + 4].copy_from_slice(&[r, g, b, 0xff]);
                }
            }
        }
        self.col += count;
    }

    fn push_param(&mut self) {
        if self.nparams < self.params.len() {
            self.params[self.nparams] = self.param;
            self.nparams += 1;
        }
    }

    // DECGRA "Pan;Pad;Ph;Pv: a sizing hint only.
    fn finish_raster(&mut self) {
        self.push_param();
        if self.nparams > 2 && self.params[2] > 0 {
            self.ensure_width((self.params[2] as i32).min(MAX_WIDTH));
        }
        if self.nparams > 3 && self.params[3] > 0 {
            self.ensure_height((self.params[3] as i32).min(MAX_HEIGHT));
        }
        self.state = State::Main;
    }

    fn finish_color(&mut self) {
        self.push_param();
        if self.nparams > 0 {
            self.color_idx = (self.params[0] as usize).min(MAX_COLORS - 1);
        }
        if self.nparams > 4 {
            let p = self.params;
            let (c1, c2, c3) = (
                p[2].min(i32::MAX as u32) as i32,
                p[3].min(i32::MAX as u32) as i32,
                p[4].min(i32::MAX as u32) as i32,
            );
            match p[1] {
                1 => {
                    self.palette[self.color_idx] = hls_to_rgb(c1.min(360), c2.min(100), c3.min(100))
                } // HLS: hue;lum;sat
                2 => {
                    // RGB: percentages
                    let pct = |v: i32| 255 * v.min(100) as u32 / 100;
                    self.palette[self.color_idx] = pct(c1) << 16 | pct(c2) << 8 | pct(c3);
                }
                _ => {}
            }
        }
        // Always refresh the active color: producers draw with a color right
        // after defining it, in the same command.
        self.color = self.palette[self.color_idx];
        self.state = State::Main;
    }

    fn dispatch_main(&mut self, c: u8) {
        match c {
            b'"' => {
                self.state = State::Raster;
                self.nparams = 0;
                self.param = 0;
            }
            b'!' => {
                self.state = State::Repeat;
                self.repeat_count = 0;
            }
            b'#' => {
                self.state = State::Color;
                self.nparams = 0;
                self.param = 0;
            }
            b'$' => self.col = 0, // carriage return: back to the start of the band
            b'-' => {
                // graphical new line: next 6-row band
                self.row += 6;
                self.col = 0;
            }
            b'?'..=b'~' => self.draw_sixel_run(c - 63, 1),
            _ => {} // lenient: ignore anything else rather than aborting
        }
    }

    fn feed_byte(&mut self, c: u8) {
        match self.state {
            State::Main => self.dispatch_main(c),
            State::Raster | State::Color => match c {
                b'0'..=b'9' => self.param = accum_digit(self.param, c),
                b';' => {
                    self.push_param();
                    self.param = 0;
                }
                _ => {
                    if self.state == State::Raster {
                        self.finish_raster();
                    } else {
                        self.finish_color();
                    }
                    self.dispatch_main(c);
                }
            },
            State::Repeat => match c {
                b'0'..=b'9' => {
                    self.repeat_count = accum_digit(self.repeat_count, c).min(MAX_WIDTH as u32)
                }
                b'?'..=b'~' => {
                    self.draw_sixel_run(c - 63, self.repeat_count);
                    self.state = State::Main;
                }
                _ => {
                    self.state = State::Main;
                    self.dispatch_main(c);
                }
            },
        }
    }
}

/// Decodes a sixel DCS body (the bytes between the "q" introducer and ST).
/// Pixels never painted are fully transparent. `None` for an empty or
/// malformed image, or one exceeding `MAX_WIDTH`/`MAX_HEIGHT`.
pub fn decode(data: &[u8]) -> Option<SixelImage> {
    let mut d = Decoder {
        rgba: Vec::new(),
        width: 0,
        height: 0,
        rows_alloc: 0,
        col: 0,
        row: 0,
        palette: Box::new([0; MAX_COLORS]),
        color_idx: 0,
        color: 0,
        repeat_count: 0,
        params: [0; 5],
        nparams: 0,
        param: 0,
        state: State::Main,
        error: false,
    };
    for &c in data {
        if d.error {
            break;
        }
        d.feed_byte(c);
    }

    // Flush a pending raster/color header with no terminating byte.
    if !d.error {
        match d.state {
            State::Raster => d.finish_raster(),
            State::Color => d.finish_color(),
            _ => {}
        }
    }

    if d.error || d.width <= 0 || d.height <= 0 {
        crate::log_warn!("sixel", "empty or malformed image, discarding");
        return None;
    }
    let mut rgba = d.rgba;
    rgba.truncate(d.width as usize * d.height as usize * 4);
    rgba.shrink_to_fit();
    Some(SixelImage {
        rgba,
        width: d.width,
        height: d.height,
    })
}
