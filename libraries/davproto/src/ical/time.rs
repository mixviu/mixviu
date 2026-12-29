// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use serde_json::{Value, json};

use super::document::Property;
pub use jiff::Span;
pub use jiff::civil::{Date as CivilDate, DateTime as CivilDateTime, Weekday};

pub(super) fn valid_tzid(zone: &str) -> bool {
    !zone.is_empty()
        && zone.chars().take(256).count() <= 255
        && !zone.chars().any(|ch| ch == '"' || ch.is_control())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WrittenTime {
    Date(CivilDate),
    Floating(CivilDateTime),
    Utc(CivilDateTime),
    Local(CivilDateTime, String),
}

impl WrittenTime {
    pub(super) fn property(property: &Property) -> Option<Self> {
        Self::from_ical(&property.value, property.parameter("TZID"))
    }

    pub fn from_ical(value: &str, zone: Option<&str>) -> Option<Self> {
        if zone.is_some_and(|zone| !valid_tzid(zone)) {
            return None;
        }
        if value.len() == 8 {
            return CivilDate::strptime("%Y%m%d", value).ok().map(Self::Date);
        }
        let utc = value.ends_with('Z');
        let local =
            CivilDateTime::strptime("%Y%m%dT%H%M%S", value.strip_suffix('Z').unwrap_or(value))
                .ok()?;
        Some(match (utc, zone) {
            (true, _) => Self::Utc(local),
            (_, Some(zone)) => Self::Local(local, zone.to_owned()),
            _ => Self::Floating(local),
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        if let Some(date) = value.get("date") {
            return date.as_str()?.parse().ok().map(Self::Date);
        }
        let local = value
            .get("local")?
            .as_str()?
            .parse::<CivilDateTime>()
            .ok()?;
        if local.subsec_nanosecond() != 0 {
            return None;
        }
        Some(match value.get("zone") {
            None => Self::Floating(local),
            Some(zone) if zone == "UTC" => Self::Utc(local),
            Some(zone) => {
                let zone = zone.as_str()?;
                if !valid_tzid(zone) {
                    return None;
                }
                Self::Local(local, zone.to_owned())
            }
        })
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Date(date) => json!({"date": date.to_string()}),
            Self::Floating(local) => json!({"local": local.to_string()}),
            Self::Utc(local) => json!({"local": local.to_string(), "zone": "UTC"}),
            Self::Local(local, zone) => json!({"local": local.to_string(), "zone": zone}),
        }
    }

    pub fn local(&self) -> CivilDateTime {
        match self {
            Self::Date(date) => date.at(0, 0, 0, 0),
            Self::Floating(local) | Self::Utc(local) | Self::Local(local, _) => *local,
        }
    }

    pub fn at(&self, local: CivilDateTime) -> Self {
        match self {
            Self::Date(_) => Self::Date(local.date()),
            Self::Floating(_) => Self::Floating(local),
            Self::Utc(_) => Self::Utc(local),
            Self::Local(_, zone) => Self::Local(local, zone.clone()),
        }
    }

    pub fn key(&self) -> String {
        match self {
            Self::Date(date) => date.to_string(),
            _ => self.local().to_string(),
        }
    }

    pub(super) fn line(&self, name: &str) -> String {
        let value = self.ical_value();
        match self {
            Self::Date(_) => format!("{name};VALUE=DATE:{value}"),
            Self::Local(_, zone) => format!("{name};TZID=\"{zone}\":{value}"),
            _ => format!("{name}:{value}"),
        }
    }

    pub(super) fn ical_value(&self) -> String {
        let local = self.local().strftime("%Y%m%dT%H%M%S");
        match self {
            Self::Date(date) => date.strftime("%Y%m%d").to_string(),
            Self::Utc(_) => format!("{local}Z"),
            _ => local.to_string(),
        }
    }
}
