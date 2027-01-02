//! Offline timeline execution shared with worker-only benchmark examples.
#[doc(hidden)]
pub mod hint;
pub mod render;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[cfg(feature = "image-svg")]
#[doc(hidden)]
pub use svg_image as svg;
#[cfg(all(test, feature = "image-svg"))]
mod svg_tests;
