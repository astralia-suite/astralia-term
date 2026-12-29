//! Kitty graphics protocol: APC transport, image store with a decoded-pixel
//! quota (LRU eviction), virtual and non-virtual placements.
//!
//! A placement is either virtual (`a=p,U=1`), the cols x rows grid a
//! Unicode-placeholder run divides an image into; or non-virtual (`a=p`/`a=T`
//! without `U=1`, or a decoded sixel), drawn at its own position on one of the
//! screens. Text never affects a non-virtual placement: only scrolling, resizing,
//! `ESC[2J`, a reset and `a=d` do. `placement_id` is the client's `p=` key
//! (0 = none) and is only unique per image.
//!
//! A relative placement (`P=`) has a parent instead of a position. Its own `row`
//! and `col` are only where it was created; `Store::locate()` finds where it is.
use super::Term;
use super::animation::{Animation, Patch, Pixels};
use super::grid::{Cell, Grid, GridPoint, color};
use super::kitty_placeholder;
use crate::core::base64;
use crate::log_dbg;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

/// Decoded-pixel budget across all stored images.
pub const QUOTA_BYTES: usize = 64 << 20;
const MAX_FILE_BYTES: usize = 96 << 20; // generous slack over the quota
const ZSTD_WINDOW_MAX: u64 = 8 << 20; // the most the protocol allows

pub struct Image {
    pub id: u32,
    pub number: u32, // 'I=' image number, 0 if none
    seq: u64,        // insertion order, so a number resolves to the newest image
    tick: u64,       // last use, for LRU eviction
    pub width: i32,
    pub height: i32,
    /// Bytes per pixel: 4 is RGBA, 1 a palette index (`f=8`, opaque), 2 a
    /// palette index then alpha (`f=16`). Indices resolve at draw time.
    pub bpp: u8,
    pub pixels: Pixels, // width * height * bpp, straight alpha, row-major
    transient: bool,    // 'N=1': evicted first when it has no placement
    anonymous: bool,    // the client doesn't know its id
    anim: Option<Box<Animation>>, // from the first animation command on
    // First and last view row it was drawn on since its pixels last changed. An
    // image that isn't drawn isn't animated either.
    drawn: Option<(i32, i32)>,
}

impl Image {
    fn bytes(&self) -> usize {
        self.anim.as_ref().map_or(self.pixels.len(), |a| a.bytes())
    }
}

// The rows of both ranges and those between them.
fn join(a: Option<(i32, i32)>, b: Option<(i32, i32)>) -> Option<(i32, i32)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        _ => a.or(b),
    }
}

/// A rectangle in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub image_id: u32,
    pub placement_id: u32,
    pub non_virtual: bool,
    alt: bool,    // on the alternate screen
    pub row: i32, // live row of the first row not clipped; negative in the scrollback
    pub col: i32,
    pub cols: i32, // cells covered, clipped rows included
    pub rows: i32,
    pub clip: (i32, i32), // rows cut off at the top and bottom by scrolling within margins
    pub src: Rect,        // in-bounds part of the image to show
    pub dest: Rect,       // where to draw it, from the top left of the unclipped cells
    pub sampling: u8,     // 'k' key: 0 linear, 1 linear within `src`, 2 nearest
    pub z: i32, // stacking order: < 0 under text, < Z_UNDER_BG under non-default backgrounds
    moved_left: i32, // columns, to keep it in view on a narrower screen
    placed: Placed,
    uid: u64,           // creation order; kept when the client replaces the placement
    parent: u64,        // uid of the parent, 0 if none
    offset: (i32, i32), // 'H=' and 'V=': columns and rows from the parent
}

// The size keys of a placement and the cell size they were given for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placed {
    cols: i32, // 'c=' and 'r=', 0 if not given
    rows: i32,
    x: i32, // 'X=' and 'Y='
    y: i32,
    cell: (i32, i32),
}

// No real placement is larger, and the pixel sizes below can't overflow.
const MAX_CELLS: i32 = 10_000;

// Longest chain of parents a relative placement can have.
const MAX_PARENTS: usize = 8;

/// The top left cell of the placeholders showing each virtual placement, by uid.
pub type Origins = HashMap<u64, (i32, i32)>;

impl Placement {
    /// Displayed on the normal (`false`) or the alternate screen (`true`).
    pub fn is_on(&self, alt: bool) -> bool {
        self.non_virtual && self.alt == alt
    }

    // On that screen with a position of its own, which scrolling and resizing change.
    fn is_root_on(&self, alt: bool) -> bool {
        self.is_on(alt) && self.parent == 0
    }

    /// Live row below the last row not clipped.
    pub fn bottom(&self) -> i32 {
        self.row + self.rows - self.clip.0 - self.clip.1
    }

    fn covers_col(&self, col: i32) -> bool {
        (self.col..self.col + self.cols).contains(&col)
    }

    fn covers_row(&self, row: i32) -> bool {
        (self.row..self.bottom()).contains(&row)
    }

    // Cuts off what is outside rows [top, bottom].
    fn clip_to(&mut self, top: i32, bottom: i32) {
        let above = (top - self.row).max(0);
        self.clip.0 += above;
        self.row += above;
        self.clip.1 += (self.bottom() - bottom - 1).max(0);
    }

    // Sets the size for the given cell size. Always from the size keys and the
    // original cell size, so that rounding errors don't add up.
    fn fit(&mut self, (cw, ch): (i32, i32)) {
        let (cw, ch) = (cw as u64, ch as u64);
        let k = self.placed;
        let (pw, ph) = (k.cell.0 as u64, k.cell.1 as u64);
        let (sw, sh) = (self.src.w as u64, self.src.h as u64);
        let (c, r) = (k.cols as u64, k.rows as u64);
        let x = (k.x as u64 * cw / pw).min(cw - 1);
        let y = (k.y as u64 * ch / ph).min(ch - 1);
        // The offsets take from the cells asked for, they don't add to them
        let (w, h) = ((c * cw).saturating_sub(x), (r * ch).saturating_sub(y));
        let (w, h) = match (c, r) {
            (0, 0) => {
                let (num, den) = if cw * ph <= ch * pw {
                    (cw, pw)
                } else {
                    (ch, ph)
                };
                (sw * num / den, sh * num / den)
            }
            (0, _) => ((h * sw).div_ceil(sh), h),
            (_, 0) => (w, (w * sh).div_ceil(sw)),
            _ => (w, h),
        };
        let max = MAX_CELLS as u64;
        let (w, h) = (w.clamp(1, max * cw - x), h.clamp(1, max * ch - y));
        self.cols = (x + w).div_ceil(cw) as i32;
        self.rows = (y + h).div_ceil(ch) as i32;
        self.dest = Rect {
            x: x as i32,
            y: y as i32,
            w: w as i32,
            h: h as i32,
        };
    }

    /// Where a virtual placement shows `img` in its cells: centered, as large
    /// as fits.
    pub fn letterbox(&self, img: &Image, cw: i32, ch: i32) -> Rect {
        let (bw, bh) = (self.cols as i64 * cw as i64, self.rows as i64 * ch as i64);
        let (iw, ih) = (img.width as i64, img.height as i64);
        let (w, h) = if iw * bh > ih * bw {
            (bw, (bw * ih / iw).max(1))
        } else {
            ((bh * iw / ih).max(1), bh)
        };
        Rect {
            x: ((bw - w) / 2) as i32,
            y: ((bh - h) / 2) as i32,
            w: w as i32,
            h: h as i32,
        }
    }
}

/// Placements with `z` below this are drawn under non-default cell backgrounds.
pub const Z_UNDER_BG: i32 = i32::MIN / 2;

