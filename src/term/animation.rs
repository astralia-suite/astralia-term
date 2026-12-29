//! Animation frames of a kitty image: storage, composition and timing.
//!
//! A frame is kept as it was transmitted, a rectangle drawn over a base frame or
//! a background color, and rendered when it is shown. Editing or deleting a frame
//! never changes the frames based on it, they are rendered in full first.
use super::graphics::GfxError;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// RGBA, straight alpha. Shared between a frame and the image showing it.
pub type Pixels = Rc<Box<[u8]>>;

const DEFAULT_GAP: u32 = 40; // ms
const MAX_CHAIN: usize = 5; // frames drawn over each other to render one

const NO_SPACE: GfxError = ("ENOSPC", "frames exceed the graphics memory quota");

/// Transmitted frame data, and how to draw it.
pub struct Patch {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub pixels: Box<[u8]>,
    pub replace: bool, // instead of blending
    pub gap: i32,      // 'z=': 0 if not given, negative for a gapless frame
}

struct Frame {
    id: u32,
    gap: u32,  // ms until the next frame; 0: never shown while running
    base: u32, // id of the frame it is drawn over, 0 for `bg`
    bg: u32,   // 0xRRGGBBAA
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    replace: bool,
    pixels: Pixels,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Stopped,
    Loading, // waits for more frames after the last one
    Running,
}

pub struct Animation {
    w: usize,
    h: usize,
    frames: Vec<Frame>, // never empty; the first is the root frame
    last_id: u32,
    current: usize,
    state: State,
    loops: u32,     // done
    max_loops: u32, // 0: no limit
    shown_at: Instant,
}

// Draws the `size` rectangle at `from` in `src` at `to` in `dst`. Both must
// contain it.
#[allow(clippy::too_many_arguments)]
fn draw(
    dst: &mut [u8],
    dst_w: usize,
    to: (usize, usize),
    src: &[u8],
    src_w: usize,
    from: (usize, usize),
    size: (usize, usize),
    replace: bool,
) {
    for y in 0..size.1 {
        let d = &mut dst[((to.1 + y) * dst_w + to.0) * 4..][..size.0 * 4];
        let s = &src[((from.1 + y) * src_w + from.0) * 4..][..size.0 * 4];
        if replace {
            d.copy_from_slice(s);
            continue;
        }
        for (d, s) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
            let (over, under) = (s[3] as u32 * 255, d[3] as u32 * (255 - s[3] as u32));
            let alpha = over + under; // of 255 * 255
            if s[3] == 255 {
                d.copy_from_slice(s);
            } else if s[3] != 0 {
                for i in 0..3 {
                    d[i] = ((s[i] as u32 * over + d[i] as u32 * under + alpha / 2) / alpha) as u8;
                }
                d[3] = ((alpha + 127) / 255) as u8;
            }
        }
    }
}

fn overlap(a: usize, b: usize, len: usize) -> bool {
    a.abs_diff(b) < len
}

