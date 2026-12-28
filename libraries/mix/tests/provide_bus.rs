// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `provide` for Bus messages (`mix man provide`, "Bus messages"): every route
//! a script can send by, on a host with no Bus and on one whose Bus must not
//! be touched.

use std::cell::RefCell;
use std::rc::Rc;

use mix::analyzer::{AnalyzerConfig, analyze};
use mix::ast::Stmt;
use mix::error::{MixError, MixResult};
use mix::evaluator::{BusFuture, BusHandler, Evaluator, IncomingEvent, SharedBuf};
use mix::lexer::Lexer;
use mix::parser::Parser;
use mix::value::Value;

/// Records every message that reaches the real Bus.
#[derive(Default)]
struct RealBus(RefCell<Vec<String>>);

impl BusHandler for RealBus {
    fn send<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        _args: &'a Value,
    ) -> BusFuture<'a, MixResult<(i32, Value)>> {
        self.0.borrow_mut().push(format!("send {target} {command}"));
        Box::pin(async { Ok((0, Value::String("real".into()))) })
    }
    fn emit<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        _args: &'a Value,
    ) -> BusFuture<'a, MixResult<()>> {
        self.0.borrow_mut().push(format!("emit {target} {command}"));
        Box::pin(async { Ok(()) })
    }
    fn port_exists<'a>(&'a self, target: &'a str) -> BusFuture<'a, MixResult<bool>> {
        self.0.borrow_mut().push(format!("port_exists {target}"));
        Box::pin(async { Ok(true) })
    }
    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
        Box::pin(async { None })
    }
}

fn parse(source: &str) -> Vec<Stmt> {
    let tokens = Lexer::new(source).tokenize().expect("lexes");
    Parser::new(tokens, source)
        .parse_program()
        .unwrap_or_else(|e| panic!("{source}: {e}"))
}

async fn run_on(source: &str, bus: Option<Rc<RealBus>>) -> Result<String, MixError> {
    let out = SharedBuf::new();
    let mut eval = Evaluator::with_output(Box::new(out.clone()), Box::new(SharedBuf::new()));
    if let Some(bus) = bus {
        eval.set_bus_handler(bus);
    }
    eval.execute(&parse(source)).await?;
    Ok(out.to_string_lossy().trim_end().to_string())
}

/// Run on a host with no Bus, then on one with a Bus, which must stay quiet.
async fn run(source: &str) -> String {
    let without = run_on(source, None)
        .await
        .unwrap_or_else(|e| panic!("no Bus: {source}\n{e}"));
    let bus = Rc::new(RealBus::default());
    let with = run_on(source, Some(bus.clone()))
        .await
        .unwrap_or_else(|e| panic!("with a Bus: {source}\n{e}"));
    assert_eq!(without, with, "{source}");
    assert_eq!(*bus.0.borrow(), Vec::<String>::new(), "{source}");
    without
}

async fn refusal(source: &str) -> (String, String) {
    let bus = Rc::new(RealBus::default());
    let end = run_on(source, Some(bus.clone())).await;
    assert_eq!(*bus.0.borrow(), Vec::<String>::new(), "{source}");
    match end {
        Err(MixError::Structured(info)) => (info.code.clone(), info.message.clone()),
        other => panic!("{source}\n{other:?}"),
    }
}

/// A block whose fake `send` prints what it gets, and answers with `answer`.
fn with_send(answer: &str, body: &str) -> String {
    format!(
        "$send = fn($target, $command, $args)\n \
         print(\"${{target}} ${{command}} \" .. json_encode($args))\n return {answer}\nend\n\
         provide {{send: $send}}\n{body}\nend"
    )
}

const OK: &str = "{rc: 0, result: 14, reply: {size: 14}}";

#[tokio::test]
async fn send_reaches_the_fake_and_reads_back_its_answer() {
    let out = run(&with_send(
        OK,
        "send \"settingsd\" settings.get key=\"font.size\"\n\
         print($rc)\nprint($result)\nprint($reply.size)",
    ))
    .await;
    assert_eq!(
        out,
        "settingsd settings.get {\"key\":\"font.size\"}\n0\n14\n14"
    );
    // The expression form gives the result.
    assert_eq!(
        run(&with_send(OK, "$x = send \"a\" b.c\nprint($x)")).await,
        "a b.c {}\n14"
    );
}

#[tokio::test]
async fn timeout_is_checked_and_taken_out() {
    assert_eq!(
        run(&with_send(OK, "send \"a\" b.c one=1 timeout=5 2")).await,
        "a b.c {\"_1\":2,\"one\":1}"
    );
    let end = run_on(&with_send(OK, "send \"a\" b.c timeout=\"soon\""), None).await;
    assert!(end.unwrap_err().to_string().contains("timeout="));
}

