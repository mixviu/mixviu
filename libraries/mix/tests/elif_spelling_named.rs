// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `elseif` and `elsif` are refused with an error that names `elif`.

use mix::lexer::Lexer;
use mix::parser::Parser;

fn parse(source: &str) -> Result<usize, String> {
    let tokens = Lexer::new(source).tokenize().expect("lexes");
    Parser::new(tokens, source)
        .parse_program()
        .map(|program| program.len())
        .map_err(|error| error.to_string())
}

#[test]
fn both_spellings_name_elif_at_the_word_itself() {
    for word in ["elseif", "elsif"] {
        for condition in [
            "$x",
            "true",
            "$x == 1",
            "(1 == 1)",
            "contains([1], 1)",
            "not $x",
        ] {
            for (before, line, column) in [
                ("if $x then\n  print(1)\n", 3, 1),
                ("if $x then print(1) ", 1, 21),
                ("if $x then $y = 1 ", 1, 19),
                ("if $x then len(\"a\") ", 1, 21),
            ] {
                let source = format!("{before}{word} {condition} then print(2) end\n");
                let error = parse(&source).expect_err(&source);
                assert!(
                    error.contains(&format!("no `{word}`: write `elif`")),
                    "{source}: {error}"
                );
                assert!(
                    error.contains(&format!("line {line}:{column}")),
                    "{source}: {error}"
                );
            }
        }
    }
}

#[test]
fn after_a_call_to_such_a_function_the_second_word_is_named() {
    let source = "if false then elseif(1) elsif true then print(2) end\n";
    let error = parse(source).expect_err(source);
    assert!(error.contains("no `elsif`"), "{error}");
    assert!(error.contains("line 1:25"), "{error}");
}

#[test]
fn a_function_with_the_name_and_a_quoted_word_still_work() {
    for source in [
        "fn elseif($x) return $x end\nelseif(1)\n",
        "elseif(true) && false\n",
        "elsif(true) || false\n",
        "elseif(true) | cat\n",
        "if true then elsif(1) elif true then print(2) end\n",
        "if true then print(\"elseif\") elif false then print(2) end\n",
        "$elsif = 1\nprint($elsif)\n",
        "if false then print(1) else if true then print(2) end\n",
    ] {
        parse(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    }
}

#[test]
fn an_error_inside_a_call_or_another_statement_stays_as_it_is() {
    for (source, position) in [
        // An open parenthesis runs past the newline, to the end of the source.
        ("elseif(1\n", "line 2:1"),
        ("elsif(1 2)\n", "line 1:9"),
        ("len $x\n", "line 1:5"),
        ("print(1) other\n", "line 1:10"),
    ] {
        let error = parse(source).expect_err(source);
        assert!(!error.contains("elif"), "{source}: {error}");
        assert!(error.contains(position), "{source}: {error}");
    }
}
