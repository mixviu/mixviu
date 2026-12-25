// SPDX-License-Identifier: MIT OR Apache-2.0
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::time::Duration;

use bus::native_client::NodedClient;
use serde_json::json;

struct Process(std::process::Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
#[ignore = "tools/ci.mix test runs this with exact-revision noded (MIX_TEST_NODED_EXE)"]
async fn registers_principal_v2_and_preserves_local_unix_queries() {
    use std::os::unix::fs::PermissionsExt;

    let noded = std::env::var_os("MIX_TEST_NODED_EXE").expect("exact-revision noded");
    let config = tempfile::tempdir_in("/tmp").unwrap();
    let account = Command::new("id").arg("-un").output().unwrap();
    assert!(account.status.success());
    let account = std::str::from_utf8(&account.stdout).unwrap().trim();
    let endpoint = config.path().join("bus.sock");
    let node_config = config.path().join("node.conf.mix");
    std::fs::set_permissions(config.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
    std::fs::write(
        &node_config,
        json!({"node":"alpha", "wg_ip":"", "mesh":"example.invalid", "noded":{
            "admission":"enforce", "frame_policy":"observe", "remote_policy":"observe",
            "unix_socket":endpoint,
        }})
        .to_string(),
    )
    .unwrap();
    let _broker = Process(
        Command::new(noded)
            .env_clear()
            .env("HOME", config.path())
            .env("MIX_RUN", config.path())
            .env("MIX_VAR", config.path())
            .env("MIX_NODE_CONFIG", &node_config)
            .args([
                "serve",
                "--no-monitor",
                "--no-log",
                "--listen",
                "127.0.0.1:0",
            ])
            .spawn()
            .unwrap(),
    );
    let url = format!("unix://{}", endpoint.display());
    let _inputd = Process(
        Command::new(env!("CARGO_BIN_EXE_inputd"))
            .env_clear()
            .env("HOME", config.path())
            .env("MIX_RUN", config.path())
            .env("MIX_BUS_SOCKET", &endpoint)
            .env("MIX_BROKER_ACCOUNT", account)
            .arg("--keymap")
            .arg(config.path().join("keymap.json"))
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let local = loop {
            if endpoint.exists()
                && let Ok(client) = NodedClient::connect_anonymous(&url).await
            {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        loop {
            let services = local.call("noded", "noded.list", json!({})).await.unwrap();
            if let Some(inputd) = services
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == "inputd")
            {
                assert_eq!(inputd["meta"]["noded.principal_version"], 2);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let query = local
            .call("inputd", "input.query", json!({}))
            .await
            .unwrap();
        assert!(query["physical"].is_array(), "{query}");
    })
    .await
    .unwrap();
}

#[test]
fn executable_logging_needs_no_environment_or_installed_defaults() {
    for bad in [false, true] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_inputd"));
        child.env_clear().arg("--help");
        if bad {
            child.env(paths::env::INPUTD_LOG, "[bad");
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("Input broker"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr
                .lines()
                .filter(|line| line.contains("ignored invalid"))
                .count(),
            usize::from(bad)
        );
    }
}

#[test]
fn unit_directory_is_private_owned_and_idempotent() {
    let unit = include_str!("../units/inputd.service");
    assert!(unit.contains("ReadWritePaths=@{etc}/inputd\n"));
    assert!(!unit.contains("ReadWritePaths=@{etc}\n"));
    assert!(unit.contains("ExecStartPre=+/usr/bin/systemd-tmpfiles --create"));
    assert!(unit.contains("--keymap @{etc}/inputd/keymap.json"));
    let template = include_str!("../units/inputd.tmpfiles.conf");
    assert!(template.contains("d @{etc}/inputd 0700 root root -"));
    let exe = std::env::current_exe().unwrap();
    let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let conf = dir.path().join("inputd.conf");
    // A non-root test worker cannot chown root. Use its own numeric owner in
    // that case; root workers exercise the shipped rule unchanged.
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let rendered = template
        .replace("@{etc}", "/etc")
        .replace("root root", &format!("{uid} {gid}"));
    std::fs::write(&conf, rendered).unwrap();
    for _ in 0..2 {
        let output = Command::new("/usr/bin/systemd-tmpfiles")
            .arg("--create")
            .arg("--root")
            .arg(&root)
            .arg(&conf)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let meta = std::fs::metadata(root.join("etc/inputd")).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o700);
        assert_eq!((meta.uid(), meta.gid()), (uid, gid));
    }
}
