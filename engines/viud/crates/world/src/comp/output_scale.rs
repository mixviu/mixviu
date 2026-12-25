// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use std::collections::BTreeMap;

use dispatcher::state::RedrawReason;
use dispatcher::wayland::{layershell, sessionlock};
use smithay::output::{Output, Scale};
use smithay::utils::Point;

use crate::state::Loop;

pub const HINT: &str = "Use 100, 125, 150, 175, 200, 225, 250, 275 or 300 percent. Reset the key to use the startup scale.";

pub struct OutputScales {
    pub startup: Scale,
    pub requested: BTreeMap<String, u32>,
}

impl Default for OutputScales {
    fn default() -> Self {
        Self {
            startup: Scale::Integer(1),
            requested: BTreeMap::new(),
        }
    }
}

struct StartScale(Scale);

fn configured_scale(percent: u32) -> Option<Scale> {
    ((100..=300).contains(&percent) && percent.is_multiple_of(25))
        .then(|| Scale::Fractional(f64::from(percent) / 100.0))
}

impl OutputScales {
    /// Use the physical connector when KMS is presenting through a reused
    /// offscreen output. Otherwise the Wayland output name is the connector.
    pub fn connector(output: &Output) -> String {
        output
            .user_data()
            .get::<ScaleConnector>()
            .map(|identity| identity.0.clone())
            .unwrap_or_else(|| output.name())
    }

    pub fn apply(&self, output: &Output) -> Result<bool, u32> {
        let current = output.current_scale();
        let data = output.user_data();
        data.insert_if_missing(|| StartScale(current));
        let desired = match self.requested.get(&Self::connector(output)) {
            Some(&percent) => configured_scale(percent).ok_or(percent)?,
            None => data.get::<StartScale>().expect("startup scale").0,
        };
        if desired.fractional_scale() == current.fractional_scale()
            && desired.integer_scale() == current.integer_scale()
        {
            return Ok(false);
        }
        output.change_current_state(None, None, Some(desired), None);
        layershell::dispatch::wire::output_scale_changed(output);
        Ok(true)
    }
}

pub struct ScaleConnector(pub String);

/// Apply one admitted settings snapshot on the compositor thread. Returns the
/// outputs that resized and newly refused settings on mapped connectors.
pub fn apply(lp: &mut Loop, requested: BTreeMap<String, u32>) -> (bool, Vec<(String, u32)>) {
    let space = &lp.inner.space_state().state;
    let agent_output = lp.inner.comp.injection.agent_pointer.and_then(|point| {
        space.outputs().find_map(|output| {
            let geometry = space.output_geometry(output)?;
            geometry
                .to_f64()
                .contains(Point::from(point))
                .then(|| output.clone())
        })
    });
    let previous = std::mem::replace(&mut lp.inner.output_scales.requested, requested);
    let mut changed = false;
    let mut refused = Vec::new();
    for output in lp.inner.space_state().state.outputs() {
        match lp.inner.output_scales.apply(output) {
            Ok(true) => {
                sessionlock::output_scale_changed(&lp.state, output);
                changed = true;
            }
            Err(percent) => {
                let connector = OutputScales::connector(output);
                if previous.get(&connector) != Some(&percent) {
                    refused.push((connector, percent));
                }
            }
            Ok(false) => {}
        }
    }
    if changed {
        if let Some(output) = agent_output
            && let Some(geometry) = lp.inner.space_state().state.output_geometry(&output)
            && let Some((x, y)) = lp.inner.comp.injection.agent_pointer
        {
            let bounds = geometry.to_f64();
            let end = bounds.loc + bounds.size.to_point();
            lp.inner.comp.injection.agent_pointer = Some((
                x.clamp(bounds.loc.x, end.x.next_down()),
                y.clamp(bounds.loc.y, end.y.next_down()),
            ));
        }
        crate::camera::pin::pin(&mut lp.inner);
        let raw = lp.inner.pointer().motion;
        if let Some(mode) = lp.inner.current_output().current_mode() {
            let size = (f64::from(mode.size.w), f64::from(mode.size.h));
            let point =
                super::corners::clamp_to_last_output_pixel(Point::from((raw.x, raw.y)), size);
            super::corners::sample(lp, point, size, (0.0, 0.0));
            super::corners::sample_agent(lp);
        }
        lp.state.fractional.output_scale_changed = true;
        lp.state.force_redraw(RedrawReason::Output);
    }
    (changed, refused)
}
