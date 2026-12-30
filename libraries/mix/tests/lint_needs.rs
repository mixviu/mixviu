// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! What each function may touch (`mix lint --needs`) and the file's
//! `-- lint: needs` declaration (MIX-W2320).

use mix::analyzer::{AnalyzerConfig, Diagnostic, FunctionNeeds, NeedsCache, NeedsKind, analyze};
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
        // The read is left out. What the file does when it loads is not.
        ("$m = require(\"nowhere.mix\")", "?"),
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
fn a_provide_body_is_followed_and_is_not_bus() {
    check(&[
        (
            "provide {time: fn() = 5}\n  write_file($p, $q)\nend",
            "fs-write",
        ),
        ("provide {time: fn() = 5}\n  len($p)\nend", ""),
    ]);
    // The value of the block may be what the function hands back.
    let src = "fn make()\n  $g = fn() = env(\"HOME\")\n  provide {time: fn() = 5}\n    $g\n  end\nend\n\
               fn f()\n  $make = make()\n  return make()\nend\n";
    assert!(of(src, "fn f").ends_with("?"), "{}", of(src, "fn f"));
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
        "network process"
    );
}

/// The same list closes them in a `provide` block.
#[test]
fn a_builtin_that_does_more_than_its_class_says_counts_for_both() {
    check(&[
        ("return ssh_exec($p, [$q])", "network process"),
        ("return stdin_copy($p)", "fs-write env"),
    ]);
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
            "1: top level: none",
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
    assert!(
        called.iter().all(|n| n.kind != NeedsKind::Lambda),
        "{called:?}"
    );
}

#[test]
fn a_parameter_shadows_a_function_of_its_name() {
    let src = "fn save() = write_file(\"a\", \"b\")\nfn f($save) = save()\nfn g()\n  $save = save()\n  return $save\nend\n";
    assert_eq!(of(src, "fn f"), "fs-write ?");
    assert_eq!(of(src, "fn g"), "fs-write", "its own result is no function");
}

#[test]
fn a_function_that_may_return_one_is_hidden_by_its_own_result() {
    let with = |make: &str| {
        let src = format!("{make}\nfn f()\n  $make = make()\n  return make()\nend\n");
        of(&src, "fn f")
    };
    for make in [
        "fn make() = 1",
        "fn make()\n  print(1)\nend",
        "fn make()\n  $o = {a: 1}\n  $o.b = 2\n  return $o\nend",
        "fn make() = other()\nfn other() = [1]",
        "fn make($n) = $n > 1 ? make($n - 1) : nil",
        "fn make() = sum([1])",
        "fn make() = upper(\"x\")",
        // A function inside it returns for itself.
        "fn make()\n  $l = map([1], fn($x) = $x)\n  return {l: $l}\nend",
        // Nor does a block end with any of these.
        "fn make()\n  $o = fn() = 1\nend",
        "fn make()\n  $o = fn() = 1\n  $o\n  print(1)\nend",
        "fn make()\n  $o = fn() = 1\n  for $i in [1]\n    $o\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  while 1 > 2\n    $o\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  try\n    1\n  catch $e\n    2\n  finally\n    $o\n  end\nend",
        "fn make()\n  fn inner() = fn() = 1\nend",
        "fn make()\n  text\nend",
        "fn make()\n  other\nend\nfn other() = 1",
    ] {
        assert_eq!(with(make), "", "{make}");
    }
    for make in [
        "fn make() = fn() = 1",
        "fn make($p) = $p",
        "fn make() = $elsewhere",
        "fn make()\n  $o = fn() = 1\n  return $o\nend",
        "fn make()\n  if 1 > 2 then\n    return fn() = 1\n  end\n  return 1\nend",
        "fn make() = other()\nfn other() = fn() = 1",
        "fn make() = 1 > 2 ? nil : other()\nfn other($p) = $p.member",
        "fn make() = 1\nif 1 > 2 then\n  fn make() = fn() = 1\nend",
        // A block gives its last value back without a `return`.
        "fn make()\n  $o = fn() = 1\n  $o\nend",
        "fn make()\n  other()\nend\nfn other() = fn() = 1",
        "fn make()\n  1 > 2 ? other() : nil\nend\nfn other() = fn() = 1",
        "fn make()\n  $o = fn() = 1\n  if 1 > 2 then\n    1\n  elif 2 > 1 then\n    if 3 > 2 then\n      $o\n    end\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  if 1 > 2 then\n    1\n  else\n    $o\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  select 1\n  when 1 then\n    $o\n  otherwise\n    2\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  select 1\n  when 2 then\n    2\n  otherwise\n    $o\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  try\n    $o\n  catch $e\n    2\n  end\nend",
        "fn make()\n  $o = fn() = 1\n  try\n    1\n  catch $e\n    $o\n  end\nend",
        "fn make()\n  other() && other()\nend\nfn other() = fn() = 1",
        "fn make()\n  other() || nil\nend\nfn other() = fn() = 1",
        "fn make()\n  other\nend\nfn other() = fn() = 1",
    ] {
        assert_eq!(with(make), "?", "{make}");
    }
    let global = "$o = 1\nfn make()\n  global $o\n  $o = 1\n  return $o\nend";
    assert_eq!(with(global), "?");
}

