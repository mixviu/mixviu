// SPDX-License-Identifier: MIT OR Apache-2.0
//! Re-exec keeps broker configuration out of the parallel test process's env.
use super::*;
use bus::native_client::{BrokerAccount, ConnectError, NodedClient};
use std::io::Read;
use std::os::unix::{fs::PermissionsExt, net::UnixListener};
use std::path::PathBuf;

struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn account_name(uid: u32) -> String {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0_u8; 65536];
    let mut result = std::ptr::null_mut();
    // SAFETY: output and backing buffer remain live through copying pw_name.
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    assert!(rc == 0 && !result.is_null());
    // SAFETY: successful NSS lookup initialised the entry and its C string.
    unsafe {
        std::ffi::CStr::from_ptr(entry.assume_init().pw_name)
            .to_str()
            .unwrap()
            .to_owned()
    }
}

fn set_owner(path: &std::path::Path, uid: u32) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: live C path to our own fixture; no process credentials change.
    assert_eq!(unsafe { libc::chown(path.as_ptr(), uid, !0) }, 0);
}

struct BrokerProcess(std::process::Child);
impl Drop for BrokerProcess {
    fn drop(&mut self) {
        // EOF lets the broker fixture drop its socket and scratch directory.
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

fn legacy_broker(listener: UnixListener) {
    use futures_util::{SinkExt, StreamExt};
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let deadline =
                bus::client::initial_connect_backoff_budget() + std::time::Duration::from_secs(5);
            tokio::time::timeout(deadline, async {
            let listener = tokio::net::UnixListener::from_std(listener).unwrap();
            for _ in 0..bus::MAX_INITIAL_ATTEMPTS {
            let (socket, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
            let request = ws.next().await.unwrap().unwrap();
            let request = bus::parse(request.to_text().unwrap()).unwrap();
            assert_eq!(request.get("command"), Some("noded.ping"));
            // Ordinary ABP works, but native-session is deliberately absent.
            let reply = bus::BusMessage::new()
                .with_header("type", "response").with_header("from", "noded")
                .with_header("command", "noded.ping").with_header("rc", "0")
                .with_header("id", request.get("id").unwrap()).with_body("{\"extensions\":{}}")
                .to_wire();
            ws.send(tokio_tungstenite::tungstenite::Message::Text(reply.into())).await.unwrap();
            while let Some(frame) = ws.next().await {
                match frame {
                    Ok(tokio_tungstenite::tungstenite::Message::Close(_)) | Err(_) => break,
                    Ok(frame) => assert!(!frame.is_text() && !frame.is_binary(),
                        "no registration or capture response may follow failed native negotiation"),
                }
            }
            }
        }).await.expect("legacy broker refusal deadline");
        });
}

#[test]
fn configured_foreign_broker_connects() {
    use std::os::unix::{fs::MetadataExt, process::CommandExt};
    // A separate process lets root exercise genuine foreign socket ownership
    // AND matching SO_PEERCRED without changing this test runner's credentials.
    let actual_uid = unsafe { libc::geteuid() };
    let broker_uid = if actual_uid == 0 { 65534 } else { actual_uid };
    let root =
        Directory(PathBuf::from("/tmp").join(format!("capture-configured-{}", std::process::id())));
    std::fs::create_dir(&root.0).unwrap();
    std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(0o755)).unwrap();
    if actual_uid == 0 {
        set_owner(&root.0, broker_uid);
    }
    let ready = root.0.join("ready");
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "capture_admission::broker_tests::isolated_broker_child",
            "--nocapture",
        ])
        .env("CAPTURE_BROKER_READY", &ready)
        .stdin(std::process::Stdio::piped());
    if actual_uid == 0 {
        command.uid(broker_uid).gid(65534);
    }
    let mut broker = BrokerProcess(command.spawn().unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !ready.exists() {
        assert!(
            broker.0.try_wait().unwrap().is_none(),
            "broker exited before readiness"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "broker readiness deadline"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let endpoint = PathBuf::from(std::fs::read_to_string(&ready).unwrap());
    if actual_uid == 0 {
        set_owner(&endpoint, broker_uid);
        assert_ne!(std::fs::metadata(&endpoint).unwrap().uid(), actual_uid);
    }
    for scenario in ["positive", "positive_env", "peer_identity"] {
        if scenario == "peer_identity" {
            if actual_uid != 0 {
                eprintln!("SKIPPED: needs root: socket activation peer identity diagnostic");
                continue;
            }
            // Socket-activation shape: the broker remains foreign, but its
            // socket is owned by viud's euid. Configuration cannot override it.
            set_owner(&endpoint, actual_uid);
            set_owner(endpoint.parent().unwrap(), actual_uid);
        }
        let name = account_name(broker_uid);
        let config = root.0.join("node.conf.mix");
        let mut settings = serde_json::json!({"noded":{"unix_socket":endpoint}});
        if scenario == "positive" {
            settings["noded"]["account"] = serde_json::json!(name);
        }
        std::fs::write(&config, settings.to_string()).unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "capture_admission::broker_tests::isolated_selection_child",
                "--nocapture",
            ])
            .env("CAPTURE_SELECTION_CASE", scenario)
            .env("CAPTURE_SELECTION_ROOT", &root.0)
            .env("CAPTURE_SELECTION_ENDPOINT", &endpoint)
            .env("MIX_NODE_CONFIG", &config)
            .env("MIX_RUN", root.0.join("run"))
            .env("MIX_ETC", &root.0)
            .env("MIX_VAR", root.0.join("var"))
            .env_remove("MIX_BROKER_ACCOUNT")
            .env_remove("MIX_BUS_SOCKET")
            .env_remove("MIX_SESSION_FD");
        if scenario == "positive_env" {
            command.env("MIX_BROKER_ACCOUNT", name);
        }
        let output = command.output().unwrap();
        if scenario == "peer_identity" {
            // Restore ownership before the foreign broker drops its fixture.
            set_owner(&endpoint, broker_uid);
            set_owner(endpoint.parent().unwrap(), broker_uid);
        }
        assert!(
            output.status.success(),
            "{scenario}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn isolated_broker_child() {
    let Some(ready) = std::env::var_os("CAPTURE_BROKER_READY") else {
        return;
    };
    let broker = test_broker::Broker::start();
    let pending = PathBuf::from(&ready).with_extension("pending");
    std::fs::write(&pending, broker.endpoint.to_str().unwrap()).unwrap();
    std::fs::rename(pending, ready).unwrap();
    // Parent owns stdin and the process guard; EOF also shuts down cleanly.
    let _ = std::io::stdin().read(&mut [0; 1]);
}

#[test]
fn selection_and_connect_refuse_untrusted_endpoints() {
    let broker = test_broker::Broker::start();
    for scenario in [
        "foreign",
        "connector_foreign",
        "empty_env",
        "empty_file",
        "missing",
        "relative",
        "tcp",
        "swap",
        "mode",
        "peer",
        "peer_uid",
        "non_socket",
        "legacy_protocol",
    ] {
        // CBC workers run as root, so they exercise the uid-only leg.
        // The separate peer scenario retains gid coverage for non-root runs.
        if scenario == "peer_uid" && unsafe { libc::geteuid() } != 0 {
            eprintln!("SKIPPED: needs root: peer_uid SO_PEERCRED uid coverage");
            continue;
        }
        let root = Directory(std::env::temp_dir().join(format!(
            "capture-selection-{}-{scenario}",
            std::process::id()
        )));
        std::fs::create_dir(&root.0).unwrap();
        std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = root.0.join("bus.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        listener.set_nonblocking(true).unwrap();
        // CBC runs as root: exercise a genuinely foreign-owned socket there.
        // Other users exercise the identical selection seam with an injected
        // compositor uid below, without requiring elevated test privileges.
        // SAFETY: geteuid has no preconditions.
        if matches!(
            scenario,
            "foreign" | "connector_foreign" | "empty_env" | "empty_file"
        ) && unsafe { libc::geteuid() } == 0
        {
            set_owner(&endpoint, 65534);
        }
        let config = root.0.join("node.conf.mix");
        // No noded.account, even on hosts where the default noded user exists.
        let mut settings = serde_json::json!({"noded":{"unix_socket":endpoint}});
        if scenario == "empty_file" {
            settings["noded"]["account"] = serde_json::json!("");
        }
        std::fs::write(&config, settings.to_string()).unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "capture_admission::broker_tests::isolated_selection_child",
                "--nocapture",
            ])
            .env("CAPTURE_SELECTION_CASE", scenario)
            .env("CAPTURE_SELECTION_ROOT", &root.0)
            .env("CAPTURE_SELECTION_TCP", &broker.url)
            .env("MIX_NODE_CONFIG", &config)
            .env("MIX_RUN", root.0.join("run"))
            .env("MIX_ETC", &root.0)
            .env("MIX_VAR", root.0.join("var"))
            .env_remove("MIX_BROKER_ACCOUNT")
            .env_remove("MIX_BUS_SOCKET")
            .env_remove("MIX_SESSION_FD");
        if scenario == "empty_env" {
            command.env("MIX_BROKER_ACCOUNT", "");
        }
        let legacy = (scenario == "legacy_protocol").then(|| {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || legacy_broker(listener))
        });
        let output = command.output().unwrap();
        if let Some(legacy) = legacy {
            legacy.join().unwrap();
        }
        assert!(
            output.status.success(),
            "{scenario}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if matches!(scenario, "peer" | "peer_uid") {
            // SO_PEERCRED refusal closes before WebSocket setup or any header.
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
        }
        if matches!(
            scenario,
            "foreign" | "connector_foreign" | "empty_env" | "empty_file"
        ) {
            assert!(
                matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
                "{scenario}: unconfigured account must be refused without connecting"
            );
        }
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "{scenario}: unexpected Unix connect"
        );
    }
}

