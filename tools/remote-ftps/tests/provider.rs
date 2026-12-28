// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use remote::{
    AuthSelection, BytePath, CertificateCheck, CertificateIdentity, ConnectOutcome, ConnectRequest,
    CredentialHandle, CredentialKind, CredentialSource, DeleteOutcome, Endpoint, EntryType,
    MkdirOutcome, PageBudget, Provider, ProviderError, ReadExtent, RenameMode, RenameOutcome,
    Result, ReviewRequest, Secret, Session, SessionRole, Step, TrustBinding, TrustChallenge,
    ftps::FtpsProvider,
};
use rustls::{RootCertStore, pki_types::CertificateDer};

const FILE: &[u8] = b"abc\r\n\x00\xffdef";
const BUDGET: PageBudget = PageBudget {
    entries: 1,
    encoded_bytes: 512,
};

struct Fixture {
    work: tempfile::TempDir,
    child: Child,
    endpoint: Endpoint,
    ca: CertificateDer<'static>,
    expiry: Option<time::OffsetDateTime>,
}

impl Fixture {
    fn start(flags: &[&str], password: Option<&[u8]>) -> Self {
        let work = tempfile::tempdir().unwrap();
        let path = work.path();
        fs::create_dir(path.join("certs")).unwrap();
        fs::create_dir(path.join("data")).unwrap();
        fs::write(path.join("data/file"), FILE).unwrap();
        if let Some(password) = password {
            fs::write(path.join("fixture-password"), password).unwrap();
        }
        let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();
        fs::write(path.join("certs/ca.der"), ca.der()).unwrap();
        let expiry = flags
            .contains(&"--short-lived")
            .then(|| time::OffsetDateTime::now_utc() + time::Duration::seconds(8));
        for (file, name) in [
            ("valid", "127.0.0.1"),
            ("changed", "127.0.0.1"),
            ("wrong", "wrong.example.org"),
            ("expired", "127.0.0.1"),
            ("invalid", "127.0.0.1"),
        ] {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(vec![name.into()]).unwrap();
            if file == "valid"
                && let Some(expiry) = expiry
            {
                params.not_after = expiry;
            }
            if file == "expired" {
                params.not_before = rcgen::date_time_ymd(2000, 1, 1);
                params.not_after = rcgen::date_time_ymd(2001, 1, 1);
            }
            let leaf = params.signed_by(&key, &ca, &ca_key).unwrap();
            let mut der = leaf.der().to_vec();
            if file == "invalid" {
                *der.last_mut().unwrap() ^= 1;
            }
            fs::write(path.join(format!("certs/{file}.der")), der).unwrap();
            fs::write(path.join(format!("certs/{file}.key")), key.serialize_der()).unwrap();
        }
        let log = File::create(path.join("fixture.log")).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_remote-ftps-fixture"))
            .arg(path)
            .arg(path.join("ready"))
            .args(flags.iter().filter(|&&flag| flag != "--short-lived"))
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let port = loop {
            if let Ok(port) = fs::read_to_string(path.join("ready"))
                && let Ok(port) = port.parse()
            {
                break port;
            }
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("fixture failed to publish a ready port");
            }
            thread::sleep(Duration::from_millis(5));
        };
        Self {
            work,
            child,
            ca: ca.der().clone(),
            expiry,
            endpoint: Endpoint {
                host: "127.0.0.1".into(),
                port,
                user: "fixture".into(),
            },
        }
    }

    fn provider(&self) -> FtpsProvider {
        let mut roots = RootCertStore::empty();
        roots.add(self.ca.clone()).unwrap();
        FtpsProvider::with_fixture_roots(roots)
    }

    fn connect(
        &self,
        provider: &FtpsProvider,
        credential: &Credentials,
        binding: Option<&TrustBinding>,
        step: &Step<'_>,
    ) -> Result<ConnectOutcome> {
        let request = ConnectRequest {
            endpoint: &self.endpoint,
            role: SessionRole::Transfer,
            auth: &AuthSelection {
                kind: CredentialKind::Password,
                profile_ref: None,
            },
            credential: Some(&CredentialHandle("fixture".into())),
            trust: binding,
        };
        provider.connect(&request, credential, step)
    }

    fn session(&self) -> Box<dyn Session> {
        let credentials = Credentials::ordinary();
        let session = connected(
            self.connect(&self.provider(), &credentials, None, &step())
                .unwrap(),
        );
        assert_eq!(credentials.calls(), 1);
        session
    }

    fn pin(&self, name: &str) -> CertificateIdentity {
        let credentials = Credentials::ordinary();
        let (check, _) = waiting(
            self.connect(&FtpsProvider::default(), &credentials, None, &step())
                .unwrap(),
        );
        assert_eq!(credentials.calls(), 0);
        assert_eq!(check.names_match_host, name == "valid");
        check.identity
    }

    fn events(&self) -> String {
        fs::read_to_string(self.work.path().join("events")).unwrap_or_default()
    }

    fn wait_for_event(&self, event: &str, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.events().lines().filter(|line| *line == event).count() < count {
            assert!(Instant::now() < deadline, "fixture missed {event}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn data(&self, name: impl AsRef<Path>) -> std::path::PathBuf {
        self.work.path().join("data").join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Credentials {
    calls: AtomicUsize,
    password: Vec<u8>,
    error: Option<ProviderError>,
}

impl Credentials {
    fn new(password: &[u8]) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            password: password.to_vec(),
            error: None,
        }
    }
    fn ordinary() -> Self {
        Self::new(b"fixture-password")
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl CredentialSource for Credentials {
    fn password(&self, _: &CredentialHandle, step: &Step<'_>) -> Result<Secret> {
        step.check()?;
        self.calls.fetch_add(1, Ordering::Relaxed);
        match self.error {
            Some(error) => Err(error),
            None => Ok(Secret::new(self.password.clone())),
        }
    }
}

fn step() -> Step<'static> {
    Step {
        deadline: Instant::now() + Duration::from_secs(5),
        cancelled: &|| false,
    }
}

fn path(value: &[u8]) -> BytePath {
    BytePath::new(value.to_vec()).unwrap()
}

fn connected(outcome: ConnectOutcome) -> Box<dyn Session> {
    match outcome {
        ConnectOutcome::Connected(session) => session,
        ConnectOutcome::Waiting { .. } => panic!("unexpected trust challenge"),
    }
}

fn waiting(outcome: ConnectOutcome) -> (CertificateCheck, Box<dyn remote::PendingConnect>) {
    match outcome {
        ConnectOutcome::Waiting {
            challenge: TrustChallenge::CertificatePin(check),
            pending,
        } => (*check, pending),
        _ => panic!("expected certificate challenge"),
    }
}

#[test]
fn protected_binary_rest_upload_and_tls_session_reuse() {
    let fixture = Fixture::start(&["--reuse-required"], None);
    let mut session = fixture.session();
    assert!(session.capabilities().download_resume);
    assert!(!session.capabilities().no_clobber_rename);
    let mut output = Vec::new();
    let done = session
        .read(
            &path(b"/file"),
            ReadExtent::OffsetToEof(3),
            &mut output,
            &step(),
        )
        .unwrap();
    assert_eq!(done.bytes, (FILE.len() - 3) as u64);
    assert_eq!(output, FILE[3..]);
    let done = session
        .write_temporary(&path(b"/staged.part"), &mut &FILE[..], &step())
        .unwrap();
    assert_eq!(done.confirmed_size, FILE.len() as u64);
    assert_eq!(fs::read(fixture.data("staged.part")).unwrap(), FILE);
    let events = fixture.events();
    assert!(events.contains("AUTH ACCEPTED\nPBSZ\nPROT\nUSER TLS\nPASS TLS\nTYPE\n"));
    assert!(events.contains("TYPE\nMLST\nEPSV\nREST\nRETR\nDATA RESUMED\n"));
    assert!(events.contains("STOR\nDATA RESUMED\n"));
    assert!(!events.contains("PASV"));
    session.close(&step()).unwrap();
}

fn drain_listing(session: &mut dyn Session) {
    let mut listing = session.list(&path(b"/"), &step()).unwrap();
    while listing.next_page(BUDGET, &step()).unwrap().more() {}
}

#[test]
fn control_tickets_alone_support_many_data_connections() {
    let fixture = Fixture::start(&["--control-tickets-only"], None);
    let mut session = fixture.session();
    drain_listing(&mut *session);
    for name in [b"/first.part".as_slice(), b"/second.part"] {
        let path = path(name);
        let uploaded = session
            .write_temporary(&path, &mut &FILE[..], &step())
            .unwrap();
        assert_eq!(uploaded.confirmed_size, FILE.len() as u64);
        let mut bytes = Vec::new();
        session
            .read(&path, ReadExtent::Full, &mut bytes, &step())
            .unwrap();
        assert_eq!(bytes, FILE);
    }
    drain_listing(&mut *session);
    assert_eq!(fixture.events().matches("DATA RESUMED\n").count(), 6);
    assert_eq!(fixture.events().matches("CONNECTED\n").count(), 1);
}

#[test]
fn tls13_only_server_asks_reviews_accepts_and_lists() {
    let fixture = Fixture::start(&["--tls13-only"], None);
    let credentials = Credentials::ordinary();
    let provider = FtpsProvider::default();
    let (check, pending) = waiting(
        fixture
            .connect(&provider, &credentials, None, &step())
            .unwrap(),
    );
    assert!(check.acceptable() && check.names_match_host);
    assert_eq!(fixture.events().matches("CONNECTED\n").count(), 2);
    assert_eq!(credentials.calls(), 0);
    assert!(!fixture.events().contains("USER"));
    let review = provider
        .review(
            &ReviewRequest {
                host: &fixture.endpoint.host,
                port: fixture.endpoint.port,
                pin: &check.identity,
            },
            &step(),
        )
        .unwrap();
    assert_eq!(review, check);
    assert_eq!(fixture.events().matches("CONNECTED\n").count(), 4);
    assert_eq!(credentials.calls(), 0);
    let mut session = pending.accept(&credentials, &step()).unwrap();
    drain_listing(&mut *session);
    assert_eq!(fixture.events().matches("CONNECTED\n").count(), 5);
    assert_eq!(credentials.calls(), 1);
}

#[test]
fn exhausted_tls13_tickets_report_protection_required_without_reconnecting() {
    for operation in ["list", "read", "upload"] {
        let fixture = Fixture::start(&["--tls13-only", "--control-tickets-only"], None);
        let mut session = fixture.session();
        drain_listing(&mut *session);
        drain_listing(&mut *session);
        let result = match operation {
            "list" => session
                .list(&path(b"/"), &step())
                .and_then(|mut listing| listing.next_page(BUDGET, &step()))
                .map(|_| ()),
            "read" => session
                .read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step())
                .map(|_| ()),
            _ => session
                .write_temporary(&path(b"/upload.part"), &mut &FILE[..], &step())
                .map(|_| ()),
        };
        assert_eq!(
            result,
            Err(ProviderError::ProtectionRequired),
            "{operation}"
        );
        assert_eq!(fixture.events().matches("DATA RESUMED\n").count(), 2);
        assert_eq!(fixture.events().matches("CONNECTED\n").count(), 2);
        assert_eq!(
            session.stat(&path(b"/file"), &step()),
            Err(ProviderError::Disconnected)
        );
    }
}

#[test]
fn protocol_version_falls_back_only_once_and_other_errors_never_retry() {
    for (flag, error, attempts) in [
        (
            "--reject-both-versions",
            ProviderError::ProtectionRequired,
            2,
        ),
        ("--invalid-signature", ProviderError::TrustInvalid, 1),
        ("--cut-handshake", ProviderError::Disconnected, 1),
    ] {
        let fixture = Fixture::start(&[flag], None);
        let credentials = Credentials::ordinary();
        assert_eq!(
            fixture
                .connect(&fixture.provider(), &credentials, None, &step())
                .err(),
            Some(error),
            "{flag}"
        );
        assert_eq!(
            fixture.events().matches("CONNECTED\n").count(),
            attempts,
            "{flag}"
        );
        assert_eq!(credentials.calls(), 0);
        assert!(!fixture.events().contains("USER"));
    }
}

#[test]
fn wrong_name_challenges_credential_free_and_accept_reconnects() {
    let fixture = Fixture::start(&["--wrong-host-name"], None);
    let credentials = Credentials::ordinary();
    let (check, pending) = waiting(
        fixture
            .connect(&fixture.provider(), &credentials, None, &step())
            .unwrap(),
    );
    assert!(check.acceptable());
    assert!(!check.names_match_host);
    assert!(!check.publicly_trusted);
    assert_eq!(credentials.calls(), 0);
    assert!(!fixture.events().contains("USER"));
    let session = pending.accept(&credentials, &step()).unwrap();
    assert_eq!(credentials.calls(), 1);
    assert_eq!(fixture.events().matches("CONNECTED\n").count(), 2);
    assert_eq!(
        session.identity().trust,
        Some(TrustBinding::CertificatePin(check.identity.clone()))
    );
    let reviewed = fixture
        .provider()
        .review(
            &ReviewRequest {
                host: &fixture.endpoint.host,
                port: fixture.endpoint.port,
                pin: &check.identity,
            },
            &step(),
        )
        .unwrap();
    assert_eq!(reviewed, check);
    assert_eq!(fixture.events().matches("PASS TLS\n").count(), 1);
}

#[test]
fn pin_changes_on_accept_control_and_data() {
    let credentials = Credentials::ordinary();
    let fixture = Fixture::start(&["--changed-control-after-probe"], None);
    let (check, pending) = waiting(
        fixture
            .connect(&FtpsProvider::default(), &credentials, None, &step())
            .unwrap(),
    );
    assert!(matches!(
        pending.accept(&credentials, &step()),
        Err(ProviderError::TrustChanged)
    ));
    let pin = TrustBinding::CertificatePin(check.identity.clone());
    assert!(matches!(
        fixture.connect(&fixture.provider(), &credentials, Some(&pin), &step()),
        Err(ProviderError::TrustChanged)
    ));
    assert_eq!(credentials.calls(), 0);
    assert!(!fixture.events().contains("USER"));
    let reviewed = fixture
        .provider()
        .review(
            &ReviewRequest {
                host: &fixture.endpoint.host,
                port: fixture.endpoint.port,
                pin: &check.identity,
            },
            &step(),
        )
        .unwrap();
    assert!(reviewed.trusted_without_pin());
    assert_ne!(
        reviewed.identity.fingerprint_sha256,
        check.identity.fingerprint_sha256
    );

    let fixture = Fixture::start(&["--changed-data"], None);
    let pin = TrustBinding::CertificatePin(fixture.pin("valid"));
    let mut session = connected(
        fixture
            .connect(&fixture.provider(), &credentials, Some(&pin), &step())
            .unwrap(),
    );
    assert!(matches!(
        session.read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step()),
        Err(ProviderError::TrustChanged)
    ));
    assert_eq!(
        session.stat(&path(b"/file"), &step()),
        Err(ProviderError::Disconnected)
    );
    assert_eq!(credentials.calls(), 1);
}

