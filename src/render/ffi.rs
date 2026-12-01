//! Hand-written bindings for the slice of `fcft` and `pixman` the renderer
//! uses. Layouts follow `fcft/fcft.h` and `pixman-1/pixman.h`.
#![allow(non_camel_case_types, dead_code)]
use std::ffi::{c_char, c_int, c_void};

#[repr(C)]
pub struct pixman_image_t {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct pixman_color_t {
    pub red: u16,
    pub green: u16,
    pub blue: u16,
    pub alpha: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct pixman_box32_t {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

#[repr(C)]
pub struct pixman_region32_t {
    pub extents: pixman_box32_t,
    pub data: *mut c_void,
}

pub type pixman_format_code_t = u32;
// PIXMAN_FORMAT(bpp, type, a, r, g, b); TYPE_A = 1, TYPE_ARGB = 2
pub const PIXMAN_A8R8G8B8: pixman_format_code_t =
    32 << 24 | 2 << 16 | 8 << 12 | 8 << 8 | 8 << 4 | 8;
pub const PIXMAN_X8R8G8B8: pixman_format_code_t = 32 << 24 | 2 << 16 | 8 << 8 | 8 << 4 | 8;
pub const PIXMAN_A8: pixman_format_code_t = 8 << 24 | 1 << 16 | 8 << 12;

pub type pixman_op_t = c_int;
pub const PIXMAN_OP_SRC: pixman_op_t = 1;
pub const PIXMAN_OP_OVER: pixman_op_t = 3;

#[link(name = "pixman-1")]
unsafe extern "C" {
    pub fn pixman_image_create_bits(
        format: pixman_format_code_t,
        width: c_int,
        height: c_int,
        bits: *mut u32,
        stride: c_int,
    ) -> *mut pixman_image_t;
    pub fn pixman_image_create_solid_fill(color: *const pixman_color_t) -> *mut pixman_image_t;
    pub fn pixman_image_unref(image: *mut pixman_image_t) -> c_int;
    pub fn pixman_image_get_format(image: *mut pixman_image_t) -> pixman_format_code_t;
    pub fn pixman_image_get_width(image: *mut pixman_image_t) -> c_int;
    pub fn pixman_image_get_height(image: *mut pixman_image_t) -> c_int;
    pub fn pixman_image_get_stride(image: *mut pixman_image_t) -> c_int;
    pub fn pixman_image_get_data(image: *mut pixman_image_t) -> *mut u32;
    pub fn pixman_image_fill_boxes(
        op: pixman_op_t,
        dest: *mut pixman_image_t,
        color: *const pixman_color_t,
        n_boxes: c_int,
        boxes: *const pixman_box32_t,
    ) -> c_int;
    pub fn pixman_image_composite32(
        op: pixman_op_t,
        src: *mut pixman_image_t,
        mask: *mut pixman_image_t,
        dest: *mut pixman_image_t,
        src_x: i32,
        src_y: i32,
        mask_x: i32,
        mask_y: i32,
        dest_x: i32,
        dest_y: i32,
        width: i32,
        height: i32,
    );
    pub fn pixman_image_set_clip_region32(
        image: *mut pixman_image_t,
        region: *const pixman_region32_t,
    ) -> c_int;
    pub fn pixman_region32_init_rect(
        region: *mut pixman_region32_t,
        x: c_int,
        y: c_int,
        width: u32,
        height: u32,
    );
    pub fn pixman_region32_fini(region: *mut pixman_region32_t);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct fcft_xy {
    pub x: c_int,
    pub y: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct fcft_line {
    pub position: c_int,
    pub thickness: c_int,
}

#[repr(C)]
pub struct fcft_font {
    pub name: *const c_char,
    pub height: c_int,
    pub descent: c_int,
    pub ascent: c_int,
    pub max_advance: fcft_xy,
    pub underline: fcft_line,
    pub strikeout: fcft_line,
    pub antialias: bool,
    pub subpixel: c_int,
}

#[repr(C)]
pub struct fcft_glyph {
    pub cp: u32,
    pub cols: c_int,
    pub font_name: *const c_char,
    pub pix: *mut pixman_image_t,
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
    pub advance: fcft_xy,
    pub is_color_glyph: bool,
}

#[repr(C)]
pub struct fcft_grapheme {
    pub cols: c_int,
    pub count: usize,
    pub glyphs: *const *const fcft_glyph,
}

pub const FCFT_LOG_COLORIZE_AUTO: c_int = 2;
pub const FCFT_LOG_CLASS_WARNING: c_int = 2;
pub const FCFT_SUBPIXEL_NONE: c_int = 1;
pub const FCFT_CAPABILITY_GRAPHEME_SHAPING: c_int = 1;

#[link(name = "fcft")]
unsafe extern "C" {
    pub fn fcft_init(colorize: c_int, do_syslog: bool, log_level: c_int) -> bool;
    pub fn fcft_fini();
    pub fn fcft_capabilities() -> c_int;
    pub fn fcft_from_name(
        count: usize,
        names: *const *const c_char,
        attributes: *const c_char,
    ) -> *mut fcft_font;
    pub fn fcft_destroy(font: *mut fcft_font);
    pub fn fcft_rasterize_char_utf32(
        font: *mut fcft_font,
        cp: u32,
        subpixel: c_int,
    ) -> *const fcft_glyph;
    pub fn fcft_rasterize_grapheme_utf32(
        font: *mut fcft_font,
        len: usize,
        cps: *const u32,
        subpixel: c_int,
    ) -> *const fcft_grapheme;
}
