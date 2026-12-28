// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;

// Recorded from OpenSSH sftp-server with a disposable directory containing
// only a three-byte file. There is no SSH transport in this capture.
const RECORDING: &[&[u8]] = &[
    b"\x00\x00\x01\x3e\x02\x00\x00\x00\x03\x00\x00\x00\x18\x70\x6f\x73\x69\x78\x2d\x72\x65\x6e\x61\x6d\x65\
        \x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\x00\x00\x01\x31\x00\x00\x00\x13\x73\x74\x61\x74\
        \x76\x66\x73\x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\x00\x00\x01\x32\x00\x00\x00\x14\x66\
        \x73\x74\x61\x74\x76\x66\x73\x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\x00\x00\x01\x32\x00\
        \x00\x00\x14\x68\x61\x72\x64\x6c\x69\x6e\x6b\x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\x00\
        \x00\x01\x31\x00\x00\x00\x11\x66\x73\x79\x6e\x63\x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\
        \x00\x00\x01\x31\x00\x00\x00\x14\x6c\x73\x65\x74\x73\x74\x61\x74\x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\
        \x63\x6f\x6d\x00\x00\x00\x01\x31\x00\x00\x00\x12\x6c\x69\x6d\x69\x74\x73\x40\x6f\x70\x65\x6e\x73\x73\
        \x68\x2e\x63\x6f\x6d\x00\x00\x00\x01\x31\x00\x00\x00\x17\x65\x78\x70\x61\x6e\x64\x2d\x70\x61\x74\x68\
        \x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\x00\x00\x01\x31\x00\x00\x00\x09\x63\x6f\x70\x79\
        \x2d\x64\x61\x74\x61\x00\x00\x00\x01\x31\x00\x00\x00\x0e\x68\x6f\x6d\x65\x2d\x64\x69\x72\x65\x63\x74\
        \x6f\x72\x79\x00\x00\x00\x01\x31\x00\x00\x00\x1e\x75\x73\x65\x72\x73\x2d\x67\x72\x6f\x75\x70\x73\x2d\
        \x62\x79\x2d\x69\x64\x40\x6f\x70\x65\x6e\x73\x73\x68\x2e\x63\x6f\x6d\x00\x00\x00\x01\x31",
    b"\x00\x00\x00\x25\xc9\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x03\xfc\x00\
        \x00\x00\x00\x00\x00\x03\xfc\x00\x00\x00\x00\x00\x00\x00\x03\xfb",
    b"\x00\x00\x00\x1d\x65\x00\x00\x00\x01\x00\x00\x00\x02\x00\x00\x00\x0c\x4e\x6f\x20\x73\x75\x63\x68\x20\
        \x66\x69\x6c\x65\x00\x00\x00\x00",
    b"\x00\x00\x00\x0d\x66\x00\x00\x00\x02\x00\x00\x00\x04\x00\x00\x00\x00",
    b"\x00\x00\x00\x0c\x67\x00\x00\x00\x03\x00\x00\x00\x03\x61\x62\x63",
    b"\x00\x00\x00\x1c\x65\x00\x00\x00\x04\x00\x00\x00\x01\x00\x00\x00\x0b\x45\x6e\x64\x20\x6f\x66\x20\x66\
        \x69\x6c\x65\x00\x00\x00\x00",
    b"\x00\x00\x00\x18\x65\x00\x00\x00\x05\x00\x00\x00\x00\x00\x00\x00\x07\x53\x75\x63\x63\x65\x73\x73\x00\
        \x00\x00\x00",
];

fn body(packet: &[u8]) -> &[u8] {
    let (body, tail) = frame(packet, MAX_PACKET).unwrap().unwrap();
    assert!(tail.is_empty());
    body
}

fn recorded(index: usize) -> &'static [u8] {
    body(RECORDING[index])
}

fn status(id: u32, code: u32) -> Vec<u8> {
    let mut body = vec![101];
    body.extend_from_slice(&id.to_be_bytes());
    body.extend_from_slice(&code.to_be_bytes());
    body.extend_from_slice(&[0; 8]); // Empty status text and language.
    body
}

