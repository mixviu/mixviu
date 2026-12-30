// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};

use crate::{
    CertificateCheck, ConnectOutcome, ConnectRequest, CredentialKind, CredentialSource, Descriptor,
    Endpoint, HostKeyIdentity, KnownHostsOptions, KnownHostsRef, PendingConnect, Provider,
    ProviderError, Result, ReviewRequest, Session, SessionIdentity, Step, TrustBinding,
    TrustChallenge,
};

use super::child::{Process, poll, poll_fd, retry};
use super::session::SftpSession;

const TOKEN: &str = "MIXD_SFTP_ASKPASS_TOKEN";
const SOCKET: &str = "MIXD_SFTP_ASKPASS_SOCKET";
const ASKPASS_MODE: &str = "MIXD_SFTP_ASKPASS";
const MAX_CONFIG: usize = 64 * 1024;
const MAX_PROMPT: usize = 2048;
const INHERITED_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "SHELL",
    "XDG_RUNTIME_DIR",
];
const MANAGED: &[&str] = &[
    "-oControlPath=none",
    "-oControlMaster=no",
    "-oControlPersist=no",
    "-oFingerprintHash=sha256",
    "-oUpdateHostKeys=no",
    "-oKbdInteractiveAuthentication=no",
    "-oPasswordAuthentication=no",
    "-oGSSAPIAuthentication=no",
    "-oHostbasedAuthentication=no",
    "-oForwardAgent=no",
    "-oForwardX11=no",
    "-oClearAllForwardings=yes",
    "-oPermitLocalCommand=no",
    "-oVerifyHostKeyDNS=no",
    "-oVisualHostKey=no",
    "-oNoHostAuthenticationForLocalhost=no",
    "-oCheckHostIP=no",
    // INFO also prints the peer's user authentication banner to stderr.
    "-oLogLevel=ERROR",
    "-oForkAfterAuthentication=no",
    "-oStdinNull=no",
    "-oTunnel=no",
    "-oConnectionAttempts=1",
    "-oServerAliveInterval=5",
    "-oServerAliveCountMax=2",
    "-T",
    "-a",
    "-x",
];

#[derive(Clone)]
pub struct SftpProvider {
    ssh: PathBuf,
    helper: PathBuf,
    config: Option<PathBuf>,
    agent: Option<OsString>,
}

impl SftpProvider {
    /// `helper` is the absolute path to mixd. The optional configuration and
    /// agent socket come from the native host, never an operation or Bus call.
    pub fn new(
        ssh: PathBuf,
        helper: PathBuf,
        config: Option<PathBuf>,
        agent: Option<OsString>,
    ) -> Result<Self> {
        if !ssh.is_absolute()
            || !helper.is_absolute()
            || config.as_ref().is_some_and(|p| !p.is_absolute())
        {
            return Err(ProviderError::Argument);
        }
        Ok(Self {
            ssh,
            helper,
            config,
            agent,
        })
    }

    /// Use the installed mixd executable and the session's configured SSH agent.
    pub fn installed() -> Result<Self> {
        Self::new(
            PathBuf::from("/usr/bin/ssh"),
            std::env::current_exe().map_err(|_| ProviderError::Unavailable)?,
            None,
            std::env::var_os("SSH_AUTH_SOCK"),
        )
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.ssh);
        command.env_clear().env("LC_ALL", "C");
        for &key in INHERITED_ENV {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(config) = &self.config {
            command.arg("-F").arg(config);
        }
        command
    }

    fn effective(&self, command: &mut Command, host: &str, step: &Step<'_>) -> Result<String> {
        step.check()?;
        let mut child = Process::spawn(command.args(["-G", "--", host]), false)?;
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let n = child.read(&mut buffer, step)?;
            if n == 0 {
                break;
            }
            if n > MAX_CONFIG - bytes.len() {
                return Err(ProviderError::Protocol);
            }
            bytes.extend_from_slice(&buffer[..n]);
        }
        if !child.wait(step)?.success() {
            return Err(ProviderError::Argument);
        }
        String::from_utf8(bytes).map_err(|_| ProviderError::Protocol)
    }

    fn check_jumps(&self, route: &str, step: &Step<'_>) -> Result<()> {
        let hops: Vec<_> = route.split(',').collect();
        if hops.len() > 8 {
            return Err(ProviderError::Unsupported);
        }
        for hop in hops {
            let (user, destination) = hop
                .rsplit_once('@')
                .map_or((None, hop), |(u, h)| (Some(u), h));
            let (host, port) = jump_destination(destination)?;
            let mut command = self.command();
            if let Some(user) = user {
                if !safe_name(user) {
                    return Err(ProviderError::Argument);
                }
                command.args(["-l", user]);
            }
            if let Some(port) = port {
                command.args(["-p", port]);
            }
            let config = self.effective(&mut command, host, step)?;
            // OpenSSH does not propagate the destination's host verification
            // or multiplexing options to its own ProxyJump subprocess.
            if !matches!(
                field(&config, "stricthostkeychecking"),
                Some("true" | "yes" | "ask")
            ) || field(&config, "verifyhostkeydns").is_some_and(|v| v != "no" && v != "false")
                || field(&config, "nohostauthenticationforlocalhost")
                    .is_some_and(|v| v != "no" && v != "false")
                || field(&config, "controlpath").is_some_and(|v| v != "none")
                || field(&config, "proxycommand").is_some_and(|v| v != "none")
                || field(&config, "proxyjump").is_some_and(|v| v != "none")
            {
                return Err(ProviderError::TrustInvalid);
            }
        }
        Ok(())
    }
}

