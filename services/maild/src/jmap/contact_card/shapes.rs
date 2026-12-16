// SPDX-License-Identifier: MIT OR Apache-2.0
//! JSContact shapes accepted on ContactCard writes.

use serde_json::Value;

pub(super) fn invalid_properties(card: &Value, previous: Option<&Value>) -> Vec<String> {
    let mut invalid = Vec::new();
    for (field, valid) in [
        ("@type", card["@type"] == "Card"),
        (
            "version",
            matches!(card["version"].as_str(), Some("1.0" | "2.0")),
        ),
    ] {
        if !valid && previous.is_none_or(|old| old.get(field) != card.get(field)) {
            invalid.push(field.to_owned());
        }
    }
    if let Some(fields) = card.as_object() {
        invalid.extend(
            fields
                .iter()
                .filter(|(field, value)| previous.is_none_or(|old| old.get(*field) != Some(*value)))
                .filter(|(field, value)| !valid_property(field, value))
                .map(|(field, _)| field.clone()),
        );
    }
    let members_changed =
        previous.is_none_or(|old| old["kind"] != card["kind"] || old["members"] != card["members"]);
    if card.get("members").is_some() && card["kind"] != "group" && members_changed {
        invalid.push("members".to_owned());
    }
    invalid.sort_unstable();
    invalid.dedup();
    invalid
}

fn valid_property(field: &str, value: &Value) -> bool {
    match field {
        "created" | "updated" => utc(value),
        "kind" => value.as_str().is_some_and(|kind| {
            [
                "individual",
                "group",
                "org",
                "location",
                "device",
                "application",
            ]
            .contains(&kind)
                || kind
                    .split_once(':')
                    .is_some_and(|(prefix, name)| !prefix.is_empty() && !name.is_empty())
        }),
        "language" | "prodId" | "grammaticalGender" => value.is_string(),
        "members" | "keywords" => true_set(value),
        "name" => {
            object(value, "Name")
                && strings(value, &["full", "defaultSeparator"])
                && value.get("isOrdered").is_none_or(Value::is_boolean)
                && value.get("components").is_none_or(|parts| {
                    components(parts, "NameComponent")
                        && parts.as_array().is_some_and(|parts| {
                            parts.iter().any(|part| part["kind"] != "separator")
                        })
                })
                && (value.get("full").is_some() || value.get("components").is_some())
        }
        "speakToAs" => {
            object(value, "SpeakToAs")
                && strings(value, &["grammaticalGender"])
                && value.get("pronouns").is_none_or(|pronouns| {
                    map(pronouns, |item| {
                        object(item, "Pronouns") && item["pronouns"].is_string()
                    })
                })
                && (value.get("grammaticalGender").is_some() || value.get("pronouns").is_some())
        }
        "localizations" => map(value, Value::is_object),
        "relatedTo" => map(value, |item| {
            object(item, "Relation") && item.get("relation").is_none_or(true_set)
        }),
        "organizations" => map(value, |item| {
            object(item, "Organization")
                && strings(item, &["name", "sortAs"])
                && item.get("units").is_none_or(|units| {
                    units.as_array().is_some_and(|units| {
                        !units.is_empty()
                            && units.iter().all(|unit| {
                                object(unit, "OrgUnit")
                                    && unit["name"].is_string()
                                    && strings(unit, &["sortAs"])
                            })
                    })
                })
                && (item.get("name").is_some() || item.get("units").is_some())
        }),
        "addresses" => map(value, address),
        "onlineServices" => map(value, |item| {
            object(item, "OnlineService") && strings(item, &["service", "uri", "user"])
        }),
        "media" => map(value, |item| {
            object(item, "Media")
                && item["kind"].is_string()
                && strings(item, &["uri", "blobId", "mediaType"])
                && (item["uri"].is_string() || item["blobId"].is_string())
        }),
        "anniversaries" => map(value, |item| {
            object(item, "Anniversary")
                && item["kind"].is_string()
                && item["date"].is_object()
                && item.get("place").is_none_or(address)
        }),
        "personalInfo" => map(value, |item| {
            object(item, "PersonalInfo")
                && item["kind"].is_string()
                && item["value"].is_string()
                && strings(item, &["level"])
        }),
        "nicknames" => string_map(value, "Nickname", "name"),
        "titles" => string_map(value, "Title", "name"),
        "emails" => string_map(value, "EmailAddress", "address"),
        "phones" => map(value, |item| {
            object(item, "Phone")
                && item["number"].is_string()
                && item.get("features").is_none_or(true_set)
        }),
        "preferredLanguages" => string_map(value, "LanguagePref", "language"),
        "calendars" => string_map(value, "Calendar", "uri"),
        "schedulingAddresses" => string_map(value, "SchedulingAddress", "uri"),
        "cryptoKeys" => string_map(value, "CryptoKey", "uri"),
        "directories" => string_map(value, "Directory", "uri"),
        "links" => string_map(value, "Link", "uri"),
        "notes" => string_map(value, "Note", "note"),
        _ => true,
    }
}

fn utc(value: &Value) -> bool {
    value.as_str().is_some_and(|value| {
        value.ends_with('Z') && datetime::DateTime::parse_from_rfc3339(value).is_ok()
    })
}

fn object(value: &Value, kind: &str) -> bool {
    value.is_object()
        && value.get("@type").is_none_or(|tag| tag == kind)
        && value.get("contexts").is_none_or(true_set)
        && strings(value, &["label"])
        && value
            .get("pref")
            .is_none_or(|pref| pref.as_u64().is_some_and(|pref| (1..=100).contains(&pref)))
}

fn strings(value: &Value, fields: &[&str]) -> bool {
    fields
        .iter()
        .all(|field| value.get(field).is_none_or(Value::is_string))
}

fn map(value: &Value, check: impl Fn(&Value) -> bool) -> bool {
    value
        .as_object()
        .is_some_and(|items| items.values().all(check))
}

fn true_set(value: &Value) -> bool {
    map(value, |item| item == true)
}

fn string_map(value: &Value, kind: &str, field: &str) -> bool {
    map(value, |item| object(item, kind) && item[field].is_string())
}

fn components(value: &Value, kind: &str) -> bool {
    value.as_array().is_some_and(|parts| {
        parts
            .iter()
            .all(|part| object(part, kind) && part["kind"].is_string() && part["value"].is_string())
    })
}

fn address(value: &Value) -> bool {
    object(value, "Address")
        && strings(
            value,
            &[
                "full",
                "defaultSeparator",
                "countryCode",
                "coordinates",
                "timeZone",
            ],
        )
        && value.get("isOrdered").is_none_or(Value::is_boolean)
        && value
            .get("components")
            .is_none_or(|parts| components(parts, "AddressComponent"))
}
