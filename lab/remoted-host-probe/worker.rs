//! Throwaway wiring to exercise the existing evaluator-owned event pump.
use super::{NativeEvents, PendingSource, refusal};
use crate::{error::MixResult, value::Value};
use serde_json::json;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

enum Control {
    Cancel,
    Panic,
}

pub(super) struct Worker {
    control: Option<Sender<Control>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.control.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl NativeEvents {
    pub(crate) fn lab_worker(&mut self, args: &[Value]) -> MixResult<Value> {
        match args {
            [Value::String(action)] if action == "start" => self.start_lab_worker(),
            [Value::String(action), Value::Number(id)] => {
                let control = match action.as_str() {
                    "cancel" => Control::Cancel,
                    "crash" => Control::Panic,
                    _ => return Err(refusal("LAB_ARGUMENT", "unknown control")),
                };
                let sent = self.lab_workers.get(*id as usize)
                    .and_then(|worker| worker.control.as_ref())
                    .is_some_and(|sender| sender.send(control).is_ok());
                Ok(Value::Bool(sent))
            }
            _ => Err(refusal("LAB_ARGUMENT", "expected start or control and id")),
        }
    }

    fn start_lab_worker(&mut self) -> MixResult<Value> {
        let id = self.lab_workers.len();
        let handle = id.to_string();
        let queue = self.queue.clone();
        queue.pending.lock().unwrap().sources.insert(handle.clone(), PendingSource {
            command: "lab.worker",
            ..Default::default()
        });
        let (control, inbox) = mpsc::channel();
        let thread = thread::spawn(move || {
            let started = Instant::now();
            let mut tick = 0;
            let outcome = catch_unwind(AssertUnwindSafe(|| loop {
                match inbox.recv_timeout(Duration::from_millis(250)) {
                    Ok(Control::Cancel) => break "cancelled",
                    Ok(Control::Panic) => panic!("intentional host probe worker death"),
                    Err(RecvTimeoutError::Disconnected) => break "stopped",
                    Err(RecvTimeoutError::Timeout) => {
                        tick += 1;
                        queue.source(&handle, vec![("progress".into(), json!({"tick": tick}))], false);
                        if tick == 120 {
                            break "done";
                        }
                    }
                }
            })).unwrap_or("died");
            if outcome == "stopped" {
                // Test harness only. The pump has already stopped at this point.
                let path = std::env::var_os("REL_STATE").expect("test trace path");
                std::fs::write(path, format!("{id} stopped after {tick} ticks\n")).unwrap();
            }
            queue.source_closed(&handle, json!({"outcome": outcome, "ticks": tick,
                "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0}));
        });
        self.lab_workers.push(Worker { control: Some(control), thread: Some(thread) });
        Ok(Value::Number(id as f64))
    }
}
