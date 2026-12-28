// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use serde_json::{from_str, json, to_value};

use crate::{fake::FakeProvider, *};

fn step() -> Step<'static> {
    Step {
        deadline: Instant::now() + Duration::from_secs(5),
        cancelled: &|| false,
    }
}

fn path(bytes: &[u8]) -> BytePath {
    BytePath::new(bytes.to_vec()).unwrap()
}

fn endpoint() -> Endpoint {
    Endpoint {
        host: "files.example.org".into(),
        port: 21,
        user: "viewer".into(),
    }
}

fn browse(provider: &dyn Provider) -> Box<dyn Session> {
    let ConnectOutcome::Connected(session) = provider
        .connect(
            &ConnectRequest {
                endpoint: &endpoint(),
                role: SessionRole::Browse,
                auth: &AuthSelection {
                    kind: CredentialKind::Password,
                    profile_ref: None,
                },
                credential: None,
                trust: Some(&TrustHandle("current-pin".into())),
            },
            &step(),
        )
        .unwrap()
    else {
        panic!("the current pin should permit a browse session");
    };
    session
}

#[test]
fn registry_is_generic_and_caps_are_effective() {
    let mut registry = Registry::default();
    assert!(registry.providers().next().is_none());
    for scheme in ["r1", "example-protocol"] {
        registry
            .register(Box::new(FakeProvider::new(scheme)))
            .unwrap();
        let mut session = browse(registry.get(scheme).unwrap());
        assert_eq!(session.identity().scheme, scheme);
        assert_eq!(session.identity().role, SessionRole::Browse);
        let caps = to_value(session.capabilities()).unwrap();
        assert_eq!(caps.as_object().unwrap().len(), 18);
        assert_eq!(caps["no_clobber_rename"], true);
        assert_eq!(caps["download_resume"], true);
        assert_eq!(caps["upload_resume"], false);
        assert_eq!(caps["connection_sharing"], false);
        assert!(
            !session
                .capabilities_at(&path(b"/"), &step())
                .unwrap()
                .delete
        );
    }
    assert_eq!(
        registry.providers().map(|p| p.scheme).collect::<Vec<_>>(),
        ["example-protocol", "r1"]
    );
    assert_eq!(
        registry.register(Box::new(FakeProvider::new("r1"))),
        Err(ErrorCode::Conflict)
    );
    assert_eq!(
        registry.register(Box::new(FakeProvider::new("R1"))),
        Err(ErrorCode::Argument)
    );
    assert!(matches!(
        registry.get("unregistered"),
        Err(ErrorCode::UnknownScheme)
    ));
}

