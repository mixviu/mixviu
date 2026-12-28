// SPDX-License-Identifier: MIT OR Apache-2.0
//! Loopback-only explicit FTPS fixture. The Mix harness supplies the certificates
//! and data directory, owns the process, and removes its workspace.

use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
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
    clear_data: bool,
    cut_after: Option<u64>,
    stall: bool,
}

struct Fixture {
    root: PathBuf,
    tls: Arc<ServerConfig>,
    faults: Faults,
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

fn listing(path: &Path, name: &str, machine: bool) -> io::Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    let directory = metadata.is_dir();
    let size = metadata.len();
    if machine {
        let kind = if directory { "dir" } else { "file" };
        return Ok(format!(
            "type={kind};size={size};modify={}; {name}",
            stamp(&metadata)?
        ));
    }
    let kind = if directory { 'd' } else { '-' };
    let date = OffsetDateTime::from(metadata.modified()?)
        .format(format_description!("[month repr:short] [day] [year]"))
        .map_err(io::Error::other)?;
    Ok(format!(
        "{kind}rw-r--r-- 1 fixture fixture {size} {date} {name}"
    ))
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
) -> io::Result<()> {
    let tcp = data_socket(listener, cancel)?;
    let mut wire = if protected && !fixture.faults.clear_data {
        Wire::secure(tcp, fixture.tls.clone())?
    } else {
        Wire::Plain(tcp)
    };
    match command {
        DataCommand::List { machine } => {
            let mut output = Vec::new();
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let name = entry.file_name();
                if !entry.file_type()?.is_symlink()
                    && let Some(name) = name.to_str()
                    && !name.chars().any(char::is_control)
                {
                    reply(&mut output, &listing(&entry.path(), name, machine)?)?;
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
        }
    }
    if let Wire::Tls(tls) = &mut wire {
        tls.conn.send_close_notify();
    }
    wire.flush()
}

struct Session {
    fixture: Arc<Fixture>,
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
    fn new(tcp: TcpStream, fixture: Arc<Fixture>) -> io::Result<Self> {
        tcp.set_read_timeout(Some(POLL))?;
        tcp.set_write_timeout(Some(IO_LIMIT))?;
        Ok(Self {
            fixture,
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
        self.reply("234 Begin TLS negotiation")?;
        tcp.set_read_timeout(Some(IO_LIMIT))?;
        let wire = Wire::secure(tcp, self.fixture.tls.clone())?;
        if let Wire::Tls(tls) = &wire {
            tls.sock.set_read_timeout(Some(POLL))?;
        }
        self.control = BufReader::new(wire);
        Ok(())
    }

    fn path(&self, arg: &str) -> io::Result<PathBuf> {
        let mut path = self.fixture.root.clone();
        let relative = Path::new(arg.trim_start_matches('/'));
        if !arg.starts_with('/') {
            path.push(&self.directory);
        }
        for part in relative.components() {
            match part {
                Component::Normal(name) => path.push(name),
                Component::CurDir => continue,
                _ => return Err(invalid("invalid fixture path")),
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_symlink() => return Err(invalid("symlink")),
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
            self.reply(&format!(
                "227 Entering Passive Mode (127,0,0,1,{},{})",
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
        let task = thread::spawn(move || {
            data_transfer(&fixture, listener, &path, command, protected, &task_cancel)
        });
        self.transfer = Some(Transfer { cancel, task });
        Ok(())
    }

    fn file_command(&mut self, command: &str, arg: &str) -> io::Result<()> {
        let path = self.path(arg)?;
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
            "MLST" => {
                let entry = listing(&path, arg, true)?;
                self.reply(&format!("250-Listing\r\n {entry}\r\n250 End"))
            }
            "LIST" | "MLSD" if path.is_dir() => self.start_transfer(
                path,
                DataCommand::List {
                    machine: command == "MLSD",
                },
            ),
            "SIZE" if path.is_file() => self.reply(&format!("213 {}", path.metadata()?.len())),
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
                self.reply("250 Renamed")
            }
            "DELE" => {
                fs::remove_file(path)?;
                self.reply("250 Deleted")
            }
            "MKD" => {
                fs::create_dir(path)?;
                self.reply(&format!("257 \"{}\"", arg.replace('"', "\"\"")))
            }
            "RMD" => {
                fs::remove_dir(path)?;
                self.reply("250 Removed")
            }
            _ => self.reply("550 File unavailable"),
        }
    }

    fn command(&mut self, line: &str) -> io::Result<bool> {
        let (command, arg) = line.split_once(' ').unwrap_or((line, ""));
        let command = command.to_ascii_uppercase();
        let secure = matches!(self.control.get_ref(), Wire::Tls(_));
        if arg.chars().any(char::is_control) {
            self.reply("501 Invalid argument")?;
            return Ok(true);
        }
        match command.as_str() {
            "QUIT" => {
                self.reply("221 Bye")?;
                return Ok(false);
            }
            "AUTH" if arg.eq_ignore_ascii_case("TLS") => self.upgrade()?,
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
                self.user_ok = arg == USER;
                self.reply("331 Password required")?;
            }
            "PASS" if secure => {
                self.logged_in = self.user_ok && arg == PASSWORD;
                self.reply(if self.logged_in {
                    "230 Logged in"
                } else {
                    "530 Login incorrect"
                })?;
            }
            "PBSZ" if secure && arg == "0" => {
                self.pbsz = true;
                self.reply("200 PBSZ 0")?;
            }
            "PROT" if self.pbsz && arg == "P" => {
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
            _ if self.transfer.is_some() => self.reply("450 Transfer in progress")?,
            "EPSV" if arg.eq_ignore_ascii_case("ALL") => {
                self.extended_only = true;
                self.listener = None;
                self.reply("200 EPSV ALL accepted")?;
            }
            "PASV" | "PORT" | "EPRT" if self.extended_only => {
                self.reply("501 Only EPSV is allowed after EPSV ALL")?;
            }
            "EPSV" if matches!(arg, "" | "1") => self.passive(true)?,
            "PASV" if arg.is_empty() => self.passive(false)?,
            "SYST" => self.reply("215 UNIX Type: L8")?,
            "PWD" => {
                let directory = self.directory.to_string_lossy().replace('"', "\"\"");
                self.reply(&format!("257 \"/{directory}\""))?;
            }
            "TYPE" if matches!(arg, "A" | "I") => {
                self.binary = arg == "I";
                self.restart = 0;
                self.reply("200 Type accepted")?;
            }
            "STRU" if arg == "F" => self.reply("200 File structure")?,
            "MODE" if arg == "S" => self.reply("200 Stream mode")?,
            "OPTS" if arg.eq_ignore_ascii_case("UTF8 ON") => self.reply("200 UTF8 enabled")?,
            "REST" if self.binary => match arg.parse() {
                Ok(offset) => {
                    self.restart = offset;
                    self.reply("350 Restart position accepted")?;
                }
                Err(_) => self.reply("501 Invalid restart position")?,
            },
            "CWD" | "MLST" | "MLSD" | "LIST" | "SIZE" | "MDTM" | "RETR" | "STOR" | "RNFR"
            | "RNTO" | "DELE" | "MKD" | "RMD" => {
                if self.file_command(&command, arg).is_err() {
                    self.reply("550 File unavailable")?;
                }
            }
            _ => self.reply("502 Command unavailable")?,
        }
        Ok(true)
    }

    fn run(&mut self) -> io::Result<()> {
        self.reply("220 Explicit FTPS fixture")?;
        let deadline = Instant::now() + SESSION_LIMIT;
        while Instant::now() < deadline {
            if self
                .transfer
                .as_ref()
                .is_some_and(|transfer| transfer.task.is_finished())
            {
                let transfer = self.transfer.take().expect("checked above");
                let ok = match transfer.task.join() {
                    Ok(Ok(())) => true,
                    Ok(Err(error)) => {
                        eprintln!("FTPS data transfer: {error}");
                        false
                    }
                    Err(_) => false,
                };
                self.reply(if ok {
                    "226 Transfer complete"
                } else {
                    "426 Transfer interrupted"
                })?;
            }
            let remaining = 4097 - self.pending.len();
            match self
                .control
                .by_ref()
                .take(remaining as u64)
                .read_until(b'\n', &mut self.pending)
            {
                Ok(0) => break,
                Ok(_) if self.pending.ends_with(b"\r\n") && self.pending.len() <= 4096 => {
                    let bytes = std::mem::take(&mut self.pending);
                    let line =
                        std::str::from_utf8(&bytes[..bytes.len() - 2]).map_err(io::Error::other)?;
                    if !self.command(line)? {
                        break;
                    }
                }
                Err(error) if retryable(&error) && self.pending.len() <= 4096 => {}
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

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1);
    let work = PathBuf::from(
        args.next()
            .ok_or_else(|| invalid("expected fixture workspace"))?,
    );
    let ready = PathBuf::from(args.next().ok_or_else(|| invalid("expected ready file"))?);
    let mut certificate = "valid";
    let mut faults = Faults::default();
    for option in args {
        match option.as_str() {
            "--no-mlsd" => faults.no_mlsd = true,
            "--clear-data" => faults.clear_data = true,
            "--changed-certificate" => certificate = "changed",
            "--wrong-host-name" => certificate = "wrong",
            "--stall-data" => faults.stall = true,
            _ if option.starts_with("--cut-after=") => {
                faults.cut_after = Some(option[12..].parse().map_err(io::Error::other)?);
            }
            _ => return Err(invalid("unknown fixture option")),
        }
    }
    let leaf = CertificateDer::from(fs::read(work.join(format!("certs/{certificate}.der")))?);
    let key = PrivatePkcs8KeyDer::from(fs::read(work.join(format!("certs/{certificate}.key")))?);
    #[expect(
        deprecated,
        reason = "Use the workspace's ring provider for the fixture"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(vec![leaf], key.into())
        .map_err(io::Error::other)?;
    let fixture = Arc::new(Fixture {
        root: work.join("data").canonicalize()?,
        tls: Arc::new(tls),
        faults,
    });
    let listener = TcpListener::bind((LOOPBACK, 0))?;
    let mut ready_tmp = ready.clone().into_os_string();
    ready_tmp.push(".tmp");
    fs::write(&ready_tmp, listener.local_addr()?.port().to_string())?;
    fs::rename(ready_tmp, ready)?;
    for connection in listener.incoming() {
        let tcp = connection?;
        let fixture = fixture.clone();
        thread::spawn(move || {
            if let Err(error) = Session::new(tcp, fixture).and_then(|mut session| session.run()) {
                eprintln!("FTPS fixture connection: {error}");
            }
        });
    }
    Ok(())
}
