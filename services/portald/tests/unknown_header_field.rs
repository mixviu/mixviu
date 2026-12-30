// SPDX-License-Identifier: MIT OR Apache-2.0
//! RUSTSEC-2026-0724: any program on the bus may send portald a message with a header field or a
//! flag that zbus doesn't know. The specification requires both to be ignored; zbus 5.19.0
//! stopped reading from the bus instead. Guards the zbus version that we take.

use zbus::{
    Message,
    message::Flags,
    zvariant::{Endian, serialized::Context, serialized::Data},
};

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
fn call(endian: Endian, flags: u8, extra: impl FnOnce(&mut Bytes)) -> Vec<u8> {
    message(endian, flags, |m| {
        m.field(1, "o");
        m.string("/org/example");
        m.field(3, "s");
        m.string("Ping");
        extra(m);
        m.field(2, "s");
        m.string("org.example.Test");
        m.field(8, "g");
        m.signature("u");
    })
}

fn receive(bytes: Vec<u8>, endian: Endian) -> zbus::Result<Message> {
    let data = Data::new(bytes, Context::new_dbus(endian, 0));
    // SAFETY: The bytes hold no file descriptors, and a wrong encoding is an error, not unsound.
    unsafe { Message::from_bytes(data) }
}

/// The call comes through whole: every known field, on both sides of the unknown one, and the body.
fn assert_received(name: &str, extra: impl Fn(&mut Bytes)) {
    for endian in [Endian::Little, Endian::Big] {
        let message = receive(call(endian, 0, &extra), endian)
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

#[test]
fn a_header_of_known_fields_is_received() {
    assert_received("no unknown field", |_| ());
}

#[test]
fn an_unknown_field_is_ignored_whatever_it_holds() {
    assert_received("byte", |m| {
        m.field(10, "y");
        m.0.push(1);
    });
    assert_received("highest code, u64", |m| {
        m.field(255, "t");
        m.align(8);
        m.0.extend([1; 8]);
    });
    assert_received("string", |m| {
        m.field(10, "s");
        m.string("ignored");
    });
    assert_received("signature", |m| {
        m.field(10, "g");
        m.signature("a{sv}");
    });
    assert_received("structure", |m| {
        m.field(10, "(yqs)");
        m.align(8);
        m.0.push(1);
        m.align(2);
        m.0.extend([2, 2]);
        m.string("three");
    });
    assert_received("array of structures, and a value after it", |m| {
        m.field(10, "(a(yy)u)");
        m.align(8);
        m.u32(10);
        m.align(8);
        m.0.extend([1, 2, 0, 0, 0, 0, 0, 0, 3, 4]);
        m.u32(5);
    });
    assert_received("dictionary with a variant value", |m| {
        m.field(10, "a{yv}");
        m.u32(5);
        m.align(8);
        m.0.push(1);
        m.signature("y");
        m.0.push(2);
    });
    assert_received("empty array of u64, padded all the same", |m| {
        m.field(10, "at");
        m.u32(0);
        m.align(8);
    });
    assert_received("dictionary whose value is an empty, padded array", |m| {
        m.field(10, "a{sv}");
        m.u32(24);
        m.align(8);
        m.string("padding");
        m.signature("at");
        m.u32(0);
        m.align(8);
    });
    assert_received("variant between other values", |m| {
        m.field(10, "(yvu)");
        m.align(8);
        m.0.push(1);
        m.signature("s");
        m.string("inner");
        m.u32(3);
    });
    assert_received("two unknown fields", |m| {
        m.field(10, "y");
        m.0.push(1);
        m.field(11, "u");
        m.u32(2);
    });
}

/// zvariant can't decode these two, so ignoring them can't rest on decoding them.
#[test]
fn an_unknown_field_that_cannot_be_decoded_is_ignored() {
    assert_received("a file descriptor that didn't come", |m| {
        m.field(10, "h");
        m.u32(3);
    });
    assert_received("variants nested past the limit of 64", |m| {
        m.field(10, "v");
        for _ in 0..100_000 {
            m.signature("v");
        }
        m.signature("y");
        m.0.push(1);
    });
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
        m.field(10, "y");
        m.0.push(1);
        m.field(6, "u");
        m.u32(1);
    });
    assert!(receive(wrong, Endian::Little).is_err());

    // An unknown field whose string claims to run past the header.
    let long = call(Endian::Little, 0, |m| {
        m.field(10, "s");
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
                            m.field(10, "v");
                            m.signature(signature);
                        } else {
                            m.field(10, signature);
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
fn a_variant_in_an_array_also_needs_one_complete_type() {
    for endian in [Endian::Little, Endian::Big] {
        let bytes = call(endian, 0, |m| {
            m.field(10, "av");
            m.u32(2);
            m.signature("");
        });
        assert!(receive(bytes, endian).is_err());
    }
}

#[test]
fn unknown_field_container_depth_is_bounded() {
    for endian in [Endian::Little, Endian::Big] {
        let arrays = |depth| {
            call(endian, 0, |m| {
                m.field(10, &format!("{}y", "a".repeat(depth)));
                m.u32(0);
            })
        };
        let structures = |depth| {
            call(endian, 0, |m| {
                m.field(10, &format!("{}y{}", "(".repeat(depth), ")".repeat(depth)));
                m.align(8);
                m.0.push(1);
            })
        };
        let mixed = |depth| {
            call(endian, 0, |m| {
                m.field(10, "(v)");
                m.align(8);
                for _ in 3..depth {
                    m.signature("v");
                }
                m.signature("y");
                m.0.push(1);
            })
        };
        assert!(receive(arrays(32), endian).is_ok());
        assert!(receive(arrays(33), endian).is_err());
        assert!(receive(structures(32), endian).is_ok());
        assert!(receive(structures(33), endian).is_err());
        assert!(receive(mixed(64), endian).is_ok());
        assert!(receive(mixed(65), endian).is_err());
    }
}

#[test]
fn repeated_known_fields_keep_the_last_value() {
    for endian in [Endian::Little, Endian::Big] {
        let bytes = call(endian, 0, |m| {
            for _ in 0..1024 {
                m.field(3, "s");
                m.string("Earlier");
            }
            m.field(10, "y");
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
            m.field(10, "y");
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
        m.field(10, "y");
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
