// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! What each function may touch (`mix lint --needs`) and the file's
//! `-- lint: needs` declaration (MIX-W2320).

use mix::analyzer::{AnalyzerConfig, Diagnostic, FunctionNeeds, NeedsKind, analyze};
use mix::lexer::Lexer;
use mix::parser::Parser;
use std::path::{Path, PathBuf};

fn run(src: &str, file: &str, cfg: &AnalyzerConfig) -> (Vec<FunctionNeeds>, Vec<Diagnostic>) {
    let tokens = Lexer::new(src).tokenize().expect("lexes");
    let stmts = Parser::new(tokens, src).parse_program().expect("parses");
    let cfg = AnalyzerConfig {
        source: Some(src.to_string()),
        needs: true,
        ..cfg.clone()
    };
    let found = analyze(&stmts, Some(file), &cfg);
    (found.needs, found.diagnostics)
}

fn needs(src: &str) -> Vec<FunctionNeeds> {
    run(src, "test.mix", &AnalyzerConfig::default()).0
}

/// `fs-read bus ?`: the classes, then `?` for an unknown.
fn short(found: &FunctionNeeds) -> String {
    let mut out: Vec<&str> = found.classes.iter().map(|c| c.class).collect();
    if found.unknown.is_some() {
        out.push("?");
    }
    out.join(" ")
}

/// The one function or handler `title` (`fn f`, `on cmd`) of `src`.
fn of(src: &str, title: &str) -> String {
    pick(&needs(src), title)
}

fn pick(found: &[FunctionNeeds], title: &str) -> String {
    let hits: Vec<_> = found.iter().filter(|n| n.title() == title).collect();
    assert_eq!(hits.len(), 1, "one {title} in {found:?}");
    short(hits[0])
}

/// The needs of `fn f` with this body.
fn body(body: &str) -> String {
    of(&format!("fn f($p, $q)\n{body}\nend\n"), "fn f")
}

fn check(cases: &[(&str, &str)]) {
    for (src, want) in cases {
        assert_eq!(body(src), *want, "{src}");
    }
}

fn describe(src: &str) -> Vec<String> {
    needs(src)
        .iter()
        .map(|n| format!("{}: {}: {}", n.line, n.title(), n.describe()))
        .collect()
}

fn tree(tag: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mix-lint-needs-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (name, src) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, src).unwrap();
    }
    dir
}

fn needs_at(dir: &Path, src: &str) -> Vec<FunctionNeeds> {
    let file = dir.join("main.mix");
    run(src, file.to_str().unwrap(), &AnalyzerConfig::default()).0
}

// ── what a function does itself ──────────────────────────────────────

#[test]
fn builtins_carry_their_own_class() {
    check(&[
        ("return upper($p)", ""),
        ("return read_file($p)", "fs-read"),
        ("write_file($p, $q)", "fs-write"),
        ("return run_argv([$p])", "process"),
        ("return env(\"HOME\")", "env"),
        ("return db_query($p)", "db"),
        ("return bus_call($p, {})", "bus"),
        ("publish($p, $q)", "bus"),
        // Dot syntax for a builtin is the same call.
        ("return $p.read_file()", "fs-read"),
    ]);
}

#[test]
fn the_reserved_bus_names_are_bus() {
    check(&[
        ("reply(0, \"ok\")", "bus"),
        ("return port_exists($p)", "bus"),
        ("bus_reconnect()", "bus"),
        ("noded_register($p)", "bus"),
        ("subscribe($p)", "bus"),
        ("unsubscribe($p)", "bus"),
    ]);
}

#[test]
fn stopping_and_finding_code_are_no_need() {
    check(&[
        ("exit(1)", ""),
        ("panic(\"no\")", ""),
        ("return script_path()", ""),
        ("$m = require(\"nowhere.mix\")", ""),
        // A computed path can load anything, so it is unknown, not fs-read.
        ("$m = require($p)", "?"),
    ]);
}

