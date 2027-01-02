// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `$event` dynamic extent + handler-fault observability (0.63.0).
//!
//! The historical failure shape (hub 2133f4b): a fn called from an `on`
//! handler raised `NAME_UNDEFINED` on `$event`, serve-mode fault
//! isolation swallowed the raise, and the citizen stayed registered and
//! subscribed with noded reporting delivered=1 while its side effects
//! silently never happened — a blind-but-healthy citizen, found after an
//! hour of live bisection. Two fixes, both pinned here: the event is
//! bound with dynamic extent so handler-called fns see it, and an
//! isolated fault now reaches the stderr sink + the serve runtime's
//! health hook. The load-bearing test is raise-then-survive-then-
//! OBSERVABLE — a survive-only test would have passed before the fix.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use mix::error::{MixError, MixResult};
use mix::evaluator::{
    BusFuture, BusHandler, Evaluator, IncomingEvent, REPLY_SHUTTING_DOWN_CODE, ReservedOutcome,
    ServeRuntime, SharedBuf,
};
use mix::lexer::Lexer;
use mix::parser::Parser;
use mix::value::Value;

fn mk_event(command: &str, body: &str, headers: &[(&str, &str)]) -> IncomingEvent {
    let mut h = BTreeMap::new();
    for (k, v) in headers {
        h.insert(k.to_string(), v.to_string());
    }
    IncomingEvent {
        caller: None,
        generation: 0,
        command: command.to_string(),
        headers: h,
        body: body.to_string(),
    }
}

struct Setup {
    eval: Evaluator,
    stdout: SharedBuf,
    stderr: SharedBuf,
}

#[tokio::test(flavor = "current_thread")]
async fn declared_globals_survive_class_c_helper_and_handler_creation() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut s = setup(
                r#"
$conns = {a: 1, b: 2}
fn finish()
  global $conns, $helper_created
  $conns = delete($conns, "a")
  $helper_created = 42
end
on global.test async
  global $handler_created
  $handler_created = 99
  finish()
end
"#,
            )
            .await;
            s.eval
                .dispatch_event(mk_event("global.test", "", &[]))
                .await
                .unwrap();
            s.eval
                .drain_class_c_for_shutdown(std::time::Duration::from_secs(5), true)
                .await;
            let source = "print(length($conns)); print($helper_created); print($handler_created)";
            let stmts = Parser::new(Lexer::new(source).tokenize().unwrap(), source)
                .parse_program()
                .unwrap();
            s.eval.execute(&stmts).await.unwrap();
            assert_eq!(s.stdout.to_string_lossy().trim_end(), "1\n42\n99");
            assert!(s.stderr.to_string_lossy().is_empty());
        })
        .await;
}

#[tokio::test]
async fn handler_declarations_are_isolated_and_refuse_existing_locals() {
    let mut s = setup(
        r#"
global $x
for $x in [1] end
on first.msg
  global $tmp, $uncreated
  $tmp = 10
end
on second.msg
  $uncreated = 1
  $tmp = 20
  $fresh = 1
  try
    global $fresh
  catch $msg, $err
    print($err.code)
  end
end
"#,
    )
    .await;
    s.eval
        .dispatch_event(mk_event("first.msg", "", &[]))
        .await
        .unwrap();
    s.eval
        .dispatch_event(mk_event("second.msg", "", &[]))
        .await
        .unwrap();
    let source = "print($tmp); print($x); try print($uncreated) catch $m, $e print($e.code) end";
    let stmts = Parser::new(Lexer::new(source).tokenize().unwrap(), source)
        .parse_program()
        .unwrap();
    s.eval.execute(&stmts).await.unwrap();
    // Existing global tmp is intentionally updated by handler two, but its
    // declaration must not leak to new bindings in subsequent handlers.
    assert_eq!(
        s.stdout.to_string_lossy().trim_end(),
        "GLOBAL_AFTER_LOCAL\n20\n1\nNAME_UNDEFINED"
    );
    assert!(s.stderr.to_string_lossy().is_empty());
}

async fn setup(source: &str) -> Setup {
    let stdout = SharedBuf::new();
    let stderr = SharedBuf::new();
    let mut eval = Evaluator::with_output(Box::new(stdout.clone()), Box::new(stderr.clone()));
    let mut lexer = Lexer::new(source);
    let stmts = Parser::new(lexer.tokenize().unwrap(), source)
        .parse_program()
        .unwrap();
    eval.execute(&stmts).await.unwrap();
    Setup {
        eval,
        stdout,
        stderr,
    }
}

