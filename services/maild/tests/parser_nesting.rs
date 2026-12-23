// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Direct dependency tests: deliberately bypass maild's MIME preflight.
use base64::Engine;
use mail_parser::parsers::message::{MAX_MIME_DEPTH, MAX_MIME_PARTS, ParseError};
use mail_parser::{MessageParser, PartType};

const LEAF: &str = "Subject: leaf\r\nContent-Type: text/plain\r\n\r\nhello";

fn multipart(boundary: &str, children: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    use std::fmt::Write;
    let mut raw = format!("Content-Type: multipart/mixed; boundary={boundary}\r\n\r\n");
    for child in children {
        write!(raw, "--{boundary}\r\n{}\r\n", child.as_ref()).unwrap();
    }
    write!(raw, "--{boundary}--\r\n").unwrap();
    raw
}

fn nested_multipart(levels: usize) -> String {
    (0..levels).fold(LEAF.to_owned(), |raw, index| {
        multipart(&format!("b{index}"), [raw])
    })
}

fn forward(raw: &str, encoding: &str) -> String {
    let body = match encoding {
        "base64" => base64::engine::general_purpose::STANDARD.encode(raw),
        "quoted-printable" => {
            use std::fmt::Write;
            let mut body = String::new();
            for line in raw.as_bytes().chunks(24) {
                for byte in line {
                    write!(body, "={byte:02X}").unwrap();
                }
                body.push_str("=\r\n");
            }
            body
        }
        _ => unreachable!(),
    };
    format!("Content-Type: message/rfc822\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n{body}")
}

#[test]
fn malformed_embedded_message_preserves_outer_author_in_both_views() {
    use mail_auth::AuthenticatedMessage;

    // The embedded message ends mid-header. The app parses MIME with its
    // own limits, and mail-auth reads the outer headers for authentication.
    let raw = b"From: Outer <outer@example.org>\r\nContent-Type: message/rfc822\r\n\r\n\
        From: Inner <inner@example.net>\r\nSubject: truncated";
    let app = MessageParser::default().parse_checked(raw).unwrap();
    let auth = AuthenticatedMessage::parse(raw).unwrap();
    let author = app.from().unwrap().first().unwrap().address().unwrap();
    assert_eq!(author, "outer@example.org");
    assert_eq!(auth.from_addresses(), &[author]);
}

#[test]
fn direct_parser_refuses_excess_multipart_depth_and_preserves_depth_at_limit() {
    let parser = MessageParser::default();
    let legal = nested_multipart(MAX_MIME_DEPTH - 1);
    let message = parser.parse_checked(&legal).unwrap();
    assert_eq!(message.parts.len(), MAX_MIME_DEPTH);
    assert!(matches!(&message.parts.last().unwrap().body, PartType::Text(text) if text == "hello"));
    let over = nested_multipart(MAX_MIME_DEPTH);
    assert_eq!(parser.parse_checked(&over), Err(ParseError::MimeLimit));
    assert!(parser.parse(&over).is_none());
    assert!(parser.parse_headers(&over).is_some());
}

#[test]
fn direct_parser_shares_depth_with_encoded_message_chains() {
    let parser = MessageParser::default();
    for encoding in ["base64", "quoted-printable"] {
        let wrap = |levels| forward(&forward(&nested_multipart(levels), encoding), encoding);
        let legal = wrap(MAX_MIME_DEPTH - 3);
        let message = parser.parse_checked(&legal).unwrap();
        let PartType::Message(first) = &message.parts[0].body else {
            panic!("first embedded message should be parsed");
        };
        let PartType::Message(second) = &first.parts[0].body else {
            panic!("second embedded message should be parsed");
        };
        assert_eq!(second.parts.len(), MAX_MIME_DEPTH - 2);
        let over = wrap(MAX_MIME_DEPTH - 2);
        assert_eq!(parser.parse_checked(&over), Err(ParseError::MimeLimit));
    }
}

#[test]
fn direct_parser_refuses_excess_parts_in_raw_and_decoded_trees() {
    let parser = MessageParser::default();
    let wide = |leaves| multipart("wide", std::iter::repeat_n(LEAF, leaves));
    for leaves in [MAX_MIME_PARTS - 1, MAX_MIME_PARTS] {
        let raw = wide(leaves);
        if leaves == MAX_MIME_PARTS - 1 {
            assert_eq!(
                parser.parse_checked(&raw).unwrap().parts.len(),
                MAX_MIME_PARTS
            );
        } else {
            assert_eq!(parser.parse_checked(&raw), Err(ParseError::MimeLimit));
        }
    }
    // Each decoded message fits alone. The outer root and both wrapper parts
    // count too, so adding one leaf in the second subtree exceeds the cap.
    let first = forward(&wide(MAX_MIME_PARTS / 2 - 1), "base64");
    for extra in [0, 1] {
        let second = forward(&wide(MAX_MIME_PARTS / 2 - 4 + extra), "quoted-printable");
        let raw = multipart("outer", [&first, &second]);
        if extra == 0 {
            assert!(parser.parse_checked(&raw).is_ok());
        } else {
            assert_eq!(parser.parse_checked(&raw), Err(ParseError::MimeLimit));
        }
    }
}

#[test]
fn direct_parser_refuses_hundred_thousand_embedded_messages_on_two_mib_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let parser = MessageParser::default();
            let plain =
                |levels: usize| "Content-Type: message/rfc822\r\n\r\n".repeat(levels) + LEAF;
            let raw = plain(100_000);
            assert_eq!(parser.parse_checked(&raw), Err(ParseError::MimeLimit));
            let raw = forward(&raw, "base64");
            assert_eq!(parser.parse_checked(&raw), Err(ParseError::MimeLimit));
            let raw = plain(10);
            let message = parser.parse_checked(&raw).unwrap();
            let mut leaf = &message;
            for _ in 0..10 {
                let PartType::Message(inner) = &leaf.parts[0].body else {
                    panic!("legal embedded message should be parsed");
                };
                leaf = inner;
            }
            assert_eq!(leaf.subject(), Some("leaf"));
        })
        .unwrap()
        .join()
        .unwrap();
}