// Parsed control data for one APC command (first chunk, or a single-shot
// transmission). Continuation chunks only ever change more/quiet. Named after
// the keys' meaning for images; the animation actions reuse them for their own.
#[derive(Clone, Debug)]
struct Cmd {
    action: u8,   // b't', b'T', b'q', b'd', b'p', b'f', b'a', b'c', or 0 (not given: transmit)
    medium: u8,   // b'd' direct, b'f' file, b'F' verified file, b't' temp file, b's' shared memory
    compress: u8, // b'z' zlib, b's' Zstandard, b'p' Zstandard with the planar filter, or 0
    del: u8,      // 'd' key's value, for action == 'd'
    report: u8,   // 'e' key: the action a feature query asks about, or 0
    format: u32,  // 8, 16, 24, 32 or 100
    hints: u32,   // 'N' usage hints bitmask: 1 = transient
    z: i32,
    width: u32,
    height: u32,
    id: u32,
    number: u32, // 'I' key: image number, 0 if none
    have_number: bool,
    quiet: u32,
    more: u32,
    data_size: usize, // 'S=', 'O=': slice of a file / shm object
    data_offset: usize,
    virtual_placement: bool, // 'U=1'
    cols: u32,
    rows: u32,
    placement_id: u32,
    x: u32, // 'x=' 'y=' 'w=' 'h=': source rectangle; cell x/y for d=p/x/y
    y: u32,
    w: u32,
    h: u32,
    cell_x: u32, // 'X=' 'Y=': pixel offset within the first cell
    cell_y: u32,
    sampling: u32,  // 'k='
    no_move: bool,  // 'C=1'
    parent_id: u32, // 'P=' 'Q=': image and placement id of the parent
    parent_placement_id: u32,
    offset: (i32, i32), // 'H=' 'V='
}

impl Default for Cmd {
    fn default() -> Self {
        Cmd {
            action: 0,
            medium: b'd',
            compress: 0,
            del: 0,
            report: 0,
            format: 32,
            hints: 0,
            z: 0,
            width: 0,
            height: 0,
            id: 0,
            number: 0,
            have_number: false,
            quiet: 0,
            more: 0,
            data_size: 0,
            data_offset: 0,
            virtual_placement: false,
            cols: 0,
            rows: 0,
            placement_id: 0,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            cell_x: 0,
            cell_y: 0,
            sampling: 0,
            no_move: false,
            parent_id: 0,
            parent_placement_id: 0,
            offset: (0, 0),
        }
    }
}

impl Cmd {
    fn src(&self) -> Rect {
        Rect {
            x: self.x as i32,
            y: self.y as i32,
            w: self.w as i32,
            h: self.h as i32,
        }
    }
}

struct Chunk {
    cmd: Cmd,
    b64: Vec<u8>,
    too_large: bool, // its data was dropped, the last chunk gets the error
}

pub struct Store {
    images: HashMap<u32, Image>,
    total_bytes: usize,
    tick: u64,
    // ponytail: linear scans, every scroll included; sort by row if placement counts grow large
    placements: Vec<Placement>,
    /// What is displayed changed; the consumer clears it.
    pub dirty: bool,
    /// View rows showing images whose pixels changed; the consumer clears it.
    pub stale_rows: Option<(i32, i32)>,
    chunk: Option<Chunk>, // in-progress chunked (m=1) transmission
    // Internally-allocated image ids (sixel, anonymous), walking down from u32::MAX
    next_internal_id: u32,
    next_seq: u64,
    last_uid: u64,
    last_image_id: u32, // most recently stored image, for a=p without i=/I=
}

impl Default for Store {
    fn default() -> Self {
        Store {
            images: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            placements: Vec::new(),
            dirty: false,
            stale_rows: None,
            chunk: None,
            next_internal_id: u32::MAX,
            next_seq: 0,
            last_uid: 0,
            last_image_id: 0,
        }
    }
}

// Resolves src against an image: clamps the origin into the image and
// defaults a missing width/height to the rest of the image.
fn normalize_src(img: &Image, mut r: Rect) -> Rect {
    r.x = r.x.clamp(0, img.width - 1);
    r.y = r.y.clamp(0, img.height - 1);
    if r.w <= 0 || r.w > img.width - r.x {
        r.w = img.width - r.x;
    }
    if r.h <= 0 || r.h > img.height - r.y {
        r.h = img.height - r.y;
    }
    r
}

