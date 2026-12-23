// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded framing and classification for successive pw-dump --monitor arrays.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
};

const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_OBJECTS: usize = 4096;

#[derive(Default)]
pub(super) struct Monitor {
    frame: Vec<u8>,
    depth: usize,
    quoted: bool,
    escaped: bool,
    discarding: bool,
    objects: BTreeMap<u64, (&'static str, u64)>,
    defaults: BTreeMap<(u64, String), u64>,
}

impl Monitor {
    /// A frame can span any number of reads. Oversize frames are discarded
    /// through their closing bracket, then the next frame resynchronises.
    pub(super) fn push(
        &mut self,
        bytes: &[u8],
        facilities: &[String],
    ) -> (Vec<(String, Value)>, bool) {
        let mut changes = BTreeMap::new();
        let mut overflow = false;
        for &b in bytes {
            if self.depth == 0 {
                if b != b'[' {
                    continue;
                }
                self.depth = 1;
                self.frame.clear();
                self.frame.push(b);
                self.discarding = false;
                continue;
            }
            if !self.discarding {
                if self.frame.len() == MAX_FRAME {
                    self.frame.clear();
                    self.discarding = true;
                    overflow = true;
                } else {
                    self.frame.push(b);
                }
            }
            if self.quoted {
                if self.escaped {
                    self.escaped = false;
                } else if b == b'\\' {
                    self.escaped = true;
                } else if b == b'"' {
                    self.quoted = false;
                }
            } else {
                match b {
                    b'"' => self.quoted = true,
                    b'[' | b'{' => self.depth += 1,
                    b']' | b'}' => self.depth -= 1,
                    _ => (),
                }
            }
            if self.depth == 0 && !self.discarding {
                if let Ok(Value::Array(objects)) = serde_json::from_slice(&self.frame) {
                    for object in objects {
                        if let Some((key, value)) = self.change(&object, facilities, &mut overflow)
                            && !super::keeps_new(changes.get(&key), &value)
                        {
                            changes.insert(key, value);
                        }
                    }
                } else {
                    overflow = true;
                }
                self.frame.clear();
            }
        }
        (changes.into_iter().collect(), overflow)
    }

    fn change(
        &mut self,
        object: &Value,
        facilities: &[String],
        overflow: &mut bool,
    ) -> Option<(String, Value)> {
        let id = object["id"].as_u64()?;
        let removed = object.get("info").is_some_and(Value::is_null);
        let (facility, kind) = if removed {
            self.defaults.retain(|(object_id, _), _| *object_id != id);
            (self.objects.remove(&id)?.0, "remove")
        } else {
            let facility = facility(object)?;
            if !facilities.iter().any(|f| f == facility) {
                return None;
            }
            // change-mask describes this delivery, not the state. Repeated
            // full objects and irrelevant parameter notifications are silent.
            let state = match facility {
                "server" => {
                    // Monitor metadata is a delta, unlike its node objects.
                    // Configured defaults are policy inputs; only effective
                    // audio defaults change Pulse's server facility.
                    let mut relevant = false;
                    for entry in object["metadata"].as_array()? {
                        let key = entry["key"].as_str().unwrap_or_default();
                        if matches!(key, "default.audio.sink" | "default.audio.source") {
                            if !self.objects.contains_key(&id) && self.objects.len() >= MAX_OBJECTS
                            {
                                *overflow = true;
                                return None;
                            }
                            relevant = true;
                            self.defaults
                                .insert((id, key.to_owned()), fingerprint(&entry["value"]));
                        }
                    }
                    if !relevant {
                        return None;
                    }
                    json!([
                        self.defaults.get(&(id, "default.audio.sink".into())),
                        self.defaults.get(&(id, "default.audio.source".into()))
                    ])
                }
                "sink" | "source" | "sink-input" | "source-output" => json!({
                    "props": object["info"]["props"],
                    "state": object["info"]["state"],
                    "controls": object["info"]["params"]["Props"],
                }),
                _ => {
                    let mut info = object["info"].clone();
                    if let Some(info) = info.as_object_mut() {
                        info.remove("change-mask");
                    }
                    info
                }
            };
            let fingerprint = fingerprint(&state);
            if self.objects.get(&id) == Some(&(facility, fingerprint)) {
                return None;
            }
            let kind = if self.objects.contains_key(&id) {
                "change"
            } else {
                "new"
            };
            if self.objects.len() >= MAX_OBJECTS && !self.objects.contains_key(&id) {
                *overflow = true;
                return None;
            }
            self.objects.insert(id, (facility, fingerprint));
            (facility, kind)
        };
        let index = if facility == "server" { None } else { Some(id) };
        let key = index.map_or_else(|| facility.to_owned(), |i| format!("{facility}#{i}"));
        Some((key, json!({"facility":facility,"kind":kind,"index":index})))
    }
}

fn fingerprint(value: &Value) -> u64 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    value.to_string().hash(&mut hash);
    hash.finish()
}

