// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::state::Dispatch;
use smithay::wayland::xdg_activation::XdgActivationState;

pub use protocols::xdg::activation::request::{
    ActivationDetails, ActivationLog, activations, request_activation,
};

pub fn activation_state(dispatch: &mut Dispatch) -> &mut XdgActivationState {
    &mut dispatch.xdg_activation.xdg_activation
}

pub(crate) fn prune_tokens(dispatch: &mut Dispatch) {
    use protocols::xdg::activation::request::{ActivationGrant, refused};
    use std::time::Duration;

    // Correlation reads ActivationLog clones, so retiring a token here
    // leaves existing surface and placeholder data intact.
    activation_state(dispatch).retain_tokens(|_, data| {
        let launch = data.user_data.get::<ActivationGrant>().filter(|grant| grant.launch.is_some());
        if let Some(grant) = launch {
            if data.timestamp.elapsed() <= policy::window::ACTIVATION_MAX_AGE {
                return true;
            }
            if !grant.presented() {
                refused("unused_launch_token");
            }
            return false;
        }
        data.timestamp.elapsed() <= Duration::from_secs(600)
    });
}