#[tokio::test]
async fn a_failed_send_is_an_answer() {
    for rc in [10, -1, -2, -3, i32::MAX, i32::MIN] {
        let out = run(&with_send(
            &format!("{{rc: {rc}, result: \"no\", reply: nil}}"),
            "send \"a\" b.c\nprint($rc)\nprint($result)\nprint($reply)",
        ))
        .await;
        assert_eq!(out, format!("a b.c {{}}\n{rc}\nno\nnil"));
    }
    // A reply with an `rc` of its own is only a reply.
    let out = run(&with_send(
        "{rc: 0, result: \"ok\", reply: {rc: 10}}",
        "send \"a\" b.c\nprint($rc)\nprint($reply.rc)",
    ))
    .await;
    assert_eq!(out, "a b.c {}\n0\n10");
}

#[tokio::test]
async fn any_other_answer_is_refused() {
    for (answer, says) in [
        ("nil", "got nil"),
        ("14", "got number"),
        ("{rc: 0, result: 1}", "with all three"),
        ("{result: 1, reply: 1}", "with all three"),
        ("{rc: 0, result: 1, reply: 1, extra: 1}", "got 'extra'"),
        ("{rc: \"0\", result: 1, reply: 1}", "whole number"),
        ("{rc: 0.5, result: 1, reply: 1}", "whole number"),
        ("{rc: 2147483648, result: 1, reply: 1}", "whole number"),
        ("{rc: -2147483649, result: 1, reply: 1}", "whole number"),
    ] {
        for call in ["send \"a\" b.c", "publish(\"t\", \"b\")", "clip_get()"] {
            let (code, msg) = refusal(&with_send(answer, call)).await;
            assert_eq!(code, "PROVIDE_REPLY", "{answer}: {msg}");
            assert!(msg.contains(says), "{answer}: {msg}");
        }
    }
}

#[tokio::test]
async fn a_raise_in_the_fake_is_an_error_not_a_failed_send() {
    for call in [
        "send \"a\" b.c",
        "address \"a\"\n b.c\nend",
        "publish(\"t\", \"b\")",
        "clip_get()",
    ] {
        let (code, _) = refusal(&format!(
            "provide {{send: fn($target, $command, $args) = raise(\"WRONG_CALL\", \"x\")}}\n \
             {call}\nend"
        ))
        .await;
        assert_eq!(code, "WRONG_CALL", "{call}");
    }
    let (code, _) = refusal(
        "provide {emit: fn($target, $command, $args) = raise(\"WRONG_CALL\", \"x\")}\n \
         emit \"a\" b.c\nend",
    )
    .await;
    assert_eq!(code, "WRONG_CALL");
}

#[tokio::test]
async fn address_lines_go_to_the_same_fake() {
    let out = run(&with_send(
        OK,
        "address \"svc\"\n  item.get key=1\nend\nprint($rc)\nprint($reply.size)",
    ))
    .await;
    assert_eq!(out, "svc item.get {\"key\":1}\n0\n14");
    // An unknown function called while the address is open is a send as well.
    let out = run(&with_send(
        OK,
        "address \"svc\"\n  item.set value=missing(7)\nend\nprint($reply.size)",
    ))
    .await;
    assert_eq!(
        out,
        "svc missing {\"_0\":7}\nsvc item.set {\"value\":14}\n14"
    );
    // Through a function, where the call has the method form.
    let out = run(&with_send(
        OK,
        "fn f($x) return $x.missing(8) end\naddress \"svc\"\n  item.set value=f(7)\nend",
    ))
    .await;
    assert_eq!(
        out,
        "svc missing {\"_0\":7,\"_1\":8}\nsvc item.set {\"value\":14}"
    );
}

#[tokio::test]
async fn publish_goes_to_the_send_fake_as_its_message() {
    let out = run(&with_send(
        "{rc: 7, result: \"queued\", reply: {n: 1}}",
        "$back = publish(\"a.topic\", \"body\", {retain: true})\n\
         print($back)\nprint($rc)\nprint($result)\nprint($reply)",
    ))
    .await;
    assert_eq!(
        out,
        "noded topic.publish {\"body\":\"---\\ncommand: a.topic\\n---\\nbody\",\
         \"name\":\"a.topic\",\"retain\":\"true\"}\n7\n7\nqueued\nnil"
    );
    // Its own checks still run first.
    let end = run_on(&with_send(OK, "publish(\"a\\nb\", \"x\")"), None).await;
    assert!(end.unwrap_err().to_string().contains("newlines"));
}

