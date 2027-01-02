// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! OpenSSH integration. The inner test and its server use a private account
//! database and process namespace. The test executable also handles askpass
//! through the same entry point mixd uses.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use remote::sftp::{SftpProvider, askpass};
use remote::{
    AuthSelection, BytePath, ConnectOutcome, ConnectRequest, CredentialHandle, CredentialKind,
    CredentialSource, DeleteOutcome, Endpoint, MkdirOutcome, PageBudget, Provider, ProviderError,
    ReadExtent, RenameMode, RenameOutcome, Secret, Session, SessionRole, Step,
};
use remote::{HostKeyIdentity, KnownHostsOptions, KnownHostsRef, TrustBinding};

pub(crate) const ACCOUNT: &str = "fixture-sftp";
const FIXTURE_ENV: [(&str, &str); 6] = [
    ("HOME", "/home/user"),
    ("USER", "fixture-user"),
    ("LOGNAME", "fixture-login"),
    ("PATH", "/usr/bin:/home/user/fixture-bin"),
    ("SHELL", "/bin/sh"),
    ("XDG_RUNTIME_DIR", "/home/user/fixture-runtime"),
];

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    if let [_, mode, prompt] = args.as_slice()
        && mode == "--probe-parent"
    {
        let path = std::env::var_os("MIXD_SFTP_ASKPASS_SOCKET").unwrap();
        let token = std::env::var("MIXD_SFTP_ASKPASS_TOKEN").unwrap();
        refuse_helper(Path::new(&path), &token, prompt.as_encoded_bytes());
        return ExitCode::SUCCESS;
    }
    if let Some(mode) = args
        .first()
        .and_then(|name| Path::new(name).file_name())
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("sftp-peer-"))
    {
        protocol_peer(mode, &args);
        return ExitCode::SUCCESS;
    }
    intercept_askpass(&args);
    if let Some(ok) = askpass(&args) {
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if let [_, mode, root] = args.as_slice()
        && mode == "--inside"
    {
        exercise(Path::new(root));
        return ExitCode::SUCCESS;
    }
    let scratch = Scratch::new();
    let root = &scratch.0;
    let exe = std::env::current_exe().unwrap();
    let mut fixture = namespace(root, &exe);
    assert!(
        fixture
            .arg("--inside")
            .arg(root)
            .status()
            .unwrap()
            .success(),
        "private OpenSSH fixture failed"
    );
    ExitCode::SUCCESS
}

fn namespace(root: &Path, exe: &Path) -> Command {
    fs::write(root.join("passwd"), format!("{ACCOUNT}:x:1000:1000:Fixture:{}:/usr/bin/false\nsshd:x:65534:65534:SSH:/:/usr/bin/false\n", root.display())).unwrap();
    fs::write(
        root.join("group"),
        format!("{ACCOUNT}:x:1000:\nsshd:x:65534:\n"),
    )
    .unwrap();
    fs::write(
        root.join("shadow"),
        format!("{ACCOUNT}:fixture-disabled:1:0:99999:7:::\n"),
    )
    .unwrap();
    fs::write(
        root.join("nsswitch.conf"),
        "passwd: files\ngroup: files\nshadow: files\n",
    )
    .unwrap();
    let mut command = Command::new("/usr/bin/bwrap");
    command
        .env_clear()
        .envs(FIXTURE_ENV)
        .env("MIXD_FIXTURE_SERVICE_ONLY", "fixture-value")
        .args([
            "--unshare-user",
            "--uid",
            "1000",
            "--gid",
            "1000",
            "--unshare-pid",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/run",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/run/sshd",
        ])
        .arg("--bind")
        .arg(root)
        .arg(root)
        .arg("--ro-bind")
        .arg(root.join("passwd"))
        .arg("/etc/passwd")
        .arg("--ro-bind")
        .arg(root.join("group"))
        .arg("/etc/group")
        .arg("--ro-bind")
        .arg(root.join("shadow"))
        .arg("/etc/shadow")
        .arg("--ro-bind")
        .arg(root.join("nsswitch.conf"))
        .arg("/etc/nsswitch.conf")
        .arg("--")
        .arg(exe);
    command
}

#[allow(dead_code)]
pub(crate) fn queue_namespace(test: &str) {
    let scratch = Scratch::new();
    let root = &scratch.0;
    let exe = std::env::current_exe().unwrap();
    let status = namespace(root, &exe)
        .env("REMOTED_PROOF_REAL_SFTP_ROOT", root)
        .args(["--exact", test, "--nocapture"])
        .status()
        .unwrap();
    assert!(status.success(), "private OpenSSH queue proof failed");
}

