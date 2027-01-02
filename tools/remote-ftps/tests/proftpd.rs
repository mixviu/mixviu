// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    collections::BTreeSet,
    env,
    fs::{self, File, OpenOptions},
    io::Write,
    net::{Ipv4Addr, TcpListener},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use remote::{
    AuthSelection, BytePath, ConnectOutcome, ConnectRequest, CredentialHandle, CredentialKind,
    CredentialSource, DeleteOutcome, Endpoint, EntryType, MkdirOutcome, PageBudget, Provider,
    ProviderError, ReadExtent, RenameMode, RenameOutcome, Secret, SessionRole, Step,
    TrustChallenge, ftps::FtpsProvider,
};
use rustix::process::{Pid, Signal, getgid, getuid, kill_process_group};

const USER: &str = "fixture";
pub(crate) const PASSWORD: &[u8] = b"synthetic-proftpd-fixture-93681a";
const CONTENT: &[u8] = b"FTPS\r\n\x00\xff fixture bytes\n";
const ORIGINAL: &[u8] = b"previous target";

struct Credentials(&'static [u8]);

impl CredentialSource for Credentials {
    fn password(&self, _: &CredentialHandle, step: &Step<'_>) -> remote::Result<Secret> {
        step.check()?;
        Ok(Secret::new(self.0.to_vec()))
    }
}

pub(crate) struct Foreground(Child);

impl Drop for Foreground {
    fn drop(&mut self) {
        if let Some(pid) = Pid::from_raw(self.0.id() as i32) {
            let _ = kill_process_group(pid, Signal::TERM);
            let deadline = Instant::now() + Duration::from_secs(2);
            while let Ok(None) = self.0.try_wait() {
                if Instant::now() >= deadline {
                    let _ = kill_process_group(pid, Signal::KILL);
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.0.wait();
    }
}

fn output(cmd: &mut Command, description: &str) -> String {
    let result = cmd
        .output()
        .unwrap_or_else(|error| panic!("{description}: {error}"));
    assert!(result.status.success(), "{description} failed");
    String::from_utf8(result.stdout).unwrap()
}

fn password_hash() -> String {
    let mut child = Command::new("openssl")
        .args(["passwd", "-6", "-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start openssl passwd");
    let mut input = child.stdin.take().unwrap();
    let write = input
        .write_all(PASSWORD)
        .and_then(|()| input.write_all(b"\n"));
    drop(input);
    let result = child.wait_with_output().expect("reap openssl passwd");
    write.expect("write synthetic password to openssl");
    assert!(result.status.success(), "openssl passwd failed");
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

fn write_private(path: &Path, bytes: &[u8]) {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn server_config(program: &Path, work: &Path, data: &Path) -> String {
    let uid = getuid().as_raw();
    let gid = getgid().as_raw();
    assert_ne!(uid, 0, "run the private fixture as the normal build user");
    let user = output(Command::new("id").arg("-un"), "build username");
    let group = output(Command::new("id").arg("-gn"), "build group");
    let modules = output(Command::new(program).arg("-l"), "ProFTPD module list");
    let load_tls = if modules.lines().any(|line| line.trim() == "mod_tls.c") {
        String::new()
    } else {
        let module_dir = ["/usr/lib/proftpd", "/usr/lib64/proftpd"]
            .into_iter()
            .find(|dir| Path::new(dir).join("mod_tls.so").is_file())
            .expect("ProFTPD requires mod_tls");
        format!("ModulePath {module_dir}\nLoadModule mod_tls.c\n")
    };
    let hash = password_hash();
    let data = data.display();
    write_private(
        &work.join("passwd"),
        format!("{USER}:{hash}:{uid}:{gid}:FTPS fixture:{data}:/bin/false\n").as_bytes(),
    );
    let keypair = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    fs::write(work.join("server.pem"), keypair.cert.pem()).unwrap();
    write_private(
        &work.join("server.key"),
        keypair.key_pair.serialize_pem().as_bytes(),
    );
    let directory = work.display();
    let user = user.trim();
    let group = group.trim();
    format!(
        r#"{load_tls}ServerName "Private FTPS fixture"
ServerType standalone
DefaultAddress 127.0.0.1
SocketBindTight on
UseIPv6 off
UseReverseDNS off
User {user}
Group {group}
AuthOrder mod_auth_file.c
RequireValidShell off
UseFtpUsers off
AuthUserFile "{directory}/passwd"
WtmpLog off
PidFile "{directory}/proftpd.pid"
ScoreboardFile "{directory}/scoreboard"
SystemLog "{directory}/system.log"
TransferLog none
<IfModule mod_delay.c>
  DelayEngine off
</IfModule>
<IfModule mod_lang.c>
  UseEncoding off
</IfModule>
AllowOverwrite off
AllowRetrieveRestart on
TLSEngine on
TLSRequired on
TLSLog "{directory}/tls.log"
TLSECCertificateFile "{directory}/server.pem"
TLSECCertificateKeyFile "{directory}/server.key"
"#
    )
}

fn start(program: &Path, work: &Path, config: &str) -> (Foreground, u16) {
    let config_path = work.join("proftpd.conf");
    let log_path = work.join("foreground.log");
    let system_log = work.join("system.log");
    for _ in 0..5 {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        fs::write(&config_path, format!("Port {port}\n{config}")).unwrap();
        fs::write(&system_log, "").unwrap();
        let log = File::create(&log_path).unwrap();
        let mut child = Foreground(
            Command::new(program)
                .arg("-n")
                .arg("-c")
                .arg(&config_path)
                .current_dir(work)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .process_group(0)
                .spawn()
                .expect("start private foreground ProFTPD"),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child.0.try_wait().unwrap().is_some() {
                break;
            }
            if [&log_path, &system_log].iter().any(|path| {
                fs::read_to_string(path)
                    .unwrap_or_default()
                    .contains("standalone mode STARTUP")
            }) {
                return (child, port);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    panic!(
        "private ProFTPD did not start\n{}\n{}",
        fs::read_to_string(log_path).unwrap_or_default(),
        fs::read_to_string(system_log).unwrap_or_default()
    );
}

pub(crate) fn start_fixture(program: &Path, work: &Path, data: &Path) -> (Foreground, u16) {
    start(program, work, &server_config(program, work, data))
}

fn step() -> Step<'static> {
    Step {
        deadline: Instant::now() + Duration::from_secs(10),
        cancelled: &|| false,
    }
}

fn byte_path(path: &Path) -> BytePath {
    BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap()
}

#[test]
fn explicit_ftps_against_proftpd() {
    let Some(program) = env::var_os("REMOTE_FTPS_PROFTPD").map(PathBuf::from) else {
        println!("ProFTPD provider test skipped: REMOTE_FTPS_PROFTPD is unset");
        return;
    };
    assert!(
        program.is_absolute() && program.is_file(),
        "REMOTE_FTPS_PROFTPD must name an existing absolute program path"
    );
    let work = tempfile::tempdir().unwrap();
    let result = std::panic::catch_unwind(|| exercise(&program, work.path()));
    if let Err(panic) = result {
        eprintln!(
            "ProFTPD TLS log:\n{}",
            fs::read_to_string(work.path().join("tls.log")).unwrap_or_default()
        );
        std::panic::resume_unwind(panic);
    }
}

fn exercise(program: &Path, work: &Path) {
    let data = work.join("data");
    fs::create_dir(&data).unwrap();
    fs::create_dir(data.join("directory")).unwrap();
    let odd_names = [b"with space".as_slice(), b"non-ascii-\xe9", b"iac-\xff"];
    for name in odd_names {
        fs::write(data.join(std::ffi::OsStr::from_bytes(name)), CONTENT).unwrap();
    }
    fs::write(data.join("file"), ORIGINAL).unwrap();
    let (_child, port) = start_fixture(program, work, &data);
    let endpoint = Endpoint {
        host: "127.0.0.1".to_owned(),
        port,
        user: USER.to_owned(),
    };
    let provider = FtpsProvider::default();
    let request = ConnectRequest {
        endpoint: &endpoint,
        role: SessionRole::Transfer,
        auth: &AuthSelection {
            kind: CredentialKind::Password,
            profile_ref: None,
        },
        credential: Some(&CredentialHandle("proftpd-fixture".into())),
        trust: None,
    };
    let ask = || match provider
        .connect(&request, &Credentials(PASSWORD), &step())
        .unwrap()
    {
        ConnectOutcome::Waiting {
            challenge: TrustChallenge::CertificatePin(check),
            pending,
        } => {
            assert!(check.acceptable() && check.names_match_host);
            pending
        }
        _ => panic!("expected a question for the synthetic self-signed leaf"),
    };
    assert!(matches!(
        ask().accept(&Credentials(b"wrong-synthetic-password"), &step()),
        Err(ProviderError::AuthFailed)
    ));
    let mut session = ask()
        .accept(&Credentials(PASSWORD), &step())
        .expect("accept and log in");

    let path = |name| byte_path(&data.join(name));
    let budget = PageBudget {
        entries: 1,
        encoded_bytes: 512,
    };
    let mut listing = session.list(&byte_path(&data), &step()).unwrap();
    let mut seen = BTreeSet::new();
    loop {
        let page = listing.next_page(budget, &step()).unwrap();
        assert!(page.entries().len() <= 1);
        let more = page.more();
        for entry in page.into_entries() {
            assert!(seen.insert(entry.name.as_bytes().to_vec()));
        }
        if !more {
            break;
        }
    }
    // These data commands run with mod_tls's default session reuse requirement.
    assert_eq!(seen.len(), 5);
    for name in odd_names.into_iter().chain([b"file".as_slice()]) {
        assert!(seen.contains(name));
        let path = byte_path(&data.join(std::ffi::OsStr::from_bytes(name)));
        let meta = session.stat(&path, &step()).unwrap();
        assert_eq!(meta.kind, Some(EntryType::File));
        let size = if name == b"file" {
            ORIGINAL.len()
        } else {
            CONTENT.len()
        };
        assert_eq!(meta.size, Some(size as u64));
    }
    assert_eq!(
        session.stat(&path("directory"), &step()).unwrap().kind,
        Some(EntryType::Directory)
    );
    assert_eq!(
        session.stat(&path("missing"), &step()),
        Err(ProviderError::NotFound)
    );
    assert_eq!(
        session.mkdir(&path("new-directory"), &step()),
        Ok(MkdirOutcome::Created)
    );

    let staged = path("upload.part");
    let second = path("second.part");
    for destination in [&staged, &second] {
        let mut upload = CONTENT;
        let completed = session
            .write_temporary(destination, &mut upload, &step())
            .unwrap();
        assert_eq!(completed.confirmed_size, CONTENT.len() as u64);
    }
    for (extent, expected) in [
        (ReadExtent::Full, CONTENT),
        (ReadExtent::OffsetToEof(4), &CONTENT[4..]),
        (ReadExtent::OffsetToEof(7), &CONTENT[7..]),
    ] {
        let mut bytes = Vec::new();
        let completed = session.read(&staged, extent, &mut bytes, &step()).unwrap();
        assert_eq!(completed.bytes, expected.len() as u64);
        assert_eq!(bytes, expected);
    }
    assert_eq!(session.delete(&second, &step()), Ok(DeleteOutcome::Deleted));
    assert_eq!(
        session.rename(&staged, &path("file"), RenameMode::Plain, &step()),
        Ok(RenameOutcome::Refused)
    );
    assert_eq!(fs::read(data.join("file")).unwrap(), ORIGINAL);
    let renamed = path("new-directory/upload");
    assert_eq!(
        session.rename(&staged, &renamed, RenameMode::Plain, &step()),
        Ok(RenameOutcome::Renamed)
    );
    assert_eq!(
        session.delete(&path("new-directory"), &step()),
        Ok(DeleteOutcome::Refused)
    );
    assert_eq!(
        session.delete(&renamed, &step()),
        Ok(DeleteOutcome::Deleted)
    );
    assert_eq!(
        session.delete(&path("new-directory"), &step()),
        Ok(DeleteOutcome::Deleted)
    );
    session.close(&step()).unwrap();
    println!("ProFTPD provider test passed with default data session reuse");
}