#[test]
fn date_and_certificate_signature_are_checked_even_when_pinned() {
    let fixture = Fixture::start(&[], None);
    let earlier = fixture.pin("valid");
    let credentials = Credentials::ordinary();
    for (flag, signature, dates) in [
        ("--expired-certificate", true, false),
        ("--invalid-signature", false, true),
    ] {
        let fixture = Fixture::start(&[flag], None);
        let provider = fixture.provider();
        assert_eq!(
            fixture
                .connect(&provider, &credentials, None, &step())
                .err(),
            Some(ProviderError::TrustInvalid)
        );
        let check = provider
            .review(
                &ReviewRequest {
                    host: &fixture.endpoint.host,
                    port: fixture.endpoint.port,
                    pin: &earlier,
                },
                &step(),
            )
            .unwrap();
        assert_eq!((check.signature_ok, check.dates_ok), (signature, dates));
        let binding = TrustBinding::CertificatePin(check.identity);
        assert_eq!(
            fixture
                .connect(&provider, &credentials, Some(&binding), &step())
                .err(),
            Some(ProviderError::TrustInvalid)
        );
        assert!(!fixture.events().contains("USER"));
    }
    assert_eq!(credentials.calls(), 0);
}

#[test]
fn refusals_stop_before_plain_login_or_unprotected_data() {
    for verb in ["AUTH", "PBSZ", "PROT", "TYPE"] {
        let flag = format!("--refuse={verb}");
        let fixture = Fixture::start(&[&flag], None);
        let credentials = Credentials::ordinary();
        let wanted = if verb == "TYPE" {
            ProviderError::Unsupported
        } else {
            ProviderError::ProtectionRequired
        };
        assert_eq!(
            fixture
                .connect(&fixture.provider(), &credentials, None, &step())
                .err(),
            Some(wanted)
        );
        assert_eq!(credentials.calls(), usize::from(verb == "TYPE"));
        if verb != "TYPE" {
            assert!(!fixture.events().contains("USER"));
        }
        assert!(!fixture.events().contains("RETR"));
    }
    let fixture = Fixture::start(&["--clear-data"], None);
    let mut session = fixture.session();
    assert_eq!(
        session.read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step()),
        Err(ProviderError::ProtectionRequired)
    );

    let fixture = Fixture::start(&["--reuse-required", "--no-reuse"], None);
    let mut session = fixture.session();
    assert_eq!(
        session.read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step()),
        Err(ProviderError::ProtectionRequired)
    );
}