fn protocol_peer(mode: &str, args: &[OsString]) {
    if mode == "none" {
        for (key, value) in FIXTURE_ENV {
            assert_eq!(std::env::var(key).as_deref(), Ok(value));
        }
        assert!(std::env::var_os("MIXD_FIXTURE_SERVICE_ONLY").is_none());
        assert_eq!(std::env::var("LC_ALL").as_deref(), Ok("C"));
    }
    if args.iter().any(|arg| arg == "-G") {
        println!(
            "hostname 127.0.0.1\nuser fixture-sftp\nport 22\nhostkeyalias none\nidentityfile /home/user/fixture-key"
        );
        return;
    }
    if mode == "none" && args.iter().any(|arg| arg == "-oStrictHostKeyChecking=ask") {
        assert!(!args.iter().any(|arg| arg == "-oHostKeyAlias=none"));
        let mut stdin = std::io::stdin().lock();
        assert_eq!(stdin.read(&mut [0]).unwrap(), 0);
        return;
    }
    if mode == "redact" {
        assert!(std::env::var_os("SSH_ASKPASS").is_none());
        eprintln!("/home/user/fixture-key fixture-private-token");
        eprintln!("fixture-sftp@127.0.0.1: Permission denied (publickey).");
        return;
    }
    if mode == "diagnostic-disconnect" {
        eprintln!("Received disconnect from example.org: closed");
        eprintln!("fixture-sftp@127.0.0.1: Permission denied (publickey).");
        std::process::exit(255);
    }
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut packet = Vec::new();
    let mut hello = true;
    let mut negotiated = false;
    let mut opened = false;
    let mut size = 0u64;
    let mut held = Vec::<[u8; 4]>::new();
    loop {
        let mut header = [0; 4];
        if input.read_exact(&mut header).is_err() {
            break;
        }
        let n = u32::from_be_bytes(header) as usize;
        assert!((5..=4096).contains(&n));
        packet.resize(n, 0);
        input.read_exact(&mut packet).unwrap();
        let kind = packet[0];
        let mut reply = Vec::new();
        if hello {
            assert_eq!(packet, [1, 0, 0, 0, 3]);
            reply.extend_from_slice(b"\x02\0\0\0\x03\0\0\0\x12limits@openssh.com\0\0\0\x011");
            hello = false;
        } else {
            let id = &packet[1..5];
            if !negotiated {
                assert_eq!(kind, 200);
            }
            if kind == 200 {
                reply.push(201);
                reply.extend_from_slice(id);
                for limit in [4096u64, 64, 64, 1] {
                    reply.extend_from_slice(&limit.to_be_bytes());
                }
                negotiated = true;
            } else if kind == 3 {
                let flags = if mode.starts_with("read-") {
                    1u32
                } else {
                    0x2a
                };
                assert_eq!(
                    &packet[packet.len() - 8..packet.len() - 4],
                    &flags.to_be_bytes()
                );
                if mode == "read-permission" {
                    peer_reply(&mut output, &status_reply(id, 3));
                    continue;
                }
                opened = true;
                reply.push(102);
                reply.extend_from_slice(id);
                reply.extend_from_slice(b"\0\0\0\x01h");
            } else if kind == 7 && (opened || mode.starts_with("read-") || mode == "lost-delete") {
                reply.push(105);
                reply.extend_from_slice(id);
                let known = match mode {
                    "read-mid-eof" => None,
                    "read-excess" => Some(2),
                    mode if mode.starts_with("read-") => Some(68),
                    _ => Some(size),
                };
                let flags = 4u32 + u32::from(known.is_some());
                reply.extend_from_slice(&flags.to_be_bytes());
                if let Some(size) = known {
                    reply.extend_from_slice(&size.to_be_bytes());
                }
                reply.extend_from_slice(&0o100644u32.to_be_bytes());
            } else if kind == 5 {
                reply = scripted_read(mode, id, &packet);
            } else if mode.starts_with("lost-") {
                assert_eq!(
                    kind,
                    match mode {
                        "lost-rename" => 18,
                        "lost-mkdir" => 14,
                        "lost-delete" => 13,
                        _ => unreachable!(),
                    }
                );
                let marker = Path::new(&args[0]).with_extension("operations");
                writeln!(
                    fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(marker)
                        .unwrap(),
                    "{kind}"
                )
                .unwrap();
                return;
            } else {
                let status = match kind {
                    7 => 2u32,
                    6 => {
                        let data_len =
                            u32::from_be_bytes(packet[18..22].try_into().unwrap()) as usize;
                        assert!(data_len <= 64);
                        assert_eq!(packet.len(), 22 + data_len);
                        size += data_len as u64;
                        if mode == "window" && size <= 129 * 64 {
                            held.push(id.try_into().unwrap());
                            if held.len() == 128 {
                                peer_status(&mut output, &held[0]);
                            } else if held.len() == 129 {
                                // The client must send one new request as soon
                                // as the first slot frees. Only then release
                                // the rest of the first window in reverse order.
                                for id in held[1..].iter().rev() {
                                    peer_status(&mut output, id);
                                }
                            }
                            continue;
                        }
                        if mode == "write-error" { 4 } else { 0 }
                    }
                    4 => {
                        if mode == "close-error" {
                            4
                        } else {
                            0
                        }
                    }
                    unexpected => panic!("unexpected SFTP request {unexpected}"),
                };
                reply = status_reply(id, status);
            }
        }
        peer_reply(&mut output, &reply);
    }
}

fn status_reply(id: &[u8], status: u32) -> Vec<u8> {
    let mut reply = vec![101];
    reply.extend_from_slice(id);
    reply.extend_from_slice(&status.to_be_bytes());
    reply.extend_from_slice(&[0; 8]);
    reply
}

fn peer_reply(output: &mut impl Write, reply: &[u8]) {
    output
        .write_all(&(reply.len() as u32).to_be_bytes())
        .unwrap();
    output.write_all(reply).unwrap();
    output.flush().unwrap();
}

fn scripted_read(mode: &str, id: &[u8], packet: &[u8]) -> Vec<u8> {
    let offset = u64::from_be_bytes(packet[10..18].try_into().unwrap());
    let len = u32::from_be_bytes(packet[18..22].try_into().unwrap());
    assert!(len > 0 && len <= 64);
    let data: &[u8] = match (mode, offset) {
        ("read-short", 0) => &[b'a'; 10],
        ("read-short", 10) => {
            assert_eq!(len, 54);
            &[b'a'; 54]
        }
        ("read-short" | "read-gap", 64) => b"tail",
        ("read-mid-eof", 0) => &[b'b'; 64],
        ("read-mid-eof", 64) => b"short",
        ("read-excess", 0) => b"ok",
        ("read-excess", 2) => &[b'x'; 64],
        ("read-empty", 0) => b"",
        _ => return status_reply(id, 1),
    };
    let mut reply = vec![103];
    reply.extend_from_slice(id);
    reply.extend_from_slice(&(data.len() as u32).to_be_bytes());
    reply.extend_from_slice(data);
    reply
}

fn peer_status(output: &mut impl Write, id: &[u8; 4]) {
    output.write_all(b"\0\0\0\x11\x65").unwrap();
    output.write_all(id).unwrap();
    output.write_all(&[0; 12]).unwrap();
    output.flush().unwrap();
}

