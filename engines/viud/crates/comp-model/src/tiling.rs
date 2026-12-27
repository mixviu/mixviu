// SPDX-License-Identifier: MIT OR Apache-2.0
//! Live drag-tiling configuration and the shared props write boundary.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::observation::{PropValue, SetValidationError, invalid_value};

pub const SPLIT_FORMS: &str = "Use {fraction: 0.1..0.9}, {slot: left|right|top|bottom, aspect: positive width/height or \"client\" for an occupied slot}, or {slot: left|right|top|bottom, px: positive integer logical pixels}. Optional: fill (boolean), layout (\"split\"). Leave room for both sides.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitSide {
    Left,
    Right,
    Top,
    Bottom,
}

impl SplitSide {
    pub fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    pub fn trailing(self) -> bool {
        matches!(self, Self::Right | Self::Bottom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "aspect", rename_all = "lowercase")]
pub enum SplitRule {
    Client {
        slot: SplitSide,
    },
    #[serde(untagged)]
    Fraction {
        fraction: f64,
    },
    #[serde(untagged)]
    Aspect {
        slot: SplitSide,
        aspect: f64,
    },
    #[serde(untagged)]
    Pixels {
        slot: SplitSide,
        px: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitSpec {
    pub rule: SplitRule,
    pub fill: bool,
}

impl Default for SplitSpec {
    fn default() -> Self {
        Self {
            rule: SplitRule::Fraction { fraction: 0.5 },
            fill: false,
        }
    }
}

impl SplitSpec {
    pub fn parse(value: &Value) -> Option<Self> {
        let spec = value.as_object()?;
        if spec
            .get("layout")
            .is_some_and(|v| v.as_str() != Some("split"))
            || spec.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "layout" | "fill" | "fraction" | "slot" | "aspect" | "px"
                )
            })
        {
            return None;
        }
        let fill = match spec.get("fill") {
            Some(value) => value.as_bool()?,
            None => false,
        };
        let side = |value: &Value| serde_json::from_value(value.clone()).ok();
        let rule = match (
            spec.get("fraction"),
            spec.get("slot"),
            spec.get("aspect"),
            spec.get("px"),
        ) {
            (Some(value), None, None, None) => SplitRule::Fraction {
                fraction: value.as_f64().filter(|v| (0.1..=0.9).contains(v))?,
            },
            (None, Some(slot), Some(value), None) if value == "client" => {
                SplitRule::Client { slot: side(slot)? }
            }
            (None, Some(slot), Some(value), None) => SplitRule::Aspect {
                slot: side(slot)?,
                aspect: value.as_f64().filter(|v| v.is_finite() && *v > 0.0)?,
            },
            (None, Some(slot), None, Some(value)) => SplitRule::Pixels {
                slot: side(slot)?,
                px: value
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .filter(|v| *v > 0)?,
            },
            _ => return None,
        };
        Some(Self { rule, fill })
    }

