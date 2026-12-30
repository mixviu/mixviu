// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! viud's user-visible strings, from its Fluent catalogue
//! (`engines/viud/i18n/en/viud.ftl`, AGENTS.md §4). A missing key renders
//! as the key itself, so a gap shows instead of going blank.

use theme::strings::Strings;

const CATALOGUE: &str = include_str!("../../../i18n/en/viud.ftl");

thread_local! {
    // The compositor's UIs run on its one thread; a bundle per thread keeps
    // Fluent's memoiser out of any lock.
    static STRINGS: Strings = Strings::new(CATALOGUE);
}

/// The string for `key`.
pub fn text(key: &str) -> String {
    STRINGS.with(|strings| strings.get(key))
}

/// The string for `key` with its `{ $name }` arguments filled in.
pub fn with(key: &str, args: &[(&str, &str)]) -> String {
    STRINGS.with(|strings| strings.with(key, args))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_catalogue_parses_and_fills_arguments() {
        assert!(super::text("region-select-hint").starts_with("Drag to select"));
        assert_eq!(super::with("fps-value", &[("fps", "60")]), "60 FPS");
    }
}
