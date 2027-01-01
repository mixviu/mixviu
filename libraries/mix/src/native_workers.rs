// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Native worker records for one Mix service evaluator generation.
use crate::{
    error::MixResult,
    evaluator::IncomingEvent,
    native_events::{event, refusal},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    sync::{Notify, watch},
    task::AbortHandle,
};

pub const MAX_WORKERS: usize = 128;
pub(crate) const PROGRESS: &str = "worker.progress";
pub(crate) const TERMINAL: &str = "worker.terminal";

pub(crate) fn is_worker_event(command: &str) -> bool {
    matches!(command, PROGRESS | TERMINAL)
}

/// A registration capability for one service generation. It can be captured
/// by a Rust extension registered with the evaluator.
#[derive(Clone)]
pub struct WorkerRegistrar(pub(crate) Weak<Workers>);

impl WorkerRegistrar {
    /// Reserve a progress slot and a terminal slot before starting a worker.
    /// Registration fails at capacity, during passive reload preparation, or
    /// once this generation starts stopping.
    pub fn register(&self) -> MixResult<WorkerSender> {
        let retired = || {
            refusal(
                "WORKER_RETIRED",
                "service generation is stopping or retired",
            )
        };
        let workers = self.0.upgrade().ok_or_else(retired)?;
        let mut pending = workers.pending.lock().unwrap();
        if pending.stopping {
            return Err(retired());
        }
        if pending.candidate {
            return Err(refusal(
                "WORKER_RELOAD_CANDIDATE",
                "workers start after reload commits; use on lifecycle.commit",
            ));
        }
        if pending.slots.len() == MAX_WORKERS {
            return Err(refusal("WORKER_LIMIT", "native worker slots are full"));
        }
        let id = pending.next_id;
        pending.next_id += 1;
        let (cancel, cancellation) = watch::channel(false);
        pending.slots.insert(
            id,
            Slot {
                cancel,
                progress: None,
                terminal: None,
                delivery: None,
            },
        );
        Ok(WorkerSender {
            queue: Arc::downgrade(&workers),
            id,
            cancellation,
            finished: false,
        })
    }
}

/// The generation-scoped, thread-safe sending end of one native worker.
/// Hold it until the work has ended. Dropping it without finishing reports
/// an abandoned worker, including when a worker thread unwinds.
pub struct WorkerSender {
    queue: Weak<Workers>,
    id: u64,
    cancellation: watch::Receiver<bool>,
    finished: bool,
}

enum Record {
    Progress(Value),
    Terminal(Value),
}

impl WorkerSender {
    /// Opaque handle within the generation, as used in Mix event arguments.
    pub fn id(&self) -> String {
        self.id.to_string()
    }

    /// Cancellation is sticky. Workers can poll it at native I/O checkpoints.
    pub fn is_cancelled(&self) -> bool {
        *self.cancellation.borrow() || self.cancellation.has_changed().is_err()
    }

    /// Async workers can await cancellation alongside their I/O.
    pub async fn cancelled(&mut self) {
        let _ = self.cancellation.wait_for(|cancelled| *cancelled).await;
    }

    /// Replace any unread progress. Returns false for a retired generation.
    pub fn progress(&self, data: Value) -> bool {
        self.send(Record::Progress(data))
    }

    /// Finish exactly once. Progress cannot occupy the reserved terminal
    /// slot. Returns false if the generation was already retired.
    pub fn finish(mut self, data: Value) -> bool {
        self.finished = true;
        self.send(Record::Terminal(data))
    }

    fn send(&self, record: Record) -> bool {
        let Some(workers) = self.queue.upgrade() else {
            return false;
        };
        let mut pending = workers.pending.lock().unwrap();
        let Some(slot) = pending.slots.get_mut(&self.id) else {
            return false;
        };
        let wake = match record {
            Record::Progress(data) => slot.progress.replace(data).is_none(),
            Record::Terminal(data) => {
                slot.terminal = Some(data);
                true
            }
        };
        drop(pending);
        if wake {
            workers.ready.notify_one();
        }
        true
    }
}

