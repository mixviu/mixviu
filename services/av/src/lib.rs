//! Offline timeline execution shared with worker-only benchmark examples.
pub mod render;
#[cfg(feature = "image-svg")]
#[doc(hidden)]
pub use svg_image as svg;
#[cfg(all(test, feature = "image-svg"))]
mod svg_tests;
