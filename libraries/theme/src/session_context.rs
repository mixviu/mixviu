// SPDX-License-Identifier: MIT OR Apache-2.0
//! Session colour choices shared by toolkit and compositor compilation.
use design::{AccentChoice, DesignContext, Tints};
use settings::view::Appearance;

/// The family supplies the accent. Ignore retired fields even when an older
/// settingsd publishes the historical Look wire shape.
pub fn colours(mut context: DesignContext, _appearance: &Appearance) -> Option<DesignContext> {
    context.accent = AccentChoice::Auto;
    context.tints = Tints::default();
    Some(context)
}
