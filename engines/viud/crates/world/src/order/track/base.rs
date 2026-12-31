// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use slots::storage::token::base::{Token, TokenMut};
use uuid::Uuid;

/// Opaque, RENDERER-AGNOSTIC identity of a draw component. DrawOrder tracks only
/// this id + position; the owning system maps it back and skips foreign ids.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ComponentId(pub Uuid);

/// Fractional z-position within a layer; lower = further back. Gaps let a
/// component be restacked between two others without renumbering the rest.
pub type OrderKey = f64;

/// Coarse stacking tier. LOWER draws further back; within a tier `OrderKey`
/// decides. The ONE place layer affects z-order — draw pass and hit-test both
/// read it via `ordered()`, so they can never disagree.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct DrawLayer(pub i32);

impl DrawLayer {
    /// Default tier: windows + ordinary world UI (placeholders, launcher).
    pub const CONTENT: DrawLayer = DrawLayer(0);
    pub const ABOVE: DrawLayer = DrawLayer(50);
    pub const FULLSCREEN: DrawLayer = DrawLayer(75);
    /// Group frames sit beneath the windows they contain.
    pub const GROUP: DrawLayer = DrawLayer(-100);
    /// World-space overlays ABOVE all windows (e.g. the selection toolbar).
    pub const OVERLAY: DrawLayer = DrawLayer(100);
}

/// The spatial world's NON-DESTRUCTIVE draw-order registry and single z-order
/// authority, superseding smithay `Space` stacking. Spawn appends to the tier
/// top; raise restacks; close removes.
#[derive(Default)]
pub struct DrawOrder {
    entries: Vec<(ComponentId, DrawLayer, OrderKey)>,
    next: OrderKey,
    z: std::collections::HashMap<ComponentId, i32>,
    parents: std::collections::HashMap<ComponentId, ComponentId>,
}