#[test]
fn a_returned_function_is_not_taken_for_the_one_that_made_it() {
    let dir = tree(
        "make",
        &[(
            "init.mix",
            "fn make() = fn() = env(\"HOME\")\nfn boot()\n  $make = make()\n  return make()\nend\nboot()\n",
        )],
    );
    let found = needs_at(&dir, "require(\"init.mix\")\n");
    assert_eq!(pick(&found, "top level"), "?");
    // The same without a `return` in the maker.
    let src = "fn make()\n  $f = fn() = env(\"HOME\")\n  $f\nend\nfn boot()\n  $make = make()\n  return make()\nend\n";
    assert_eq!(of(src, "fn boot"), "?");
}

#[test]
fn a_top_level_call_finds_the_function_before_the_variable() {
    // Run or `require()`d, a file calls its own variable from its top level
    // only when no function has the name.
    let sources = [
        (
            "make.mix",
            "fn make() = fn() = env(\"HOME\")\n$make = make()\nmake()\n",
            "",
        ),
        ("sum.mix", "$sum = fn($l) = env(\"HOME\")\nsum([1])\n", ""),
        ("only.mix", "$only = fn() = env(\"HOME\")\nonly()\n", "env"),
    ];
    let dir = tree("roles", &sources.map(|(name, src, _)| (name, src)));
    for (name, src, want) in sources {
        assert_eq!(of(src, "top level"), want, "{name}, run");
        let found = needs_at(&dir, &format!("require(\"{name}\")\n"));
        assert_eq!(pick(&found, "top level"), want, "{name}, required");
    }
}

