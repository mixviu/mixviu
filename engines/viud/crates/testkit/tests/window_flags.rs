// SPDX-License-Identifier: MIT OR Apache-2.0
use comp_model::request::{ExpectPlacement, PlacementKind};
use policy::workspaces::{DefaultOutput, WorkspaceTarget};
use surfaces::StackBand;
use testkit::Harness;

#[test]
fn hints_keep_placement_and_snapshot_above_while_restore_is_independent() {
    let mut h = Harness::new();
    h.wire.inner.comp.default_output = Some(DefaultOutput {
        key: "o_test".into(),
        name: "test".into(),
    });
    h.wire.inner.comp.expected.admit(ExpectPlacement {
        token: None,
        pid: None,
        app_id: Some("flags".into()),
        workspace: Some(1),
        placement: Some(PlacementKind::Maximized),
        output: None,
        ttl_ms: 15000,
        geometry: None,
        ordinal: None,
        band: Some(StackBand::Above),
        all_workspaces: Some(true),
        restore: Some(true),
        skip_tasks: Some(true),
        no_focus_on_map: Some(true),
    });
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id("flags".into());
    h.client.commit(&surface);
    h.roundtrip();
    let handle = h.handle_of(&surface);
    let record = h.record(&handle).unwrap();
    assert_eq!(record.band(), StackBand::Above);
    assert!(
        record.all_workspaces()
            && record.restore()
            && record.skip_tasks()
            && record.no_focus_on_map()
    );
    h.client.attach(&surface, 800, 600);
    h.roundtrip();
    h.tick_frame();
    let id = h.record(&handle).unwrap().id();
    assert!(h.comp().placement(id).maximized());
    for ws in 1..=4 {
        let comp = &mut h.wire.inner.comp;
        comp.workspaces
            .switch(
                &comp.registry,
                comp.default_output.as_ref(),
                None,
                WorkspaceTarget::Index(ws),
                false,
                None,
            )
            .unwrap();
        assert!(!h.comp().hidden(&handle));
        assert!(policy::workspaces::presentable(
            h.record(&handle).unwrap(),
            ws
        ));
        assert_eq!(h.comp().registry.workspace_window_counts(4), vec![1; 4]);
        assert!(h.comp().placement(id).maximized());
    }
    let capture = |h: &Harness| {
        policy_host::remember::capture_windows(
            &h.wire.inner.comp,
            vec![&h.wire.inner.space, &h.wire.inner.other_space],
            &[],
            |_| false,
        )
    };
    let saved = capture(&h);
    assert_eq!(saved["flags"][0]["band"], "above");
    assert_eq!(saved["flags"][0]["all_workspaces"], true);
    assert_eq!(saved["flags"][0]["placement"], "maximized");
    h.wire.inner.comp.registry.set_restore(id, false).unwrap();
    assert!(capture(&h).get("flags").is_none());
    // Sending to the window's stamped workspace also clears sticky.
    let comp = &mut h.wire.inner.comp;
    comp.workspaces
        .move_window(
            &mut comp.registry,
            comp.default_output.as_ref(),
            id,
            WorkspaceTarget::Index(1),
            None,
        )
        .unwrap();
    assert!(!h.record(&handle).unwrap().all_workspaces());
    assert!(h.comp().hidden(&handle));
}
