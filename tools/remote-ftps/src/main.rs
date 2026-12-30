// SPDX-License-Identifier: MIT OR Apache-2.0
//! Loopback-only explicit FTPS fixture. The Mix harness supplies the certificates
//! and data directory, owns the process, and removes its workspace.

use rustls::{
    HandshakeKind, ServerConfig, ServerConnection, StreamOwned, SupportedProtocolVersion,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    sign::{CertifiedKey, SingleCertAndKey},
};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, macros::format_description};

const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;
const POLL: Duration = Duration::from_millis(25);
const IO_LIMIT: Duration = Duration::from_secs(2);
const SESSION_LIMIT: Duration = Duration::from_secs(20);
const USER: &str = "fixture";
const PASSWORD: &str = "fixture-password";

#[derive(Default)]
struct Faults {
    no_mlsd: bool,
    pad_list: bool,
    clear_data: bool,
    cut_after: Option<u64>,
    stall: bool,
    refuse: Option<String>,
    status: Option<(String, u16)>,
    lost_reply: Option<String>,
    hostile_pasv: bool,
    no_size: bool,
    no_notify: bool,
    wrong_size: bool,
    upload_250: bool,
    reuse_required: bool,
    stall_greeting: bool,
    stall_handshake: bool,
    cut_handshake: bool,
    echo_pass: bool,
    opaque_stat: bool,
    hide_list_dot: bool,
    inject_auth_reply: bool,
    hold_upload_open: bool,
    stall_data_handshake: bool,
    cut_data_handshake: Option<io::ErrorKind>,
    double_completion: bool,
}

struct Fixture {
    root: PathBuf,
    tls: Arc<ServerConfig>,
    data_tls: Arc<ServerConfig>,
    work: PathBuf,
    password: Vec<u8>,
    faults: Faults,
}

impl Fixture {
    fn mark(&self, event: &str) -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.work.join("events"))?;
        writeln!(file, "{event}")
    }
}

enum Wire {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Wire {
    fn secure(mut tcp: TcpStream, config: Arc<ServerConfig>) -> io::Result<Self> {
        let mut conn = ServerConnection::new(config).map_err(io::Error::other)?;
        conn.complete_io(&mut tcp)?;
        Ok(Self::Tls(Box::new(StreamOwned::new(conn, tcp))))
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.read(buf),
            Self::Tls(tls) => tls.read(buf),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(tcp) => tcp.write(buf),
            Self::Tls(tls) => tls.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(tcp) => tcp.flush(),
            Self::Tls(tls) => tls.flush(),
        }
    }
}

fn reply(wire: &mut impl Write, line: &str) -> io::Result<()> {
    write!(wire, "{line}\r\n")?;
    wire.flush()
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn stamp(metadata: &fs::Metadata) -> io::Result<String> {
    OffsetDateTime::from(metadata.modified()?)
        .format(format_description!(
            "[year][month][day][hour][minute][second]"
        ))
        .map_err(io::Error::other)
}

fn listing(path: &Path, name: &[u8], machine: bool, faults: &Faults) -> io::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    let directory = metadata.is_dir();
    let size = metadata.len() + u64::from(faults.wrong_size);
    let mut line = if machine {
        let kind = if directory {
            "dir"
        } else if metadata.is_symlink() {
            "OS.unix=slink"
        } else {
            "file"
        };
        let size = if faults.no_size {
            String::new()
        } else {
            format!("size={size};")
        };
        format!("type={kind};{size}modify={}; ", stamp(&metadata)?).into_bytes()
    } else {
        let kind = if directory {
            'd'
        } else if metadata.is_symlink() {
            'l'
        } else {
            '-'
        };
        let date = OffsetDateTime::from(metadata.modified()?)
            .format(format_description!("[month repr:short] [day] [year]"))
            .map_err(io::Error::other)?;
        format!("{kind}rw-r--r-- 1 fixture fixture {size} {date} ").into_bytes()
    };
    if !machine && faults.pad_list {
        line.push(b' ');
    }
    line.extend_from_slice(name);
    if !machine && metadata.is_symlink() {
        line.extend_from_slice(b" -> ");
        line.extend_from_slice(fs::read_link(path)?.as_os_str().as_bytes());
    }
    Ok(line)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

enum DataCommand {
    List { machine: bool },
    Read { offset: u64 },
    Write { offset: u64 },
}

struct Transfer {
    cancel: Arc<AtomicBool>,
    task: JoinHandle<io::Result<()>>,
    upload: bool,
    upload_ready: Arc<AtomicBool>,
    completion_sent: bool,
}

impl Transfer {
    fn stop(self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.task.join();
    }
}

fn data_socket(listener: TcpListener, cancel: &AtomicBool) -> io::Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + IO_LIMIT;
    while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((tcp, _)) => {
                tcp.set_read_timeout(Some(IO_LIMIT))?;
                tcp.set_write_timeout(Some(IO_LIMIT))?;
                return Ok(tcp);
            }
            Err(error) if retryable(&error) => thread::sleep(POLL),
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "data connection"))
}