#[test]
fn a_module_variable_hides_a_function_from_the_others() {
    // `$save` is a local of every function of a module, not of its top level.
    let src = "fn save() = 1\n$save = $x.save\nfn f() = save()\nfn g() = \"${save()}\"\nsave()\nprint(\"${save()}\")\n";
    assert_eq!(of(src, "fn f"), "?");
    assert_eq!(of(src, "fn g"), "?");
    assert_eq!(of(src, "top level"), "");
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
    let handler = found.iter().find(|n| n.kind == NeedsKind::Handler).unwrap();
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
        let found = pick(&needs_at(&dir, src), "fn f");
        // The one that loads the module itself also runs its top level.
        let want = if why == "no variable" {
            "fs-read ?"
        } else {
            "?"
        };
        assert_eq!(found, want, "{why}");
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

// ── locals that hide a function ──────────────────────────────────────

#[test]
fn a_call_result_may_hide_the_function_of_its_name() {
    let src = "fn helper() = 0\nfn make_cb() = fn() = env(\"HOME\")\nfn check()\n  $helper = make_cb()\n  return helper()\nend\nfn show()\n  $read_file = fn() = env(\"HOME\")\n  return \"${read_file()}\"\nend\n";
    assert_eq!(of(src, "fn check"), "?");
    assert_eq!(of(src, "fn show"), "env");
    for (value, want) in [
        ("save()", "fs-write"),
        ("save($p)", "fs-write"),
        ("mk()", "fs-write ?"),
        ("$q()", "fs-write ?"),
        ("$q.make()", "fs-write ?"),
        ("get_or($q, 1, nil)", "fs-write ?"),
        ("if $q then mk() else nil end", "fs-write ?"),
        // A result that cannot be a function hides nothing.
        ("trim($p)", "fs-write"),
        ("nil", "fs-write"),
    ] {
        let src = format!(
            "fn mk() = 1\nfn save($x = 1) = write_file(\"a\", $x)\nfn f($p, $q)\n  $save = {value}\n  return save($p)\nend\n"
        );
        assert_eq!(of(&src, "fn f"), want, "$save = {value}");
    }
}

#[test]
fn a_module_that_returns_a_function_hides_one_too() {
    let dir = tree(
        "writer",
        &[(
            "writer.mix",
            "fn make() return fn($p) = write_file($p, \"x\") end\n",
        )],
    );
    let found = needs_at(
        &dir,
        "-- lint: needs none\n$lib = require(\"writer.mix\")\nfn save($p) return $p end\nfn go($out)\n  $save = $lib.make()\n  return save($out)\nend\n",
    );
    assert_eq!(pick(&found, "fn go"), "?");
}

#[test]
fn a_hidden_function_stays_hidden_in_a_lambda_but_not_in_a_nested_function() {
    let src = "fn mk() = 1\nfn save() = 2\nfn f($l)\n  $save = mk()\n  return map($l, fn($x) = save())\nend\nfn g()\n  $save = mk()\n  fn inner() = save()\n  return inner()\nend\n";
    assert_eq!(of(src, "fn f"), "?");
    assert_eq!(of(src, "fn g"), "");
    assert_eq!(of(src, "fn inner"), "");
}

#[test]
fn an_interpolated_call_has_its_own_lookup() {
    let with = |setup: &str, call: &str| {
        of(
            &format!("fn mk() = 1\nfn f($p)\n{setup}\n  return \"${{{call}}}\"\nend\n"),
            "fn f",
        )
    };
    // Builtins cannot be called there, so with no such local it raises.
    assert_eq!(with("", "read_file($p)"), "");
    assert_eq!(with("  $read_file = \"text\"", "read_file($p)"), "");
    assert_eq!(with("  $read_file = mk()", "read_file($p)"), "?");
    assert_eq!(of("fn f($env) = \"${env(1)}\"\n", "fn f"), "?");
    assert_eq!(
        of(
            "fn mk() = 1\nfn save() = 2\nfn f()\n  $save = mk()\n  return \"${save()}\"\nend\n",
            "fn f"
        ),
        "?"
    );
}

#[test]
fn a_top_level_interpolation_finds_no_variable() {
    let dir = tree(
        "interp",
        &[("files.mix", "fn load() = read_file(\"data\")\n")],
    );
    let file = dir.join("main.mix");
    let src = "-- lint: needs none\n$lib = require(\"files.mix\")\n$read_file = $lib.load\nprint(\"${read_file() ?? 42}\")\n";
    let (found, diagnostics) = run(src, file.to_str().unwrap(), &AnalyzerConfig::default());
    assert_eq!(pick(&found, "top level"), "");
    assert!(diagnostics.iter().all(|d| d.code != "MIX-W2320"));
    // A function of a module sees it.
    let found = needs_at(
        &dir,
        "$lib = require(\"files.mix\")\n$read_file = $lib.load\nfn f() = \"${read_file() ?? 42}\"\n",
    );
    assert_eq!(pick(&found, "fn f"), "fs-read");
}

#[test]
fn a_prelude_name_can_be_hidden() {
    assert_eq!(
        of("fn f($sum) = sum([1])\n", "fn f"),
        "?",
        "a parameter comes first"
    );
    // As a module, its functions see its variables as locals.
    let src = "fn mk() = 1\n$sum = mk()\nfn f() = sum([1])\n";
    assert_eq!(of(src, "fn f"), "?");
}

#[test]
fn the_prelude_itself_touches_nothing() {
    let found = needs(include_str!("../std/prelude.mix"));
    assert!(found.len() > 2, "{found:?}");
    for row in &found {
        assert_eq!(short(row), "", "{row:?}");
    }
}

// ── the top level ────────────────────────────────────────────────────

#[test]
fn the_top_level_has_a_line_of_its_own() {
    let src = "fn save() = write_file(\"a\", \"b\")\n$x = 1\nsave()\n";
    assert_eq!(
        describe(src),
        [
            "1: fn save: fs-write via write_file (1)",
            "2: top level: fs-write via save (3) > write_file (1)",
        ]
    );
    let top = needs("print(read_file(\"x\"))\n");
    assert_eq!(top.len(), 1);
    assert_eq!(top[0].kind, NeedsKind::TopLevel);
    assert_eq!(top[0].kind.wire_name(), "top-level");
    assert_eq!(top[0].name, "<top level>");
    assert!(needs("-- only a comment\n").is_empty());
}

#[test]
fn needs_none_covers_what_the_file_does_when_it_runs() {
    for (src, class, path) in [
        (
            "$save = fn($p) = write_file($p, \"x\")\n$save(\"boot\")\n$api = {save: $save}\nfn store($h) return $h.save(\"y\") end\n",
            "fs-write",
            "$save (3) > write_file (2)",
        ),
        (
            "$save = fn() = write_file(\"out\", \"x\")\n$save()\n",
            "fs-write",
            "$save (3) > write_file (2)",
        ),
        (
            "$seen = map([1], fn($p) = read_file($p))\n",
            "fs-read",
            "map (2) > read_file (2)",
        ),
        ("write_file(\"a\", \"b\")\n", "fs-write", "write_file (2)"),
    ] {
        let found = findings(&format!("-- lint: needs none\n{src}"));
        assert_eq!(
            found,
            [(
                "MIX-W2320",
                2,
                format!(
                    "top level reaches {class}, which `-- lint: needs none` does not declare: {path}"
                )
            )],
            "{src}"
        );
    }
    // Its first line of code takes the suppression.
    let src = "-- lint: needs none\n-- lint: ignore MIX-W2320\n$x = 1\nwrite_file(\"a\", \"b\")\n";
    assert_eq!(findings(src), []);
}

#[test]
fn a_lambda_keeps_its_line_until_a_reported_unit_calls_it() {
    let lambdas = |src: &str| {
        needs(src)
            .into_iter()
            .filter(|n| n.kind == NeedsKind::Lambda)
            .map(|n| (n.line, short(&n)))
            .collect::<Vec<_>>()
    };
    // Two that only call each other.
    let pair = "$a = fn($n) = $b($n)\n$b = fn($n) = write_file(\"x\", $a($n))\n";
    let both = vec![(1, "fs-write".to_string()), (2, "fs-write".to_string())];
    assert_eq!(lambdas(pair), both);
    assert_eq!(lambdas(&format!("{pair}$a(1)\n")), []);
    // One that only calls itself.
    let own = "$a = fn($n) = $a(read_file($n))\n";
    assert_eq!(lambdas(own), [(1, "fs-read".to_string())]);
    // One called by a lambda that has a line.
    let chain = "$a = fn($n) = read_file($n)\n$t = {go: fn() = $a(1)}\n";
    assert_eq!(lambdas(chain), [(2, "fs-read".to_string())]);
}

// ── loading a module ─────────────────────────────────────────────────

#[test]
fn a_require_runs_the_module() {
    let dir = tree(
        "init",
        &[
            ("init.mix", "write_file(\"out\", \"x\")\nfn go() = 1\n"),
            ("outer.mix", "$i = require(\"init.mix\")\n"),
            ("value.mix", "return {a: env(\"A\")}\n"),
            ("pure.mix", "fn go() = 1\n"),
            ("broken.mix", "fn go(\n"),
        ],
    );
    let load = |name: &str| {
        pick(
            &needs_at(&dir, &format!("fn f() = require(\"{name}\")\n")),
            "fn f",
        )
    };
    assert_eq!(load("init.mix"), "fs-write");
    assert_eq!(load("outer.mix"), "fs-write");
    assert_eq!(load("value.mix"), "env", "its exports are computed");
    assert_eq!(
        load("pure.mix"),
        "",
        "the read of require itself is left out"
    );
    assert_eq!(load("broken.mix"), "?");
    assert_eq!(load("gone.mix"), "?");
    let found = needs_at(&dir, "$i = require(\"init.mix\")\nfn f() = $i.go()\n");
    assert_eq!(pick(&found, "fn f"), "", "it is loaded already");
    let top = found
        .iter()
        .find(|n| n.kind == NeedsKind::TopLevel)
        .unwrap();
    let path = top.classes[0].path.join(" > ");
    assert!(path.starts_with("require (1) > write_file ("), "{path}");
    assert!(path.ends_with("init.mix:1)"), "{path}");
}

// ── tasks ────────────────────────────────────────────────────────────

#[test]
fn a_task_reaches_the_handlers_of_its_name() {
    let src = "on save async\n  write_file(\"out\", \"x\")\nend\non save\n  env(\"A\")\nend\nfn queue_save() = task_start(\"save\", \"\")\nfn other() = task_start(\"gone\", \"\")\nfn named($n) = task_start($n, \"\")\n";
    // Another file may register the name too, so it is never the whole answer.
    assert_eq!(of(src, "fn queue_save"), "fs-write process env ?");
    assert_eq!(of(src, "fn other"), "process ?");
    assert_eq!(of(src, "fn named"), "process ?");
    let dir = tree(
        "task",
        &[("t.mix", "fn start() = task_start(\"save\", \"\")\n")],
    );
    // A module's task runs a handler of the program that loaded it.
    let found = needs_at(
        &dir,
        "$t = require(\"t.mix\")\non save async\n  env(\"A\")\nend\nfn f() = $t.start()\n",
    );
    assert_eq!(pick(&found, "fn f"), "process ?");
}

#[test]
fn a_task_may_start_handlers_lint_cannot_see() {
    // Served as `svc`, `@.save` is `svc.save`.
    let src = "on svc.save async\n  print(\"ready\")\nend\non @.save\n  env(\"HOME\")\nend\nfn queue() = task_start(\"svc.save\", \"{}\")\n";
    assert_eq!(of(src, "fn queue"), "process ?");
    let dir = tree(
        "worker",
        &[(
            "worker.mix",
            "fn setup()\n  on save async\n    write_file(\"out\", \"x\")\n  end\n  return true\nend\n",
        )],
    );
    let found = needs_at(
        &dir,
        "$w = require(\"worker.mix\")\n$w.setup()\non save async\n  print(\"ready\")\nend\nfn queue()\n  return task_start(\"save\", \"\")\nend\n",
    );
    assert_eq!(pick(&found, "fn queue"), "process ?");
}

// ── more options ─────────────────────────────────────────────────────

#[test]
fn a_multipart_form_field_is_not_an_option() {
    let url = "\"https://example.com\"";
    check(&[
        (
            &format!("http_post_multipart({url}, {{ca_file: \"label\"}}, {{}})"),
            "network",
        ),
        (
            &format!("http_post_multipart({url}, {{}}, {{ca_file: \"label\"}})"),
            "network",
        ),
        (
            &format!("http_post_multipart({url}, {{}}, {{}}, {{ca_file: \"x\"}})"),
            "fs-read network",
        ),
        (
            &format!("http_post_multipart({url}, {{}}, {{}}, {{}}, {{ca_file: \"x\"}})"),
            "fs-read network",
        ),
        (
            &format!("http_post_multipart({url}, $p, $q, {{}}, {{timeout: 5}})"),
            "network",
        ),
    ]);
}

// ── size and spelling of the report ──────────────────────────────────

#[test]
fn a_long_chain_shows_a_short_path() {
    const LONG: usize = 1000;
    let mut src = String::new();
    for i in 0..LONG - 1 {
        src.push_str(&format!("fn f{i}() = f{}()\n", i + 1));
    }
    src.push_str(&format!("fn f{}() = env(\"HOME\")\n", LONG - 1));
    let found = needs(&src);
    let row = |name: &str| found.iter().find(|n| n.name == name).unwrap();
    assert_eq!(
        row("f0").classes[0].path,
        [
            "f1 (1)",
            "f2 (2)",
            "f3 (3)",
            "f4 (4)",
            "f5 (5)",
            "f6 (6)",
            "...",
            "env (1000)"
        ]
    );
    // Eight steps are shown whole, nine are not.
    let whole = &row("f992").classes[0].path;
    assert_eq!(whole.len(), 8);
    assert!(!whole.contains(&"...".to_string()), "{whole:?}");
    assert!(row("f991").classes[0].path.contains(&"...".to_string()));
    let steps: usize = found
        .iter()
        .flat_map(|n| &n.classes)
        .map(|c| c.path.len())
        .sum();
    assert!(steps <= 8 * LONG, "{steps}");
}

#[test]
fn a_path_is_spelled_in_ascii() {
    let found = needs(
        "fn f()\n  $x = <<END\n$(date)\nEND\n  return $x\nend\nfn g($q) = \"${q[1](2)}\"\nfn h($q) = $q[$q](1)\nfn i($q) = (get_or($q, 1, nil))(1)\n",
    );
    let rows: Vec<String> = found.iter().map(FunctionNeeds::describe).collect();
    assert_eq!(
        rows[1..],
        [
            "process via $(...) (2)",
            "none | unknown via q[...] (7)",
            "none | unknown via $q[...] (8)",
            "none | unknown via (...) (9)",
        ]
    );
    assert!(rows.iter().all(|row| row.is_ascii()), "{rows:?}");
}

// ── what a sourced file may change ───────────────────────────────────

#[test]
fn a_sourced_file_may_rebind_or_redefine_anything() {
    let plain = "$cb = fn() = 1\n$o = {timeout: 5}\nfn save() = 1\n";
    let calls = "fn a() = $cb()\nfn b() = http_get(\"u\", {}, $o)\nfn c() = save()\nfn d() = \"x\".save()\n";
    let alone = needs(&format!("{plain}{calls}"));
    let sourcing = needs(&format!("source \"more.mix\"\n{plain}{calls}"));
    for (title, before, after) in [
        ("fn a", "", "?"),
        ("fn b", "network", "network ?"),
        ("fn c", "", "?"),
        ("fn d", "", "?"),
    ] {
        assert_eq!(pick(&alone, title), before, "{title}");
        assert_eq!(pick(&sourcing, title), after, "{title}");
    }
}

#[test]
fn a_sourced_file_may_define_a_prelude_name() {
    let calls = "fn total() = sum([1])\nfn text() = \"${sum([1])}\"\nfn dotted() = [1].sum()\n";
    let alone = needs(calls);
    let sourcing = needs(&format!("source \"override.mix\"\n{calls}"));
    for title in ["fn total", "fn text", "fn dotted"] {
        assert_eq!(pick(&alone, title), "", "{title}");
        assert_eq!(pick(&sourcing, title), "?", "{title}");
    }
    let total = sourcing.iter().find(|n| n.title() == "fn total").unwrap();
    let why = total.unknown.as_ref().unwrap().why;
    assert_eq!(why, "calls a name a sourced file may define");
}

#[test]
fn a_run_reads_only_so_many_modules() {
    let link = |n: usize| format!("$next = require(\"m{n}.mix\")\n");
    let (one, two, three) = (link(2), link(3), link(4));
    let files = [
        ("m1.mix", one.as_str()),
        ("m2.mix", two.as_str()),
        ("m3.mix", three.as_str()),
        ("m4.mix", "$home = env(\"HOME\")\n"),
    ];
    let bytes: u64 = files.iter().map(|(_, src)| src.len() as u64).sum();
    let dir = tree("limits", &files);
    let file = dir.join("main.mix");
    for (modules, max_bytes, want) in [
        (4, bytes, "env"),
        (3, bytes, "?"),
        (4, bytes - 1, "?"),
        (0, bytes, "?"),
    ] {
        let cfg = AnalyzerConfig {
            needs_cache: NeedsCache::with_limits(modules, max_bytes),
            ..AnalyzerConfig::default()
        };
        // The second run of the same cache reads nothing more.
        for _ in 0..2 {
            let found = run("require(\"m1.mix\")\n", file.to_str().unwrap(), &cfg).0;
            assert_eq!(pick(&found, "top level"), want, "{modules} {max_bytes}");
        }
    }
}

#[test]
fn a_module_is_read_again_for_other_host_functions() {
    let dir = tree(
        "hosts",
        &[("m.mix", "fn host_draw() = 1\nfn start() = host_draw()\n")],
    );
    let src = "$m = require(\"m.mix\")\nfn f() = $m.start()\n";
    let file = dir.join("main.mix");
    let file = file.to_str().unwrap();
    let plain = AnalyzerConfig::default();
    let hosted = AnalyzerConfig {
        extensions: vec!["host_draw".to_string()],
        ..plain.clone()
    };
    for _ in 0..2 {
        assert_eq!(pick(&run(src, file, &plain).0, "fn f"), "");
        assert_eq!(pick(&run(src, file, &hosted).0, "fn f"), "?");
    }
}

#[test]
fn a_declaration_in_a_remote_body_is_refused() {
    let src = "$h = \"host\"\n$r = ssh_mix($h, '-- lint: needs none\nprint(1)\n')\nprint($r)\n";
    let found = findings(src);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].0, found[0].1), ("MIX-E1601", 2));
    assert!(found[0].2.contains("not checked in a remote body"));
}
