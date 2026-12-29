//! Kitty graphics protocol: APC transport, image store with a decoded-pixel
//! quota (LRU eviction), virtual and non-virtual placements.
//!
//! A placement is either virtual (`a=p,U=1`), the cols x rows grid a
//! Unicode-placeholder run divides an image's pixels into; or non-virtual
//! (`a=p`/`a=T` without `U=1`, or a decoded sixel), anchored by a single
//! `attr::IMAGE` cell at its top-left and drawn over the cols x rows cells
//! below and right of it. `placement_id` is the client's `p=` key (0 = none)
//! and is only unique per image; a non-virtual placement also gets a
//! store-wide unique `handle`, which its anchor cell carries in `ul`.
use super::Term;
use super::grid::{Cell, attr};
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

/// Decoded-pixel budget across all stored images.
pub const QUOTA_BYTES: usize = 64 << 20;
const MAX_FILE_BYTES: usize = 96 << 20; // generous slack over the quota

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
    pub pixels: Box<[u8]>, // width * height * bpp, straight alpha, row-major
    transient: bool,       // 'N=1': evicted first when it has no placement
    anonymous: bool,       // the client doesn't know its id
}

/// Source rectangle of an image, in pixels. w <= 0 or h <= 0 means the whole image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SrcRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub image_id: u32,
    pub placement_id: u32,
    pub handle: u32, // non_virtual only
    pub cols: i32,
    pub rows: i32,
    pub src: SrcRect, // resolved, in-bounds
    pub non_virtual: bool,
    pub z: i32, // stacking order: < 0 under text, < Z_UNDER_BG under non-default backgrounds
}

/// Placements with `z` below this are drawn under non-default cell backgrounds.
pub const Z_UNDER_BG: i32 = i32::MIN / 2;

// Parsed control data for one APC command (first chunk, or a single-shot
// transmission). Continuation chunks only ever change more/quiet.
#[derive(Clone, Debug)]
struct Cmd {
    action: u8,   // b't', b'T', b'q', b'd', b'p', or 0 (not given: transmit)
    medium: u8,   // b'd' direct, b'f' file, b't' temp file, b's' shared memory
    compress: u8, // b'z' or 0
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
    no_move: bool, // 'C=1'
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
            no_move: false,
        }
    }
}