#[test]
fn shell_syntax_is_process() {
    check(&[
        ("sh \"ls\"", "process"),
        ("$x = sh \"ls\"", "process"),
        ("$x = $(ls)", "process"),
        ("$x = <<END\nnow $(date)\nEND", "process"),
        // Only a heredoc runs it. In quotes it is text.
        ("print(\"now $(date)\")", ""),
        ("export NAME = $p", "process"),
        ("print($p) | cat", "process"),
    ]);
}

#[test]
fn send_forms_are_bus_and_their_operands_count() {
    check(&[
        ("send \"svc\" cmd", "bus"),
        ("emit \"svc\" cmd", "bus"),
        ("$x = send \"svc\" cmd a=1", "bus"),
        ("address \"svc\"\n  cmd a=1\nend", "bus"),
        (
            "return send \"svc\" cmd body=read_file(\"x\")",
            "fs-read bus",
        ),
        ("send env(\"SVC\") cmd", "env bus"),
        ("emit \"svc\" cmd body=read_file($p)", "fs-read bus"),
        ("address \"svc\"\n  cmd a=read_file($p)\nend", "fs-read bus"),
        ("sh read_file($p)", "fs-read process"),
    ]);
}

#[test]
fn every_expression_position_is_walked() {
    check(&[
        ("if false then write_file($p, $q) end", "fs-write"),
        (
            "$x = if read_file($p) == \"\" then 1 else env(\"A\") end",
            "fs-read env",
        ),
        ("$x = $p ? read_file($p) : env(\"A\")", "fs-read env"),
        ("$x = {a: [read_file($p)]}", "fs-read"),
        ("$x[read_file($p)] = 1", "fs-read"),
        ("$x = $p[read_file($p)]", "fs-read"),
        ("sh \"true\" && write_file($p, $q)", "fs-write process"),
        ("read_file($p) || write_file($p, $q)", "fs-read fs-write"),
        (
            "try\n  read_file($p)\ncatch $e\n  write_file($p, $q)\nfinally\n  env(\"A\")\nend",
            "fs-read fs-write env",
        ),
        (
            "select $p\n  when 1 then\n    read_file($p)\n  otherwise\n    env(\"A\")\nend",
            "fs-read env",
        ),
        ("while read_file($p)\n  env(\"A\")\nend", "fs-read env"),
    ]);
    assert_eq!(of("fn f($p = env(\"A\")) = $p\n", "fn f"), "env");
    assert_eq!(of("fn f($p) = read_file($p)\n", "fn f"), "fs-read");
}

#[test]
fn interpolation_is_walked() {
    let with = |body: &str| {
        of(
            &format!("fn load($p) = read_file($p)\nfn f($p)\n{body}\nend\n"),
            "fn f",
        )
    };
    assert_eq!(with("print(\"a ${load(\"x\")}\")"), "fs-read");
    assert_eq!(with("print(\"a ${p[load(\"x\")]}\")"), "fs-read");
    assert_eq!(with("print(\"a ${p ?? env(\"A\")}\")"), "env");
    assert_eq!(with("$x = <<END\na ${load(\"x\")}\nEND"), "fs-read");
    assert_eq!(with("print(\"a ${p.cb(1)}\")"), "?");
    assert_eq!(with("print(\"a ${p.b[0]}\")"), "");
}

#[test]
fn an_included_file_is_a_read_and_unknown() {
    check(&[
        ("source $p", "fs-read ?"),
        ("include \"other.mix\"", "fs-read ?"),
    ]);
}

#[test]
fn a_remote_body_is_not_this_host() {
    assert_eq!(
        body("return ssh_mix($p, 'write_file(\"/tmp/x\", \"y\")')"),
        "network"
    );
}

// ── options that add a class ─────────────────────────────────────────