impl Store {
    /// Frees every stored image.
    pub fn clear(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.total_bytes = 0;
        self.dirty = true;
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn placements(&self) -> &[Placement] {
        &self.placements
    }

    /// The image, to be drawn on a view row. Marks it most recently used.
    pub fn draw(&mut self, id: u32, row: i32) -> Option<&Image> {
        self.tick += 1;
        let tick = self.tick;
        let img = self.images.get_mut(&id)?;
        img.tick = tick;
        img.drawn = join(img.drawn, Some((row, row)));
        Some(img)
    }

    /// To be called before everything is drawn again.
    pub fn redraw_all(&mut self) {
        self.dirty = false;
        self.stale_rows = None;
        for img in self.images.values_mut() {
            img.drawn = None;
        }
    }

    /// Moves animations on, and returns when to do so again. An animation whose
    /// new frame has yet to be drawn doesn't count.
    pub fn animate(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        for img in self.images.values_mut().filter(|i| i.drawn.is_some()) {
            let Some(anim) = &mut img.anim else { continue };
            if anim.advance(now) {
                img.pixels = anim.shown();
                self.stale_rows = join(self.stale_rows, img.drawn.take());
            } else if let Some(due) = anim.due() {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
        }
        next
    }

    // Runs a command on the frames of an image, which returns whether the
    // displayed pixels changed.
    fn update_frames(
        &mut self,
        id: u32,
        f: impl FnOnce(&mut Animation) -> Result<bool, GfxError>,
    ) -> Result<(), GfxError> {
        let Some(img) = self.images.get_mut(&id) else {
            return Ok(());
        };
        let before = img.bytes();
        let root = &img.pixels;
        let anim = img
            .anim
            .get_or_insert_with(|| Box::new(Animation::new(img.width, img.height, root.clone())));
        let changed = f(anim);
        if changed == Ok(true) {
            img.pixels = anim.shown();
            self.stale_rows = join(self.stale_rows, img.drawn.take());
        }
        self.tick += 1;
        img.tick = self.tick;
        self.total_bytes = self.total_bytes - before + img.bytes();
        self.evict_to_quota(id);
        changed.map(drop)
    }

    fn frame_count(&self, id: u32) -> usize {
        let anim = self.images.get(&id).and_then(|i| i.anim.as_ref());
        anim.map_or(1, |a| a.frame_count())
    }

    pub fn find(&self, id: u32) -> Option<&Image> {
        self.images.get(&id)
    }

    /// The virtual placement `(image_id, placement_id)`.
    pub fn placement_get(&self, image_id: u32, placement_id: u32) -> Option<&Placement> {
        self.placements
            .iter()
            .find(|p| !p.non_virtual && p.image_id == image_id && p.placement_id == placement_id)
    }

    /// Any virtual placement of `image_id`, for placeholder cells with no placement id.
    pub fn placement_get_any(&self, image_id: u32) -> Option<&Placement> {
        self.placements
            .iter()
            .find(|p| !p.non_virtual && p.image_id == image_id)
    }

    fn remove(&mut self, id: u32) {
        if let Some(img) = self.images.remove(&id) {
            self.total_bytes -= img.bytes();
            self.placements.retain(|p| p.image_id != id);
            self.drop_orphans();
            self.dirty = true;
        }
    }

    // Evicts images until the quota fits, never `keep`: transient (N=1)
    // images with no placement first, then least recently used.
    fn evict_to_quota(&mut self, keep: u32) {
        while self.total_bytes > QUOTA_BYTES {
            let victim = self
                .images
                .values()
                .filter(|i| i.id != keep)
                .min_by_key(|i| (!(i.transient && !self.image_has_placements(i.id)), i.tick))
                .map(|i| i.id);
            let Some(victim) = victim else { break };
            self.remove(victim);
        }
    }

    fn insert(&mut self, mut img: Image) {
        self.remove(img.id);
        img.seq = self.next_seq;
        self.next_seq += 1;
        self.tick += 1;
        img.tick = self.tick;
        let id = img.id;
        self.last_image_id = id;
        self.total_bytes += img.bytes();
        self.images.insert(id, img);
        self.evict_to_quota(id);
    }

    // A fresh image id no stored image uses: for sixel and for kitty images
    // the client did not name (anonymous, or addressed by image number).
    fn alloc_internal_id(&mut self) -> u32 {
        loop {
            let id = self.next_internal_id;
            self.next_internal_id = if id != 0 { id - 1 } else { u32::MAX };
            if id != 0 && !self.images.contains_key(&id) {
                return id;
            }
        }
    }

    /// Registers an internally-decoded image (sixel) under a fresh id.
    pub fn store_insert(&mut self, rgba: Vec<u8>, width: i32, height: i32) -> u32 {
        let id = self.alloc_internal_id();
        self.insert(Image {
            id,
            number: 0,
            seq: 0,
            tick: 0,
            width,
            height,
            bpp: 4,
            pixels: Rc::new(rgba.into_boxed_slice()),
            transient: false,
            anonymous: true,
            anim: None,
            drawn: None,
        });
        id
    }

    // The placement a new one replaces: the one with the same ids. Those without
    // a `p=` key never replace each other, except virtual ones.
    fn replaced_by(&self, new: &Placement) -> Option<usize> {
        self.placements.iter().position(|p| {
            (p.image_id, p.placement_id) == (new.image_id, new.placement_id)
                && (new.placement_id != 0 || !(p.non_virtual || new.non_virtual))
        })
    }

    // Adds a placement, or replaces one, which keeps its children.
    fn place(&mut self, mut new: Placement) {
        if let Some(i) = self.replaced_by(&new) {
            new.uid = self.placements[i].uid;
            self.placements[i] = new;
        } else {
            self.last_uid += 1;
            new.uid = self.last_uid;
            self.placements.push(new);
        }
        self.dirty = true;
    }

    // ---- relative placements ----

    fn by_uid(&self, uid: u64) -> Option<&Placement> {
        self.placements.iter().find(|p| uid != 0 && p.uid == uid)
    }

    // The placement `uid`, its parent, and so on. Ends, as `find_parent()`
    // refuses cycles.
    fn chain(&self, uid: u64) -> impl Iterator<Item = &Placement> {
        std::iter::successors(self.by_uid(uid), |p| self.by_uid(p.parent))
    }

    // The uid of the parent a command names for the placement `new`.
    fn find_parent(&self, new: &Placement, c: &Cmd) -> Result<u64, GfxError> {
        let pid = c.parent_placement_id;
        // The oldest one if there is no 'Q=' key
        let parent = self
            .placements
            .iter()
            .find(|p| p.image_id == c.parent_id && (pid == 0 || p.placement_id == pid))
            .ok_or(("ENOPARENT", "no such parent placement"))?
            .uid;
        let mut below = 0; // levels of children that come along
        if let Some(i) = self.replaced_by(new) {
            let uid = self.placements[i].uid;
            if parent == uid {
                return Err(("EINVAL", "a placement cannot be its own parent"));
            }
            if self.chain(parent).any(|p| p.uid == uid) {
                return Err(("ECYCLE", "the parent is relative to this placement"));
            }
            let depth = |p: &Placement| self.chain(p.uid).position(|a| a.uid == uid);
            below = self.placements.iter().filter_map(depth).max().unwrap_or(0);
        }
        if self.chain(parent).count() + below > MAX_PARENTS {
            return Err(("ETOODEEP", "too many levels of parents"));
        }
        Ok(parent)
    }

    // Drops placements whose parent is gone, and images that thereby lose
    // their last one.
    fn drop_orphans(&mut self) {
        while self.placements.iter().any(|p| p.parent != 0) {
            let uids: HashSet<u64> = self.placements.iter().map(|p| p.uid).collect();
            let gone: Vec<_> = self
                .placements
                .extract_if(.., |p| p.parent != 0 && !uids.contains(&p.parent))
                .collect();
            if gone.is_empty() {
                break;
            }
            for p in gone {
                if !self.image_has_placements(p.image_id) {
                    self.remove(p.image_id);
                }
            }
        }
    }

    /// `p` with the position it is displayed at, following its parents. `None`
    /// if that depends on placeholders and there are none.
    pub fn locate(&self, p: &Placement, origins: &Origins) -> Option<Placement> {
        let mut at = *p;
        if p.parent == 0 {
            return Some(at);
        }
        let (mut col, mut row) = p.offset;
        for a in self.chain(p.parent) {
            if a.parent != 0 {
                (col, row) = (col + a.offset.0, row + a.offset.1);
                continue;
            }
            let (root_row, root_col) = if a.non_virtual {
                at.alt = a.alt;
                (a.row - a.clip.0, a.col)
            } else {
                *origins.get(&a.uid)?
            };
            (at.row, at.col) = (root_row + row, root_col + col);
        }
        Some(at)
    }

    /// The virtual placement a placeholder cell shows a part of. `msb` is the
    /// highest byte of the image id.
    pub fn placeholder_placement(&self, c: &Cell, msb: i32) -> Option<&Placement> {
        let image_id = color::value(c.fg) | ((msb as u32 & 0xff) << 24);
        self.placement_get(image_id, color::value(c.ul))
            .or_else(|| self.placement_get_any(image_id))
    }

    // Drops the placements `keep` returns false for, and images that thereby
    // lose their last one if `free_images`, or if no command can place them again.
    fn retain(&mut self, free_images: bool, keep: impl Fn(&mut Placement) -> bool) {
        let mut dropped = Vec::new();
        self.placements.retain_mut(|p| {
            let keep = keep(p);
            if !keep {
                dropped.push(p.image_id);
            }
            keep
        });
        if dropped.is_empty() {
            return;
        }
        self.dirty = true;
        self.drop_orphans();
        for id in dropped {
            let anonymous = self.images.get(&id).is_some_and(|i| i.anonymous);
            if (free_images || anonymous) && !self.image_has_placements(id) {
                self.remove(id);
            }
        }
    }

    // Deletes the placements `hit` returns true for, given where they are displayed.
    fn delete(&mut self, free_images: bool, origins: &Origins, hit: impl Fn(&Placement) -> bool) {
        let hits: HashSet<u64> = self
            .placements
            .iter()
            // Not displayed: goes by where it was created, as in kitty
            .filter(|p| hit(&self.locate(p, origins).unwrap_or(**p)))
            .map(|p| p.uid)
            .collect();
        self.retain(free_images, |p| !hits.contains(&p.uid));
    }

    /// Moves the placements of a screen by `n` rows, down if positive. With
    /// `margins`, only those entirely between them move, and are clipped to
    /// them. `oldest` is the first live row the screen still has.
    pub(super) fn scroll(&mut self, alt: bool, margins: Option<(i32, i32)>, n: i32, oldest: i32) {
        let moves = |p: &Placement| {
            p.is_root_on(alt)
                && match margins {
                    Some((top, bottom)) => p.row >= top && p.bottom() <= bottom + 1,
                    None => n < 0 || p.bottom() > 0, // scrolling down leaves the history alone
                }
        };
        self.dirty |= self.placements.iter().any(moves);
        self.retain(false, |p| {
            if !moves(p) {
                return true;
            }
            p.row += n;
            if let Some((top, bottom)) = margins {
                p.clip_to(top, bottom);
                return p.row < p.bottom();
            }
            p.bottom() > oldest
        });
    }

    pub(super) fn rescale(&mut self, cell: (i32, i32)) {
        for p in self.placements.iter_mut().filter(|p| p.non_virtual) {
            p.fit(cell);
            self.dirty = true;
        }
    }

    /// The top left cells of a screen's placements, for `Grid::resize()`.
    pub(super) fn positions(&self, alt: bool) -> Vec<GridPoint> {
        self.placements
            .iter()
            .filter(|p| p.is_root_on(alt))
            .map(|p| GridPoint {
                row: p.row,
                col: p.col + p.moved_left,
            })
            .collect()
    }

    /// Takes over the result of `positions()` after `grid` was resized. An
    /// image that fit the old width and has no text next to it is moved left as
    /// far as needed to still fit, until the screen is wide enough again.
    pub(super) fn set_positions(
        &mut self,
        alt: bool,
        points: &[GridPoint],
        old_cols: i32,
        grid: &Grid,
    ) {
        let on_screen = self.placements.iter_mut().filter(|p| p.is_root_on(alt));
        for (p, pt) in on_screen.zip(points) {
            let was_moved = p.moved_left > 0;
            let was_whole = was_moved || p.col + p.cols <= old_cols;
            (p.row, p.col, p.moved_left) = (pt.row, pt.col, 0);
            let excess = p.col + p.cols - grid.cols;
            // The alternate screen is cut off instead of wrapped, so nothing moves
            if !alt && excess > 0 && was_whole && (was_moved || grid.is_blank(p.row..p.bottom())) {
                p.moved_left = excess.min(p.col);
                p.col -= p.moved_left;
            }
            self.dirty = true;
        }
        if !alt {
            self.retain(false, |p| {
                !p.is_root_on(false) || p.bottom() > -grid.scrollback_used
            });
        }
    }

    fn image_has_placements(&self, image_id: u32) -> bool {
        self.placements.iter().any(|p| p.image_id == image_id)
    }

    // The newest stored image with the given number.
    fn find_image_by_number(&self, number: u32) -> Option<u32> {
        self.images
            .values()
            .filter(|i| i.number == number)
            .max_by_key(|i| i.seq)
            .map(|i| i.id)
    }

    // The image a command addresses: by id, else by number, else (anonymous
    // a=p) the one stored last.
    fn resolve_image(&self, c: &Cmd) -> Option<u32> {
        if c.id != 0 {
            return self.images.contains_key(&c.id).then_some(c.id);
        }
        if c.have_number {
            return self.find_image_by_number(c.number);
        }
        (self.last_image_id != 0 && self.images.contains_key(&self.last_image_id))
            .then_some(self.last_image_id)
    }
}

// ---- control data parsing ----

fn parse_uint(s: &[u8]) -> u32 {
    s.iter()
        .take_while(|c| c.is_ascii_digit())
        .fold(0u32, |v, &d| {
            v.wrapping_mul(10).wrapping_add((d - b'0') as u32)
        })
}

fn parse_int(s: &[u8]) -> i32 {
    match s.strip_prefix(b"-") {
        Some(rest) => (parse_uint(rest) as i32).wrapping_neg(),
        None => parse_uint(s) as i32,
    }
}

// Parses "k=v,k=v,..." (no trailing ';'); continuation chunks only ever set
// m and q, but parsing the rest is harmless since callers ignore it there.
fn parse_control(data: &[u8], c: &mut Cmd) {
    let mut i = 0;
    while i + 1 < data.len() && data[i + 1] == b'=' {
        let key = data[i];
        let vstart = i + 2;
        let vend = data[vstart.min(data.len())..]
            .iter()
            .position(|&b| b == b',')
            .map_or(data.len(), |p| vstart + p);
        let val = &data[vstart.min(vend)..vend];
        let first = val.first().copied();
        let n = parse_uint(val);
        match key {
            b'a' => c.action = first.unwrap_or(c.action),
            b't' => c.medium = first.unwrap_or(c.medium),
            b'o' => c.compress = first.unwrap_or(c.compress),
            b'd' => c.del = first.unwrap_or(c.del),
            b'e' => c.report = first.unwrap_or(c.report),
            b'f' => c.format = n,
            b's' => c.width = n,
            b'v' => c.height = n,
            b'i' => c.id = n,
            b'I' => {
                c.number = n;
                c.have_number = n != 0;
            }
            b'S' => c.data_size = n as usize,
            b'O' => c.data_offset = n as usize,
            b'x' => c.x = n,
            b'y' => c.y = n,
            b'w' => c.w = n,
            b'h' => c.h = n,
            b'X' => c.cell_x = n,
            b'Y' => c.cell_y = n,
            b'k' => c.sampling = if n <= 2 { n } else { 0 },
            b'C' => c.no_move = n == 1,
            b'q' => c.quiet = n,
            b'm' => c.more = n,
            b'U' => c.virtual_placement = n == 1,
            b'c' => c.cols = n,
            b'r' => c.rows = n,
            b'p' => c.placement_id = n,
            b'N' => c.hints = n,
            b'z' => c.z = parse_int(val),
            b'P' => c.parent_id = n,
            b'Q' => c.parent_placement_id = n,
            b'H' => c.offset.0 = parse_int(val).clamp(-MAX_CELLS, MAX_CELLS),
            b'V' => c.offset.1 = parse_int(val).clamp(-MAX_CELLS, MAX_CELLS),
            _ => {}
        }
        i = if vend < data.len() { vend + 1 } else { vend };
    }
}

// ---- payload decoding ----

// The path comes from the program writing to the terminal: e.g. /dev/zero or
// /proc/self/mem must never be read on its behalf.
fn is_special_path(path: &Path) -> bool {
    path.starts_with("/proc")
        || path.starts_with("/sys")
        || (path.starts_with("/dev") && !path.starts_with("/dev/shm"))
}

// The path an open file really has, whatever happened to the one it was opened by.
fn path_of(f: &File) -> Option<PathBuf> {
    fs::read_link(fd_path(f)).ok()
}

fn fd_path(f: &File) -> PathBuf {
    format!("/proc/self/fd/{}", f.as_raw_fd()).into()
}

// Opens without following a final symlink or blocking on a FIFO.
fn open_nofollow(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()
}

fn read_regular(f: &File) -> Option<Vec<u8>> {
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    f.take(MAX_FILE_BYTES as u64).read_to_end(&mut buf).ok()?;
    (buf.len() < MAX_FILE_BYTES).then_some(buf)
}

// Reads a regular file the client named (t=f), if `check` accepts its metadata
// both before it is opened and after.
fn read_file(path: &Path, check: impl Fn(&fs::Metadata) -> bool) -> Option<Vec<u8>> {
    if is_special_path(path) {
        return None;
    }
    let ok = |m: fs::Metadata| m.is_file() && check(&m);
    let real = fs::canonicalize(path).ok()?;
    if is_special_path(&real) || !ok(fs::metadata(&real).ok()?) {
        return None;
    }
    let f = open_nofollow(&real)?;
    if is_special_path(&path_of(&f)?) || !ok(f.metadata().ok()?) {
        return None;
    }
    read_regular(&f)
}

// Reads a file whose metadata the client has to know (t=F). The payload is
// "size:mtime:ctime:inode:path", with the times in ns.
fn read_verified_file(payload: &[u8]) -> Option<Vec<u8>> {
    let path = payload.splitn(5, |&b| b == b':').nth(4)?;
    let given = &payload[..payload.len() - path.len()];
    let ns = |s: i64, ns: i64| s.checked_mul(1_000_000_000)?.checked_add(ns);
    read_file(Path::new(OsStr::from_bytes(path)), |m| {
        let times = (ns(m.mtime(), m.mtime_nsec()), ns(m.ctime(), m.ctime_nsec()));
        let (Some(mtime), Some(ctime)) = times else {
            return false;
        };
        // Compared as text, since only the canonical form is valid. 0 means
        // that the file system doesn't have the value.
        let real = format!("{}:{mtime}:{ctime}:{}:", m.len(), m.ino());
        ctime != 0 && m.ino() != 0 && real.as_bytes() == given
    })
}

// Copies the object behind a POSIX shared memory name, then unlinks it: the
// client hands ownership of the object to the terminal (t=s). Names follow
// glibc's shm_open(): leading slashes dropped, no other '/', not "." or "..".
fn read_shm(name: &[u8]) -> Option<Vec<u8>> {
    let name = &name[name.iter().position(|&c| c != b'/').unwrap_or(name.len())..];
    if name.is_empty() || name.contains(&b'/') || name == b"." || name == b".." || name.len() > 255
    {
        return None;
    }
    let path = Path::new("/dev/shm").join(OsStr::from_bytes(name));
    let f = open_nofollow(&path)?;
    let data = read_regular(&f).filter(|d| !d.is_empty());
    let _ = fs::remove_file(path);
    data
}

// Whether a resolved path names a file made for t=t: in a temp directory and
// carrying the protocol's marker.
fn is_temp_image_path(path: &Path) -> bool {
    let marker = b"tty-graphics-protocol";
    let marked = path.as_os_str().as_bytes();
    let tmpdir = std::env::var_os("TMPDIR").map(PathBuf::from);
    marked.windows(marker.len()).any(|w| w == marker)
        && ["/tmp".into(), "/dev/shm".into()]
            .into_iter()
            .chain(tmpdir.filter(|t| t.is_absolute()))
            .filter_map(|d| fs::canonicalize(d).ok())
            .any(|d| path.starts_with(d))
}

// Reads and deletes a temporary file (t=t). Both go through a descriptor of
// its directory that has been checked, so changing the path meanwhile can't
// redirect them.
fn read_temp_file(path: &Path) -> Option<Vec<u8>> {
    let real = fs::canonicalize(path).ok()?;
    if !is_temp_image_path(&real) {
        return None;
    }
    let name = real.file_name()?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(real.parent()?)
        .ok()?;
    if !is_temp_image_path(&path_of(&dir)?.join(name)) {
        return None;
    }
    let entry = fd_path(&dir).join(name);
    let f = open_nofollow(&entry)?;
    let data = read_regular(&f);
    let id = |m: fs::Metadata| (m.dev(), m.ino());
    let opened = f.metadata().ok().filter(|m| m.is_file()).map(id);
    if opened.is_some() && opened == fs::symlink_metadata(&entry).ok().map(id) {
        let _ = fs::remove_file(&entry);
    }
    data
}

// Keeps only the [offset, offset + size) slice (size 0: to the end).
fn slice_data(mut buf: Vec<u8>, offset: usize, size: usize) -> Option<Vec<u8>> {
    let avail = buf.len().checked_sub(offset)?;
    if size > avail {
        return None;
    }
    let take = if size != 0 { size } else { avail };
    buf.drain(..offset);
    buf.truncate(take);
    Some(buf)
}

pub(super) type GfxError = (&'static str, &'static str); // code, message

enum DecodeErr {
    Msg(&'static str, &'static str), // code, message
    TooLarge,                        // decoded pixels exceed the quota
}

fn decode_png(data: &[u8]) -> Result<(Vec<u8>, i32, i32), DecodeErr> {
    let bad = DecodeErr::Msg("EBADF", "invalid PNG data");
    let mut dec = png::Decoder::new_with_limits(
        data,
        png::Limits {
            bytes: MAX_FILE_BYTES,
        },
    );
    dec.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = dec
        .read_info()
        .map_err(|_| DecodeErr::Msg("EBADF", "invalid PNG data"))?;
    let (w, h) = reader.info().size();
    // Checked before decoding: the pixels would be rejected anyway
    if (w as usize).saturating_mul(h as usize).saturating_mul(4) > QUOTA_BYTES {
        return Err(DecodeErr::TooLarge);
    }
    let mut buf = vec![0; reader.output_buffer_size()];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|_| DecodeErr::Msg("EBADF", "invalid PNG data"))?;
    buf.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::GrayscaleAlpha => buf
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Rgb => buf
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 0xff])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 0xff]).collect(),
        png::ColorType::Indexed => return Err(bad),
    };
    Ok((rgba, w as i32, h as i32))
}