#[test]
fn passive_peer_and_byte_names_survive_paged_mlsd_and_list_fallback() {
    for flags in [&["--hostile-pasv"][..], &["--no-mlsd"][..]] {
        let fixture = Fixture::start(flags, None);
        let name: &[u8] = if flags.contains(&"--no-mlsd") {
            b"-odd[1]\xff "
        } else {
            b" -odd[1]\xff "
        };
        let name_os = std::ffi::OsStr::from_bytes(name);
        fs::write(fixture.data(name_os), b"x").unwrap();
        fs::write(fixture.data("third"), b"yy").unwrap();
        std::os::unix::fs::symlink("file", fixture.data("link")).unwrap();
        let mut session = fixture.session();
        let mut list = session.list(&path(b"/"), &step()).unwrap();
        let budget = if flags.contains(&"--no-mlsd") {
            PageBudget {
                entries: 4,
                encoded_bytes: 240,
            }
        } else {
            BUDGET
        };
        let mut seen = Vec::new();
        loop {
            let page = list.next_page(budget, &step()).unwrap();
            let entries = page.entries();
            let encoded_bytes = entries
                .iter()
                .map(|entry| entry.encoded_len().unwrap())
                .sum::<usize>()
                + entries.len().saturating_sub(1);
            assert!(entries.len() <= budget.entries);
            assert!(encoded_bytes <= budget.encoded_bytes);
            let more = page.more();
            seen.extend(page.into_entries());
            if !more {
                break;
            }
        }
        assert_eq!(seen.len(), 4);
        assert!(
            seen.iter()
                .any(|entry| entry.name.as_bytes() == name && entry.meta.size == Some(1))
        );
        assert!(
            seen.iter().any(|entry| entry.name.as_bytes() == b"link"
                && entry.meta.kind == Some(EntryType::Symlink))
        );
        let events = fixture.events();
        if flags.contains(&"--hostile-pasv") {
            assert!(events.contains("EPSV\nPASV\nMLSD\n"));
            assert_eq!(events.matches("MLSD\n").count(), 1);
        } else {
            assert_eq!(events.matches("LIST\n").count(), 1);
            assert!(events.contains("CWD\nEPSV\nLIST\n"));
        }
        assert_eq!(
            session.stat(&path(b"/"), &step()).unwrap().kind,
            Some(EntryType::Directory)
        );
        assert_eq!(
            session
                .stat(&path(&[b"/", name].concat()), &step())
                .unwrap()
                .size,
            Some(1)
        );
        assert_eq!(
            session.read(&path(b"/link"), ReadExtent::Full, &mut Vec::new(), &step()),
            Err(ProviderError::Unsupported)
        );
        let mut dropped = session.list(&path(b"/"), &step()).unwrap();
        assert!(dropped.next_page(BUDGET, &step()).unwrap().more());
        drop(dropped);
        assert_eq!(
            session.stat(&path(b"/file"), &step()),
            Err(ProviderError::Disconnected)
        );
    }
}