#[test]
fn only_the_options_map_engages_an_option_class() {
    check(&[
        // http_get_file writes its target whatever its options say.
        ("http_get_file($p, $q, {append: false})", "fs-write network"),
        (
            "http_get_file($p, $q, {append: true})",
            "fs-read fs-write network",
        ),
        ("http_get_file($p, $q)", "fs-write network"),
        ("return http_get($p, {ca_file: \"x\"})", "fs-read network"),
        (
            "return http_get($p, {accept: \"x\", ca_file: \"x\"})",
            "network",
        ),
        (
            "return http_get($p, {}, {ca_file: \"x\"})",
            "fs-read network",
        ),
        // The key sits in the body, which is data.
        ("return http_post($p, {ca_file: \"x\"})", "network"),
        ("return http_post($p, $q, {}, {timeout: 5})", "network"),
    ]);
}

#[test]
fn options_lint_cannot_read_are_unknown() {
    check(&[
        ("return http_get($p, $q)", "network ?"),
        ("http_get_file($p, $q, {append: $q})", "fs-write network ?"),
        // The last map decides, and it is readable.
        ("return http_get($p, $q, {timeout: 5})", "network"),
        // Bound once to a literal, so readable too.
        ("$o = {timeout: 5}\nreturn http_get($p, $o)", "network"),
        (
            "$o = {ca_file: \"x\"}\nreturn http_get($p, $o)",
            "fs-read network",
        ),
    ]);
}

// ── calls in the file ────────────────────────────────────────────────

#[test]
fn classes_travel_up_calls_with_the_shortest_path() {
    let src = "fn save($p, $x)\n  write_file($p, $x)\nend\nfn store($x)\n  save(\"a\", $x)\nend\nfn main()\n  print(1)\n  store(2)\nend\n";
    assert_eq!(
        describe(src),
        [
            "1: fn save: fs-write via write_file (2)",
            "4: fn store: fs-write via save (5) > write_file (2)",
            "7: fn main: fs-write via store (9) > save (5) > write_file (2)",
        ]
    );
}

#[test]
fn recursion_ends() {
    let src = "fn even($n)\n  if $n == 0 then return true end\n  return odd($n - 1)\nend\nfn odd($n)\n  if $n == 0 then return read_file(\"x\") end\n  return even($n - 1)\nend\n";
    assert_eq!(of(src, "fn even"), "fs-read");
    assert_eq!(of(src, "fn odd"), "fs-read");
}

#[test]
fn a_bareword_statement_calls_a_function() {
    let src =
        "fn save()\n  write_file(\"a\", \"b\")\nend\nfn f()\n  save\nend\nfn g()\n  other\nend\n";
    assert_eq!(of(src, "fn f"), "fs-write");
    assert_eq!(of(src, "fn g"), "", "a word that names nothing is text");
}

#[test]
fn every_definition_of_a_name_counts() {
    let src = "if $argv then\n  fn go() = read_file(\"x\")\nelse\n  fn go() = env(\"A\")\nend\nfn f() = go()\n";
    assert_eq!(of(src, "fn f"), "fs-read env");
}

#[test]
fn defining_or_registering_runs_nothing() {
    // The body of a handler is not charged to whoever registers it.
    let src = "fn setup()\n  on proc.line\n    reply(0, read_file(\"x\"))\n  end\nend\non timer.tick\n  print(1)\nend\n";
    assert_eq!(of(src, "fn setup"), "");
    assert_eq!(of(src, "on proc.line"), "fs-read bus");
    assert_eq!(of(src, "on timer.tick"), "", "receiving is not a Bus call");
    let src = "fn outer()\n  fn inner() = read_file(\"x\")\n  return 1\nend\n";
    assert_eq!(of(src, "fn outer"), "");
    assert_eq!(of(src, "fn inner"), "fs-read");
}

#[test]
fn an_undefined_name_is_unknown_and_a_send_inside_address() {
    check(&[
        ("host_thing($p)", "?"),
        ("return sum($p)", ""),
        // A local may share a prelude function's name.
        ("$sum = 0\nreturn sum($p)", ""),
    ]);
}

