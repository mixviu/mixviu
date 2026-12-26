// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Event-driven follower for an immutable binding and a set of exact keys.
use crate::consumer::{NEXT_CONSUMER, WorkKind};
use crate::{ApplyRequest, Binding, Diagnostic, ReadRequest, Revision, View, registry, topics};
use serde::Deserialize;
use std::sync::atomic::Ordering;

const BUFFER_LIMIT: usize = 64;
pub const LIFECYCLE_TOPIC: &str = "noded.props.changed";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedWork {
    pub(crate) generation: u64,
    owner: u64,
    ticket: u64,
    kind: WorkKind,
    request: ReadRequest,
}

impl ScopedWork {
    pub fn kind(&self) -> WorkKind {
        self.kind
    }

    pub fn request(&self) -> &ReadRequest {
        &self.request
    }

    pub fn delta_topic(&self) -> String {
        topics::delta_topic(&self.request.binding.profile)
    }
}

#[derive(Debug, Deserialize)]
pub struct ScopedRead {
    pub status: String,
    pub binding: Binding,
    pub incarnation: String,
    pub revision: Revision,
    pub values: registry::Values,
    #[serde(default)]
    pub recovering: bool,
    #[serde(default)]
    pub stale: bool,
}

pub struct ScopedFollower {
    binding: Binding,
    owner: u64,
    keys: Vec<String>,
    generation: Option<u64>,
    ticket: u64,
    subscribed: bool,
    work: Option<ScopedWork>,
    buffered: Vec<topics::DeltaBody>,
    gap: bool,
    // Ticket active when the registration arrived. An unsuccessful read
    // retains it, and only newer evidence can request another retry.
    registration_pending: Option<u64>,
    current: Option<ScopedRead>,
}

impl ScopedFollower {
    pub fn for_session(keys: Vec<String>) -> Result<Self, Diagnostic> {
        Self::new(crate::session::binding()?, keys)
    }

    pub fn new(binding: Binding, mut keys: Vec<String>) -> Result<Self, Diagnostic> {
        binding.validate()?;
        keys.sort();
        keys.dedup();
        if keys.is_empty() || keys.len() > registry::MAX_BATCH {
            return Err(Diagnostic::new(
                "invalid_scope",
                "keys",
                "Select 1–64 settings keys",
            ));
        }
        for path in &keys {
            let def = registry::lookup(path)?.def;
            if def.is_live() {
                return Err(registry::live_refusal(def, path));
            }
        }
        Ok(Self {
            binding,
            owner: NEXT_CONSUMER.fetch_add(1, Ordering::Relaxed),
            keys,
            generation: None,
            ticket: 0,
            subscribed: false,
            work: None,
            buffered: Vec::new(),
            gap: false,
            registration_pending: None,
            current: None,
        })
    }

    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    pub fn read_request(&self) -> ReadRequest {
        ReadRequest {
            binding: self.binding.clone(),
            view: View::Values,
            prefix: None,
            prefixes: None,
            keys: Some(self.keys.clone()),
        }
    }

    pub fn current(&self) -> Option<&ScopedRead> {
        self.current.as_ref()
    }

    fn issue(&mut self, kind: WorkKind) -> Option<ScopedWork> {
        self.ticket += 1;
        let work = ScopedWork {
            generation: self.generation?,
            owner: self.owner,
            ticket: self.ticket,
            kind,
            request: self.read_request(),
        };
        self.work = Some(work.clone());
        Some(work)
    }

    pub fn connected(&mut self, generation: u64) -> Option<ScopedWork> {
        if self.generation == Some(generation) {
            return None;
        }
        self.disconnected();
        self.generation = Some(generation);
        self.issue(WorkKind::Subscribe)
    }

    pub fn disconnected(&mut self) {
        self.generation = None;
        self.subscribed = false;
        self.work = None;
        self.current = None;
        self.buffered.clear();
        self.gap = false;
        self.registration_pending = None;
    }

    /// Invalidate the current fence on a settingsd registration. Events
    /// received during the same work coalesce into one follow-up read.
    pub fn registered(&mut self, generation: u64) -> Option<ScopedWork> {
        if self.generation != Some(generation) {
            return None;
        }
        self.current = None;
        self.registration_pending = Some(self.ticket);
        if self.work.is_some() {
            return None;
        }
        let kind = if self.subscribed {
            WorkKind::Read
        } else {
            WorkKind::Subscribe
        };
        self.issue(kind)
    }

