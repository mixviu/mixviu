// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use smithay::desktop::layer_map_for_output;
use smithay::output::{Mode, Scale};
use testkit::{Harness, client::protocol_id};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
use world::comp::{corners::clamp_to_last_output_pixel, output_scale::OutputScales};

#[test]
fn live_output_scale_keeps_panels_and_pointer_on_the_last_logical_pixel() {
    let mut h = Harness::new();
    let output = h.wire.inner.output.clone();
    output.change_current_state(
        Some(Mode {
            size: (3840, 2160).into(),
            refresh: 60_000,
        }),
        None,
        Some(Scale::Fractional(2.5)),
        None,
    );

    let bottom = h.client.create_surface();
    let panel = h.client.layer(&bottom, "bottom");
    panel.set_anchor(Anchor::Bottom | Anchor::Left | Anchor::Right);
    panel.set_size(0, 30);
    panel.set_exclusive_zone(30);
    let _fractional = h.client.watch_fractional_scale(&bottom);
    let _xdg_output = h.client.watch_logical_output();
    bottom.commit();

    let right = h.client.create_surface();
    let edge = h.client.layer(&right, "right");
    edge.set_anchor(Anchor::Right | Anchor::Top | Anchor::Bottom);
    edge.set_size(30, 0);
    edge.set_exclusive_zone(30);
    right.commit();
    h.roundtrip();
    h.client.attach(&bottom, 1536, 30);
    h.client.attach(&right, 30, 834);
    h.roundtrip();

    assert_eq!(h.client.state.fractional_scales.last(), Some(&300));
    assert_eq!(h.client.state.output_scales.last(), Some(&3));
    assert_eq!(h.client.state.output_sizes.last(), Some(&(1536, 864)));

    let mut settings = OutputScales::default();
    let connector = output.name();
    for (percent, width, height) in [
        (200, 1920, 1080),
        (250, 1536, 864),
        (100, 3840, 2160),
        (125, 3072, 1728),
        (150, 2560, 1440),
        (175, 2195, 1235),
        (225, 1707, 960),
        (275, 1397, 786),
        (300, 1280, 720),
    ] {
        h.client.state.fractional_scales.clear();
        h.client.state.output_scales.clear();
        h.client.state.output_sizes.clear();
        h.client.state.layer_configure_sizes.clear();
        settings.requested.insert(connector.clone(), percent);
        assert_eq!(settings.apply(&output), Ok(true));
        h.roundtrip();
        assert_eq!(
            h.client.state.fractional_scales,
            [percent * 120 / 100],
            "fractional scale at {percent}%"
        );
        assert_eq!(
            h.client.state.output_scales,
            [percent.div_ceil(100) as i32],
            "integer scale at {percent}%"
        );
        assert_eq!(h.client.state.output_sizes, [(width, height)]);
        assert!(
            h.client
                .state
                .layer_configure_sizes
                .contains(&(protocol_id(&panel), width as u32, 30))
        );
        assert!(h.client.state.layer_configure_sizes.contains(&(
            protocol_id(&edge),
            30,
            (height - 30) as u32
        )));
        // An ACK alone leaves the old buffer on screen. Draw the next buffer at
        // the size viud configured before checking the painted geometry.
        h.client.attach(&bottom, width, 30);
        h.client.attach(&right, 30, height - 30);
        h.roundtrip();

        let geometry = h.wire.inner.space.state.output_geometry(&output).unwrap();
        assert_eq!((geometry.size.w, geometry.size.h), (width, height));
        let map = layer_map_for_output(&output);
        let panel = |name| {
            let layer = map
                .layers()
                .find(|layer| layer.namespace() == name)
                .unwrap();
            map.layer_geometry(layer).unwrap()
        };
        let bottom = panel("bottom");
        let right = panel("right");
        assert_eq!(
            (bottom.size.w, bottom.loc.y + bottom.size.h),
            (width, height)
        );
        assert_eq!(right.loc.x + right.size.w, width);
        assert_eq!(right.loc.y + right.size.h, bottom.loc.y);

        let point = clamp_to_last_output_pixel((4000.0, 3000.0).into(), (3840.0, 2160.0));
        let scale = output.current_scale().fractional_scale();
        assert_eq!(
            (
                (point.x / scale).floor() as i32,
                (point.y / scale).floor() as i32
            ),
            (width - 1, height - 1),
            "pointer at {percent}%"
        );
    }

    settings.requested.insert(connector, 130);
    assert_eq!(settings.apply(&output), Err(130));
    assert_eq!(output.current_scale().fractional_scale(), 3.0);
    settings.requested.clear();
    assert_eq!(settings.apply(&output), Ok(true));
    assert_eq!(output.current_scale().fractional_scale(), 2.5);
}
