// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wire-level checks invoked by tools/ci/remote_ftps.mix.

use rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned, pki_types::CertificateDer,
};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream},
    path::Path,
    sync::Arc,
    time::Duration,
};

const HOST: &str = "fixture.example";
const CONTENT: &[u8] = b"0123456789 fixture payload\n";
type Tls = StreamOwned<ClientConnection, TcpStream>;

fn tcp(port: u16) -> io::Result<TcpStream> {
    let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    Ok(socket)
}

fn response(reader: &mut impl BufRead, expected: &str) -> io::Result<String> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    assert_eq!(line.get(..3), Some(expected), "{line:?}");
    if line.as_bytes()[3] == b'-' {
        loop {
            let mut next = String::new();
            if reader.read_line(&mut next)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let done = next.starts_with(&format!("{expected} "));
            line.push_str(&next);
            if done {
                break;
            }
        }
    }
    Ok(line)
}

fn command<S: Read + Write>(
    wire: &mut BufReader<S>,
    text: &str,
    expected: &str,
) -> io::Result<String> {
    write!(wire.get_mut(), "{text}\r\n")?;
    wire.get_mut().flush()?;
    response(wire, expected)
}

fn tls(socket: TcpStream, config: Arc<ClientConfig>) -> io::Result<Tls> {
    let mut conn = ClientConnection::new(config, HOST.try_into().expect("fixed DNS name"))
        .map_err(io::Error::other)?;
    let mut socket = socket;
    conn.complete_io(&mut socket)?;
    Ok(StreamOwned::new(conn, socket))
}

fn connect(port: u16, config: Arc<ClientConfig>) -> io::Result<BufReader<Tls>> {
    let mut wire = BufReader::new(tcp(port)?);
    response(&mut wire, "220")?;
    command(&mut wire, "AUTH TLS", "234")?;
    Ok(BufReader::new(tls(wire.into_inner(), config)?))
}

fn passive(control: &mut BufReader<Tls>, extended: bool) -> io::Result<TcpStream> {
    let (verb, code) = if extended {
        ("EPSV", "229")
    } else {
        ("PASV", "227")
    };
    let reply = command(control, verb, code)?;
    let (_, tail) = reply.split_once('(').expect("passive port");
    let (addr, _) = tail.split_once(')').expect("passive port");
    let port = if extended {
        addr.trim_matches('|').parse().expect("EPSV port")
    } else {
        let numbers: Vec<u8> = addr
            .split(',')
            .map(|s| s.parse().expect("PASV tuple"))
            .collect();
        assert_eq!(&numbers[..4], &[127, 0, 0, 1]);
        u16::from_be_bytes(numbers[4..].try_into().expect("two port bytes"))
    };
    tcp(port)
}

fn download(
    control: &mut BufReader<Tls>,
    config: Arc<ClientConfig>,
    cmd: &str,
    extended: bool,
) -> io::Result<Vec<u8>> {
    let socket = passive(control, extended)?;
    command(control, cmd, "150")?;
    let mut data = tls(socket, config)?;
    let mut bytes = Vec::new();
    data.read_to_end(&mut bytes)?;
    response(control, "226")?;
    Ok(bytes)
}

fn upload(
    control: &mut BufReader<Tls>,
    config: Arc<ClientConfig>,
    content: &[u8],
    extended: bool,
) -> io::Result<()> {
    let socket = passive(control, extended)?;
    command(control, "STOR sample", "150")?;
    let mut data = tls(socket, config)?;
    data.write_all(content)?;
    data.conn.send_close_notify();
    data.flush()?;
    // Read the peer's close_notify before releasing the TCP socket.
    let mut reply = [0];
    assert_eq!(data.read(&mut reply)?, 0);
    response(control, "226")?;
    Ok(())
}