    pub fn subscribed(&mut self, work: &ScopedWork, ok: bool) -> Option<ScopedWork> {
        if self.work.as_ref() != Some(work) || work.kind != WorkKind::Subscribe {
            return None;
        }
        self.work = None;
        self.subscribed = ok;
        self.gap = false;
        self.buffered.clear();
        let registered = self.registration_pending == Some(work.ticket);
        if ok {
            self.issue(WorkKind::Read)
        } else {
            registered
                .then(|| self.issue(WorkKind::Subscribe))
                .flatten()
        }
    }

    /// Called for an owner-verified broker drop marker.
    pub fn lost(&mut self, generation: u64) -> Option<ScopedWork> {
        if self.generation != Some(generation) {
            return None;
        }
        self.current = None;
        if self.work.is_some() {
            self.gap = true;
            self.buffered.clear();
            return None;
        }
        self.subscribed
            .then(|| self.issue(WorkKind::Read))
            .flatten()
    }

    /// Feed the ordered, owner-verified stream while subscription or read is
    /// in flight too. An unrelated edit still advances the write fence.
    pub fn delta(&mut self, generation: u64, delta: topics::DeltaBody) -> Option<ScopedWork> {
        if self.generation != Some(generation) || delta.binding != self.binding {
            return None;
        }
        if self.work.is_some() {
            if self.buffered.len() == BUFFER_LIMIT {
                return self.lost(generation);
            }
            self.buffered.push(delta);
            return None;
        }
        // With no current read, only a lifecycle/repair fence wakes a failed
        // bootstrap. Ordinary edits cannot bootstrap it.
        if self.current.is_none() && delta.prev != delta.revision {
            return None;
        }
        if self.advance(delta) {
            None
        } else {
            self.lost(generation)
        }
    }

    fn advance(&mut self, delta: topics::DeltaBody) -> bool {
        let Some(current) = &mut self.current else {
            return false;
        };
        if delta.schema != 1 || delta.incarnation != current.incarnation {
            return false;
        }
        if delta.prev >= delta.revision {
            return false;
        }
        if delta.revision <= current.revision {
            return true;
        }
        if delta.prev != current.revision {
            return false;
        }
        current.revision = delta.revision;
        for (key, value) in delta.changed {
            if self.keys.binary_search(&key).is_ok() {
                current.values.insert(key, value);
            }
        }
        true
    }

    pub fn answered(&mut self, work: &ScopedWork, read: Option<ScopedRead>) -> Option<ScopedWork> {
        if self.work.as_ref() != Some(work) || work.kind != WorkKind::Read {
            return None;
        }
        self.work = None;
        self.current = read.filter(|reply| {
            reply.status == "current"
                && reply.binding == self.binding
                && !reply.incarnation.is_empty()
                && !reply.recovering
                && !reply.stale
                && reply.values.keys().eq(&self.keys)
        });
        let buffered = std::mem::take(&mut self.buffered);
        let gap = std::mem::take(&mut self.gap);
        let registered = self.registration_pending == Some(work.ticket);
        if self.current.is_some() && !registered {
            self.registration_pending = None;
        }
        let repair = if self.current.is_some() {
            gap || registered || !buffered.into_iter().all(|delta| self.advance(delta))
        } else {
            gap || registered
                || buffered
                    .into_iter()
                    .any(|delta| delta.prev == delta.revision)
        };
        if repair {
            self.current = None;
            self.issue(WorkKind::Read)
        } else {
            None
        }
    }