#[tokio::test]
async fn the_clipboard_goes_to_the_send_fake_as_its_message() {
    let out = run(&with_send(
        "{rc: 0, result: nil, reply: {encoding: \"utf8\", eof: true, data: \"text\"}}",
        "print(clip_get())\nprint(clip_get(\"primary\"))",
    ))
    .await;
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4, "{out}");
    assert!(
        lines[0].starts_with("clipd clipboard.get {\"body\":"),
        "{out}"
    );
    assert_eq!(lines[1], "text");
    assert!(lines[2].contains("primary"), "{out}");
    let out = run(&with_send(OK, "print(clip_set(\"new\"))")).await;
    assert!(out.starts_with("clipd clipboard.set "), "{out}");
    assert!(out.contains("new") && out.ends_with("true"), "{out}");
    // A failed answer is the clipboard's own error.
    let end = run_on(
        &with_send("{rc: 10, result: \"EMPTY\", reply: nil}", "clip_get()"),
        None,
    )
    .await;
    assert!(end.unwrap_err().to_string().contains("EMPTY"));
}

/// Two mistakes at once: the missing Bus is named first, as it always was.
#[tokio::test]
async fn without_a_block_the_clipboard_asks_for_a_bus_first() {
    const BAD: &str = "clip_get(\"a\", \"b\")";
    let end = run_on(BAD, None).await.unwrap_err().to_string();
    assert!(end.contains("requires a local Bus connection"), "{end}");
    let bus = Rc::new(RealBus::default());
    let end = run_on(BAD, Some(bus.clone())).await.unwrap_err();
    assert!(end.to_string().contains("expected selection"), "{end}");
    // Inside a block the fake needs no Bus, so the arguments are what is wrong.
    let end = run_on(&with_send(OK, BAD), None).await.unwrap_err();
    assert!(end.to_string().contains("expected selection"), "{end}");
    assert_eq!(*bus.0.borrow(), Vec::<String>::new());
    // A cancelled block is no longer open.
    let mut eval = Evaluator::with_output(Box::new(SharedBuf::new()), Box::new(SharedBuf::new()));
    let slow = parse("provide {time: fn() = 1}\n sleep(60)\nend");
    let cut = tokio::time::timeout(std::time::Duration::from_millis(30), eval.execute(&slow)).await;
    assert!(cut.is_err());
    drop(cut);
    let end = eval.execute(&parse(BAD)).await.unwrap_err().to_string();
    assert!(end.contains("requires a local Bus connection"), "{end}");
}

/// The code under test may catch these; the block must fail all the same.
#[tokio::test]
async fn a_caught_refusal_or_bad_answer_fails_the_block() {
    for (answer, call, code) in [
        (OK, "emit \"a\" b.c", "PROVIDE_UNFAKED"),
        (OK, "port_exists(\"a\")", "PROVIDE_UNFAKED"),
        ("nil", "send \"a\" b.c", "PROVIDE_REPLY"),
        ("nil", "clip_get()", "PROVIDE_REPLY"),
    ] {
        let (got, msg) = refusal(&with_send(
            answer,
            &format!("try\n {call}\n catch $e\n end"),
        ))
        .await;
        assert_eq!(got, code, "{call}: {msg}");
        assert!(msg.ends_with("raises it as it ends"), "{call}: {msg}");
    }
}

#[tokio::test]
async fn an_entry_of_their_own_wins_over_the_send_fake() {
    let out = run(
        "provide {send: fn($target, $command, $args) = raise(\"X\", \"x\"), \
         publish: fn($topic, $body = nil, $opts = nil) = $topic, \
         clip_get: fn($selection_or_mime = nil, $mime = nil) = \"mine\"}\n \
         print(publish(\"t\", \"b\"))\n print(clip_get())\nend",
    )
    .await;
    assert_eq!(out, "t\nmine");
}

#[tokio::test]
async fn emit_ignores_the_answer_and_leaves_the_status_alone() {
    let out = run("$rc = 5\n$emit = fn($target, $command, $args)\n \
         print(\"${target} ${command} \" .. json_encode($args))\n return \"anything\"\nend\n\
         provide {emit: $emit}\n emit \"a\" b.c key=1\nend\nprint($rc)")
    .await;
    assert_eq!(out, "a b.c {\"key\":1}\n5");
}

#[tokio::test]
async fn a_send_fake_closes_the_rest_of_the_bus() {
    for call in [
        "emit \"a\" b.c",
        "bus_call(\"b.c\")",
        "port_exists(\"a\")",
        "bus_reconnect()",
        "noded_register(\"a\")",
        "subscribe(\"a\")",
        "unsubscribe(\"a\")",
        "reply(\"x\")",
    ] {
        let (code, msg) = refusal(&with_send(OK, call)).await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{call}: {msg}");
        assert!(msg.contains("bus class"), "{call}: {msg}");
    }
    // The other way round: only emit is faked.
    let emit = "{emit: fn($target, $command, $args) = nil}";
    for call in ["send \"a\" b.c", "publish(\"t\", \"b\")", "clip_get()"] {
        let (code, msg) = refusal(&format!("provide {emit}\n {call}\nend")).await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{call}: {msg}");
    }
}

