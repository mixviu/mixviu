// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Smithay Output + PhysicalProperties from connector info / EDID identity /
//! connector.kind orientation. (Ex wire.rs `new()` step 7.)
//! P1 default: with no readable EDID, properties match the original
//! hardcoded "Native"/"Monitor"/"Unknown" exactly.

use crate::edid::identity::MonitorIdentity;
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::utils::{Size, Transform};

pub fn create(
    info: &impl crate::connector::select::ConnectorInfo,
    identity: &MonitorIdentity,
) -> Output {
    let (size_x, size_y) = info.size().unwrap_or((0, 0));
    Output::new(
        // Output NAME is the canonical DRM connector name (`eDP-1`, `HDMI-A-1`, …)
        // via `Interface::as_str()` — the SAME string the kernel and libinput use,
        // so `Device::output_name()` (a touchscreen's associated output) matches an
        // output by `name()`. It is unique per output (label / debug id / touch
        // routing). Saved preference identity uses the EDID properties below plus
        // this connector name; runtime routing uses the name alone.
        crate::connector::select::connector_name(info),
        PhysicalProperties {
            size: Size::new(size_x as i32, size_y as i32),
            subpixel: Subpixel::Unknown,
            make: identity.make.clone(),
            model: identity.model.clone(),
            serial_number: identity.serial.clone(),
        },
    )
}

/// Apply the initial output state as the original did (preferred mode,
/// origin position), plus an optional panel-orientation transform from
/// `connector.kind`, at viud's startup scale.
pub fn apply_initial_state(
    output: &Output,
    mode: Mode,
    orientation: Option<Transform>,
    position: (i32, i32),
    scale: Scale,
) {
    output.set_preferred(mode);
    output.change_current_state(
        Some(mode),
        orientation,
        Some(scale),
        Some(position.into()),
    );
}