fn copy_data(
    mut input: impl Read,
    mut output: impl Write,
    faults: &Faults,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    let limit = faults.cut_after.unwrap_or(u64::MAX);
    let mut bytes = 0;
    let mut buffer = [0; 8192];
    let deadline = Instant::now() + SESSION_LIMIT;
    while !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
        if bytes == limit {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "fixture byte limit",
            ));
        }
        if faults.stall && bytes > 0 {
            thread::sleep(POLL);
            continue;
        }
        let chunk = if faults.stall { 1 } else { buffer.len() as u64 };
        let available = (limit - bytes).min(chunk) as usize;
        let got = input.read(&mut buffer[..available])?;
        if got == 0 {
            return Ok(bytes);
        }
        output.write_all(&buffer[..got])?;
        output.flush()?;
        bytes += got as u64;
    }
    Err(io::Error::new(io::ErrorKind::Interrupted, "transfer ended"))
}

fn data_transfer(
    fixture: &Fixture,
    listener: TcpListener,
    path: &Path,
    command: DataCommand,
    protected: bool,
    cancel: &AtomicBool,
    upload_ready: &AtomicBool,
) -> io::Result<()> {
    let tcp = data_socket(listener, cancel)?;
    if let Some(kind) = fixture.faults.cut_data_handshake {
        return Err(io::Error::new(kind, "fixture cut the data handshake"));
    }
    if fixture.faults.stall_data_handshake {
        fixture.mark("DATA HANDSHAKE STALLED")?;
        wait_for_transfer_stop(cancel);
        return Err(invalid("data handshake intentionally stalled"));
    }
    let mut wire = if protected && !fixture.faults.clear_data {
        Wire::secure(tcp, fixture.data_tls.clone())?
    } else {
        Wire::Plain(tcp)
    };
    if let Wire::Tls(tls) = &wire {
        let reused = tls.conn.handshake_kind() == Some(HandshakeKind::Resumed);
        fixture.mark(if reused { "DATA RESUMED" } else { "DATA TLS" })?;
        if fixture.faults.reuse_required && !reused {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "TLS reuse required",
            ));
        }
    }
    let download = matches!(command, DataCommand::Read { .. });
    match command {
        DataCommand::List { machine } => {
            let mut output = Vec::new();
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.as_bytes();
                if !machine && fixture.faults.hide_list_dot && name.starts_with(b".") {
                    continue;
                }
                if !name.iter().any(|&b| matches!(b, b'\r' | b'\n')) {
                    output.extend_from_slice(&listing(
                        &entry.path(),
                        name,
                        machine,
                        &fixture.faults,
                    )?);
                    output.extend_from_slice(b"\r\n");
                }
            }
            copy_data(output.as_slice(), &mut wire, &fixture.faults, cancel)?;
        }
        DataCommand::Read { offset } => {
            let mut input = fs::File::open(path)?;
            if offset > input.metadata()?.len() {
                return Err(invalid("restart beyond EOF"));
            }
            input.seek(SeekFrom::Start(offset))?;
            copy_data(input, &mut wire, &fixture.faults, cancel)?;
        }
        DataCommand::Write { offset } => {
            let mut output = fs::OpenOptions::new()
                .create(offset == 0)
                .truncate(offset == 0)
                .write(true)
                .open(path)?;
            if offset > output.metadata()?.len() {
                return Err(invalid("restart beyond EOF"));
            }
            output.seek(SeekFrom::Start(offset))?;
            let bytes = copy_data(&mut wire, &mut output, &fixture.faults, cancel)?;
            output.set_len(offset + bytes)?;
            if fixture.faults.hold_upload_open {
                upload_ready.store(true, Ordering::Release);
                wait_for_transfer_stop(cancel);
                return Ok(());
            }
        }
    }
    if !(download && fixture.faults.no_notify)
        && let Wire::Tls(tls) = &mut wire
    {
        tls.conn.send_close_notify();
    }
    wire.flush()
}