struct Launch {
    provider: SftpProvider,
    host: String,
    endpoint: Endpoint,
    identity: SessionIdentity,
    options: KnownHostsOptions,
    request_options: KnownHostsOptions,
    route: Option<String>,
}

impl Launch {
    fn command(&self, enrol: bool) -> Command {
        let mut command = self.provider.command();
        command.args(MANAGED).args([
            "-l",
            &self.endpoint.user,
            "-p",
            &self.endpoint.port.to_string(),
        ]);
        if let Some(alias) = &self.request_options.host_key_alias {
            command.arg(format!("-oHostKeyAlias={alias}"));
        }
        if let Some(file) = &self.request_options.user_known_hosts_file {
            // This option is parsed as a config line by OpenSSH.
            command.arg(format!(
                "-oUserKnownHostsFile=\"{}\"",
                file.to_string_lossy()
            ));
        }
        if enrol {
            command
                .args([
                    "-oBatchMode=no",
                    "-oStrictHostKeyChecking=ask",
                    "-oPreferredAuthentications=none",
                    "-oPubkeyAuthentication=no",
                    "-oIdentityAgent=none",
                ])
                .env(ASKPASS_MODE, "1")
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("SSH_ASKPASS", &self.provider.helper);
        } else {
            command.args([
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oPreferredAuthentications=publickey",
                "-oPubkeyAuthentication=yes",
            ]);
            match self.identity.auth.kind {
                CredentialKind::KeyFile => {
                    command.args(["-oIdentitiesOnly=yes", "-oIdentityAgent=none"]);
                }
                CredentialKind::AgentKey => {
                    command.args([
                        "-oIdentitiesOnly=no",
                        "-oIdentityFile=none",
                        "-oIdentityAgent=SSH_AUTH_SOCK",
                    ]);
                }
                CredentialKind::Password => {
                    unreachable!("SSH password selection is rejected during connect")
                }
            }
        }
        if (!enrol || self.route.is_some())
            && let Some(agent) = &self.provider.agent
        {
            command.env("SSH_AUTH_SOCK", agent);
        }
        command
    }

    fn launch_command(&self, enrol: bool) -> Command {
        let mut command = self.command(enrol);
        command.arg(format!("-oHostName={}", self.endpoint.host));
        if self.request_options.host_key_alias.is_none()
            && let Some(alias) = &self.options.host_key_alias
        {
            command.arg(format!("-oHostKeyAlias={alias}"));
        }
        match &self.route {
            Some(route) => {
                command.arg(format!("-oProxyJump={route}"));
            }
            None => {
                command.arg("-oProxyCommand=none");
            }
        }
        command.args(["-s", "--", &self.host, "sftp"]);
        command
    }

    fn working(self, step: &Step<'_>) -> Result<Box<dyn Session>> {
        step.check()?;
        let mut process = Process::spawn(&mut self.launch_command(false), true)?;
        process.routed = self.route.is_some();
        SftpSession::connect(process, self.identity, step)
            .map(|session| Box::new(session) as Box<dyn Session>)
    }
}

