// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use serde_json::{from_str, json, to_value};

use crate::{
    fake::{FakeCredentialSource, FakePeer, FakeProvider, FakeReply, FakeSsh},
    *,
};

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
                credential: Some(&CredentialHandle("fixture-site".into())),
                trust: Some(&TrustBinding::CertificatePin(
                    FakeProvider::certificate().identity,
                )),
            },
            &FakeCredentialSource::default(),
            &step(),
        )
        .unwrap()
    else {
        panic!("the current pin should permit a browse session");
    };
    session
}

#[test]
fn fake_dead_session_rejects_calls_before_mutation() {
    let provider = FakeProvider::new("r1");
    provider.dead_sessions.store(1, Ordering::Relaxed);
    let mut dead = browse(&provider);
    let source = path(b"/video/\xff");
    let target = path(b"/video/final");
    assert_eq!(
        dead.rename(&source, &target, RenameMode::Plain, &step()),
        Err(ProviderError::Disconnected)
    );
    assert_eq!(
        dead.stat(&source, &step()),
        Err(ProviderError::Disconnected)
    );
    let mut working = browse(&provider);
    assert!(working.stat(&source, &step()).is_ok());
    assert_eq!(working.stat(&target, &step()), Err(ProviderError::NotFound));
}

#[test]
fn plain_rename_can_replace_a_target_created_after_preflight() {
    let mut provider = FakeProvider::new("r1");
    provider.plain_rename_only = true;
    provider.mutation_reply = FakeReply::Lost;
    let mut publisher = browse(&provider);
    let mut other = browse(&provider);
    assert!(!publisher.capabilities().atomic_rename);
    assert!(!publisher.capabilities().no_clobber_rename);
    let temporary = path(b"/video/final.a1b2c3d4.part");
    let target = path(b"/video/final");
    publisher
        .write_temporary(&temporary, &mut &b"upload"[..], &step())
        .unwrap();
    assert_eq!(
        publisher.rename(&temporary, &target, RenameMode::NoClobber, &step()),
        Ok(RenameOutcome::Unsupported)
    );
    assert_eq!(
        publisher.rename(&temporary, &target, RenameMode::AtomicReplace, &step()),
        Ok(RenameOutcome::Unsupported)
    );
    assert_eq!(
        publisher.stat(&target, &step()),
        Err(ProviderError::NotFound)
    );
    other
        .write_temporary(&target, &mut &b"unapproved target"[..], &step())
        .unwrap();
    assert_eq!(
        publisher.rename(&temporary, &target, RenameMode::Plain, &step()),
        Ok(RenameOutcome::Unknown)
    );

    // A fresh session sees the same evidence as a rename without a racer.
    let mut recovery = browse(&provider);
    assert_eq!(
        recovery.stat(&temporary, &step()),
        Err(ProviderError::NotFound)
    );
    let mut bytes = Vec::new();
    recovery
        .read(&target, ReadExtent::Full, &mut bytes, &step())
        .unwrap();
    assert_eq!(bytes, b"upload");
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
        for key in [
            "upload_resume",
            "random_read",
            "range_read",
            "server_copy",
            "posix_modes",
            "posix_ownership",
            "symlinks",
            "server_checksum",
            "locking",
            "change_notify",
            "connection_sharing",
        ] {
            assert_eq!(caps[key], false, "{key}");
        }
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
        Err(ProviderError::Conflict)
    );
    assert_eq!(
        registry.register(Box::new(FakeProvider::new("R1"))),
        Err(ProviderError::Argument)
    );
    assert!(matches!(
        registry.get("unregistered"),
        Err(ProviderError::UnknownScheme)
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
    assert_eq!(
        ByteString::new(vec![b'x'; 4097]),
        Err(ProviderError::Argument)
    );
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
    assert_eq!(page.entries()[0].name.as_bytes(), b"\xff");
    assert_eq!(
        to_value(&page.entries()[0].name).unwrap(),
        json!({"b64":"/w=="})
    );
    let meta = session.stat(&source, &step).unwrap();
    assert_eq!(page.entries()[0].meta, meta);
    assert_eq!(
        session
            .rename(&source, &target, RenameMode::NoClobber, &step)
            .unwrap(),
        RenameOutcome::Renamed
    );
    assert_eq!(session.stat(&source, &step), Err(ProviderError::NotFound));
    assert_eq!(session.stat(&target, &step).unwrap(), meta);
    let page = session
        .list(&start, &step)
        .unwrap()
        .next_page(budget, &step)
        .unwrap();
    assert_eq!(page.entries()[0].name.as_bytes(), b"\xfe ");
    assert_eq!(
        session
            .rename(&target, &target, RenameMode::NoClobber, &step)
            .unwrap(),
        RenameOutcome::TargetExists
    );
    assert_eq!(session.delete(&start, &step), Err(ProviderError::NotEmpty));
    assert_eq!(session.delete(&target, &step), Ok(DeleteOutcome::Deleted));
    assert_eq!(session.delete(&start, &step), Ok(DeleteOutcome::Deleted));
    session.close(&step).unwrap();
}

#[test]
fn stat_failures_only_prove_absence_with_not_found() {
    let mut session = browse(&FakeProvider::new("r1"));
    for (name, expected, absent) in [
        ("/missing", ProviderError::NotFound, true),
        ("/refused", ProviderError::RemoteRefused, false),
        ("/denied", ProviderError::Permission, false),
        ("/broken", ProviderError::Protocol, false),
    ] {
        let code = session.stat(&path(name.as_bytes()), &step()).unwrap_err();
        assert_eq!(code, expected);
        assert_eq!(code.proves_absence(), absent);
    }
    assert_eq!(
        to_value(ProviderError::RemoteRefused).unwrap(),
        "REMOTE_REFUSED"
    );
    assert_eq!(to_value(ProviderError::Io).unwrap(), "IO");
    assert_eq!(
        to_value(ErrorCode::from(ProviderError::Protocol)).unwrap(),
        "PROTOCOL"
    );
    assert_eq!(
        to_value(ErrorCode::PublicationUncertain).unwrap(),
        "PUBLICATION_UNCERTAIN"
    );
    assert_eq!(
        to_value(ErrorCode::OutcomeUnknown).unwrap(),
        "OUTCOME_UNKNOWN"
    );
}

#[test]
fn rename_reports_definite_server_refusals() {
    let mut session = browse(&FakeProvider::new("r1"));
    let target = path(b"/video/target");
    for (source, outcome) in [
        (b"/missing".as_slice(), RenameOutcome::NotFound),
        (b"/denied".as_slice(), RenameOutcome::PermissionDenied),
        (b"/refused".as_slice(), RenameOutcome::Refused),
    ] {
        assert_eq!(
            session.rename(&path(source), &target, RenameMode::NoClobber, &step()),
            Ok(outcome)
        );
    }
    assert_eq!(session.stat(&target, &step()), Err(ProviderError::NotFound));
}

#[test]
fn renaming_a_directory_moves_its_children() {
    let mut session = browse(&FakeProvider::new("r1"));
    let old = path(b"/video");
    let new = path(b"/films");
    let child = path(b"/video/\xff");
    let size = session.stat(&child, &step()).unwrap().size;
    assert_eq!(
        session.rename(
            &old,
            &path(b"/video/inside"),
            RenameMode::NoClobber,
            &step()
        ),
        Ok(RenameOutcome::Refused)
    );
    assert_eq!(
        session.rename(&old, &new, RenameMode::NoClobber, &step()),
        Ok(RenameOutcome::Renamed)
    );
    assert_eq!(session.stat(&child, &step()), Err(ProviderError::NotFound));
    let moved = session.stat(&path(b"/films/\xff"), &step()).unwrap();
    assert_eq!((moved.kind, moved.size), (Some(EntryType::File), size));
}

#[test]
fn plain_rename_publishes_and_replaces_a_file() {
    let mut session = browse(&FakeProvider::new("r1"));
    let target = path(b"/video/final");
    for body in [&b"first"[..], b"second one"] {
        let temporary = path(b"/video/final.fixture.part");
        session
            .write_temporary(&temporary, &mut &*body, &step())
            .unwrap();
        assert_eq!(
            session.rename(&temporary, &target, RenameMode::Plain, &step()),
            Ok(RenameOutcome::Renamed)
        );
        assert_eq!(
            session.stat(&target, &step()).unwrap().size,
            Some(body.len() as u64)
        );
        assert_eq!(
            session.stat(&temporary, &step()),
            Err(ProviderError::NotFound)
        );
    }
}

#[test]
fn renaming_refuses_a_child_path_over_the_limit() {
    let mut session = browse(&FakeProvider::new("r1"));
    let long = path(&[b"/".as_slice(), &[b'a'; 4094]].concat());
    assert_eq!(
        session.rename(&path(b"/video"), &long, RenameMode::Plain, &step()),
        Ok(RenameOutcome::Refused)
    );
    assert!(session.stat(&path(b"/video/\xff"), &step()).is_ok());
}

#[test]
fn file_times_have_one_wire_form() {
    for (seconds, text) in [
        (0, "1970-01-01T00:00:00Z"),
        (1_798_448_400, "2026-12-28T09:00:00Z"),
        (i64::from(u32::MAX), "2106-02-07T06:28:15Z"),
        (-1, "1969-12-31T23:59:59Z"),
    ] {
        let time = UtcTime::from_unix_seconds(seconds).unwrap();
        assert_eq!(time, text.parse().unwrap());
        let meta = Metadata {
            mtime_utc: Some(time),
            ..Metadata::default()
        };
        assert_eq!(to_value(meta).unwrap()["mtime_utc"], text);
    }
    for seconds in [i64::MIN, -62_167_219_201, 253_402_300_800, i64::MAX] {
        assert_eq!(
            UtcTime::from_unix_seconds(seconds),
            Err(ProviderError::Protocol)
        );
    }
}

#[test]
fn certificate_times_require_utc_calendar_values() {
    let valid = "2028-02-29T23:59:59Z";
    assert_eq!(valid.parse::<UtcTime>().unwrap().as_str(), valid);
    for invalid in [
        "2026-07-01T00:00:00+00:00",
        "2026-07-01T00:00:00z",
        "2026-07-01T00:00:00.1Z",
        "2026-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-01-00T00:00:00Z",
        "2026-00-01T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01T00:60:00Z",
        "2026-01-01T00:00:60Z",
    ] {
        assert_eq!(
            invalid.parse::<UtcTime>(),
            Err(ProviderError::Protocol),
            "{invalid}"
        );
    }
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
    assert!(first.more());
    assert_eq!(first.entries()[0].name.as_bytes(), b"first");
    let constrained = PageBudget {
        entries: 200,
        encoded_bytes: serde_json::to_vec(&first.entries()[0]).unwrap().len() + 1,
    };
    let second = listing.next_page(constrained, &step).unwrap();
    assert!(second.more());
    assert_eq!(second.entries().len(), 1);
    assert_eq!(second.entries()[0].name.as_bytes(), b"second");
    let last = listing.next_page(one, &step).unwrap();
    assert!(!last.more());
    assert_eq!(last.entries()[0].name.as_bytes(), b"\xff");
    let terminal = listing.next_page(one, &step).unwrap();
    assert!(terminal.entries().is_empty() && !terminal.more());
    assert_eq!(provider.listings.load(Ordering::Relaxed), 1);

    let second = &second.entries()[0];
    let last = &last.entries()[0];
    let encoded = serde_json::to_vec(&[second, last]).unwrap();
    assert_eq!(
        second.encoded_len().unwrap() + last.encoded_len().unwrap() + 1,
        encoded.len() - 2
    );

    let two_entries = first.entries()[0].encoded_len().unwrap() + second.encoded_len().unwrap();
    for (encoded_bytes, expected) in [(two_entries, 1), (two_entries + 1, 2)] {
        let mut listing = session.list(&path(b"/video"), &step).unwrap();
        let page = listing
            .next_page(
                PageBudget {
                    entries: 200,
                    encoded_bytes,
                },
                &step,
            )
            .unwrap();
        assert_eq!(page.entries().len(), expected);
        assert!(page.more());
    }

    let mut listing = session.list(&path(b"/video"), &step).unwrap();
    assert!(matches!(
        listing.next_page(
            PageBudget {
                entries: 200,
                encoded_bytes: 1
            },
            &step
        ),
        Err(ProviderError::Protocol)
    ));
    assert!(matches!(
        listing.next_page(one, &step),
        Err(ProviderError::Disconnected)
    ));
    assert!(matches!(
        ListingPage::new(vec![], true),
        Err(ProviderError::Protocol)
    ));
}

#[test]
fn ftps_login_requires_a_matching_pin_or_public_trust() {
    let provider = FakeProvider::new("r1");
    let credentials = FakeCredentialSource::default();
    let endpoint = endpoint();
    let auth = AuthSelection {
        kind: CredentialKind::Password,
        profile_ref: None,
    };
    let handle = CredentialHandle("fixture-site".into());
    let mut old = FakeProvider::certificate().identity;
    old.fingerprint_sha256 = [1; 32];
    let old_pin = TrustBinding::CertificatePin(old.clone());
    let current_pin = TrustBinding::CertificatePin(FakeProvider::certificate().identity);
    let mut request = ConnectRequest {
        endpoint: &endpoint,
        role: SessionRole::Browse,
        auth: &auth,
        credential: Some(&handle),
        trust: Some(&old_pin),
    };
    provider.set_peer(FakePeer::Ftps(CertificateCheck {
        publicly_trusted: true,
        ..FakeProvider::certificate()
    }));
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    let evidence = provider
        .review(
            &ReviewRequest {
                host: &endpoint.host,
                port: endpoint.port,
                pin: &old,
            },
            &step(),
        )
        .unwrap();
    assert_ne!(old.fingerprint_sha256, evidence.identity.fingerprint_sha256);
    assert!(evidence.acceptable());
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 0);
    assert_eq!(credentials.reads.load(Ordering::Relaxed), 0);

    request.trust = Some(&current_pin);
    for (signature_ok, dates_ok) in [(false, true), (true, false)] {
        provider.set_peer(FakePeer::Ftps(CertificateCheck {
            signature_ok,
            dates_ok,
            ..FakeProvider::certificate()
        }));
        assert!(matches!(
            provider.connect(&request, &credentials, &step()),
            Err(ProviderError::TrustInvalid)
        ));
        assert_eq!(credentials.reads.load(Ordering::Relaxed), 0);
    }

    let name_mismatch = CertificateCheck {
        names_match_host: false,
        publicly_trusted: true,
        ..FakeProvider::certificate()
    };
    assert!(name_mismatch.acceptable());
    provider.set_peer(FakePeer::Ftps(name_mismatch.clone()));
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Ok(ConnectOutcome::Connected(_))
    ));
    assert_eq!(credentials.reads.load(Ordering::Relaxed), 1);
    request.trust = None;
    for check in [FakeProvider::certificate(), name_mismatch] {
        provider.set_peer(FakePeer::Ftps(check));
        let ConnectOutcome::Waiting {
            challenge: TrustChallenge::CertificatePin(_),
            pending,
        } = provider.connect(&request, &credentials, &step()).unwrap()
        else {
            panic!("expected a certificate challenge");
        };
        drop(pending);
        assert_eq!(credentials.reads.load(Ordering::Relaxed), 1);
    }
    let ConnectOutcome::Waiting { pending, .. } =
        provider.connect(&request, &credentials, &step()).unwrap()
    else {
        panic!("expected a certificate challenge");
    };
    let mut replacement = evidence.clone();
    replacement.identity.fingerprint_sha256 = [9; 32];
    provider.set_peer(FakePeer::Ftps(replacement));
    assert!(matches!(
        pending.accept(&credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    assert_eq!(credentials.reads.load(Ordering::Relaxed), 1);
    provider.set_peer(FakePeer::Ftps(FakeProvider::certificate()));

    let ConnectOutcome::Waiting {
        challenge: TrustChallenge::CertificatePin(_),
        pending,
    } = provider.connect(&request, &credentials, &step()).unwrap()
    else {
        panic!("expected a certificate challenge")
    };
    pending.accept(&credentials, &step()).unwrap();
    assert_eq!(credentials.reads.load(Ordering::Relaxed), 2);
    provider.set_peer(FakePeer::Ftps(evidence));
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Ok(ConnectOutcome::Connected(_))
    ));
    assert_eq!(credentials.reads.load(Ordering::Relaxed), 3);
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 3);
}