fn wait_for_transfer_stop(cancel: &AtomicBool) {
    let deadline = Instant::now() + IO_LIMIT;
    while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
        thread::sleep(POLL);
    }
}

struct Session {
    fixture: Arc<Fixture>,
    tls: Arc<ServerConfig>,
    control: BufReader<Wire>,
    pending: Vec<u8>,
    directory: PathBuf,
    rename: Option<PathBuf>,
    listener: Option<TcpListener>,
    transfer: Option<Transfer>,
    user_ok: bool,
    logged_in: bool,
    pbsz: bool,
    protected: bool,
    binary: bool,
    extended_only: bool,
    restart: u64,
}

impl Session {
    fn new(tcp: TcpStream, fixture: Arc<Fixture>, tls: Arc<ServerConfig>) -> io::Result<Self> {
        tcp.set_read_timeout(Some(POLL))?;
        tcp.set_write_timeout(Some(IO_LIMIT))?;
        Ok(Self {
            fixture,
            tls,
            control: BufReader::new(Wire::Plain(tcp)),
            pending: Vec::new(),
            directory: PathBuf::new(),
            rename: None,
            listener: None,
            transfer: None,
            user_ok: false,
            logged_in: false,
            pbsz: false,
            protected: false,
            binary: false,
            extended_only: false,
            restart: 0,
        })
    }

    fn reply(&mut self, line: &str) -> io::Result<()> {
        reply(self.control.get_mut(), line)
    }

    fn upgrade(&mut self) -> io::Result<()> {
        let Wire::Plain(tcp) = self.control.get_ref() else {
            return self.reply("503 TLS is already active");
        };
        let tcp = tcp.try_clone()?;
        if self.fixture.faults.inject_auth_reply {
            self.control
                .get_mut()
                .write_all(b"234 Begin TLS negotiation\r\n200 Injected plaintext reply\r\n")?;
        } else {
            self.reply("234 Begin TLS negotiation")?;
        }
        self.fixture.mark("AUTH ACCEPTED")?;
        if self.fixture.faults.cut_handshake {
            return Err(invalid("control handshake intentionally cut"));
        }
        if self.fixture.faults.stall_handshake {
            thread::sleep(IO_LIMIT);
            return Err(invalid("handshake intentionally stalled"));
        }
        tcp.set_read_timeout(Some(IO_LIMIT))?;
        let wire = Wire::secure(tcp, self.tls.clone())?;
        if let Wire::Tls(tls) = &wire {
            tls.sock.set_read_timeout(Some(POLL))?;
        }
        self.control = BufReader::new(wire);
        Ok(())
    }