// ---------- $event dynamic extent ----------

#[tokio::test]
async fn rc_result_reply_are_isolated_per_handler_invocation() {
    // 2026-09-25 entry: $rc/$result/$reply used to ride the shared global,
    // so an interleaved handler overwrote them. They are now saved per
    // invocation and restored after (like $event) — the handler reads its
    // OWN $rc, and the outer $rc survives.
    let source = r#"
$rc = 42
$observed = ""
on first.evt
  $rc = 7
  $observed = $rc
end
"#;
    let mut s = setup(source).await;
    s.eval
        .dispatch_event(mk_event("first.evt", "", &[]))
        .await
        .unwrap();
    // The handler read its own value during execution...
    assert_eq!(s.eval.get_global("observed").unwrap().to_mix_string(), "7");
    // ...and the outer value was restored afterwards, not clobbered.
    assert_eq!(s.eval.get_global("rc").unwrap().to_mix_string(), "42");
}

struct OverlapBus {
    started: tokio::sync::Notify,
    by_send: bool,
    early: &'static str,
}

impl BusHandler for OverlapBus {
    fn send<'a>(
        &'a self,
        target: &'a str,
        _: &'a str,
        _: &'a Value,
    ) -> BusFuture<'a, MixResult<(i32, Value)>> {
        Box::pin(async move {
            self.started.notify_one();
            if self.by_send {
                let delay = if target == self.early { 1 } else { 2 };
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            let rc = if target == "first" { 1 } else { 2 };
            Ok((rc, Value::Number(10.0 * f64::from(rc))))
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Value) -> BusFuture<'a, MixResult<()>> {
        unreachable!()
    }

    fn port_exists<'a>(&'a self, _: &'a str) -> BusFuture<'a, MixResult<bool>> {
        unreachable!()
    }

    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
        unreachable!()
    }
}

async fn overlap(by_send: bool, early: &'static str) {
    let mut s = setup(
        r#"
$event = {headers: {caller: "outer"}}
$rc = 42
$result = "saved"
$reply = "original"
fn details() = [$event.headers.caller, $rc, $result, $reply]
on overlap.ask async
  $name = $event.body
  send $name fetch
  if $event.headers.wait == "short" then sleep(1) end
  if $event.headers.wait == "long" then sleep(2) end
  print [$name, $event.body, $rc, $result, $reply, details()]
  if $name == "first" then raise("TEST", "expected fault") end
end
"#,
    )
    .await;
    let bus = Rc::new(OverlapBus {
        started: Default::default(),
        by_send,
        early,
    });
    s.eval.set_bus_handler(bus.clone());
    for name in ["first", "second"] {
        let wait = match (by_send, name == early) {
            (true, _) => "none",
            (false, true) => "short",
            (false, false) => "long",
        };
        let event = mk_event("overlap.ask", name, &[("caller", name), ("wait", wait)]);
        s.eval.dispatch_event(event).await.unwrap();
        // Time is paused. Each task runs to its first pending send or sleep.
        tokio::time::timeout(Duration::from_secs(5), bus.started.notified())
            .await
            .unwrap();
    }
    assert_eq!(s.eval.class_c_task_count(), 2);
    let globals = || {
        ["event", "rc", "result", "reply"]
            .map(|key| s.eval.get_global(key).unwrap().to_mix_string())
    };
    let during = globals();
    let outcome = s
        .eval
        .drain_class_c_for_shutdown(Duration::from_secs(5), true)
        .await;
    assert_eq!(outcome.drained_clean, 2);
    let first = "[first, first, 1, 10, 10, [first, 1, 10, 10]]";
    let second = "[second, second, 2, 20, 20, [second, 2, 20, 20]]";
    let expected = if early == "first" {
        format!("{first}\n{second}\n")
    } else {
        format!("{second}\n{first}\n")
    };
    assert_eq!(
        s.stdout.to_string_lossy(),
        expected,
        "{}",
        s.stderr.to_string_lossy()
    );
    assert!(s.stderr.to_string_lossy().contains("expected fault"));
    let outer = ["{headers: {caller: outer}}", "42", "saved", "original"];
    assert_eq!(during, outer);
    assert_eq!(globals(), outer);
}