fn upload_protocol(root: &Path) {
    for mode in ["ok", "write-error", "close-error", "window"] {
        let mut session = session(scripted_connect(root, mode, true).unwrap());
        let data = vec![0; if mode == "window" { 300 * 64 } else { 513 }];
        let len = data.len() as u64;
        let result = session.write_temporary(
            &remote_path(&root.join("scripted.part")),
            &mut Cursor::new(data),
            &step(),
        );
        if matches!(mode, "ok" | "window") {
            assert_eq!(result.unwrap().confirmed_size, len);
        } else {
            assert_eq!(result, Err(ProviderError::RemoteRefused));
        }
    }
}

fn scripted_connect(root: &Path, mode: &str, bound: bool) -> remote::Result<ConnectOutcome> {
    let exe = std::env::current_exe().unwrap();
    let peer = root.join(format!("sftp-peer-{mode}"));
    if !peer.exists() {
        std::os::unix::fs::symlink(&exe, &peer).unwrap();
    }
    let provider = SftpProvider::new(peer, exe, None, None).unwrap();
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 22,
        user: ACCOUNT.into(),
    };
    let auth = AuthSelection {
        kind: CredentialKind::KeyFile,
        profile_ref: None,
    };
    let trust = TrustBinding::KnownHosts(KnownHostsRef {
        options: KnownHostsOptions::default(),
        accepted_key: HostKeyIdentity {
            key_type: "ssh-ed25519".into(),
            fingerprint_sha256: [0; 32],
        },
    });
    let request = ConnectRequest {
        endpoint: &endpoint,
        role: SessionRole::Transfer,
        auth: &auth,
        credential: None,
        trust: bound.then_some(&trust),
    };
    provider.connect(&request, &NoSecret, &step())
}

fn download_protocol(root: &Path) {
    let path = remote_path(&root.join("scripted"));
    let mut expected_short = vec![b'a'; 64];
    expected_short.extend_from_slice(b"tail");
    let mut expected_mid = vec![b'b'; 64];
    expected_mid.extend_from_slice(b"short");
    for (mode, expected, expected_error) in [
        ("read-short", expected_short.as_slice(), None),
        ("read-mid-eof", expected_mid.as_slice(), None),
        ("read-gap", b"".as_slice(), Some(ProviderError::Integrity)),
        (
            "read-excess",
            b"ok".as_slice(),
            Some(ProviderError::Integrity),
        ),
        ("read-empty", b"".as_slice(), Some(ProviderError::Protocol)),
        (
            "read-permission",
            b"".as_slice(),
            Some(ProviderError::Permission),
        ),
    ] {
        let mut session = session(scripted_connect(root, mode, true).unwrap());
        let mut bytes = Vec::new();
        let result = session.read(&path, ReadExtent::Full, &mut bytes, &step());
        assert_eq!(bytes, expected, "{mode}");
        if let Some(error) = expected_error {
            assert_eq!(result, Err(error), "{mode}");
            if error == ProviderError::Permission {
                assert_eq!(session.stat(&path, &step()).unwrap().size, Some(68));
            } else {
                assert_eq!(
                    session.stat(&path, &step()),
                    Err(ProviderError::Disconnected)
                );
            }
        } else {
            assert_eq!(result.unwrap().bytes, expected.len() as u64);
        }
    }
}

fn lost_mutations(root: &Path) {
    let path = remote_path(&root.join("source"));
    let to = remote_path(&root.join("target"));
    for (mode, request) in [
        ("lost-rename", "18\n"),
        ("lost-mkdir", "14\n"),
        ("lost-delete", "13\n"),
    ] {
        let mut session = session(scripted_connect(root, mode, true).unwrap());
        match mode {
            "lost-rename" => assert_eq!(
                session.rename(&path, &to, RenameMode::Plain, &step()),
                Ok(RenameOutcome::Unknown)
            ),
            "lost-mkdir" => assert_eq!(session.mkdir(&path, &step()), Ok(MkdirOutcome::Unknown)),
            "lost-delete" => assert_eq!(session.delete(&path, &step()), Ok(DeleteOutcome::Unknown)),
            _ => unreachable!(),
        }
        assert_eq!(
            session.stat(&path, &step()),
            Err(ProviderError::Disconnected)
        );
        assert_eq!(
            fs::read_to_string(root.join(format!("sftp-peer-{mode}.operations"))).unwrap(),
            request
        );
    }
}

fn intercept_askpass(args: &[OsString]) {
    let [exe, prompt] = args else {
        return;
    };
    let exe = Path::new(exe);
    let Some(name) = exe.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Some(root) = exe.parent() else {
        return;
    };
    if name == "askpass-a" {
        let path = std::env::var_os("MIXD_SFTP_ASKPASS_SOCKET").unwrap();
        fs::write(root.join("socket.tmp"), path.into_encoded_bytes()).unwrap();
        fs::rename(root.join("socket.tmp"), root.join("socket-a")).unwrap();
        // The nested invocation inherits the valid token in its own
        // environment. It has the wrong immediate parent for OpenSSH askpass.
        assert!(
            Command::new(std::env::current_exe().unwrap())
                .arg("--probe-parent")
                .arg(prompt)
                .status()
                .unwrap()
                .success()
        );
        wait_for(|| root.join("allow-a").exists());
    } else if name == "askpass-b" {
        let path = root.join("socket-a");
        wait_for(|| path.exists());
        let token = std::env::var("MIXD_SFTP_ASKPASS_TOKEN").unwrap();
        // Use the genuine prompt at the same endpoint and this launch's token.
        // The other launch must close this socket without an answer.
        refuse_helper(
            Path::new(&fs::read_to_string(path).unwrap()),
            &token,
            prompt.as_encoded_bytes(),
        );
        let own = std::env::var_os("MIXD_SFTP_ASKPASS_SOCKET").unwrap();
        let bad = if token.starts_with('A') { "B" } else { "A" };
        let wrong_token = format!("{bad}{}", &token[1..]);
        refuse_helper(Path::new(&own), &wrong_token, prompt.as_encoded_bytes());
        fs::write(root.join("cross-rejected"), "refused").unwrap();
    }
}