impl Provider for SftpProvider {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            scheme: "sftp",
            label: "SFTP",
            default_port: 22,
            credential_kinds: &[CredentialKind::AgentKey, CredentialKind::KeyFile],
        }
    }

    fn connect(
        &self,
        request: &ConnectRequest<'_>,
        _: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<ConnectOutcome> {
        if request.auth.kind == CredentialKind::Password {
            return Err(ProviderError::Unsupported);
        }
        let host = request
            .auth
            .profile_ref
            .as_deref()
            .unwrap_or(&request.endpoint.host);
        if !safe_name(host) || !safe_name(&request.endpoint.user) || request.endpoint.port == 0 {
            return Err(ProviderError::Argument);
        }
        let request_options = match request.trust {
            Some(TrustBinding::KnownHosts(binding)) => binding.options.clone(),
            Some(_) => return Err(ProviderError::TrustInvalid),
            None => KnownHostsOptions::default(),
        };
        if request_options
            .host_key_alias
            .as_ref()
            .is_some_and(|v| !safe_name(v))
            || request_options
                .user_known_hosts_file
                .as_ref()
                .is_some_and(|p| !safe_known_hosts(p))
        {
            return Err(ProviderError::Argument);
        }

        let mut launch = Launch {
            provider: self.clone(),
            host: host.into(),
            endpoint: request.endpoint.clone(),
            identity: SessionIdentity {
                scheme: "sftp",
                endpoint: request.endpoint.clone(),
                role: request.role,
                auth: request.auth.clone(),
                credential: None,
                trust: request.trust.cloned(),
            },
            options: KnownHostsOptions::default(),
            request_options,
            route: None,
        };
        let effective = self.effective(&mut launch.command(false), host, step)?;
        let get = |key| field(&effective, key).ok_or(ProviderError::Protocol);
        let hostname = get("hostname")?;
        let user = get("user")?;
        if !safe_name(hostname) || !safe_name(user) {
            return Err(ProviderError::Argument);
        }
        launch.endpoint = Endpoint {
            host: hostname.into(),
            user: user.into(),
            port: get("port")?.parse().map_err(|_| ProviderError::Protocol)?,
        };
        launch.identity.endpoint = launch.endpoint.clone();
        launch.options.host_key_alias = field(&effective, "hostkeyalias")
            .filter(|alias| *alias != "none")
            .map(str::to_owned);
        if launch
            .options
            .host_key_alias
            .as_deref()
            .is_some_and(|alias| !safe_name(alias))
        {
            return Err(ProviderError::Argument);
        }
        launch.options.user_known_hosts_file = launch.request_options.user_known_hosts_file.clone();
        if field(&effective, "proxycommand").is_some_and(|v| v != "none") {
            return Err(ProviderError::Unsupported);
        }
        if let Some(route) = field(&effective, "proxyjump").filter(|v| *v != "none") {
            self.check_jumps(route, step)?;
            launch.route = Some(route.into());
        }
        let identity_files = fields(&effective, "identityfile")
            .filter(|v| *v != "none")
            .count();
        match request.auth.kind {
            CredentialKind::KeyFile if identity_files != 1 => {
                return Err(ProviderError::AuthFailed);
            }
            CredentialKind::AgentKey if identity_files != 0 => {
                return Err(ProviderError::AuthFailed);
            }
            _ => (),
        }
        if request.trust.is_some() {
            return launch.working(step).map(ConnectOutcome::Connected);
        }

        // Probe in ask mode without a target credential. A peer OpenSSH
        // already knows gives no prompt; the separate working launch is strict.
        let listener = ChallengeSocket::new()?;
        let mut command = launch.launch_command(true);
        command
            .env(TOKEN, &listener.token)
            .env(SOCKET, &listener.path);
        step.check()?;
        let mut process = Process::spawn(&mut command, false)?;
        process.routed = launch.route.is_some();
        match listener.challenge(&mut process, &launch, step) {
            Ok(Some((stream, checked))) => {
                let challenge = TrustChallenge::HostKey(checked.identity.clone());
                Ok(ConnectOutcome::Waiting {
                    challenge,
                    pending: Box::new(Pending {
                        process,
                        stream,
                        checked,
                        launch,
                        _listener: listener,
                    }),
                })
            }
            Ok(None) => {
                drop(process);
                launch.working(step).map(ConnectOutcome::Connected)
            }
            Err(error) => Err(error),
        }
    }

    fn review(&self, _: &ReviewRequest<'_>, _: &Step<'_>) -> Result<CertificateCheck> {
        Err(ProviderError::Unsupported)
    }
}

fn safe_name(value: &str) -> bool {
    !value.starts_with('-')
        && (1..=192).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
}

fn safe_known_hosts(path: &Path) -> bool {
    path.is_absolute()
        && path.to_str().is_some_and(|path| {
            path.len() <= 4096
                && path.chars().all(|ch| {
                    !ch.is_whitespace()
                        && !ch.is_control()
                        && !matches!(ch, '"' | '\'' | '\\' | '%' | '$')
                })
        })
}

fn jump_destination(value: &str) -> Result<(&str, Option<&str>)> {
    let (host, port) = if let Some(bracketed) = value.strip_prefix('[') {
        let (host, rest) = bracketed.split_once(']').ok_or(ProviderError::Argument)?;
        (
            host,
            if rest.is_empty() {
                None
            } else {
                Some(rest.strip_prefix(':').ok_or(ProviderError::Argument)?)
            },
        )
    } else {
        value
            .split_once(':')
            .map_or((value, None), |(h, p)| (h, Some(p)))
    };
    if !safe_name(host) || port.is_some_and(|p| p.parse::<u16>().ok().is_none_or(|p| p == 0)) {
        return Err(ProviderError::Argument);
    }
    Ok((host, port))
}

