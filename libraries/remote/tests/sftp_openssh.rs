// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! OpenSSH integration. The inner test and its server use a private account
//! database and process namespace. The test executable also handles askpass
//! through the same entry point mixd uses.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Cursor;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use remote::sftp::{SftpProvider, askpass};
use remote::{
    AuthSelection, BytePath, ConnectOutcome, ConnectRequest, CredentialHandle, CredentialKind,
    CredentialSource, Endpoint, PageBudget, Provider, ProviderError, ReadExtent, RenameMode,
    RenameOutcome, Secret, Session, SessionRole, Step,
};

const ACCOUNT: &str = "fixture-sftp";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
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
    let exe = std::env::current_exe().unwrap();
    let status = Command::new("/usr/bin/bwrap")
        .env_clear()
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
        .arg(exe)
        .arg("--inside")
        .arg(root)
        .status()
        .unwrap();
    assert!(status.success(), "private OpenSSH fixture failed");
    ExitCode::SUCCESS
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

struct FixtureChild(Child);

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
    fs::write(&config, format!("Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nStrictModes no\nUsePAM no\nPermitUserRC no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nAllowUsers {ACCOUNT}\nSubsystem sftp internal-sftp\nLogLevel VERBOSE\n", root.join(host_key).display(), root.join("sshd.pid").display(), root.join("authorised").display())).unwrap();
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
        &step(),
    )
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
        Command::new("/usr/bin/id")
            .arg("-un")
            .output()
            .unwrap()
            .stdout,
        b"fixture-sftp\n"
    );
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["host-a", "host-b", "identity"] {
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
    fs::write(&cfg, format!("Host key.example.org\n IdentityFile {}\nHost encrypted.example.org\n IdentityFile {}\nHost *\n Hostname 127.0.0.1\n UserKnownHostsFile {}\n GlobalKnownHostsFile /dev/null\n BatchMode yes\n CheckHostIP no\n", root.join("identity").display(), root.join("encrypted").display(), known.display())).unwrap();
    let exe = std::env::current_exe().unwrap();
    let provider =
        SftpProvider::new("/usr/bin/ssh".into(), exe.clone(), Some(cfg.clone()), None).unwrap();
    let ConnectOutcome::Waiting { pending, .. } =
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap()
    else {
        panic!("unknown host must wait");
    };
    let ConnectOutcome::Waiting {
        pending: dropped, ..
    } = connect(&provider, port, "key.example.org", CredentialKind::KeyFile).unwrap()
    else {
        panic!("second launch must wait");
    };
    drop(dropped);
    assert_eq!(fs::read_to_string(&known).unwrap(), "");
    let mut working = pending.accept(&NoSecret, &step()).unwrap();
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
    drop(listing);
    assert_eq!(
        working
            .stat(&remote_path(&final_name), &step())
            .unwrap()
            .size,
        Some(data.len() as u64)
    );
    let unfinished = existing.list(&remote_path(&directory), &step()).unwrap();
    drop(unfinished);
    assert_eq!(
        existing.stat(&remote_path(&final_name), &step()),
        Err(ProviderError::Disconnected)
    );
    working.delete(&remote_path(&final_name), &step()).unwrap();
    working.delete(&remote_path(&directory), &step()).unwrap();
    working.close(&step()).unwrap();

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
        Some(cfg),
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
    drop(sshd);
    sshd = server(root, "host-b", port);
    check_error(
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile),
        ProviderError::TrustChanged,
    );
    drop(sshd);
    let _sshd = server(root, "host-a", port);
    fs::write(&known, format!("@revoked {saved}")).unwrap();
    check_error(
        connect(&provider, port, "key.example.org", CredentialKind::KeyFile),
        ProviderError::TrustRevoked,
    );
    println!("private OpenSSH enrolment, key file, agent, revocation and SFTP round trip passed");
}
