// SPDX-License-Identifier: MIT OR Apache-2.0
//! RFC 9610 object projections for MailCraft's generic JMAP wire envelopes.
// The fields themselves are deserialisation assertions.
#![allow(dead_code)]

use super::{BTreeMap, Value, decode, wire};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rights {
    may_read: bool,
    may_write: bool,
    may_share: bool,
    may_delete: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BookFields {
    id: Option<wire::Id>,
    name: Option<String>,
    description: Option<String>,
    sort_order: Option<u64>,
    is_default: Option<bool>,
    is_subscribed: Option<bool>,
    share_with: Option<BTreeMap<wire::Id, Rights>>,
    my_rights: Option<Rights>,
}

#[derive(Deserialize)]
enum CardType {
    Card,
}

#[derive(Deserialize)]
struct Name {
    full: Option<String>,
    components: Option<Vec<NameComponent>>,
}

#[derive(Deserialize)]
struct NameComponent {
    kind: String,
    value: String,
}

#[derive(Deserialize)]
struct Email {
    address: String,
    label: Option<String>,
    contexts: Option<BTreeMap<String, bool>>,
}

#[derive(Deserialize)]
struct Phone {
    number: String,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CardFields {
    id: Option<wire::Id>,
    #[serde(rename = "@type")]
    card_type: Option<CardType>,
    version: Option<String>,
    uid: Option<String>,
    address_book_ids: Option<BTreeMap<wire::Id, bool>>,
    kind: Option<String>,
    name: Option<Name>,
    emails: Option<BTreeMap<wire::Id, Email>>,
    phones: Option<BTreeMap<wire::Id, Phone>>,
    media: Option<BTreeMap<wire::Id, BTreeMap<String, Value>>>,
}

pub(super) fn get(method: &str, args: &Value, properties: &Value) {
    let requested = |name: &str| {
        properties
            .as_array()
            .is_none_or(|keys| keys.iter().any(|key| key == name))
    };
    if method == "AddressBook/get" {
        let response: wire::GetResponse<BookFields> = decode(args);
        for book in response.list {
            assert!(book.id.is_some(), "{method}: missing id");
            for (name, present) in [
                ("name", book.name.is_some()),
                ("sortOrder", book.sort_order.is_some()),
                ("isDefault", book.is_default.is_some()),
                ("isSubscribed", book.is_subscribed.is_some()),
                ("myRights", book.my_rights.is_some()),
            ] {
                assert!(!requested(name) || present, "{method}: missing {name}");
            }
        }
    } else {
        let response: wire::GetResponse<CardFields> = decode(args);
        for card in response.list {
            assert!(card.id.is_some(), "{method}: missing id");
            if requested("addressBookIds") {
                let ids = card.address_book_ids.expect("addressBookIds");
                assert!(!ids.is_empty() && ids.values().all(|member| *member));
            }
            for (name, present) in [
                ("uid", card.uid.is_some_and(|id| !id.is_empty())),
                ("@type", card.card_type.is_some()),
                (
                    "version",
                    card.version.is_some_and(|version| !version.is_empty()),
                ),
            ] {
                assert!(!requested(name) || present, "{method}: missing {name}");
            }
        }
    }
}

pub(super) fn set(method: &str, args: &Value) {
    // Set carries only server-assigned fields for creates, and may return
    // null or a partial object for each successful update.
    if method == "AddressBook/set" {
        let response: wire::SetResponse<BookFields> = decode(args);
        for book in response.created.into_iter().flat_map(BTreeMap::into_values) {
            assert!(book.id.is_some(), "{method}: created book is missing id");
        }
    } else {
        let response: wire::SetResponse<CardFields> = decode(args);
        for card in response.created.into_iter().flat_map(BTreeMap::into_values) {
            assert!(card.id.is_some(), "{method}: created card is missing id");
            assert!(
                card.uid.is_some_and(|uid| !uid.is_empty()),
                "{method}: created card is missing uid"
            );
        }
    }
}