#[test]
fn a_shell_extension_is_unknown() {
    let cfg = AnalyzerConfig {
        extensions: vec!["ai".to_string()],
        ..AnalyzerConfig::default()
    };
    let (found, _) = run("fn f() = ai(\"q\")\n", "test.mix", &cfg);
    assert_eq!(pick(&found, "fn f"), "?");
}

// ── function values ──────────────────────────────────────────────────

#[test]
fn a_lambda_is_charged_where_it_is_called() {
    check(&[
        ("return map($p, fn($x) = read_file($x))", "fs-read"),
        ("$g = fn($x) = read_file($x)\nreturn map($p, $g)", "fs-read"),
        ("$g = fn($x) = read_file($x)\nreturn $g(1)", "fs-read"),
        ("$g = fn($x) = read_file($x)\nreturn g(1)", "fs-read"),
        ("return (fn($x) = read_file($x))(1)", "fs-read"),
        ("return map($p, $q)", "?"),
        ("return $q(1)", "?"),
        ("return q(1)", "?"),
        // Storing a function in a list is not calling it.
        ("push($p, $q)", ""),
    ]);
}

#[test]
fn a_lambda_nobody_calls_here_is_listed_on_its_own() {
    let src = "fn make()\n  return fn() = read_file(\"x\")\nend\nfn run_it()\n  $f = make()\n  return $f()\nend\n";
    let found = needs(src);
    assert_eq!(
        pick(&found, "fn make"),
        "",
        "making a closure reads nothing"
    );
    assert_eq!(pick(&found, "fn run_it"), "?");
    assert_eq!(pick(&found, "fn <lambda>"), "fs-read");
    let lambda = found.iter().find(|n| n.kind == NeedsKind::Lambda).unwrap();
    assert_eq!(lambda.line, 2);
    // One that is called is part of its caller, and not listed.
    let called = needs("fn f($p) = map($p, fn($x) = read_file($x))\n");
    assert_eq!(called.len(), 1, "{called:?}");
}

#[test]
fn a_parameter_shadows_a_function_of_its_name() {
    let src = "fn save() = write_file(\"a\", \"b\")\nfn f($save) = save()\nfn g()\n  $save = save()\n  return $save\nend\n";
    assert_eq!(of(src, "fn f"), "fs-write ?");
    assert_eq!(of(src, "fn g"), "fs-write", "a result is not a function");
}

// ── modules ──────────────────────────────────────────────────────────

const CORE: &str = "$cfg = read_file(\"cfg\")\nfn _spawn($a) = run_argv($a)\nfn start($a)\n  return _spawn($a)\nend\nfn pure($a) = upper($a)\n$hook = fn() = env(\"A\")\n";

#[test]
fn a_module_call_carries_what_the_export_touches() {
    let dir = tree("core", &[("core.mix", CORE)]);
    let found = needs_at(
        &dir,
        "$core = require(\"core.mix\")\non av.execute\n  $r = $core.start([\"x\"])\n  reply(0, $r)\nend\nfn f() = $core.pure(\"x\")\nfn g()\n  $core.start([1])\nend\nfn h() = $core.hook()\nfn i() = \"${core.start(1)}\"\nfn j($l) = map($l, $core.start)\n",
    );
    assert_eq!(pick(&found, "on av.execute"), "process bus");
    // Neither the module's own start-up read nor its other functions.
    assert_eq!(pick(&found, "fn f"), "");
    assert_eq!(pick(&found, "fn g"), "process", "a statement call");
    assert_eq!(pick(&found, "fn h"), "?", "an exported variable");
    assert_eq!(pick(&found, "fn i"), "process");
    assert_eq!(pick(&found, "fn j"), "process");
    let handler = &found[0];
    let path = handler.classes[0].path.join(" > ");
    assert!(path.starts_with("$core.start (3) > _spawn ("), "{path}");
    assert!(path.ends_with("core.mix:2)"), "{path}");
}