fn refuse_helper(path: &Path, token: &str, prompt: &[u8]) {
    let mut stream = UnixStream::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let _ = writeln!(stream, "{token}");
    let _ = stream.write_all(prompt);
    let _ = stream.shutdown(Shutdown::Write);
    let mut reply = [0; 64];
    match stream.read(&mut reply) {
        Ok(0) => (),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => (),
        _ => panic!("the launch did not reject a mismatched helper"),
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "fixture did not reach its next state"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn ssh_processes() -> usize {
    ssh_pids().len()
}

fn ssh_pids() -> Vec<PathBuf> {
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            fs::read_link(path.join("exe"))
                .ok()?
                .ends_with("ssh")
                .then_some(path)
        })
        .collect()
}

fn assert_enrolment_clean() {
    assert!(!fs::read_dir("/tmp").unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("mixd-sftp-")
    }));
    wait_for(|| {
        !fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| fs::read(entry.path().join("environ")).ok())
            .any(|env| {
                env.split(|&byte| byte == 0)
                    .any(|var| var.starts_with(b"MIXD_SFTP_ASKPASS_TOKEN="))
            })
    });
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let output = Command::new("/usr/bin/mktemp")
            .args(["-d", "/tmp/remote-sftp-test.XXXXXXXX"])
            .output()
            .unwrap();
        assert!(output.status.success());
        Self(PathBuf::from(
            std::str::from_utf8(&output.stdout).unwrap().trim(),
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct FixtureChild(pub(crate) Child);

impl Drop for FixtureChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(binary: &str, root: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("HOME", root)
        .env("LC_ALL", "C")
        .current_dir(root);
    command
}

fn checked(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}: {}",
        command.get_program().to_string_lossy(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn key(root: &Path, name: &str, passphrase: &str) {
    checked(
        command("/usr/bin/ssh-keygen", root)
            .args(["-q", "-t", "ed25519", "-N", passphrase, "-f", name]),
    );
}

fn server(root: &Path, host_key: &str, port: u16) -> FixtureChild {
    let config = root.join("sshd.conf");
    fs::write(&config, format!("Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nStrictModes no\nUsePAM no\nPermitUserRC no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nPerSourcePenalties no\nAllowUsers {ACCOUNT}\nSubsystem sftp internal-sftp\nLogLevel VERBOSE\n", root.join(host_key).display(), root.join("sshd.pid").display(), root.join("authorised").display())).unwrap();
    let log = root.join("sshd.log");
    let mut child = FixtureChild(
        command("/usr/bin/sshd", root)
            .args(["-D", "-e", "-f"])
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let stderr = fs::read_to_string(&log).unwrap();
        if stderr.contains("Server listening on") {
            return child;
        }
        assert!(
            child.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "sshd: {stderr}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[allow(dead_code)]
pub(crate) fn queue_server(root: &Path) -> (FixtureChild, u16, PathBuf) {
    key(root, "host-queue", "");
    key(root, "identity-queue", "");
    fs::copy(root.join("identity-queue.pub"), root.join("authorised")).unwrap();
    let port = free_port();
    let daemon = server(root, "host-queue", port);
    let known = root.join("known-queue");
    let host = fs::read_to_string(root.join("host-queue.pub")).unwrap();
    fs::write(&known, format!("[127.0.0.1]:{port} {host}")).unwrap();
    let config = root.join("ssh-queue.conf");
    fs::write(&config, format!("Host queue.example\n HostName 127.0.0.1\n Port {port}\n User {ACCOUNT}\n IdentityFile {}\n UserKnownHostsFile {}\n GlobalKnownHostsFile /dev/null\n IdentitiesOnly yes\n IdentityAgent none\n", root.join("identity-queue").display(), known.display())).unwrap();
    (daemon, port, config)
}

struct Relay {
    port: u16,
    stopped: Arc<AtomicBool>,
    hold_replies: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Relay {
    fn delayed(target: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopped = Arc::new(AtomicBool::new(false));
        let hold_replies = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        let hold = Arc::clone(&hold_replies);
        let worker = std::thread::spawn(move || {
            std::thread::scope(|scope| {
                while !stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((local, _)) => {
                            let remote = TcpStream::connect(("127.0.0.1", target)).unwrap();
                            let local_reader = local.try_clone().unwrap();
                            let remote_reader = remote.try_clone().unwrap();
                            let until = &stop;
                            let hold = &hold;
                            scope.spawn(move || relay_copy(local_reader, remote, until, None));
                            scope
                                .spawn(move || relay_copy(remote_reader, local, until, Some(hold)));
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2))
                        }
                        Err(error) => panic!("fixture relay: {error}"),
                    }
                }
            })
        });
        Self {
            port,
            stopped,
            hold_replies,
            worker: Some(worker),
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap();
    }
}

fn relay_copy(
    mut input: TcpStream,
    mut output: TcpStream,
    stop: &AtomicBool,
    hold: Option<&AtomicBool>,
) {
    input
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    output
        .set_write_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut packet = [0; 16_384];
    while !stop.load(Ordering::Acquire) {
        match input.read(&mut packet) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(hold) = hold {
                    std::thread::sleep(Duration::from_millis(2));
                    while hold.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                if output.write_all(&packet[..n]).is_err() {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    let _ = output.shutdown(Shutdown::Write);
}

struct KillServer<'a> {
    server: &'a mut FixtureChild,
    killed: bool,
}

struct BadSize<'a> {
    data: Cursor<&'a [u8]>,
    path: &'a Path,
}

impl Read for BadSize<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let n = self.data.read(buffer)?;
        if n == 0 {
            fs::OpenOptions::new()
                .write(true)
                .open(self.path)?
                .set_len(1 << 20)?;
        }
        Ok(n)
    }
}

impl Write for KillServer<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if !self.killed {
            // Kill the listener and its SSH session processes inside the test's
            // PID namespace. Every PID came from this fixture ancestor.
            let root = self.server.0.id();
            let mut tree = vec![root];
            let mut idx = 0;
            while let Some(&pid) = tree.get(idx) {
                if let Ok(children) = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
                {
                    tree.extend(
                        children
                            .split_ascii_whitespace()
                            .filter_map(|pid| pid.parse::<u32>().ok()),
                    );
                }
                idx += 1;
            }
            for pid in tree.into_iter().rev() {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
            self.server.0.wait()?;
            self.killed = true;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct NoSecret;

impl CredentialSource for NoSecret {
    fn password(&self, _: &CredentialHandle, _: &Step<'_>) -> remote::Result<Secret> {
        panic!("SFTP must never read the password store");
    }
}

fn step() -> Step<'static> {
    Step {
        deadline: Instant::now() + Duration::from_secs(6),
        cancelled: &|| false,
    }
}

fn connect(
    provider: &SftpProvider,
    port: u16,
    profile: &str,
    kind: CredentialKind,
) -> remote::Result<ConnectOutcome> {
    connect_step(provider, port, profile, kind, &step())
}

fn connect_step(
    provider: &SftpProvider,
    port: u16,
    profile: &str,
    kind: CredentialKind,
    step: &Step<'_>,
) -> remote::Result<ConnectOutcome> {
    provider.connect(
        &ConnectRequest {
            endpoint: &Endpoint {
                host: "127.0.0.1".into(),
                port,
                user: ACCOUNT.into(),
            },
            auth: &AuthSelection {
                kind,
                profile_ref: Some(profile.into()),
            },
            role: SessionRole::Transfer,
            credential: None,
            trust: None,
        },
        &NoSecret,
        step,
    )
}

fn cancel_when_running<T>(operation: impl FnOnce(&Step<'_>) -> T) -> T {
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            cancel.store(true, Ordering::Release);
        });
        let cancelled = || cancel.load(Ordering::Acquire);
        operation(&Step {
            deadline: Instant::now() + Duration::from_secs(6),
            cancelled: &cancelled,
        })
    })
}

struct StopAtIo<'a> {
    cancel: &'a AtomicBool,
    wrote_chunk: bool,
}