impl Animation {
    pub fn new(w: i32, h: i32, root: Pixels) -> Self {
        let (w, h) = (w as usize, h as usize);
        Animation {
            w,
            h,
            frames: vec![Frame {
                id: 1,
                gap: 0,
                base: 0,
                bg: 0,
                x: 0,
                y: 0,
                w,
                h,
                replace: true,
                pixels: root,
            }],
            last_id: 1,
            current: 0,
            state: State::Stopped,
            loops: 0,
            max_loops: 0,
            shown_at: Instant::now(),
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Memory used, with the rendered current frame.
    pub fn bytes(&self) -> usize {
        let used = |f: &Frame| f.pixels.len() + size_of::<Frame>();
        match &self.frames[..] {
            [root] => root.pixels.len(),
            all => self.full_size() + all.iter().map(used).sum::<usize>(),
        }
    }

    fn full_size(&self) -> usize {
        self.w * self.h * 4
    }

    // ---- rendering ----

    /// The current frame.
    pub fn shown(&self) -> Pixels {
        self.render(&self.frames[self.current])
    }

    fn covers_all(&self, f: &Frame) -> bool {
        (f.x, f.y, f.w, f.h) == (0, 0, self.w, self.h)
    }

    // The frame's own pixels are all there is to it.
    fn is_rendered(&self, f: &Frame) -> bool {
        self.covers_all(f) && f.base == 0 && (f.replace || f.bg == 0)
    }

    fn base_of(&self, f: &Frame) -> Option<&Frame> {
        self.frames.iter().find(|b| f.base != 0 && b.id == f.base)
    }

    fn render(&self, f: &Frame) -> Pixels {
        if self.is_rendered(f) {
            return f.pixels.clone();
        }
        let mut canvas = match self.base_of(f) {
            Some(b) => self.render(b),
            None => Rc::new(
                f.bg.to_be_bytes()
                    .repeat(self.w * self.h)
                    .into_boxed_slice(),
            ),
        };
        self.draw_patch(&mut canvas, f);
        canvas
    }

    fn draw_patch(&self, canvas: &mut Pixels, f: &Frame) {
        let (x, y) = (f.x.min(self.w), f.y.min(self.h));
        let size = (f.w.min(self.w - x), f.h.min(self.h - y));
        let canvas = Rc::make_mut(canvas);
        draw(
            canvas,
            self.w,
            (x, y),
            &f.pixels,
            f.w,
            (0, 0),
            size,
            f.replace,
        );
    }

    fn set_rendered(&mut self, i: usize, pixels: Pixels) {
        let (w, h) = (self.w, self.h);
        let f = &mut self.frames[i];
        (f.base, f.bg, f.x, f.y, f.w, f.h) = (0, 0, 0, 0, w, h);
        (f.replace, f.pixels) = (true, pixels);
    }

    // Renders the frames `which` selects in full, unless all frames then use
    // more than `limit` bytes.
    fn render_all(&mut self, which: impl Fn(&Frame) -> bool, limit: usize) -> Result<(), GfxError> {
        let todo: Vec<usize> = (0..self.frames.len())
            .filter(|&i| which(&self.frames[i]) && !self.is_rendered(&self.frames[i]))
            .collect();
        let old: usize = todo.iter().map(|&i| self.frames[i].pixels.len()).sum();
        if self.bytes() + todo.len() * self.full_size() - old > limit {
            return Err(NO_SPACE);
        }
        let rendered: Vec<Pixels> = todo.iter().map(|&i| self.render(&self.frames[i])).collect();
        for (i, pixels) in todo.into_iter().zip(rendered) {
            self.set_rendered(i, pixels);
        }
        Ok(())
    }

    // ---- commands ----
    // Those that return a `bool` return whether the shown pixels changed.
    // Frame numbers start from 1. `limit` is what `bytes()` may grow to.

    /// `a=f`: edits frame `number`, or adds one if that is past the last. `base` is
    /// the number of the frame a new one is drawn over, 0 for the color `bg`.
    pub fn load(
        &mut self,
        number: usize,
        base: usize,
        bg: u32,
        p: Patch,
        limit: usize,
    ) -> Result<bool, GfxError> {
        let mut frame = Frame {
            id: 0,
            gap: match p.gap {
                0 => DEFAULT_GAP,
                gap => gap.max(0) as u32,
            },
            base: 0,
            bg,
            x: p.x,
            y: p.y,
            w: p.w,
            h: p.h,
            replace: p.replace,
            pixels: Rc::new(p.pixels),
        };
        if number <= self.frames.len() {
            let i = number - 1;
            let id = self.frames[i].id;
            self.render_all(|f| f.id == id || f.base == id, limit)?;
            if p.gap != 0 {
                self.frames[i].gap = frame.gap;
            }
            let mut pixels = std::mem::take(&mut self.frames[i].pixels);
            self.draw_patch(&mut pixels, &frame);
            self.frames[i].pixels = pixels;
            return Ok(i == self.current);
        }

        if base != 0 {
            let b = self.frames.get(base - 1);
            let b = b.ok_or(("EINVAL", "no such base frame"))?;
            if !(frame.replace && self.covers_all(&frame)) {
                frame.base = b.id;
            }
            if b.base != 0 && self.is_long_chain(b) {
                frame.pixels = self.render(&frame);
                (frame.base, frame.bg, frame.replace) = (0, 0, true);
                (frame.x, frame.y, frame.w, frame.h) = (0, 0, self.w, self.h);
            }
        }
        self.last_id += 1;
        frame.id = self.last_id;
        self.frames.push(frame);
        if self.bytes() > limit {
            self.frames.pop();
            return Err(NO_SPACE);
        }
        Ok(false)
    }

    // Rendering a frame over `f` would take long.
    fn is_long_chain(&self, f: &Frame) -> bool {
        let chain = || std::iter::successors(Some(f), |f| self.base_of(f));
        let area: usize = chain().map(|f| f.w * f.h).sum();
        chain().count() >= MAX_CHAIN || area >= 2 * self.w * self.h
    }

    /// `d=f`. There must be more than one frame.
    pub fn delete(&mut self, number: usize, limit: usize) -> Result<bool, GfxError> {
        let i = number.clamp(1, self.frames.len()) - 1;
        let id = self.frames[i].id;
        self.render_all(|f| f.base == id, limit + self.frames[i].pixels.len())?;
        self.frames.remove(i);
        let was_shown = i == self.current;
        if i < self.current || self.current == self.frames.len() {
            self.current -= 1;
        }
        Ok(was_shown)
    }

    /// `a=c`: draws the `size` rectangle at `from` in frame `src` at `to` in
    /// frame `dst`. A size of 0 is that of the image.
    pub fn compose(
        &mut self,
        (src, from): (usize, (usize, usize)),
        (dst, to): (usize, (usize, usize)),
        size: (usize, usize),
        replace: bool,
        limit: usize,
    ) -> Result<bool, GfxError> {
        let frame = |n: usize| self.frames.get(n.wrapping_sub(1));
        let s = frame(src).ok_or(("ENOENT", "no such source frame"))?;
        let id = frame(dst)
            .ok_or(("ENOENT", "no such destination frame"))?
            .id;
        let or = |n: usize, all: usize| if n == 0 { all } else { n };
        let size = (or(size.0, self.w), or(size.1, self.h));
        let fits = |at: (usize, usize)| at.0 + size.0 <= self.w && at.1 + size.1 <= self.h;
        if !fits(to) || !fits(from) {
            return Err(("EINVAL", "rectangle out of bounds"));
        }
        if src == dst && overlap(from.0, to.0, size.0) && overlap(from.1, to.1, size.1) {
            return Err(("EINVAL", "overlapping rectangles in the same frame"));
        }
        let over = self.render(s);
        self.render_all(|f| f.id == id || f.base == id, limit)?;
        let under = Rc::make_mut(&mut self.frames[dst - 1].pixels);
        draw(under, self.w, to, &over, self.w, from, size, replace);
        Ok(dst - 1 == self.current)
    }

    /// `a=a`: sets the gap of a frame.
    pub fn set_gap(&mut self, number: usize, gap: i32) {
        if let Some(f) = self.frames.get_mut(number.wrapping_sub(1))
            && gap != 0
        {
            f.gap = gap.max(0) as u32;
        }
    }

    /// `a=a`: shows a frame.
    pub fn show(&mut self, number: usize, now: Instant) -> bool {
        let i = number.wrapping_sub(1);
        if i >= self.frames.len() || i == self.current {
            return false;
        }
        (self.current, self.shown_at) = (i, now);
        true
    }

    /// `a=a`: `state` is the `s=` key and `loops` the `v=` key, 0 if not given.
    pub fn run(&mut self, state: u32, loops: u32, now: Instant) {
        let new = match state {
            1 => State::Stopped,
            2 => State::Loading,
            3 => State::Running,
            _ => self.state,
        };
        if state != 0 {
            if self.state == State::Stopped {
                self.shown_at = now;
            }
            self.loops = 0;
        }
        self.state = new;
        if loops != 0 {
            self.max_loops = loops - 1;
        }
    }

    // ---- timing ----

    // The frame to show next, and whether that starts a new loop.
    fn next(&self) -> Option<(usize, bool)> {
        let ended = self.max_loops != 0 && self.loops >= self.max_loops;
        if self.state == State::Stopped || self.frames.len() < 2 || ended {
            return None;
        }
        let gapped = |i: &usize| self.frames[*i].gap != 0;
        let later = (self.current + 1..self.frames.len()).find(gapped);
        if let Some(i) = later {
            return Some((i, false));
        }
        if self.state == State::Loading {
            return None;
        }
        (0..=self.current).find(gapped).map(|i| (i, true))
    }

    /// When the next frame is due, if there is one.
    pub fn due(&self) -> Option<Instant> {
        let gap = self.frames[self.current].gap;
        self.next()
            .map(|_| self.shown_at + Duration::from_millis(gap as u64))
    }

    /// Goes to the next frame if it is due.
    pub fn advance(&mut self, now: Instant) -> bool {
        let Some(due) = self.due().filter(|&due| due <= now) else {
            return false;
        };
        let Some((i, wraps)) = self.next() else {
            return false;
        };
        if wraps {
            self.loops += 1;
            if self.loops == self.max_loops {
                return false;
            }
        }
        // Counts from when it was due, so that being drawn late doesn't add up
        let gap = Duration::from_millis(self.frames[i].gap as u64);
        self.shown_at = if now - due < gap { due } else { now };
        let changed = i != self.current;
        self.current = i;
        changed
    }
}