#[test]
fn reads_recorded_version_limits_short_read_and_eof() {
    assert_eq!(INIT, [0, 0, 0, 5, 1, 0, 0, 0, 3]);
    let extensions = version(recorded(0)).unwrap();
    assert!(extensions.limits);
    assert!(extensions.posix_rename);

    let mut requests = Requests::new();
    let limit = requests.prepare(Request::Limits, (), MAX_PACKET).unwrap();
    assert_eq!(body(&limit), b"\xc8\0\0\0\0\0\0\0\x12limits@openssh.com");
    let (_, Reply::Limits(limits)) = requests.receive(recorded(1)).unwrap() else {
        panic!("expected limits");
    };
    assert_eq!(limits.handles, 1019);
    assert_eq!(limits.packet_limit(), MAX_PACKET);
    assert_eq!(limits.read_size(), 32 * 1024);

    let cap = limits.packet_limit();
    requests
        .prepare(Request::Lstat(b"missing"), (), cap)
        .unwrap();
    assert_eq!(
        requests.receive(recorded(2)),
        Ok(((), Reply::Status(Status::NoSuchFile)))
    );
    requests
        .prepare(Request::OpenRead(b"payload"), (), cap)
        .unwrap();
    let (_, Reply::Handle(handle)) = requests.receive(recorded(3)).unwrap() else {
        panic!("expected a handle");
    };
    assert_eq!(handle, [0; 4]);
    assert_eq!(limits.write_size(handle), 32 * 1024);

    requests
        .prepare(Request::Read(handle, 0, 4), (), cap)
        .unwrap();
    assert_eq!(requests.receive(recorded(4)), Ok(((), Reply::Data(b"abc"))));
    requests
        .prepare(Request::Read(handle, 3, 1), (), cap)
        .unwrap();
    assert_eq!(
        requests.receive(recorded(5)),
        Ok(((), Reply::Status(Status::Eof)))
    );
    requests.prepare(Request::Close(handle), (), cap).unwrap();
    assert_eq!(
        requests.receive(recorded(6)),
        Ok(((), Reply::Status(Status::Ok)))
    );
    assert!(requests.pending.is_empty());
}

#[test]
fn finds_frame_boundaries_and_rejects_bad_lengths() {
    for packet in RECORDING {
        for end in 0..packet.len() {
            assert_eq!(frame(&packet[..end], MAX_PACKET), Ok(None));
        }
        assert_eq!(
            frame(packet, packet.len() - 1),
            Err(ProviderError::Protocol)
        );
    }
    let joined = RECORDING.concat();
    let (first, tail) = frame(&joined, MAX_PACKET).unwrap().unwrap();
    assert_eq!(first, recorded(0));
    assert_eq!(tail, &joined[RECORDING[0].len()..]);
    for length in [0, MAX_PACKET as u32 - 3, u32::MAX] {
        assert_eq!(
            frame(&length.to_be_bytes(), usize::MAX),
            Err(ProviderError::Protocol)
        );
    }
    let end = RECORDING[0].len() - 1;
    assert_eq!(
        version(&RECORDING[0][LENGTH_BYTES..end]),
        Err(ProviderError::Protocol)
    );
    assert_eq!(version(b"\x02\0\0\0\x04"), Err(ProviderError::Protocol));
    assert_eq!(
        version(b"\x02\0\0\0\x03\0\0\0\x12limits@openssh.com\0\0\0\x012"),
        Ok(Extensions {
            limits: false,
            posix_rename: false
        })
    );
    let mut repeated = recorded(0).to_vec();
    repeated.extend_from_slice(b"\0\0\0\x12limits@openssh.com\0\0\0\x011");
    assert_eq!(version(&repeated), Err(ProviderError::Protocol));
}

