//! Reads, patches and hooks the mapped Discord Phoenix image.

pub mod answers;
pub mod arguments;
pub mod builds;
pub mod location;
pub mod formats;
#[cfg(windows)]
pub mod hook;
pub mod image;
#[cfg(windows)]
pub mod memory;
pub mod pattern;

pub use answers::Answers;
pub use formats::{Arch, Format};
#[cfg(windows)]
pub use hook::{Detour, hook};
pub use image::Image;
pub use pattern::Pattern;