#[tokio::test(start_paused = true)]
async fn overlapping_sleep_preserves_handler_bindings() {
    for early in ["first", "second"] {
        tokio::task::LocalSet::new()
            .run_until(overlap(false, early))
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn overlapping_send_preserves_handler_bindings() {
    for early in ["first", "second"] {
        tokio::task::LocalSet::new()
            .run_until(overlap(true, early))
            .await;
    }
}

#[tokio::test]
async fn fn_called_from_handler_sees_event() {
    // The exact pre-fix failure: record() reads $event and used to raise
    // NAME_UNDEFINED (function frames fall through to globals only).
    let source = r#"
$recorded = ""
fn describe()
  return $event.command .. "|" .. $event.headers["topic"] .. "|" .. $event.body
end
on play.note
  $recorded = describe()
end
"#;
    let mut s = setup(source).await;
    s.eval
        .dispatch_event(mk_event("play.note", "C4", &[("topic", "music.notes")]))
        .await
        .unwrap();
    assert_eq!(
        s.eval.get_global("recorded").unwrap().to_mix_string(),
        "play.note|music.notes|C4"
    );
    assert!(
        s.stderr.to_string_lossy().is_empty(),
        "no fault: {}",
        s.stderr.to_string_lossy()
    );
}

#[tokio::test]
async fn event_seen_two_calls_deep() {
    let source = r#"
$got = ""
fn inner()
  return $event.body
end
fn outer()
  return inner()
end
on deep.msg
  $got = outer()
end
"#;
    let mut s = setup(source).await;
    s.eval
        .dispatch_event(mk_event("deep.msg", "payload", &[]))
        .await
        .unwrap();
    assert_eq!(s.eval.get_global("got").unwrap().to_mix_string(), "payload");
}

#[tokio::test]
async fn fn_local_event_parameter_still_shadows() {
    // Normal resolution order: a fn's own $event binding wins over the
    // dispatch-scoped one.
    let source = r#"
$got = ""
fn with_own($event)
  return $event
end
on shadow.msg
  $got = with_own("mine")
end
"#;
    let mut s = setup(source).await;
    s.eval
        .dispatch_event(mk_event("shadow.msg", "dispatch-body", &[]))
        .await
        .unwrap();
    assert_eq!(s.eval.get_global("got").unwrap().to_mix_string(), "mine");
}

#[tokio::test]
async fn preexisting_global_event_is_restored_after_dispatch() {
    // The dynamic binding is dispatch-scoped: a top-level $event global
    // (legal outside handlers) survives the dispatch unchanged.
    let source = r#"
$event = "preexisting"
on restore.msg
  $ignore = 1
end
"#;
    let mut s = setup(source).await;
    s.eval
        .dispatch_event(mk_event("restore.msg", "x", &[]))
        .await
        .unwrap();
    assert_eq!(
        s.eval.get_global("event").unwrap().to_mix_string(),
        "preexisting"
    );
}

// ---------- fault observability: raise, survive, OBSERVABLE ----------

#[tokio::test]
async fn handler_lambdas_capture_locals_and_keep_globals_live() {
    let source = r#"
$recorded = nil
$escaped = nil
$global_value = "before"
on closure.msg
  $names = map([{name: "alpha"}, {name: "beta"}], fn($s) = $s.name)
  $recorded = all(["alpha", "beta"], fn($s) = contains($names, $s))
  $escaped = fn($unused) = map($names, fn($name) = $name .. $global_value)
end
"#;
    let mut s = setup(source).await;
    s.eval
        .dispatch_event(mk_event("closure.msg", "", &[]))
        .await
        .unwrap();
    assert_eq!(
        s.eval.get_global("recorded").unwrap().to_mix_string(),
        "true"
    );
    let source = r#"
$global_value = "after"
print($escaped(nil))
"#;
    let mut lexer = Lexer::new(source);
    let stmts = Parser::new(lexer.tokenize().unwrap(), source)
        .parse_program()
        .unwrap();
    s.eval.execute(&stmts).await.unwrap();
    assert_eq!(s.stdout.to_string_lossy(), "[alphaafter, betaafter]\n");
    assert!(
        s.stderr.to_string_lossy().is_empty(),
        "{}",
        s.stderr.to_string_lossy()
    );
}

/// Test double capturing the health hook.
#[derive(Default)]
struct RecordingRuntime {
    stopping: bool,
    faults: RefCell<Vec<String>>,
}

impl ServeRuntime for RecordingRuntime {
    fn is_stopping(&self) -> bool {
        self.stopping
    }

    fn handle_reserved(
        &self,
        _command: &str,
        _args_header: Option<&str>,
        _req_body: &str,
        _handler_commands: &[mix::evaluator::HelpCommand],
        _correlated: bool,
    ) -> Option<ReservedOutcome> {
        None
    }
    fn record_handler_fault(&self, summary: &str) {
        self.faults.borrow_mut().push(summary.to_string());
    }
}

#[tokio::test]
async fn handler_interrupt_only_spares_a_stopping_host() {
    for stopping in [false, true] {
        let records = ErrorRecords::default();
        let _guard = records.subscribe();
        let mut s = setup("on refresh\n print(1)\nend\n").await;
        let runtime = Rc::new(RecordingRuntime {
            stopping,
            ..Default::default()
        });
        s.eval.set_serve_runtime(runtime.clone());
        let flag = s.eval.interrupt_flag();
        flag.store(true, std::sync::atomic::Ordering::Release);
        s.eval
            .dispatch_event(mk_event("refresh", "", &[]))
            .await
            .unwrap();
        assert!(!flag.load(std::sync::atomic::Ordering::Acquire));
        assert!(s.stdout.to_string_lossy().is_empty());
        let expected = usize::from(!stopping);
        assert_eq!(runtime.faults.borrow().len(), expected);
        assert_eq!(
            records.0.load(std::sync::atomic::Ordering::Relaxed),
            expected
        );
        if stopping {
            assert!(s.stderr.to_string_lossy().is_empty());
        } else {
            assert!(s.stderr.to_string_lossy().contains("interrupted"));
        }
    }
}

#[tokio::test]
async fn handler_interrupt_text_raised_while_stopping_is_a_fault() {
    let mut s = setup("on refresh\n raise(\"RUNTIME_ERROR\", \"interrupted\")\nend\n").await;
    let runtime = Rc::new(RecordingRuntime {
        stopping: true,
        ..Default::default()
    });
    s.eval.set_serve_runtime(runtime.clone());
    s.eval
        .dispatch_event(mk_event("refresh", "", &[]))
        .await
        .unwrap();
    assert_eq!(runtime.faults.borrow().len(), 1);
    assert!(s.stderr.to_string_lossy().contains("interrupted"));
}

/// The window closes at the handler's `emit`; replies are kept.
struct ClosingBus {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    replies: RefCell<Vec<u8>>,
}

impl BusHandler for ClosingBus {
    fn emit<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Value) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async {
            self.flag.store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        })
    }

    fn port_exists<'a>(&'a self, _: &'a str) -> BusFuture<'a, MixResult<bool>> {
        Box::pin(async { unreachable!("test only emits and replies") })
    }

    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
        Box::pin(async { unreachable!("test dispatches directly") })
    }

    fn send<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a Value,
    ) -> BusFuture<'a, MixResult<(i32, Value)>> {
        Box::pin(async { unreachable!("test only emits and replies") })
    }

    fn reply<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Option<&'a str>,
        rc: u8,
        _: &'a str,
    ) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async move {
            self.replies.borrow_mut().push(rc);
            Ok(())
        })
    }
}

