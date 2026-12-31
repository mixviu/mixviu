// SPDX-License-Identifier: MIT OR Apache-2.0
//! Prepare a private candidate. Only publish it after the whole pass succeeds.
//! The store keeps the instantiated rows with the authored tree, so changing
//! the look never evaluates an item expression again.

use crate::lengths::Lengths;
use crate::templates::PreparedLists;
use scene::{Diagnostic, Node, ResolvedScene};
use serde_json::{Value, json};

#[cfg(test)]
thread_local! {
    pub(crate) static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextScale {
    /// Spans apply the user's scale at shaping time.
    App,
    /// The panel applies interface size to ordinary text at layout time.
    /// Design-sized text already includes it. Grow only by the user's scale.
    Panel(f32),
}

impl TextScale {
    fn apply(self, node: &mut Node) {
        let Self::Panel(scale) = self else { return };
        if scale == 1.0 || node.ports.get("__design_size") != Some(&Value::Bool(true)) {
            return;
        }
        for port in ["size", "line_height", "height"] {
            if let Some(value) = node.ports.get_mut(port)
                && let Some(number) = value.as_f64()
            {
                *value = json!(number * f64::from(scale));
            }
        }
    }
}

/// A palette change can reuse resolved geometry but still change asset
/// precedence. Ask the host for images only after all sizes have succeeded.
pub fn prepare<A>(
    tree: &mut ResolvedScene,
    lists: &mut PreparedLists,
    lengths: &Lengths,
    text: TextScale,
    images: impl FnOnce(&ResolvedScene, &PreparedLists) -> A,
) -> Result<A, Diagnostic> {
    let resolve = |(id, node): (&String, &mut Node)| {
        lengths.node(id, node)?;
        text.apply(node);
        Ok::<_, Diagnostic>(())
    };
    tree.nodes.iter_mut().try_for_each(resolve)?;
    if let Some(window) = &mut tree.window {
        lengths.window(window)?;
    }
    for list in lists.values_mut() {
        for nodes in list.instances.values_mut() {
            nodes.iter_mut().try_for_each(resolve)?;
        }
    }
    #[cfg(test)]
    PASSES.set(PASSES.get() + 1);
    Ok(images(tree, lists))
}