fn facility(object: &Value) -> Option<&'static str> {
    match object["type"].as_str()? {
        "PipeWire:Interface:Node" => match object["info"]["props"]["media.class"].as_str()? {
            "Audio/Sink" => Some("sink"),
            "Audio/Source" | "Audio/Source/Virtual" => Some("source"),
            "Stream/Output/Audio" => Some("sink-input"),
            "Stream/Input/Audio" => Some("source-output"),
            _ => None,
        },
        "PipeWire:Interface:Device" if object["info"]["props"]["media.class"] == "Audio/Device" => {
            Some("card")
        }
        "PipeWire:Interface:Metadata" if object["props"]["metadata.name"] == "default" => {
            Some("server")
        }
        "PipeWire:Interface:Client" => Some("client"),
        "PipeWire:Interface:Module" => Some("module"),
        // Pulse's sample-cache has no native PipeWire object. Keep accepting
        // the facility option; no synthetic sample-cache events are emitted.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn node(volume: f64) -> Value {
        json!({"id":5,"type":"PipeWire:Interface:Node","info":{
            "props":{"media.class":"Audio/Sink","node.name":"quoted ] \\\" name"},
            "params":{"Props":[{"channelVolumes":[volume,volume],"mute":false}]}}})
    }
    #[test]
    fn split_arrays_deduplicate_and_remember_removals() {
        let mut m = Monitor::default();
        let f = vec!["sink".into()];
        let bytes = serde_json::to_vec(&vec![node(0.4)]).unwrap();
        let mut seen = Vec::new();
        for b in &bytes {
            seen.extend(m.push(&[*b], &f).0);
        }
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1["kind"], "new");
        assert!(m.push(&bytes, &f).0.is_empty());
        let changed = serde_json::to_vec(&vec![node(0.5), node(0.5)]).unwrap();
        assert_eq!(m.push(&changed, &f).0.len(), 1);
        let removal = m.push(br#"[{"id":5,"info":null}]"#, &f).0;
        assert_eq!(
            removal[0].1,
            json!({"facility":"sink","kind":"remove","index":5})
        );
        assert!(m.push(br#"[{"id":5,"info":null}]"#, &f).0.is_empty());
    }
    #[test]
    fn a_new_object_that_changes_at_once_is_still_new() {
        let mut m = Monitor::default();
        let f = vec!["sink".into()];
        let kinds = |m: &mut Monitor, objects: Value| -> Vec<Value> {
            let (changes, overflow) = m.push(objects.to_string().as_bytes(), &f);
            assert!(!overflow);
            changes
                .into_iter()
                .map(|(_, v)| v["kind"].clone())
                .collect()
        };
        let gone = json!({"id":5,"info":null});
        assert_eq!(kinds(&mut m, json!([node(0.4), node(0.5)])), ["new"]);
        assert_eq!(kinds(&mut m, json!([node(0.6)])), ["change"]);
        // PipeWire gives a freed id to the next object.
        assert_eq!(kinds(&mut m, json!([gone, node(0.4), node(0.5)])), ["new"]);
        assert_eq!(kinds(&mut m, json!([node(0.6), gone])), ["remove"]);
    }
    #[test]
    fn overflow_resynchronises_and_filters_churn() {
        let mut m = Monitor::default();
        let f = vec!["sink".into()];
        let mut bytes = vec![b' '; MAX_FRAME + 10];
        bytes[0] = b'[';
        bytes.push(b']');
        bytes.extend(serde_json::to_vec(&vec![node(0.4)]).unwrap());
        let (changes, overflow) = m.push(&bytes, &f);
        assert!(overflow);
        assert_eq!(changes.len(), 1);
        assert!(m.push(br#"[{"id":10,"type":"PipeWire:Interface:Client","info":{"props":{}}},{"id":10,"info":null}]"#,&f).0.is_empty());
        assert_eq!(m.objects.len(), 1);
    }
    #[test]
    fn defaults_and_stream_facilities() {
        let mut m = Monitor::default();
        let f = ["server", "card", "sink-input", "source-output"].map(str::to_owned);
        let objects = json!([
            {"id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"key":"default.audio.sink","value":{"name":"virtual"}}]},
            {"id":3,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Stream/Output/Audio"}}},
            {"id":4,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Stream/Input/Audio"}}},
            {"id":6,"type":"PipeWire:Interface:Device","info":{"props":{"media.class":"Audio/Device"}}}
        ]);
        let (changes, overflow) = m.push(objects.to_string().as_bytes(), &f);
        assert!(!overflow);
        assert_eq!(changes.len(), 4);
        assert!(
            changes
                .iter()
                .any(|(_, v)| v["facility"] == "server" && v["index"].is_null())
        );
        let irrelevant = json!([{ "id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
            "metadata":[{"key":"default.configured.audio.sink","value":{"name":"virtual"}}]}]);
        assert!(m.push(irrelevant.to_string().as_bytes(), &f).0.is_empty());
        let repeated = json!([{ "id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
            "metadata":[{"key":"default.audio.sink","value":{"name":"virtual"}}]}]);
        assert!(m.push(repeated.to_string().as_bytes(), &f).0.is_empty());
    }
}