impl Drop for WorkerSender {
    fn drop(&mut self) {
        if !self.finished {
            self.send(Record::Terminal(json!({"code": "WORKER_ABANDONED"})));
        }
    }
}

struct Slot {
    cancel: watch::Sender<bool>,
    progress: Option<Value>,
    terminal: Option<Value>,
    delivery: Option<AbortHandle>,
}

#[derive(Default)]
struct Pending {
    slots: BTreeMap<u64, Slot>,
    next_id: u64,
    last: u64,
    candidate: bool,
    stopping: bool,
}

#[derive(Default)]
pub(crate) struct Workers {
    pending: Mutex<Pending>,
    ready: Notify,
}

impl Workers {
    pub(crate) fn set_candidate(&self, candidate: bool) {
        self.pending.lock().unwrap().candidate = candidate;
    }

    pub(crate) fn is_live(&self) -> bool {
        !self.pending.lock().unwrap().slots.is_empty()
    }

    pub(crate) fn cancel(&self) {
        let mut pending = self.pending.lock().unwrap();
        pending.stopping = true;
        for slot in pending.slots.values() {
            slot.cancel.send_replace(true);
        }
    }

    pub(crate) fn retire(&self) {
        self.cancel();
        let slots = std::mem::take(&mut self.pending.lock().unwrap().slots);
        for slot in slots.into_values() {
            if let Some(delivery) = slot.delivery {
                delivery.abort();
            }
        }
        self.ready.notify_one();
    }

    /// One consumer, shared by the normal pump and its native-only drain.
    /// With `until_empty`, None wakes the pump to recheck source liveness
    /// after the last terminal handler finishes.
    pub(crate) async fn next(
        self: &Arc<Self>,
        until_empty: bool,
    ) -> Option<(IncomingEvent, Option<TerminalDelivery>)> {
        loop {
            tokio::task::consume_budget().await;
            let ready = self.ready.notified();
            {
                let mut pending = self.pending.lock().unwrap();
                if until_empty && pending.slots.is_empty() {
                    return None;
                }
                let stopping = pending.stopping;
                let mut ready = pending
                    .slots
                    .range((Excluded(pending.last), Unbounded))
                    .chain(pending.slots.range(..=pending.last))
                    .filter(|(_, slot)| slot.progress.is_some() || slot.terminal.is_some());
                // A queued terminal can finish the drain. Give it the
                // remaining time before dispatching any progress handlers.
                let chosen = if stopping {
                    ready.min_by_key(|(_, slot)| slot.terminal.is_none())
                } else {
                    ready.next()
                };
                let id = chosen.map(|(&id, _)| id);
                if let Some(id) = id {
                    pending.last = id;
                    let slot = pending.slots.get_mut(&id).unwrap();
                    let progress = slot.progress.take();
                    let (command, data, terminal) =
                        match progress.filter(|_| !stopping || slot.terminal.is_none()) {
                            Some(data) => (PROGRESS, data, None),
                            None => (
                                TERMINAL,
                                slot.terminal.take().unwrap(),
                                Some(TerminalDelivery {
                                    queue: Arc::downgrade(self),
                                    id,
                                }),
                            ),
                        };
                    drop(pending);
                    return Some((
                        event(command, json!({"worker": id.to_string(), "data": data})),
                        terminal,
                    ));
                }
            }
            ready.await;
        }
    }
}

/// A terminal occupies its slot through handler dispatch. Its task survives
/// cancellation of the normal pump and can be aborted at the drain deadline.
pub(crate) struct TerminalDelivery {
    queue: Weak<Workers>,
    id: u64,
}

impl TerminalDelivery {
    pub(crate) fn start(self, run: impl std::future::Future<Output = ()> + 'static) {
        let Some(queue) = self.queue.upgrade() else {
            return;
        };
        let id = self.id;
        let task = tokio::task::spawn_local(async move {
            run.await;
            drop(self);
        });
        if let Some(slot) = queue.pending.lock().unwrap().slots.get_mut(&id) {
            slot.delivery = Some(task.abort_handle());
        }
    }
}

