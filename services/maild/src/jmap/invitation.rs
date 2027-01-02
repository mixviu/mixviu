// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only iTIP mail. Delivery owns the summary, calendars own the answer.

use std::borrow::Cow;

use davproto::ical::{self, WrittenTime, invitation as itip};
use mail_parser::{Message, MessagePart, MimeHeaders, PartType};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{calendar_occurrence, db::Db};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    method: String,
    uid: String,
    sequence: u32,
    stamp: Option<i64>,
    occurrence: Option<String>,
    organiser: Option<String>,
    sent_by: Option<String>,
    me: Option<String>,
    start: Option<Value>,
    title: Option<String>,
    // Private delivery facts. Keep the written zone for detached date matching.
    original: Option<Value>,
    end: Option<i64>,
    part: usize,
}

fn candidate(part: &MessagePart<'_>) -> bool {
    !matches!(part.body, PartType::Message(_) | PartType::Multipart(_))
        && (part.is_content_type("text", "calendar")
            || part.is_content_type("application", "ics")
            || part.attachment_name().is_some_and(|name| {
                name.rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("ics"))
            }))
}

fn decoded<'a>(part: &'a MessagePart<'_>) -> Option<Cow<'a, str>> {
    use mail_parser::decoders::charsets::map::charset_decoder;

    if part.is_encoding_problem || part.contents().len() > ical::MAX_ITEM_BYTES {
        return None;
    }
    let charset = part.content_type().and_then(|ct| ct.attribute("charset"));
    let decoder = match charset {
        None => None,
        Some(s) if s.eq_ignore_ascii_case("utf-8") || s.eq_ignore_ascii_case("utf8") => None,
        Some(s) => Some(charset_decoder(s.as_bytes())?),
    };
    // The parser has already applied the charset on text/* and the transfer
    // encoding on all parts, including application/ics and unnamed binaries.
    let text = match &part.body {
        PartType::Text(text) | PartType::Html(text) => Cow::Borrowed(text.as_ref()),
        PartType::Binary(bytes) | PartType::InlineBinary(bytes) => match decoder {
            Some(decode) => Cow::Owned(decode(bytes)),
            None => Cow::Borrowed(std::str::from_utf8(bytes).ok()?),
        },
        _ => return None,
    };
    (text.len() <= ical::MAX_ITEM_BYTES && !text.contains('\u{fffd}')).then_some(text)
}

fn last_end(raw: &str, zone: Option<&str>, end: itip::End) -> Option<i64> {
    use calendar_occurrence::{ExpansionStatus, MAX_OCCURRENCES, expand};

    match end {
        itip::End::At(at) => Some(at),
        itip::End::Unknown => None,
        itip::End::Repeats => {
            let schedule = ical::Schedule::read(raw, zone).ok()?;
            let now = datetime::Utc::now().timestamp();
            // expand calls expand_until with the service deadline. Only a
            // complete scan through the end of time can establish expiry.
            let dates = expand(&schedule, now, i64::MAX, MAX_OCCURRENCES);
            (dates.status == ExpansionStatus::Complete)
                .then(|| dates.occurrences.iter().map(|d| d.end).max().unwrap_or(now))
        }
    }
}

pub(crate) struct Incoming {
    summary: Summary,
    event: itip::Event,
}

pub(crate) fn read(
    message: &Message<'_>,
    zone: impl FnOnce() -> Option<String>,
) -> Option<Incoming> {
    // Embedded messages have their own parts vector. The outer multipart
    // container is the envelope of the parts, not the first attachment.
    let skip = usize::from(matches!(message.parts.first()?.body, PartType::Multipart(_)));
    let zone = std::cell::LazyCell::new(zone);
    for (part, body) in message.parts.iter().enumerate().skip(skip).take(20) {
        if !candidate(body) {
            continue;
        }
        let Some(raw) = decoded(body) else { continue };
        let zone = zone.as_deref();
        let Ok(invite) = itip::read(&raw, zone) else {
            continue;
        };
        let event = invite.event;
        let host = event.organiser.as_ref();
        let method = match invite.method {
            itip::Method::Request => "REQUEST",
            itip::Method::Publish => "PUBLISH",
            itip::Method::Reply => "REPLY",
            itip::Method::Cancel => "CANCEL",
        };
        let summary = Summary {
            method: method.into(),
            uid: invite.uid,
            sequence: event.version.sequence,
            stamp: event.version.stamp,
            occurrence: event.original.as_ref().map(WrittenTime::key),
            organiser: host.map(|p| p.address.clone()),
            sent_by: host.and_then(|p| p.sent_by.clone()),
            me: None,
            start: event.start.as_ref().map(WrittenTime::json),
            title: event.title.clone(),
            original: event.original.as_ref().map(WrittenTime::json),
            end: last_end(&raw, zone, invite.last_end),
            part,
        };
        return Some(Incoming { summary, event });
    }
    None
}

async fn addresses(db: &Db, email: &str) -> Option<Vec<String>> {
    match db.aliases.get() {
        Some(store) => crate::props::aliases::sender_addresses(store.as_ref(), email)
            .await
            .ok(),
        None => Some(vec![email.to_owned()]),
    }
}

impl Incoming {
    pub(crate) async fn for_mailbox(mut self, db: &Db, email: &str) -> Option<String> {
        let addresses = addresses(db, email).await?;
        self.summary.me = self.event.guest(&addresses).map(|p| p.address.clone());
        serde_json::to_string(&self.summary).ok()
    }
}

#[cfg(test)]
mod cost {
    #[test]
    #[ignore = "manual timing of the incremental delivery work"]
    fn ordinary_mail() {
        use std::hint::black_box;
        let raw = concat!(
            "From: a@example.org\r\nTo: b@example.org\r\nSubject: Lunch\r\n",
            "Content-Type: multipart/alternative; boundary=x\r\n\r\n",
            "--x\r\nContent-Type: text/plain\r\n\r\nAt noon\r\n",
            "--x\r\nContent-Type: text/html\r\n\r\n<p>At noon</p>\r\n--x--\r\n"
        );
        let mail = mail_parser::MessageParser::default()
            .parse(raw.as_bytes())
            .unwrap();
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            assert!(super::read(black_box(&mail), || panic!("zone lookup")).is_none());
        }
        println!("ordinary mail: {:?} per walk", start.elapsed() / 100_000);
    }
}