// Decompresses Zstandard data that has to be exactly `size` bytes long.
fn inflate_zstd(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut dec = ruzstd::decoding::FrameDecoder::new();
    dec.set_max_window_size(ZSTD_WINDOW_MAX);
    let mut out = vec![0; size];
    if dec.decode_all(data, &mut out).ok()? != size {
        return None;
    }
    // Only that of the last frame, but clients send a single one
    let sum = dec.get_checksum_from_data();
    (sum.is_none() || sum == dec.get_calculated_checksum()).then_some(out)
}

// Reverses the filter of o=p: the rows of one channel after the other, each byte
// less the one above it, and red and blue less green.
fn planar_unfilter(mut planes: Vec<u8>, width: usize, channels: usize) -> Vec<u8> {
    let size = planes.len() / channels;
    for plane in planes.chunks_exact_mut(size) {
        for i in width..size {
            plane[i] = plane[i].wrapping_add(plane[i - width]);
        }
    }
    let mut out = vec![0; planes.len()];
    for (i, px) in out.chunks_exact_mut(channels).enumerate() {
        let green = planes[size + i];
        for (c, v) in px.iter_mut().enumerate() {
            let less = if c == 0 || c == 2 { green } else { 0 };
            *v = planes[c * size + i].wrapping_add(less);
        }
    }
    out
}

