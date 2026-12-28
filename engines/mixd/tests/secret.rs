// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Production broker and hardened service in an isolated session.
#![cfg(all(feature = "secret", feature = "noded", target_os = "linux"))]
use bus::native_client::{
    BrokerAccount, NodedClient, UnixConnectOptions, UnixConnectOutcome, VerifiedConnection,
};
use serde_json::json;
use std::{
    fs,
    io::Read,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::time::sleep;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Process {
    async fn terminate(&mut self) {
        // SAFETY: this child has not been reaped and its pid cannot be reused.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < until, "SIGTERM did not stop secret");
            sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn connect(dir: &Path, name: &str, broker: &mut Process) -> VerifiedConnection {
    let mut options = UnixConnectOptions::new(BrokerAccount {
        // SAFETY: credential getters take no arguments.
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
    });
    let socket = dir.join("run/bus.sock");
    options.endpoint = Some(socket.clone());
    options.default_endpoints.clear();
    options.require_native_session = true;
    let url = format!("unix://{}", socket.display());
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(broker.0.try_wait().unwrap().is_none(), "broker exited");
        if let Ok(UnixConnectOutcome::VerifiedUnix(client)) =
            NodedClient::connect_unix(name, &url, &options, None).await
        {
            return client;
        }
        assert!(Instant::now() < until, "verified broker unavailable");
        sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn hardened_secret_survives_restart_on_real_noded() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for sub in ["etc", "var", "run", "home", "log"] {
        fs::create_dir(dir.join(sub)).unwrap();
    }
    let socket = dir.join("run/bus.sock");
    let config = dir.join("etc/node.conf.mix");
    let node = json!({"node":"example","wg_ip":std::net::Ipv4Addr::LOCALHOST,
        "noded":{"port":0,"unix_socket":socket}});
    fs::write(&config, node.to_string()).unwrap();
    fs::write(
        dir.join("etc/mesh.conf.mix"),
        r#"{"node_name":"example","peers":[]}"#,
    )
    .unwrap();
    let user = Command::new("id").arg("-un").output().unwrap();
    assert!(user.status.success());
    let user = String::from_utf8(user.stdout).unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_mixd"));
    symlink(binary, dir.join("noded")).unwrap();
    let start = |exe: &Path, args: &[&str]| {
        Process(
            Command::new(exe)
                .args(args)
                .env_clear()
                .current_dir(dir)
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", dir.join("home"))
                .env("MIX_RUN", dir.join("run"))
                .env("MIX_VAR", dir.join("var"))
                .env("MIX_ETC", dir.join("etc"))
                .env("MIX_NODE_CONFIG", &config)
                .env("MIX_BUS_SOCKET", &socket)
                .env("MIX_NODED_URL", format!("unix://{}", socket.display()))
                .env("MIX_BROKER_ACCOUNT", user.trim())
                .env("LOGS_DIRECTORY", dir.join("log"))
                .stderr(if args.starts_with(&["run", "secret"]) {
                    Stdio::piped()
                } else {
                    Stdio::inherit()
                })
                .spawn()
                .unwrap(),
        )
    };
    let mut strict = start(binary, &["run", "secret", "--require-broker-unit"]);
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        if let Some(status) = strict.0.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(
            Instant::now() < until,
            "secret started without a system unit"
        );
        sleep(Duration::from_millis(20)).await;
    }
    let mut log = String::new();
    strict
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    assert!(
        log.contains("--require-broker-unit needs an instanced system service"),
        "{log}"
    );
    assert!(!dir.join("var/secret").exists());

    let mut broker = start(&dir.join("noded"), &["serve", "--no-monitor", "--no-log"]);
    let app = connect(dir, "example-app", &mut broker).await;
    let agent = connect(dir, "mcp-100-abcd", &mut broker).await;
    let app = app.client();
    let mut id = None;
    let login = dir.join("var/secret/login.mx");
    for expected in ["absent", "unlocked", "unsafe_permissions"] {
        if expected == "unsafe_permissions" {
            fs::set_permissions(&login, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let mut service = start(binary, &["run", "secret"]);
        let until = Instant::now() + Duration::from_secs(12);
        loop {
            assert!(service.0.try_wait().unwrap().is_none(), "secret exited");
            if let Ok(props) = app.call("secret", "secret.props.get", json!({})).await {
                assert_eq!(props["state"], expected);
                assert_eq!(props["broker_unit_binding"], false);
                break;
            }
            assert!(Instant::now() < until, "secret did not register");
            sleep(Duration::from_millis(40)).await;
        }
        if id.is_none() {
            let body = json!({"label":"fixture","secret":"c3ludGhldGlj",
                "attributes":{"type":"example"},"content_type":"text/plain"});
            let created = app
                .call("secret", "secret.item.create", body)
                .await
                .unwrap();
            id = Some(created["id"].as_str().unwrap().to_owned());
        }
        let batch = json!({"ids":[id]});
        if expected == "unsafe_permissions" {
            assert_eq!(
                login.metadata().unwrap().permissions().mode() & 0o777,
                0o640
            );
            fs::set_permissions(&login, fs::Permissions::from_mode(0o600)).unwrap();
            app.call("secret", "secret.unlock", batch.clone())
                .await
                .unwrap();
        }
        let reply = app
            .call("secret", "secret.item.get", batch.clone())
            .await
            .unwrap();
        assert!(reply["items"][0]["secret"] == "c3ludGhldGlj");
        let (rc, refusal, _) = agent
            .client()
            .call_with_headers_raw(
                "secret",
                "secret.item.get",
                &Default::default(),
                &batch.to_string(),
            )
            .await
            .unwrap();
        assert_eq!(rc, 10);
        assert!(refusal.contains("forbidden"));
        service.terminate().await;
        let mut log = String::new();
        service
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut log)
            .unwrap();
        assert!(log.contains("broker system unit is not checked"), "{log}");
    }
}