#[test]
fn budget_and_refusal_cannot_prove_absence() {
    let fixture = Fixture::start(&["--opaque-stat"], None);
    let mut session = fixture.session();
    assert_eq!(
        session.stat(&path(b"/missing"), &step()),
        Err(ProviderError::RemoteRefused)
    );
    assert_eq!(
        session.delete(&path(b"/missing"), &step()),
        Ok(DeleteOutcome::Refused)
    );
    assert!(!fixture.events().contains("DELE"));
    let fixture = Fixture::start(&[], None);
    let mut session = fixture.session();
    assert_eq!(
        session.stat(&path(b"/missing"), &step()),
        Err(ProviderError::NotFound)
    );
    let mut list = session.list(&path(b"/"), &step()).unwrap();
    let tiny = PageBudget {
        entries: 1,
        encoded_bytes: 1,
    };
    assert!(matches!(
        list.next_page(tiny, &step()),
        Err(ProviderError::Protocol)
    ));
    assert!(matches!(
        list.next_page(BUDGET, &step()),
        Err(ProviderError::Disconnected)
    ));
    assert_eq!(
        session.stat(&path(b"/file"), &step()),
        Err(ProviderError::Disconnected)
    );
}

#[test]
fn padded_list_cannot_prove_an_existing_target_absent() {
    let fixture = Fixture::start(&["--no-mlsd", "--pad-list"], None);
    fs::write(fixture.data("target"), FILE).unwrap();
    let mut session = fixture.session();
    assert_eq!(
        session.stat(&path(b"/target"), &step()),
        Err(ProviderError::Protocol)
    );
    assert_eq!(fs::read(fixture.data("target")).unwrap(), FILE);
}