// Decodes the payload (already de-base64'd and, for t=f, read from disk) per
// the command's format/compression into a fresh buffer: RGBA, or the raw
// palette indices of f=8/f=16. Returns the pixels, size and bytes per pixel.
fn decode_pixels(c: &Cmd, enc: &[u8]) -> Result<(Vec<u8>, i32, i32, u8), DecodeErr> {
    if !matches!(c.compress, 0 | b'z' | b's' | b'p') {
        return Err(DecodeErr::Msg("EINVAL", "unknown compression"));
    }
    if c.format == 100 {
        if matches!(c.compress, b's' | b'p') {
            return Err(DecodeErr::Msg("EINVAL", "PNG data with Zstandard"));
        }
        let inflated;
        let enc = if c.compress == b'z' {
            inflated = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(enc, MAX_FILE_BYTES)
                .map_err(|_| DecodeErr::Msg("EINVAL", "zlib inflate failed"))?;
            &inflated[..]
        } else {
            enc
        };
        return decode_png(enc).map(|(p, w, h)| (p, w, h, 4));
    }

    let channels = match c.format {
        8 => 1,
        16 => 2,
        24 => 3,
        32 => 4,
        _ => return Err(DecodeErr::Msg("EINVAL", "unsupported format")),
    };
    if c.width == 0 || c.height == 0 || c.width > i32::MAX as u32 || c.height > i32::MAX as u32 {
        return Err(DecodeErr::Msg("EINVAL", "missing width/height"));
    }
    let bpp = if channels == 3 { 4 } else { channels }; // RGB widens to RGBA
    let pixels = (c.width as usize).saturating_mul(c.height as usize);
    let expected = pixels.saturating_mul(channels);

    let inflated;
    let raw = if c.compress != 0 {
        if c.compress == b'p' && channels < 3 {
            return Err(DecodeErr::Msg("EINVAL", "indexed colors with o=p"));
        }
        if pixels.saturating_mul(bpp) > QUOTA_BYTES {
            return Err(DecodeErr::TooLarge);
        }
        let data = if c.compress == b'z' {
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(enc, expected)
                .ok()
                .filter(|v| v.len() == expected)
        } else {
            inflate_zstd(enc, expected)
        };
        let data = data.ok_or(DecodeErr::Msg(
            "EINVAL",
            "decompression failed or size mismatch",
        ))?;
        inflated = if c.compress == b'p' {
            planar_unfilter(data, c.width as usize, channels)
        } else {
            data
        };
        &inflated[..]
    } else {
        if if c.medium == b'd' {
            enc.len() != expected
        } else {
            enc.len() < expected
        } {
            return Err(DecodeErr::Msg("EINVAL", "pixel data size mismatch"));
        }
        if pixels.saturating_mul(bpp) > QUOTA_BYTES {
            return Err(DecodeErr::TooLarge);
        }
        &enc[..expected]
    };

    let px = if channels == 3 {
        raw.chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 0xff])
            .collect()
    } else {
        raw.to_vec()
    };
    Ok((px, c.width as i32, c.height as i32, bpp as u8))
}

// ---- feature queries ----

