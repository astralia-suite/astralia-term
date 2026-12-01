//! Display-free core: parser, terminal model, graphics, input encoding, box drawing.
#![forbid(unsafe_code)]

#[path = "render/boxdraw.rs"]
pub mod boxdraw;
pub mod core;
pub mod input;
pub mod term;
pub mod vt;