#[test]
fn plain_list_cannot_prove_a_dot_name_absent() {
    let fixture = Fixture::start(&["--no-mlsd", "--hide-list-dot", "--status=RNFR:550"], None);
    fs::write(fixture.data(".hidden"), FILE).unwrap();
    let mut session = fixture.session();
    let hidden = path(b"/.hidden");
    assert_eq!(
        session.stat(&hidden, &step()),
        Err(ProviderError::RemoteRefused)
    );
    assert_eq!(session.delete(&hidden, &step()), Ok(DeleteOutcome::Refused));
    assert_eq!(
        session.rename(&hidden, &path(b"/moved"), RenameMode::Plain, &step()),
        Ok(RenameOutcome::Refused)
    );
    assert_eq!(fs::read(fixture.data(".hidden")).unwrap(), FILE);
    assert_eq!(
        session.stat(&path(b"/absent"), &step()),
        Err(ProviderError::NotFound)
    );
    assert!(!fixture.events().contains("DELE"));
    assert!(!fixture.events().contains("RNTO"));

    let fixture = Fixture::start(&["--refuse=MLST", "--hide-list-dot"], None);
    fs::write(fixture.data(".hidden"), FILE).unwrap();
    let mut session = fixture.session();
    assert_eq!(
        session.stat(&hidden, &step()).unwrap().size,
        Some(FILE.len() as u64)
    );
    assert_eq!(
        session.stat(&path(b"/.absent"), &step()),
        Err(ProviderError::NotFound)
    );
}

#[test]
fn plaintext_reply_after_auth_is_rejected_before_user() {
    let fixture = Fixture::start(&["--inject-auth-reply"], None);
    let credentials = Credentials::ordinary();
    assert_eq!(
        fixture
            .connect(&fixture.provider(), &credentials, None, &step())
            .err(),
        Some(ProviderError::Protocol)
    );
    assert_eq!(credentials.calls(), 0);
    assert!(!fixture.events().contains("USER"));
}

#[test]
fn tls12_and_tls13_reject_the_wrong_handshake_key_even_with_a_pin() {
    for flag in ["--bad-handshake-tls12", "--bad-handshake-tls13"] {
        let fixture = Fixture::start(&[flag], None);
        let pin = TrustBinding::CertificatePin(fixture.pin("valid"));
        let credentials = Credentials::ordinary();
        for binding in [None, Some(&pin)] {
            assert_eq!(
                fixture
                    .connect(&fixture.provider(), &credentials, binding, &step())
                    .err(),
                Some(ProviderError::ProtectionRequired),
                "{flag}"
            );
        }
        assert_eq!(credentials.calls(), 0);
        assert!(!fixture.events().contains("USER"));
    }
}

#[test]
fn resumed_data_rechecks_an_expired_pin() {
    let fixture = Fixture::start(&["--short-lived", "--reuse-required"], None);
    let pin = TrustBinding::CertificatePin(fixture.pin("valid"));
    let credentials = Credentials::ordinary();
    let mut session = connected(
        fixture
            .connect(&FtpsProvider::default(), &credentials, Some(&pin), &step())
            .unwrap(),
    );
    let wait = fixture.expiry.unwrap() + time::Duration::SECOND - time::OffsetDateTime::now_utc();
    thread::sleep(Duration::try_from(wait).unwrap_or_default());
    assert_eq!(
        session.read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step()),
        Err(ProviderError::TrustInvalid)
    );
    fixture.wait_for_event("DATA RESUMED", 1);
}