fn feature_char(r: &mut String, key: char, value: u8) {
    r.push_str(&format!(",{key}={}", value as char));
}

fn feature_uint(r: &mut String, key: char, value: u32) {
    if value != 0 {
        r.push_str(&format!(",{key}={value}"));
    }
}

fn feature_int(r: &mut String, key: char, value: i32) {
    if value != 0 {
        r.push_str(&format!(",{key}={value}"));
    }
}

impl Term {
    // ---- replies ----

    fn gfx_reply(&mut self, c: &Cmd, ok: bool, code_msg: &str) {
        // Neither an id nor a number means the client never asked for a reply
        // (no i=/I= key); kitty never replies then, success or failure, and a
        // reply would leak into whatever reads the pty next.
        if c.id == 0 && c.number == 0 {
            return;
        }
        if c.quiet != 0 && (ok || c.quiet > 1) {
            return;
        }
        let placement_id = if c.action == b'q' { 0 } else { c.placement_id };
        let frame = if c.action == b'f' { c.rows } else { 0 };
        let ids = [
            ("i", c.id),
            ("I", c.number),
            ("p", placement_id),
            ("r", frame),
        ];
        let keys: Vec<String> = ids
            .into_iter()
            .filter(|(_, v)| *v != 0)
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let msg = if ok { "OK" } else { code_msg };
        self.reply_apc(&format!("{};{msg}", keys.join(",")));
    }

    fn gfx_ok(&mut self, c: &Cmd) {
        self.gfx_reply(c, true, "");
    }

    fn gfx_err(&mut self, c: &Cmd, code: &str, msg: &str) {
        self.gfx_reply(c, false, &format!("{code}:{msg}"));
    }

    // Every failure on a non-direct medium reads the same, so that replies
    // cannot be used to probe files the client has no access to.
    fn gfx_file_err(&mut self, c: &Cmd, reason: &str) {
        log_dbg!("graphics", "image file error: {reason}");
        self.gfx_err(c, "EBADF", "cannot read image data");
    }

    // ---- placements ----

    // The placement a command asks for, at the cursor.
    fn placement_for(&self, image_id: u32, c: &Cmd) -> Option<Placement> {
        let img = self.graphics.find(image_id)?;
        let virt = c.virtual_placement;
        let cell = (self.cell_width, self.cell_height);
        let size = |n: u32| n.min(MAX_CELLS as u32) as i32;
        // Placeholders always show the whole image, from the corner of a cell
        let offset = |n: u32, cell: i32| {
            if virt {
                0
            } else {
                n.min(cell as u32 - 1) as i32
            }
        };
        let mut p = Placement {
            image_id,
            placement_id: c.placement_id,
            non_virtual: !virt,
            alt: self.modes.alt_screen,
            row: self.cursor.row,
            col: self.cursor.col,
            cols: 0,
            rows: 0,
            clip: (0, 0),
            src: normalize_src(img, if virt { Rect::default() } else { c.src() }),
            dest: Rect::default(),
            sampling: c.sampling as u8,
            z: c.z,
            moved_left: 0,
            placed: Placed {
                cols: size(c.cols),
                rows: size(c.rows),
                x: offset(c.cell_x, cell.0),
                y: offset(c.cell_y, cell.1),
                cell,
            },
            uid: 0,
            parent: 0,
            offset: c.offset,
        };
        p.fit(cell);
        Some(p)
    }

    // Creates the placement. Unless it is virtual or relative, or C=1 is given,
    // the cursor moves as printed text would move it: to the last row,
    // scrolling as needed, and one column past the right edge.
    fn place(&mut self, image_id: u32, c: &Cmd) -> Result<(), GfxError> {
        let Some(mut p) = self.placement_for(image_id, c) else {
            return Ok(());
        };
        if c.parent_id != 0 {
            if c.virtual_placement {
                return Err(("EINVAL", "a virtual placement cannot have a parent"));
            }
            p.parent = self.graphics.find_parent(&p, c)?;
        } else if p.non_virtual && !c.no_move {
            let (top, bottom) = (self.scroll_top, self.scroll_bottom);
            let in_margins = (top..=bottom).contains(&p.row);
            for _ in 1..p.rows {
                p.row -= (in_margins && self.cursor.row == bottom) as i32;
                self.index();
            }
            if in_margins && self.has_margins() && p.row < top {
                p.clip_to(top, bottom);
            }
            self.cursor.col = (p.col + p.cols).min(self.cols - 1);
            self.cursor.wrap_pending = false;
            self.cursor_dirty = true;
        }
        self.graphics.place(p);
        Ok(())
    }

    // Where the placeholders of virtual placements that are parents are.
    // ponytail: scans the scrollback every frame while there are any; cache it if that gets slow
    fn placeholder_origins(&self) -> Origins {
        let g = &self.graphics;
        let mut origins = Origins::new();
        let is_parent = |v: &Placement| g.placements.iter().any(|p| p.parent == v.uid);
        let parents: HashSet<u64> = g
            .placements
            .iter()
            .filter(|p| !p.non_virtual && is_parent(p))
            .map(|p| p.uid)
            .collect();
        if parents.is_empty() {
            return origins;
        }
        let grid = self.grid_ref();
        let mut run = kitty_placeholder::Run::default();
        for r in -grid.scrollback_used..self.rows {
            let row = grid.row_ref(r);
            for (col, c) in (0..).zip(row.cells.as_deref().unwrap_or(&[])) {
                let pc = kitty_placeholder::decode(&self.composed, c.cp);
                if !pc.is_placeholder {
                    run = Default::default();
                    continue;
                }
                let shown = kitty_placeholder::resolve(&mut run, &pc, c.fg, c.ul)
                    .and_then(|(.., msb)| g.placeholder_placement(c, msb))
                    .filter(|p| parents.contains(&p.uid));
                if let Some(p) = shown {
                    let at = origins.entry(p.uid).or_insert((r, col));
                    *at = (at.0.min(r), at.1.min(col));
                }
            }
            if !row.wrapped {
                run = Default::default();
            }
        }
        origins
    }

    /// The non-virtual placements of the active screen, where they are displayed.
    pub fn displayed_images(&self) -> impl Iterator<Item = Placement> {
        let origins = self.placeholder_origins();
        self.graphics
            .placements
            .iter()
            .filter(|p| p.non_virtual)
            .filter_map(move |p| self.graphics.locate(p, &origins))
            .filter(|p| p.is_on(self.modes.alt_screen))
    }

    /// Deletes the placements `hit` returns true for, and images that lose
    /// their last one.
    pub(super) fn delete_images(&mut self, hit: impl Fn(&Placement) -> bool) {
        let origins = self.placeholder_origins();
        self.graphics.delete(true, &origins, hit);
    }

    /// Shows an RGBA image decoded from something else than a kitty command (sixel).
    pub(super) fn show_image(&mut self, rgba: Vec<u8>, width: i32, height: i32) {
        let id = self.graphics.store_insert(rgba, width, height);
        let _ = self.place(id, &Cmd::default()); // only fails for relative placements
    }

    // ---- commands ----