#[test]
fn distinguishes_size_and_preserves_byte_names() {
    let mut requests = Requests::new();
    requests
        .prepare(Request::ReadDir(b"\0"), (), MAX_PACKET)
        .unwrap();
    // Two names, both with empty longnames. Only the second has a size field.
    let packet = b"\x68\0\0\0\0\0\0\0\x02\0\0\0\x01\xff\0\0\0\0\0\0\0\0\
        \0\0\0\x02x\xff\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0";
    for end in 0..packet.len() {
        assert_eq!(
            requests.receive(&packet[..end]),
            Err(ProviderError::Protocol)
        );
    }
    let (_, Reply::Names(names)) = requests.receive(packet).unwrap() else {
        panic!("expected names");
    };
    let entries = names.entries().collect::<Result<Vec<_>>>().unwrap();
    assert_eq!(entries[0], (b"\xff".as_slice(), Attrs::default()));
    assert_eq!(
        entries[1],
        (
            b"x\xff".as_slice(),
            Attrs {
                size: Some(0),
                ..Attrs::default()
            }
        )
    );
    requests
        .prepare(Request::Lstat(b"/\xff"), (), MAX_PACKET)
        .unwrap();
    assert_eq!(
        requests.receive(b"\x69\0\0\0\x01\0\0\0\x10"),
        Err(ProviderError::Protocol)
    );
    let attrs = b"\x69\0\0\0\x01\x80\0\0\x0f\0\0\0\0\0\0\0\x01\
        \0\0\0\x02\0\0\0\x03\0\0\x81\xa4\0\0\0\x04\0\0\0\x05\0\0\0\x01\
        \0\0\0\x01a\0\0\0\x01b";
    assert_eq!(
        requests.receive(attrs),
        Ok((
            (),
            Reply::Attrs(Attrs {
                size: Some(1),
                owner: Some((2, 3)),
                mode: Some(0x81a4),
                mtime: Some(5),
            })
        ))
    );
}

#[test]
fn routes_replies_without_reusing_ids_and_bounds_outstanding_requests() {
    let mut requests = Requests::new();
    for offset in 0..MAX_REQUESTS {
        requests
            .prepare(
                Request::Write(b"h", offset as u64, b"x"),
                offset,
                MAX_PACKET,
            )
            .unwrap();
    }
    assert_eq!(
        requests.prepare(Request::Close(b"h"), 0, MAX_PACKET),
        Err(ProviderError::Conflict)
    );
    assert_eq!(
        requests.receive(&status(MAX_REQUESTS as u32, 0)),
        Err(ProviderError::Protocol)
    );
    for offset in (0..MAX_REQUESTS).rev() {
        let body = status(offset as u32, 0);
        assert_eq!(
            requests.receive(&body),
            Ok((offset, Reply::Status(Status::Ok)))
        );
        assert_eq!(requests.receive(&body), Err(ProviderError::Protocol));
    }
    requests
        .prepare(Request::Close(b"h"), 900, MAX_PACKET)
        .unwrap();
    assert_eq!(
        requests.receive(&status(0, 0)),
        Err(ProviderError::Protocol)
    );
    let mut trailing = status(MAX_REQUESTS as u32, 0);
    trailing.push(0);
    assert_eq!(requests.receive(&trailing), Err(ProviderError::Protocol));
    assert_eq!(
        requests.receive(&status(MAX_REQUESTS as u32, 0)),
        Ok((900, Reply::Status(Status::Ok)))
    );

    requests.next = Some(u32::MAX);
    requests
        .prepare(Request::Close(b"h"), 901, MAX_PACKET)
        .unwrap();
    assert_eq!(
        requests.prepare(Request::Close(b"h"), 902, MAX_PACKET),
        Err(ProviderError::Disconnected)
    );
    assert_eq!(
        requests.receive(&status(u32::MAX, 0)),
        Ok((901, Reply::Status(Status::Ok)))
    );
}

#[test]
fn decodes_every_status_and_requires_the_expected_reply() {
    let expected = [
        Status::Ok,
        Status::Eof,
        Status::NoSuchFile,
        Status::PermissionDenied,
        Status::Failure,
        Status::BadMessage,
        Status::NoConnection,
        Status::ConnectionLost,
        Status::Unsupported,
        Status::Other(9),
    ];
    let mut requests = Requests::new();
    for (id, value) in expected.into_iter().enumerate() {
        let request = if value == Status::Eof {
            Request::Read(b"h", 0, 1)
        } else {
            Request::Close(b"h")
        };
        requests.prepare(request, (), MAX_PACKET).unwrap();
        assert_eq!(
            requests.receive(&status(id as u32, id as u32)),
            Ok(((), Reply::Status(value)))
        );
    }
    requests
        .prepare(Request::Read(b"h", 0, 1), (), MAX_PACKET)
        .unwrap();
    for bad in [
        status(10, 0).as_slice(),
        b"\x66\0\0\0\x0a\0\0\0\x01h",
        b"\x67\0\0\0\x0a\0\0\0\0",
        b"\x67\0\0\0\x0a\0\0\0\x02ab",
    ] {
        assert_eq!(requests.receive(bad), Err(ProviderError::Protocol));
    }
    assert_eq!(
        requests.receive(b"\x67\0\0\0\x0a\0\0\0\x01a"),
        Ok(((), Reply::Data(b"a")))
    );
}