#[tokio::test]
async fn isolated_selection_child() {
    let Ok(scenario) = std::env::var("CAPTURE_SELECTION_CASE") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("CAPTURE_SELECTION_ROOT").unwrap());
    let endpoint = root.join("bus.sock");
    let mut url = format!("unix://{}", endpoint.display());
    // SAFETY: credential getters have no preconditions.
    let mut own = unsafe {
        BrokerAccount {
            uid: libc::geteuid(),
            gid: libc::getegid(),
        }
    };
    let actual = own;
    if scenario == "peer_uid" && actual.uid != 0 {
        eprintln!("SKIPPED: needs root: peer_uid SO_PEERCRED uid coverage");
        return;
    }
    if matches!(
        scenario.as_str(),
        "positive" | "positive_env" | "peer_identity"
    ) {
        url = format!(
            "unix://{}",
            std::env::var("CAPTURE_SELECTION_ENDPOINT").unwrap()
        );
    }
    match scenario.as_str() {
        // Inject the compositor identity instead of requiring root/chown:
        // genuine kernel socket metadata is foreign to this selected euid.
        "foreign" | "connector_foreign" | "empty_env" | "empty_file" if own.uid != 0 => {
            own.uid = own.uid.wrapping_add(1)
        }
        "positive" | "positive_env" if own.uid != 0 => own.uid = own.uid.wrapping_add(1),
        "missing" => url = format!("unix://{}/missing.sock", root.display()),
        "relative" => url = "unix://relative/bus.sock".into(),
        "tcp" => url = std::env::var("CAPTURE_SELECTION_TCP").unwrap(),
        "non_socket" => {
            let file = root.join("file");
            std::fs::write(&file, "not a socket").unwrap();
            url = format!("unix://{}", file.display());
        }
        _ => {}
    }
    let selected = broker_options_for(&url, own).await;
    if matches!(scenario.as_str(), "peer_identity" | "legacy_protocol") {
        // Connection refusal still exhausts the production initial retry budget.
        let deadline =
            bus::client::initial_connect_backoff_budget() + std::time::Duration::from_secs(5);
        let outcome = tokio::time::timeout(
            deadline,
            crate::port::connect_broker("capture-refused-broker", &url),
        )
        .await
        .unwrap();
        let Err(crate::port::ConnectAttemptError::Retry(message)) = outcome else {
            panic!("untrusted broker must be refused before capture service registration");
        };
        if scenario == "peer_identity" {
            assert!(
                message.contains(&format!("selected uid={} gid={}", actual.uid, actual.gid)),
                "{message}"
            );
            assert!(
                message.contains("SO_PEERCRED presented uid=65534 gid=65534"),
                "{message}"
            );
            assert!(
                message
                    .contains("noded.account or MIX_BROKER_ACCOUNT must name the broker's account"),
                "{message}"
            );
        } else {
            assert!(
                message.contains("broker does not support native-session version 1"),
                "{message}"
            );
        }
        return;
    }
    if matches!(
        scenario.as_str(),
        "foreign" | "connector_foreign" | "empty_env" | "empty_file"
    ) {
        assert_eq!(
            selected.as_ref().unwrap_err(),
            "broker_account_unconfigured"
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            if actual.uid == 0 {
                // Exercise the actual PortStarter connector with real foreign
                // ownership, not just the selection helper's error value.
                crate::port::connect_broker("capture-connector-refusal", &url).await
            } else {
                // The same production connector error path without chown.
                crate::port::connect_selected_broker("capture-connector-refusal", &url, selected)
                    .await
            }
        })
        .await
        .expect("selection refusal must never attempt WebSocket setup");
        assert!(
            matches!(outcome, Err(crate::port::ConnectAttemptError::Retry(ref message)) if message == "broker_account_unconfigured")
        );
        return;
    }
    if matches!(scenario.as_str(), "missing" | "relative") {
        assert_eq!(selected.unwrap_err(), "caller_unverified");
        return;
    }
    if matches!(scenario.as_str(), "positive" | "positive_env") {
        let options = selected.unwrap().unwrap();
        let configured = bus::client_helpers::resolve_broker_account().unwrap();
        assert_ne!(own.uid, options.broker_account.uid);
        assert_eq!(options.broker_account.uid, configured.uid);
        assert_eq!(options.broker_account.gid, configured.gid);
        let client = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            if actual.uid == 0 {
                crate::port::connect_broker("capture-configured-broker", &url).await
            } else {
                crate::port::connect_selected_broker(
                    "capture-configured-broker",
                    &url,
                    Ok(Some(options)),
                )
                .await
            }
        })
        .await
        .expect("configured broker connect deadline")
        .unwrap_or_else(|_| panic!("explicit foreign broker must connect"));
        assert!(
            client.protected_recipient().await,
            "must complete verified native registration"
        );
        client.close().await;
        return;
    }
    if scenario == "tcp" {
        assert!(
            selected.unwrap().is_none(),
            "TCP must not carry discovered Unix options"
        );
        let client = bus::SupervisedClient::connect_options("capture-selection-tcp", &url)
            .connect()
            .await
            .unwrap();
        let protected = client.protected_recipient().await;
        assert!(!protected);
        assert_eq!(
            admit(Some(CommandClass::Capture), None, protected, own.uid),
            Err(Refusal::CallerUnverified)
        );
        client.close().await;
        return;
    }
    let mut options = selected.unwrap().unwrap();
    assert_eq!(options.broker_account.uid, own.uid);
    assert!(options.endpoint_only && options.require_native_session);
    assert!(!options.discover_by_ping && !options.allow_unverified_tcp_fallback);
    match scenario.as_str() {
        "swap" => {
            // Swap AFTER selecting by euid, BEFORE the native connect.
            let held = root.join("held.sock");
            std::fs::rename(&endpoint, &held).unwrap();
            std::os::unix::fs::symlink(held, &endpoint).unwrap();
        }
        "mode" => std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap(),
        // A portable credential seam: file ownership remains valid but the
        // selected gid differs from the kernel listener's gid. No setuid/root.
        "peer" => options.broker_account.gid ^= 1,
        "peer_uid" if actual.uid == 0 => {
            // Path ownership now matches the selected uid, but SO_PEERCRED
            // still describes the original root listener. Only uid differs.
            options.broker_account.uid = 65534;
            set_owner(&endpoint, 65534);
        }
        "non_socket" => {}
        _ => panic!("unknown scenario"),
    }
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        NodedClient::connect_unix("", &url, &options, None),
    )
    .await
    .expect("verification must refuse before WebSocket setup")
    .err()
    .expect("must refuse before admission");
    match scenario.as_str() {
        "swap" => assert!(matches!(
            error.endpoint_cause(),
            ConnectError::InvalidEndpoint
        )),
        "mode" => {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(matches!(
                error.endpoint_cause(),
                ConnectError::EndpointOwnership
            ));
        }
        "peer" | "peer_uid" => assert!(matches!(
            error.endpoint_cause(),
            ConnectError::PeerCredentials
        )),
        "non_socket" => assert!(matches!(
            error.endpoint_cause(),
            ConnectError::EndpointOwnership
        )),
        _ => unreachable!(),
    }
}