impl Cmd {
    fn src(&self) -> SrcRect {
        SrcRect {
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
}

pub struct Store {
    images: HashMap<u32, Image>,
    total_bytes: usize,
    tick: u64,
    // ponytail: linear scans; index by handle if placement counts grow large
    placements: Vec<Placement>,
    chunk: Option<Chunk>, // in-progress chunked (m=1) transmission
    // Internally-allocated image ids (sixel, anonymous), walking down from u32::MAX
    next_internal_id: u32,
    next_handle: u32,
    next_seq: u64,
    last_image_id: u32, // most recently stored image, for a=p without i=/I=
}

impl Default for Store {
    fn default() -> Self {
        Store {
            images: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            placements: Vec::new(),
            chunk: None,
            next_internal_id: u32::MAX,
            next_handle: 1,
            next_seq: 0,
            last_image_id: 0,
        }
    }
}

// Resolves src against an image: clamps the origin into the image and
// defaults a missing width/height to the rest of the image.
fn normalize_src(img: &Image, mut r: SrcRect) -> SrcRect {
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
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn placements_len(&self) -> usize {
        self.placements.len()
    }

    /// Marks the image most recently used.
    pub fn get(&mut self, id: u32) -> Option<&Image> {
        self.tick += 1;
        let tick = self.tick;
        let img = self.images.get_mut(&id)?;
        img.tick = tick;
        Some(img)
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

    /// The non-virtual placement an anchor cell's handle refers to.
    pub fn placement_get_nonvirtual(&self, handle: u32) -> Option<&Placement> {
        self.placements
            .iter()
            .find(|p| p.non_virtual && p.handle == handle)
    }

    fn remove(&mut self, id: u32) {
        if let Some(img) = self.images.remove(&id) {
            self.total_bytes -= img.pixels.len();
            self.placements.retain(|p| p.image_id != id);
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
        self.total_bytes += img.pixels.len();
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
            pixels: rgba.into_boxed_slice(),
            transient: false,
            anonymous: true,
        });
        id
    }

    // Creates or redefines the virtual placement for (image, placement_id).
    fn placement_insert(
        &mut self,
        image_id: u32,
        placement_id: u32,
        cols: i32,
        rows: i32,
        src: SrcRect,
        z: i32,
    ) {
        let Some(img) = self.images.get(&image_id) else {
            return;
        };
        let src = normalize_src(img, src);
        match self
            .placements
            .iter_mut()
            .find(|p| !p.non_virtual && p.image_id == image_id && p.placement_id == placement_id)
        {
            Some(p) => {
                p.cols = cols;
                p.rows = rows;
                p.src = src;
                p.z = z;
            }
            None => self.placements.push(Placement {
                image_id,
                placement_id,
                handle: 0,
                cols,
                rows,
                src,
                non_virtual: false,
                z,
            }),
        }
    }

    fn placement_insert_nonvirtual(
        &mut self,
        image_id: u32,
        placement_id: u32,
        cols: i32,
        rows: i32,
        src: SrcRect,
        z: i32,
    ) -> u32 {
        let handle = self.next_handle;
        self.next_handle = if handle.wrapping_add(1) != 0 {
            handle + 1
        } else {
            1
        };
        self.placements.push(Placement {
            image_id,
            placement_id,
            handle,
            cols,
            rows,
            src,
            non_virtual: true,
            z,
        });
        handle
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
            b'C' => c.no_move = n == 1,
            b'q' => c.quiet = n,
            b'm' => c.more = n,
            b'U' => c.virtual_placement = n == 1,
            b'c' => c.cols = n,
            b'r' => c.rows = n,
            b'p' => c.placement_id = n,
            b'N' => c.hints = n,
            b'z' => c.z = parse_int(val),
            _ => {} // relative placement and animation keys: unsupported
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

// Reads a regular file the client named (t=f).
fn read_file(path: &Path) -> Option<Vec<u8>> {
    if is_special_path(path) {
        return None;
    }
    let real = fs::canonicalize(path).ok()?;
    if is_special_path(&real) || !fs::metadata(&real).ok()?.is_file() {
        return None;
    }
    let f = open_nofollow(&real)?;
    if is_special_path(&path_of(&f)?) {
        return None;
    }
    read_regular(&f)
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

// Decodes the payload (already de-base64'd and, for t=f, read from disk) per
// the command's format/compression into a fresh buffer: RGBA, or the raw
// palette indices of f=8/f=16. Returns the pixels, size and bytes per pixel.
fn decode_pixels(c: &Cmd, enc: &[u8]) -> Result<(Vec<u8>, i32, i32, u8), DecodeErr> {
    if c.format == 100 {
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
    let raw = if c.compress == b'z' {
        if pixels.saturating_mul(bpp) > QUOTA_BYTES {
            return Err(DecodeErr::TooLarge);
        }
        inflated = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(enc, expected)
            .ok()
            .filter(|v| v.len() == expected)
            .ok_or(DecodeErr::Msg(
                "EINVAL",
                "zlib inflate failed or size mismatch",
            ))?;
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
        let keys: Vec<String> = [("i", c.id), ("I", c.number), ("p", placement_id)]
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

    // Blanks the anchor cell carrying `handle` in both screens (scrollback and
    // resize overflow included); the renderer notices the anchor is gone.
    fn blank_cells_for_handle(&mut self, handle: u32) {
        let f = |c: &mut Cell| {
            let hit = c.attrs & attr::IMAGE != 0 && c.ul == handle;
            if hit {
                *c = Cell::BLANK;
            }
            hit
        };
        self.normal.for_each_cell_mut(f);
        self.alt.for_each_cell_mut(f);
    }

    // The cells a placement covers. Without c= and r= they follow the source
    // rectangle's pixel size; with only one, the other keeps its aspect ratio.
    // Clamped to [1, 255]: each_anchor() looks back only that far, and a
    // larger placement has no real use case.
    fn resolve_placement_size(&self, src: SrcRect, cols: u32, rows: u32) -> (i32, i32) {
        let (cw, ch) = (self.cell_width as u64, self.cell_height as u64);
        let (w, h) = (src.w.max(1) as u64, src.h.max(1) as u64);
        let (c, r) = (cols.min(255) as u64, rows.min(255) as u64);
        let (c, r) = match (c, r) {
            (0, 0) => (w.div_ceil(cw), h.div_ceil(ch)),
            (0, r) => ((r * ch * w).div_ceil(h * cw), r),
            (c, 0) => (c, (c * cw * h).div_ceil(w * ch)),
            both => both,
        };
        (c.clamp(1, 255) as i32, r.clamp(1, 255) as i32)
    }

    /// Creates the non-virtual placement, writes its anchor cell at the cursor,
    /// and advances the cursor as printed text would: through the newline and
    /// scroll path, landing one column past the placement's right edge on its
    /// last row. An existing nonzero `placement_id` for the image is replaced.
    /// `move_cursor == false` (C=1) restores the cursor to where it started.
    pub(crate) fn place_nonvirtual(
        &mut self,
        image_id: u32,
        placement_id: u32,
        cols: i32,
        rows: i32,
        src: SrcRect,
        z: i32,
        move_cursor: bool,
    ) {
        let Some(img) = self.graphics.find(image_id) else {
            return;
        };
        let src = normalize_src(img, src);

        if placement_id != 0 {
            if let Some(i) = self.graphics.placements.iter().position(|p| {
                p.non_virtual && p.image_id == image_id && p.placement_id == placement_id
            }) {
                let old = self.graphics.placements.remove(i);
                self.blank_cells_for_handle(old.handle);
            }
        }
        let handle =
            self.graphics
                .placement_insert_nonvirtual(image_id, placement_id, cols, rows, src, z);

        let start_col = self.cursor.col;
        let row = self.cursor.row;
        self.grid().cells(row)[start_col as usize] = Cell {
            ul: handle,
            attrs: attr::IMAGE,
            ..Cell::BLANK
        };
        for r in 0..rows {
            let cur = self.cursor.row;
            self.selection_on_rows(cur, cur);
            self.grid().row(cur).dirty = true;
            if r < rows - 1 {
                self.index();
            }
        }

        if move_cursor {
            self.cursor.col = (start_col + cols).min(self.cols - 1);
        } else {
            // The last row is where scrolling (if any) left the cursor, so
            // counting back rows - 1 lands on the placement's first row.
            self.cursor.row = (self.cursor.row - (rows - 1)).max(0);
            self.cursor.col = start_col;
        }
        self.cursor.wrap_pending = false;
        self.cursor_dirty = true;
    }

    /// Calls `f` for every non-virtual placement on the active screen whose
    /// area reaches live rows `[row_lo, row_hi]` (negative rows are
    /// scrollback), with its anchor's live row and column. Anchors are
    /// scanned from 254 rows above `row_lo`: a placement is at most 255 rows.
    pub fn each_anchor(
        &mut self,
        row_lo: i32,
        row_hi: i32,
        mut f: impl FnMut(&Placement, i32, i32),
    ) {
        let (cols, rows) = (self.cols, self.rows);
        let grid = if self.modes.alt_screen {
            &mut self.alt
        } else {
            &mut self.normal
        };
        let from = (row_lo - 254).max(-grid.scrollback_used);
        let to = row_hi.min(rows - 1);
        for r in from..=to {
            let cells = grid.cells(r);
            for col in 0..cols {
                let c = &cells[col as usize];
                if c.attrs & attr::IMAGE == 0 {
                    continue;
                }
                if let Some(p) = self.graphics.placement_get_nonvirtual(c.ul) {
                    if r + p.rows - 1 >= row_lo {
                        f(p, r, col);
                    }
                }
            }
        }
    }

    // Deletes every placement `hit` selects, blanking the grid cells of
    // non-virtual ones. With free_images, an image that loses its last
    // placement is freed too (the uppercase d= variants).
    fn delete_placements(&mut self, free_images: bool, hit: impl Fn(&Placement) -> bool) {
        let mut handles = Vec::new();
        let mut ids = Vec::new();
        self.graphics.placements.retain(|p| {
            if !hit(p) {
                return true;
            }
            if p.non_virtual {
                handles.push(p.handle);
            }
            if free_images {
                ids.push(p.image_id);
            }
            false
        });
        for h in handles {
            self.blank_cells_for_handle(h);
        }
        for id in ids {
            if !self.graphics.image_has_placements(id) {
                self.graphics.remove(id);
            }
        }
    }

    // Handles of the non-virtual placements overlapping the screen rectangle
    // (inclusive, 0-based).
    fn placements_at(&mut self, cols: (i32, i32), rows: (i32, i32)) -> Vec<u32> {
        let (col_lo, col_hi) = (cols.0.max(0), cols.1.min(self.cols - 1));
        let (row_lo, row_hi) = (rows.0.max(0), rows.1.min(self.rows - 1));
        let mut hits = Vec::new();
        self.each_anchor(row_lo, row_hi, |p, _, col| {
            if col <= col_hi && col + p.cols - 1 >= col_lo {
                hits.push(p.handle);
            }
        });
        hits
    }

    // Handles that still have an anchor cell on either screen or its scrollback.
    fn anchored_handles(&mut self) -> HashSet<u32> {
        let mut handles = HashSet::new();
        let mut f = |c: &mut Cell| {
            if c.attrs & attr::IMAGE != 0 {
                handles.insert(c.ul);
            }
            false
        };
        self.normal.for_each_cell_mut(&mut f);
        self.alt.for_each_cell_mut(&mut f);
        handles
    }

    // ---- commands ----

    // a=d: lowercase keys delete placements only, uppercase also free image
    // data that no placement references any more. Only an error gets a reply.
    fn handle_delete(&mut self, c: &Cmd) {
        let d = if c.del != 0 { c.del } else { b'a' };
        let upper = d.is_ascii_uppercase();
        let all_cols = (0, self.cols - 1);
        let all_rows = (0, self.rows - 1);
        let cx = c.x.clamp(1, i32::MAX as u32) as i32 - 1;
        let cy = c.y.clamp(1, i32::MAX as u32) as i32 - 1;
        let (cx, cy) = ((cx, cx), (cy, cy));
        let at = match d.to_ascii_lowercase() {
            b'a' => {
                // Placements whose anchor was overwritten aren't displayed
                // anywhere, and no other delete would find them
                let visible = self.placements_at(all_cols, all_rows);
                let anchored = self.anchored_handles();
                return self.delete_placements(upper, |p| {
                    p.non_virtual && (visible.contains(&p.handle) || !anchored.contains(&p.handle))
                });
            }
            k @ (b'i' | b'n') => {
                let img = if k == b'i' {
                    self.graphics.images.contains_key(&c.id).then_some(c.id)
                } else if c.have_number {
                    self.graphics.find_image_by_number(c.number)
                } else {
                    None
                };
                let Some(id) = img else { return };
                let pid = c.placement_id;
                self.delete_placements(upper, |p| {
                    p.image_id == id && (pid == 0 || p.placement_id == pid)
                });
                if upper && pid == 0 {
                    self.graphics.remove(id);
                }
                return;
            }
            b'r' => {
                let ids: HashSet<u32> = self
                    .graphics
                    .images
                    .values()
                    .filter(|i| !i.anonymous && (c.x..=c.y).contains(&i.id))
                    .map(|i| i.id)
                    .collect();
                self.delete_placements(false, |p| ids.contains(&p.image_id));
                if upper {
                    for id in ids {
                        self.graphics.remove(id);
                    }
                }
                return;
            }
            b'z' => return self.delete_placements(upper, |p| p.non_virtual && p.z == c.z),
            b'c' => {
                let (row, col) = (self.cursor.row, self.cursor.col);
                self.placements_at((col, col), (row, row))
            }
            b'p' | b'q' => self.placements_at(cx, cy),
            b'x' => self.placements_at(cx, all_rows),
            b'y' => self.placements_at(all_cols, cy),
            _ => return self.gfx_err(c, "EINVAL", "unsupported delete target"),
        };
        let any_z = !matches!(d, b'q' | b'Q');
        self.delete_placements(upper, |p| {
            p.non_virtual && at.contains(&p.handle) && (any_z || p.z == c.z)
        });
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
        let src = normalize_src(self.graphics.find(image_id).unwrap(), c.src());
        let (cols, rows) = self.resolve_placement_size(src, c.cols, c.rows);
        if c.virtual_placement {
            self.graphics
                .placement_insert(image_id, c.placement_id, cols, rows, c.src(), c.z);
        } else {
            self.place_nonvirtual(
                image_id,
                c.placement_id,
                cols,
                rows,
                c.src(),
                c.z,
                !c.no_move,
            );
        }
        self.gfx_ok(&rc);
    }

    fn handle_transmit(&mut self, c: &Cmd, payload: &[u8]) {
        if !b"dfts".contains(&c.medium) {
            return self.gfx_err(c, "EINVAL", "unknown transmission medium");
        }
        let Some(decoded) = base64::decode(payload) else {
            return self.gfx_err(c, "EINVAL", "malformed base64 payload");
        };

        let data = if c.medium == b'd' {
            decoded
        } else {
            // The base64 payload is the file path or shared memory name, not data.
            let path = Path::new(OsStr::from_bytes(&decoded));
            let read = match c.medium {
                b's' => read_shm(&decoded),
                b't' => read_temp_file(path),
                _ => read_file(path),
            };
            let Some(read) = read else {
                return self.gfx_file_err(c, "read failed");
            };
            match slice_data(read, c.data_offset, c.data_size) {
                Some(d) => d,
                None => return self.gfx_file_err(c, "S=/O= outside the data"),
            }
        };

        let (pixels, width, height, bpp) = match decode_pixels(c, &data) {
            Ok(v) => v,
            Err(DecodeErr::Msg(code, msg)) => {
                return if c.medium != b'd' {
                    self.gfx_file_err(c, msg)
                } else {
                    self.gfx_err(c, code, msg)
                };
            }
            Err(DecodeErr::TooLarge) => (Vec::new(), 0, 0, 4),
        };
        drop(data);

        if pixels.is_empty() || pixels.len() > QUOTA_BYTES {
            return if c.medium != b'd' {
                self.gfx_file_err(c, "image exceeds the graphics memory quota")
            } else {
                self.gfx_err(c, "ENOSPC", "image exceeds the graphics memory quota")
            };
        }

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
            pixels: pixels.into_boxed_slice(),
            transient,
            anonymous: c.id == 0 && !c.have_number,
        });

        if c.virtual_placement || c.action == b'T' {
            // Without c=/r= the placement is sized from the image and the cell
            // size, virtual ones too (yazi sends a=T,U=1 with neither).
            let src = normalize_src(self.graphics.find(id).unwrap(), c.src());
            let (cols, rows) = self.resolve_placement_size(src, c.cols, c.rows);
            if c.virtual_placement {
                // a=T with U=1 creates the virtual placement inline
                self.graphics
                    .placement_insert(id, c.placement_id, cols, rows, c.src(), c.z);
            } else {
                // a=T without U=1 displays it at the cursor right away; a plain
                // a=t transmit must not touch the grid or cursor.
                self.place_nonvirtual(id, c.placement_id, cols, rows, c.src(), c.z, !c.no_move);
            }
        }

        let mut rc = c.clone();
        rc.id = if c.id != 0 || c.have_number { id } else { 0 };
        self.gfx_ok(&rc);
    }

    // a=q with e=<action>: echoes the keys supported for that action. An action
    // left out of the reply's e= key is unsupported; the reply is still OK.
    fn handle_feature_query(&mut self, c: &Cmd) {
        if c.id == 0 || c.quiet != 0 {
            return;
        }
        let mut r = format!("i={}", c.id);
        if b"tTqpd".contains(&c.report) {
            feature_char(&mut r, 'e', c.report);
        }
        if matches!(c.report, b't' | b'T' | b'q') {
            if matches!(c.medium, b'f' | b't' | b's') {
                feature_char(&mut r, 't', c.medium);
            }
            if c.compress == b'z' {
                feature_char(&mut r, 'o', b'z');
            }
            if matches!(c.format, 8 | 16 | 24 | 100) {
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
                ('C', c.no_move as u32),
                ('U', c.virtual_placement as u32),
            ] {
                feature_uint(&mut r, k, v);
            }
            feature_int(&mut r, 'z', c.z);
        }
        if c.report == b'd' {
            if c.del != 0 && b"AiInNcCpPqQrRxXyYzZ".contains(&c.del) {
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
            b'p' => self.handle_placement(c),
            b'q' | b't' | b'T' | 0 => self.handle_transmit(c, payload),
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

        if let Some(ch) = &mut self.graphics.chunk {
            // Continuation chunk: only m/q are meaningful.
            if c.quiet != 0 {
                ch.cmd.quiet = c.quiet;
            }
            ch.b64.extend_from_slice(payload);
            if c.more != 1 {
                let ch = self.graphics.chunk.take().unwrap();
                self.gfx_dispatch(&ch.cmd, &ch.b64);
            }
            return;
        }

        if c.more == 1 {
            // kitty replies only once, after the final chunk
            let mut b64 = Vec::with_capacity(payload.len().max(4096));
            b64.extend_from_slice(payload);
            self.graphics.chunk = Some(Chunk { cmd: c, b64 });
            return;
        }

        self.gfx_dispatch(&c, payload);
    }
}
