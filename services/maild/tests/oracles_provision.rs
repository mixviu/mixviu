// SPDX-License-Identifier: MIT OR Apache-2.0

#[test]
fn provisioned_oracles_compile_and_rfc_fixture_parses() {
    let _ = std::mem::size_of::<mailcraft_dav::Collection>();
    let _stand_in = mailcraft_jmap::standin::StandIn::new();
    let _: mailcraft_jmap_types::Request =
        serde_json::from_str(include_str!("fixtures/rfc/rfc8620-3.3.1-l961.json"))
            .expect("RFC 8620 section 3.3.1 request fixture must parse");
}
