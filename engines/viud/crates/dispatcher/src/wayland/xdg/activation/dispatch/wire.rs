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
    use protocols::xdg::activation::request::ActivationGrant;
    use std::time::Duration;

    // Correlation reads ActivationLog clones, so retiring a token here
    // leaves existing surface and placeholder data intact.
    activation_state(dispatch).retain_tokens(|_, data| {
        let launch = data
            .user_data
            .get::<ActivationGrant>()
            .filter(|grant| grant.launch.is_some());
        let age_limit = if launch.is_some() {
            policy::window::ACTIVATION_MAX_AGE
        } else {
            Duration::from_secs(600)
        };
        data.timestamp.elapsed() <= age_limit
    });
}