#[test]
fn a_nested_module_and_a_cycle_resolve() {
    let dir = tree(
        "nested",
        &[
            (
                "lib/a.mix",
                "$b = require(\"b.mix\")\nfn top($x) = $b.low($x)\n",
            ),
            (
                "lib/b.mix",
                "$a = require(\"a.mix\")\nfn low($x) = read_file($x)\nfn back($x) = $a.top($x)\n",
            ),
        ],
    );
    let found = needs_at(
        &dir,
        "$a = require(\"lib/a.mix\")\nfn f() = $a.top(1)\nfn g() = $a.b.low(1)\nfn h() = $a.b.back(1)\n",
    );
    for title in ["fn f", "fn g", "fn h"] {
        assert_eq!(pick(&found, title), "fs-read", "{title}");
    }
}

#[test]
fn only_a_single_literal_require_is_followed() {
    let dir = tree("bound", &[("core.mix", CORE)]);
    for (src, why) in [
        (
            "$m = require(\"core.mix\")\n$m = require(\"core.mix\")\nfn f() = $m.start(1)\n",
            "bound twice",
        ),
        (
            "$m = require($1)\nfn f() = $m.start(1)\n",
            "a computed path",
        ),
        (
            "$m = require(\"core.mix\")\nfn f($m) = $m.start(1)\n",
            "a parameter",
        ),
        ("fn f() = require(\"core.mix\").start(1)\n", "no variable"),
        (
            "$m = require(\"gone.mix\")\nfn f() = $m.start(1)\n",
            "a missing file",
        ),
        (
            "$m = require(\"core.mix\")\nsource \"x.mix\"\nfn f() = $m.start(1)\n",
            "source may rebind it",
        ),
    ] {
        assert_eq!(pick(&needs_at(&dir, src), "fn f"), "?", "{why}");
    }
}

#[test]
fn a_member_of_anything_else_is_unknown() {
    // A map may hold the member; if not, a function takes the object first.
    let src = "fn save($x) = write_file(\"a\", $x)\nfn f($p) = $p.save()\nfn g() = \"a\".save()\nfn h($p) = $p.nothing()\n";
    assert_eq!(of(src, "fn f"), "fs-write ?");
    assert_eq!(of(src, "fn g"), "fs-write", "text has no members");
    assert_eq!(of(src, "fn h"), "?");
}

#[test]
fn a_shared_configuration_reads_each_module_once() {
    let dir = tree("cache", &[("core.mix", CORE)]);
    let cfg = AnalyzerConfig::default();
    let src = "$m = require(\"core.mix\")\nfn f() = $m.start(1)\n";
    let file = dir.join("main.mix");
    let file = file.to_str().unwrap();
    assert_eq!(pick(&run(src, file, &cfg).0, "fn f"), "process");
    std::fs::remove_file(dir.join("core.mix")).unwrap();
    std::fs::write(dir.join("core.mix"), "fn start($a) = 1\n").unwrap();
    assert_eq!(pick(&run(src, file, &cfg).0, "fn f"), "process");
    let fresh = AnalyzerConfig::default();
    assert_eq!(pick(&run(src, file, &fresh).0, "fn f"), "");
}

// ── the declaration ──────────────────────────────────────────────────

/// (code, line, message) of the findings about `needs`.
fn findings(src: &str) -> Vec<(&'static str, usize, String)> {
    run(src, "test.mix", &AnalyzerConfig::default())
        .1
        .into_iter()
        .filter(|d| ["MIX-W2320", "MIX-E1601", "MIX-D3019"].contains(&d.code))
        .map(|d| (d.code, d.line.unwrap(), d.message))
        .collect()
}

const WRITER: &str = "fn load($p) = read_file($p)\nfn save($p, $x)\n  write_file($p, $x)\nend\nfn both($p)\n  save($p, load($p))\nend\n";

