// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `provide MAP … end`: fakes for builtins in a test (`mix man provide`).
//!
//! The rule that matters most: a test never does something real because a
//! fake was missed. So the refusals run against real targets (a marker file)
//! and check the target as well as the error.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use mix::analyzer::{AnalyzerConfig, analyze};
use mix::ast::Stmt;
use mix::error::MixError;
use mix::evaluator::{
    ArityMode, Evaluator, IncomingEvent, ReservedOutcome, ServeRuntime, SharedBuf, ShellExecResult,
    ShellHandler, ShellLineKind, ShellVarResolver, sync_ext,
};
use mix::lexer::Lexer;
use mix::parser::Parser;
use mix::value::Value;
use mix::{CapabilityClass, CategoryAllowList};

fn parse(source: &str) -> Vec<Stmt> {
    let tokens = Lexer::new(source).tokenize().expect("lexes");
    Parser::new(tokens, source)
        .parse_program()
        .unwrap_or_else(|e| panic!("{source}: {e}"))
}

struct Host {
    eval: Evaluator,
    out: SharedBuf,
    err: SharedBuf,
}

impl Host {
    fn new() -> Host {
        let out = SharedBuf::new();
        let err = SharedBuf::new();
        let eval = Evaluator::with_output(Box::new(out.clone()), Box::new(err.clone()));
        Host { eval, out, err }
    }

    /// The library's default arity mode is the lenient one, so every test here
    /// also shows that a fake's checks don't wait for strict mode.
    async fn run(&mut self, source: &str) -> Result<String, MixError> {
        let before = self.out.to_string_lossy().len();
        let program = parse(source);
        self.eval.execute(&program).await?;
        Ok(self.out.to_string_lossy()[before..].trim_end().to_string())
    }
}

async fn run(source: &str) -> String {
    Host::new()
        .run(source)
        .await
        .unwrap_or_else(|e| panic!("{source}\n{e}"))
}

/// The code and message of the error `source` ends with.
async fn refusal(source: &str) -> (String, String) {
    refusal_of(&mut Host::new(), source).await
}

async fn refusal_of(host: &mut Host, source: &str) -> (String, String) {
    match host.run(source).await {
        Ok(out) => panic!("{source}\nran, and printed: {out}"),
        Err(MixError::Structured(info)) => (info.code.clone(), info.message.clone()),
        Err(other) => panic!("{source}\n{other}"),
    }
}

/// Mix source that prints whether the clock is real again.
const CLOCK: &str = "print(time() > 1000000)";

// ── 1. The form ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_body_runs_in_the_current_scope() {
    let out = run(r#"
$before = 1
provide {read_file: fn($path) = "50 " .. $path}
  $size = read_file("page.conf")
  $before = 2
end
print($size)
print($before)
print(try_read())
fn try_read()
  try
    return read_file("/no/such/file")
  catch $e
    return "real"
  end
end
"#)
    .await;
    assert_eq!(out, "50 page.conf\n2\nreal");
}

