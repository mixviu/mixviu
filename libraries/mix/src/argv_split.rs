// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `argv_split(line)`: a command line to an argument list, the inverse of
//! `shell_quote`. Nothing runs and nothing expands.
//!
//! Every line it accepts splits into the words a POSIX shell would pass on.
//! Anything a shell would treat as more than text (an operator, an
//! expansion, a comment, a variable set before the command) is refused with
//! a hint: the result usually goes to `run_argv`, where a `&&` would reach
//! the program as an argument.

/// Why a line was refused. `offset` is in characters, as `substr` counts.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub offset: usize,
    pub problem: String,
    pub hint: &'static str,
}

fn refuse<T>(offset: usize, problem: impl Into<String>, hint: &'static str) -> Result<T, Refusal> {
    Err(Refusal {
        offset,
        problem: problem.into(),
        hint,
    })
}

/// The hint for an unquoted character that a shell would act on.
fn syntax_hint(c: char) -> Option<&'static str> {
    Some(match c {
        '|' => "quote it to pass it as text; to connect commands, use run_pipeline()",
        '&' => {
            "quote it to pass it as text; to run several commands, call run_argv() for each; to run one in the background, use spawn()"
        }
        ';' => "quote it to pass it as text; to run several commands, call run_argv() for each",
        '<' | '>' => {
            "quote it to pass it as text; to redirect, use the stdin and stdout options of run_argv()"
        }
        '(' | ')' => "quote it to pass it as text",
        '$' | '`' => EXPANSION_HINT,
        '*' | '?' | '[' => "quote it to pass it as text; to match files, use glob()",
        _ => return None,
    })
}

const EXPANSION_HINT: &str = "put it in single quotes to pass it as text; to use a value, build the list in Mix: [\"echo\", $value]";

