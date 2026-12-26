// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The mirror role's Bus half (key space v2 §5.4, ruling F1).
//!
//! Topics are node-local, so one authority per machine pushes each revision
//! to every attached mirror by command (`settings.mirror.revision` to
//! `settingsd.<node>.bus`), and each mirror republishes the same topics on
//! its own node. [`Attached`] is the authority's table: who is attached,
//! what each last acknowledged, and the bounded retry per mirror. A mirror
//! that keeps failing is dropped and re-attaches itself on its own broker
//! reconnect event. No heartbeat: an attached mirror that hears nothing is
//! current.
//!
//! The attached nodes and their modes are kept beside the store in
//! `mirrors.json`, so an authority that restarts contacts them
//! at once instead of leaving them stale until their own next reconnect.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use settings::{Binding, Revision};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;

/// Consecutive failed pushes before a mirror is dropped. With the shared
/// backoff (250 ms doubling to 30 s) that is about a minute of trying.
pub const MAX_PUSH_FAILURES: u8 = 8;
/// One push waits this long for its acknowledgement.
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(5);
/// A forwarded write waits this long for the authority's receipt.
pub const FORWARD_TIMEOUT: Duration = Duration::from_secs(15);
/// At most this many forwarded writes wait for the authority at once; the
/// next is refused as busy, never queued. Each holds a body of at most
/// 64 KiB (the receive lane) while it waits: up to [`FORWARD_TIMEOUT`] for
/// the authority, then for the reply's send to the caller, which has no
/// timeout of its own (only a stuck socket write could hold it longer).
pub const MAX_FORWARDS: usize = 16;
/// At most this many mirrors attach to one authority: a machine has a few
/// desks, and an attach is refused beyond it.
pub const MAX_MIRRORS: usize = 16;

/// The bounded backoff shared with topic publication: 250 ms doubling,
/// at most 30 s.
pub fn backoff(failures: u8) -> Duration {
    let failures = failures.max(1);
    Duration::from_millis((250 * (1u64 << (failures - 1).min(7))).min(30_000))
}

/// The service name of settingsd on `node`.
pub fn address(node: &str) -> String {
    format!("settingsd.{node}.bus")
}

/// `settings.mirror.attach`: mirror → authority.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachRequest {
    pub binding: Binding,
    /// The mirror's node, where pushes go.
    pub node: String,
    /// The revision the mirror holds; behind the authority's, it is pushed
    /// at once.
    pub revision: Revision,
    /// Omitted by v1 mirrors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notices: bool,
}

/// The revision advertised by a cache-free push. Kept in a header so a v1
/// mirror can decode the unchanged body and give its usual "no record" reply.
pub const NOTICE_REVISION: &str = "settings-revision";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub incarnation: String,
    pub revision: Revision,
}

impl Notice {
    pub fn parse(header: &str) -> Option<Self> {
        let (incarnation, revision) = header.split_once('/')?;
        created(incarnation)?;
        Some(Self {
            incarnation: incarnation.into(),
            revision: Revision(revision.parse().ok()?),
        })
    }

    pub fn newer_than(&self, incarnation: &str, revision: Revision) -> bool {
        if self.incarnation == incarnation {
            self.revision > revision
        } else {
            supersedes((incarnation, revision), (&self.incarnation, self.revision))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Unknown,
    Full,
    Notice,
}

/// `settings.mirror.revision`: authority → mirror.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionPush {
    pub binding: Binding,
    /// The authority's node.
    pub authority: String,
    /// The authority's record as the mirror caches it, sealed under the
    /// authority's node: its values, revisions and pinned source, so the
    /// mirror's resolve, snapshot and topics are the authority's. Omitted
    /// on a `stopping` notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<crate::mirror::Cache>,
    /// The prefixes whose values changed since the mirror's revision; all
    /// of them on a first or catch-up push. Kept to §5.4's letter and logged
    /// by the mirror; the mirror itself publishes by content
    /// ([`crate::publication::Board`]), so it never relies on this list.
    pub changed: Vec<String>,
    /// The revision that last changed each topic, so the mirror's bodies
    /// equal the authority's.
    pub changed_at: BTreeMap<String, Revision>,
    /// The authority is stopping: the mirror marks itself stale until the
    /// next push. Sent once on a clean shutdown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
}

#[derive(Clone, Debug)]
struct Mirror {
    mode: Mode,
    /// The revision the mirror last acknowledged.
    acked: Option<Revision>,
    /// A push is in flight.
    busy: bool,
    failures: u8,
    retry_at: Option<Instant>,
    /// Known only from `mirrors.json`: neither attached nor acknowledged in
    /// this run. The file is a hint, not authority, so one failed push
    /// drops it.
    hinted: bool,
}

impl Mirror {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            acked: None,
            busy: false,
            failures: 0,
            retry_at: None,
            hinted: false,
        }
    }
}