/// What a close during the handler's `emit` leaves: recorded faults, the
/// replies' codes and the stderr text.
async fn close_at_emit(source: &str) -> (usize, Vec<u8>, String) {
    let mut s = setup(source).await;
    let runtime = Rc::new(RecordingRuntime {
        stopping: true,
        ..Default::default()
    });
    let bus = Rc::new(ClosingBus {
        flag: s.eval.interrupt_flag(),
        replies: RefCell::default(),
    });
    s.eval.set_serve_runtime(runtime.clone());
    s.eval.set_bus_handler(bus.clone());
    s.eval
        .dispatch_event(mk_event(
            "refresh",
            "",
            &[("type", "request"), ("from", "caller"), ("id", "request-1")],
        ))
        .await
        .unwrap();
    let faults = runtime.faults.borrow().len();
    let replies = bus.replies.borrow().clone();
    (faults, replies, s.stderr.to_string_lossy().to_string())
}

#[tokio::test]
async fn an_interrupted_request_is_answered_as_unfinished() {
    use mix::evaluator::HANDLER_FAULT_RC;
    let (faults, replies, stderr) =
        close_at_emit("on refresh\n emit peer note\n reply(\"fine\")\nend\n").await;
    assert_eq!((faults, replies), (0, vec![HANDLER_FAULT_RC]), "{stderr}");
    // An answer already given stands alone.
    let (faults, replies, stderr) =
        close_at_emit("on refresh\n reply(\"fine\")\n emit peer note\n print(1)\nend\n").await;
    assert_eq!((faults, replies), (0, vec![0]), "{stderr}");
}

