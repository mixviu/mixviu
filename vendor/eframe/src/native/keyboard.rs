// SPDX-License-Identifier: MIT OR Apache-2.0
//! Preserve XKB action ownership before egui-winit's physical-key fallback.
use egui::{Context, Id, ViewportId};
use std::collections::HashSet;
use winit::keyboard::{Key, NamedKey, NativeKey, PhysicalKey};

pub fn group_action(
    ctx: &Context,
    viewport: ViewportId,
    logical: &Key,
    physical: PhysicalKey,
    pressed: bool,
) -> bool {
    let action = matches!(
        logical,
        Key::Named(
            NamedKey::GroupFirst
                | NamedKey::GroupLast
                | NamedKey::GroupNext
                | NamedKey::GroupPrevious
        ) | Key::Unidentified(NativeKey::Xkb(0xfe08..=0xfe0f))
    );
    let held = Id::unique(("eframe.xkb-group-keys", viewport));
    let consumed = ctx.data_mut(|d| {
        let mut keys = d.get_temp::<HashSet<PhysicalKey>>(held).unwrap_or_default();
        let consumed = if pressed {
            if action {
                keys.insert(physical);
            }
            action || keys.contains(&physical)
        } else {
            keys.remove(&physical) || action
        };
        d.insert_temp(held, keys);
        consumed
    });
    if consumed {
        let key = Id::unique(("eframe.xkb-group-action", viewport));
        ctx.data_mut(|d| d.insert_temp(key, true));
    }
    consumed
}

pub fn focus_lost(ctx: &Context, viewport: ViewportId) {
    let held = Id::unique(("eframe.xkb-group-keys", viewport));
    ctx.data_mut(|d| d.remove::<HashSet<PhysicalKey>>(held));
}