    fn path(&self, arg: &[u8], leaf_link: bool) -> io::Result<PathBuf> {
        let mut path = self.fixture.root.clone();
        let relative = Path::new(std::ffi::OsStr::from_bytes(
            arg.strip_prefix(b"/").unwrap_or(arg),
        ));
        if !arg.starts_with(b"/") {
            path.push(&self.directory);
        }
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            match part {
                Component::Normal(name) => path.push(name),
                Component::CurDir => continue,
                _ => return Err(invalid("invalid fixture path")),
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_symlink() && !(leaf_link && parts.peek().is_none()) => {
                    return Err(invalid("symlink"));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(path)
    }

    fn passive(&mut self, extended: bool) -> io::Result<()> {
        let listener = TcpListener::bind((LOOPBACK, 0))?;
        let port = listener.local_addr()?.port();
        self.listener = Some(listener);
        if extended {
            self.reply(&format!("229 Entering Extended Passive Mode (|||{port}|)"))
        } else {
            let address = if self.fixture.faults.hostile_pasv {
                "203,0,113,21"
            } else {
                "127,0,0,1"
            };
            self.reply(&format!(
                "227 Entering Passive Mode ({address},{},{})",
                port / 256,
                port % 256
            ))
        }
    }

    fn start_transfer(&mut self, path: PathBuf, command: DataCommand) -> io::Result<()> {
        let Some(listener) = self.listener.take() else {
            return self.reply("425 Use EPSV or PASV first");
        };
        self.reply("150 Opening data connection")?;
        let fixture = self.fixture.clone();
        let protected = self.protected;
        let cancel = Arc::new(AtomicBool::new(false));
        let task_cancel = cancel.clone();
        let upload_ready = Arc::new(AtomicBool::new(false));
        let task_ready = upload_ready.clone();
        let upload = matches!(command, DataCommand::Write { .. });
        let task = thread::spawn(move || {
            data_transfer(
                &fixture,
                listener,
                &path,
                command,
                protected,
                &task_cancel,
                &task_ready,
            )
        });
        self.transfer = Some(Transfer {
            cancel,
            task,
            upload,
            upload_ready,
            completion_sent: false,
        });
        Ok(())
    }

    fn mutation_reply(&mut self, command: &str, reply: &str) -> io::Result<()> {
        if self.fixture.faults.lost_reply.as_deref() == Some(command) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "fixture drops mutation reply",
            ));
        }
        self.reply(reply)
    }

    fn file_command(&mut self, command: &str, arg: &[u8]) -> io::Result<()> {
        let path = self.path(arg, matches!(command, "DELE" | "MLST"))?;
        match command {
            "CWD" if path.is_dir() => {
                self.directory = path
                    .strip_prefix(&self.fixture.root)
                    .map_err(io::Error::other)?
                    .into();
                self.reply("250 Directory changed")
            }
            "MLST" | "MLSD" if self.fixture.faults.no_mlsd => {
                self.reply("502 Machine listing disabled")
            }
            "MLST" | "MLSD" | "LIST" if self.fixture.faults.opaque_stat => {
                self.reply("550 File unavailable")
            }
            "MLST" => {
                let entry = listing(&path, arg, true, &self.fixture.faults)?;
                let wire = self.control.get_mut();
                wire.write_all(b"250-Listing\r\n ")?;
                wire.write_all(&entry)?;
                wire.write_all(b"\r\n250 End\r\n")?;
                wire.flush()
            }
            "LIST" | "MLSD" if path.is_dir() => self.start_transfer(
                path,
                DataCommand::List {
                    machine: command == "MLSD",
                },
            ),
            "SIZE" if path.is_file() && !self.fixture.faults.no_size => {
                self.reply(&format!("213 {}", path.metadata()?.len()))
            }
            "MDTM" => self.reply(&format!("213 {}", stamp(&path.metadata()?)?)),
            "RETR" | "STOR" => {
                let offset = std::mem::take(&mut self.restart);
                let transfer = if command == "RETR" {
                    DataCommand::Read { offset }
                } else {
                    DataCommand::Write { offset }
                };
                self.start_transfer(path, transfer)
            }
            "RNFR" if path.exists() => {
                self.rename = Some(path);
                self.reply("350 Send RNTO")
            }
            "RNTO" => {
                let Some(from) = self.rename.take() else {
                    return self.reply("503 Send RNFR first");
                };
                fs::rename(from, path)?;
                self.mutation_reply(command, "250 Renamed")
            }
            "DELE" => {
                fs::remove_file(path)?;
                self.mutation_reply(command, "250 Deleted")
            }
            "MKD" => {
                fs::create_dir(path)?;
                self.mutation_reply(command, "257 Directory created")
            }
            "RMD" => {
                fs::remove_dir(path)?;
                self.mutation_reply(command, "250 Removed")
            }
            _ => self.reply("550 File unavailable"),
        }
    }

    fn command(&mut self, line: &[u8]) -> io::Result<bool> {
        let (verb, arg) = match line.iter().position(|&b| b == b' ') {
            Some(space) => (&line[..space], &line[space + 1..]),
            None => (line, &[][..]),
        };
        let command = std::str::from_utf8(verb)
            .map_err(|_| invalid("invalid command"))?
            .to_ascii_uppercase();
        // This fixture models Telnet IAC escaping in the byte arguments.
        let mut decoded = Vec::new();
        let mut input = arg.iter().copied();
        while let Some(byte) = input.next() {
            if byte == 0xff && input.next() != Some(0xff) {
                return Err(invalid("unescaped IAC"));
            }
            decoded.push(byte);
        }
        let arg = decoded.as_slice();
        let secure = matches!(self.control.get_ref(), Wire::Tls(_));
        if arg.iter().any(|&b| matches!(b, 0 | b'\r' | b'\n')) {
            self.reply("501 Invalid argument")?;
            return Ok(true);
        }
        match command.as_str() {
            "USER" => self
                .fixture
                .mark(if secure { "USER TLS" } else { "USER CLEAR" })?,
            "PASS" => self
                .fixture
                .mark(if secure { "PASS TLS" } else { "PASS CLEAR" })?,
            "AUTH" | "PBSZ" | "PROT" | "TYPE" | "SIZE" | "RETR" | "STOR" | "REST" | "EPSV"
            | "PASV" | "MLST" | "MLSD" | "LIST" | "CWD" | "RNFR" | "RNTO" | "DELE" | "RMD"
            | "MKD" => self.fixture.mark(&command)?,
            _ => {}
        }
        if self.fixture.faults.refuse.as_deref() == Some(command.as_str()) {
            self.reply("502 Fixture refusal")?;
            return Ok(true);
        }
        if let Some((verb, status)) = &self.fixture.faults.status
            && verb == &command
        {
            self.reply(&format!("{status} Fixture response"))?;
            return Ok(true);
        }
        match command.as_str() {
            "QUIT" => {
                self.reply("221 Bye")?;
                return Ok(false);
            }
            "AUTH" if arg.eq_ignore_ascii_case(b"TLS") => self.upgrade()?,
            "FEAT" => {
                let machine = if self.fixture.faults.no_mlsd {
                    ""
                } else {
                    " MLST type*;size*;modify*;\r\n"
                };
                self.reply(&format!("211-Features\r\n AUTH TLS\r\n PBSZ\r\n PROT\r\n EPSV\r\n REST STREAM\r\n SIZE\r\n MDTM\r\n{machine}211 End"))?;
            }
            "USER" if secure => {
                self.logged_in = false;
                self.user_ok = arg == USER.as_bytes();
                self.reply("331 Password required")?;
            }
            "PASS" if secure => {
                self.logged_in = self.user_ok && arg == self.fixture.password;
                if self.fixture.faults.echo_pass {
                    let wire = self.control.get_mut();
                    wire.write_all(b"530 Echo ")?;
                    wire.write_all(arg)?;
                    wire.write_all(b"\r\n")?;
                    wire.flush()?;
                    return Ok(true);
                }
                self.reply(if self.logged_in {
                    "230 Logged in"
                } else {
                    "530 Login incorrect"
                })?;
            }
            "PBSZ" if secure && arg == b"0" => {
                self.pbsz = true;
                self.reply("200 PBSZ 0")?;
            }
            "PROT" if self.pbsz && arg == b"P" => {
                self.protected = true;
                self.reply("200 Protection set to Private")?;
            }
            _ if !self.logged_in => self.reply("530 TLS login required")?,
            "ABOR" => {
                if let Some(transfer) = self.transfer.take() {
                    transfer.stop();
                    self.reply("426 Transfer aborted")?;
                    self.reply("226 Abort complete")?;
                } else {
                    self.reply("225 No transfer in progress")?;
                }
            }
            "NOOP" => self.reply("200 OK")?,
            _ if self
                .transfer
                .as_ref()
                .is_some_and(|transfer| !transfer.completion_sent) =>
            {
                self.reply("450 Transfer in progress")?
            }
            "EPSV" if arg.eq_ignore_ascii_case(b"ALL") => {
                self.extended_only = true;
                self.listener = None;
                self.reply("200 EPSV ALL accepted")?;
            }
            "PASV" | "PORT" | "EPRT" if self.extended_only => {
                self.reply("501 Only EPSV is allowed after EPSV ALL")?;
            }
            "EPSV" if self.fixture.faults.hostile_pasv => self.reply("502 EPSV disabled")?,
            "EPSV" if matches!(arg, b"" | b"1") => self.passive(true)?,
            "PASV" if arg.is_empty() => self.passive(false)?,
            "SYST" => self.reply("215 UNIX Type: L8")?,
            "PWD" => {
                let directory = self.directory.to_string_lossy().replace('"', "\"\"");
                self.reply(&format!("257 \"/{directory}\""))?;
            }
            "TYPE" if matches!(arg, b"A" | b"I") => {
                self.binary = arg == b"I";
                self.restart = 0;
                self.reply("200 Type accepted")?;
            }
            "STRU" if arg == b"F" => self.reply("200 File structure")?,
            "MODE" if arg == b"S" => self.reply("200 Stream mode")?,
            "OPTS" if arg.eq_ignore_ascii_case(b"UTF8 ON") => self.reply("200 UTF8 enabled")?,
            "REST" if self.binary => {
                match std::str::from_utf8(arg).ok().and_then(|s| s.parse().ok()) {
                    Some(offset) => {
                        self.restart = offset;
                        self.reply("350 Restart position accepted")?;
                    }
                    None => self.reply("501 Invalid restart position")?,
                }
            }
            "SIZE" | "RETR" | "STOR" if !self.binary && self.fixture.faults.reuse_required => {
                self.reply("503 Binary mode required")?
            }
            "CWD" | "MLST" | "MLSD" | "LIST" | "SIZE" | "MDTM" | "RETR" | "STOR" | "RNFR"
            | "RNTO" | "DELE" | "MKD" | "RMD" => {
                if let Err(error) = self.file_command(&command, arg) {
                    if error.kind() == io::ErrorKind::ConnectionAborted {
                        return Err(error);
                    }
                    self.reply("550 File unavailable")?;
                }
            }
            _ => self.reply("502 Command unavailable")?,
        }
        Ok(true)
    }

    fn run(&mut self) -> io::Result<()> {
        self.fixture.mark("CONNECTED")?;
        if self.fixture.faults.stall_greeting {
            thread::sleep(IO_LIMIT);
            return Ok(());
        }
        self.reply("220 Explicit FTPS fixture")?;
        let deadline = Instant::now() + SESSION_LIMIT;
        while Instant::now() < deadline {
            if let Some(transfer) = &mut self.transfer
                && transfer.upload_ready.swap(false, Ordering::AcqRel)
            {
                transfer.completion_sent = true;
                self.reply("226 Transfer complete")?;
                self.fixture.mark("226 WHILE DATA OPEN")?;
            }
            if self
                .transfer
                .as_ref()
                .is_some_and(|transfer| transfer.task.is_finished())
            {
                let transfer = self.transfer.take().expect("checked above");
                let status = match transfer.task.join() {
                    Ok(Ok(())) if transfer.upload && self.fixture.faults.upload_250 => {
                        "250 File action okay"
                    }
                    Ok(Ok(())) if self.fixture.faults.double_completion => {
                        "226 Transfer complete\r\n226 Transfer complete"
                    }
                    Ok(Ok(())) => "226 Transfer complete",
                    Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused => {
                        "522 TLS reuse required"
                    }
                    _ => "426 Transfer interrupted",
                };
                if !transfer.completion_sent {
                    self.reply(status)?;
                }
            }
            let remaining = 4097 - self.pending.len();
            match self
                .control
                .by_ref()
                .take(remaining as u64)
                .read_until(b'\n', &mut self.pending)
            {
                Ok(0) => {
                    self.fixture.mark("CONTROL EOF")?;
                    break;
                }
                Ok(_) if self.pending.ends_with(b"\r\n") && self.pending.len() <= 4096 => {
                    let bytes = std::mem::take(&mut self.pending);
                    if !self.command(&bytes[..bytes.len() - 2])? {
                        break;
                    }
                }
                Err(error) if retryable(&error) && self.pending.len() <= 4096 => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    self.fixture.mark("CONTROL EOF")?;
                    break;
                }
                Err(error) => return Err(error),
                Ok(_) => return Err(invalid("invalid FTP command line")),
            }
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(transfer) = self.transfer.take() {
            transfer.stop();
        }
    }
}

