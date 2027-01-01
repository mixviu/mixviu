// SPDX-License-Identifier: MIT OR Apache-2.0
//! Prepare a private candidate. Only publish it after the whole pass succeeds.
//! The store keeps the instantiated rows with the authored tree, so changing
//! the look never evaluates an item expression again.

use crate::lengths::Lengths;
use crate::templates::PreparedLists;
use scene::{Diagnostic, Node, ResolvedScene};
use serde_json::{Value, json};
use std::borrow::Cow;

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
        // The resolved body size already contains both interface and text scale.
        if scale == 1.0
            || node.ports.get("__design_size") != Some(&Value::Bool(true))
            || node.ports.get("__design_body_size") == Some(&Value::Bool(true))
        {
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

/// The panel store instantiates rows at ingress. Apps can do that here.
/// Keep the unscaled instances so later looks need no binding evaluation.
pub enum Rows<'a> {
    Instantiate(&'a ResolvedScene),
    Checked(&'a PreparedLists),
}

pub struct Prepared<'a, A> {
    pub authored: Cow<'a, PreparedLists>,
    pub lists: PreparedLists,
    pub images: A,
}

/// Resolve a private drawing tree. Ask for images only after document,
/// window and every row have passed validation.
pub fn prepare<'a, A>(
    tree: &mut ResolvedScene,
    rows: Rows<'a>,
    lengths: &Lengths,
    text: TextScale,
    images: impl FnOnce(&ResolvedScene, &PreparedLists) -> A,
) -> Result<Prepared<'a, A>, Diagnostic> {
    let authored = match rows {
        Rows::Instantiate(source) => Cow::Owned(crate::templates::prepare_lists(source)?),
        Rows::Checked(lists) => Cow::Borrowed(lists),
    };
    let mut lists = authored.as_ref().clone();
    let resolve = |id: &str, node: &mut Node| {
        lengths.node(id, node)?;
        text.apply(node);
        Ok::<_, Diagnostic>(())
    };
    for (id, node) in &mut tree.nodes {
        resolve(id, node)?;
    }
    if let Some(window) = &mut tree.window {
        lengths.window(window)?;
    }
    for list in lists.values_mut() {
        for nodes in list.instances.values_mut() {
            for (id, node) in nodes {
                resolve(id, node)?;
                if let Rows::Instantiate(source) = rows {
                    crate::templates::validate_instance(source, id, node)?;
                }
            }
        }
    }
    #[cfg(test)]
    PASSES.set(PASSES.get() + 1);
    Ok(Prepared {
        images: images(tree, &lists),
        authored,
        lists,
    })
}
