// SPDX-License-Identifier: MIT OR Apache-2.0
//! The shell engine supplies its real furniture resolver to app galleries.
//! This avoids a dependency from the app library back to its engine.
pub type Resolver = fn(&str, &str, f64, design::Contrast) -> Result<serde_json::Value, String>;
static RESOLVER: std::sync::OnceLock<Resolver> = std::sync::OnceLock::new();
pub fn register(resolver: Resolver) {
    let _ = RESOLVER.set(resolver);
}
pub(crate) fn resolve(
    scheme: &str,
    mode: &str,
    strength: f64,
    contrast: design::Contrast,
) -> Result<serde_json::Value, String> {
    RESOLVER
        .get()
        .ok_or("furniture resolver unavailable in this host")?(scheme, mode, strength, contrast)
}
