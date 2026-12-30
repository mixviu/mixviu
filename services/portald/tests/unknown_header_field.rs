// SPDX-License-Identifier: MIT OR Apache-2.0
//! RUSTSEC-2026-0724: any program on the bus may send portald a message with a header field or a
//! flag that zbus doesn't know. The specification requires both to be ignored; zbus 5.19.0
//! stopped reading from the bus instead. Guards the zbus version that we take.

use zbus::{
    Message,
    message::Flags,
    zvariant::{Endian, serialized::Context, serialized::Data},
};

/// The code of a header field that nothing uses. Not the next free one: `dbus-daemon` 1.16 hangs up
/// on a 10 that holds a variant.
const UNKNOWN: u8 = 200;

/// A message under construction. Offsets count from its first byte, as alignment does.
struct Bytes(Vec<u8>, Endian);

impl Bytes {
    fn align(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    fn u32(&mut self, value: u32) {
        self.align(4);
        self.0.extend(match self.1 {
            Endian::Little => value.to_le_bytes(),
            Endian::Big => value.to_be_bytes(),
        });
    }

    fn string(&mut self, value: &str) {
        self.u32(value.len() as u32);
        self.0.extend(value.as_bytes());
        self.0.push(0);
    }

    fn signature(&mut self, value: &str) {
        self.0.push(value.len() as u8);
        self.0.extend(value.as_bytes());
        self.0.push(0);
    }

    fn field(&mut self, code: u8, signature: &str) {
        self.align(8);
        self.0.push(code);
        self.signature(signature);
    }
}

fn message(endian: Endian, flags: u8, fields: impl FnOnce(&mut Bytes)) -> Vec<u8> {
    let mut m = Bytes(Vec::new(), endian);
    m.0.push(if endian == Endian::Little { b'l' } else { b'B' });
    m.0.extend([1, flags, 1]);
    m.u32(4); // body length
    m.u32(42); // serial
    m.u32(0); // length of the fields, set below
    fields(&mut m);
    let len = (m.0.len() - 16) as u32;
    m.0[12..16].copy_from_slice(&match endian {
        Endian::Little => len.to_le_bytes(),
        Endian::Big => len.to_be_bytes(),
    });
    m.align(8);
    m.u32(7);
    m.0
}

/// A call to `org.example.Test.Ping` with the body `u32` 7. `extra` adds fields between its own.
fn call(endian: Endian, flags: u8, extra: impl Fn(&mut Bytes)) -> Vec<u8> {
    call_with(endian, flags, 2, extra)
}

/// The same call, with the fields of `extra` after the first `place` of its own four.
fn call_with(endian: Endian, flags: u8, place: usize, extra: impl Fn(&mut Bytes)) -> Vec<u8> {
    let own = [
        (1, "o", "/org/example"),
        (3, "s", "Ping"),
        (2, "s", "org.example.Test"),
        (8, "g", "u"),
    ];
    message(endian, flags, |m| {
        for (at, (code, signature, value)) in own.into_iter().enumerate() {
            if at == place {
                extra(m);
            }
            m.field(code, signature);
            match signature {
                "g" => m.signature(value),
                _ => m.string(value),
            }
        }
        if place == own.len() {
            extra(m);
        }
    })
}

fn receive(bytes: Vec<u8>, endian: Endian) -> zbus::Result<Message> {
    let data = Data::new(bytes, Context::new_dbus(endian, 0));
    // SAFETY: The bytes hold no file descriptors, and a wrong encoding is an error, not unsound.
    unsafe { Message::from_bytes(data) }
}

/// The call comes through whole: every known field, on both sides of the unknown one, and the body.
fn assert_received(name: &str, extra: impl Fn(&mut Bytes)) {
    assert_received_at(2, name, extra);
}

/// The same, with the unknown field after the first `place` known ones.
fn assert_received_at(place: usize, name: &str, extra: impl Fn(&mut Bytes)) {
    for endian in [Endian::Little, Endian::Big] {
        let message = receive(call_with(endian, 0, place, &extra), endian)
            .unwrap_or_else(|e| panic!("{name}, {endian:?}: {e}"));
        let header = message.header();
        assert_eq!(header.path().unwrap().as_str(), "/org/example", "{name}");
        assert_eq!(header.member().unwrap().as_str(), "Ping", "{name}");
        assert_eq!(
            header.interface().unwrap().as_str(),
            "org.example.Test",
            "{name}"
        );
        assert_eq!(message.body().deserialize::<u32>().unwrap(), 7, "{name}");
    }
}

/// For a field that breaks the rules: the message is an error, or comes through whole.
fn assert_refused_or_received(name: &str, extra: impl Fn(&mut Bytes)) {
    if [Endian::Little, Endian::Big]
        .into_iter()
        .any(|endian| receive(call(endian, 0, &extra), endian).is_ok())
    {
        assert_received(name, extra);
    }
}

#[test]
fn a_header_of_known_fields_is_received() {
    assert_received("no unknown field", |_| ());
}

#[test]
fn an_unknown_field_is_ignored_whatever_it_holds() {
    assert_received("byte", |m| {
        m.field(UNKNOWN, "y");
        m.0.push(1);
    });
    assert_received("highest code, u64", |m| {
        m.field(255, "t");
        m.align(8);
        m.0.extend([1; 8]);
    });
    assert_received("string", |m| {
        m.field(UNKNOWN, "s");
        m.string("ignored");
    });
    assert_received("signature", |m| {
        m.field(UNKNOWN, "g");
        m.signature("a{sv}");
    });
    assert_received("structure", |m| {
        m.field(UNKNOWN, "(yqs)");
        m.align(8);
        m.0.push(1);
        m.align(2);
        m.0.extend([2, 2]);
        m.string("three");
    });
    assert_received("array of structures, and a value after it", |m| {
        m.field(UNKNOWN, "(a(yy)u)");
        m.align(8);
        m.u32(10);
        m.align(8);
        m.0.extend([1, 2, 0, 0, 0, 0, 0, 0, 3, 4]);
        m.u32(5);
    });
    assert_received("dictionary with a variant value", |m| {
        m.field(UNKNOWN, "a{yv}");
        m.u32(5);
        m.align(8);
        m.0.push(1);
        m.signature("y");
        m.0.push(2);
    });
    assert_received("empty array of u64, padded all the same", |m| {
        m.field(UNKNOWN, "at");
        m.u32(0);
        m.align(8);
    });
    assert_received("dictionary whose value is an empty, padded array", |m| {
        m.field(UNKNOWN, "a{sv}");
        m.u32(24);
        m.align(8);
        m.string("padding");
        m.signature("at");
        m.u32(0);
        m.align(8);
    });
    assert_received("variant between other values", |m| {
        m.field(UNKNOWN, "(yvu)");
        m.align(8);
        m.0.push(1);
        m.signature("s");
        m.string("inner");
        m.u32(3);
    });
    assert_received("two unknown fields", |m| {
        m.field(UNKNOWN, "y");
        m.0.push(1);
        m.field(UNKNOWN + 1, "u");
        m.u32(2);
    });
}

/// The last place matters most: there, a wrong size runs past the end of the fields. A boolean
/// takes four bytes, like a `u32`.
#[test]
fn an_unknown_field_of_any_basic_type_is_ignored_in_any_place() {
    type Put = fn(&mut Bytes);
    let eight: Put = |m| {
        m.align(8);
        m.0.extend([1; 8]);
    };
    let types: [(&str, Put); 16] = [
        ("y", |m| m.0.push(1)),
        ("b", |m| m.u32(1)),
        ("n", |m| m.0.extend([1, 1])),
        ("q", |m| m.0.extend([1, 1])),
        ("i", |m| m.u32(1)),
        ("u", |m| m.u32(1)),
        ("h", |m| m.u32(0)),
        ("x", eight),
        ("t", eight),
        ("d", eight),
        ("s", |m| m.string("ignored")),
        ("o", |m| m.string("/ignored")),
        ("g", |m| m.signature("a{sv}")),
        ("ab", |m| {
            m.u32(4);
            m.u32(1);
        }),
        ("(b)", |m| {
            m.align(8);
            m.u32(1);
        }),
        ("(yb)", |m| {
            m.align(8);
            m.0.push(1);
            m.u32(1);
        }),
    ];
    for (signature, put) in types {
        for place in 0..=4 {
            let name = format!("{signature} after {place} known fields");
            assert_received_at(place, &name, |m| {
                m.field(UNKNOWN, signature);
                put(m);
            });
        }
    }
}

/// zvariant can't decode this one, so ignoring it can't rest on decoding it.
#[test]
fn an_unknown_field_that_cannot_be_decoded_is_ignored() {
    assert_received("a file descriptor that didn't come", |m| {
        m.field(UNKNOWN, "h");
        m.u32(3);
    });
}

/// The nesting must not overflow the stack. `no_program_on_the_bus_can_end_a_connection` has what a
/// connection makes of it.
#[test]
fn variants_nested_far_past_the_limit_are_refused_or_ignored() {
    assert_refused_or_received("100,000 variants", |m| nested_variants(m, 100_000));
}

/// An unknown field that holds `count` variants, each in the one before it.
fn nested_variants(m: &mut Bytes, count: usize) {
    m.field(UNKNOWN, "v");
    variants(m, count);
}

fn variants(m: &mut Bytes, count: usize) {
    for _ in 1..count {
        m.signature("v");
    }
    m.signature("y");
    m.0.push(1);
}

#[test]
fn an_unknown_flag_is_ignored_and_the_known_ones_stay() {
    for endian in [Endian::Little, Endian::Big] {
        let message = receive(call(endian, 0x81, |_| ()), endian).unwrap();
        assert_eq!(message.primary_header().flags(), Flags::NoReplyExpected);
    }
}

#[test]
fn a_malformed_header_is_still_an_error() {
    // 0 is the one code that the specification calls invalid.
    let zero = call(Endian::Little, 0, |m| {
        m.field(0, "y");
        m.0.push(1);
    });
    assert!(receive(zero, Endian::Little).is_err());

    // An unknown field first, then a known one of the wrong type.
    let wrong = call(Endian::Little, 0, |m| {
        m.field(UNKNOWN, "y");
        m.0.push(1);
        m.field(6, "u");
        m.u32(1);
    });
    assert!(receive(wrong, Endian::Little).is_err());

    // An unknown field whose string claims to run past the header.
    let long = call(Endian::Little, 0, |m| {
        m.field(UNKNOWN, "s");
        m.u32(u32::MAX);
    });
    assert!(receive(long, Endian::Little).is_err());
}

#[test]
fn a_variant_signature_must_be_one_complete_type() {
    let mut accepted = Vec::new();
    for endian in [Endian::Little, Endian::Big] {
        for signature in ["", ")", "yy", "(y", "y)"] {
            for known in [false, true] {
                for nested in [false, true] {
                    let bytes = message(endian, 0, |m| {
                        if nested {
                            m.field(UNKNOWN, "v");
                            m.signature(signature);
                        } else {
                            m.field(UNKNOWN, signature);
                        }
                        match signature {
                            "yy" => m.0.extend([1, 2]),
                            "(y" => {
                                m.align(8);
                                m.0.push(1);
                            }
                            "y)" => m.0.push(1),
                            _ => (),
                        }
                        if known {
                            m.field(3, "s");
                            m.string("Ping");
                        }
                    });
                    if receive(bytes, endian).is_ok() {
                        accepted.push((endian, signature, known, nested));
                    }
                }
            }
        }
    }
    assert!(
        accepted.is_empty(),
        "accepted malformed variants {accepted:?}"
    );
}

#[test]
fn a_malformed_variant_in_an_array_does_no_harm() {
    assert_refused_or_received("variant without a type", |m| {
        m.field(UNKNOWN, "av");
        m.u32(2);
        m.signature("");
    });
}

#[test]
fn an_unknown_field_can_nest_as_deep_as_the_specification_allows() {
    let arrays = |depth: usize| {
        move |m: &mut Bytes| {
            m.field(UNKNOWN, &format!("{}y", "a".repeat(depth)));
            m.u32(0);
        }
    };
    let structures = |depth: usize| {
        move |m: &mut Bytes| {
            m.field(
                UNKNOWN,
                &format!("{}y{}", "(".repeat(depth), ")".repeat(depth)),
            );
            m.align(8);
            m.0.push(1);
        }
    };
    assert_received("32 arrays", arrays(32));
    assert_refused_or_received("33 arrays", arrays(33));
    assert_received("32 structures", structures(32));
    assert_refused_or_received("33 structures", structures(33));
    // The array of the fields, the structure of this one and its own variant count too.
    assert_received("64 containers", |m| nested_variants(m, 61));
    assert_refused_or_received("65 containers", |m| nested_variants(m, 62));
    let mixed = |count: usize| {
        move |m: &mut Bytes| {
            m.field(UNKNOWN, "(v)");
            m.align(8);
            variants(m, count);
        }
    };
    assert_received("64 containers, one more a structure", mixed(60));
    assert_refused_or_received("65 containers, one more a structure", mixed(61));
}

#[test]
fn repeated_known_fields_keep_the_last_value() {
    for endian in [Endian::Little, Endian::Big] {
        let bytes = call(endian, 0, |m| {
            for _ in 0..1024 {
                m.field(3, "s");
                m.string("Earlier");
            }
            m.field(UNKNOWN, "y");
            m.0.push(1);
            m.field(3, "s");
            m.string("Last");
        });
        let message = receive(bytes, endian).unwrap();
        assert_eq!(message.header().member().unwrap().as_str(), "Last");
    }
}

#[test]
fn an_invalid_known_field_cannot_be_overwritten() {
    for endian in [Endian::Little, Endian::Big] {
        let bytes = call(endian, 0, |m| {
            m.field(3, "u");
            m.u32(1);
            m.field(3, "s");
            m.string("Last");
            m.field(UNKNOWN, "y");
            m.0.push(1);
        });
        assert!(receive(bytes, endian).is_err());
    }
}

#[cfg(unix)]
async fn receive_with_buffered_fd(count: u32) -> (zbus::Result<Message>, usize) {
    use std::fs::File;
    use zbus::connection::socket::ReadHalf;

    // Supply the bytes and FD as if the handshake had already read them. The default
    // receive_message method needs no reads from the socket in this case.
    #[derive(Debug)]
    struct Buffered;
    impl ReadHalf for Buffered {}

    let mut bytes = call(Endian::Little, 0, |m| {
        m.field(UNKNOWN, "y");
        m.0.push(1);
        m.field(9, "u");
        m.u32(count);
    });
    let mut pending = vec![File::open("/dev/null").unwrap().into()];
    let result = Buffered.receive_message(0, &mut bytes, &mut pending).await;
    (result, pending.len())
}

#[cfg(unix)]
#[tokio::test]
async fn an_unknown_field_is_ignored_with_a_buffered_fd() {
    let (result, pending) = receive_with_buffered_fd(1).await;
    let message = result.unwrap();
    assert_eq!(message.header().unix_fds(), Some(1));
    assert_eq!(message.data().fds().len(), 1);
    assert_eq!(pending, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn claiming_more_fds_than_buffered_is_an_error() {
    let (result, pending) = receive_with_buffered_fd(2).await;
    assert!(matches!(
        result,
        Err(zbus::Error::MissingParameter("Missing file descriptors"))
    ));
    assert_eq!(pending, 1);
}

/// Connects to the bus at `path` and sends it `bytes` as they are. Returns once the bus has dealt
/// with them, whether it passed them on or hung up. The result is what the bus said.
#[cfg(unix)]
fn send_as_is(path: &str, bytes: &[u8]) -> String {
    use std::{
        io::{ErrorKind, Read, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };

    fn to_bus(member: &str) -> zbus::message::Builder<'_> {
        Message::method_call("/org/freedesktop/DBus", member)
            .unwrap()
            .destination("org.freedesktop.DBus")
            .unwrap()
            .interface("org.freedesktop.DBus")
            .unwrap()
    }
    // Another run of this test may be on the same bus.
    let mark = format!("org.example.Done{}", std::process::id());
    let hello = to_bus("Hello").build(&()).unwrap();
    // The bus tells the owner of a name about it, so the name in the input marks the end.
    let done = to_bus("RequestName").build(&(mark.as_str(), 0u32)).unwrap();

    let mut socket = UnixStream::connect(path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    socket.write_all(b"\0AUTH EXTERNAL\r\nDATA\r\n").unwrap();
    // The answer is `DATA` and then `OK` with the id of the bus, a line each.
    let mut answer: Vec<u8> = Vec::new();
    while answer.iter().filter(|byte| **byte == b'\n').count() < 2 {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        answer.push(byte[0]);
    }
    socket.write_all(b"BEGIN\r\n").unwrap();
    socket.write_all(hello.data().bytes()).unwrap();
    // Read up to `word`, or until the bus hangs up: then the result is false.
    let mut read_to = |socket: &mut UnixStream, word: &str| {
        let mut chunk = [0; 4096];
        while !answer.windows(word.len()).any(|w| w == word.as_bytes()) {
            match socket.read(&mut chunk) {
                Ok(0) => return false,
                Ok(len) => answer.extend(&chunk[..len]),
                Err(e) if e.kind() == ErrorKind::ConnectionReset => return false,
                Err(e) => panic!("no word from the bus: {e}"),
            }
        }
        true
    };
    // The last thing that a bus says to a new connection.
    let login = read_to(&mut socket, "NameAcquired");
    assert!(login, "the bus did not let the sender in");
    // The bus may hang up over the odd message. Then either write can fail, and the name never comes.
    let odd = socket.write_all(bytes);
    let end = socket.write_all(done.data().bytes());
    let kept = read_to(&mut socket, &mark);
    let said = String::from_utf8_lossy(&answer);
    format!("sent {odd:?}, end {end:?}, sender kept {kept}, the bus said {said:?}")
}

/// Sends a connection on the bus at `address` one odd message after another, each from a program of
/// its own. The connection must still work after each, whether or not the bus passed it on: a Ping
/// that did not arrive may have been refused by the bus, or ignored by zbus.
#[cfg(unix)]
async fn assert_connection_survives(address: &str) {
    use futures_util::{FutureExt, StreamExt};
    use std::time::Duration;

    let path = address
        .split([',', ';'])
        .find_map(|part| part.strip_prefix("unix:path="))
        .expect("a bus at a path");
    let connection = zbus::connection::Builder::address(address)
        .unwrap()
        .build()
        .await
        .unwrap();
    let name = connection.unique_name().unwrap().to_string();
    let mut stream = zbus::MessageStream::from(&connection);

    // Every depth around the limit, as the bus and zbus may each count in their own way.
    type Case = (String, Box<dyn Fn(&mut Bytes)>);
    let mut cases: Vec<Case> = Vec::new();
    cases.push(("no odd field".into(), Box::new(|_: &mut Bytes| ())));
    let boolean = |m: &mut Bytes| {
        m.field(UNKNOWN, "b");
        m.u32(1);
    };
    cases.push(("boolean".into(), Box::new(boolean)));
    for count in (1..=2).chain(50..=80).chain([1_000, 100_000]) {
        let nested = move |m: &mut Bytes| nested_variants(m, count);
        cases.push((format!("{count} variants"), Box::new(nested)));
    }
    for depth in [31, 32, 33, 34, 64, 65, 100] {
        let arrays = move |m: &mut Bytes| {
            m.field(UNKNOWN, &format!("{}y", "a".repeat(depth)));
            m.u32(0);
        };
        cases.push((format!("{depth} arrays"), Box::new(arrays)));
        let structures = move |m: &mut Bytes| {
            m.field(
                UNKNOWN,
                &format!("{}y{}", "(".repeat(depth), ")".repeat(depth)),
            );
            m.align(8);
            m.0.push(1);
        };
        cases.push((format!("{depth} structures"), Box::new(structures)));
    }
    for signature in ["", ")", "yy", "(y", "y)", "a", "()", "{yy}", "a{vy}", "z"] {
        let malformed = move |m: &mut Bytes| {
            m.field(UNKNOWN, signature);
            m.align(8);
            m.0.extend([0; 8]);
        };
        cases.push((format!("signature {signature:?}"), Box::new(malformed)));
    }
    let untyped = |m: &mut Bytes| {
        m.field(UNKNOWN, "av");
        m.u32(2);
        m.signature("");
    };
    cases.push(("array of an untyped variant".into(), Box::new(untyped)));

    let mut passed_on = Vec::new();
    let mut answers = Vec::new();
    for (case, extra) in cases {
        let bytes = call(Endian::Little, 1, |m| {
            m.field(6, "s");
            m.string(&name);
            extra(m);
        });
        let path = path.to_owned();
        let answer = tokio::task::spawn_blocking(move || send_as_is(&path, &bytes))
            .await
            .unwrap();
        answers.push((case.clone(), answer));

        let bus = Some("org.freedesktop.DBus");
        let reply = connection.call_method(bus, "/org/freedesktop/DBus", bus, "GetId", &());
        tokio::time::timeout(Duration::from_secs(10), reply)
            .await
            .unwrap_or_else(|_| panic!("{case}: the connection hangs"))
            .unwrap_or_else(|e| panic!("{case}: the connection ended: {e}"));
        // The reply came after the message, so the message is here if it is to come at all.
        while let Some(message) = stream.next().now_or_never() {
            let message = message.unwrap_or_else(|| panic!("{case}: the stream ended"));
            let message = message.unwrap_or_else(|e| panic!("{case}: {e}"));
            if message
                .header()
                .member()
                .is_some_and(|m| m.as_str() == "Ping")
            {
                passed_on.push(case.clone());
            }
        }
    }
    eprintln!("received: {passed_on:?}");
    // Without these, the messages never came near the connection.
    for case in [
        "no odd field",
        "boolean",
        "1 variants",
        "2 variants",
        "50 variants",
    ] {
        let answer = answers.iter().find(|(name, _)| name == case);
        assert!(
            passed_on.iter().any(|p| p == case),
            "{case} did not arrive: {answer:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn no_program_on_the_bus_can_end_a_connection() {
    use std::{
        io::{BufRead, BufReader, ErrorKind},
        process::{Child, Command, Stdio},
    };

    struct Daemon(Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let daemon = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn();
    let mut daemon = match daemon {
        Ok(child) => Daemon(child),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            eprintln!("this test needs dbus-daemon");
            return;
        }
        Err(e) => panic!("could not start a private bus: {e}"),
    };
    let mut address = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    assert_connection_survives(address.trim()).await;
}

/// The desks run dbus-broker, which has its own idea of a valid message and can't run without
/// systemd. Both ends are the test's own connections, so nothing else on the bus notices.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "talks to the session bus; run it where that is dbus-broker"]
async fn no_program_on_the_session_bus_can_end_a_connection() {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("a session bus");
    assert_connection_survives(&address).await;
}