#[test]
fn fixture_observes_control_close_on_question_review_and_drop() {
    let fixture = Fixture::start(&[], None);
    let credentials = Credentials::ordinary();
    let (check, pending) = waiting(
        fixture
            .connect(&FtpsProvider::default(), &credentials, None, &step())
            .unwrap(),
    );
    // Check while the pending continuation still exists.
    fixture.wait_for_event("CONTROL EOF", 1);
    drop(pending);
    fixture
        .provider()
        .review(
            &ReviewRequest {
                host: &fixture.endpoint.host,
                port: fixture.endpoint.port,
                pin: &check.identity,
            },
            &step(),
        )
        .unwrap();
    fixture.wait_for_event("CONTROL EOF", 2);
    assert_eq!(credentials.calls(), 0);

    drop(fixture.session());
    fixture.wait_for_event("CONTROL EOF", 3);
    let mut session = fixture.session();
    let list = session.list(&path(b"/"), &step()).unwrap();
    drop(list);
    fixture.wait_for_event("CONTROL EOF", 4);
    assert_eq!(
        session.stat(&path(b"/file"), &step()),
        Err(ProviderError::Disconnected)
    );
}

#[test]
fn early_226_does_not_complete_an_upload_with_the_data_side_open() {
    let fixture = Fixture::start(&["--hold-upload-open"], None);
    let mut session = fixture.session();
    let deadline = Step {
        deadline: Instant::now() + Duration::from_millis(750),
        cancelled: &|| false,
    };
    assert_eq!(
        session.write_temporary(&path(b"/staged.part"), &mut &FILE[..], &deadline),
        Err(ProviderError::Timeout)
    );
    fixture.wait_for_event("226 WHILE DATA OPEN", 1);
    assert_eq!(fs::read(fixture.data("staged.part")).unwrap(), FILE);
    assert_eq!(
        session.stat(&path(b"/file"), &step()),
        Err(ProviderError::Disconnected)
    );
}

#[test]
fn data_handshake_stops_on_cancel() {
    let fixture = Fixture::start(&["--stall-data-handshake"], None);
    let mut session = fixture.session();
    let cancelled = cancel_after(|| fixture.events().contains("DATA HANDSHAKE STALLED"));
    let active_step = Step {
        cancelled: &cancelled,
        ..step()
    };
    let start = Instant::now();
    assert_eq!(
        session.read(
            &path(b"/file"),
            ReadExtent::Full,
            &mut Vec::new(),
            &active_step
        ),
        Err(ProviderError::Cancelled)
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    fixture.wait_for_event("CONTROL EOF", 1);
    assert_eq!(
        session.stat(&path(b"/file"), &step()),
        Err(ProviderError::Disconnected)
    );
}

#[test]
fn cut_data_handshake_uses_the_control_reply() {
    for (flag, error) in [
        ("--cut-data-handshake-426", ProviderError::Disconnected),
        (
            "--cut-data-handshake-522",
            ProviderError::ProtectionRequired,
        ),
    ] {
        let fixture = Fixture::start(&[flag], None);
        let mut session = fixture.session();
        assert_eq!(
            session.read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step()),
            Err(error),
            "{flag}"
        );
        assert_eq!(
            session.stat(&path(b"/file"), &step()),
            Err(ProviderError::Disconnected)
        );
    }
}

#[test]
fn duplicate_completion_drops_the_control_after_the_impossible_reply() {
    let fixture = Fixture::start(&["--double-completion"], None);
    let mut session = fixture.session();
    let file = path(b"/file");
    session
        .read(&file, ReadExtent::Full, &mut Vec::new(), &step())
        .unwrap();
    assert_eq!(session.stat(&file, &step()), Err(ProviderError::Protocol));
    assert_eq!(
        session.stat(&file, &step()),
        Err(ProviderError::Disconnected)
    );
}

#[test]
fn exact_completion_rejects_250_short_size_and_missing_close_notify() {
    for flags in [&["--upload-250"][..], &["--wrong-size"][..]] {
        let fixture = Fixture::start(flags, None);
        let mut session = fixture.session();
        assert_eq!(
            session.write_temporary(&path(b"/staged.part"), &mut &FILE[..], &step()),
            Err(ProviderError::Integrity)
        );
        assert_eq!(fs::read(fixture.data("staged.part")).unwrap(), FILE);
    }
    for (flag, expected) in [
        ("--no-data-notify", Err(ProviderError::Integrity)),
        ("--cut-after=5", Err(ProviderError::Integrity)),
        (
            "--reuse-required",
            Ok(remote::ReadCompletion {
                bytes: FILE.len() as u64,
            }),
        ),
    ] {
        let fixture = Fixture::start(&["--unknown-size", flag], None);
        let mut session = fixture.session();
        let mut output = Vec::new();
        assert_eq!(
            session.read(&path(b"/file"), ReadExtent::Full, &mut output, &step()),
            expected
        );
        if flag == "--no-data-notify" {
            assert_eq!(output, FILE);
        }
    }
    let fixture = Fixture::start(&["--wrong-size"], None);
    let mut session = fixture.session();
    assert_eq!(
        session.read(&path(b"/file"), ReadExtent::Full, &mut Vec::new(), &step()),
        Err(ProviderError::Integrity)
    );
}

#[test]
fn cancel_while_a_refused_rename_is_explained_is_not_a_refusal() {
    let fixture = Fixture::start(&[], None);
    let mut session = fixture.session();
    assert!(!fixture.events().contains("MLST"));
    let cancelled = || fixture.events().contains("MLST");
    let active_step = Step {
        cancelled: &cancelled,
        ..step()
    };
    assert_eq!(
        session.rename(
            &path(b"/missing"),
            &path(b"/moved"),
            RenameMode::Plain,
            &active_step
        ),
        Err(ProviderError::Cancelled)
    );
    assert!(fixture.events().contains("RNFR"));
    assert!(!fixture.events().contains("RNTO"));
    assert_eq!(
        session.stat(&path(b"/file"), &step()),
        Err(ProviderError::Disconnected)
    );
}

