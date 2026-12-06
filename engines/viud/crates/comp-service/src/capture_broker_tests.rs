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

#[test]
fn selection_and_connect_refuse_untrusted_endpoints() {
    let broker = test_broker::Broker::start();
    for scenario in [
        "foreign", "missing", "relative", "tcp", "swap", "mode", "peer",
    ] {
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
        if scenario == "foreign" && unsafe { libc::geteuid() } == 0 {
            use std::os::unix::ffi::OsStrExt;
            let path = std::ffi::CString::new(endpoint.as_os_str().as_bytes()).unwrap();
            // SAFETY: a live C path to this fixture's own socket; no process
            // credentials change and Directory owns the complete cleanup.
            assert_eq!(unsafe { libc::chown(path.as_ptr(), 65534, !0) }, 0);
        }
        let config = root.0.join("node.conf.mix");
        // No noded.account, even on hosts where the default noded user exists.
        std::fs::write(
            &config,
            serde_json::json!({"noded":{"unix_socket":endpoint}}).to_string(),
        )
        .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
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
            .env_remove("MIX_SESSION_FD")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{scenario}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if scenario == "peer" {
            // SO_PEERCRED refusal closes before WebSocket setup or any header.
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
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
    match scenario.as_str() {
        // Inject the compositor identity instead of requiring root/chown:
        // genuine kernel socket metadata is foreign to this selected euid.
        "foreign" if own.uid != 0 => own.uid = own.uid.wrapping_add(1),
        "missing" => url = format!("unix://{}/missing.sock", root.display()),
        "relative" => url = "unix://relative/bus.sock".into(),
        "tcp" => url = std::env::var("CAPTURE_SELECTION_TCP").unwrap(),
        _ => {}
    }
    let selected = broker_options_for(&url, own).await;
    if matches!(scenario.as_str(), "foreign" | "missing" | "relative") {
        assert_eq!(selected.unwrap_err(), "caller_unverified");
        return; // No connector exists on refusal, matching port.rs's ? guard.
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
        "peer" => assert!(matches!(
            error.endpoint_cause(),
            ConnectError::PeerCredentials
        )),
        _ => unreachable!(),
    }
}
