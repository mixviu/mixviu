// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Whether a script answers `--help` or `-h` itself.
//!
//! `mix SCRIPT --help` hands the flag to the script. The CLI warns about a mix
//! flag that comes after the script, and that warning is noise when the script
//! has help of its own.

use crate::lexer::{Lexer, SourceToken};

/// True when `source` shows help of its own for `flag` (`--help` or `-h`):
///
/// - a string literal that is exactly the flag, in either kind of quotes; or
/// - for `--help`, a call of `getopt` and a map key `help`; for `-h`, a pair
///   `short: "h"`, whichever option it belongs to.
///
/// Comments, longer strings and heredocs do not count, so a usage text that
/// only mentions the flag is not enough. Help in a file the script loads is
/// not seen. A source that does not lex counts as having help: its own error
/// is what the reader needs.
pub fn script_answers_help(source: &str, flag: &str) -> bool {
    let Ok(tokens) = Lexer::source_tokens(source, false) else {
        return true;
    };
    if tokens.iter().any(|token| literal(token) == Some(flag)) {
        return true;
    }
    match flag {
        "--help" => {
            let calls_getopt = tokens
                .windows(2)
                .any(|pair| is_word(&pair[0], "getopt") && pair[1].text == "(");
            calls_getopt && tokens.windows(2).any(|pair| is_key(pair, "help"))
        }
        "-h" => tokens
            .windows(3)
            .any(|three| is_key(&three[..2], "short") && literal(&three[2]) == Some("h")),
        _ => false,
    }
}

/// The text of a quoted string token, without its quotes.
fn literal(token: &SourceToken) -> Option<&str> {
    if token.kind != "string" {
        return None;
    }
    let text = token.text.as_str();
    text.get(1..text.len().checked_sub(1)?)
}

/// Whether `pair` is the map key `name`, bare or quoted, and its colon.
fn is_key(pair: &[SourceToken], name: &str) -> bool {
    (literal(&pair[0]) == Some(name) || is_word(&pair[0], name)) && pair[1].text == ":"
}

fn is_word(token: &SourceToken, name: &str) -> bool {
    token.kind == "word" && token.text == name
}

#[cfg(test)]
mod tests {
    use super::script_answers_help;

    #[test]
    fn a_getopt_help_option_answers_help() {
        let short = r#"$g = getopt(args(), {all: {}, help: {short: "h"}})"#;
        assert!(script_answers_help(short, "--help"));
        assert!(script_answers_help(short, "-h"));
        // Without the short form, `-h` is an option getopt does not know.
        let long = "$spec = {\"help\": {}}\n$g = getopt(args(), $spec)";
        assert!(script_answers_help(long, "--help"));
        assert!(!script_answers_help(long, "-h"));
        // `-h` can be some other option of the script.
        let host = r#"$g = getopt(args(), {host: {short: 'h', arg: true}})"#;
        assert!(script_answers_help(host, "-h"));
        assert!(!script_answers_help(host, "--help"));
    }

    #[test]
    fn a_quoted_flag_answers_only_that_flag() {
        for source in [
            r#"if contains(args(), "--help") then print("usage") end"#,
            "if $1 == '--help' then print('usage') end",
        ] {
            assert!(script_answers_help(source, "--help"), "{source}");
            assert!(!script_answers_help(source, "-h"), "{source}");
        }
    }

    #[test]
    fn a_mention_is_not_help() {
        for source in [
            "-- run with --help or \"--help\"\nprint(1)",
            r#"print("usage: tool [--help]")"#,
            "print(getopt)\n$m = {help: 1}",
            "$g = getopt(args(), {all: {}})\nprint(\"help\")",
            "$m = {short: \"hh\"}",
            "",
        ] {
            assert!(!script_answers_help(source, "--help"), "{source}");
            assert!(!script_answers_help(source, "-h"), "{source}");
        }
    }

    #[test]
    fn a_source_that_does_not_lex_draws_no_claim() {
        assert!(script_answers_help("print(\"open", "--help"));
    }
}
