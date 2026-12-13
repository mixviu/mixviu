// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! CalDAV/CardDAV protocol codecs, shared by the maild DAV server and a
//! future DAV client.
//!
//! v1 scope:
//! * **emit** JSCalendar (RFC 8984) → iCalendar VEVENT (RFC 5545) and
//!   JSContact (RFC 9553) → vCard 4.0 (RFC 6350) — the read path.
//! * **strong ETags** — a content hash so a resource's ETag is stable
//!   across reads and changes iff its content changes.
//!
//! The reverse direction (iCal/vCard → JSCalendar/JSContact, the write
//! path) lands in a later change.

pub mod etag;
pub mod ical;
pub mod vcard;

/// Reject retired raw representation keys, even when their value is null or
/// the replacement key is also present. Call before reading or changing data.
pub fn validate_raw_keys(data: &serde_json::Value) -> anyhow::Result<()> {
    for (retired, current) in [
        (ical::RETIRED_ICAL_KEY, ical::RAW_ICAL_KEY),
        (vcard::RETIRED_VCARD_KEY, vcard::RAW_VCARD_KEY),
    ] {
        if data.get(retired).is_some() {
            anyhow::bail!(
                "retired wire key {retired:?} present: migrate the stored object to {current:?}"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ical, vcard};

    #[test]
    fn legacy_mixos_ical_key_is_read_losslessly() {
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event\r\nSUMMARY:Original\r\nX-CUSTOM:kept\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let data = serde_json::json!({"mixos:rawICalendar": raw, "title": "Field fallback"});
        assert_eq!(
            ical::event_to_ics("event", Some("Field fallback"), None, None, None, &data).unwrap(),
            raw
        );
        let parsed = ical::parse_ics(raw).unwrap();
        assert_eq!(parsed.data[ical::RAW_ICAL_KEY], raw);
        assert!(parsed.data.get(ical::LEGACY_ICAL_KEY).is_none());
    }

    #[test]
    fn legacy_mixos_vcard_key_is_read_losslessly() {
        let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:contact\r\nFN:Original\r\nTEL:+12345\r\nX-CUSTOM:kept\r\nEND:VCARD\r\n";
        let data = serde_json::json!({"mixos:rawVCard": raw});
        assert_eq!(
            vcard::contact_to_vcf("contact", Some("Field fallback"), None, None, &data).unwrap(),
            raw
        );
        assert_eq!(
            vcard::primary_phone(&data).unwrap().as_deref(),
            Some("+12345")
        );
        let parsed = vcard::parse_vcf(raw).unwrap();
        assert_eq!(parsed.data[vcard::RAW_VCARD_KEY], raw);
        assert!(parsed.data.get(vcard::LEGACY_VCARD_KEY).is_none());
    }

    #[test]
    fn new_raw_keys_round_trip_losslessly() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event\r\n\
                   SUMMARY:Meeting\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let event = ical::parse_ics(ics).unwrap();
        assert_eq!(event.data["mix:rawICalendar"], ics);
        assert!(event.data.get(ical::RETIRED_ICAL_KEY).is_none());
        assert_eq!(ical::raw_ical(&event.data).unwrap(), Some(ics));
        assert_eq!(
            ical::event_to_ics("event", None, None, None, None, &event.data).unwrap(),
            ics
        );

        let vcf = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:contact\r\nFN:Person\r\n\
                   X-CUSTOM:preserved\r\nEND:VCARD\r\n";
        let contact = vcard::parse_vcf(vcf).unwrap();
        assert_eq!(contact.data["mix:rawVCard"], vcf);
        assert!(contact.data.get(vcard::RETIRED_VCARD_KEY).is_none());
        assert_eq!(vcard::raw_vcard(&contact.data).unwrap(), Some(vcf));
        assert_eq!(
            vcard::contact_to_vcf("contact", None, None, None, &contact.data).unwrap(),
            vcf
        );
    }
}
