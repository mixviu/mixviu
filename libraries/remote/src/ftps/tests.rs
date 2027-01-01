// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::codec::{self, MAX_LINE, Reply, ReplyParser};
use crate::{EntryType, ProviderError};

#[test]
fn connect_poll_uses_the_entire_slice() {
    let timeout = super::wire::poll_timeout(std::time::Duration::new(2, 25_000_000));
    assert_eq!(timeout.tv_sec, 2);
    assert_eq!(timeout.tv_nsec, 25_000_000);
}

#[test]
fn both_listing_formats_enforce_the_same_byte_limit() {
    use rustls::RootCertStore;
    use std::{
        io::Write,
        net::{Ipv4Addr, TcpListener, TcpStream},
        sync::Arc,
        time::{Duration, Instant},
    };

    use super::{
        Control, Directory, LIST_LIMIT,
        certificate::Tls,
        wire::{Lines, Wire},
    };

    for (machine, row) in [
        (true, b"type=file;size=1; f\r\n".as_slice()),
        (false, b"-rw-r--r-- 1 fixture fixture 1 Dec 29 2026 f\r\n"),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let mut control = Control {
            input: Lines::new(Wire::new(client.try_clone().unwrap())),
            tls: Tls::new(
                "example.org",
                None,
                Arc::new(RootCertStore::empty()),
                false,
                &rustls::version::TLS12,
            )
            .unwrap(),
            healthy: false,
        };
        let mut dir = Directory::new(Wire::new(client), machine);
        dir.bytes = LIST_LIMIT - row.len();
        server.write_all(row).unwrap();
        server.write_all(row).unwrap();
        let step = crate::Step {
            deadline: Instant::now() + Duration::from_secs(1),
            cancelled: &|| false,
        };
        assert!(dir.next(&mut control, &step).unwrap().is_some());
        assert!(matches!(
            dir.next(&mut control, &step),
            Err(ProviderError::Unsupported)
        ));
    }
}

#[test]
fn stalled_resolver_cannot_hold_the_connect_step() {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let (_still_resolving, receiver) = mpsc::channel();
    let start = Instant::now();
    let cancelled = || start.elapsed() >= Duration::from_millis(65);
    let step = crate::Step {
        deadline: start + Duration::from_secs(5),
        cancelled: &cancelled,
    };
    assert_eq!(
        super::wire::wait_for_resolver(&receiver, &step),
        Err(ProviderError::Cancelled)
    );
    assert!(start.elapsed() < Duration::from_secs(1));
}

fn reply(lines: &[&[u8]]) -> Reply {
    let mut parser = ReplyParser::default();
    let mut result = None;
    for line in lines {
        assert!(result.is_none());
        result = parser.line(line.to_vec()).unwrap();
    }
    result.unwrap()
}

#[test]
fn recorded_fixture_replies_keep_exact_status_and_bytes() {
    let features = reply(&[
        b"211-Features\r\n",
        b" AUTH TLS\r\n",
        b" MLST type*;size*;modify*;\r\n",
        b"250 This is still part of the feature text\r\n",
        b"211 End\r\n",
    ]);
    assert_eq!(features.code, 211);
    assert_eq!(features.lines.len(), 5);
    let entry = reply(&[
        b"250-Listing\r\n",
        b" type=file;size=5;modify=20261229000102.123; /a\xff \r\n",
        b"250 End\r\n",
    ]);
    let (name, meta) = codec::mlst(&entry).unwrap();
    assert_eq!(name, b"/a\xff ");
    assert_eq!(meta.kind, Some(EntryType::File));
    assert_eq!(meta.size, Some(5));
    assert_eq!(meta.mtime_utc.unwrap().as_str(), "2026-12-29T00:01:02Z");
    let epsv = reply(&[b"229 Entering Extended Passive Mode (|||49160|)\r\n"]);
    assert_eq!(codec::epsv(epsv.text().unwrap()), Ok(49160));
    assert_eq!(
        codec::pasv(b"Entering Passive Mode (203,0,113,1,192,8)"),
        Ok(49160)
    );
    assert_eq!(
        codec::epsv(b"Entering Extended Passive Mode ()))31))"),
        Ok(31)
    );
    assert_eq!(codec::epsv(b"(|||0|)"), Err(ProviderError::Protocol));
    assert_eq!(
        codec::pasv(b"(127,0,0,1,999,0)"),
        Err(ProviderError::Protocol)
    );
    assert_eq!(
        codec::size(b"18446744073709551616"),
        Err(ProviderError::Protocol)
    );
    assert_eq!(codec::mdtm(b"20260229000100"), Err(ProviderError::Protocol));
    assert_eq!(reply(&[b"226 Transfer complete\r\n"]).code, 226);
    assert_eq!(reply(&[b"250 File action okay\r\n"]).code, 250);
}

