// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Session binding shared by native consumers. Explicit environment values
//! win; the package session authority defaults to this machine's hostname.
use crate::{Binding, Diagnostic};

// Shared with the Mix binding helper. The module returns one bare profile name.
pub const DEFAULT_PROFILE: &str = include_str!("../mix/default-profile.mix")
    .split_at("return ".len())
    .1
    .trim_ascii();

pub fn profile() -> Result<String, Diagnostic> {
    match std::env::var("MIX_SETTINGS_PROFILE") {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_PROFILE.to_owned()),
        Err(error) => Err(Diagnostic::new(
            "invalid_session_binding",
            "MIX_SETTINGS_PROFILE",
            error.to_string(),
        )),
    }
}

/// Instance for Viu applications: app override, settings override, then hostname.
pub fn app_instance() -> Result<String, Diagnostic> {
    match std::env::var("MIX_INSTANCE") {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => settings_instance(),
        Err(error) => Err(Diagnostic::new(
            "invalid_session_binding",
            "MIX_INSTANCE",
            error.to_string(),
        )),
    }
}

fn settings_instance() -> Result<String, Diagnostic> {
    let instance = match std::env::var("MIX_SETTINGS_INSTANCE") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map_err(|error| {
                Diagnostic::new("missing_session_binding", "instance", error.to_string())
            })?
            .trim()
            .to_owned(),
        Err(error) => {
            return Err(Diagnostic::new(
                "invalid_session_binding",
                "MIX_SETTINGS_INSTANCE",
                error.to_string(),
            ));
        }
    };
    Ok(instance)
}

pub fn binding() -> Result<Binding, Diagnostic> {
    let binding = Binding {
        instance: settings_instance()?,
        profile: profile()?,
    };
    binding.validate()?;
    Ok(binding)
}

#[cfg(test)]
mod tests {
    /// Rust slices this out of the Mix module, so an edit there shows here.
    #[test]
    fn the_shared_default_profile_is_a_bare_name() {
        assert_eq!(super::DEFAULT_PROFILE, "default");
    }
}