#[tokio::test]
async fn a_close_during_finally_does_not_hide_the_error_in_flight() {
    let (faults, _, stderr) = close_at_emit(
        "on refresh\n try\n  raise(\"EIO\", \"disk full\")\n finally\n  emit peer note\n  print(1)\n end\nend\n",
    )
    .await;
    assert_eq!(faults, 1);
    assert!(stderr.contains("disk full"), "{stderr}");
}

#[tokio::test]
async fn handler_fault_survives_and_is_observable() {
    let source = r#"
$after = ""
fn blow_up()
  die("deliberate fault")
end
on play.note
  blow_up()
end
on play.note
  $after = "second handler still ran"
end
"#;
    let mut s = setup(source).await;
    let runtime = Rc::new(RecordingRuntime::default());
    s.eval.set_serve_runtime(runtime.clone());

    s.eval
        .dispatch_event(mk_event("play.note", "C4", &[]))
        .await
        .unwrap();

    // Survive: the citizen keeps its handlers and later handlers ran.
    assert_eq!(s.eval.handler_count(), 2);
    assert_eq!(
        s.eval.get_global("after").unwrap().to_mix_string(),
        "second handler still ran"
    );
    // Observable half 1: the stderr sink (tracing may be routed nowhere).
    let err = s.stderr.to_string_lossy();
    assert!(
        err.contains("handler fault: play.note[0]"),
        "fault must reach stderr: {err}"
    );
    assert!(err.contains("deliberate fault"), "{err}");
    assert!(err.contains("handler remains registered"), "{err}");
    // Observable half 2: the health hook fired exactly once.
    {
        let faults = runtime.faults.borrow();
        assert_eq!(faults.len(), 1, "{faults:?}");
        assert!(faults[0].contains("play.note[0]"), "{faults:?}");
    }

    // And the citizen still dispatches afterwards.
    s.eval
        .dispatch_event(mk_event("play.note", "D4", &[]))
        .await
        .unwrap();
    assert_eq!(runtime.faults.borrow().len(), 2);
    assert!(s.stdout.to_string_lossy().is_empty());
}

#[tokio::test]
async fn healthy_dispatch_records_nothing() {
    let source = "on ok.msg\n  $x = 1\nend\n";
    let mut s = setup(source).await;
    let runtime = Rc::new(RecordingRuntime::default());
    s.eval.set_serve_runtime(runtime.clone());
    s.eval
        .dispatch_event(mk_event("ok.msg", "x", &[]))
        .await
        .unwrap();
    assert!(runtime.faults.borrow().is_empty());
    assert!(s.stderr.to_string_lossy().is_empty());
}

