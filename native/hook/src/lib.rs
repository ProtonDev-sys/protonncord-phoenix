//! Reads, patches and hooks the mapped Discord Phoenix image.

#![cfg(windows)]

pub mod hook;
pub mod image;
pub mod memory;
pub mod pattern;

pub use hook::hook;
pub use image::Image;
pub use pattern::Pattern;