#[test]
fn validates_the_byte_union_before_interpreting_path_segments() {
    assert_eq!(
        to_value(from_str::<BytePath>(r#"{"b64":"L3ZpZGVv"}"#).unwrap()).unwrap(),
        json!({"utf8":"/video"}),
    );
    let raw: BytePath = from_str(r#"{"b64":"L3ZpZGVvL/8="}"#).unwrap();
    assert_eq!(raw.as_bytes(), b"/video/\xff");
    assert_eq!(to_value(raw).unwrap(), json!({"b64":"L3ZpZGVvL/8="}));
    let name = ByteName::new(b" \t\r\n ".to_vec()).unwrap();
    assert_eq!(to_value(name).unwrap(), json!({"utf8":" \t\r\n "}));
    for malformed in [
        r#"{}"#,
        r#"{"utf8":"/a","b64":"L2E="}"#,
        r#"{"utf8":"/a","utf8":"/b"}"#,
        r#"{"utf8":"relative"}"#,
        r#"{"utf8":"/a/./b"}"#,
        r#"{"utf8":"/a/../b"}"#,
        r#"{"utf8":"/a/"}"#,
        r#"{"utf8":"/a//b"}"#,
        r#"{"utf8":"/a\u0000"}"#,
        r#"{"b64":"L2EvLi4vYg=="}"#,
        r#"{"b64":"L2E"}"#,
        r#"{"b64":"L3ZpZGVvL_8="}"#,
        r#"{"b64":"L2F="}"#,
    ] {
        assert!(
            from_str::<BytePath>(malformed).is_err(),
            "accepted {malformed}"
        );
    }
    assert!(from_str::<ByteName>(r#"{"b64":"L2E="}"#).is_err());
    assert_eq!(ByteString::new(vec![b'x'; 4097]), Err(ErrorCode::Argument));
}

#[test]
fn byte_names_survive_listing_stat_and_rename() {
    let provider = FakeProvider::new("r1");
    let mut session = browse(&provider);
    let step = step();
    let start = path(b"/video");
    let source = path(b"/video/\xff");
    let target = path(b"/video/\xfe ");
    let budget = PageBudget {
        entries: 200,
        encoded_bytes: 256 * 1024,
    };
    let page = session
        .list(&start, &step)
        .unwrap()
        .next_page(budget, &step)
        .unwrap();
    assert_eq!(page.entries[0].name.as_bytes(), b"\xff");
    assert_eq!(
        to_value(&page.entries[0].name).unwrap(),
        json!({"b64":"/w=="})
    );
    let meta = session.stat(&source, &step).unwrap();
    assert_eq!(page.entries[0].meta, meta);
    assert_eq!(
        session
            .rename(&source, &target, RenameMode::NoClobber, &step)
            .unwrap(),
        RenameOutcome::Renamed
    );
    assert_eq!(session.stat(&source, &step), Err(ErrorCode::NotFound));
    assert_eq!(session.stat(&target, &step).unwrap(), meta);
    let page = session
        .list(&start, &step)
        .unwrap()
        .next_page(budget, &step)
        .unwrap();
    assert_eq!(page.entries[0].name.as_bytes(), b"\xfe ");
    assert_eq!(
        session
            .rename(&target, &target, RenameMode::NoClobber, &step)
            .unwrap(),
        RenameOutcome::TargetExists
    );
    assert_eq!(session.delete(&start, &step), Err(ErrorCode::NotEmpty));
    session.delete(&target, &step).unwrap();
    session.delete(&start, &step).unwrap();
    session.close(&step).unwrap();
}

#[test]
fn stat_failures_only_prove_absence_with_not_found() {
    let mut session = browse(&FakeProvider::new("r1"));
    for (name, expected, absent) in [
        ("/missing", ErrorCode::NotFound, true),
        ("/refused", ErrorCode::RemoteRefused, false),
        ("/denied", ErrorCode::Permission, false),
        ("/broken", ErrorCode::Protocol, false),
    ] {
        let code = session.stat(&path(name.as_bytes()), &step()).unwrap_err();
        assert_eq!(code, expected);
        assert_eq!(code.proves_absence(), absent);
    }
    assert_eq!(
        to_value(ErrorCode::RemoteRefused).unwrap(),
        "REMOTE_REFUSED"
    );
    assert_eq!(to_value(ErrorCode::Io).unwrap(), "IO");
}

#[test]
fn one_enumeration_obeys_both_page_budgets_and_rejects_oversized_entry() {
    let provider = FakeProvider::new("r1");
    let mut session = browse(&provider);
    let step = step();
    session.mkdir(&path(b"/video/first"), &step).unwrap();
    session.mkdir(&path(b"/video/second"), &step).unwrap();
    let mut listing = session.list(&path(b"/video"), &step).unwrap();
    let one = PageBudget {
        entries: 1,
        encoded_bytes: 4096,
    };
    let first = listing.next_page(one, &step).unwrap();
    assert!(first.more);
    assert_eq!(first.entries[0].name.as_bytes(), b"first");
    let zero = PageBudget {
        entries: 200,
        encoded_bytes: 1,
    };
    assert!(matches!(
        listing.next_page(zero, &step),
        Err(ErrorCode::Protocol)
    ));
    let constrained = PageBudget {
        entries: 200,
        encoded_bytes: serde_json::to_vec(&first.entries[0]).unwrap().len() + 1,
    };
    let second = listing.next_page(constrained, &step).unwrap();
    assert!(second.more);
    assert_eq!(second.entries.len(), 1);
    assert_eq!(second.entries[0].name.as_bytes(), b"second");
    let last = listing.next_page(one, &step).unwrap();
    assert!(!last.more);
    assert_eq!(last.entries[0].name.as_bytes(), b"\xff");
    assert_eq!(provider.listings.load(Ordering::Relaxed), 1);
}

#[test]
fn connect_questions_are_typed_and_review_cannot_log_in() {
    let provider = FakeProvider::new("r1");
    let endpoint = endpoint();
    let old = TrustHandle("old-pin".into());
    let auth = AuthSelection {
        kind: CredentialKind::Password,
        profile_ref: None,
    };
    let mut request = ConnectRequest {
        endpoint: &endpoint,
        role: SessionRole::Browse,
        auth: &auth,
        credential: None,
        trust: Some(&old),
    };
    assert!(matches!(
        provider.connect(&request, &step()),
        Err(ErrorCode::TrustChanged)
    ));
    let evidence = provider
        .review(
            &ReviewRequest {
                host: &endpoint.host,
                port: endpoint.port,
                trust: &old,
            },
            &step(),
        )
        .unwrap();
    assert_ne!(
        evidence.old.fingerprint_sha256,
        evidence.new.identity.fingerprint_sha256
    );
    assert!(evidence.new.acceptable());
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 0);
    assert!(
        !CertificateCheck {
            signature_ok: false,
            ..evidence.new.clone()
        }
        .acceptable()
    );
    assert!(
        !CertificateCheck {
            dates_ok: false,
            ..evidence.new
        }
        .acceptable()
    );

    request.trust = None;
    let ConnectOutcome::Waiting {
        challenge: TrustChallenge::CertificatePin(_),
        pending,
    } = provider.connect(&request, &step()).unwrap()
    else {
        panic!("expected a certificate challenge")
    };
    drop(pending);
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 0);

    let ssh_auth = AuthSelection {
        kind: CredentialKind::AgentKey,
        profile_ref: None,
    };
    let request = ConnectRequest {
        auth: &ssh_auth,
        ..request
    };
    let ConnectOutcome::Waiting {
        challenge: TrustChallenge::HostKey { .. },
        pending,
    } = provider.connect(&request, &step()).unwrap()
    else {
        panic!("expected a host-key challenge")
    };
    pending.accept(&step()).unwrap().close(&step()).unwrap();
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 1);
}

#[test]
fn file_bytes_move_through_native_io_and_completion_is_metadata_only() {
    let mut session = browse(&FakeProvider::new("r1"));
    let step = step();
    let mut sink = Vec::new();
    let source = path(b"/video/\xff");
    let read = session
        .read(&source, ReadExtent::OffsetToEof(8), &mut sink, &step)
        .unwrap();
    assert_eq!(sink, b"file payload");
    assert_eq!(read, ReadCompletion { bytes: 12 });
    let target = path(b"/video/target.fixture.part");
    let write = session
        .write_temporary(&target, &mut sink.as_slice(), &step)
        .unwrap();
    assert_eq!(write.bytes, read.bytes);
    assert_eq!(
        to_value(write.temporary).unwrap(),
        json!({
            "type": "file", "size": "12", "mtime_utc": null, "mode": null,
            "uid": null, "gid": null, "link_target": null,
        })
    );
    assert_eq!(
        session.write_temporary(&target, &mut &b"new bytes"[..], &step),
        Err(ErrorCode::Exists),
    );
}

#[test]
fn cancelled_or_expired_steps_fail_before_mutation() {
    let mut session = browse(&FakeProvider::new("r1"));
    let target = path(b"/video/dir");
    let cancelled = Step {
        cancelled: &|| true,
        ..step()
    };
    assert_eq!(
        session.mkdir(&target, &cancelled),
        Err(ErrorCode::Cancelled)
    );
    let expired = Step {
        deadline: Instant::now(),
        ..step()
    };
    assert_eq!(session.mkdir(&target, &expired), Err(ErrorCode::Timeout));
    assert_eq!(session.stat(&target, &step()), Err(ErrorCode::NotFound));
}