#[test]
fn exact_mutations_and_lost_replies_are_never_replayed() {
    let fixture = Fixture::start(&[], None);
    fs::write(fixture.data("same*"), b"literal").unwrap();
    fs::write(fixture.data("same-sibling"), b"sibling").unwrap();
    let mut session = fixture.session();
    for name in [b"/bad\nDELE /file".as_slice(), b"/bad\rpart"] {
        assert_eq!(
            session.delete(&path(name), &step()),
            Err(ProviderError::PathUnrepresentable)
        );
    }
    assert_eq!(
        session.rename(
            &path(b"/same*"),
            &path(b"/moved"),
            RenameMode::NoClobber,
            &step()
        ),
        Ok(RenameOutcome::Unsupported)
    );
    assert_eq!(
        session.delete(&path(b"/same*"), &step()),
        Ok(DeleteOutcome::Deleted)
    );
    assert!(fixture.data("same-sibling").exists());
    assert_eq!(
        session.rename(
            &path(b"/same*"),
            &path(b"/moved"),
            RenameMode::Plain,
            &step()
        ),
        Ok(RenameOutcome::NotFound)
    );
    fs::write(fixture.data("same*"), b"literal").unwrap();
    assert_eq!(
        session.rename(
            &path(b"/same*"),
            &path(b"/moved"),
            RenameMode::Plain,
            &step()
        ),
        Ok(RenameOutcome::Renamed)
    );
    assert_eq!(
        session.delete(&path(b"/moved"), &step()),
        Ok(DeleteOutcome::Deleted)
    );
    assert_eq!(
        session.delete(&path(b"/moved"), &step()),
        Ok(DeleteOutcome::NotFound)
    );
    assert!(fixture.data("same-sibling").exists());
    assert_eq!(
        session.mkdir(&path(b"/folder"), &step()),
        Ok(MkdirOutcome::Created)
    );
    fs::write(fixture.data("folder/child"), b"child").unwrap();
    assert_eq!(
        session.delete(&path(b"/folder"), &step()),
        Ok(DeleteOutcome::Refused)
    );
    assert!(fixture.data("folder/child").exists());
    assert_eq!(
        session.delete(&path(b"/folder/child"), &step()),
        Ok(DeleteOutcome::Deleted)
    );
    assert_eq!(
        session.delete(&path(b"/folder"), &step()),
        Ok(DeleteOutcome::Deleted)
    );
    assert_eq!(
        session.delete(&path(b"/"), &step()),
        Err(ProviderError::Argument)
    );

    for verb in ["RNTO", "DELE", "MKD"] {
        let flag = format!("--lost={verb}");
        let fixture = Fixture::start(&[&flag], None);
        let mut session = fixture.session();
        match verb {
            "RNTO" => {
                assert_eq!(
                    session.rename(&path(b"/file"), &path(b"/new"), RenameMode::Plain, &step()),
                    Ok(RenameOutcome::Unknown)
                );
            }
            "DELE" => assert_eq!(
                session.delete(&path(b"/file"), &step()),
                Ok(DeleteOutcome::Unknown)
            ),
            _ => assert_eq!(
                session.mkdir(&path(b"/new"), &step()),
                Ok(MkdirOutcome::Unknown)
            ),
        }
        assert_eq!(
            session.stat(&path(b"/file"), &step()),
            Err(ProviderError::Disconnected)
        );
        let mut reconnected = fixture.session();
        assert_eq!(
            reconnected.stat(&path(b"/file"), &step()).is_ok(),
            verb == "MKD"
        );
        assert_eq!(
            reconnected.stat(&path(b"/new"), &step()).is_ok(),
            verb != "DELE"
        );
        assert_eq!(
            fixture
                .events()
                .lines()
                .filter(|line| *line == verb)
                .count(),
            1
        );
    }
}

#[test]
fn definite_permission_and_space_failures_are_typed() {
    let fixture = Fixture::start(&["--status=RNTO:532"], None);
    let mut session = fixture.session();
    assert_eq!(
        session.rename(&path(b"/file"), &path(b"/new"), RenameMode::Plain, &step()),
        Ok(RenameOutcome::PermissionDenied)
    );
    assert_eq!(fs::read(fixture.data("file")).unwrap(), FILE);
    let fixture = Fixture::start(&["--status=STOR:552"], None);
    let mut session = fixture.session();
    assert_eq!(
        session.write_temporary(&path(b"/staged.part"), &mut &FILE[..], &step()),
        Err(ProviderError::NoSpace)
    );
    assert!(!fixture.data("staged.part").exists());
}

#[test]
fn no_password_fallback_when_credential_source_refuses() {
    let fixture = Fixture::start(&[], None);
    for error in [
        ProviderError::SecretUnavailable,
        ProviderError::SecretLocked,
        ProviderError::SecretMissing,
    ] {
        let credentials = Credentials {
            error: Some(error),
            ..Credentials::ordinary()
        };
        assert_eq!(
            fixture
                .connect(&fixture.provider(), &credentials, None, &step())
                .err(),
            Some(error)
        );
        assert_eq!(credentials.calls(), 1);
    }
    assert!(!fixture.events().contains("PASS"));
}