/// Count evaluator error records without installing a process-global logger.
#[derive(Clone)]
struct ErrorRecords(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Default for ErrorRecords {
    fn default() -> Self {
        // tracing-core's single-dispatch fast path registers new callsites
        // against the current thread's default. A sibling test without a
        // subscriber can therefore cache Interest::never for our ERROR site.
        // Keep an interested dispatcher alive, even between fixture guards.
        // Dispatch::new rebuilds existing callsites too, recovering sites first
        // evaluated before any fixture existed (tracing-core register_dispatch).
        static ANCHOR: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
        ANCHOR.get_or_init(|| tracing::Dispatch::new(Self(Default::default())));
        Self(Default::default())
    }
}

impl ErrorRecords {
    fn subscribe(&self) -> tracing::subscriber::DefaultGuard {
        let guard = tracing::subscriber::set_default(self.clone());
        tracing::callsite::rebuild_interest_cache();
        guard
    }
}

#[test]
fn error_capture_survives_every_registration_order() {
    const CHILD: &str = "MIX_TEST_ERROR_REGISTRATION_ORDER";
    if let Ok(order) = std::env::var(CHILD) {
        match order.as_str() {
            "before-fixture" => {
                // A fresh process guarantees no other test created a fixture.
                std::thread::spawn(handler_fault_survives_and_is_observable)
                    .join()
                    .unwrap();
            }
            "anchor-only" => {
                let _records = ErrorRecords::default();
                std::thread::spawn(handler_fault_survives_and_is_observable)
                    .join()
                    .unwrap();
            }
            "active-fixture" => {}
            _ => panic!("unexpected registration order: {order}"),
        }
        let records = ErrorRecords::default();
        let _guard = records.subscribe();
        if order == "active-fixture" {
            std::thread::spawn(handler_fault_survives_and_is_observable)
                .join()
                .unwrap();
        }
        // #[tokio::test] expands this to a synchronous runtime-driving fn;
        // calling it executes the body rather than dropping an unpolled future.
        handler_fault_survives_and_is_observable();
        assert!(records.0.load(std::sync::atomic::Ordering::Relaxed) >= 1);
        return;
    }
    for order in ["before-fixture", "anchor-only", "active-fixture"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "error_capture_survives_every_registration_order",
                "--nocapture",
            ])
            .env(CHILD, order)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{order}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl tracing::Subscriber for ErrorRecords {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::ERROR {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

struct RefusedReply {
    shutdown: bool,
    terminal: RefCell<Vec<(u8, String)>>,
}

impl BusHandler for RefusedReply {
    fn emit<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Value) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async { unreachable!("test only replies") })
    }

    fn port_exists<'a>(&'a self, _: &'a str) -> BusFuture<'a, MixResult<bool>> {
        Box::pin(async { unreachable!("test only replies") })
    }

    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
        Box::pin(async { unreachable!("test dispatches directly") })
    }

    fn send<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a Value,
    ) -> BusFuture<'a, MixResult<(i32, Value)>> {
        Box::pin(async { unreachable!("test only replies") })
    }

    fn reply<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Option<&'a str>,
        _: u8,
        _: &'a str,
    ) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async move {
            // Identical prose: only the transport marker changes classification.
            let msg = "reply failed: supervised client is shutting down";
            Err(if self.shutdown {
                MixError::structured(REPLY_SHUTTING_DOWN_CODE, msg)
            } else {
                MixError::RuntimeError {
                    msg: msg.into(),
                    span: None,
                }
            })
        })
    }

    fn reply_shutdown_synth<'a>(
        &'a self,
        to: &'a str,
        command: &'a str,
        id: Option<&'a str>,
        rc: u8,
        body: &'a str,
    ) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async move {
            assert_eq!((to, command, id), ("caller", "refresh", Some("request-1")));
            self.terminal.borrow_mut().push((rc, body.into()));
            Ok(())
        })
    }
}

#[tokio::test]
async fn shutdown_refusal_stays_drain_visible_without_a_handler_fault() {
    // Class S completes before the drain; Class C completes DURING its grace.
    // Catching the refusal must also preserve the pending caller's handle.
    for source in [
        "fn answer()\n reply(0, \"ok\")\nend\non refresh\n answer()\nend\n",
        "on refresh async\n reply(0, \"ok\")\nend\n",
        "on refresh async\n try\n reply(0, \"ok\")\n catch $err\n end\nend\n",
        // No explicit reply: the normal NO_REPLY synthesis hits the same gate.
        "on refresh async\n $x = 1\nend\n",
    ] {
        tokio::task::LocalSet::new()
            .run_until(async {
                let records = ErrorRecords::default();
                let _guard = records.subscribe();
                let mut s = setup(source).await;
                let runtime = Rc::new(RecordingRuntime::default());
                let bus = Rc::new(RefusedReply {
                    shutdown: true,
                    terminal: RefCell::new(Vec::new()),
                });
                s.eval.set_serve_runtime(runtime.clone());
                s.eval.set_bus_handler(bus.clone());
                s.eval
                    .dispatch_event(mk_event(
                        "refresh",
                        "",
                        &[("type", "request"), ("from", "caller"), ("id", "request-1")],
                    ))
                    .await
                    .unwrap();
                let outcome = s
                    .eval
                    .drain_class_c_for_shutdown(std::time::Duration::from_secs(1), true)
                    .await;
                assert_eq!(outcome.synth_sent, 1, "{source}: {outcome:?}");
                assert_eq!(outcome.synth_failed, 0);
                assert_eq!(outcome.aborted, 0);
                let terminal = bus.terminal.borrow();
                assert_eq!(terminal.len(), 1);
                assert_eq!(terminal[0].0, 16);
                assert!(terminal[0].1.contains("HANDLER_CANCELLED"));
                assert_eq!(records.0.load(std::sync::atomic::Ordering::Relaxed), 0);
                assert!(runtime.faults.borrow().is_empty());
                assert!(s.stderr.to_string_lossy().is_empty());
                assert_eq!(s.eval.handler_count(), 1);
            })
            .await;
    }
}

