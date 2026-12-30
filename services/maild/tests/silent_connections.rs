// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{net::SocketAddr, time::Duration};

use anyhow::Result;
use maild::{
    config::{Config, ListenSpec},
    runtime::{BuiltMaild, RuntimeOpts, build_runtime},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpStream,
    time::timeout,
};

async fn start() -> Result<(tempfile::TempDir, BuiltMaild)> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir()?;
    let path = |name| dir.path().join(name).display().to_string();
    let cert = rcgen::generate_simple_self_signed(vec!["mail.example.com".into()])?;
    std::fs::write(path("cert.pem"), cert.cert.pem())?;
    std::fs::write(path("key.pem"), cert.key_pair.serialize_pem())?;
    let listen = || Some(ListenSpec::Single("127.0.0.1:0".into()));
    let cfg = Config {
        hostname: "mail.example.com".into(),
        database_path: path("mail.db"),
        blob_dir: path("blobs"),
        mds_dir: path("mds"),
        spam_db_dir: Some(path("spam")),
        rule_stats_dir: Some(path("stats")),
        smtp_inbound: listen(),
        smtp_smtps: listen(),
        imap_imaps: listen(),
        tls_cert: Some(path("cert.pem")),
        tls_key: Some(path("key.pem")),
        ..Config::default()
    };
    let built = build_runtime(
        &cfg,
        RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..RuntimeOpts::default()
        },
    )
    .await?;
    Ok((dir, built))
}

async fn connect(addr: SocketAddr) -> Result<BufReader<TcpStream>> {
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    Ok(BufReader::new(stream))
}

async fn expect_silence(io: &mut BufReader<TcpStream>, secs: u64) {
    assert!(
        timeout(Duration::from_secs(secs), io.fill_buf())
            .await
            .is_err(),
        "received bytes or EOF before the deadline"
    );
}

async fn expect_tls_close(io: &mut BufReader<TcpStream>) -> Result<()> {
    expect_silence(io, 29).await;
    assert!(
        timeout(Duration::from_millis(1010), io.fill_buf())
            .await??
            .is_empty()
    );
    Ok(())
}

mod smtp {
    use super::*;
    use maild::mailstore::{ListOpts, MailStore};
    use tokio::io::AsyncWriteExt;

    async fn read_line(io: &mut BufReader<TcpStream>, limit: Duration) -> Result<String> {
        let mut line = String::new();
        timeout(limit, io.read_line(&mut line)).await??;
        Ok(line)
    }

    async fn greet(addr: SocketAddr) -> Result<BufReader<TcpStream>> {
        let mut io = connect(addr).await?;
        assert_eq!(
            read_line(&mut io, Duration::from_secs(5)).await?,
            "220 mail.example.com ESMTP maild\r\n"
        );
        Ok(io)
    }

    async fn command(io: &mut BufReader<TcpStream>, wire: &str, reply: &str) -> Result<()> {
        io.get_mut().write_all(wire.as_bytes()).await?;
        assert!(
            read_line(io, Duration::from_secs(5))
                .await?
                .starts_with(reply)
        );
        Ok(())
    }

    async fn expect_timeout(io: &mut BufReader<TcpStream>) -> Result<()> {
        assert_eq!(
            read_line(io, Duration::from_millis(1010)).await?,
            "421 4.4.2 mail.example.com Timeout, closing connection\r\n"
        );
        assert!(timeout(Duration::from_secs(1), io.fill_buf()).await??.is_empty());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn silent_client_gets_five_minutes_after_greeting() -> Result<()> {
        let (_dir, built) = start().await?;
        let addr = built.smtp_handle.inbound_addrs[0];
        let mut io = greet(addr).await?;
        expect_silence(&mut io, 299).await;
        expect_timeout(&mut io).await?;

        let mut io = greet(addr).await?;
        expect_silence(&mut io, 299).await;
        command(&mut io, "NOOP\r\n", "250 2.0.0 OK").await?;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_data_is_discarded() -> Result<()> {
        let (_dir, built) = start().await?;
        let db = &built.app_state.db;
        db.conn.lock().unwrap().execute(
            "INSERT INTO accounts(id,email,password) VALUES(100,'to@example.com','unused')",
            [],
        )?;
        let mailstore = &built.app_state.mailstore;
        let inbox = mailstore.create_mailbox(
            100,
            "Inbox",
            None,
            mds::ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: true,
                extra: serde_json::json!({}),
            },
        )?;
        let mut io = greet(built.smtp_handle.inbound_addrs[0]).await?;
        command(&mut io, "HELO example.net\r\n", "250 ").await?;
        command(&mut io, "MAIL FROM:<from@example.net>\r\n", "250 ").await?;
        command(&mut io, "RCPT TO:<to@example.com>\r\n", "250 ").await?;
        command(&mut io, "DATA\r\n", "354 ").await?;
        io.get_mut()
            .write_all(b"Subject: Incomplete\r\n\r\npartial body")
            .await?;
        expect_silence(&mut io, 299).await;
        expect_timeout(&mut io).await?;
        assert!(maild::smtp::queue::list(&db.conn, 10).await?.is_empty());
        assert!(
            mailstore
                .list_emails_in_mailbox(100, inbox, ListOpts::default())?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn drip_fed_command_has_one_deadline_for_the_whole_line() -> Result<()> {
        let (_dir, built) = start().await?;
        let mut io = greet(built.smtp_handle.inbound_addrs[0]).await?;
        for byte in b"NOOP" {
            expect_silence(&mut io, 60).await;
            io.get_mut().write_all(&[*byte]).await?;
        }
        expect_silence(&mut io, 59).await;
        expect_timeout(&mut io).await
    }

    #[tokio::test(start_paused = true)]
    async fn smtps_closes_when_client_sends_no_handshake() -> Result<()> {
        let (_dir, built) = start().await?;
        expect_tls_close(&mut connect(built.smtp_handle.smtps_addrs[0]).await?).await
    }

    #[tokio::test(start_paused = true)]
    async fn starttls_closes_when_client_sends_no_handshake() -> Result<()> {
        let (_dir, built) = start().await?;
        let mut io = greet(built.smtp_handle.inbound_addrs[0]).await?;
        command(&mut io, "STARTTLS\r\n", "220 2.0.0 Ready to start TLS").await?;
        expect_tls_close(&mut io).await
    }
}

mod imap {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn imaps_closes_when_client_sends_no_handshake() -> Result<()> {
        let (_dir, built) = start().await?;
        expect_tls_close(&mut connect(built.imap_handle.imaps_addrs[0]).await?).await
    }
}
