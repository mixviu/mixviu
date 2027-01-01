// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

//! One batch per scheduler step so held mail gets a turn between batches.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::db::calendar::alarm;
use crate::jmap::{AppState, StateChange};

#[derive(Default)]
pub(super) struct Pass {
    started: bool,
    retry: Option<i64>,
    as_of: Option<i64>,
    states: BTreeMap<i32, i64>,
}

impl Pass {
    pub(super) async fn step(&mut self, state: &AppState, now: i64) -> Option<i64> {
        if self.retry.is_some_and(|retry| retry > now) {
            return self.retry;
        }
        self.retry = None;
        let next = match self.work(state, now).await {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!(%error, "Calendar alarms will retry in 60 seconds");
                self.as_of = None;
                self.retry = Some(now + alarm::RETRY);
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
        if !self.started {
            alarm::resume(db).await?;
            self.started = true;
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
        Ok(Some(now))
    }
}