/// A name a shell variable can have.
fn is_name(word: &str) -> bool {
    !word.starts_with(|c: char| c.is_ascii_digit())
        && !word.is_empty()
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Split `line` into words.
pub(crate) fn split(line: &str) -> Result<Vec<String>, Refusal> {
    if let Some(at) = line.chars().position(|c| c == '\0') {
        return refuse(
            at,
            "a NUL character",
            "remove it: no program argument can hold one",
        );
    }
    let mut words = Vec::new();
    // None between words; `''` starts an empty one.
    let mut word: Option<String> = None;
    // Part of the first word was quoted, so it cannot set a variable.
    let mut quoted = false;
    let mut chars = line.chars().enumerate();
    while let Some((at, c)) = chars.next() {
        match c {
            ' ' | '\t' => words.extend(word.take()),
            '\n' => {
                words.extend(word.take());
                if words.is_empty() {
                    continue;
                }
                if chars.any(|(_, c)| !matches!(c, ' ' | '\t' | '\n')) {
                    return refuse(
                        at,
                        "a line break between words",
                        "split one line at a time, or quote the line break to pass it as text",
                    );
                }
            }
            '\\' => match chars.next() {
                None => {
                    return refuse(
                        at,
                        "a backslash with nothing after it",
                        "write \\\\ to pass a backslash",
                    );
                }
                // A continued line: both characters go.
                Some((_, '\n')) => {}
                Some((_, c)) => {
                    quoted = true;
                    word.get_or_insert_default().push(c);
                }
            },
            '\'' => {
                quoted = true;
                single_quoted(at, &mut chars, word.get_or_insert_default())?;
            }
            '"' => {
                quoted = true;
                double_quoted(at, &mut chars, word.get_or_insert_default())?;
            }
            '=' if words.is_empty() && !quoted && word.as_deref().is_some_and(is_name) => {
                return refuse(
                    at,
                    "a variable set before the command",
                    "use the env option of run_argv(), or quote the word to pass it as text",
                );
            }
            '~' if word.is_none() => {
                return refuse(
                    at,
                    "an unquoted ~ at the start of a word",
                    "quote it to pass it as text; for the home folder, use env(\"HOME\")",
                );
            }
            '#' if word.is_none() => {
                return refuse(
                    at,
                    "an unquoted # at the start of a word",
                    "quote it to pass it as text; a shell reads it as a comment",
                );
            }
            c => {
                if let Some(hint) = syntax_hint(c) {
                    return refuse(at, format!("an unquoted {c}"), hint);
                }
                word.get_or_insert_default().push(c);
            }
        }
    }
    words.extend(word);
    Ok(words)
}

fn single_quoted(
    open: usize,
    chars: &mut impl Iterator<Item = (usize, char)>,
    word: &mut String,
) -> Result<(), Refusal> {
    for (_, c) in chars {
        if c == '\'' {
            return Ok(());
        }
        word.push(c);
    }
    refuse(
        open,
        "a ' that is never closed",
        "close it, or write \\' for an apostrophe",
    )
}

fn double_quoted(
    open: usize,
    chars: &mut impl Iterator<Item = (usize, char)>,
    word: &mut String,
) -> Result<(), Refusal> {
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Ok(()),
            '$' | '`' => {
                return refuse(at, format!("a {c} inside double quotes"), EXPANSION_HINT);
            }
            '\\' => match chars.next() {
                None => break,
                Some((_, '\n')) => {}
                Some((_, c @ ('$' | '`' | '"' | '\\'))) => word.push(c),
                // Before anything else the backslash is text.
                Some((_, c)) => word.extend(['\\', c]),
            },
            c => word.push(c),
        }
    }
    refuse(
        open,
        "a \" that is never closed",
        "close it, or write \\\" for a quote mark",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::shell_quote;

    fn words(line: &str) -> Vec<String> {
        split(line).unwrap_or_else(|e| panic!("{line:?} refused: {e:?}"))
    }

    /// Lines the splitter accepts, with their words.
    const ACCEPTED: &[(&str, &[&str])] = &[
        (r#"cargo test -p "a b""#, &["cargo", "test", "-p", "a b"]),
        ("  a \t b  ", &["a", "b"]),
        ("''", &[""]),
        (r#"a "" b"#, &["a", "", "b"]),
        (r#"x'y z'"w"\ v"#, &["xy zw v"]),
        (r"it\'s", &["it's"]),
        (r"'a\b'", &[r"a\b"]),
        (r#""\$ \` \" \\ \n""#, &[r#"$ ` " \ \n"#]),
        (r"\$HOME \* \~ \# \&", &["$HOME", "*", "~", "#", "&"]),
        (
            "'$x `id` | & ; < > ( ) * ? [ ~ #'",
            &["$x `id` | & ; < > ( ) * ? [ ~ #"],
        ),
        ("a#b a~b ''#c ''~d", &["a#b", "a~b", "#c", "~d"]),
        ("a\\\nb \"c\\\nd\"", &["ab", "cd"]),
        ("a \\\n b", &["a", "b"]),
        ("'a\nb'", &["a\nb"]),
        (
            "HEAD@{0} {} a=b ! % ^ ] }",
            &["HEAD@{0}", "{}", "a=b", "!", "%", "^", "]", "}"],
        ),
        ("日本 'é 🚀' a\u{a0}b", &["日本", "é 🚀", "a\u{a0}b"]),
    ];

    /// First words with an `=` that set no variable. `sh` runs them.
    const NOT_ASSIGNMENTS: &[(&str, &[&str])] = &[
        ("'A'=b", &["A=b"]),
        ("A\\B=c", &["AB=c"]),
        ("A''=b", &["A=b"]),
        ("''A=b", &["A=b"]),
        ("--a=b", &["--a=b"]),
        ("1a=b", &["1a=b"]),
        ("=b", &["=b"]),
        ("a.b=c", &["a.b=c"]),
        ("'FOO=1' make", &["FOO=1", "make"]),
    ];

    #[test]
    fn accepted_lines_give_their_words() {
        for (line, expected) in ACCEPTED {
            assert_eq!(words(line), *expected, "{line:?}");
        }
        for blank in ["", " \t ", "\n", " \n\n"] {
            assert_eq!(words(blank), Vec::<String>::new(), "{blank:?}");
        }
        assert_eq!(words("\n a b \n\n"), ["a", "b"]);
        assert_eq!(words("x A=b"), ["x", "A=b"]);
        for (line, expected) in NOT_ASSIGNMENTS {
            assert_eq!(words(line), *expected, "{line:?}");
        }
    }

    /// As a command, `sh` looks for a program of that name and finds none
    /// (127). Had it set a variable, it would succeed.
    #[test]
    fn sh_agrees_which_first_words_set_a_variable() {
        let status = |line: &str| {
            std::process::Command::new("sh")
                // The space keeps sh from reading `--a=b` as an option.
                .args(["-c", &format!(" {line}")])
                .stderr(std::process::Stdio::null())
                .status()
                .expect("spawn sh")
                .code()
        };
        for (line, _) in NOT_ASSIGNMENTS {
            assert_eq!(status(line), Some(127), "{line:?}");
        }
        assert_eq!(status("A=b"), Some(0));
        assert!(split("A=b").is_err());
    }

    /// The same lines through a real shell, as arguments.
    #[test]
    fn accepted_lines_split_as_sh_splits_them() {
        for (line, expected) in ACCEPTED {
            let out = std::process::Command::new("sh")
                .args(["-c", &format!("printf '%s\\0' {line}")])
                .output()
                .expect("spawn sh");
            assert!(out.status.success(), "sh refused {line:?}");
            let text = String::from_utf8(out.stdout).expect("utf8");
            let from_sh: Vec<&str> = text.strip_suffix('\0').unwrap_or("").split('\0').collect();
            assert_eq!(from_sh, *expected, "{line:?}");
        }
    }

    #[test]
    fn quoted_words_come_back_unchanged() {
        let hostile = [
            "",
            "plain",
            "with space",
            "it's a test",
            "$HOME and `id`",
            "a\nb\tc",
            "trailing'",
            "'leading",
            "''",
            "back\\slash",
            "\\",
            "\"double\"",
            "-rf /",
            "a && b | c > d; e",
            "~ # * ? [x] (y)",
            "emoji 🚀 ok",
            "nbsp\u{a0}between",
        ];
        let line = hostile.map(shell_quote).join(" ");
        assert_eq!(words(&line), hostile);
        // Every pair of characters from the set that matters to the splitter.
        let set = "a='\"\\$`|&;<>()*?[~# \n\té";
        for a in set.chars() {
            for b in set.chars() {
                let word = format!("{a}{b}");
                assert_eq!(words(&shell_quote(&word)), [word.as_str()], "{word:?}");
            }
        }
    }

    #[test]
    fn shell_syntax_is_refused_where_it_stands() {
        for c in "|&;<>()$`*?[".chars() {
            let refusal = split(&format!("é {c} b")).expect_err("unquoted syntax");
            assert_eq!(refusal.offset, 2, "{c}");
            assert_eq!(refusal.problem, format!("an unquoted {c}"));
            assert_eq!(Some(refusal.hint), syntax_hint(c));
            assert_eq!(split(&format!("a{c}")).expect_err("mid-word").offset, 1);
        }
        for c in "$`".chars() {
            let refusal = split(&format!("\"a{c}b\"")).expect_err("expansion in quotes");
            assert_eq!(refusal.offset, 2);
            assert_eq!(refusal.problem, format!("a {c} inside double quotes"));
            assert_eq!(refusal.hint, EXPANSION_HINT);
        }
        for (line, offset, problem, hint) in [
            (
                "ls ~/x",
                3,
                "an unquoted ~ at the start of a word",
                "env(\"HOME\")",
            ),
            (
                "ls # x",
                3,
                "an unquoted # at the start of a word",
                "comment",
            ),
            (
                "a\nb",
                1,
                "a line break between words",
                "one line at a time",
            ),
            (
                "a\n\n b",
                1,
                "a line break between words",
                "one line at a time",
            ),
            (
                " FOO=1 make",
                4,
                "a variable set before the command",
                "env option",
            ),
            (
                "_a1=~/x ls",
                3,
                "a variable set before the command",
                "env option",
            ),
            ("a \\", 2, "a backslash with nothing after it", "write \\\\"),
            ("a 'b c", 2, "a ' that is never closed", "write \\'"),
            ("a \"b c", 2, "a \" that is never closed", "write \\\""),
            ("a \"b\\", 2, "a \" that is never closed", "write \\\""),
            ("a\0b", 1, "a NUL character", "remove it"),
        ] {
            let refusal = split(line).expect_err(line);
            assert_eq!(
                (refusal.offset, refusal.problem.as_str()),
                (offset, problem)
            );
            assert!(refusal.hint.contains(hint), "{line:?}: {}", refusal.hint);
        }
    }
}