#[test]
fn rejects_malformed_truncated_and_unbounded_replies() {
    for invalid in [
        b"226 reply".as_slice(),
        b"226".as_slice(),
        b"22x Error\r\n",
        b"220?Banana\r\n",
        b"220 text\n",
        b"220 embedded\rreturn\r\n",
    ] {
        assert!(matches!(
            ReplyParser::default().line(invalid.to_vec()),
            Err(ProviderError::Protocol)
        ));
    }
    let mut overlong = vec![b'x'; MAX_LINE];
    overlong.extend_from_slice(b"\r\n");
    assert!(matches!(
        ReplyParser::default().line(overlong),
        Err(ProviderError::Protocol)
    ));
    let mut parser = ReplyParser::default();
    assert!(parser.line(b"220-Lines\r\n".to_vec()).unwrap().is_none());
    assert!(parser.line(b"220-End?\r\n".to_vec()).unwrap().is_none());
    let mut legal = vec![b'x'; MAX_LINE - 2];
    legal.extend_from_slice(b"\r\n");
    for _ in 0..3 {
        assert!(parser.line(legal.clone()).unwrap().is_none());
    }
    assert!(matches!(parser.line(legal), Err(ProviderError::Protocol)));
}

#[test]
fn rejects_command_delimiters_and_preserves_filename_bytes() {
    for arg in [b"/a\rb".as_slice(), b"/a\nb", b"/a\0b"] {
        assert!(matches!(
            codec::command(b"DELE", Some(arg)),
            Err(ProviderError::PathUnrepresentable)
        ));
    }
    let line = codec::command(b"MLST", Some(b"/-a* [b]\xff ")).unwrap();
    assert!(line.as_slice() == b"MLST /-a* [b]\xff\xff \r\n");
    let ml = codec::mlsd(b"type=file;size=12;  -a* [b]\xff ")
        .unwrap()
        .unwrap();
    assert_eq!(ml.name.as_bytes(), b" -a* [b]\xff ");
    let ls = codec::list(b"-rw-r--r-- 1 fixture fixture 12 Dec 29 2026 -a* [b]\xff ")
        .unwrap()
        .unwrap();
    assert_eq!(ls.name.as_bytes(), b"-a* [b]\xff ");
    assert_eq!(ls.meta, ml.meta);
    let link = codec::list(b"lrwxrwxrwx 1 fixture fixture 4 Jan 1 2026 link -> file")
        .unwrap()
        .unwrap();
    assert_eq!(link.meta.kind, Some(EntryType::Symlink));
    assert!(codec::list(b"lrwxrwxrwx 1 fixture fixture 4 Jan 1 2026 a -> b -> c").is_err());
}

#[test]
fn list_rejects_ambiguous_name_separator() {
    for row in [
        b"-rw-r--r-- 1 fixture fixture 12 Dec 29 2026  target".as_slice(),
        b"-rw-r--r-- 1 fixture fixture 12 Dec 29 2026 \ttarget",
        b"-rw-r--r-- 1 fixture fixture 12 Dec 29 2026 \x0btarget",
    ] {
        assert!(matches!(codec::list(row), Err(ProviderError::Protocol)));
    }
}

#[test]
fn seeded_arbitrary_input_is_bounded_and_does_not_panic() {
    let mut state = 0xa95a_1117_u32;
    let mut byte = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    };
    for _ in 0..20_000 {
        let data: Vec<u8> = (0..usize::from(byte())).map(|_| byte()).collect();
        let _ = ReplyParser::default().line(data.clone());
        let _ = codec::command(b"MLST", Some(&data));
        let _ = codec::epsv(&data);
        let _ = codec::pasv(&data);
        let _ = codec::mlsd(&data);
        let _ = codec::list(&data);
        let _ = codec::size(&data);
        let _ = codec::mdtm(&data);
    }
}
