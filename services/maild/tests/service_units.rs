// SPDX-License-Identifier: MIT OR Apache-2.0
#[test]
fn uploads_reach_blobd_through_a_staging_directory() {
    let layout = include_str!("../../../share/layout/host.tmpfiles.conf");
    for row in [
        "d @{var}/blobd 0710 blobd blob -",
        "d @{var}/blobd/blobs 2750 blobd blob -",
        "d @{var}/maild-stage 2750 maild blob -",
    ] {
        assert!(layout.lines().any(|line| line == row), "{row}");
    }
    assert!(
        include_str!("../units/sysusers.conf")
            .lines()
            .any(|line| line == "m maild blob")
    );
    for (unit, directory) in [
        (include_str!("../units/maild.service"), "@{var}/maild-stage"),
        (
            include_str!("../units/maild@.service"),
            "@{var}/maild-stage/%i",
        ),
    ] {
        // Optional in both places: mail starts on a host without the row.
        for line in [
            format!("ReadWritePaths=-{directory}"),
            format!("Environment=MAILD_STAGE_DIRECTORY={directory}"),
            format!("ExecStartPre=-/usr/bin/find {directory} -maxdepth 1 -type f -delete"),
        ] {
            assert!(unit.lines().any(|found| found == line), "{line}");
        }
    }
}

#[test]
fn config_binds_keep_capability_until_host_activation_is_configured() {
    for unit in [
        include_str!("../units/maild.service"),
        include_str!("../units/maild@.service"),
    ] {
        assert!(
            unit.lines()
                .any(|s| s == "CapabilityBoundingSet=CAP_NET_BIND_SERVICE")
        );
        assert!(
            unit.lines()
                .any(|s| s == "AmbientCapabilities=CAP_NET_BIND_SERVICE")
        );
    }
    for (protocol, unit) in [
        ("smtp", include_str!("../units/maild-smtp@.socket")),
        (
            "submissions",
            include_str!("../units/maild-submissions@.socket"),
        ),
        ("imaps", include_str!("../units/maild-imaps@.socket")),
        ("jmap", include_str!("../units/maild-jmap@.socket")),
    ] {
        assert!(unit.lines().any(|s| s == "Service=maild@%i.service"));
        assert!(
            unit.lines()
                .any(|s| s == format!("FileDescriptorName={protocol}"))
        );
        assert!(
            !unit.lines().any(|s| s.starts_with("ListenStream=")),
            "host must choose its configured addresses"
        );
    }
}