impl Read for StopAtIo<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        buffer.fill(8);
        if self.wrote_chunk {
            self.cancel.store(true, Ordering::Release);
        }
        self.wrote_chunk = true;
        Ok(buffer.len())
    }
}

impl Write for StopAtIo<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.cancel.store(true, Ordering::Release);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn cancelled_transfers(provider: &SftpProvider, port: u16, root: &Path) {
    let bytes = vec![0; 512 * 1024];
    let source = root.join("cancel-read");
    fs::write(&source, bytes).unwrap();

    for read in [true, false] {
        let mut working =
            session(connect(provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
        let cancel = AtomicBool::new(false);
        let signal = || cancel.load(Ordering::Acquire);
        let step = Step {
            deadline: Instant::now() + Duration::from_secs(6),
            cancelled: &signal,
        };
        let mut stop = StopAtIo {
            cancel: &cancel,
            wrote_chunk: false,
        };
        if read {
            assert_eq!(
                working.read(&remote_path(&source), ReadExtent::Full, &mut stop, &step),
                Err(ProviderError::Cancelled)
            );
        } else {
            assert_eq!(
                working.write_temporary(&remote_path(&root.join("cancel-write")), &mut stop, &step),
                Err(ProviderError::Cancelled)
            );
        }
        wait_for(|| ssh_processes() == 0);
    }

    let mut working =
        session(connect(provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
    let mut listing = working.list(&remote_path(root), &step()).unwrap();
    let cancelled = Step {
        deadline: step().deadline,
        cancelled: &|| true,
    };
    assert!(matches!(
        listing.next_page(
            PageBudget {
                entries: 2,
                encoded_bytes: 8192
            },
            &cancelled
        ),
        Err(ProviderError::Cancelled)
    ));
    assert!(matches!(
        listing.next_page(
            PageBudget {
                entries: 2,
                encoded_bytes: 8192
            },
            &step()
        ),
        Err(ProviderError::Disconnected)
    ));
    wait_for(|| ssh_processes() == 0);

    let mut working =
        session(connect(provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
    let mut listing = working.list(&remote_path(root), &step()).unwrap();
    let children = ssh_pids();
    assert_eq!(children.len(), 1);
    drop(working);
    wait_for(|| children.iter().all(|pid| !pid.exists()));
    assert!(matches!(
        listing.next_page(
            PageBudget {
                entries: 2,
                encoded_bytes: 8192
            },
            &step()
        ),
        Err(ProviderError::Disconnected)
    ));

    struct UnwindAtIo(bool);
    impl Read for UnwindAtIo {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            assert!(!self.0, "unwind during an upload");
            self.0 = true;
            buffer.fill(0);
            Ok(buffer.len())
        }
    }
    impl Write for UnwindAtIo {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            panic!("unwind during a download");
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    for read in [true, false] {
        let mut working =
            session(connect(provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut io = UnwindAtIo(false);
            if read {
                working
                    .read(&remote_path(&source), ReadExtent::Full, &mut io, &step())
                    .unwrap();
            } else {
                working
                    .write_temporary(&remote_path(&root.join("drop-write")), &mut io, &step())
                    .unwrap();
            }
        }));
        std::panic::set_hook(hook);
        assert!(unwound.is_err());
        drop(working);
        wait_for(|| ssh_processes() == 0);
    }
}

fn session(outcome: ConnectOutcome) -> Box<dyn Session> {
    let ConnectOutcome::Connected(session) = outcome else {
        panic!("expected a strict session");
    };
    session
}

fn check_error(result: remote::Result<ConnectOutcome>, expected: ProviderError) {
    match result {
        Err(error) => assert_eq!(error, expected),
        Ok(_) => panic!("expected {expected:?}"),
    }
}

fn remote_path(path: &Path) -> BytePath {
    use std::os::unix::ffi::OsStrExt;
    BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap()
}

fn exercise(root: &Path) {
    assert_eq!(
        std::env::var("MIXD_FIXTURE_SERVICE_ONLY").as_deref(),
        Ok("fixture-value")
    );
    assert_eq!(
        Command::new("/usr/bin/id")
            .arg("-un")
            .output()
            .unwrap()
            .stdout,
        b"fixture-sftp\n"
    );
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    upload_protocol(root);
    download_protocol(root);
    lost_mutations(root);
    let existing = session(scripted_connect(root, "none", false).unwrap());
    assert!(existing.identity().trust.is_none());
    drop(existing);
    assert_enrolment_clean();
    let Err(error) = scripted_connect(root, "redact", true) else {
        panic!("expected a typed login error");
    };
    assert_eq!(error, ProviderError::AuthFailed);
    let returned = format!("{error:?} {}", serde_json::to_string(&error).unwrap());
    assert!(!returned.contains("fixture-private-token"));
    assert!(!returned.contains("/home/user/fixture-key"));
    for bound in [false, true] {
        check_error(
            scripted_connect(root, "diagnostic-disconnect", bound),
            ProviderError::Disconnected,
        );
    }
    for name in ["host-a", "host-b", "jump", "identity"] {
        key(root, name, "");
    }
    key(root, "encrypted", "synthetic-passphrase");
    let pubkey = fs::read_to_string(root.join("identity.pub")).unwrap();
    let encrypted = fs::read_to_string(root.join("encrypted.pub")).unwrap();
    fs::write(root.join("authorised"), format!("{pubkey}{encrypted}")).unwrap();
    let known = root.join("known_hosts");
    let cfg = root.join("ssh.conf");
    let port = free_port();
    let mut sshd = server(root, "host-a", port);
    fs::write(&known, "").unwrap();
    fs::write(&cfg, format!("Host proxy.example.org\n ProxyCommand /usr/bin/false\n IdentityFile {}\nHost key.example.org\n IdentityFile {}\nHost encrypted.example.org\n IdentityFile {}\nHost *\n Hostname 127.0.0.1\n UserKnownHostsFile {}\n GlobalKnownHostsFile /dev/null\n BatchMode yes\n CheckHostIP yes\n NoHostAuthenticationForLocalhost yes\n LogLevel QUIET\n", root.join("identity").display(), root.join("identity").display(), root.join("encrypted").display(), known.display())).unwrap();
    let exe = std::env::current_exe().unwrap();
    let provider =
        SftpProvider::new("/usr/bin/ssh".into(), exe.clone(), Some(cfg.clone()), None).unwrap();
    check_error(
        connect(&provider, port, "key.example.org", CredentialKind::Password),
        ProviderError::Unsupported,
    );
    check_error(
        connect(
            &provider,
            port,
            "proxy.example.org",
            CredentialKind::KeyFile,
        ),
        ProviderError::Unsupported,
    );
    let missing = SftpProvider::new(
        root.join("absent-ssh"),
        exe.clone(),
        Some(cfg.clone()),
        None,
    )
    .unwrap();
    check_error(
        connect(&missing, port, "key.example.org", CredentialKind::KeyFile),
        ProviderError::EdgeMissing,
    );
    let blackhole = TcpListener::bind("127.0.0.1:0").unwrap();
    let blackhole_port = blackhole.local_addr().unwrap().port();
    let start = Instant::now();
    check_error(
        cancel_when_running(|step| {
            connect_step(
                &provider,
                blackhole_port,
                "key.example.org",
                CredentialKind::KeyFile,
                step,
            )
        }),
        ProviderError::Cancelled,
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    wait_for(|| ssh_processes() == 0);
    assert_enrolment_clean();
    let start = Instant::now();
    let expired = Step {
        deadline: start + Duration::from_millis(120),
        cancelled: &|| false,
    };
    check_error(
        connect_step(
            &provider,
            blackhole_port,
            "key.example.org",
            CredentialKind::KeyFile,
            &expired,
        ),
        ProviderError::Timeout,
    );
    assert!(start.elapsed() < Duration::from_secs(1));
    wait_for(|| ssh_processes() == 0);
    assert_enrolment_clean();
    drop(blackhole);
    let ConnectOutcome::Waiting {
        pending: cancelled, ..
    } = connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap()
    else {
        panic!("expected enrolment");
    };
    let cancel = Step {
        deadline: step().deadline,
        cancelled: &|| true,
    };
    assert!(matches!(
        cancelled.accept(&NoSecret, &cancel),
        Err(ProviderError::Cancelled)
    ));
    assert_eq!(fs::read_to_string(&known).unwrap(), "");
    wait_for(|| ssh_processes() == 0);
    assert_enrolment_clean();

    let configure_helper = |name: &str| {
        let helper = root.join(name);
        std::os::unix::fs::symlink(&exe, &helper).unwrap();
        SftpProvider::new("/usr/bin/ssh".into(), helper, Some(cfg.clone()), None).unwrap()
    };
    let a = configure_helper("askpass-a");
    let b = configure_helper("askpass-b");
    let pending = std::thread::scope(|scope| {
        let a = scope.spawn(|| connect(&a, port, "key.example.org", CredentialKind::KeyFile));
        wait_for(|| root.join("socket-a").exists());
        let b = connect(&b, port, "key.example.org", CredentialKind::KeyFile);
        fs::write(root.join("allow-a"), "continue").unwrap();
        let ConnectOutcome::Waiting { pending, .. } = a.join().unwrap().unwrap() else {
            panic!("first launch must wait");
        };
        let ConnectOutcome::Waiting {
            pending: dropped, ..
        } = b.unwrap()
        else {
            panic!("second launch must wait");
        };
        assert_eq!(
            fs::read_to_string(root.join("cross-rejected")).unwrap(),
            "refused"
        );
        let children = ssh_pids();
        assert_eq!(children.len(), 2);
        drop(dropped);
        wait_for(|| children.iter().filter(|pid| pid.exists()).count() == 1);
        pending
    });
    assert_eq!(fs::read_to_string(&known).unwrap(), "");
    let plain = fs::read_to_string(&cfg).unwrap();
    fs::write(
        &cfg,
        format!("Host key.example.org\n HostName 127.0.0.2\n ProxyCommand /usr/bin/false\n{plain}"),
    )
    .unwrap();
    let mut working = pending.accept(&NoSecret, &step()).unwrap();
    fs::write(&cfg, plain).unwrap();
    assert_enrolment_clean();
    assert!(working.identity().trust.is_some());
    assert_eq!(working.identity().endpoint.host, "127.0.0.1");
    assert_eq!(working.identity().endpoint.port, port);
    let mut existing =
        session(connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
    assert!(existing.identity().trust.is_none());

    let directory = root.join("transfer");
    working.mkdir(&remote_path(&directory), &step()).unwrap();
    let temporary = directory.join("upload.part");
    let final_name = directory.join("file");
    let data: Vec<_> = (0..8 * 1024 * 1024 + 17).map(|i| (i % 251) as u8).collect();
    let completion = working
        .write_temporary(&remote_path(&temporary), &mut Cursor::new(&data), &step())
        .unwrap();
    assert_eq!(completion.confirmed_size, data.len() as u64);
    fs::write(&final_name, b"replacement target").unwrap();
    assert!(working.capabilities().atomic_rename);
    assert!(!working.capabilities().no_clobber_rename);
    assert_eq!(
        working
            .rename(
                &remote_path(&temporary),
                &remote_path(&final_name),
                RenameMode::AtomicReplace,
                &step()
            )
            .unwrap(),
        RenameOutcome::Renamed
    );
    let offset = 63_027;
    let mut downloaded = Vec::new();
    working
        .read(
            &remote_path(&final_name),
            ReadExtent::OffsetToEof(offset as u64),
            &mut downloaded,
            &step(),
        )
        .unwrap();
    assert_eq!(downloaded, data[offset..]);
    let mut listing = working.list(&remote_path(&directory), &step()).unwrap();
    let page = listing
        .next_page(
            PageBudget {
                entries: 4,
                encoded_bytes: 4096,
            },
            &step(),
        )
        .unwrap();
    assert_eq!(page.entries()[0].name.as_bytes(), b"file");
    assert!(!page.more());
    let terminal = listing
        .next_page(
            PageBudget {
                entries: 4,
                encoded_bytes: 4096,
            },
            &step(),
        )
        .unwrap();
    assert!(!terminal.more() && terminal.entries().is_empty());
    drop(listing);
    let mut tiny_session =
        session(connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
    let mut tiny_listing = tiny_session
        .list(&remote_path(&directory), &step())
        .unwrap();
    assert!(matches!(
        tiny_listing.next_page(
            PageBudget {
                entries: 4,
                encoded_bytes: 1
            },
            &step()
        ),
        Err(ProviderError::Protocol)
    ));
    assert!(matches!(
        tiny_listing.next_page(
            PageBudget {
                entries: 4,
                encoded_bytes: 4096
            },
            &step()
        ),
        Err(ProviderError::Disconnected)
    ));
    assert_eq!(
        working.delete(&remote_path(&directory), &step()),
        Ok(DeleteOutcome::Refused)
    );
    let missing = remote_path(&directory.join("missing"));
    assert_eq!(
        working.read(&missing, ReadExtent::Full, &mut Vec::new(), &step()),
        Err(ProviderError::NotFound)
    );
    let file = remote_path(&final_name);
    assert_eq!(
        working.write_temporary(&file, &mut Cursor::new(b"collision"), &step()),
        Err(ProviderError::Exists)
    );
    assert_eq!(
        working.read(
            &file,
            ReadExtent::OffsetToEof(data.len() as u64 + 1),
            &mut Vec::new(),
            &step()
        ),
        Err(ProviderError::Integrity)
    );
    assert_eq!(
        working
            .stat(&remote_path(&final_name), &step())
            .unwrap()
            .size,
        Some(data.len() as u64)
    );
    let unfinished = existing.list(&remote_path(&directory), &step()).unwrap();
    drop(unfinished);
    wait_for(|| ssh_processes() == 1);
    assert_eq!(
        existing.stat(&remote_path(&final_name), &step()),
        Err(ProviderError::Disconnected)
    );
    working.delete(&remote_path(&final_name), &step()).unwrap();
    working.delete(&remote_path(&directory), &step()).unwrap();
    working.close(&step()).unwrap();
    wait_for(|| ssh_processes() == 0);
    cancelled_transfers(&provider, port, root);
    let mut checked_size =
        session(connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap());
    let mismatched = root.join("mismatched-size");
    let mut source = BadSize {
        data: Cursor::new(b"all writes acknowledged"),
        path: &mismatched,
    };
    assert_eq!(
        checked_size.write_temporary(&remote_path(&mismatched), &mut source, &step()),
        Err(ProviderError::Integrity)
    );
    wait_for(|| ssh_processes() == 0);

    check_error(
        connect(
            &provider,
            port,
            "encrypted.example.org",
            CredentialKind::KeyFile,
        ),
        ProviderError::AuthFailed,
    );
    let agent_path = root.join("agent");
    let _agent = FixtureChild(
        command("/usr/bin/ssh-agent", root)
            .args(["-D", "-a"])
            .arg(&agent_path)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while !agent_path.exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let agent = SftpProvider::new(
        "/usr/bin/ssh".into(),
        exe,
        Some(cfg.clone()),
        Some(OsString::from(&agent_path)),
    )
    .unwrap();
    check_error(
        connect(&agent, port, "agent.example.org", CredentialKind::AgentKey),
        ProviderError::AuthFailed,
    );
    checked(
        command("/usr/bin/ssh-add", root)
            .env("SSH_AUTH_SOCK", &agent_path)
            .arg(root.join("identity")),
    );
    session(connect(&agent, port, "agent.example.org", CredentialKind::AgentKey).unwrap())
        .close(&step())
        .unwrap();

    let saved = fs::read_to_string(&known).unwrap();
    let plain_config = fs::read_to_string(&cfg).unwrap();
    let master_path = root.join("master");
    let _master = FixtureChild(
        command("/usr/bin/ssh", root)
            .args([
                "-MN",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-F",
            ])
            .arg(&cfg)
            .arg("-S")
            .arg(&master_path)
            .args(["-p", &port.to_string(), "key.example.org"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for(|| master_path.exists());
    fs::write(
        &cfg,
        format!(
            "Host key.example.org\n ControlMaster auto\n ControlPath {}\n{plain_config}",
            master_path.display()
        ),
    )
    .unwrap();
    drop(sshd);
    sshd = server(root, "host-b", port);
    check_error(
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile),
        ProviderError::TrustChanged,
    );
    // The multiplexing master still has the established, old connection.
    checked(
        command("/usr/bin/ssh", root)
            .args(["-O", "check", "-S"])
            .arg(&master_path)
            .arg("-F")
            .arg(&cfg)
            .arg("key.example.org"),
    );
    drop(_master);
    fs::write(&cfg, &plain_config).unwrap();
    drop(sshd);
    sshd = server(root, "host-a", port);
    fs::write(&known, "").unwrap();
    let ConnectOutcome::Waiting { pending, .. } =
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap()
    else {
        panic!("expected enrolment");
    };
    drop(sshd);
    sshd = server(root, "host-b", port);
    assert!(matches!(
        pending.accept(&NoSecret, &step()),
        Err(ProviderError::TrustChanged)
    ));
    drop(sshd);
    let mut sshd = server(root, "host-a", port);
    fs::write(&known, format!("@revoked {saved}")).unwrap();
    check_error(
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile),
        ProviderError::TrustRevoked,
    );
    let key = fs::read_to_string(root.join("host-a.pub")).unwrap();
    fs::write(&known, format!("other.example.org {key}")).unwrap();
    let ConnectOutcome::Waiting { pending, .. } =
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap()
    else {
        panic!("host key recorded for another name must still ask");
    };
    pending
        .accept(&NoSecret, &step())
        .unwrap()
        .close(&step())
        .unwrap();
    assert_enrolment_clean();
    let jump_port = free_port();
    let _jump = server(root, "jump", jump_port);
    fs::write(&cfg, format!("Host jump-target.example.org\n IdentityFile {}\n ProxyJump {ACCOUNT}@jump.example.org:{jump_port}\nHost jump.example.org\n NoHostAuthenticationForLocalhost no\n LogLevel INFO\n IdentityFile {}\n{plain_config}", root.join("identity").display(), root.join("identity").display())).unwrap();
    fs::write(&known, &saved).unwrap();
    check_error(
        connect(
            &provider,
            port,
            "jump-target.example.org",
            CredentialKind::KeyFile,
        ),
        ProviderError::Disconnected,
    );
    let jump = fs::read_to_string(root.join("jump.pub")).unwrap();
    fs::write(&known, format!("{saved}[127.0.0.1]:{jump_port} {jump}")).unwrap();
    session(
        connect(
            &provider,
            port,
            "jump-target.example.org",
            CredentialKind::KeyFile,
        )
        .unwrap(),
    )
    .close(&step())
    .unwrap();
    wait_for(|| ssh_processes() == 0);

    let checked_route = fs::read_to_string(&cfg).unwrap();
    fs::write(
        &cfg,
        checked_route.replacen(
            "NoHostAuthenticationForLocalhost no",
            "NoHostAuthenticationForLocalhost yes",
            1,
        ),
    )
    .unwrap();
    check_error(
        connect(
            &provider,
            port,
            "jump-target.example.org",
            CredentialKind::KeyFile,
        ),
        ProviderError::TrustInvalid,
    );
    fs::write(&cfg, checked_route).unwrap();

    let relay = Relay::delayed(port);
    let key = fs::read_to_string(root.join("host-a.pub")).unwrap();
    fs::write(&known, format!("[127.0.0.1]:{} {key}", relay.port)).unwrap();
    let mut listing_session = session(
        connect(
            &provider,
            relay.port,
            "key.example.org",
            CredentialKind::KeyFile,
        )
        .unwrap(),
    );
    let mut listing = listing_session.list(&remote_path(root), &step()).unwrap();
    relay.hold_replies.store(true, Ordering::Release);
    assert!(matches!(
        cancel_when_running(|step| listing.next_page(
            PageBudget {
                entries: 8,
                encoded_bytes: 4096
            },
            step
        )),
        Err(ProviderError::Cancelled)
    ));
    wait_for(|| ssh_processes() == 0);
    relay.hold_replies.store(false, Ordering::Release);
    let mut delayed = session(
        connect(
            &provider,
            relay.port,
            "key.example.org",
            CredentialKind::KeyFile,
        )
        .unwrap(),
    );
    let slow_path = root.join("slow-transfer");
    let slow_data: Vec<u8> = (0..2 * 1024 * 1024 + 63).map(|i| (i % 251) as u8).collect();
    delayed
        .write_temporary(
            &remote_path(&slow_path),
            &mut Cursor::new(&slow_data),
            &step(),
        )
        .unwrap();
    let mut sink = Vec::new();
    delayed
        .read(
            &remote_path(&slow_path),
            ReadExtent::OffsetToEof(993),
            &mut sink,
            &step(),
        )
        .unwrap();
    assert_eq!(sink, slow_data[993..]);
    let mut killer = KillServer {
        server: &mut sshd,
        killed: false,
    };
    assert!(
        delayed
            .read(
                &remote_path(&slow_path),
                ReadExtent::Full,
                &mut killer,
                &step()
            )
            .is_err()
    );
    assert!(
        killer.killed,
        "the server must be killed after data reaches the sink"
    );
    wait_for(|| ssh_processes() == 0);
    assert_enrolment_clean();
    println!("private OpenSSH enrolment, key file, agent, revocation and SFTP round trip passed");
}