impl Drop for TerminalDelivery {
    fn drop(&mut self) {
        if let Some(queue) = self.queue.upgrade() {
            queue.pending.lock().unwrap().slots.remove(&self.id);
            queue.ready.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluator::{Evaluator, ReservedOutcome, ServeRuntime};
    use std::{rc::Rc, time::Duration};

    struct Service;

    impl ServeRuntime for Service {
        fn supports_native_workers(&self) -> bool {
            true
        }

        fn handle_reserved(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
            _: &[crate::evaluator::HelpCommand],
            _: bool,
        ) -> Option<ReservedOutcome> {
            None
        }
    }

    #[test]
    fn runtime_without_opt_in_has_no_worker_registrar() {
        // An implementation with the default capability can be linked
        // into a build where Cargo has unified the native-workers feature.
        struct Local;
        impl ServeRuntime for Local {
            fn handle_reserved(
                &self,
                _: &str,
                _: Option<&str>,
                _: &str,
                _: &[crate::evaluator::HelpCommand],
                _: bool,
            ) -> Option<ReservedOutcome> {
                None
            }
        }

        let mut eval = Evaluator::new();
        eval.set_serve_runtime(Rc::new(Local));
        assert!(eval.worker_registrar().is_none());
    }

    #[tokio::test]
    async fn live_worker_keeps_pump_open_without_a_bus_receiver() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut eval = Evaluator::new();
                assert!(eval.worker_registrar().is_none());
                eval.set_serve_runtime(Rc::new(Service));
                eval.execute_script_source(
                    r#"
$answer_seen = nil
on worker.terminal
  global $answer_seen
  $answer_seen = $event.args.data.answer
end
"#,
                )
                .await
                .unwrap();
                let worker = eval.worker_registrar().unwrap().register().unwrap();
                let finish = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    assert!(worker.finish(json!({"answer": 42})));
                });
                tokio::time::timeout(Duration::from_secs(2), eval.run_event_pump())
                    .await
                    .expect("pump did not stop after the last worker terminal")
                    .unwrap();
                finish.await.unwrap();
                assert!(matches!(
                    eval.get_global("answer_seen"),
                    Some(crate::value::Value::Number(42.0))
                ));
            })
            .await;
    }

    #[tokio::test]
    async fn retirement_dispatches_ready_terminal_before_progress() {
        let workers = Arc::new(Workers::default());
        let registrar = WorkerRegistrar(Arc::downgrade(&workers));
        let finishing = registrar.register().unwrap();
        let worker = registrar.register().unwrap();
        assert!(worker.progress(json!(1)));
        assert!(finishing.progress(json!(2)));
        assert!(finishing.finish(json!({"done": true})));

        workers.cancel();
        let (event, delivery) = workers.next(true).await.unwrap();
        assert_eq!(event.command, TERMINAL);
        drop(delivery);
        let (event, _) = workers.next(true).await.unwrap();
        assert_eq!(event.command, PROGRESS);
    }

    #[tokio::test]
    async fn registrations_reserve_slots_until_terminal_delivery() {
        let workers = Arc::new(Workers::default());
        let registrar = WorkerRegistrar(Arc::downgrade(&workers));
        let mut senders: Vec<_> = (0..MAX_WORKERS)
            .map(|_| registrar.register().unwrap())
            .collect();
        assert!(registrar.register().is_err());
        assert!(senders.pop().unwrap().finish(json!({"done": true})));
        assert!(registrar.register().is_err());
        let (event, delivery) = workers.next(true).await.unwrap();
        assert_eq!(event.command, TERMINAL);
        assert!(registrar.register().is_err());
        drop(delivery);
        assert!(registrar.register().is_ok());
        workers.retire();
        assert!(registrar.register().is_err());
        assert!(senders[0].is_cancelled());
        assert!(!senders.pop().unwrap().finish(json!({"late": true})));
    }
}