#[tokio::test]
async fn the_map_is_any_expression_and_an_empty_one_is_harmless() {
    let out = run(r#"
$fakes = {time: fn() = 42}
provide $fakes
  print(time())
end
provide merge($fakes, {time: fn() = 43})
  print(time())
end
provide {}
  print(time() > 1000000)
end
"#)
    .await;
    assert_eq!(out, "42\n43\ntrue");
}

#[tokio::test]
async fn provide_is_still_a_name_where_a_name_is_expected() {
    let out = run(r#"
$m = {provide: 1}
print($m.provide)
$m.provide = 2
print($m["provide"])
$provide = 3
print($provide)
"#)
    .await;
    assert_eq!(out, "1\n2\n3");
}

#[test]
fn a_block_needs_a_map_a_new_line_and_an_end() {
    for bad in [
        "provide\nprint(1)\nend",
        "provide {time: fn() = 1} print(time()) end",
        "provide {time: fn() = 1}\nprint(time())\n",
        "fn provide() return 1 end",
    ] {
        let parsed = Lexer::new(bad)
            .tokenize()
            .and_then(|tokens| Parser::new(tokens, bad).parse_program());
        assert!(parsed.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn the_fakes_go_away_however_the_body_ends() {
    for body in [
        // Normally.
        "provide {time: fn() = 42}\n print(time())\nend",
        // By an error.
        "try\n provide {time: fn() = 42}\n  print(time())\n  die \"x\"\n end\ncatch $e\nend",
        // By an error inside a fake.
        "try\n provide {time: fn() = 42, uuid: fn() = raise(\"X\", \"x\")}\n  print(time())\n  \
         $u = uuid()\n end\ncatch $e\nend",
        // By return.
        "fn f()\n provide {time: fn() = 42}\n  return time()\n end\nend\nprint(f())",
        // By break and continue.
        "for $i in [1, 2]\n provide {time: fn() = 42}\n  print(time())\n  break\n end\nend",
        "for $i in [1]\n provide {time: fn() = 42}\n  print(time())\n  continue\n end\nend",
    ] {
        assert_eq!(run(&format!("{body}\n{CLOCK}")).await, "42\ntrue", "{body}");
    }
}

#[tokio::test]
async fn exit_leaves_the_block_too() {
    let mut host = Host::new();
    let end = host
        .run("provide {time: fn() = 42, run: fn($cmd, $opts = nil) = \"\"}\n exit(3)\nend")
        .await;
    assert!(
        matches!(end, Err(MixError::ExitRequest { code: 3 })),
        "exit stays real: {end:?}"
    );
    assert_eq!(host.run(CLOCK).await.unwrap(), "true");
}

#[tokio::test]
async fn a_panic_leaves_no_fake_behind() {
    use futures_util::FutureExt;
    let mut host = Host::new();
    let program =
        parse("provide {time: fn() = 42, run: fn($cmd, $opts = nil) = \"\"}\n panic(\"x\")\nend");
    let outcome = std::panic::AssertUnwindSafe(host.eval.execute(&program))
        .catch_unwind()
        .await;
    assert!(outcome.is_err(), "panic stays real");
    assert_eq!(host.run(CLOCK).await.unwrap(), "true");
}

#[tokio::test]
async fn a_cancelled_await_leaves_no_fake_behind() {
    let mut host = Host::new();
    for source in [
        "provide {time: fn() = 42}\n sleep(60)\nend",
        // Cancelled while the fake itself waits.
        "fn slow()\n sleep(60)\nend\nprovide {time: fn() = slow()}\n $t = time()\nend",
    ] {
        let program = parse(source);
        let cut =
            tokio::time::timeout(Duration::from_millis(30), host.eval.execute(&program)).await;
        assert!(cut.is_err(), "still waiting: {source}");
        drop(cut);
        assert_eq!(host.run(CLOCK).await.unwrap(), "true", "{source}");
        // Neither the block nor the "this fake is running" mark survives, so
        // the loaders and the same fake work again.
        assert_eq!(
            host.run("provide {time: fn() = 7}\n print(time())\nend")
                .await
                .unwrap(),
            "7"
        );
    }
}

#[tokio::test]
async fn nested_blocks_look_outwards() {
    let out = run(r#"
provide {time: fn() = 1, uuid: fn() = "outer"}
  provide {time: fn() = 2}
    print(time())
    print(uuid())
  end
  print(time())
  provide {time: "real"}
    -- The outer block still has its say.
    print(time())
  end
end
"#)
    .await;
    assert_eq!(out, "2\nouter\n1\n1");
}

#[tokio::test]
async fn every_block_that_closed_the_class_must_let_a_call_through() {
    let (code, msg) = refusal(
        "provide {run: fn($cmd, $opts = nil) = \"\"}\n provide {run_rc: \"real\"}\n  \
         run_rc(\"true\")\n end\nend",
    )
    .await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    let out = run(
        "provide {run: fn($cmd, $opts = nil) = \"\", run_rc: \"real\"}\n \
         provide {spawn: fn($cmd, $out = nil, $err = nil) = 1, run_rc: \"real\"}\n  \
         print(run_rc(\"true\").rc)\n end\nend",
    )
    .await;
    assert_eq!(out, "0");
}

// ── 2. What can be swapped ───────────────────────────────────────────

#[tokio::test]
async fn a_bad_name_or_value_is_refused_before_the_body() {
    for (map, says) in [
        ("{raed_file: fn($p) = 1}", "did you mean 'read_file'"),
        ("{my_helper: fn() = 1}", "no builtin is called 'my_helper'"),
        ("{len: fn($x) = 1}", "'len' can't be swapped"),
        ("{push: fn($x, $y) = 1}", "'push' can't be swapped"),
        ("{exit: fn($c = 0) = 1}", "always stays real"),
        ("{panic: \"real\"}", "always stays real"),
        ("{require: fn($p) = {}}", "before the provide block"),
        ("{read_file: \"50\"}", "must hold a function"),
        ("{read_file: nil}", "must hold a function"),
        ("{sh: fn($c) = 1}", "sh: \"real\""),
        ("{interval: \"real\"}", "can't be real"),
        ("[1, 2]", "expected a map"),
    ] {
        let mut host = Host::new();
        let (code, msg) =
            refusal_of(&mut host, &format!("provide {map}\n print(\"ran\")\nend")).await;
        assert_eq!(code, "PROVIDE_NAME", "{map}: {msg}");
        assert!(msg.contains(says), "{map}: {msg}");
        assert_eq!(
            host.out.to_string_lossy(),
            "",
            "{map}: the body must not run"
        );
    }
}

#[tokio::test]
async fn clocks_random_values_and_waits_can_be_swapped() {
    let out = run(r#"
provide {
  time: fn() = 42,
  now_iso: fn() = "noon",
  monotonic: fn() = 7,
  uuid: fn() = "u",
  random: fn($min = nil, $max = nil) = 4,
  random_password: fn($len = nil) = "pw",
  sleep: fn($seconds) = nil
}
  sleep(3600)
  print(time())
  print(now_iso())
  print(monotonic())
  print(uuid())
  print(random())
  print(random(1, 6))
  print(random_password(12))
  -- They are pure, so they close nothing.
  print(len("abc"))
  print(run_rc("true").rc)
end
"#)
    .await;
    assert_eq!(out, "42\nnoon\n7\nu\n4\n4\npw\n3\n0");
    // Each clock stands alone.
    assert_eq!(
        run(
            "provide {time: fn() = 0}\n print(starts_with(now_iso(), \"1970\"))\n \
             print(monotonic() > 0)\nend"
        )
        .await,
        "false\ntrue"
    );
}

// ── 3. Nothing real slips through ────────────────────────────────────

/// Run `call` in a block that holds `map`, against a marker file it would
/// create or change if it were real.
async fn assert_closed(map: &str, call: &str, class: &str) {
    let dir = tempdir("closed");
    let marker = dir.join("marker");
    let call = call.replace("MARKER", marker.to_str().unwrap());
    let source = format!("provide {map}\n {call}\nend");
    let mut host = Host::new();
    host.eval.set_shell_handler(Rc::new(TouchShell));
    let (code, msg) = refusal_of(&mut host, &source).await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{call}: {msg}");
    assert!(msg.contains(class), "{call}: {msg}");
    assert!(msg.contains("mix man provide"), "{call}: {msg}");
    assert!(!marker.exists(), "{call} ran for real");
    let _ = std::fs::remove_dir_all(dir);
}

const RUN: &str = "{run: fn($cmd, $opts = nil) = \"\"}";
const WRITE: &str = "{write_file: fn($path, $data) = nil}";
const HTTP: &str = "{http_get: fn($url, $headers = nil, $opts = nil) = nil}";
const BUS: &str = "{bus_call: fn($command, $args = nil) = nil}";

#[tokio::test]
async fn faking_run_closes_every_way_to_start_a_process() {
    for call in [
        "run_rc(\"touch MARKER\")",
        "run_argv([\"touch\", \"MARKER\"])",
        "run_argv_must([\"touch\", \"MARKER\"])",
        "run_pipeline([[\"touch\", \"MARKER\"]])",
        "run_parallel([[\"touch\", \"MARKER\"]])",
        "run_stream([\"touch\", \"MARKER\"])",
        "spawn(\"touch MARKER\")",
        "spawn([\"touch\", \"MARKER\"])",
        "exec_argv([\"touch\", \"MARKER\"])",
        "process_watch([\"touch\", \"MARKER\"])",
        "kill(999999999)",
        // Classed `network`, and each starts a local ssh.
        "ssh_run(\"host.example\", \"touch MARKER\")",
        "ssh_must(\"host.example\", \"touch MARKER\")",
        "ssh_exec(\"host.example\", [\"touch\", \"MARKER\"])",
        "ssh_mix(\"host.example\", \"print(1)\")",
        "ssh_mix_many([\"host.example\"], \"print(1)\")",
        "chdir(\"/\")",
        // Shell syntax, however it is spelt.
        "sh \"touch MARKER\"",
        "$x = sh \"touch MARKER\"",
        "$x = $(touch MARKER)",
        "print(\"x\") | tee MARKER",
        "export PROVIDE_TEST_LEAK = 1",
        // Builtin dot syntax reaches the same call.
        "\"touch MARKER\".run_rc()",
        // Through a function, a lambda and a callback.
        "fn f() return run_rc(\"touch MARKER\") end\n f()",
        "map([1], fn($x) = run_rc(\"touch MARKER\"))",
    ] {
        assert_closed(RUN, call, "process").await;
    }
    assert!(std::env::var("PROVIDE_TEST_LEAK").is_err());
}

#[tokio::test]
async fn faking_write_file_closes_every_way_to_change_a_file() {
    for call in [
        "append_file(\"MARKER\", \"x\")",
        "write_atomic(\"MARKER\", \"x\")",
        "write_new(\"MARKER\", \"x\", 420)",
        "mkdir(\"MARKER\")",
        "symlink(\"/tmp\", \"MARKER\")",
        "copy(\"/etc/hostname\", \"MARKER\")",
        "remove(\"MARKER\")",
        "sqlopen(\"MARKER\", \"rwc\")",
        "$h = dir_open(\"/\")\n dir_rename($h, \"a\", \"b\")",
        // Classed otherwise, and they write a file all the same.
        "http_get_file(\"http://192.0.2.1/x\", \"MARKER\")",
        "stdin_copy(\"MARKER\")",
    ] {
        assert_closed(WRITE, call, "fs-write").await;
    }
}

#[tokio::test]
async fn faking_one_network_call_closes_the_network() {
    for call in [
        "http_post(\"http://192.0.2.1/\", \"x\")",
        "http_request(\"GET\", \"http://192.0.2.1/\")",
        "http_stream(\"GET\", \"http://192.0.2.1/\", fn($line) = nil)",
        "http_get_file(\"http://192.0.2.1/x\", \"MARKER\")",
        "ssh_run(\"host.example\", \"touch MARKER\")",
        "ssh_must(\"host.example\", \"touch MARKER\")",
        "ssh_exec(\"host.example\", [\"touch\", \"MARKER\"])",
        "ssh_mix(\"host.example\", \"print(1)\")",
        "ssh_mix_many([\"host.example\"], \"print(1)\")",
        "uevent_send(\"sender\", 2, bytes_from_hex(\"00\"))",
        "dns_lookup(\"host.example\")",
        "tcp_connect(\"192.0.2.1\", 9)",
        "tcp_listen(\"127.0.0.1\", 0)",
        "udp_send(\"192.0.2.1\", 9, \"x\")",
        "ws_connect(\"ws://192.0.2.1/\")",
        // An option brings the class in.
        "send_mail({to: \"a@example.com\"}, {host: \"host.example\"})",
    ] {
        assert_closed(HTTP, call, "network").await;
    }
}

#[tokio::test]
async fn faking_one_bus_call_closes_the_bus() {
    for call in [
        "send \"svc\" svc.do key=1",
        "$x = send \"svc\" svc.do key=1",
        "emit \"svc\" svc.do key=1",
        "address \"svc\"\n svc.do key=1\n end",
        "address \"svc\"\n greet(1)\n end",
        "publish(\"topic\", \"body\")",
        "clip_get()",
        "clip_set(\"x\")",
        "port_exists(\"svc\")",
        "bus_reconnect()",
        "noded_register(\"svc\")",
        "subscribe(\"topic\")",
        "unsubscribe(\"topic\")",
        "reply(\"x\")",
    ] {
        assert_closed(BUS, call, "bus").await;
    }
    assert_closed(
        "{publish: fn($topic, $body = nil, $opts = nil) = 0}",
        "bus_call(\"svc.do\")",
        "bus",
    )
    .await;
}

#[tokio::test]
async fn the_host_seams_close_as_classes_of_their_own() {
    assert_closed(
        "{db_query: fn($sql, $p = nil) = []}",
        "db_exec(\"delete\")",
        "db",
    )
    .await;
    assert_closed(
        "{jmap: fn($method, $args = nil) = {}}",
        "jmap_upload(\"x\")",
        "jmap",
    )
    .await;
}

#[tokio::test]
async fn sourced_shell_lines_are_shell_syntax() {
    let dir = tempdir("sourced");
    let marker = dir.join("marker");
    let file = dir.join("lines.mix");
    std::fs::write(&file, format!("TOUCH {}\n", marker.display())).unwrap();
    let source = format!("source \"{}\"", file.display());
    let mut host = Host::new();
    host.eval.set_shell_handler(Rc::new(TouchShell));
    let (code, msg) = refusal_of(&mut host, &format!("provide {RUN}\n {source}\nend")).await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    assert!(msg.contains("sh: \"real\""), "{msg}");
    assert!(!marker.exists());
    // Let through on purpose, it runs.
    host.run(&format!(
        "provide {{run: fn($cmd, $opts = nil) = \"\", sh: \"real\"}}\n {source}\nend"
    ))
    .await
    .unwrap();
    assert!(marker.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn real_lets_exactly_one_name_through() {
    let out = run(r#"
try
  provide {run: fn($cmd, $opts = nil) = "fake", run_rc: "real", sh: "real"}
    print(run("anything"))
    print(run_rc("true").rc)
    print($(printf hi))
    run_argv(["true"])
  end
catch $msg, $err
  print($err.code)
end
"#)
    .await;
    assert_eq!(out, "fake\n0\nhi\nPROVIDE_UNFAKED");
}

/// Every one of these catches the refusal; the block must fail all the same.
#[tokio::test]
async fn a_refusal_the_code_catches_still_fails_the_block() {
    const TRY: &str = "try\n run_rc(\"true\")\n catch $e\n print(\"caught\")\n end";
    for source in [
        format!("provide {RUN}\n {TRY}\nend"),
        format!("fn f()\n provide {RUN}\n {TRY}\n return 1\n end\nend\n$x = f()"),
        format!("for $i in [1]\n provide {RUN}\n {TRY}\n break\n end\nend"),
        format!("for $i in [1]\n provide {RUN}\n {TRY}\n continue\n end\nend"),
        format!("provide {RUN}\n {TRY}\n exit(0)\nend"),
        // In a fake, and in a block that closes nothing itself.
        format!(
            "$fake = fn($cmd, $opts = nil)\n {TRY}\n return \"\"\nend\n\
             provide {{run: $fake}}\n run(\"x\")\nend"
        ),
        format!("provide {RUN}\n provide {{time: fn() = 1}}\n {TRY}\n end\nend"),
    ] {
        let mut host = Host::new();
        let (code, msg) = refusal_of(&mut host, &source).await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{source}: {msg}");
        assert!(msg.starts_with("run_rc: "), "{source}: {msg}");
        assert!(msg.ends_with("raises it as it ends"), "{source}: {msg}");
        assert_eq!(host.out.to_string_lossy(), "caught\n", "{source}");
        // The block is gone, and so is the refusal.
        assert_eq!(host.run(CLOCK).await.unwrap(), "true", "{source}");
        assert_eq!(
            host.run(&format!("provide {RUN}\n print(run(\"x\") == \"\")\nend"))
                .await
                .unwrap(),
            "true"
        );
    }
}

/// The block that caused the refusal fails, not the innermost one open.
#[tokio::test]
async fn a_refusal_belongs_to_the_block_that_closed_the_class() {
    const INNER: &str = "provide {time: fn() = 1}\n run_rc(\"true\")\n end";
    // The `try` is around an inner block that closes nothing.
    let mut host = Host::new();
    let (code, msg) = refusal_of(
        &mut host,
        &format!("provide {RUN}\n try\n {INNER}\n catch $e\n print(\"caught\")\n end\nend"),
    )
    .await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    assert!(msg.ends_with("raises it as it ends"), "{msg}");
    assert_eq!(host.out.to_string_lossy(), "caught\n");

    // Around the block that closed the class, it catches the refusal cleanly,
    // also when a block outside that one closed the class as well.
    for source in [
        format!("try\n provide {RUN}\n {INNER}\n end\ncatch $e\n print(\"caught\")\nend"),
        format!(
            "provide {{time: fn() = 1}}\n try\n provide {RUN}\n {INNER}\n end\n catch $e\n \
             print(\"caught\")\n end\nend"
        ),
        format!(
            "provide {RUN}\n try\n provide {RUN}\n run_rc(\"true\")\n end\n catch $e\n \
             print(\"caught\")\n end\nend"
        ),
    ] {
        assert_eq!(
            run(&format!("{source}\nprint(\"after\")")).await,
            "caught\nafter",
            "{source}"
        );
    }
}

/// The other refusals that a block owns, each caught around an inner block.
#[tokio::test]
async fn a_fakes_own_faults_belong_to_the_block_that_holds_it() {
    for (map, call, code) in [
        (
            "{read_file: fn($path) = read_file($path)}",
            "$x = read_file(\"/etc/hostname\")",
            "PROVIDE_UNFAKED",
        ),
        ("{ask_host: fn($q) = 1}", "ask_host(1, 2)", "PROVIDE_ARITY"),
        // An extension the outer block closed.
        (RUN, "ask_host(1)", "PROVIDE_UNFAKED"),
    ] {
        let inner = format!("provide {{time: fn() = 1}}\n {call}\n end");
        let mut host = Host::new();
        host.eval.register("ask_host", sync_ext(|_| Ok(Value::Nil)));
        let (got, msg) = refusal_of(
            &mut host,
            &format!("provide {map}\n try\n {inner}\n catch $e\n end\nend"),
        )
        .await;
        assert_eq!(got, code, "{call}: {msg}");
        assert!(msg.ends_with("raises it as it ends"), "{call}: {msg}");
        assert_eq!(
            host.run(&format!(
                "try\n provide {map}\n {inner}\n end\ncatch $e\n print(\"caught\")\nend"
            ))
            .await
            .unwrap(),
            "caught",
            "{call}"
        );
    }
    // No block owns this one, so it stays with the innermost.
    assert_eq!(
        run(&format!(
            "provide {RUN}\n try\n provide {{time: fn() = 1}}\n interval(1, \"t\")\n end\n \
             catch $e\n print(\"caught\")\n end\nend"
        ))
        .await,
        "caught"
    );
}

#[tokio::test]
async fn the_first_refusal_is_the_one_raised() {
    let (_, msg) = refusal(&format!(
        "provide {RUN}\n for $c in [1, 2]\n try\n if $c == 1 then run_rc(\"a\") else \
         spawn(\"b\") end\n catch $e\n end\n end\nend"
    ))
    .await;
    assert!(msg.starts_with("run_rc: "), "{msg}");
}

#[tokio::test]
async fn an_error_of_the_bodys_own_stays_and_mentions_the_refusal() {
    const TRY: &str = "try\n run_rc(\"true\")\n catch $e\n end";
    let (code, msg) = refusal(&format!(
        "provide {RUN}\n {TRY}\n raise(\"WRONG\", \"size is 0\")\nend"
    ))
    .await;
    assert_eq!(code, "WRONG");
    assert!(msg.starts_with("size is 0 ("), "{msg}");
    assert!(
        msg.contains("run_rc: this provide block fakes 'run'"),
        "{msg}"
    );
    let end = Host::new()
        .run(&format!("provide {RUN}\n {TRY}\n die \"size is 0\"\nend"))
        .await;
    let text = end.unwrap_err().to_string();
    assert!(
        text.contains("size is 0 (") && text.contains("run_rc: "),
        "{text}"
    );
    // Not caught: said once.
    let (code, msg) = refusal(&format!("provide {RUN}\n run_rc(\"true\")\nend")).await;
    assert_eq!(code, "PROVIDE_UNFAKED");
    assert_eq!(msg.matches("run_rc: this").count(), 1, "{msg}");
    assert!(!msg.contains("caught"), "{msg}");
}

/// A call the fake can't take is the test's mistake too, not a failed command.
#[tokio::test]
async fn a_caught_call_the_fake_cannot_take_fails_the_block() {
    // Only a host extension has no contract to check the fake against first.
    for (fake, call, says) in [
        ("fn($q)", "ask_host(1, 2)", "takes at most 1"),
        ("fn($q, $how)", "ask_host(1)", "takes at least 2"),
    ] {
        let mut host = Host::new();
        host.eval.register("ask_host", sync_ext(|_| Ok(Value::Nil)));
        let (code, msg) = refusal_of(
            &mut host,
            &format!("provide {{ask_host: {fake} = 1}}\n try\n {call}\n catch $e\n end\nend"),
        )
        .await;
        assert_eq!(code, "PROVIDE_ARITY", "{msg}");
        assert!(msg.contains(says), "{msg}");
    }
}

#[tokio::test]
async fn reads_and_the_environment_never_close() {
    let out = run(r#"
provide {read_file: fn($path) = "fake", write_file: fn($path, $data) = nil}
  print(read_file("/x"))
  print(is_dir("/"))
  print(len(cwd()) > 0)
  print(pid() > 0)
  print(has_builtin("append_file"))
end
"#)
    .await;
    assert_eq!(out, "fake\ntrue\ntrue\ntrue\ntrue");
}

#[tokio::test]
async fn a_host_extension_is_refused_when_a_class_is_closed() {
    let mut host = Host::new();
    host.eval.register(
        "ask_host",
        sync_ext(|args| Ok(Value::String(format!("real {}", args.len())))),
    );
    for call in ["ask_host(1)", "\"x\".ask_host()"] {
        let (code, msg) =
            refusal_of(&mut host, &format!("provide {RUN}\n print({call})\nend")).await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{call}: {msg}");
        assert!(msg.contains("ask_host: \"real\""), "{msg}");
    }
    let out = host
        .run(
            "provide {run: fn($c, $o = nil) = \"\", ask_host: fn($q) = \"fake \" .. $q}\n \
             print(ask_host(1))\n print(\"x\".ask_host())\nend\n\
             provide {run: fn($c, $o = nil) = \"\", ask_host: \"real\"}\n print(ask_host(1))\nend\n\
             provide {time: fn() = 1}\n print(ask_host(1))\nend",
        )
        .await
        .unwrap();
    assert_eq!(out, "fake 1\nfake x\nreal 1\nreal 1");
}

// ── 4. Inside a fake ─────────────────────────────────────────────────

#[tokio::test]
async fn a_fake_sees_the_other_fakes_and_the_refusals() {
    let out = run(r#"
$log = []
$read = fn($path)
  write_file("log", $path)
  return "x"
end
provide {read_file: $read, write_file: fn($path, $data) = push($log, $data)}
  $x = read_file("a")
  $x = read_file("b")
end
print($log)
"#)
    .await;
    assert_eq!(out, "[a, b]");

    let (code, msg) = refusal(
        "provide {read_file: fn($path) = append_file(\"/no/such/dir/x\", $path), \
         write_file: fn($path, $data) = nil}\n $x = read_file(\"a\")\nend",
    )
    .await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    assert!(msg.contains("append_file"), "{msg}");
}

#[tokio::test]
async fn a_fake_that_calls_its_own_name_is_refused() {
    for map in [
        "{read_file: fn($path) = read_file($path)}",
        // By way of another fake.
        "{read_file: fn($path) = read_json($path), read_json: fn($path) = read_file($path)}",
    ] {
        let (code, msg) = refusal(&format!(
            "provide {map}\n $x = read_file(\"/etc/hostname\")\nend"
        ))
        .await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
        assert!(msg.contains("calls read_file, which"), "{msg}");
    }
    // Twice in a row is not recursion, and neither is a call from an argument.
    assert_eq!(
        run("provide {read_file: fn($path) = $path .. \"!\"}\n \
             print(read_file(read_file(\"a\")))\nend")
        .await,
        "a!!"
    );
}

// ── 5. Arguments ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_faked_call_is_checked_like_the_real_one_in_either_mode() {
    for strict in [false, true] {
        for (call, code) in [
            ("read_file()", "ARITY_MISMATCH"),
            ("read_file(\"a\", \"b\")", "ARITY_MISMATCH"),
            ("random(1)", "ARITY_MISMATCH"),
            ("read_file(42)", "TYPE_MISMATCH"),
            ("sleep(\"soon\")", "TYPE_MISMATCH"),
            ("port_exists()", "ARITY_MISMATCH"),
        ] {
            let mut host = Host::new();
            if strict {
                host.eval.set_arity_mode(ArityMode::Strict);
            }
            let (got, msg) = refusal_of(
                &mut host,
                &format!(
                    "provide {{read_file: fn($path) = \"x\", sleep: fn($seconds) = nil, \
                     random: fn($min = nil, $max = nil) = 1, port_exists: fn($port) = true}}\n \
                     {call}\nend"
                ),
            )
            .await;
            assert_eq!(got, code, "strict={strict} {call}: {msg}");
        }
    }
    // A check on the value itself is the real builtin's business.
    assert_eq!(
        run("provide {random_password: fn($len = nil) = \"x\"}\n print(random_password(1))\nend")
            .await,
        "x"
    );
}

#[tokio::test]
async fn a_fake_must_take_every_call_the_builtin_takes() {
    for (map, copy) in [
        ("{read_file: fn() = 1}", "fn($path)"),
        ("{read_file: fn($path, $enc) = 1}", "fn($path)"),
        ("{run_argv: fn($argv) = 1}", "fn($argv, $opts = nil)"),
        ("{run_argv: fn($argv, $opts) = 1}", "fn($argv, $opts = nil)"),
        ("{random: fn() = 1}", "fn($min = nil, $max = nil)"),
        ("{subscribe: fn() = 1}", "fn($topic)"),
    ] {
        let mut host = Host::new();
        let (code, msg) =
            refusal_of(&mut host, &format!("provide {map}\n print(\"ran\")\nend")).await;
        assert_eq!(code, "PROVIDE_ARITY", "{map}: {msg}");
        assert!(msg.contains(copy), "{map}: {msg}");
        assert_eq!(
            host.out.to_string_lossy(),
            "",
            "{map}: the body must not run"
        );
    }
    // Extra parameters with defaults do no harm.
    assert_eq!(
        run("provide {read_file: fn($path, $n = 7) = $n}\n print(read_file(\"a\"))\nend").await,
        "7"
    );
}

// ── 7. Handlers, timers and tasks ────────────────────────────────────

fn event(command: &str) -> IncomingEvent {
    IncomingEvent {
        caller: None,
        generation: 0,
        command: command.to_string(),
        headers: BTreeMap::new(),
        body: String::new(),
    }
}

#[tokio::test]
async fn the_next_handler_in_the_chain_sees_the_real_builtins() {
    // The first handler leaves its block by an error, a panic, and normally.
    for (leave, faults) in [("die \"x\"", true), ("panic(\"x\")", true), ("", false)] {
        let mut host = Host::new();
        host.run(&format!(
            "$first = 0\n$second = 0\n\
             on test.msg\n provide {{time: fn() = 42}}\n  $first = time()\n  {leave}\n end\nend\n\
             on test.msg\n $second = time()\nend"
        ))
        .await
        .unwrap();
        host.eval.dispatch_event(event("test.msg")).await.unwrap();
        let number = |name: &str| host.eval.get_global(name).unwrap().to_number().unwrap();
        assert_eq!(number("first"), 42.0, "{leave}");
        assert!(number("second") > 1e6, "{leave}");
        assert_eq!(!host.err.to_string_lossy().is_empty(), faults, "{leave}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_handler_that_runs_during_the_block_keeps_the_real_builtins() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut host = Host::new();
            host.run(
                "$log = []\n\
                 on test.faked async\n provide {time: fn() = 42}\n  push($log, time())\n  \
                 sleep(0.2)\n  push($log, time())\n end\nend\n\
                 on test.plain async\n push($log, time() > 1000000)\nend",
            )
            .await
            .unwrap();
            host.eval.dispatch_event(event("test.faked")).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            host.eval.dispatch_event(event("test.plain")).await.unwrap();
            host.eval
                .drain_class_c_for_shutdown(Duration::from_secs(5), true)
                .await;
            assert_eq!(host.run("print($log)").await.unwrap(), "[42, true, 42]");
        })
        .await;
}

#[tokio::test]
async fn work_that_outlives_the_block_cannot_start_in_it() {
    for (call, name) in [
        ("task_start(\"a.b\", \"\")", "task_start"),
        ("timer_once(1, \"t\")", "timer_once"),
        ("interval(1, \"t\")", "interval"),
        ("fs_watch(\"/\")", "fs_watch"),
        ("net_watch()", "net_watch"),
        ("uevent_watch()", "uevent_watch"),
        ("on test.msg\n print(1)\n end", "on"),
    ] {
        // Even in a block that closes nothing.
        let (code, msg) = refusal(&format!("provide {{time: fn() = 42}}\n {call}\nend")).await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{call}: {msg}");
        assert!(msg.starts_with(name), "{call}: {msg}");
    }
    assert_eq!(
        run("provide {timer_once: fn($seconds, $tag) = $tag}\n print(timer_once(1, \"t\"))\nend")
            .await,
        "t"
    );
}

// ── 8. Loading code ──────────────────────────────────────────────────

/// `fs_wait` uses the watch inside the block, so the map may let it through.
#[tokio::test(flavor = "current_thread")]
async fn a_watch_can_be_let_through() {
    let dir = tempdir("watch");
    let mut host = Host::new();
    host.eval
        .set_global("root", Value::String(dir.to_str().unwrap().to_string()));
    let out = host
        .run(
            "provide {run: fn($cmd, $opts = nil) = \"\", fs_watch: \"real\"}\n \
             $w = fs_watch($root)\n print(fs_wait($w, {timeout: 0.1}).timed_out)\n \
             fs_unwatch($w)\nend",
        )
        .await
        .unwrap();
    assert_eq!(out, "true");
    // Only the name that was let through.
    let (code, msg) = refusal("provide {fs_watch: \"real\"}\n $w = net_watch()\nend").await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    assert!(msg.contains("add net_watch: \"real\""), "{msg}");
    for name in ["fs_watch", "net_watch", "uevent_watch"] {
        let source = format!("provide {{{name}: \"real\"}}\n print(1)\nend");
        assert_eq!(run(&source).await, "1");
        assert_eq!(lint_codes(&source, None), Vec::<String>::new());
    }
    for name in ["task_start", "timer_once", "interval"] {
        let source = format!("provide {{{name}: \"real\"}}\n print(1)\nend");
        assert_eq!(refusal(&source).await.0, "PROVIDE_NAME", "{name}");
        assert_eq!(lint_codes(&source, None), ["MIX-E1591"], "{name}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_first_require_is_refused_and_a_loaded_module_works() {
    let dir = tempdir("require");
    let lib = dir.join("lib.mix");
    let marker = dir.join("marker");
    std::fs::write(
        &lib,
        format!(
            "write_file(\"{}\", \"x\")\n$born = time()\nfn now() return time() end\n",
            marker.display()
        ),
    )
    .unwrap();
    let lib = lib.display();
    let mut host = Host::new();
    let cold = format!("provide {{time: fn() = 42}}\n $m = require(\"{lib}\")\nend");
    let (code, msg) = refusal_of(&mut host, &cold).await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    assert!(msg.contains("require it before the provide block"), "{msg}");
    assert!(msg.contains(&format!("require(\"{lib}\")")), "{msg}");
    assert!(!marker.exists(), "the module must not load");

    let out = host
        .run(&format!(
            "$m = require(\"{lib}\")\nprovide {{time: fn() = 42}}\n \
             $again = require(\"{lib}\")\n print($again.now())\n print($m.now())\nend\n\
             print($m.now() > 1000000)\nprint($m.born > 1000000)"
        ))
        .await
        .unwrap();
    assert_eq!(out, "42\n42\ntrue\ntrue");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_first_include_is_refused_too() {
    let dir = tempdir("include");
    let lib = dir.join("lib.mix");
    std::fs::write(&lib, "$born = time()\n").unwrap();
    let lib = lib.display();
    let mut host = Host::new();
    let block = format!("provide {{time: fn() = 42}}\n include \"{lib}\"\nend");
    let (code, msg) = refusal_of(&mut host, &block).await;
    assert_eq!(code, "PROVIDE_UNFAKED", "{msg}");
    assert!(msg.contains("before the provide block"), "{msg}");
    // `include` loads a file once, so a second one has nothing to do.
    host.run(&format!("include \"{lib}\"\n{block}"))
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

// ── 9. Tests only ────────────────────────────────────────────────────

const BLOCK: &str = "provide {time: fn() = 42}\n print(time())\nend";

#[tokio::test]
async fn the_file_must_be_a_test_and_lint_agrees() {
    let dir = tempdir("where");
    for (path, is_test) in [
        ("tests/size.mix", true),
        ("test/deep/size.mix", true),
        ("test.mix", true),
        ("size-test.mix", true),
        ("size_test.mix", true),
        ("size.mix", false),
        ("latest.mix", false),
        ("tests.mix", false),
        ("my-tests/size.mix", false),
        ("bin/size.mix", false),
    ] {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, BLOCK).unwrap();
        assert_rule(&file, is_test).await;
    }
    // A link is judged by the file it points at, both ways.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("bin/size.mix"), dir.join("tests/link.mix")).unwrap();
        assert_rule(&dir.join("tests/link.mix"), false).await;
        std::os::unix::fs::symlink(dir.join("tests/size.mix"), dir.join("bin/link.mix")).unwrap();
        assert_rule(&dir.join("bin/link.mix"), true).await;
    }
    let _ = std::fs::remove_dir_all(dir);
}

async fn assert_rule(file: &Path, is_test: bool) {
    let name = file.to_str().unwrap();
    let mut host = Host::new();
    host.eval.set_entry_script(name);
    host.eval.set_file(name);
    let ran = match host.run(BLOCK).await {
        Ok(out) => {
            assert_eq!(out, "42", "{name}");
            true
        }
        Err(MixError::Structured(info)) => {
            assert_eq!(info.code, "PROVIDE_TEST_ONLY", "{name}: {}", info.message);
            false
        }
        Err(e) => panic!("{name}: {e}"),
    };
    assert_eq!(ran, is_test, "run time: {name}");
    assert_eq!(
        !lint_codes(BLOCK, Some(name)).contains(&"MIX-E1590".to_string()),
        is_test,
        "lint: {name}"
    );
}

#[tokio::test]
async fn no_file_and_stdin_count_as_tests() {
    assert_eq!(run(BLOCK).await, "42");
    let mut host = Host::new();
    host.eval.set_file("-");
    assert_eq!(host.run(BLOCK).await.unwrap(), "42");
    for file in [None, Some("-")] {
        assert_eq!(lint_codes(BLOCK, file), Vec::<String>::new());
    }
}

#[tokio::test]
async fn the_file_is_the_one_that_holds_the_block() {
    // A test that calls into a file with a `provide` of its own.
    let dir = tempdir("holder");
    let lib = dir.join("lib.mix");
    std::fs::write(&lib, format!("fn faked()\n{BLOCK}\nend\n")).unwrap();
    let test = dir.join("lib-test.mix");
    let mut host = Host::new();
    host.eval.set_file(test.to_str().unwrap());
    let (code, msg) = refusal_of(
        &mut host,
        &format!("include \"{}\"\nfaked()", lib.display()),
    )
    .await;
    assert_eq!(code, "PROVIDE_TEST_ONLY", "{msg}");
    assert!(msg.contains("lib.mix"), "{msg}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_handler_is_judged_by_the_file_that_defines_it() {
    let dir = tempdir("handler");
    for (name, is_test) in [("watch.mix", false), ("watch-test.mix", true)] {
        let file = dir.join(name);
        std::fs::write(&file, "").unwrap();
        let name = file.to_str().unwrap();
        let mut host = Host::new();
        host.eval.set_entry_script(name);
        host.eval.set_file(name);
        host.run(&format!("on test.msg\n{BLOCK}\nend"))
            .await
            .unwrap();
        host.eval.dispatch_event(event("test.msg")).await.unwrap();
        let (out, err) = (host.out.to_string_lossy(), host.err.to_string_lossy());
        assert_eq!(out, if is_test { "42\n" } else { "" }, "{name}: {err}");
        assert_eq!(err.contains("provide is for tests"), !is_test, "{err}");
    }
    // Not by the script that was started.
    for (lib, entry, is_test) in [
        ("lib.mix", "run-test.mix", false),
        ("lib-test.mix", "run.mix", true),
    ] {
        let (lib, entry) = (dir.join(lib), dir.join(entry));
        std::fs::write(&lib, format!("on test.msg\n{BLOCK}\nend\n")).unwrap();
        std::fs::write(&entry, "").unwrap();
        let mut host = Host::new();
        host.eval.set_entry_script(entry.to_str().unwrap());
        host.eval.set_file(entry.to_str().unwrap());
        host.run(&format!("include \"{}\"", lib.display()))
            .await
            .unwrap();
        host.eval.dispatch_event(event("test.msg")).await.unwrap();
        let (out, err) = (host.out.to_string_lossy(), host.err.to_string_lossy());
        assert_eq!(out, if is_test { "42\n" } else { "" }, "{err}");
        assert_eq!(err.contains("provide is for tests"), !is_test, "{err}");
    }
    // With no script at all (`mix -c`, stdin), a handler may use it.
    let mut host = Host::new();
    host.eval.set_entry_script("-");
    host.run(&format!("on test.msg\n{BLOCK}\nend"))
        .await
        .unwrap();
    host.eval.dispatch_event(event("test.msg")).await.unwrap();
    assert_eq!(host.out.to_string_lossy(), "42\n");
    let _ = std::fs::remove_dir_all(dir);
}

struct Serving;

impl ServeRuntime for Serving {
    fn handle_reserved(
        &self,
        _command: &str,
        _args: Option<&str>,
        _body: &str,
        _handlers: &[mix::evaluator::HelpCommand],
        _correlated: bool,
    ) -> Option<ReservedOutcome> {
        None
    }
}

#[tokio::test]
async fn serve_and_a_capability_policy_refuse_the_block() {
    let mut serving = Host::new();
    serving.eval.set_serve_runtime(Rc::new(Serving));
    let (code, msg) = refusal_of(&mut serving, BLOCK).await;
    assert_eq!(code, "PROVIDE_TEST_ONLY");
    assert!(msg.contains("--serve"), "{msg}");

    let mut limited = Host::new();
    limited
        .eval
        .set_capability_policy(Rc::new(CategoryAllowList::new(&[CapabilityClass::Process])));
    limited.eval.set_file("/srv/app/tests/a.mix");
    let (code, msg) = refusal_of(&mut limited, BLOCK).await;
    assert_eq!(code, "PROVIDE_TEST_ONLY");
    assert!(msg.contains("capability policy"), "{msg}");
}

// ── Lint reads the same rules ────────────────────────────────────────

fn lint_codes(source: &str, file: Option<&str>) -> Vec<String> {
    analyze(&parse(source), file, &AnalyzerConfig::default())
        .diagnostics
        .into_iter()
        .map(|d| d.code.to_string())
        .collect()
}

#[tokio::test]
async fn lint_reports_what_the_run_time_refuses() {
    for (map, lint, code) in [
        ("{raed_file: fn($p) = 1}", "MIX-E1591", "PROVIDE_NAME"),
        ("{len: fn($x) = 1}", "MIX-E1591", "PROVIDE_NAME"),
        ("{exit: \"real\"}", "MIX-E1591", "PROVIDE_NAME"),
        ("{read_file: \"50\"}", "MIX-E1591", "PROVIDE_NAME"),
        ("{sh: fn($c) = 1}", "MIX-E1591", "PROVIDE_NAME"),
        ("{run_argv: fn($argv) = 1}", "MIX-E1592", "PROVIDE_ARITY"),
    ] {
        let source = format!("provide {map}\n print(1)\nend");
        assert_eq!(lint_codes(&source, None), [lint], "{map}");
        assert_eq!(refusal(&source).await.0, code, "{map}");
    }
    for value in ["42", "\"run\"", "[1]", "nil", "true", "fn() = 1"] {
        let source = format!("provide {value}\n print(1)\nend");
        assert_eq!(lint_codes(&source, None), ["MIX-E1591"], "{value}");
        let (code, msg) = refusal(&source).await;
        assert_eq!(code, "PROVIDE_NAME", "{value}: {msg}");
        assert!(msg.contains("expected a map"), "{value}: {msg}");
    }
    // The name of a declared fn is a string, and the message says what to do.
    let named = "fn fake_run($cmd, $opts = nil) return 1 end\n\
                 provide {run: fake_run}\n print(1)\nend";
    assert_eq!(lint_codes(named, None), ["MIX-E1591"]);
    let (code, msg) = refusal(named).await;
    assert_eq!(code, "PROVIDE_NAME", "{msg}");
    assert!(msg.contains("assign a lambda ($fake_run = fn"), "{msg}");
    // A value lint can't read is left to the run time.
    for quiet in [
        "$f = fn($p) = 1\nprovide {read_file: $f}\n print(1)\nend",
        "$fakes = {read_file: 1}\nprovide $fakes\n print(1)\nend",
        "provide {ai: \"real\", read_file: fn($path) = 1}\n print(1)\nend",
        "$m = \"real\"\nprovide {read_file: \"${m}\"}\n print(1)\nend",
        "$m = \"real\"\nprovide {read_file: <<TEXT\n${m}\nTEXT\n}\n print(1)\nend",
        "provide {read_file: 'real'}\n print(1)\nend",
    ] {
        assert_eq!(lint_codes(quiet, None), Vec::<String>::new(), "{quiet}");
    }
    // The run time takes any string that reads "real".
    for real in ["'real'", "\"real\"", "\"${m}\""] {
        let source = format!("$m = \"real\"\nprovide {{read_file: {real}}}\n print(1)\nend");
        assert_eq!(run(&source).await, "1", "{real}");
    }
    // A string written out in full, with an escaped quote, still isn't one.
    assert_eq!(
        lint_codes(
            "provide {read_file: \"\\\"real\\\"\"}\n print(1)\nend",
            None
        ),
        ["MIX-E1591"]
    );
}

#[test]
fn lint_reads_the_fakes_and_the_body() {
    let codes = lint_codes(
        "provide {read_file: fn($path) = $nowhere}\n print($nobody)\nend",
        None,
    );
    assert_eq!(codes, ["MIX-E1101", "MIX-E1101"]);
}

// ── The manual's recording example ───────────────────────────────────

#[tokio::test]
async fn recording_calls_needs_a_top_level_list() {
    assert_eq!(
        run(r#"
$calls = []
$run = fn($cmd, $opts = nil)
  push($calls, $cmd)
  return ""
end
provide {run: $run}
  run("one")
  run("two")
end
print($calls)
"#)
        .await,
        "[one, two]"
    );
    // The fake may be made in a function, and the list may not.
    assert_eq!(
        run(r#"
$calls = []
fn test_it()
  $run = fn($cmd, $opts = nil)
    push($calls, $cmd)
    return ""
  end
  provide {run: $run}
    run("one")
  end
end
test_it()
print($calls)
"#)
        .await,
        "[one]"
    );
    // A lambda copies the locals of the function it is made in.
    assert_eq!(
        run(r#"
fn test_it()
  $calls = []
  $run = fn($cmd, $opts = nil)
    push($calls, $cmd)
    return ""
  end
  provide {run: $run}
    run("one")
  end
  return $calls
end
print(test_it())
"#)
        .await,
        "[]"
    );
}

/// A lambda made in a block body, in a function, still finds its variables.
#[tokio::test]
async fn a_lambda_captures_through_the_block() {
    assert_eq!(
        run(r#"
fn maker($size)
  return fn()
    provide {read_file: fn($path) = $size}
      return read_file("x")
    end
  end
end
$f = maker(50)
print($f())
"#)
        .await,
        "50"
    );
}

// ── Helpers ──────────────────────────────────────────────────────────

/// A directory outside any `test` or `tests` one, so the file rule can be
/// checked both ways.
fn tempdir(what: &str) -> std::path::PathBuf {
    thread_local!(static NEXT: RefCell<u32> = const { RefCell::new(0) });
    let n = NEXT.with(|n| {
        *n.borrow_mut() += 1;
        *n.borrow()
    });
    let dir = std::env::temp_dir().join(format!(
        "mix-provide-{what}-{}-{:?}-{n}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(dir).unwrap()
}

/// A shell for sourced files: a line `TOUCH path` creates the file.
struct TouchShell;

impl ShellHandler for TouchShell {
    fn classify(
        &self,
        line: &str,
        _aliases: &HashMap<String, String>,
    ) -> Result<ShellLineKind, String> {
        Ok(if line.starts_with("TOUCH ") {
            ShellLineKind::Shell
        } else if line.trim().is_empty() {
            ShellLineKind::Empty
        } else {
            ShellLineKind::Mix
        })
    }

    fn execute_shell(
        &self,
        line: &str,
        _aliases: &HashMap<String, String>,
        _vars: &dyn ShellVarResolver,
    ) -> Result<ShellExecResult, String> {
        let path = line.trim_start_matches("TOUCH ").trim();
        std::fs::write(path, "").map_err(|e| e.to_string())?;
        Ok(ShellExecResult::Status(0))
    }

    fn validate_shell(
        &self,
        _line: &str,
        _aliases: &HashMap<String, String>,
    ) -> Result<(), String> {
        Ok(())
    }
}