impl DrawOrder {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            next: 1.0,
            z: Default::default(),
            parents: Default::default(),
        }
    }

    /// Insert `id` at the top of `layer` (re-insert re-raises AND updates tier).
    pub fn insert_top(&mut self, id: ComponentId, layer: DrawLayer) -> OrderKey {
        let key = self.next;
        self.next += 1.0;
        match self.entries.iter_mut().find(|(c, _, _)| *c == id) {
            Some(entry) => (entry.1, entry.2) = (layer, key),
            None => self.entries.push((id, layer, key)),
        }
        key
    }

    pub fn remove(&mut self, id: ComponentId) {
        self.entries.retain(|(c, _, _)| *c != id);
        self.z.remove(&id);
        self.parents.remove(&id);
        self.parents.retain(|_, parent| *parent != id);
    }

    /// Teardown after Space unmap must resolve ownership from every stack.
    pub fn remove_from_all<'a>(id: ComponentId, orders: impl IntoIterator<Item = &'a mut Self>) {
        for order in orders {
            order.remove(id);
        }
    }

    /// Hand an existing entry's slot (tier + `OrderKey`) to a successor, keeping
    /// its z-position — a restored window appears WHERE THE PLACEHOLDER SAT,
    /// not popped to the top. Drops stale `new` first; `false` if `old` is absent.
    pub fn reassign(&mut self, old: ComponentId, new: ComponentId) -> bool {
        if old == new {
            return self.key(old).is_some();
        }
        self.entries.retain(|(c, _, _)| *c != new);
        let Some(entry) = self.entries.iter_mut().find(|(c, _, _)| *c == old) else {
            return false;
        };
        entry.0 = new;
        true
    }

    /// Move `id` above every component in its OWN tier. Lazily registers an
    /// unknown id at CONTENT (raise is a window/content op).
    pub fn raise(&mut self, id: ComponentId) {
        let family: Vec<_> = self.ancestors(id).collect();
        for member in family.into_iter().rev() {
            if let Some(entry) = self.entries.iter_mut().find(|(c, _, _)| *c == member) {
                entry.2 = self.next;
                self.next += 1.0;
            } else if member == id {
                self.insert_top(id, DrawLayer::CONTENT);
            }
        }
    }

    /// Send a normal window (and its transient family) to the back.
    pub fn lower(&mut self, id: ComponentId) -> Option<ComponentId> {
        let root = self
            .ancestors(id)
            .take_while(|&member| {
                self.entries
                    .iter()
                    .any(|&(id, layer, _)| id == member && layer == DrawLayer::CONTENT)
            })
            .last()?;
        let first = self
            .entries
            .iter()
            .filter(|(_, layer, _)| *layer == DrawLayer::CONTENT)
            .map(|(_, _, key)| *key)
            .fold(0.0, f64::min);
        let entry = self
            .entries
            .iter_mut()
            .find(|(candidate, layer, _)| *candidate == root && *layer == DrawLayer::CONTENT)?;
        if entry.2 > first {
            entry.2 = first - 1.0;
        }
        Some(root)
    }

    /// Stacking request within the existing workspace tier; never changes tier.
    pub fn set_z(&mut self, id: ComponentId, z: i32) {
        self.z.insert(id, z);
    }

    /// Change tier without changing focus/raise order.
    pub fn set_layer(&mut self, id: ComponentId, layer: DrawLayer) {
        if let Some(entry) = self.entries.iter_mut().find(|(c, _, _)| *c == id) {
            entry.1 = layer;
        }
    }

    pub fn set_parent(&mut self, id: ComponentId, parent: Option<ComponentId>) {
        match parent {
            Some(parent) if self.ancestors(parent).all(|member| member != id) => {
                self.parents.insert(id, parent);
            }
            None => {
                self.parents.remove(&id);
            }
            Some(_) => {}
        }
    }

    fn ancestors(&self, id: ComponentId) -> impl Iterator<Item = ComponentId> + '_ {
        std::iter::successors(Some(id), |id| self.parents.get(id).copied())
            .take(self.parents.len() + 1)
    }

    pub fn key(&self, id: ComponentId) -> Option<OrderKey> {
        self.entries
            .iter()
            .find(|(c, _, _)| *c == id)
            .map(|(_, _, k)| *k)
    }

    /// Components back-to-front: by tier ascending, then `OrderKey`. Reverse for
    /// front-to-back input hit-testing.
    pub fn ordered(&self) -> Vec<(ComponentId, OrderKey)> {
        let mut v = self.entries.clone();
        v.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.total_cmp(&b.2)));
        // Only window slots move. Compositor-marked drawables keep their exact
        // place and remain barriers; z cannot promote a client across one.
        let mut start = 0;
        while start < v.len() {
            if !self.z.contains_key(&v[start].0) || v[start].1 >= DrawLayer::ABOVE {
                start += 1;
                continue;
            }
            let mut end = start + 1;
            while end < v.len() && v[end].1 == v[start].1 && self.z.contains_key(&v[end].0) {
                end += 1;
            }
            v[start..end].sort_by(|a, b| {
                if a.2 <= 0.0 || b.2 <= 0.0 {
                    a.2.total_cmp(&b.2)
                } else {
                    self.z[&a.0].cmp(&self.z[&b.0]).then(a.2.total_cmp(&b.2))
                }
            });
            start = end;
        }
        if self.parents.is_empty() {
            return v.into_iter().map(|(id, _, key)| (id, key)).collect();
        }
        // Emit each same-tier family parent-first, keeping sibling order.
        // Native xdg popups already draw inside their parent's drawable.
        let layers: std::collections::HashMap<_, _> =
            v.iter().map(|&(id, layer, _)| (id, layer)).collect();
        let mut children = std::collections::HashMap::<_, Vec<_>>::new();
        let mut pending = Vec::new();
        for &(id, layer, key) in v.iter().rev() {
            if let Some(parent) = self.parents.get(&id)
                && layers.get(parent) == Some(&layer)
            {
                children.entry(*parent).or_default().push((id, key));
            } else {
                pending.push((id, key));
            }
        }
        let mut ordered = Vec::with_capacity(layers.len());
        while let Some((id, key)) = pending.pop() {
            ordered.push((id, key));
            pending.extend(children.remove(&id).into_iter().flatten());
        }
        // A malformed cycle has no root. Its entries still draw in their tiers.
        if ordered.len() != v.len() {
            let emitted: std::collections::HashSet<_> =
                ordered.iter().map(|&(id, _)| id).collect();
            ordered.extend(
                v.into_iter()
                    .filter(|(id, _, _)| !emitted.contains(id))
                    .map(|(id, _, key)| (id, key)),
            );
            ordered.sort_by_key(|(id, _)| layers[id]);
        }
        ordered
    }
}

pub static DRAW_ORDER: Token<DrawOrder> = Token::new();
pub static DRAW_ORDER_MUT: TokenMut<DrawOrder> = TokenMut::new(&DRAW_ORDER);

#[cfg(test)]
mod visual_tests {
    use super::*;

    #[test]
    fn lowering_an_above_dialog_leaves_its_content_parent_in_place() {
        let [peer, parent, dialog, child] = [1, 2, 3, 4].map(|n| ComponentId(Uuid::from_u128(n)));
        let mut order = DrawOrder::new();
        order.insert_top(peer, DrawLayer::CONTENT);
        let parent_key = order.insert_top(parent, DrawLayer::CONTENT);
        order.insert_top(dialog, DrawLayer::ABOVE);
        order.insert_top(child, DrawLayer::ABOVE);
        order.set_parent(dialog, Some(parent));
        order.set_parent(child, Some(dialog));

        assert_eq!(order.lower(dialog), None);
        assert_eq!(order.lower(child), None);
        assert_eq!(order.key(parent), Some(parent_key));
    }