fn fields<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    text.lines().filter_map(move |line| {
        line.split_once(' ')
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value)
    })
}

fn field<'a>(text: &'a str, name: &'a str) -> Option<&'a str> {
    fields(text, name).next()
}

pub(super) fn failure(process: &Process) -> ProviderError {
    launch_failure(process.diagnostics(), process.routed)
}

/// OpenSSH does not pass our log level on to the `ssh` of a jump host, which
/// prints the banner of its server on the same stderr. That server can spell
/// any line, so only a direct launch can say that a key changed or is revoked.
fn launch_failure(bytes: &[u8], routed: bool) -> ProviderError {
    match diagnostic_failure(bytes) {
        ProviderError::TrustChanged | ProviderError::TrustRevoked if routed => {
            ProviderError::Disconnected
        }
        error => error,
    }
}

const HOST_KEY_BORDER: &str = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@";
const HOST_KEY_CHANGED: &str = "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @";
const HOST_KEY_REVOKED: &str = "@       WARNING: REVOKED HOST KEY DETECTED!               @";
const HOST_KEY_FAILED: &str = "Host key verification failed.";

fn diagnostic_failure(bytes: &[u8]) -> ProviderError {
    let text = String::from_utf8_lossy(bytes);
    let mut previous = ["", ""];
    let mut warning = None;
    for line in text
        .split_inclusive('\n')
        .map_while(|line| line.strip_suffix('\n'))
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
    {
        // Every subsequent line may belong to the peer's disconnect text or
        // to its list of algorithms, which ssh repeats before it knows the key.
        if line.starts_with("Received disconnect from ")
            || line.starts_with("Unable to negotiate with ")
        {
            break;
        }
        if line == HOST_KEY_BORDER && previous[0] == HOST_KEY_BORDER {
            warning = match previous[1] {
                HOST_KEY_CHANGED => Some(ProviderError::TrustChanged),
                HOST_KEY_REVOKED => Some(ProviderError::TrustRevoked),
                _ => None,
            };
        } else if revoked_key_file(line) {
            warning = Some(ProviderError::TrustRevoked);
        } else if line == HOST_KEY_FAILED {
            return warning.unwrap_or(ProviderError::Disconnected);
        } else if let Some((identity, methods)) = line.split_once(": Permission denied (")
            && identity
                .split_once('@')
                .is_some_and(|(user, host)| safe_name(user) && safe_name(host))
        {
            // The method list is supplied by the peer. Even a malformed list
            // ends the scan here so later lines cannot be read as diagnostics.
            return if methods.strip_suffix(").").is_some_and(|methods| {
                methods
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-@.,_".contains(&b))
            }) {
                ProviderError::AuthFailed
            } else {
                ProviderError::Disconnected
            };
        }
        previous = [previous[1], line];
    }
    ProviderError::Disconnected
}

fn revoked_key_file(line: &str) -> bool {
    let Some((key, file)) = line
        .strip_prefix("Host key ")
        .and_then(|rest| rest.split_once(" revoked by file "))
    else {
        return false;
    };
    key.split_once(" SHA256:")
        .is_some_and(|(kind, fingerprint)| {
            safe_name(kind)
                && fingerprint.len() == 43
                && fingerprint
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
                && !file.is_empty()
        })
}

struct ChallengeSocket {
    listener: UnixListener,
    path: PathBuf,
    directory: PathBuf,
    token: String,
}

impl ChallengeSocket {
    fn new() -> Result<Self> {
        let mut random = [0; 48];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .map_err(|_| ProviderError::Unavailable)?;
        let name = random[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let directory = Path::new("/tmp").join(format!("mixd-sftp-{name}"));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|_| ProviderError::Io)?;
        let path = directory.join("ask");
        let listener = UnixListener::bind(&path).and_then(|listener| {
            listener.set_nonblocking(true)?;
            Ok(listener)
        });
        match listener {
            Ok(listener) => Ok(Self {
                listener,
                path,
                directory,
                token: STANDARD_NO_PAD.encode(&random[16..]),
            }),
            Err(_) => {
                let _ = fs::remove_file(&path);
                let _ = fs::remove_dir(&directory);
                Err(ProviderError::Io)
            }
        }
    }

