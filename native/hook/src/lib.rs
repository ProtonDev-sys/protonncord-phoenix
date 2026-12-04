//! Reads, patches and hooks the mapped Discord Phoenix image.

pub mod builds;
pub mod formats;
#[cfg(windows)]
pub mod hook;
pub mod image;
#[cfg(windows)]
pub mod memory;
pub mod pattern;

pub use formats::{Arch, Format};
#[cfg(windows)]
pub use hook::hook;
pub use image::Image;
pub use pattern::Pattern;