#[test]
fn no_declaration_no_finding() {
    assert_eq!(findings(WRITER), []);
}

#[test]
fn an_undeclared_class_is_a_warning_with_its_path() {
    let found = findings(&format!("-- lint: needs fs-read\n{WRITER}"));
    assert_eq!(
        found,
        [
            (
                "MIX-W2320",
                3,
                "fn save reaches fs-write, which `-- lint: needs fs-read` does not declare: write_file (4)".to_string()
            ),
            (
                "MIX-W2320",
                6,
                "fn both reaches fs-write, which `-- lint: needs fs-read` does not declare: save (7) > write_file (4)".to_string()
            ),
        ]
    );
    assert_eq!(
        findings(&format!("-- lint: needs fs-read, fs-write\n{WRITER}")),
        []
    );
    // A class nobody uses is not a finding.
    assert_eq!(
        findings(&format!("-- lint: needs fs-read fs-write bus\n{WRITER}")),
        []
    );
}

#[test]
fn needs_none_covers_functions_handlers_and_stored_lambdas() {
    let src = "#!/usr/bin/env mix\n-- version: 1.0.0\n-- lint: needs none\n\nfn ok($x) = upper($x)\non a.b\n  reply(0, \"x\")\nend\n$table = {go: fn() = read_file(\"x\")}\n";
    let found = findings(src);
    let lines: Vec<_> = found.iter().map(|(code, line, _)| (*code, *line)).collect();
    assert_eq!(lines, [("MIX-W2320", 6), ("MIX-W2320", 9)], "{found:?}");
}

#[test]
fn an_unknown_is_never_a_finding() {
    let src = "-- lint: needs none\nfn f($cb) = $cb()\nfn g($m) = $m.save()\n";
    assert_eq!(findings(src), []);
    assert_eq!(of(src, "fn f"), "?");
}

#[test]
fn the_warning_can_be_suppressed_like_any_other() {
    let src = "-- lint: needs none\n-- lint: ignore MIX-W2320\nfn f() = read_file(\"x\")\nfn g() = env(\"A\")\n";
    let found = findings(src);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1, 4);
}

#[test]
fn a_malformed_declaration_is_refused_and_checks_nothing() {
    for (src, want) in [
        ("-- lint: needs\n", "names no class"),
        ("-- lint: needs files\n", "`files`, which is not a class"),
        ("-- lint: needs pure\n", "`pure`, which is not a class"),
        ("-- lint: needs none, bus\n", "cannot list a class as well"),
    ] {
        let found = findings(&format!("{src}{WRITER}"));
        assert_eq!(found.len(), 1, "{src}: {found:?}");
        assert_eq!((found[0].0, found[0].1), ("MIX-E1601", 1), "{src}");
        assert!(found[0].2.contains(want), "{src}: {}", found[0].2);
    }
    // Below code it may be meant for one function, which is no form yet.
    let found = findings(&format!("$x = 1\n-- lint: needs none\n{WRITER}"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].2.contains("above the first line of code"));
    // The first declaration holds, the second is refused.
    let found = findings(&format!(
        "-- lint: needs fs-read, fs-write\n-- lint: needs none\n{WRITER}"
    ));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].0, found[0].1), ("MIX-E1601", 2));
}

#[test]
fn the_declaration_is_checked_when_the_list_is_not_asked_for() {
    let src = "-- lint: needs none\nfn f() = read_file(\"x\")\n";
    let tokens = Lexer::new(src).tokenize().unwrap();
    let stmts = Parser::new(tokens, src).parse_program().unwrap();
    let cfg = AnalyzerConfig {
        source: Some(src.to_string()),
        ..AnalyzerConfig::default()
    };
    let found = analyze(&stmts, Some("test.mix"), &cfg);
    assert!(found.needs.is_empty());
    assert_eq!(found.diagnostics.len(), 1, "{:?}", found.diagnostics);
    assert_eq!(found.diagnostics[0].code, "MIX-W2320");
}