    fn challenge(
        &self,
        process: &mut Process,
        launch: &Launch,
        step: &Step<'_>,
    ) -> Result<Option<(UnixStream, CheckedPrompt)>> {
        loop {
            step.check()?;
            process.drain_error()?;
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    // The helper is a direct child of the expected OpenSSH
                    // process. A proxy/jump prompt must never reach the dialog.
                    if peer_parent(&stream) != Some(process.leader.pid()) {
                        continue;
                    }
                    stream
                        .set_nonblocking(true)
                        .map_err(|_| ProviderError::Io)?;
                    let mut data = [0; MAX_PROMPT];
                    let n = receive_prompt(&mut stream, &mut data, step)?;
                    let input =
                        std::str::from_utf8(&data[..n]).map_err(|_| ProviderError::Protocol)?;
                    let (token, prompt) = input.split_once('\n').ok_or(ProviderError::Protocol)?;
                    if token != self.token {
                        continue;
                    }
                    let checked = checked_prompt(prompt, launch)?;
                    return Ok(Some((stream, checked)));
                }
                Err(error) if retry(&error) => {
                    if process.exited()? {
                        finish_enrolment(process, step)?;
                        return Ok(None);
                    }
                    process.pause(Some((self.listener.as_raw_fd(), libc::POLLIN)), step)?;
                }
                Err(_) => return Err(ProviderError::Io),
            }
        }
    }
}

impl Drop for ChallengeSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.directory);
    }
}