    pub fn body(self) -> Value {
        let mut body = serde_json::json!(self.rule);
        body["layout"] = serde_json::json!("split");
        body["fill"] = serde_json::json!(self.fill);
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_rules_keep_their_exact_json() {
        let slot = SplitSide::Right;
        for (rule, expected) in [
            (
                SplitRule::Fraction { fraction: 0.333 },
                r#"{"fraction":0.333}"#,
            ),
            (
                SplitRule::Pixels { slot, px: 200 },
                r#"{"slot":"right","px":200}"#,
            ),
            (
                SplitRule::Aspect { slot, aspect: 1.5 },
                r#"{"slot":"right","aspect":1.5}"#,
            ),
            (
                SplitRule::Client { slot },
                r#"{"aspect":"client","slot":"right"}"#,
            ),
        ] {
            let encoded = serde_json::to_string(&rule).unwrap();
            assert_eq!(encoded, expected);
            let json = serde_json::from_str(&encoded).unwrap();
            assert_eq!(
                SplitSpec::parse(&json),
                Some(SplitSpec { rule, fill: false })
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TilingConfig {
    pub edge_tiling: bool,
    pub top_maximize: bool,
    pub corner_ratio: f64,
    pub side_band_px: f64,
    pub top_band_px: f64,
    pub shared_edge_dwell_ms: u64,
    pub preview_delay_ms: u64,
    pub preview_animation_ms: u64,
}

impl Default for TilingConfig {
    fn default() -> Self {
        Self {
            edge_tiling: true,
            top_maximize: true,
            corner_ratio: 0.25,
            side_band_px: 20.0,
            top_band_px: 5.0,
            shared_edge_dwell_ms: 250,
            preview_delay_ms: 0,
            preview_animation_ms: 180,
        }
    }
}

impl TilingConfig {
    pub const LEAVES: [&str; 8] = [
        "edge_tiling",
        "top_maximize",
        "corner_ratio",
        "side_band_px",
        "top_band_px",
        "shared_edge_dwell_ms",
        "preview_delay_ms",
        "preview_animation_ms",
    ];

    pub fn value(self, leaf: &str) -> Option<PropValue> {
        Some(match leaf {
            "edge_tiling" => PropValue::Bool(self.edge_tiling),
            "top_maximize" => PropValue::Bool(self.top_maximize),
            "corner_ratio" => PropValue::F64(self.corner_ratio),
            "side_band_px" => PropValue::F64(self.side_band_px),
            "top_band_px" => PropValue::F64(self.top_band_px),
            "shared_edge_dwell_ms" => PropValue::U64(self.shared_edge_dwell_ms),
            "preview_delay_ms" => PropValue::U64(self.preview_delay_ms),
            "preview_animation_ms" => PropValue::U64(self.preview_animation_ms),
            _ => return None,
        })
    }

    /// Validate before mutation, both at Bus admission and in the host.
    pub fn set(
        &mut self,
        path: &str,
        value: &Value,
    ) -> Result<(PropValue, PropValue), SetValidationError> {
        let leaf = path
            .strip_prefix("tiling.")
            .ok_or(SetValidationError::UnknownPath)?;
        let old = self.value(leaf).ok_or(SetValidationError::UnknownPath)?;
        let boolean = || {
            value
                .as_bool()
                .ok_or_else(|| invalid_value(path, "bool", "true|false"))
        };
        let integer = |min, max, range| {
            value
                .as_u64()
                .filter(|v| (min..=max).contains(v))
                .ok_or_else(|| invalid_value(path, "integer", range))
        };
        match leaf {
            "edge_tiling" => self.edge_tiling = boolean()?,
            "top_maximize" => self.top_maximize = boolean()?,
            "corner_ratio" => {
                self.corner_ratio = value
                    .as_f64()
                    .filter(|v| v.is_finite() && (0.05..=0.5).contains(v))
                    .ok_or_else(|| invalid_value(path, "finite number", "0.05..=0.5"))?
            }
            "side_band_px" | "top_band_px" => {
                let number = value
                    .as_f64()
                    .filter(|v| v.is_finite() && (1.0..=200.0).contains(v))
                    .ok_or_else(|| invalid_value(path, "finite number", "1..=200"))?;
                if leaf == "side_band_px" {
                    self.side_band_px = number;
                } else {
                    self.top_band_px = number;
                }
            }
            "shared_edge_dwell_ms" => self.shared_edge_dwell_ms = integer(0, 2000, "0..=2000")?,
            "preview_delay_ms" => self.preview_delay_ms = integer(0, 2000, "0..=2000")?,
            "preview_animation_ms" => self.preview_animation_ms = integer(0, 1000, "0..=1000")?,
            _ => unreachable!(),
        }
        Ok((old, self.value(leaf).expect("validated leaf")))
    }

    /// Older files use defaults; invalid individual saved leaves do too.
    pub fn from_saved(saved: &serde_json::Map<String, Value>) -> Self {
        let mut config = Self::default();
        for (leaf, value) in saved {
            let _ = config.set(&format!("tiling.{leaf}"), value);
        }
        config
    }
}