#[tokio::test]
async fn real_reaches_the_bus() {
    let bus = Rc::new(RealBus::default());
    let out = run_on(
        "provide {emit: fn($target, $command, $args) = nil, send: \"real\"}\n \
         emit \"a\" b.c\n send \"a\" b.d\n print($result)\nend\n\
         provide {send: fn($target, $command, $args) = {rc: 0, result: 1, reply: 1}, \
         publish: \"real\"}\n send \"a\" b.e\n publish(\"t\", \"b\")\nend",
        Some(bus.clone()),
    )
    .await
    .unwrap();
    assert_eq!(out, "real");
    assert_eq!(*bus.0.borrow(), ["send a b.d", "send noded topic.publish"]);
}

#[tokio::test]
async fn a_send_fake_that_sends_is_refused() {
    // The message names the call the fake made, and the fake's own key.
    for (body, call) in [
        ("send $target b.c", "send"),
        ("publish(\"t\", \"b\")", "publish"),
        ("$x = clip_get()", "clip_get"),
        ("address $target\n  b.c\n end", "send"),
    ] {
        let (code, msg) = refusal(&format!(
            "$send = fn($target, $command, $args)\n {body}\n return {OK}\nend\n\
             provide {{send: $send}}\n send \"a\" b.c\nend"
        ))
        .await;
        assert_eq!(code, "PROVIDE_UNFAKED", "{body}: {msg}");
        let says = format!("the fake for 'send' calls {call}, which");
        assert!(msg.contains(&says), "{body}: {msg}");
    }
}

/// A `try` around an inner block doesn't hide a bad answer or a call that the
/// outer block's fake may not make; one around the outer block does.
#[tokio::test]
async fn a_send_fakes_faults_belong_to_the_block_that_holds_it() {
    for (body, code) in [
        ("return 1", "PROVIDE_REPLY"),
        ("send $target b.c", "PROVIDE_UNFAKED"),
        ("publish(\"t\", \"b\")", "PROVIDE_UNFAKED"),
    ] {
        let fake = format!("$send = fn($target, $command, $args)\n {body}\nend\n");
        let inner = "provide {time: fn() = 1}\n send \"a\" b.c\n end";
        let (got, msg) = refusal(&format!(
            "{fake}provide {{send: $send}}\n try\n {inner}\n catch $e\n end\nend"
        ))
        .await;
        assert_eq!(got, code, "{body}: {msg}");
        assert!(msg.ends_with("raises it as it ends"), "{body}: {msg}");
        let out = run_on(
            &format!(
                "{fake}try\n provide {{send: $send}}\n {inner}\n end\ncatch $e\n \
                 print(\"caught\")\nend"
            ),
            None,
        )
        .await
        .unwrap();
        assert_eq!(out, "caught", "{body}");
    }
}

#[tokio::test]
async fn the_fake_takes_exactly_the_message() {
    for name in ["send", "emit"] {
        for params in ["", "$target", "$target, $command", "$a, $b, $c, $d"] {
            let source = format!("provide {{{name}: fn({params}) = nil}}\n print(1)\nend");
            let (code, msg) = refusal(&source).await;
            assert_eq!(code, "PROVIDE_ARITY", "{source}: {msg}");
            assert!(msg.contains("fn($target, $command, $args)"), "{msg}");
            let lint: Vec<&str> = analyze(&parse(&source), None, &AnalyzerConfig::default())
                .diagnostics
                .iter()
                .map(|d| d.code)
                .collect();
            assert_eq!(lint, ["MIX-E1592"], "{source}");
        }
    }
}

#[tokio::test]
async fn nested_blocks_and_the_end_of_the_block() {
    let out = run_on(
        "provide {send: fn($target, $command, $args) = {rc: 0, result: \"outer\", reply: nil}}\n \
         provide {send: fn($target, $command, $args) = {rc: 0, result: \"inner\", reply: nil}}\n  \
         send \"a\" b.c\n  print($result)\n end\n \
         provide {time: fn() = 42}\n  send \"a\" b.c\n  print($result)\n end\nend\n\
         send \"a\" b.c\nprint($rc)",
        None,
    )
    .await
    .unwrap();
    // -3: no Bus on this host, so the last send is the real one.
    assert_eq!(out, "inner\nouter\n-3");
}