fn peer_parent(stream: &UnixStream) -> Option<libc::pid_t> {
    let mut peer = std::mem::MaybeUninit::<libc::ucred>::zeroed();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            peer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc != 0 || size as usize != std::mem::size_of::<libc::ucred>() {
        return None;
    }
    let peer = unsafe { peer.assume_init() };
    if peer.pid <= 0 || peer.uid != unsafe { libc::geteuid() } {
        return None;
    }
    let stat = fs::read_to_string(format!("/proc/{}/stat", peer.pid)).ok()?;
    // comm is parenthesised and can contain spaces and parentheses.
    stat.rsplit_once(')')?
        .1
        .split_ascii_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn receive_prompt(stream: &mut UnixStream, data: &mut [u8], step: &Step<'_>) -> Result<usize> {
    let mut n = 0;
    while n < data.len() {
        step.check()?;
        match stream.read(&mut data[n..]) {
            Ok(0) => return Ok(n),
            Ok(read) => n += read,
            Err(error) if retry(&error) => {
                poll(&mut [poll_fd(stream.as_raw_fd(), libc::POLLIN)], step)?
            }
            Err(_) => return Err(ProviderError::Protocol),
        }
    }
    Err(ProviderError::Protocol)
}

struct CheckedPrompt {
    identity: HostKeyIdentity,
    answer: String,
}

fn host_port(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

fn checked_prompt(prompt: &str, launch: &Launch) -> Result<CheckedPrompt> {
    let endpoint = &launch.endpoint;
    let expected = launch
        .options
        .host_key_alias
        .clone()
        .unwrap_or_else(|| host_port(&endpoint.host, endpoint.port));
    let mut lines = prompt.split('\n');
    let line = lines
        .next()
        .and_then(|line| line.strip_prefix("The authenticity of host '"))
        .and_then(|line| line.strip_suffix(")' can't be established."))
        .ok_or(ProviderError::Protocol)?;
    let (host, ip) = line.split_once(" (").ok_or(ProviderError::Protocol)?;
    if host != expected {
        return Err(ProviderError::Protocol);
    }
    if launch.route.is_some() {
        if ip != "<no hostip for proxy command>" {
            return Err(ProviderError::Protocol);
        }
    } else {
        let address = if endpoint.port == 22 {
            Some(ip)
        } else {
            ip.strip_prefix('[')
                .and_then(|ip| ip.strip_suffix(&format!("]:{}", endpoint.port)))
        }
        .ok_or(ProviderError::Protocol)?;
        let ip = address
            .parse::<IpAddr>()
            .map_err(|_| ProviderError::Protocol)?;
        if endpoint
            .host
            .parse::<IpAddr>()
            .is_ok_and(|expected| expected != ip)
        {
            return Err(ProviderError::Protocol);
        }
    }
    let (kind, fingerprint) = lines
        .next()
        .and_then(|line| {
            // OpenSSH 10.1 added the colon and dropped the full stop.
            line.split_once(" key fingerprint is: SHA256:").or_else(|| {
                line.strip_suffix('.')?
                    .split_once(" key fingerprint is SHA256:")
            })
        })
        .ok_or(ProviderError::Protocol)?;
    let key_type = match kind {
        "ED25519" => "ssh-ed25519",
        "RSA" => "ssh-rsa",
        "ECDSA" => "ecdsa",
        "ED25519-SK" => "sk-ssh-ed25519@openssh.com",
        "ECDSA-SK" => "sk-ecdsa",
        _ => return Err(ProviderError::Protocol),
    };
    let confirm = "Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
    let mut lines = lines.peekable();
    match lines.next() {
        // OpenSSH 8.7 has no full stop here.
        Some(
            "This key is not known by any other names."
            | "This key is not known by any other names",
        ) => (),
        Some("This host key is known by the following other names/addresses:") => {
            let mut names = 0;
            while let Some(entry) = lines.peek().and_then(|line| line.strip_prefix("    ")) {
                lines.next();
                if let Some(omitted) = entry
                    .strip_prefix('(')
                    .and_then(|line| line.strip_suffix(" additional names omitted)"))
                {
                    if names != 8 || !positive_decimal(omitted) {
                        return Err(ProviderError::Protocol);
                    }
                    break;
                }
                let (location, name) = entry.rsplit_once(": ").ok_or(ProviderError::Protocol)?;
                let (file, line) = location.rsplit_once(':').ok_or(ProviderError::Protocol)?;
                names += 1;
                if names > 8
                    || file.is_empty()
                    || name.is_empty()
                    || !positive_decimal(line)
                    || entry.chars().any(char::is_control)
                {
                    return Err(ProviderError::Protocol);
                }
            }
            if names == 0 {
                return Err(ProviderError::Protocol);
            }
        }
        _ => return Err(ProviderError::Protocol),
    }
    if lines.next() != Some(confirm) || lines.next().is_some() || fingerprint.len() != 43 {
        return Err(ProviderError::Protocol);
    }
    let fingerprint_sha256 = STANDARD_NO_PAD
        .decode(fingerprint)
        .map_err(|_| ProviderError::Protocol)?
        .try_into()
        .map_err(|_| ProviderError::Protocol)?;
    Ok(CheckedPrompt {
        identity: HostKeyIdentity {
            key_type: key_type.into(),
            fingerprint_sha256,
        },
        answer: format!("SHA256:{fingerprint}\n"),
    })
}

fn positive_decimal(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|&first| matches!(first, b'1'..=b'9'))
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().is_ok()
}

fn finish_enrolment(process: &mut Process, step: &Step<'_>) -> Result<()> {
    if process.wait(step)?.success() {
        return Ok(());
    }
    match failure(process) {
        ProviderError::AuthFailed => Ok(()),
        other => Err(other),
    }
}

struct Pending {
    process: Process,
    stream: UnixStream,
    checked: CheckedPrompt,
    launch: Launch,
    _listener: ChallengeSocket,
}

impl PendingConnect for Pending {
    fn accept(
        self: Box<Self>,
        _: &dyn CredentialSource,
        step: &Step<'_>,
    ) -> Result<Box<dyn Session>> {
        let Self {
            mut process,
            mut stream,
            checked,
            mut launch,
            _listener,
        } = *self;
        let mut data = checked.answer.as_bytes();
        while !data.is_empty() {
            step.check()?;
            match stream.write(data) {
                Ok(0) => return Err(ProviderError::Disconnected),
                Ok(n) => data = &data[n..],
                Err(error) if retry(&error) => {
                    poll(&mut [poll_fd(stream.as_raw_fd(), libc::POLLOUT)], step)?
                }
                Err(_) => return Err(ProviderError::Disconnected),
            }
        }
        drop(stream);
        finish_enrolment(&mut process, step)?;
        launch.identity.trust = Some(TrustBinding::KnownHosts(KnownHostsRef {
            options: launch.options.clone(),
            accepted_key: checked.identity,
        }));
        launch.working(step)
    }
}

/// Native mixd entry point. OpenSSH execs the existing binary with the prompt
/// as its sole argument. A marked invocation is never dispatched as Mix code.
pub fn askpass(args: &[OsString]) -> Option<bool> {
    if std::env::var_os(ASKPASS_MODE).as_deref() != Some(OsStr::new("1")) {
        return None;
    }
    Some(askpass_reply(args).is_some())
}

fn askpass_reply(args: &[OsString]) -> Option<()> {
    let [_, prompt] = args else {
        return None;
    };
    let prompt = prompt.to_str()?;
    let token = std::env::var(TOKEN).ok()?;
    if prompt.len() + token.len() + 1 >= MAX_PROMPT || token.len() != 43 {
        return None;
    }
    let mut stream = UnixStream::connect(std::env::var_os(SOCKET)?).ok()?;
    let reply = exchange_answer(&mut stream, &token, prompt)?;
    std::io::stdout().write_all(&reply).ok()
}

fn exchange_answer(stream: &mut UnixStream, token: &str, prompt: &str) -> Option<Vec<u8>> {
    // The parent owns the challenge expiry and closes the socket on drop.
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .ok()?;
    stream.write_all(token.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    stream.write_all(prompt.as_bytes()).ok()?;
    stream.shutdown(std::net::Shutdown::Write).ok()?;
    let mut reply = Vec::new();
    stream.take(52).read_to_end(&mut reply).ok()?;
    let fp = reply.strip_prefix(b"SHA256:")?.strip_suffix(b"\n")?;
    if fp.len() != 43 || STANDARD_NO_PAD.decode(fp).ok()?.len() != 32 {
        return None;
    }
    Some(reply)
}

#[cfg(test)]
mod tests {
    #[test]
    fn ssh_failure_requires_whole_local_lines_before_disconnect() {
        use super::*;

        let changed = format!(
            "{HOST_KEY_BORDER}\n{HOST_KEY_CHANGED}\n{HOST_KEY_BORDER}\n{HOST_KEY_FAILED}\n"
        );
        let revoked = changed.replace(HOST_KEY_CHANGED, HOST_KEY_REVOKED);
        let crlf = changed.replace('\n', "\r\n");
        let denied = "user@example.org: Permission denied (publickey).\n";
        for (text, expected) in [
            (&changed[..], ProviderError::TrustChanged),
            (&revoked[..], ProviderError::TrustRevoked),
            (&crlf[..], ProviderError::TrustChanged),
            (denied, ProviderError::AuthFailed),
            (changed.trim_end(), ProviderError::Disconnected),
            (HOST_KEY_CHANGED, ProviderError::Disconnected),
            (
                "user@example.org: Permission denied by peer\n",
                ProviderError::Disconnected,
            ),
        ] {
            assert_eq!(launch_failure(text.as_bytes(), false), expected);
        }
        for (text, expected) in [
            (&changed[..], ProviderError::Disconnected),
            (&revoked[..], ProviderError::Disconnected),
            (denied, ProviderError::AuthFailed),
        ] {
            assert_eq!(launch_failure(text.as_bytes(), true), expected);
        }
        for text in [&changed[..], &revoked[..], denied] {
            for start in [
                "Received disconnect from example.org: closed",
                "Unable to negotiate with example.org port 22: no match. Their offer: x",
            ] {
                let stderr = format!("{start}\n{text}");
                assert_eq!(
                    diagnostic_failure(stderr.as_bytes()),
                    ProviderError::Disconnected
                );
            }
        }
    }

    use super::*;
    use crate::{AuthSelection, SessionRole};

    fn launch() -> Launch {
        let provider = SftpProvider::new(
            "/usr/bin/ssh".into(),
            "/opt/mix/bin/mixd".into(),
            None,
            None,
        )
        .unwrap();
        let endpoint = Endpoint {
            host: "192.0.2.10".into(),
            port: 2222,
            user: "fixture".into(),
        };
        Launch {
            provider,
            host: "ssh.example.org".into(),
            endpoint: endpoint.clone(),
            identity: SessionIdentity {
                scheme: "sftp",
                endpoint,
                role: SessionRole::Browse,
                auth: AuthSelection {
                    kind: CredentialKind::KeyFile,
                    profile_ref: None,
                },
                credential: None,
                trust: None,
            },
            options: KnownHostsOptions::default(),
            request_options: KnownHostsOptions::default(),
            route: None,
        }
    }

    #[test]
    fn both_launches_pin_managed_options() {
        let launch = launch();
        let expected = [
            "-oControlPath=none",
            "-oControlMaster=no",
            "-oControlPersist=no",
            "-oFingerprintHash=sha256",
            "-oUpdateHostKeys=no",
            "-oKbdInteractiveAuthentication=no",
            "-oPasswordAuthentication=no",
            "-oGSSAPIAuthentication=no",
            "-oHostbasedAuthentication=no",
            "-oForwardAgent=no",
            "-oForwardX11=no",
            "-oClearAllForwardings=yes",
            "-oPermitLocalCommand=no",
            "-oVerifyHostKeyDNS=no",
            "-oVisualHostKey=no",
            "-oNoHostAuthenticationForLocalhost=no",
            "-oCheckHostIP=no",
            "-oLogLevel=ERROR",
            "-oForkAfterAuthentication=no",
            "-oStdinNull=no",
            "-oTunnel=no",
            "-oConnectionAttempts=1",
            "-oServerAliveInterval=5",
            "-oServerAliveCountMax=2",
            "-T",
            "-a",
            "-x",
        ];
        for (enrol, strict, batch, auth) in [
            (
                true,
                "-oStrictHostKeyChecking=ask",
                "-oBatchMode=no",
                [
                    "-oPreferredAuthentications=none",
                    "-oPubkeyAuthentication=no",
                    "-oIdentityAgent=none",
                ],
            ),
            (
                false,
                "-oStrictHostKeyChecking=yes",
                "-oBatchMode=yes",
                [
                    "-oPreferredAuthentications=publickey",
                    "-oPubkeyAuthentication=yes",
                    "-oIdentitiesOnly=yes",
                ],
            ),
        ] {
            let probe = launch.command(enrol);
            assert!(
                expected
                    .iter()
                    .all(|arg| probe.get_args().any(|item| item == *arg))
            );
            let command = launch.launch_command(enrol);
            assert_eq!(command.get_program(), "/usr/bin/ssh");
            let args: Vec<_> = command.get_args().collect();
            assert!(
                expected
                    .iter()
                    .chain([
                        &strict,
                        &batch,
                        &"-oHostName=192.0.2.10",
                        &"-oProxyCommand=none"
                    ])
                    .chain(auth.iter())
                    .all(|arg| args.contains(&OsStr::new(arg)))
            );
            let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
            assert_eq!(
                env.get(OsStr::new("SSH_ASKPASS")).copied().flatten(),
                enrol.then_some(OsStr::new("/opt/mix/bin/mixd"))
            );
            assert_eq!(
                env.get(OsStr::new("SSH_ASKPASS_REQUIRE"))
                    .copied()
                    .flatten(),
                enrol.then_some(OsStr::new("force"))
            );
            assert_eq!(env.contains_key(OsStr::new(ASKPASS_MODE)), enrol);
            assert!(!env.contains_key(OsStr::new(TOKEN)));
        }
    }

    #[test]
    fn launch_names_and_known_hosts_overrides_reject_unsafe_values() {
        let too_long = "x".repeat(4097);
        for value in [
            "-start",
            "line\nbreak",
            "a'b",
            "a\"b",
            "a b",
            "a%b",
            &too_long,
        ] {
            assert!(!safe_name(value), "accepted an invalid name");
        }
        for value in [
            "-file",
            "/line\nbreak",
            "/a'b",
            "/a\"b",
            "/a b",
            "/a%b",
            &format!("/{too_long}"),
        ] {
            assert!(
                !safe_known_hosts(Path::new(value)),
                "accepted an invalid path"
            );
        }
        assert!(safe_name("target.example.org"));
        assert!(safe_known_hosts(Path::new("/home/user/known_hosts")));
    }

    #[test]
    fn routed_launch_pins_the_checked_route_and_alias() {
        let mut launch = launch();
        launch.route = Some("fixture@jump.example.org:2222".into());
        launch.options.host_key_alias = Some("display.example.org".into());
        for enrol in [true, false] {
            let command = launch.launch_command(enrol);
            assert!(
                command
                    .get_args()
                    .any(|arg| arg == "-oProxyJump=fixture@jump.example.org:2222")
            );
            assert!(
                command
                    .get_args()
                    .any(|arg| arg == "-oHostKeyAlias=display.example.org")
            );
            assert!(!command.get_args().any(|arg| arg == "-oProxyCommand=none"));
        }
    }

    #[test]
    fn helper_read_has_no_expiry_and_ends_when_its_socket_closes() {
        let (mut helper, mut parent) = UnixStream::pair().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut request = Vec::new();
                parent.read_to_end(&mut request).unwrap();
            });
            assert_eq!(exchange_answer(&mut helper, "fixture", "prompt"), None);
            assert_eq!(helper.read_timeout().unwrap(), None);
        });
    }

    #[test]
    fn only_exact_endpoint_prompt_can_supply_a_fingerprint() {
        let launch = launch();
        let fingerprint = STANDARD_NO_PAD.encode([0u8; 32]);
        let prompt = format!(
            "The authenticity of host '[192.0.2.10]:2222 ([192.0.2.10]:2222)' can't be established.\nED25519 key fingerprint is: SHA256:{fingerprint}\nThis key is not known by any other names.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? "
        );
        let checked = checked_prompt(&prompt, &launch).unwrap();
        assert_eq!(checked.identity.fingerprint_sha256, [0; 32]);
        assert_eq!(checked.answer, format!("SHA256:{fingerprint}\n"));
        let before_10_1 = prompt.replace(
            &format!("is: SHA256:{fingerprint}"),
            &format!("is SHA256:{fingerprint}."),
        );
        let version_8_7 = before_10_1.replace("any other names.", "any other names");
        for older in [&before_10_1, &version_8_7] {
            assert_ne!(older, &prompt);
            assert_eq!(
                checked_prompt(older, &launch).unwrap().answer,
                checked.answer
            );
        }
        let header = "This host key is known by the following other names/addresses:";
        let names = "\n    /home/user/known_hosts:2: other.example.org".repeat(8);
        let alternate = prompt.replace(
            "This key is not known by any other names.",
            &format!("{header}{names}\n    (2 additional names omitted)"),
        );
        assert_eq!(
            checked_prompt(&alternate, &launch).unwrap().answer,
            checked.answer
        );
        for wrong in [
            prompt.replace("2222", "2223"),
            prompt.replacen("192.0.2.10", "192.0.2.11", 1),
            prompt.trim_end().into(),
            prompt.replace("is: SHA256", "is SHA256"),
            before_10_1.replace("is SHA256", "is: SHA256"),
            format!("{prompt}\n"),
            "Enter passphrase for key: ".into(),
            alternate.replace(
                "(2 additional names omitted)",
                "(0 additional names omitted)",
            ),
            alternate.replace("known_hosts:2:", "known_hosts:bad:"),
        ] {
            assert!(matches!(
                checked_prompt(&wrong, &launch),
                Err(ProviderError::Protocol)
            ));
        }
    }
}
