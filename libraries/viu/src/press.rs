// SPDX-License-Identifier: MIT OR Apache-2.0
//! Pointer ownership for the two scene hosts. Record the paint tree only on
//! button edges or while a press is held. Keyboard and accessibility stay with egui.
use egui::{Id, LayerId, PointerButton, Pos2, Rect, Ui};
use scene::Node;
use std::collections::HashMap;

#[cfg(feature = "test-support")]
thread_local! {
    static WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// Recorded nodes and owner searches on this test thread.
#[cfg(feature = "test-support")]
pub fn take_work() -> (usize, usize) {
    WORK.take()
}

pub fn non_pointer_click(response: &egui::Response) -> bool {
    response
        .flags
        .contains(egui::response::Flags::FAKE_PRIMARY_CLICKED)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Click,
    Press,
    Context,
}

pub struct Activation<T> {
    pub target: T,
    pub kind: Kind,
    pub pos: Pos2,
    pub id: Id,
}

struct Hit<T> {
    parent: Option<usize>,
    id: Id,
    target: T,
    layer: LayerId,
    rect: Rect,
    enabled: bool,
    primary: bool,
    secondary: bool,
    early: bool,
    list: bool,
    cell: bool,
    native: bool,
}

struct Edge {
    pos: Pos2,
    button: PointerButton,
    down: bool,
    click: bool,
    long: bool,
}

pub struct Presses<T> {
    held: [Option<Id>; 2],
    edges: Vec<Edge>,
    hits: Vec<Hit<T>>,
    bars: Vec<Rect>,
}

impl<T> Default for Presses<T> {
    fn default() -> Self {
        Self {
            held: [None; 2],
            edges: Vec::new(),
            hits: Vec::new(),
            bars: Vec::new(),
        }
    }
}

impl<T: Clone> Presses<T> {
    pub fn begin(&mut self, ui: &Ui) {
        use PointerButton::{Primary, Secondary};
        ui.input(|i| {
            for (slot, button) in self.held.iter_mut().zip([Primary, Secondary]) {
                if slot.is_some()
                    && !i.pointer.button_down(button)
                    && !i.pointer.button_released(button)
                {
                    *slot = None;
                }
            }
            for event in &i.events {
                if let egui::Event::PointerButton {
                    pos,
                    button: button @ (Primary | Secondary),
                    pressed,
                    ..
                } = event
                {
                    self.edges.push(Edge {
                        pos: *pos,
                        button: *button,
                        down: *pressed,
                        click: i.pointer.button_clicked(*button),
                        long: false,
                    });
                }
            }
        });
        if ui
            .ctx()
            .viewport(|v| v.interact_widgets.long_touched.is_some())
            && let Some(pos) = ui.ctx().pointer_interact_pos()
        {
            self.edges.push(Edge {
                pos,
                button: Secondary,
                down: false,
                click: true,
                long: true,
            });
        }
    }

    pub fn active(&self) -> bool {
        !self.edges.is_empty() || self.held != [None; 2]
    }

    /// Hosts visit parents before children. The inline host fills in the
    /// bounds on return, once the layout is known.
    pub fn push(
        &mut self,
        parent: Option<usize>,
        id: Id,
        target: T,
        node: &Node,
        cell: bool,
    ) -> usize {
        #[cfg(feature = "test-support")]
        WORK.set((WORK.get().0 + 1, WORK.get().1));
        let index = self.hits.len();
        self.hits.push(Hit {
            parent,
            id,
            target,
            layer: LayerId::background(),
            rect: Rect::NOTHING,
            enabled: node.ports.get("enabled") != Some(&serde_json::Value::Bool(false)),
            primary: node.ports.contains_key("on_click"),
            secondary: crate::native_menu::owns_context(node),
            early: node.ports.get("activate_on_press") == Some(&serde_json::Value::Bool(true)),
            list: !cell && node.family == "list",
            cell,
            native: matches!(node.family.as_str(), "field" | "toggle" | "control"),
        });
        index
    }

    pub fn place(&mut self, index: usize, ui: &Ui, rect: Rect) {
        let hit = &mut self.hits[index];
        hit.layer = ui.layer_id();
        hit.enabled &= ui.is_enabled();
        hit.rect = ui
            .ctx()
            .layer_transform_to_global(hit.layer)
            .unwrap_or_default()
            .mul_rect(rect.intersect(ui.clip_rect()));
    }

    pub fn bar(&mut self, rect: Rect) {
        self.bars.push(rect);
    }

    fn owner(
        &self,
        ui: &Ui,
        edge: &Edge,
        layers: &HashMap<LayerId, usize>,
    ) -> Option<(usize, bool)> {
        #[cfg(feature = "test-support")]
        WORK.set((WORK.get().0, WORK.get().1 + 1));
        let pos = edge.pos;
        if self.bars.iter().any(|r| r.contains(pos))
            || ui.ctx().layer_id_at(pos) != Some(ui.layer_id())
        {
            return None;
        }
        let (mut at, _) = self
            .hits
            .iter()
            .enumerate()
            .filter(|(_, hit)| hit.rect.is_positive() && hit.rect.contains(pos))
            // max_by_key keeps the last equal entry, i.e. paint order.
            .max_by_key(|(_, hit)| layers.get(&hit.layer).copied())?;
        let mut child_early = false;
        loop {
            let hit = &self.hits[at];
            if !hit.enabled {
                return None;
            }
            if edge.button == PointerButton::Primary {
                if hit.list || hit.native {
                    return None;
                }
                if hit.primary {
                    return Some((at, hit.early || hit.cell && child_early));
                }
            } else if hit.secondary {
                return Some((at, false));
            }
            child_early = hit.early;
            at = hit.parent?;
        }
    }

    pub fn finish(&mut self, ui: &Ui) -> Vec<Activation<T>> {
        if !self.active() {
            return Vec::new();
        }
        // A missing frame ends the instance's lifetime. Reusing its item
        // ID later must not revive a press, even at the same position.
        for slot in &mut self.held {
            if let Some(id) = *slot
                && !self.hits.iter().any(|hit| hit.id == id)
            {
                *slot = None;
            }
        }
        if self.edges.is_empty() {
            self.hits.clear();
            self.bars.clear();
            return Vec::new();
        }
        let layers = ui
            .ctx()
            .memory(|m| m.layer_ids().enumerate().map(|(i, l)| (l, i)).collect());
        let mut out = Vec::new();
        for edge in &self.edges {
            let primary = edge.button == PointerButton::Primary;
            let slot = usize::from(!primary);
            let owner = self.owner(ui, edge, &layers);
            let previous = self.held[slot].take();
            let Some((index, early)) = owner else {
                continue;
            };
            let hit = &self.hits[index];
            let kind = if edge.down {
                if !early {
                    self.held[slot] = Some(hit.id);
                    continue;
                }
                Kind::Press
            } else if edge.long {
                Kind::Context
            } else if edge.click && previous == Some(hit.id) {
                if primary { Kind::Click } else { Kind::Context }
            } else {
                continue;
            };
            out.push(Activation {
                target: hit.target.clone(),
                kind,
                pos: edge.pos,
                id: hit.id,
            });
        }
        self.hits.clear();
        self.edges.clear();
        self.bars.clear();
        out
    }
}