#[tokio::test]
async fn a_real_fault_after_a_caught_shutdown_refusal_is_still_a_fault() {
    // The refusal sets the handle's shutdown flag; only the refusal itself may
    // be quiet. An unrelated raise afterwards must stay an observable fault.
    tokio::task::LocalSet::new()
        .run_until(async {
            let records = ErrorRecords::default();
            let _guard = records.subscribe();
            // Force the formerly racy ordering: first register the shared
            // handler ERROR callsite on a thread with no default subscriber.
            std::thread::spawn(handler_fault_survives_and_is_observable)
                .join()
                .unwrap();
            let mut s = setup(
                "on refresh async\n try\n reply(0, \"ok\")\n catch $err\n end\n raise(\"OTHER\", \"real bug\")\nend\n",
            )
            .await;
            let runtime = Rc::new(RecordingRuntime::default());
            let bus = Rc::new(RefusedReply {
                shutdown: true,
                terminal: RefCell::new(Vec::new()),
            });
            s.eval.set_serve_runtime(runtime.clone());
            s.eval.set_bus_handler(bus.clone());
            s.eval
                .dispatch_event(mk_event(
                    "refresh",
                    "",
                    &[("type", "request"), ("from", "caller"), ("id", "request-1")],
                ))
                .await
                .unwrap();
            let outcome = s
                .eval
                .drain_class_c_for_shutdown(std::time::Duration::from_secs(1), true)
                .await;
            assert_eq!(runtime.faults.borrow().len(), 1, "the raise is a fault");
            assert!(records.0.load(std::sync::atomic::Ordering::Relaxed) >= 1);
            assert!(s.stderr.to_string_lossy().contains("real bug"));
            assert_eq!(outcome.synth_sent, 1, "{outcome:?}");
            let terminal = bus.terminal.borrow();
            assert_eq!(terminal.len(), 1, "exactly one terminal reply");
            // 16 today; 15 (HANDLER_FAULT) once the drain labels faulted handles.
            assert!(matches!(terminal[0].0, 15 | 16), "{:?}", terminal[0]);
        })
        .await;
}

#[tokio::test]
async fn other_reply_failure_remains_an_observable_handler_fault() {
    let records = ErrorRecords::default();
    let _guard = records.subscribe();
    let mut s = setup("on refresh\n reply(0, \"ok\")\nend\n").await;
    let runtime = Rc::new(RecordingRuntime::default());
    s.eval.set_serve_runtime(runtime.clone());
    s.eval.set_bus_handler(Rc::new(RefusedReply {
        shutdown: false,
        terminal: RefCell::new(Vec::new()),
    }));
    s.eval
        .dispatch_event(mk_event(
            "refresh",
            "",
            &[("type", "request"), ("from", "caller"), ("id", "request-1")],
        ))
        .await
        .unwrap();
    assert_eq!(runtime.faults.borrow().len(), 1);
    assert!(
        s.stderr
            .to_string_lossy()
            .contains("handler fault: refresh[0]")
    );
    assert!(
        s.stderr
            .to_string_lossy()
            .contains("handler remains registered")
    );
    // Handler error and the failed HANDLER_FAULT synthesis both stay errors.
    assert_eq!(records.0.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert_eq!(s.eval.handler_count(), 1);
}

#[tokio::test]
async fn shutdown_code_raised_by_script_still_records_a_fault() {
    let records = ErrorRecords::default();
    let _guard = records.subscribe();
    let source = "on refresh\n raise(\"BUS_REPLY_SHUTTING_DOWN\", \"script fault\")\nend\n";
    let mut s = setup(source).await;
    let runtime = Rc::new(RecordingRuntime::default());
    s.eval.set_serve_runtime(runtime.clone());
    s.eval
        .dispatch_event(mk_event("refresh", "", &[]))
        .await
        .unwrap();
    assert_eq!(runtime.faults.borrow().len(), 1);
    assert!(s.stderr.to_string_lossy().contains("script fault"));
    assert_eq!(records.0.load(std::sync::atomic::Ordering::Relaxed), 1);
}
