// SPDX-License-Identifier: MIT OR Apache-2.0
mod verify;
// Disposable russh + russh-sftp specimen. Fixture keys only; strict verification.
use russh::{
    client,
    keys::{
        PrivateKeyWithHashAlg, PublicKeyOrCertificate, check_known_hosts_path, load_secret_key,
    },
};
use russh_sftp::client::SftpSession;
use std::{sync::Arc, time::Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
struct Verify {
    port: u16,
    known: String,
}
impl client::Handler for Verify {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> anyhow::Result<bool> {
        anyhow::ensure!(
            key.certificate().is_none(),
            "certificate authority validation not implemented in lab"
        );
        Ok(check_known_hosts_path(
            "127.0.0.1",
            self.port,
            &key.public_key(),
            &self.known,
        )?)
    }
}
async fn transfer(
    s: &SftpSession,
    remote: &str,
    local: &str,
    upload: bool,
    progress: &mut dyn FnMut(u64) -> bool,
) -> anyhow::Result<u64> {
    let mut done = 0;
    let mut buf = vec![0; 256 * 1024];
    if upload {
        let mut input = tokio::fs::File::open(local).await?;
        let mut output = s.create(remote).await?;
        loop {
            let n = input.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n]).await?;
            done += n as u64;
            anyhow::ensure!(progress(done), "cancelled");
        }
        output.shutdown().await?;
    } else {
        let mut input = s.open(remote).await?;
        let mut output = tokio::fs::File::create(local).await?;
        loop {
            let n = input.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n]).await?;
            done += n as u64;
            anyhow::ensure!(progress(done), "cancelled");
        }
        output.flush().await?;
    }
    Ok(done)
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<_> = std::env::args().collect();
    let port = a[1].parse()?;
    let t = Instant::now();
    let mut session = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        Verify {
            port,
            known: a[2].clone(),
        },
    )
    .await?;
    let key = load_secret_key(&a[3], None)?;
    anyhow::ensure!(
        session
            .authenticate_publickey(&a[4], PrivateKeyWithHashAlg::new(Arc::new(key), None))
            .await?
            .success(),
        "auth refused"
    );
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let s = SftpSession::new(channel.into_stream()).await?;
    println!("connect_ms={}", t.elapsed().as_secs_f64() * 1000.);
    let root = &a[5];
    let t = Instant::now();
    let entries = s.read_dir(format!("{root}/entries")).await?;
    let n = entries
        .map(|e| {
            let _ = (e.file_name(), e.metadata(), e.file_type());
            1
        })
        .sum::<usize>();
    assert_eq!(n, 10000);
    println!("list_ms={}", t.elapsed().as_secs_f64() * 1000.);
    s.create_dir(format!("{root}/scratch")).await?;
    s.rename(format!("{root}/scratch"), format!("{root}/renamed"))
        .await?;
    s.remove_dir(format!("{root}/renamed")).await?;
    assert_eq!(
        s.metadata(format!("{root}/payload")).await?.len(),
        1_000_000_000
    );
    for upload in [false, true] {
        let t = Instant::now();
        let n = transfer(
            &s,
            &format!("{root}/{}", if upload { "upload-b" } else { "payload" }),
            &a[6],
            upload,
            &mut |_| true,
        )
        .await?;
        println!(
            "{}_bytes={n} seconds={}",
            if upload { "up" } else { "down" },
            t.elapsed().as_secs_f64()
        );
    }
    verify::same(format!("{root}/payload"), &a[6])?;
    verify::same(format!("{root}/payload"), format!("{root}/upload-b"))?;
    s.remove_file(format!("{root}/upload-b")).await?;
    assert!(
        transfer(&s, &format!("{root}/payload"), &a[6], false, &mut |_| false)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    s.close().await?;
    Ok(())
}