fn ordinary(control: &mut BufReader<Tls>, config: Arc<ClientConfig>) -> io::Result<()> {
    command(control, "STRU F", "200")?;
    command(control, "MODE S", "200")?;
    command(control, "OPTS UTF8 ON", "200")?;
    command(control, "MKD folder", "257")?;
    command(control, "CWD folder", "250")?;
    upload(
        control,
        config.clone(),
        b"0123 an old tail longer than the restarted file",
        true,
    )?;
    command(control, "REST 4", "350")?;
    upload(control, config.clone(), &CONTENT[4..], false)?;

    command(control, "REST 9", "350")?;
    assert_eq!(
        download(control, config.clone(), "RETR sample", false)?,
        CONTENT[9..]
    );
    assert_eq!(
        download(control, config.clone(), "RETR sample", true)?,
        CONTENT
    );
    assert_eq!(
        command(control, "SIZE sample", "213")?.trim(),
        format!("213 {}", CONTENT.len())
    );
    let mdtm = command(control, "MDTM sample", "213")?;
    let stamp = mdtm.trim().strip_prefix("213 ").expect("timestamp");
    assert!(stamp.len() == 14 && stamp.bytes().all(|byte| byte.is_ascii_digit()));
    let facts = format!("type=file;size={};modify={stamp}; sample", CONTENT.len());
    assert!(command(control, "MLST sample", "250")?.contains(&facts));
    assert!(
        String::from_utf8_lossy(&download(control, config.clone(), "MLSD", true)?).contains(&facts)
    );
    assert!(
        String::from_utf8_lossy(&download(control, config.clone(), "LIST", false)?)
            .contains(" sample\r\n")
    );
    command(control, "TYPE A", "200")?;
    command(control, "EPSV ALL", "200")?;
    command(control, "PASV", "501")?;
    assert_eq!(download(control, config, "RETR sample", true)?, CONTENT);
    command(control, "RNFR sample", "350")?;
    command(control, "RNTO renamed", "250")?;
    command(control, "SIZE sample", "550")?;
    command(control, "DELE renamed", "250")?;
    command(control, "CWD /", "250")?;
    command(control, "RMD folder", "250")?;
    Ok(())
}

fn check(root: &Path, port: u16, case: &str) -> io::Result<()> {
    let mut trust = RootCertStore::empty();
    trust
        .add(CertificateDer::from(fs::read(root.join("certs/ca.der"))?))
        .map_err(io::Error::other)?;
    #[expect(
        deprecated,
        reason = "Use the workspace's ring provider for the fixture"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_root_certificates(trust)
            .with_no_client_auth(),
    );
    let connection = connect(port, config.clone());
    if case == "wrong-host-name" {
        let error = connection.expect_err("accepted a wrong TLS host name");
        assert!(
            matches!(
                error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<rustls::Error>()),
                Some(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::NotValidForNameContext { .. }
                ))
            ),
            "{error}"
        );
        return Ok(());
    }
    let mut control = connection?;
    let expected = fs::read(root.join("certs/valid.der"))?;
    let leaf = &control.get_ref().conn.peer_certificates().expect("leaf")[0];
    if case == "changed-certificate" {
        assert_ne!(leaf.as_ref(), expected);
        assert_eq!(leaf.as_ref(), fs::read(root.join("certs/changed.der"))?);
        return Ok(());
    }
    assert_eq!(leaf.as_ref(), expected);
    command(&mut control, "USER fixture", "331")?;
    command(&mut control, "PASS wrong-password", "530")?;
    command(&mut control, "SIZE baseline", "530")?;
    command(&mut control, "USER fixture", "331")?;
    command(&mut control, "PASS fixture-password", "230")?;
    command(&mut control, "PBSZ 0", "200")?;
    command(&mut control, "PROT P", "200")?;
    command(&mut control, "TYPE I", "200")?;
    match case {
        "ordinary" => ordinary(&mut control, config)?,
        "no-mlsd" => {
            assert!(!command(&mut control, "FEAT", "211")?.contains("MLST"));
            command(&mut control, "MLST baseline", "502")?;
            command(&mut control, "MLSD", "502")?;
            assert!(
                String::from_utf8_lossy(&download(&mut control, config, "LIST", true)?)
                    .contains(" baseline\r\n")
            );
        }
        "clear-data" => {
            let mut plain = passive(&mut control, true)?;
            command(&mut control, "RETR baseline", "150")?;
            let mut bytes = Vec::new();
            plain.read_to_end(&mut bytes)?;
            assert_eq!(bytes, CONTENT);
            response(&mut control, "226")?;
        }
        "cut-after" | "stall-data" => {
            let socket = passive(&mut control, true)?;
            command(&mut control, "RETR baseline", "150")?;
            let mut data = tls(socket, config)?;
            if case == "cut-after" {
                let mut partial = Vec::new();
                let error = data
                    .read_to_end(&mut partial)
                    .expect_err("completed a cut transfer");
                assert!(matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                ));
                assert_eq!(partial, CONTENT[..5]);
                response(&mut control, "426")?;
            } else {
                let mut first = [0];
                data.read_exact(&mut first)?;
                assert_eq!(first, CONTENT[..1]);
                data.sock
                    .set_read_timeout(Some(Duration::from_millis(100)))?;
                let error = data.read_exact(&mut first).expect_err("data did not stall");
                assert!(matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ));
                command(&mut control, "ABOR", "426")?;
                response(&mut control, "226")?;
                assert!(data.read_exact(&mut first).is_err());
                command(&mut control, "NOOP", "200")?;
            }
        }
        _ => panic!("unknown check {case}"),
    }
    command(&mut control, "QUIT", "221")?;
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [root, port, case] = args.as_slice() else {
        return Err(io::Error::other("expected workspace, port and check"));
    };
    check(
        Path::new(root),
        port.parse().map_err(io::Error::other)?,
        case,
    )
}