/// The authority's attached mirrors.
#[derive(Debug, Default)]
pub struct Attached {
    mirrors: BTreeMap<String, Mirror>,
    file: Option<PathBuf>,
}

impl Attached {
    /// The table kept in `root`, with the nodes a previous run had attached
    /// (each to be pushed at once). An unreadable file is an empty table.
    pub fn load(root: &Path) -> Self {
        let file = root.join("mirrors.json");
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Modes(BTreeMap<String, Mode>),
            Nodes(Vec<String>),
        }
        let nodes = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
            .map(|saved| match saved {
                Saved::Modes(modes) => modes,
                Saved::Nodes(nodes) => nodes
                    .into_iter()
                    .map(|node| (node, Mode::Unknown))
                    .collect(),
            })
            .unwrap_or_default();
        Self {
            mirrors: nodes
                .into_iter()
                .filter(|(node, _)| valid_node(node))
                .take(MAX_MIRRORS)
                .map(|(node, mode)| {
                    let mut mirror = Mirror::new(mode);
                    mirror.hinted = true;
                    (node, mirror)
                })
                .collect(),
            file: Some(file),
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let modes: BTreeMap<_, _> = self
            .mirrors
            .iter()
            .map(|(node, m)| (node, m.mode))
            .collect();
        let tmp = file.with_extension("json.tmp");
        let result = serde_json::to_vec(&modes)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(&tmp, bytes))
            .and_then(|()| std::fs::rename(&tmp, file));
        if let Err(error) = result {
            tracing::warn!(%error, "mirror list not saved; a restart pushes only to re-attached mirrors");
        }
    }

    /// Attach (or re-attach) `node`, to which the current `revision` is
    /// being returned in this exchange. False when the
    /// table is full and `node` is new, or `node` is not a node name.
    pub fn attach(&mut self, node: &str, revision: Revision, mode: Mode) -> bool {
        let fresh = !self.mirrors.contains_key(node);
        if !valid_node(node) || (fresh && self.mirrors.len() >= MAX_MIRRORS) {
            return false;
        }
        let entry = self
            .mirrors
            .entry(node.to_owned())
            .or_insert_with(|| Mirror::new(mode));
        let save = fresh || entry.mode != mode;
        entry.mode = mode;
        entry.acked = Some(revision);
        entry.failures = 0;
        entry.retry_at = None;
        entry.hinted = false;
        if save {
            self.save();
        }
        true
    }

    pub fn nodes(&self) -> Vec<String> {
        self.mirrors.keys().cloned().collect()
    }

    /// Every mirror needs `current` again (an authority (re)connect).
    pub fn forget_acks(&mut self) {
        for mirror in self.mirrors.values_mut() {
            mirror.acked = None;
            mirror.failures = 0;
            mirror.retry_at = None;
        }
    }

    /// The mirrors to push `current` to now: behind it, idle, and not
    /// waiting out a backoff. Each returned is marked busy.
    pub fn due(
        &mut self,
        current: Revision,
        now: Instant,
    ) -> Vec<(String, Option<Revision>, Mode)> {
        let mut out = Vec::new();
        for (node, mirror) in &mut self.mirrors {
            if mirror.busy || mirror.acked == Some(current) {
                continue;
            }
            if mirror.retry_at.is_some_and(|at| at > now) {
                continue;
            }
            mirror.busy = true;
            mirror.retry_at = None;
            out.push((node.clone(), mirror.acked, mirror.mode));
        }
        out
    }

    /// Only the reply of a v1 mirror to an unknown-mode notice permits a
    /// full push. A concurrent attach takes precedence.
    ///
    /// The mirror has just answered, so it exists: an entry loaded from
    /// `mirrors.json` stops being a hint, and the full push that follows
    /// gets the normal bounded retry instead of being dropped on its first
    /// failure.
    pub fn legacy_refusal(&mut self, node: &str) {
        if let Some(mirror) = self.mirrors.get_mut(node) {
            mirror.busy = false;
            mirror.hinted = false;
            mirror.failures = 0;
            mirror.retry_at = None;
            if mirror.mode == Mode::Unknown {
                mirror.mode = Mode::Full;
                self.save();
            }
        }
    }

    pub fn accepted_notice(&mut self, node: &str) {
        if let Some(mirror) = self.mirrors.get_mut(node)
            && mirror.mode == Mode::Unknown
        {
            mirror.mode = Mode::Notice;
            self.save();
        }
    }

    /// The outcome of one push. A mirror failing [`MAX_PUSH_FAILURES`]
    /// times in a row is dropped, and one known only from `mirrors.json` on
    /// its first failure; returns true when it was.
    pub fn finished(&mut self, node: &str, revision: Revision, ok: bool, now: Instant) -> bool {
        let Some(mirror) = self.mirrors.get_mut(node) else {
            return false;
        };
        mirror.busy = false;
        if mirror.acked.is_some_and(|acked| acked >= revision) {
            return false;
        }
        if ok {
            mirror.acked = Some(revision);
            mirror.failures = 0;
            mirror.retry_at = None;
            mirror.hinted = false;
            return false;
        }
        mirror.failures = mirror.failures.saturating_add(1);
        if mirror.hinted || mirror.failures >= MAX_PUSH_FAILURES {
            self.mirrors.remove(node);
            self.save();
            return true;
        }
        mirror.retry_at = Some(now + backoff(mirror.failures));
        false
    }

    /// When the next backoff ends, if any mirror is waiting one out.
    pub fn next_retry(&self) -> Option<Instant> {
        self.mirrors.values().filter_map(|m| m.retry_at).min()
    }

    pub fn status(&self) -> Value {
        self.mirrors
            .iter()
            .map(|(node, m)| {
                (
                    node.clone(),
                    json!({"revision": m.acked, "failures": m.failures, "mode": m.mode}),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

/// A node name as the Bus addresses it.
pub fn valid_node(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 63
        && node
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The node and service from the verified Bus caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sender<'a> {
    pub node: Option<&'a str>,
    pub service: Option<&'a str>,
}

impl<'a> Sender<'a> {
    /// A push or stop notice: from the configured authority's node, and from
    /// its settingsd wherever the broker names the service.
    pub fn is_authority(&self, node: &str) -> bool {
        self.node == Some(node) && self.service.is_none_or(|s| s == "settingsd")
    }

    /// An attach: only from the node it names (the first fetch is anonymous,
    /// so the service is not required).
    pub fn is_node(&self, node: &str) -> bool {
        self.node == Some(node)
    }
}

/// What the authority itself says of a pushed record, asked at its own
/// `settingsd.<node>.bus` (only the registered settingsd answers there): a
/// push is taken only when the authority holds exactly that record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirmation {
    /// Same incarnation, revision and record digest.
    Holds,
    /// The authority is already past it: a newer push follows.
    Behind,
    /// Not the authority's record (forged, or of another incarnation).
    Refused(String),
    /// The authority did not answer.
    Unreachable,
}

/// Compare the authority's `settings.status` answer (rc and body) with the
/// pushed record.
pub fn confirm(reply: Option<(u8, &str)>, cache: &crate::mirror::Cache) -> Confirmation {
    let Some((rc, body)) = reply else {
        return Confirmation::Unreachable;
    };
    let status: Value = match serde_json::from_str(body) {
        Ok(status) if rc == 0 => status,
        _ => return Confirmation::Unreachable,
    };
    let revision = serde_json::from_value::<Revision>(status["revision"].clone()).ok();
    if status["incarnation"] != cache.incarnation.as_str() {
        return Confirmation::Refused("incarnation".into());
    }
    match revision {
        Some(revision) if revision > cache.revision => Confirmation::Behind,
        Some(revision) if revision == cache.revision => {
            if status["mirror_digest"] == cache.content_digest.as_str() {
                Confirmation::Holds
            } else {
                Confirmation::Refused("record digest".into())
            }
        }
        _ => Confirmation::Refused("revision".into()),
    }
}

/// The refusal of a mirror command from the wrong sender.
pub fn wrong_sender(sender: &Sender, expected: &str) -> Value {
    json!({"status": "wrong_sender", "expected": expected,
        "node": sender.node, "service": sender.service})
}

/// The creation time of an incarnation (a UUIDv7), for ordering two of them.
fn created(incarnation: &str) -> Option<(u64, u32)> {
    uuid::Uuid::parse_str(incarnation)
        .ok()?
        .get_timestamp()
        .map(|t| t.to_unix())
}

/// Whether a mirror holding `(incarnation, revision)` takes a record at
/// `(next_incarnation, next_revision)`: a later revision of the same
/// incarnation, or any revision of a later incarnation (a re-initialised
/// authority). Never an older incarnation, and never one whose time cannot
/// be read.
pub fn supersedes(held: (&str, Revision), next: (&str, Revision)) -> bool {
    if held.0 == next.0 {
        return next.1 >= held.1;
    }
    match (created(held.0), created(next.0)) {
        (Some(held), Some(next)) => next > held,
        _ => false,
    }
}

/// The refusal for a write a mirror cannot forward.
pub fn unreachable(node: &str) -> Value {
    json!({"status": "authority_unreachable", "node": node,
        "message": format!("The settings authority on {node} cannot be reached; writes resume when it is back")})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_behind_mirror_is_pushed_once_and_a_failing_one_backs_off_then_drops() {
        let mut table = Attached::default();
        let now = Instant::now();
        table.attach("beta", Revision(3), Mode::Full);
        assert!(table.due(Revision(3), now).is_empty(), "current: no push");
        assert_eq!(
            table.due(Revision(4), now),
            [("beta".to_owned(), Some(Revision(3)), Mode::Full)]
        );
        assert!(table.due(Revision(4), now).is_empty(), "one in flight");
        assert!(!table.finished("beta", Revision(4), false, now));
        assert!(table.due(Revision(4), now).is_empty(), "backing off");
        let at = table.next_retry().unwrap();
        assert_eq!(table.due(Revision(4), at).len(), 1);
        for _ in 1..MAX_PUSH_FAILURES - 1 {
            assert!(!table.finished("beta", Revision(4), false, now));
            let at = table.next_retry().unwrap();
            assert!(at <= now + Duration::from_secs(30));
            assert_eq!(table.due(Revision(4), at).len(), 1);
        }
        assert!(table.finished("beta", Revision(4), false, now), "dropped");
        assert!(table.nodes().is_empty());
        assert!(table.next_retry().is_none(), "no idle work");
    }

    #[test]
    fn success_acknowledges_and_reconnect_pushes_everyone_again() {
        let mut table = Attached::default();
        let now = Instant::now();
        table.attach("gamma", Revision(1), Mode::Full);
        table.attach("beta", Revision(1), Mode::Full);
        assert_eq!(table.due(Revision(2), now).len(), 2);
        table.finished("gamma", Revision(2), true, now);
        table.finished("beta", Revision(2), true, now);
        assert!(table.due(Revision(2), now).is_empty());
        table.forget_acks();
        assert_eq!(table.due(Revision(2), now).len(), 2);
    }

    #[test]
    fn a_stale_entry_in_the_file_costs_one_failed_push_then_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut table = Attached::load(dir.path());
        table.attach("gamma", Revision(2), Mode::Full);
        table.attach("delta", Revision(2), Mode::Full);
        // A restart: both are hints until they acknowledge.
        let mut again = Attached::load(dir.path());
        let now = Instant::now();
        assert_eq!(again.due(Revision(2), now).len(), 2);
        assert!(
            again.finished("gamma", Revision(2), false, now),
            "gone after one failure"
        );
        assert!(!again.finished("delta", Revision(2), true, now));
        assert_eq!(again.nodes(), ["delta"]);
        assert!(
            again.next_retry().is_none(),
            "no retry is left for the stale entry"
        );
        assert_eq!(
            Attached::load(dir.path()).nodes(),
            ["delta"],
            "and the file forgets it"
        );
        // Acknowledged once, the mirror has the normal bounded retry.
        assert_eq!(again.due(Revision(3), now).len(), 1);
        assert!(!again.finished("delta", Revision(3), false, now));
        assert_eq!(again.nodes(), ["delta"]);
    }

    #[test]
    fn an_old_list_entry_that_refuses_the_notice_keeps_the_bounded_retry() {
        let dir = tempfile::tempdir().unwrap();
        // A plain node list, as a v1 authority wrote it.
        std::fs::write(dir.path().join("mirrors.json"), br#"["beta"]"#).unwrap();
        let mut table = Attached::load(dir.path());
        let now = Instant::now();
        assert_eq!(
            table.due(Revision(2), now),
            [("beta".to_owned(), None, Mode::Unknown)],
            "a notice first"
        );
        // The v1 mirror's exact refusal: it exists, and wants full pushes.
        table.legacy_refusal("beta");
        assert_eq!(
            table.due(Revision(2), now),
            [("beta".to_owned(), None, Mode::Full)]
        );
        // One transient failure of the full push is retried, not dropped.
        assert!(
            !table.finished("beta", Revision(2), false, now),
            "the answered mirror is no longer a hint"
        );
        assert_eq!(table.nodes(), ["beta"]);
        let at = table.next_retry().expect("backing off");
        assert_eq!(
            table.due(Revision(2), at),
            [("beta".to_owned(), None, Mode::Full)]
        );
        assert!(!table.finished("beta", Revision(2), true, at));
        assert!(table.due(Revision(2), at).is_empty());
        assert_eq!(
            Attached::load(dir.path()).status()["beta"]["mode"],
            "full",
            "the mode is kept"
        );
    }

    #[test]
    fn the_sender_is_the_verified_node_and_service() {
        let stamped = Sender {
            node: Some("alpha"),
            service: Some("settingsd"),
        };
        assert!(stamped.is_authority("alpha"));
        assert!(!stamped.is_authority("beta"));
        let bridged = Sender {
            node: Some("alpha"),
            service: None,
        };
        assert!(
            bridged.is_authority("alpha"),
            "the service is unknown on this path"
        );
        let other = Sender {
            node: Some("alpha"),
            service: Some("observer"),
        };
        assert!(
            !other.is_authority("alpha"),
            "a stamped service that is not settingsd"
        );
        let local = Sender {
            node: None,
            service: None,
        };
        assert!(!local.is_authority("alpha") && !local.is_node("alpha"));
    }

    #[test]
    fn a_push_is_taken_only_when_the_authority_holds_exactly_that_record() {
        let cache = crate::mirror::Cache {
            schema: 1,
            format: crate::store::FORMAT,
            registry_version: settings::registry::REGISTRY_VERSION,
            interpretation_revision: design::INTERPRETATION_REVISION,
            effective_map: Default::default(),
            binding: Binding {
                instance: "alpha".into(),
                profile: "default".into(),
            },
            authority: "alpha".into(),
            incarnation: "inc".into(),
            revision: Revision(4),
            design_revision: Revision(2),
            values: Default::default(),
            embedded_source: String::new(),
            effective_digest: "e".into(),
            content_digest: "c".into(),
        };
        let status = |inc: &str, rev: &str, digest: &str| {
            json!({"incarnation": inc, "revision": rev, "mirror_digest": digest}).to_string()
        };
        let holds = status("inc", "4", "c");
        assert_eq!(confirm(Some((0, &holds)), &cache), Confirmation::Holds);
        let past = status("inc", "5", "x");
        assert_eq!(confirm(Some((0, &past)), &cache), Confirmation::Behind);
        for forged in [
            status("inc", "4", "x"),
            status("inc", "3", "c"),
            status("other", "4", "c"),
        ] {
            assert!(
                matches!(
                    confirm(Some((0, &forged)), &cache),
                    Confirmation::Refused(_)
                ),
                "{forged}"
            );
        }
        assert_eq!(confirm(None, &cache), Confirmation::Unreachable);
        assert_eq!(confirm(Some((10, "{}")), &cache), Confirmation::Unreachable);
    }

    #[test]
    fn the_attached_set_is_capped_and_names_only_nodes() {
        let mut table = Attached::default();
        for i in 0..MAX_MIRRORS {
            assert!(table.attach(&format!("node-{i}"), Revision(1), Mode::Full));
        }
        assert!(
            !table.attach("one-too-many", Revision(1), Mode::Full),
            "full"
        );
        assert!(
            table.attach("node-0", Revision(2), Mode::Full),
            "a re-attach still fits"
        );
        assert!(!Attached::default().attach("Not A Node", Revision(1), Mode::Full));
        assert!(!Attached::default().attach("", Revision(1), Mode::Full));
    }

    #[test]
    fn only_a_later_record_supersedes() {
        let old = uuid::Uuid::now_v7().to_string();
        std::thread::sleep(Duration::from_millis(2));
        let new = uuid::Uuid::now_v7().to_string();
        assert!(supersedes((&old, Revision(5)), (&old, Revision(6))));
        assert!(supersedes((&old, Revision(5)), (&old, Revision(5))));
        assert!(!supersedes((&old, Revision(5)), (&old, Revision(4))));
        // A re-initialised authority starts low: it still wins.
        assert!(supersedes((&old, Revision(900)), (&new, Revision(1))));
        assert!(
            !supersedes((&new, Revision(1)), (&old, Revision(900))),
            "never older"
        );
        assert!(!supersedes(
            (&old, Revision(1)),
            ("not-a-uuid", Revision(9))
        ));
    }

    #[test]
    fn the_table_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut table = Attached::load(dir.path());
        table.attach("delta", Revision(7), Mode::Full);
        let again = Attached::load(dir.path());
        assert_eq!(again.nodes(), ["delta"]);
        let mut again = again;
        assert_eq!(
            again.due(Revision(7), Instant::now()),
            [("delta".to_owned(), None, Mode::Full)],
            "pushed at once after a restart"
        );
    }
}