    // a=d: lowercase keys delete placements only, uppercase also free image
    // data that no placement references any more. Only an error gets a reply.
    fn handle_delete(&mut self, c: &Cmd) {
        let d = if c.del != 0 { c.del } else { b'a' };
        let upper = d.is_ascii_uppercase();
        let alt = self.modes.alt_screen;
        let x = c.x.clamp(1, i32::MAX as u32) as i32 - 1;
        let y = c.y.clamp(1, i32::MAX as u32) as i32 - 1;
        let cur = self.cursor;
        let rows = self.rows;
        let origins = &self.placeholder_origins();
        let g = &mut self.graphics;
        match d.to_ascii_lowercase() {
            b'a' => g.delete(upper, origins, |p| p.is_on(alt) && p.bottom() > 0),
            k @ (b'i' | b'n') => {
                let img = if k == b'i' {
                    g.images.contains_key(&c.id).then_some(c.id)
                } else if c.have_number {
                    g.find_image_by_number(c.number)
                } else {
                    None
                };
                let Some(id) = img else { return };
                let pid = c.placement_id;
                g.delete(upper, origins, |p| {
                    p.image_id == id && (pid == 0 || p.placement_id == pid)
                });
                if upper && pid == 0 {
                    g.remove(id);
                }
            }
            b'r' => {
                let ids: HashSet<u32> = g
                    .images
                    .values()
                    .filter(|i| !i.anonymous && (c.x..=c.y).contains(&i.id))
                    .map(|i| i.id)
                    .collect();
                g.delete(false, origins, |p| ids.contains(&p.image_id));
                if upper {
                    for id in ids {
                        g.remove(id);
                    }
                }
            }
            b'z' => g.delete(upper, origins, |p| p.is_on(alt) && p.z == c.z),
            b'c' => g.delete(upper, origins, |p| {
                p.is_on(alt) && p.covers_row(cur.row) && p.covers_col(cur.col)
            }),
            b'p' => g.delete(upper, origins, |p| {
                p.is_on(alt) && p.covers_row(y) && p.covers_col(x)
            }),
            b'q' => g.delete(upper, origins, |p| {
                p.is_on(alt) && p.covers_row(y) && p.covers_col(x) && p.z == c.z
            }),
            b'x' => g.delete(upper, origins, |p| {
                p.is_on(alt) && p.covers_col(x) && p.row < rows && p.bottom() > 0
            }),
            b'y' => g.delete(upper, origins, |p| p.is_on(alt) && p.covers_row(y)),
            b'f' => {
                let id = match g.resolve_image(c) {
                    Some(id) if c.id != 0 || c.have_number => id,
                    _ => return,
                };
                if g.frame_count(id) > 1 {
                    // If there is no space to keep the frames based on it, it stays
                    let _ = g.update_frames(id, |a| a.delete(c.rows as usize, QUOTA_BYTES));
                } else if upper {
                    g.remove(id);
                }
            }
            _ => self.gfx_err(c, "EINVAL", "unsupported delete target"),
        }
    }

    // a=p: creates a placement referencing an already-transmitted image,
    // virtual (U=1) or non-virtual (at the cursor).
    fn handle_placement(&mut self, c: &Cmd) {
        let Some(image_id) = self.graphics.resolve_image(c) else {
            return self.gfx_err(c, "ENOENT", "no image with that id");
        };
        let mut rc = c.clone();
        if c.id == 0 && c.have_number {
            rc.id = image_id;
        }
        self.place_and_reply(image_id, c, &rc);
    }

    fn place_and_reply(&mut self, image_id: u32, c: &Cmd, reply_to: &Cmd) {
        match self.place(image_id, c) {
            Ok(()) => self.gfx_ok(reply_to),
            Err((code, msg)) => self.gfx_err(reply_to, code, msg),
        }
    }

    // Reads and decodes transmitted pixels, replying itself if that fails.
    // Returns them with their size and bytes per pixel.
    fn load_pixels(&mut self, c: &Cmd, payload: &[u8]) -> Option<(Vec<u8>, i32, i32, u8)> {
        if !b"dfFts".contains(&c.medium) {
            self.gfx_err(c, "EINVAL", "unknown transmission medium");
            return None;
        }
        let Some(decoded) = base64::decode(payload) else {
            self.gfx_err(c, "EINVAL", "malformed base64 payload");
            return None;
        };

        let data = if c.medium == b'd' {
            decoded
        } else {
            // The base64 payload is the file path or shared memory name, not data.
            let path = Path::new(OsStr::from_bytes(&decoded));
            let read = match c.medium {
                b's' => read_shm(&decoded),
                b't' => read_temp_file(path),
                b'F' => read_verified_file(&decoded),
                _ => read_file(path, |_| true),
            };
            let Some(read) = read else {
                self.gfx_file_err(c, "read failed");
                return None;
            };
            match slice_data(read, c.data_offset, c.data_size) {
                Some(d) => d,
                None => {
                    self.gfx_file_err(c, "S=/O= outside the data");
                    return None;
                }
            }
        };

        let (pixels, width, height, bpp) = match decode_pixels(c, &data) {
            Ok(v) => v,
            Err(DecodeErr::Msg(code, msg)) => {
                if c.medium != b'd' {
                    self.gfx_file_err(c, msg);
                } else {
                    self.gfx_err(c, code, msg);
                }
                return None;
            }
            Err(DecodeErr::TooLarge) => (Vec::new(), 0, 0, 4),
        };
        drop(data);

        if pixels.is_empty() || pixels.len() > QUOTA_BYTES {
            if c.medium != b'd' {
                self.gfx_file_err(c, "image exceeds the graphics memory quota");
            } else {
                self.gfx_err(c, "ENOSPC", "image exceeds the graphics memory quota");
            }
            return None;
        }
        Some((pixels, width, height, bpp))
    }

    fn handle_transmit(&mut self, c: &Cmd, payload: &[u8]) {
        let Some((pixels, width, height, bpp)) = self.load_pixels(c, payload) else {
            return;
        };

        if c.action == b'q' {
            // Query: report whether this would have worked, without storing it.
            return self.gfx_ok(c);
        }

        // An image the client did not give an id (anonymous, or addressed by
        // number) gets a fresh internal one, so it never overwrites another.
        let id = if c.id != 0 {
            c.id
        } else {
            self.graphics.alloc_internal_id()
        };
        let number = if c.id == 0 { c.number } else { 0 };
        let transient = c.hints & 1 != 0;
        self.graphics.insert(Image {
            id,
            number,
            seq: 0,
            tick: 0,
            width,
            height,
            bpp,
            pixels: Rc::new(pixels.into_boxed_slice()),
            transient,
            anonymous: c.id == 0 && !c.have_number,
            anim: None,
            drawn: None,
        });

        let mut rc = c.clone();
        rc.id = if c.id != 0 || c.have_number { id } else { 0 };
        // A plain a=t transmit must not touch the screen or cursor
        if c.virtual_placement || c.action == b'T' {
            self.place_and_reply(id, c, &rc);
        } else {
            self.gfx_ok(&rc);
        }
    }

    // ---- animation ----

    // The image an animation command is for. Unlike a=p, these need an id or
    // number, and are ignored without one.
    fn animated_image(&mut self, c: &Cmd) -> Option<u32> {
        if c.id == 0 && !c.have_number {
            return None;
        }
        let id = self.graphics.resolve_image(c);
        if id.is_none() {
            self.gfx_err(c, "ENOENT", "no image with that id");
        }
        id
    }

    fn is_indexed(&self, id: u32) -> bool {
        self.graphics.find(id).is_some_and(|i| i.bpp != 4)
    }

    // a=f: adds a frame, or edits frame r=.
    fn handle_frame(&mut self, c: &Cmd, payload: &[u8]) {
        let Some(id) = self.animated_image(c) else {
            return;
        };
        if self.is_indexed(id) || matches!(c.format, 8 | 16) {
            return self.gfx_err(c, "EINVAL", "indexed images cannot be animated");
        }
        let mut c = c.clone(); // the reply has the number of the frame
        let new = self.graphics.frame_count(id) as u32 + 1;
        c.rows = if c.rows == 0 { new } else { c.rows.min(new) };
        let Some((pixels, w, h, _)) = self.load_pixels(&c, payload) else {
            return;
        };
        let img = self.graphics.find(id);
        if img.is_none_or(|i| w > i.width || h > i.height) {
            let msg = "frame larger than the image";
            return if c.medium != b'd' && c.format == 100 {
                self.gfx_file_err(&c, msg)
            } else {
                self.gfx_err(&c, "EINVAL", msg)
            };
        }
        let patch = Patch {
            x: c.x as usize,
            y: c.y as usize,
            w: w as usize,
            h: h as usize,
            pixels: pixels.into_boxed_slice(),
            replace: c.cell_x == 1 || c.format == 24, // RGB is opaque
            gap: c.z,
        };
        let (number, base) = (c.rows as usize, c.cols as usize);
        self.update_and_reply(id, &c, |a| {
            a.load(number, base, c.cell_y, patch, QUOTA_BYTES)
        });
    }