    pub fn apply(
        &self,
        operation_id: String,
        changes: registry::Values,
        reset: Vec<String>,
    ) -> Result<ApplyRequest, Diagnostic> {
        let current = self.current.as_ref().ok_or_else(|| {
            Diagnostic::new(
                "settings_not_ready",
                "binding",
                "Retry after settingsd confirms this scope",
            )
        })?;
        if changes
            .keys()
            .chain(&reset)
            .any(|key| self.keys.binary_search(key).is_err())
        {
            return Err(Diagnostic::new(
                "outside_scope",
                "keys",
                "Read the affected keys before editing them",
            ));
        }
        Ok(ApplyRequest {
            binding: self.binding.clone(),
            expected_incarnation: current.incarnation.clone(),
            expected_revision: current.revision,
            operation_id,
            changes,
            reset,
            request_digest: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn binding(profile: &str) -> Binding {
        Binding {
            instance: "example".into(),
            profile: profile.into(),
        }
    }

    fn read(profile: &str, incarnation: &str, revision: u64, gaps: u32) -> ScopedRead {
        serde_json::from_value(json!({
            "status":"current","binding":binding(profile),"incarnation":incarnation,
            "revision":Revision(revision),"values":{"window.gaps":gaps}
        }))
        .unwrap()
    }

    fn delta(profile: &str, incarnation: &str, prev: u64, revision: u64) -> topics::DeltaBody {
        serde_json::from_value(json!({
            "schema":1,"binding":binding(profile),"incarnation":incarnation,
            "prev":Revision(prev),"revision":Revision(revision),"changed":{"window.gaps":12},"resolved":{}
        })).unwrap()
    }

    #[test]
    fn subscribe_then_read_buffers_the_matching_stream_and_repairs_a_gap() {
        let mut follower =
            ScopedFollower::new(binding("default"), vec!["window.gaps".into()]).unwrap();
        let subscription = follower.connected(1).unwrap();
        assert_eq!(subscription.kind(), WorkKind::Subscribe);
        assert!(
            follower
                .apply("early".into(), Default::default(), Vec::new())
                .is_err()
        );
        let initial = follower.subscribed(&subscription, true).unwrap();
        let scope = serde_json::to_value(follower.read_request()).unwrap();
        assert_eq!(scope["keys"], json!(["window.gaps"]));
        assert!(follower.delta(1, delta("other", "inc", 3, 4)).is_none());
        assert!(follower.delta(1, delta("default", "inc", 3, 4)).is_none());
        assert!(
            follower
                .answered(&initial, Some(read("default", "inc", 3, 8)))
                .is_none()
        );
        let current = follower.current().unwrap();
        assert_eq!(current.revision, Revision(4));
        assert_eq!(current.values["window.gaps"], 12);

        let mut unrelated = delta("default", "inc", 4, 5);
        unrelated.changed = serde_json::from_value(json!({"input.mouse.speed":72})).unwrap();
        assert!(follower.delta(1, unrelated).is_none());
        assert_eq!(follower.current().unwrap().revision, Revision(5));
        assert!(
            !follower
                .current()
                .unwrap()
                .values
                .contains_key("input.mouse.speed")
        );

        let repair = follower.delta(1, delta("default", "inc", 6, 7)).unwrap();
        assert!(follower.current().is_none());
        assert_eq!(
            serde_json::to_value(follower.read_request()).unwrap(),
            scope
        );
        assert!(follower.delta(1, delta("default", "inc", 7, 8)).is_none());
        assert!(
            follower
                .answered(&repair, Some(read("default", "inc", 7, 9)))
                .is_none()
        );
        assert_eq!(follower.current().unwrap().revision, Revision(8));
    }

    #[test]
    fn a_late_authority_and_a_reconnect_do_not_reuse_old_replies() {
        let mut follower =
            ScopedFollower::new(binding("default"), vec!["window.gaps".into()]).unwrap();
        let sub = follower.connected(1).unwrap();
        let initial = follower.subscribed(&sub, true).unwrap();
        assert!(
            follower
                .answered(&initial, Some(read("other", "inc", 3, 8)))
                .is_none()
        );
        assert!(follower.delta(1, delta("default", "inc", 3, 4)).is_none());
        let ready = follower.delta(1, delta("default", "inc", 4, 4)).unwrap();
        let sub = follower.connected(2).unwrap();
        assert!(
            follower
                .answered(&ready, Some(read("default", "inc", 4, 8)))
                .is_none()
        );
        assert!(follower.delta(1, delta("default", "inc", 4, 4)).is_none());
        let after = follower.subscribed(&sub, true).unwrap();
        assert!(
            follower
                .answered(&after, Some(read("default", "new", 1, 9)))
                .is_none()
        );
        assert_eq!(follower.current().unwrap().incarnation, "new");
    }

    #[test]
    fn a_fence_during_a_read_requires_one_more_read_even_when_the_reply_covers_it() {
        for revision in [8, 9] {
            let mut follower =
                ScopedFollower::new(binding("other"), vec!["window.gaps".into()]).unwrap();
            let subscribe = follower.connected(1).unwrap();
            assert_eq!(subscribe.delta_topic(), "settingsd.desktop.delta.other");
            let read_work = follower.subscribed(&subscribe, true).unwrap();
            assert_eq!(read_work.request().binding, binding("other"));
            assert!(
                follower
                    .delta(1, delta("other", "inc", revision, revision))
                    .is_none()
            );
            let repair = follower
                .answered(&read_work, Some(read("other", "inc", 9, 8)))
                .unwrap();
            assert_eq!(repair.request(), read_work.request());
            assert!(follower.current().is_none());
            assert!(
                follower
                    .answered(&repair, Some(read("other", "inc", revision, 12)))
                    .is_none()
            );
            assert_eq!(follower.current().unwrap().values["window.gaps"], 12);
        }
    }

    #[test]
    fn failed_work_waits_for_registration_or_reconnect() {
        let mut follower =
            ScopedFollower::new(binding("other"), vec!["window.gaps".into()]).unwrap();
        let subscribe = follower.connected(1).unwrap();
        assert!(follower.subscribed(&subscribe, false).is_none());
        assert!(follower.registered(0).is_none());
        let retry = follower.registered(1).unwrap();
        assert_eq!(retry.kind(), WorkKind::Subscribe);
        assert!(follower.lost(1).is_none());
        let read_work = follower.subscribed(&retry, true).unwrap();
        assert!(follower.answered(&read_work, None).is_none());
        assert!(follower.delta(1, delta("other", "inc", 7, 8)).is_none());
        let retry = follower.registered(1).unwrap();
        assert_eq!(retry.kind(), WorkKind::Read);
        assert!(
            follower
                .answered(&retry, Some(read("other", "inc", 8, 12)))
                .is_none()
        );
        assert_eq!(follower.connected(2).unwrap().kind(), WorkKind::Subscribe);
    }

    #[test]
    fn a_registration_repairs_a_confirmed_scope_even_if_the_authority_identity_is_unchanged() {
        for (incarnation, revision) in [("inc", 9), ("new", 1)] {
            let mut follower =
                ScopedFollower::new(binding("other"), vec!["window.gaps".into()]).unwrap();
            let subscribe = follower.connected(1).unwrap();
            let work = follower.subscribed(&subscribe, true).unwrap();
            assert!(
                follower
                    .answered(&work, Some(read("other", "inc", 9, 8)))
                    .is_none()
            );

            let repair = follower.registered(1).unwrap();
            assert_eq!(repair.kind(), WorkKind::Read);
            assert_eq!(repair.request(), work.request());
            assert!(follower.current().is_none());
            assert!(
                follower
                    .answered(&repair, Some(read("other", incarnation, revision, 12)))
                    .is_none()
            );
            let current = follower.current().unwrap();
            assert_eq!(current.incarnation, incarnation);
            assert_eq!(current.revision, Revision(revision));
            assert_eq!(current.values["window.gaps"], 12);
        }
    }

    #[test]
    fn a_registration_survives_failed_reads_without_a_retry_loop() {
        let mut follower =
            ScopedFollower::new(binding("other"), vec!["window.gaps".into()]).unwrap();
        let subscribe = follower.connected(1).unwrap();
        let work = follower.subscribed(&subscribe, true).unwrap();
        assert!(follower.registered(1).is_none());
        assert!(follower.registered(1).is_none());
        let retry = follower.answered(&work, None).unwrap();
        assert_eq!(retry.request(), work.request());
        assert_eq!(follower.registration_pending, Some(work.ticket));
        assert!(follower.answered(&retry, None).is_none());
        assert_eq!(follower.registration_pending, Some(work.ticket));

        // A repair fence can wake the subscribed follower while it is parked.
        let repair = follower.delta(1, delta("other", "new", 1, 1)).unwrap();
        assert!(
            follower
                .answered(&repair, Some(read("other", "new", 1, 12)))
                .is_none()
        );
        assert_eq!(follower.registration_pending, None);
    }

    #[test]
    fn a_successful_reply_cannot_cover_a_registration_received_during_its_read() {
        let mut follower =
            ScopedFollower::new(binding("other"), vec!["window.gaps".into()]).unwrap();
        let subscribe = follower.connected(1).unwrap();
        let work = follower.subscribed(&subscribe, true).unwrap();
        assert!(follower.registered(1).is_none());
        let repair = follower
            .answered(&work, Some(read("other", "old", 9, 8)))
            .unwrap();
        assert!(follower.current().is_none());
        assert!(
            follower
                .answered(&repair, Some(read("other", "new", 1, 12)))
                .is_none()
        );
        assert_eq!(follower.current().unwrap().incarnation, "new");
    }
}