fn tls_config(
    work: &Path,
    certificate: &str,
    version: Option<&'static SupportedProtocolVersion>,
    wrong_key: bool,
) -> io::Result<Arc<ServerConfig>> {
    let leaf = CertificateDer::from(fs::read(work.join(format!("certs/{certificate}.der")))?);
    let key_file = if wrong_key { "changed" } else { certificate };
    let key = PrivatePkcs8KeyDer::from(fs::read(work.join(format!("certs/{key_file}.key")))?);
    let mut chain = vec![leaf];
    if let Ok(issuer) = fs::read(work.join("certs/ca.der")) {
        chain.push(CertificateDer::from(issuer));
    }
    #[expect(
        deprecated,
        reason = "Use the workspace's ring provider for the fixture"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone());
    let builder = match version {
        Some(version) => builder.with_protocol_versions(&[version]),
        None => builder.with_safe_default_protocol_versions(),
    }
    .map_err(io::Error::other)?
    .with_no_client_auth();
    if wrong_key {
        let signing_key = provider
            .key_provider
            .load_private_key(key.into())
            .map_err(io::Error::other)?;
        let key = CertifiedKey::new(chain, signing_key);
        Ok(Arc::new(
            builder.with_cert_resolver(Arc::new(SingleCertAndKey::from(key))),
        ))
    } else {
        builder
            .with_single_cert(chain, key.into())
            .map(Arc::new)
            .map_err(io::Error::other)
    }
}

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let work = PathBuf::from(
        args.next()
            .ok_or_else(|| invalid("expected fixture workspace"))?,
    );
    let ready = PathBuf::from(args.next().ok_or_else(|| invalid("expected ready file"))?);
    let mut certificate = "valid";
    let mut faults = Faults::default();
    let mut changed_data = false;
    let mut changed_control = false;
    let mut no_reuse = false;
    let mut bad_handshake = None;
    let mut tls13_only = false;
    let mut reject_both_versions = false;
    let mut control_tickets_only = false;
    for option in args {
        match option.as_str() {
            "--no-mlsd" => faults.no_mlsd = true,
            "--pad-list" => faults.pad_list = true,
            "--clear-data" => faults.clear_data = true,
            "--changed-certificate" => certificate = "changed",
            "--wrong-host-name" => certificate = "wrong",
            "--expired-certificate" => certificate = "expired",
            "--invalid-signature" => certificate = "invalid",
            "--stall-data" => faults.stall = true,
            "--changed-data" => changed_data = true,
            "--changed-control-after-probe" => changed_control = true,
            "--no-reuse" => no_reuse = true,
            "--reuse-required" => faults.reuse_required = true,
            "--hostile-pasv" => faults.hostile_pasv = true,
            "--unknown-size" => faults.no_size = true,
            "--no-data-notify" => faults.no_notify = true,
            "--wrong-size" => faults.wrong_size = true,
            "--upload-250" => faults.upload_250 = true,
            "--stall-greeting" => faults.stall_greeting = true,
            "--stall-handshake" => faults.stall_handshake = true,
            "--cut-handshake" => faults.cut_handshake = true,
            "--echo-pass" => faults.echo_pass = true,
            "--opaque-stat" => faults.opaque_stat = true,
            "--hide-list-dot" => faults.hide_list_dot = true,
            "--inject-auth-reply" => faults.inject_auth_reply = true,
            "--hold-upload-open" => faults.hold_upload_open = true,
            "--stall-data-handshake" => faults.stall_data_handshake = true,
            "--cut-data-handshake-426" => {
                faults.cut_data_handshake = Some(io::ErrorKind::ConnectionAborted);
            }
            "--cut-data-handshake-522" => {
                faults.cut_data_handshake = Some(io::ErrorKind::ConnectionRefused);
            }
            "--double-completion" => faults.double_completion = true,
            "--bad-handshake-tls12" => bad_handshake = Some(&rustls::version::TLS12),
            "--bad-handshake-tls13" => bad_handshake = Some(&rustls::version::TLS13),
            "--tls13-only" => tls13_only = true,
            "--reject-both-versions" => reject_both_versions = true,
            "--control-tickets-only" => {
                control_tickets_only = true;
                faults.reuse_required = true;
            }
            _ if option.starts_with("--refuse=") => faults.refuse = Some(option[9..].to_owned()),
            _ if option.starts_with("--lost=") => faults.lost_reply = Some(option[7..].to_owned()),
            _ if option.starts_with("--status=") => {
                let (verb, code) = option[9..]
                    .split_once(':')
                    .ok_or_else(|| invalid("expected status"))?;
                faults.status = Some((verb.into(), code.parse().map_err(io::Error::other)?));
            }
            _ if option.starts_with("--cut-after=") => {
                faults.cut_after = Some(option[12..].parse().map_err(io::Error::other)?);
            }
            _ => return Err(invalid("unknown fixture option")),
        }
    }
    let version =
        bad_handshake.or((tls13_only || reject_both_versions).then_some(&rustls::version::TLS13));
    let tls = tls_config(&work, certificate, version, false)?;
    let alternate = if changed_control {
        Some(tls_config(&work, "changed", None, false)?)
    } else if reject_both_versions {
        Some(tls_config(
            &work,
            certificate,
            Some(&rustls::version::TLS12),
            false,
        )?)
    } else if let Some(version) = bad_handshake {
        Some(tls_config(&work, certificate, Some(version), true)?)
    } else {
        None
    };
    let data_tls = if changed_data {
        tls_config(&work, "changed", None, false)?
    } else if no_reuse {
        tls_config(&work, certificate, None, false)?
    } else if control_tickets_only {
        let mut data = (*tls).clone();
        data.send_tls13_tickets = 0;
        Arc::new(data)
    } else {
        tls.clone()
    };
    let password = match fs::read(work.join("fixture-password")) {
        Ok(password) => password,
        Err(error) if error.kind() == io::ErrorKind::NotFound => PASSWORD.as_bytes().to_vec(),
        Err(error) => return Err(error),
    };
    let fixture = Arc::new(Fixture {
        root: work.join("data").canonicalize()?,
        tls,
        data_tls,
        work,
        password,
        faults,
    });
    let listener = TcpListener::bind((LOOPBACK, 0))?;
    let mut ready_tmp = ready.clone().into_os_string();
    ready_tmp.push(".tmp");
    fs::write(&ready_tmp, listener.local_addr()?.port().to_string())?;
    fs::rename(ready_tmp, ready)?;
    // The TLS 1.3 signature fixture allows one valid probe, after the
    // initial TLS 1.2 attempt has received a version alert.
    let switch_after =
        if bad_handshake.is_some_and(|version| std::ptr::eq(version, &rustls::version::TLS13)) {
            2
        } else {
            1
        };
    for (index, connection) in listener.incoming().enumerate() {
        let tcp = connection?;
        let fixture = fixture.clone();
        let tls = if index >= switch_after {
            alternate.as_ref().unwrap_or(&fixture.tls)
        } else {
            &fixture.tls
        }
        .clone();
        thread::spawn(move || {
            if let Err(error) =
                Session::new(tcp, fixture, tls).and_then(|mut session| session.run())
            {
                eprintln!("FTPS fixture connection: {error}");
            }
        });
    }
    Ok(())
}