#[test]
fn sftp_login_requires_the_expected_or_already_trusted_host_key() {
    let provider = FakeProvider::new("r1");
    let credentials = FakeCredentialSource::default();
    let endpoint = endpoint();
    let auth = AuthSelection {
        kind: CredentialKind::AgentKey,
        profile_ref: None,
    };
    let known = KnownHostsRef {
        options: KnownHostsOptions {
            host_key_alias: Some("fixture-files".into()),
            user_known_hosts_file: Some("/home/user/.ssh/known_hosts".into()),
        },
        accepted_key: FakeSsh::default().host_key,
    };
    let known_peer = || FakeSsh {
        options: known.options.clone(),
        host_key: known.accepted_key.clone(),
        known_hosts: Some(known.clone()),
        revoked: false,
    };
    let unknown_peer = || FakeSsh {
        known_hosts: None,
        ..known_peer()
    };
    let binding = TrustBinding::KnownHosts(known.clone());
    let changed = TrustBinding::KnownHosts(KnownHostsRef {
        options: KnownHostsOptions {
            host_key_alias: Some("other-fixture".into()),
            ..known.options.clone()
        },
        accepted_key: known.accepted_key.clone(),
    });
    let mut request = ConnectRequest {
        endpoint: &endpoint,
        role: SessionRole::Browse,
        auth: &auth,
        credential: None,
        trust: Some(&binding),
    };
    provider.set_peer(FakePeer::Sftp(known_peer()));
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Ok(ConnectOutcome::Connected(_))
    ));
    request.trust = None;
    let ConnectOutcome::Connected(session) =
        provider.connect(&request, &credentials, &step()).unwrap()
    else {
        panic!("expected OpenSSH to verify the existing key");
    };
    assert_eq!(session.identity().endpoint, endpoint);
    assert_eq!(session.identity().trust, None);
    request.trust = Some(&changed);
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    request.trust = Some(&binding);
    let mut changed_peer = known_peer();
    changed_peer.host_key.fingerprint_sha256 = [9; 32];
    provider.set_peer(FakePeer::Sftp(changed_peer));
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    provider.set_peer(FakePeer::Sftp(unknown_peer()));
    assert!(matches!(
        provider.connect(&request, &credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    request.trust = None;
    let ConnectOutcome::Waiting {
        challenge: TrustChallenge::HostKey(host_key),
        pending,
    } = provider.connect(&request, &credentials, &step()).unwrap()
    else {
        panic!("expected a host-key challenge");
    };
    assert_eq!(host_key.key_type, "ssh-ed25519");
    assert_eq!(host_key.fingerprint_sha256, [3; 32]);
    let mut changed_peer = unknown_peer();
    changed_peer.host_key.fingerprint_sha256 = [9; 32];
    provider.set_peer(FakePeer::Sftp(changed_peer));
    assert!(matches!(
        pending.accept(&credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 2);
    provider.set_peer(FakePeer::Sftp(unknown_peer()));
    let ConnectOutcome::Waiting { pending, .. } =
        provider.connect(&request, &credentials, &step()).unwrap()
    else {
        panic!("expected a host-key challenge");
    };
    let session = pending.accept(&credentials, &step()).unwrap();
    assert_eq!(session.identity().trust.as_ref(), Some(&binding));
    session.close(&step()).unwrap();

    let mut display_only = known.clone();
    display_only.accepted_key.fingerprint_sha256 = [0; 32];
    let display_only = TrustBinding::KnownHosts(display_only);
    let key_file = AuthSelection {
        kind: CredentialKind::KeyFile,
        profile_ref: Some("fixture-files".into()),
    };
    request.auth = &key_file;
    request.trust = Some(&display_only);
    let ConnectOutcome::Connected(session) =
        provider.connect(&request, &credentials, &step()).unwrap()
    else {
        panic!("expected OpenSSH to verify the stored key");
    };
    assert_eq!(session.identity().trust.as_ref(), Some(&binding));
    provider.set_peer(FakePeer::Sftp(FakeSsh {
        revoked: true,
        ..known_peer()
    }));
    for trust in [None, Some(&binding)] {
        request.trust = trust;
        assert!(matches!(
            provider.connect(&request, &credentials, &step()),
            Err(ProviderError::TrustRevoked)
        ));
    }
    assert_eq!(provider.login_attempts.load(Ordering::Relaxed), 4);
    assert_eq!(credentials.reads.load(Ordering::Relaxed), 0);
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
    assert_eq!(write.confirmed_size, read.bytes);
    assert_eq!(write.mtime_utc, None);
    assert_eq!(
        session.write_temporary(&target, &mut &b"new bytes"[..], &step),
        Err(ProviderError::Exists),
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
        Err(ProviderError::Cancelled)
    );
    let expired = Step {
        deadline: Instant::now(),
        ..step()
    };
    assert_eq!(
        session.mkdir(&target, &expired),
        Err(ProviderError::Timeout)
    );
    assert_eq!(session.stat(&target, &step()), Err(ProviderError::NotFound));
    let source = path(b"/video/\xff");
    assert_eq!(
        session.rename(&source, &target, RenameMode::NoClobber, &cancelled),
        Err(ProviderError::Cancelled)
    );
    assert_eq!(
        session.delete(&source, &expired),
        Err(ProviderError::Timeout)
    );
    assert!(session.stat(&source, &step()).is_ok());
}

#[test]
fn lost_mutation_replies_leave_effects_to_be_checked() {
    let mut provider = FakeProvider::new("r1");
    provider.mutation_reply = FakeReply::Lost;
    let mut session = browse(&provider);
    let step = step();
    let source = path(b"/video/\xff");
    let target = path(b"/video/target");
    let directory = path(b"/video/dir");
    assert_eq!(
        session.rename(&source, &target, RenameMode::NoClobber, &step),
        Ok(RenameOutcome::Unknown)
    );
    assert_eq!(session.stat(&source, &step), Err(ProviderError::NotFound));
    assert!(session.stat(&target, &step).is_ok());
    assert_eq!(session.delete(&target, &step), Ok(DeleteOutcome::Unknown));
    assert_eq!(session.stat(&target, &step), Err(ProviderError::NotFound));
    assert_eq!(session.mkdir(&directory, &step), Ok(MkdirOutcome::Unknown));
    assert_eq!(
        session.stat(&directory, &step).unwrap().kind,
        Some(EntryType::Directory)
    );
}

#[test]
fn blocked_wait_polls_cancellation_and_deadline_after_send() {
    let mut provider = FakeProvider::new("r1");
    provider.mutation_reply = FakeReply::Blocked;
    let mut session = browse(&provider);
    let directory = path(b"/video/dir");
    let polls = AtomicUsize::new(0);
    let cancelled = Step {
        deadline: Instant::now() + Duration::from_secs(1),
        // The pre-send check and the first blocked wait both start uncancelled.
        cancelled: &|| polls.fetch_add(1, Ordering::Relaxed) >= 2,
    };
    assert_eq!(
        session.mkdir(&directory, &cancelled),
        Ok(MkdirOutcome::Unknown)
    );
    assert!(polls.load(Ordering::Relaxed) >= 3);
    assert!(Instant::now() < cancelled.deadline);
    assert!(session.stat(&directory, &step()).is_ok());

    let wait = step().network_wait().unwrap();
    assert!(wait > Duration::ZERO && wait <= Duration::from_millis(50));

    let source = path(b"/video/\xff");
    let target = path(b"/video/target");
    polls.store(0, Ordering::Relaxed);
    let cancelled = Step {
        deadline: Instant::now() + Duration::from_secs(1),
        ..cancelled
    };
    assert_eq!(
        session.rename(&source, &target, RenameMode::NoClobber, &cancelled),
        Ok(RenameOutcome::Unknown)
    );
    assert!(session.stat(&target, &step()).is_ok());

    let deadline = Step {
        deadline: Instant::now() + Duration::from_millis(200),
        ..step()
    };
    let wait = deadline.network_wait().unwrap();
    assert!(wait <= Duration::from_millis(50));
    assert_eq!(
        session.delete(&target, &deadline),
        Ok(DeleteOutcome::Unknown)
    );
    assert!(Instant::now() >= deadline.deadline);
    assert_eq!(session.stat(&target, &step()), Err(ProviderError::NotFound));
}

#[test]
fn upload_needs_matching_server_size_even_after_the_bytes_arrive() {
    let mut provider = FakeProvider::new("r1");
    provider.confirm_upload_size = false;
    let mut session = browse(&provider);
    let target = path(b"/video/target.fixture.part");
    assert_eq!(
        session.write_temporary(&target, &mut &b"sent"[..], &step()),
        Err(ProviderError::Integrity)
    );
    assert_eq!(session.stat(&target, &step()).unwrap().size, Some(4));
    for size in [Some(3), Some(5), None] {
        assert_eq!(
            WriteCompletion::from_confirmed_stat(
                4,
                Metadata {
                    size,
                    ..Metadata::default()
                }
            ),
            Err(ProviderError::Integrity)
        );
    }
}
