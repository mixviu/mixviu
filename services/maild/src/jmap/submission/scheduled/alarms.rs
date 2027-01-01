// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

//! One batch per scheduler step so held mail gets a turn between batches.
//! Times are the clock's, which can be set back: nothing may wait for more
//! than it would have waited before.

use std::collections::BTreeMap;

use anyhow::Result;
use datetime::Utc;

use crate::db::calendar::alarm;
use crate::jmap::{AppState, StateChange};

#[derive(Default)]
pub(super) struct Pass {
    started: bool,
    set_back: bool,
    latest: i64,
    retry: Option<i64>,
    as_of: Option<i64>,
    states: BTreeMap<i32, i64>,
}

impl Pass {
    pub(super) async fn step(&mut self, state: &AppState, now: i64) -> Option<i64> {
        if self
            .retry
            .is_some_and(|retry| retry > now && retry <= now + alarm::RETRY)
        {
            return self.retry;
        }
        self.retry = None;
        let next = match self.work(state, now).await {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!(%error, "Calendar alarms will retry in 60 seconds");
                self.as_of = None;
                // It may have waited for a held send before it failed.
                let failed = now.max(Utc::now().timestamp_millis());
                self.retry = Some(failed + alarm::RETRY);
                self.retry
            }
        };
        if self.as_of.is_none() {
            for (account, token) in std::mem::take(&mut self.states) {
                let _ = state.state_tx.send(StateChange::single(
                    account,
                    "Alarm".into(),
                    token.to_string(),
                ));
            }
        }
        next
    }

    async fn work(&mut self, state: &AppState, now: i64) -> Result<Option<i64>> {
        let db = &state.db;
        // What the clock had passed comes again, so its alarms do too.
        if now + alarm::RETRY < self.latest {
            self.set_back = true;
            self.latest = now;
        }
        self.latest = self.latest.max(now);
        if !self.started || self.set_back {
            alarm::resume(db, self.set_back).await?;
            self.started = true;
            self.set_back = false;
        }
        if self.as_of.is_none() {
            let next = alarm::next(db).await?;
            if next.is_none_or(|at| at > now) {
                return Ok(next);
            }
        }
        let as_of = self.as_of.unwrap_or(now).min(now);
        let batch = alarm::batch(db, as_of).await?;
        self.states.extend(batch.states);
        self.as_of = batch.full.then_some(as_of);
        // Re-read both deadlines after doing work, including a clock step.
        Ok(Some(super::AT_ONCE))
    }
}