fn cancel_after(marker: impl Fn() -> bool + Sync) -> impl Fn() -> bool + Sync {
    let first = Mutex::new(None);
    move || {
        if !marker() {
            return false;
        }
        first
            .lock()
            .unwrap()
            .get_or_insert_with(Instant::now)
            .elapsed()
            >= Duration::from_millis(80)
    }
}

struct BytesForever;

impl Read for BytesForever {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        bytes.fill(23);
        Ok(bytes.len())
    }
}

#[test]
fn cancellation_bounds_connect_handshake_listing_read_and_write_then_reconnects() {
    for (flag, marker) in [
        ("--stall-greeting", "CONNECTED"),
        ("--stall-handshake", "AUTH ACCEPTED"),
    ] {
        let fixture = Fixture::start(&[flag], None);
        let credential = Credentials::ordinary();
        let start = Instant::now();
        let cancelled = cancel_after(|| fixture.events().contains(marker));
        let step = Step {
            cancelled: &cancelled,
            ..step()
        };
        assert!(matches!(
            fixture.connect(&fixture.provider(), &credential, None, &step),
            Err(ProviderError::Cancelled)
        ));
        assert_eq!(credential.calls(), 0);
        assert!(start.elapsed() < Duration::from_secs(1));
    }
    for verb in ["MLSD", "RETR", "STOR"] {
        let fixture = Fixture::start(&["--stall-data"], None);
        let mut session = fixture.session();
        let start = Instant::now();
        let cancelled = cancel_after(|| fixture.events().contains("DATA"));
        let active_step = Step {
            cancelled: &cancelled,
            ..step()
        };
        match verb {
            "MLSD" => {
                let mut list = session.list(&path(b"/"), &active_step).unwrap();
                assert!(matches!(
                    list.next_page(BUDGET, &active_step),
                    Err(ProviderError::Cancelled)
                ));
            }
            "RETR" => assert_eq!(
                session.read(
                    &path(b"/file"),
                    ReadExtent::Full,
                    &mut Vec::new(),
                    &active_step
                ),
                Err(ProviderError::Cancelled)
            ),
            _ => assert_eq!(
                session.write_temporary(&path(b"/staged.part"), &mut BytesForever, &active_step),
                Err(ProviderError::Cancelled)
            ),
        }
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(
            session.stat(&path(b"/file"), &step()),
            Err(ProviderError::Disconnected)
        );
        let mut fresh = fixture.session();
        assert_eq!(
            fresh.stat(&path(b"/file"), &step()).unwrap().size,
            Some(FILE.len() as u64)
        );
    }
}

#[test]
fn stalled_greeting_obeys_the_connect_deadline() {
    let fixture = Fixture::start(&["--stall-greeting"], None);
    let credentials = Credentials::ordinary();
    let start = Instant::now();
    let step = Step {
        deadline: start + Duration::from_millis(80),
        cancelled: &|| false,
    };
    assert_eq!(
        fixture
            .connect(&fixture.provider(), &credentials, None, &step)
            .err(),
        Some(ProviderError::Timeout)
    );
    assert_eq!(credentials.calls(), 0);
    assert!(start.elapsed() < Duration::from_secs(1));
}

struct Trace(Mutex<Vec<String>>);

impl log::Log for Trace {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        self.0.lock().unwrap().push(format!(
            "{} {} {}",
            record.level(),
            record.target(),
            record.args()
        ));
    }
    fn flush(&self) {}
}

static TRACE: Trace = Trace(Mutex::new(Vec::new()));

#[test]
fn password_sentinel_absent_from_trace_errors_and_panic_text() {
    log::set_logger(&TRACE).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let sentinel = format!("proof-synthetic-FTPS-9e6017a0-{}", std::process::id());
    let encoded = STANDARD.encode(&sentinel);
    let credential = Credentials::new(sentinel.as_bytes());
    let mut evidence = Vec::new();
    for echo in [false, true] {
        let flags: &[_] = if echo { &["--echo-pass"] } else { &[] };
        let fixture = Fixture::start(flags, Some(sentinel.as_bytes()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fixture.connect(&fixture.provider(), &credential, None, &step())
        }));
        match result {
            Ok(Ok(ConnectOutcome::Connected(session))) if !echo => session.close(&step()).unwrap(),
            Ok(Err(error)) if echo => {
                evidence.push(format!("{error:?}"));
                assert_eq!(error, ProviderError::AuthFailed);
            }
            Err(payload) => {
                let text = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("");
                assert!(!text.contains(&sentinel) && !text.contains(&encoded));
                panic!("provider panicked");
            }
            _ => panic!("unexpected login result"),
        }
        assert_eq!(fixture.events().matches("PASS TLS\n").count(), 1);
        evidence.push(fs::read_to_string(fixture.work.path().join("fixture.log")).unwrap());
        evidence.push(fixture.events());
    }
    assert_eq!(credential.calls(), 2);
    let trace = TRACE.0.lock().unwrap();
    assert!(trace.iter().any(|line| line.starts_with("TRACE rustls::")));
    for line in trace.iter().chain(evidence.iter()) {
        assert!(
            !line.contains(&sentinel) && !line.contains(&encoded),
            "secret entered trace or diagnostics"
        );
    }
}