#[test]
fn encodes_mutations_and_enforces_negotiated_packet_budget() {
    let requests = [
        (
            Request::OpenTemporary(b"/\xff"),
            b"\x03\0\0\0\x09\0\0\0\x02/\xff\0\0\0\x2a\0\0\0\0".as_slice(),
        ),
        (Request::OpenDir(b"/"), b"\x0b\0\0\0\x09\0\0\0\x01/"),
        (Request::Remove(b"/\xff"), b"\x0d\0\0\0\x09\0\0\0\x02/\xff"),
        (Request::Mkdir(b"/a"), b"\x0e\0\0\0\x09\0\0\0\x02/a\0\0\0\0"),
        (Request::Rmdir(b"/a"), b"\x0f\0\0\0\x09\0\0\0\x02/a"),
        (
            Request::Rename(b"/a", b"/b"),
            b"\x12\0\0\0\x09\0\0\0\x02/a\0\0\0\x02/b",
        ),
        (
            Request::PosixRename(b"/a", b"/b"),
            b"\xc8\0\0\0\x09\0\0\0\x18posix-rename@openssh.com\0\0\0\x02/a\0\0\0\x02/b",
        ),
    ];
    for (request, expected) in requests {
        let size = expected.len() + LENGTH_BYTES;
        let (packet, _) = request.encode(9, size).unwrap();
        assert_eq!(body(&packet), expected);
        assert_eq!(request.encode(9, size - 1), Err(ProviderError::Protocol));
    }
    let limits = Limits {
        packet: 64,
        read: 40,
        write: 48,
        handles: 1,
    };
    assert_eq!(limits.packet_limit(), 64);
    assert_eq!(limits.read_size(), 40);
    assert_eq!(limits.write_size(b"h"), 38);
    assert_eq!(
        Request::Write(b"h", 0, &[0; 38])
            .encode(9, 64)
            .unwrap()
            .0
            .len(),
        64
    );
    assert_eq!(
        Request::Write(b"h", 0, &[0; 39]).encode(9, 64),
        Err(ProviderError::Protocol)
    );
    let limits = Limits {
        packet: 32,
        read: 0,
        write: 4,
        handles: 0,
    };
    assert_eq!(limits.read_size(), 19);
    assert_eq!(limits.write_size(b"h"), 4);
    assert_eq!(limits.write_size(&[0; MAX_HANDLE]), 0);
    let oversize = vec![0; MAX_PACKET];
    assert_eq!(
        Request::Write(b"h", 0, &oversize).encode(9, usize::MAX),
        Err(ProviderError::Protocol)
    );
}

#[test]
fn seeded_random_frames_do_not_panic_or_accumulate_state() {
    let mut seed = 0x282d_b405_2f3b_2c51_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut scratch = [0u8; 1033];
    let mut requests = Requests::new();
    for index in 0..20_000 {
        let end = next() as usize % scratch.len();
        for byte in &mut scratch[..end] {
            *byte = next() as u8;
        }
        let _ = frame(&scratch[..end], MAX_PACKET);
        let _ = requests.receive(&scratch[..end]);
        let _ = version(&scratch[..end]);

        let (request, kind) = match index % 7 {
            0 => (Request::Close(b"h"), 101),
            1 => (Request::OpenRead(b"/a"), 102),
            2 => (Request::Read(b"h", 0, 32), 103),
            3 => (Request::ReadDir(b"h"), 104),
            4 => (Request::Lstat(b"/a"), 105),
            5 => (Request::Limits, 201),
            _ => {
                scratch[..5].copy_from_slice(b"\x02\0\0\0\x03");
                let _ = version(&scratch[..end.max(5)]);
                continue;
            }
        };
        let packet = requests.prepare(request, (), MAX_PACKET).unwrap();
        let id = &body(&packet)[1..5];
        scratch[0] = kind;
        scratch[1..5].copy_from_slice(id);
        let _ = requests.receive(&scratch[..end.max(5)]);
        assert!(requests.pending.len() <= 1);
        requests.pending.clear();
    }
}