    #[test]
    fn raising_a_dialog_brings_its_parent_along_in_another_tier() {
        let [parent, peer, dialog] = [1, 2, 3].map(|n| ComponentId(Uuid::from_u128(n)));
        let mut order = DrawOrder::new();
        order.insert_top(parent, DrawLayer::CONTENT);
        order.insert_top(peer, DrawLayer::CONTENT);
        order.insert_top(dialog, DrawLayer::ABOVE);
        order.set_parent(dialog, Some(parent));

        order.raise(dialog);
        let ids: Vec<_> = order.ordered().into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, vec![peer, parent, dialog]);
    }

    #[test]
    fn a_refused_cycle_keeps_the_previous_parent() {
        let [parent, dialog, child] = [1, 2, 3].map(|n| ComponentId(Uuid::from_u128(n)));
        let mut order = DrawOrder::new();
        for id in [parent, dialog, child] {
            order.insert_top(id, DrawLayer::CONTENT);
        }
        order.set_parent(dialog, Some(parent));
        order.set_parent(child, Some(dialog));

        order.set_parent(dialog, Some(child));
        assert_eq!(order.parents.get(&dialog), Some(&parent));
        assert_eq!(order.lower(child), Some(parent));
    }

    #[test]
    fn a_malformed_cycle_does_not_hide_windows_or_cover_overlays() {
        let [a, b, child, overlay] = [1, 2, 3, 4].map(|n| ComponentId(Uuid::from_u128(n)));
        let mut order = DrawOrder::new();
        for id in [a, b, child] {
            order.insert_top(id, DrawLayer::CONTENT);
        }
        order.insert_top(overlay, DrawLayer::OVERLAY);
        order.parents.extend([(a, b), (b, a), (child, a)]);

        let ids: Vec<_> = order.ordered().into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, vec![a, b, child, overlay]);
    }

    #[test]
    fn cycles_are_refused_and_a_deep_child_lowers_its_family() {
        let [root, dialog, leaf, peer] = [1, 2, 3, 4].map(|n| ComponentId(Uuid::from_u128(n)));
        let mut order = DrawOrder::new();
        for id in [root, dialog, leaf, peer] {
            order.insert_top(id, DrawLayer::CONTENT);
        }
        order.set_parent(dialog, Some(root));
        order.set_parent(leaf, Some(dialog));
        order.set_parent(root, Some(leaf));
        order.raise(leaf);
        let ids = |o: &DrawOrder| {
            o.ordered()
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&order), vec![peer, root, dialog, leaf]);
        assert_eq!(order.lower(leaf), Some(root));
        assert_eq!(ids(&order), vec![root, dialog, leaf, peer]);
    }

    #[test]
    fn above_fullscreen_and_transient_share_draw_and_reverse_hit_order() {
        let normal = ComponentId(Uuid::from_u128(1));
        let above = ComponentId(Uuid::from_u128(2));
        let child = ComponentId(Uuid::from_u128(3));
        let overlay = ComponentId(Uuid::from_u128(4));
        let mut order = DrawOrder::new();
        order.insert_top(normal, DrawLayer::CONTENT);
        order.insert_top(above, DrawLayer::ABOVE);
        order.insert_top(child, DrawLayer::ABOVE);
        order.set_parent(child, Some(above));
        order.insert_top(overlay, DrawLayer::OVERLAY);
        order.raise(normal);
        let ids = |o: &DrawOrder| o.ordered().iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(ids(&order), vec![normal, above, child, overlay]);
        assert_eq!(
            ids(&order).into_iter().rev().collect::<Vec<_>>(),
            vec![overlay, child, above, normal]
        );
        order.set_layer(normal, DrawLayer::FULLSCREEN);
        assert_eq!(ids(&order), vec![above, child, normal, overlay]);
        order.set_layer(normal, DrawLayer::CONTENT);
        assert_eq!(ids(&order), vec![normal, above, child, overlay]);
        order.remove(above);
        assert_eq!(
            ids(&order),
            vec![normal, child, overlay],
            "an orphan never jumps over overlays"
        );
    }

    #[test]
    fn above_windows_raise_in_sequence_even_after_an_explicit_z_request() {
        let a = ComponentId(Uuid::from_u128(1));
        let b = ComponentId(Uuid::from_u128(2));
        let mut order = DrawOrder::new();
        order.insert_top(a, DrawLayer::ABOVE);
        order.insert_top(b, DrawLayer::ABOVE);
        order.set_z(a, i32::MIN);
        order.set_z(b, i32::MAX);
        order.raise(a);
        assert_eq!(
            order
                .ordered()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec![b, a]
        );
    }

    #[test]
    fn z_reorders_windows_but_never_crosses_compositor_barriers_or_layers() {
        let ids = (1..=5)
            .map(|n| ComponentId(Uuid::from_u128(n)))
            .collect::<Vec<_>>();
        let mut order = DrawOrder::new();
        for id in &ids {
            order.insert_top(*id, DrawLayer::CONTENT);
        }
        // Third entry is compositor-marked: it is never registered as a window.
        for (id, z) in [(ids[0], 9), (ids[1], -9), (ids[3], i32::MAX), (ids[4], 0)] {
            order.set_z(id, z);
        }
        let ordered = || {
            order
                .ordered()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ordered(), vec![ids[1], ids[0], ids[2], ids[4], ids[3]]);
        order.insert_top(ids[0], DrawLayer(-50));
        assert_eq!(
            order.ordered()[0].0,
            ids[0],
            "z never promotes out of its layer"
        );
        order.remove(ids[0]);
        assert!(!order.z.contains_key(&ids[0]));
    }
}
