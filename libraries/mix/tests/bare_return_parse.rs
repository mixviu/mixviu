// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A bare `return` ends before any keyword that closes its block, on the same
//! line too, as `return; else` always did.

use mix::evaluator::{Evaluator, SharedBuf};
use mix::lexer::Lexer;
use mix::parser::Parser;

async fn run(source: &str) -> Result<String, String> {
    let tokens = Lexer::new(source).tokenize().map_err(|e| e.to_string())?;
    let program = Parser::new(tokens, source)
        .parse_program()
        .map_err(|e| e.to_string())?;
    let stdout = SharedBuf::new();
    let stderr = SharedBuf::new();
    let mut eval = Evaluator::with_output(Box::new(stdout.clone()), Box::new(stderr.clone()));
    eval.execute(&program).await.map_err(|e| e.to_string())?;
    Ok(stdout.to_string_lossy().trim_end().to_string())
}

#[tokio::test]
async fn a_bare_return_ends_before_a_closing_keyword() {
    for (keyword, source, expected) in [
        (
            "else",
            "fn f($a)\n  if $a then return else print(\"no\") end\nend\nf(true)\nf(false)\n",
            "no",
        ),
        (
            "elif",
            "fn f($a)\n  if $a == 1 then return elif $a == 2 then print(\"two\") end\nend\nf(1)\nf(2)\n",
            "two",
        ),
        (
            "when",
            "fn f($a)\n  select $a when 1 then return when 2 then print(\"two\") end\nend\nf(1)\nf(2)\n",
            "two",
        ),
        (
            "otherwise",
            "fn f($a)\n  select $a when 1 then return otherwise print(\"other\") end\nend\nf(1)\nf(2)\n",
            "other",
        ),
        (
            "catch",
            "fn f()\n  try return catch $m print($m) end\n  print(\"after\")\nend\nf()\nprint(\"out\")\n",
            "out",
        ),
        (
            "finally",
            "fn f()\n  try return finally print(\"last\") end\n  print(\"after\")\nend\nf()\n",
            "last",
        ),
        (
            "next",
            "fn f()\n  for $i = 1 to 3 return next\n  print(\"after\")\nend\nf()\nprint(\"out\")\n",
            "out",
        ),
        (
            "done",
            "fn f()\n  while true return done\n  print(\"after\")\nend\nf()\nprint(\"out\")\n",
            "out",
        ),
        (
            "end",
            "fn f($a)\n  if $a then return end\n  print(\"no\")\nend\nf(true)\nf(false)\n",
            "no",
        ),
    ] {
        assert_eq!(run(source).await.as_deref(), Ok(expected), "{source}");
        let spaced = source.replace(&format!("return {keyword}"), &format!("return; {keyword}"));
        assert_ne!(spaced, source);
        assert_eq!(run(&spaced).await.as_deref(), Ok(expected), "{spaced}");
    }
}

#[tokio::test]
async fn a_return_with_a_value_still_ends_there_too() {
    let source =
        "fn f($a)\n  if $a then return 1 else return 2 end\nend\nprint(f(true) .. f(false))\n";
    assert_eq!(run(source).await.as_deref(), Ok("12"));
}

#[tokio::test]
async fn a_bare_return_takes_no_pipe_or_chain() {
    for tail in ["| cat", "&& print(1)", "|| print(1)"] {
        let source = format!("fn f()\n  return {tail}\nend\nf()\n");
        let error = run(&source).await.expect_err(&source);
        assert!(error.contains("line 2:10"), "{source}: {error}");
        assert_eq!(
            error.contains("shell pipe"),
            tail.starts_with("| "),
            "{source}: {error}"
        );
    }
}