    fn update_and_reply(
        &mut self,
        id: u32,
        c: &Cmd,
        f: impl FnOnce(&mut Animation) -> Result<bool, GfxError>,
    ) {
        match self.graphics.update_frames(id, f) {
            Ok(()) => self.gfx_ok(c),
            Err((code, msg)) => self.gfx_err(c, code, msg),
        }
    }

    // a=a: controls the animation. Only an error gets a reply.
    fn handle_animate(&mut self, c: &Cmd) {
        let Some(id) = self.animated_image(c) else {
            return;
        };
        if self.is_indexed(id) {
            return; // has a single frame
        }
        let now = Instant::now();
        let _ = self.graphics.update_frames(id, |a| {
            a.set_gap(c.rows as usize, c.z);
            let changed = a.show(c.cols as usize, now);
            a.run(c.width, c.height, now);
            Ok(changed)
        });
    }

    // a=c: draws a part of a frame over another one.
    fn handle_compose(&mut self, c: &Cmd) {
        let Some(id) = self.animated_image(c) else {
            return;
        };
        if self.is_indexed(id) {
            return self.gfx_err(c, "EINVAL", "indexed images cannot be animated");
        }
        let at = |x: u32, y: u32| (x as usize, y as usize);
        let src = (c.rows as usize, at(c.cell_x, c.cell_y));
        let dst = (c.cols as usize, at(c.x, c.y));
        self.update_and_reply(id, c, |a| {
            a.compose(src, dst, at(c.w, c.h), c.no_move, QUOTA_BYTES)
        });
    }

    // a=q with e=<action>: echoes the keys supported for that action. An action
    // left out of the reply's e= key is unsupported; the reply is still OK.
    fn handle_feature_query(&mut self, c: &Cmd) {
        if c.id == 0 || c.quiet != 0 {
            return;
        }
        let mut r = format!("i={}", c.id);
        if b"tTqpdfac".contains(&c.report) {
            feature_char(&mut r, 'e', c.report);
        }
        if matches!(c.report, b't' | b'T' | b'q' | b'f') {
            if matches!(c.medium, b'f' | b'F' | b't' | b's') {
                feature_char(&mut r, 't', c.medium);
            }
            if matches!(c.compress, b'z' | b's' | b'p') {
                feature_char(&mut r, 'o', c.compress);
            }
            if matches!(c.format, 24 | 100) || (c.report != b'f' && matches!(c.format, 8 | 16)) {
                feature_uint(&mut r, 'f', c.format);
            }
            feature_uint(&mut r, 's', c.width);
            feature_uint(&mut r, 'v', c.height);
            feature_uint(&mut r, 'S', c.data_size as u32);
            feature_uint(&mut r, 'O', c.data_offset as u32);
            feature_uint(&mut r, 'N', c.hints & 1);
        }
        if matches!(c.report, b'T' | b'p') {
            for (k, v) in [
                ('p', c.placement_id),
                ('x', c.x),
                ('y', c.y),
                ('w', c.w),
                ('h', c.h),
                ('c', c.cols),
                ('r', c.rows),
                ('X', c.cell_x),
                ('Y', c.cell_y),
                ('k', c.sampling),
                ('C', c.no_move as u32),
                ('U', c.virtual_placement as u32),
                ('P', c.parent_id),
                ('Q', c.parent_placement_id),
            ] {
                feature_uint(&mut r, k, v);
            }
            feature_int(&mut r, 'z', c.z);
            feature_int(&mut r, 'H', c.offset.0);
            feature_int(&mut r, 'V', c.offset.1);
        }
        if matches!(c.report, b'f' | b'a' | b'c') {
            feature_uint(&mut r, 'c', c.cols);
            feature_uint(&mut r, 'r', c.rows);
        }
        if matches!(c.report, b'f' | b'c') {
            feature_uint(&mut r, 'x', c.x);
            feature_uint(&mut r, 'y', c.y);
            feature_uint(&mut r, 'Y', c.cell_y);
        }
        match c.report {
            b'f' => feature_uint(&mut r, 'X', (c.cell_x == 1) as u32),
            b'a' => {
                feature_uint(&mut r, 's', if c.width <= 3 { c.width } else { 0 });
                feature_uint(&mut r, 'v', c.height);
            }
            b'c' => {
                feature_uint(&mut r, 'X', c.cell_x);
                feature_uint(&mut r, 'w', c.w);
                feature_uint(&mut r, 'h', c.h);
                feature_uint(&mut r, 'C', c.no_move as u32);
            }
            _ => {}
        }
        if matches!(c.report, b'f' | b'a') {
            feature_int(&mut r, 'z', c.z);
        }
        if c.report == b'd' {
            if c.del != 0 && b"AiInNcCfFpPqQrRxXyYzZ".contains(&c.del) {
                feature_char(&mut r, 'd', c.del);
            }
            for (k, v) in [('p', c.placement_id), ('x', c.x), ('y', c.y)] {
                feature_uint(&mut r, k, v);
            }
            feature_int(&mut r, 'z', c.z);
        }
        r.push_str(";OK");
        self.reply_apc(&r);
    }

    fn gfx_dispatch(&mut self, c: &Cmd, payload: &[u8]) {
        match c.action {
            b'd' => self.handle_delete(c),
            b'q' | b't' | b'T' | 0 => self.handle_transmit(c, payload),
            b'f' => self.handle_frame(c, payload),
            _ => self.gfx_err(c, "EINVAL", "unsupported action"),
        }
    }

    /// `data` is the APC payload as the parser hands it over, starting with 'G'.
    pub(super) fn apc_dispatch(&mut self, data: &[u8]) {
        let Some(body) = data.strip_prefix(b"G") else {
            return;
        };
        let semi = body.iter().position(|&c| c == b';').unwrap_or(body.len());
        let payload = body.get(semi + 1..).unwrap_or(b"");

        let mut c = Cmd::default();
        parse_control(&body[..semi], &mut c);

        if c.id != 0 && c.have_number {
            return self.gfx_err(&c, "EINVAL", "both an image id and an image number");
        }

        // Ahead of chunk handling: a feature query must not disturb a transfer in progress.
        if c.action == b'q' && c.report != 0 {
            return self.handle_feature_query(&c);
        }

        if c.action == b'd' {
            self.graphics.chunk = None; // any delete aborts an upload
        }

        // Allowed between the chunks of an upload
        match c.action {
            b'p' => return self.handle_placement(&c),
            b'a' => return self.handle_animate(&c),
            b'c' => return self.handle_compose(&c),
            // Would need a token, which this terminal gives to no program
            b'r' => return self.gfx_err(&c, "EPERM", "reading image data is not allowed"),
            _ => {}
        }

        if let Some(ch) = &mut self.graphics.chunk {
            // Continuation chunk: only m/q are meaningful.
            if c.quiet != 0 {
                ch.cmd.quiet = c.quiet;
            }
            // Enough for the base64 of the largest image the quota allows
            ch.too_large |= ch.b64.len() + payload.len() > MAX_FILE_BYTES;
            if ch.too_large {
                ch.b64 = Vec::new();
            } else {
                ch.b64.extend_from_slice(payload);
            }
            if c.more != 1 {
                let ch = self.graphics.chunk.take().unwrap();
                if ch.too_large {
                    return self.gfx_err(&ch.cmd, "ENOSPC", "too much image data");
                }
                self.gfx_dispatch(&ch.cmd, &ch.b64);
            }
            return;
        }

        if c.more == 1 {
            // kitty replies only once, after the final chunk
            let mut b64 = Vec::with_capacity(payload.len().max(4096));
            b64.extend_from_slice(payload);
            self.graphics.chunk = Some(Chunk {
                cmd: c,
                b64,
                too_large: false,
            });
            return;
        }

        self.gfx_dispatch(&c, payload);
    }
}
