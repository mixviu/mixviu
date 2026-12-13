// SPDX-License-Identifier: MIT OR Apache-2.0
//! Minimal job-only FTP oracle (not a production server). Localhost only.
//! libunftp's inspected API lacks implicit TLS; this exercises both TLS modes.
use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
enum Wire {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ServerConnection, TcpStream>>),
}
impl Read for Wire {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(b),
            Self::Tls(s) => s.read(b),
        }
    }
}
impl Write for Wire {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(b),
            Self::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}
fn tls(s: TcpStream, c: Arc<rustls::ServerConfig>) -> R<Wire> {
    Ok(Wire::Tls(Box::new(rustls::StreamOwned::new(
        rustls::ServerConnection::new(c)?,
        s,
    ))))
}
fn reply(w: &mut Wire, s: &str) -> R<()> {
    w.write_all(format!("{s}\r\n").as_bytes())?;
    w.flush()?;
    Ok(())
}
fn line(w: &mut Wire) -> R<String> {
    let mut b = vec![];
    loop {
        let mut c = [0];
        if w.read(&mut c)? == 0 {
            return Err("EOF".into());
        }
        b.push(c[0]);
        if c[0] == 10 {
            break;
        }
        if b.len() > 8192 {
            return Err("command too long".into());
        }
    }
    Ok(String::from_utf8(b)?.trim_end().into())
}
fn path(root: &Path, s: &str) -> R<PathBuf> {
    if s.split('/').any(|p| p == "..") {
        return Err("parent path".into());
    }
    Ok(root.join(s.trim_start_matches('/')))
}
fn serve(socket: TcpStream, root: PathBuf, c: Arc<rustls::ServerConfig>, implicit: bool) -> R<()> {
    socket.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let mut w = if implicit {
        tls(socket, c.clone())?
    } else {
        Wire::Plain(socket)
    };
    reply(&mut w, "220 lab fixture")?;
    let mut directory = PathBuf::new();
    let mut passive = None;
    let mut protected = false;
    let mut from = PathBuf::new();
    loop {
        let l = line(&mut w)?;
        let (cmd, arg) = l.split_once(' ').unwrap_or((&l, ""));
        match cmd.to_uppercase().as_str() {
            "AUTH" => {
                reply(&mut w, "234 TLS")?;
                w = match w {
                    Wire::Plain(s) => tls(s, c.clone())?,
                    _ => return Err("already TLS".into()),
                };
            }
            "USER" => reply(&mut w, "331 password")?,
            "PASS" => reply(&mut w, "230 anonymous fixture")?,
            "PBSZ" | "TYPE" | "OPTS" | "NOOP" => reply(&mut w, "200 OK")?,
            "PROT" => {
                protected = arg == "P";
                reply(&mut w, "200 OK")?
            }
            "CWD" => {
                let p = path(&root, arg)?;
                if p.is_dir() {
                    directory = PathBuf::from(arg.trim_start_matches('/'));
                    reply(&mut w, "250 directory")?;
                } else {
                    reply(&mut w, "550 no directory")?;
                }
            }
            "SYST" => reply(&mut w, "215 UNIX Type: L8")?,
            "PWD" => reply(&mut w, "257 \"/\"")?,
            "FEAT" => reply(
                &mut w,
                "211-Features\r\n AUTH TLS\r\n PBSZ\r\n PROT\r\n EPSV\r\n SIZE\r\n MDTM\r\n211 End",
            )?,
            "EPSV" | "PASV" => {
                let p = TcpListener::bind("127.0.0.1:0")?;
                let port = p.local_addr()?.port();
                reply(
                    &mut w,
                    &if cmd == "EPSV" {
                        format!("229 Entering Extended Passive Mode (|||{port}|)")
                    } else {
                        format!(
                            "227 Entering Passive Mode (127,0,0,1,{},{})",
                            port / 256,
                            port % 256
                        )
                    },
                )?;
                passive = Some(p);
            }
            "LIST" | "NLST" | "RETR" | "STOR" => {
                let listener = passive.take().ok_or("PASV required")?;
                reply(&mut w, "150 data")?;
                let (socket, _) = listener.accept()?;
                socket.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
                let mut d = if protected {
                    tls(socket, c.clone())?
                } else {
                    Wire::Plain(socket)
                };
                let p = path(&root.join(&directory), arg)?;
                let result = (|| -> R<()> {
                    match cmd {
                        "RETR" => {
                            io::copy(&mut File::open(p)?, &mut d)?;
                        }
                        "STOR" => {
                            io::copy(&mut d, &mut File::create(p)?)?;
                        }
                        _ => {
                            for entry in fs::read_dir(p)? {
                                let e = entry?;
                                let m = e.metadata()?;
                                let s = if cmd == "NLST" {
                                    format!("{}\r\n", e.file_name().to_string_lossy())
                                } else {
                                    format!(
                                        "{}rw-r--r-- 1 owner group {} Dec 13 2026 {}\r\n",
                                        if m.is_dir() { 'd' } else { '-' },
                                        m.len(),
                                        e.file_name().to_string_lossy()
                                    )
                                };
                                d.write_all(s.as_bytes())?;
                            }
                        }
                    }
                    d.flush()?;
                    Ok(())
                })();
                if let Wire::Tls(s) = &mut d {
                    s.conn.send_close_notify();
                    let _ = s.flush();
                }
                drop(d);
                reply(
                    &mut w,
                    if result.is_ok() {
                        "226 complete"
                    } else {
                        "426 transfer failed"
                    },
                )?;
            }
            "SIZE" => reply(
                &mut w,
                &format!("213 {}", fs::metadata(path(&root, arg)?)?.len()),
            )?,
            "MDTM" => reply(&mut w, "213 20261213000000")?,
            "MKD" => {
                fs::create_dir(path(&root, arg)?)?;
                reply(&mut w, "257 created")?
            }
            "RMD" => {
                fs::remove_dir(path(&root, arg)?)?;
                reply(&mut w, "250 removed")?
            }
            "DELE" => {
                fs::remove_file(path(&root, arg)?)?;
                reply(&mut w, "250 deleted")?
            }
            "RNFR" => {
                from = path(&root, arg)?;
                reply(&mut w, "350 rename")?
            }
            "RNTO" => {
                fs::rename(&from, path(&root, arg)?)?;
                reply(&mut w, "250 renamed")?
            }
            "ABOR" => reply(&mut w, "226 aborted")?,
            "QUIT" => {
                reply(&mut w, "221 bye")?;
                return Ok(());
            }
            _ => reply(&mut w, "502 unsupported in lab")?,
        }
    }
}
fn main() -> R<()> {
    let a: Vec<_> = std::env::args().collect();
    if a[1] == "prepare" {
        let root = PathBuf::from(&a[2]);
        fs::create_dir(root.join("entries"))?;
        for n in 0..10000 {
            fs::write(
                root.join("entries").join(format!("file-{n:05}")),
                b"entry\n",
            )?;
        }
        let mut f = File::create(root.join("payload"))?;
        let buf: Vec<_> = (0..1048576)
            .map(|n| ((n * 73 + n / 256) % 251) as u8)
            .collect();
        let mut remaining = 1_000_000_000usize;
        while remaining > 0 {
            let n = remaining.min(buf.len());
            f.write_all(&buf[..n])?;
            remaining -= n;
        }
        f.sync_all()?;
        return Ok(());
    }
    let certs = rustls_pemfile::certs(&mut BufReader::new(File::open(&a[3])?))
        .collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(File::open(&a[4])?))?.ok_or("key")?;
    let c = Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)?,
    );
    let listener = TcpListener::bind(&a[2])?;
    for socket in listener.incoming() {
        let socket = socket?;
        let root = PathBuf::from(&a[1]);
        let c = c.clone();
        let implicit = a[5] == "implicit";
        std::thread::spawn(move || {
            if let Err(e) = serve(socket, root, c, implicit) {
                eprintln!("fixture connection: {e}")
            }
        });
    }
    Ok(())
}
