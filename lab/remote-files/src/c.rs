// SPDX-License-Identifier: MIT OR Apache-2.0
mod verify;
// Disposable FTP/explicit FTPS/implicit FTPS client. Never disables verification.
use std::{
    fs::File,
    io::{BufReader, Read, Write},
    sync::Arc,
    time::Instant,
};
use suppaftp::{Mode, RustlsConnector, RustlsFtpStream, types::FileType};
type R<T> = Result<T, Box<dyn std::error::Error>>;
fn transfer(
    s: &mut RustlsFtpStream,
    remote: &str,
    local: &str,
    upload: bool,
    progress: &mut dyn FnMut(u64) -> bool,
) -> R<u64> {
    let mut stream = if upload {
        s.put_with_stream(remote)?
    } else {
        s.retr_as_stream(remote)?
    };
    let mut done = 0;
    let mut buf = vec![0; 256 * 1024];
    let mut file = if upload {
        File::open(local)?
    } else {
        File::create(local)?
    };
    loop {
        let n = if upload {
            let n = file.read(&mut buf)?;
            if n > 0 {
                stream.write_all(&buf[..n])?
            }
            n
        } else {
            let n = stream.read(&mut buf)?;
            file.write_all(&buf[..n])?;
            n
        };
        if n == 0 {
            break;
        }
        done += n as u64;
        if !progress(done) {
            s.abort(stream)?;
            return Err("cancelled".into());
        }
    }
    stream.finish()?;
    Ok(done)
}
fn main() -> R<()> {
    let a: Vec<_> = std::env::args().collect();
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        roots.add(cert)?;
    }
    // A generated fixture CA is explicitly trusted, never a permissive verifier.
    if a[3] != "-" {
        for cert in rustls_pemfile::certs(&mut BufReader::new(File::open(&a[3])?)) {
            roots.add(cert?)?;
        }
    }
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = RustlsConnector::from(Arc::new(config));
    let t = Instant::now();
    #[allow(deprecated)]
    let mut s = match a[1].as_str() {
        "ftp" => RustlsFtpStream::connect(&a[2])?,
        "explicit" => RustlsFtpStream::connect(&a[2])?.into_secure(connector, "localhost")?,
        "implicit" => RustlsFtpStream::connect_secure_implicit(&a[2], connector, "localhost")?,
        _ => return Err("protocol".into()),
    };
    if a[1] == "implicit" {
        s.custom_command("PBSZ 0", &[suppaftp::Status::CommandOk])?;
        s.custom_command("PROT P", &[suppaftp::Status::CommandOk])?;
    }
    s.login("anonymous", "lab@example.invalid")?;
    s.transfer_type(FileType::Binary)?;
    s.set_mode(if a.get(5).map(String::as_str) == Some("pasv") {
        Mode::Passive
    } else {
        Mode::ExtendedPassive
    });
    println!("connect_ms={}", t.elapsed().as_secs_f64() * 1000.);
    let t = Instant::now();
    let rows = s.list(Some("entries"))?;
    assert_eq!(rows.len(), 10000);
    for row in &rows {
        let _ = suppaftp::list::File::try_from(row.as_str())?;
    }
    println!("list_ms={}", t.elapsed().as_secs_f64() * 1000.);
    s.mkdir("scratch")?;
    s.rename("scratch", "renamed")?;
    s.rmdir("renamed")?;
    assert_eq!(s.size("payload")?, 1_000_000_000);
    let _mtime = s.mdtm("payload")?;
    for upload in [false, true] {
        let t = Instant::now();
        let n = transfer(
            &mut s,
            if upload { "upload-c" } else { "payload" },
            &a[4],
            upload,
            &mut |_| true,
        )?;
        println!(
            "{}_bytes={n} seconds={}",
            if upload { "up" } else { "down" },
            t.elapsed().as_secs_f64()
        );
    }
    verify::same(format!("{}/payload", a[6]), &a[4])?;
    verify::same(format!("{}/payload", a[6]), format!("{}/upload-c", a[6]))?;
    s.rm("upload-c")?;
    assert!(
        transfer(&mut s, "payload", &a[4], false, &mut |_| false)
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    s.quit()?;
    Ok(())
}
