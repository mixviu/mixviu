// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `provide MAP … end`: swap builtins for fakes inside a test.
//!
//! This module holds the rules and the stack of open blocks. The evaluator
//! owns the statement and the call sites; the analyzer reads the same rules,
//! so lint and the run time cannot disagree about a name, a parameter list or
//! which files are tests. The manual page is `mix man provide`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use indexmap::IndexMap;

use crate::builtins::{self, CapabilityClass};
use crate::scope::MixFunction;
use crate::value::Value;

/// Ends every message, so the reader finds the page that explains the rules.
const SEE: &str = "(see: mix man provide)";

/// The pure builtins a test may swap: a clock, random values and a wait.
const SWAPPABLE_PURE: &[&str] = &["time", "uuid", "random", "random_password", "sleep"];

/// Terminate the script, so a fake that returned would change its flow. They
/// are `process` builtins, and no fake closes them.
const ALWAYS_REAL: &[&str] = &["exit", "panic"];

/// Start work that outlives the block, where the fakes are gone.
const DEFERRED: &[&str] = &["task_start", "timer_once", "interval"];

/// Bus builtins the evaluator serves without an entry in the builtin table:
/// name, fewest and most arguments, and the parameters a fake takes.
const RESERVED_BUS: &[(&str, usize, usize, &str)] = &[
    ("port_exists", 1, 1, "$port"),
    ("bus_reconnect", 0, 0, ""),
    ("noded_register", 1, 1, "$name"),
    ("subscribe", 1, 1, "$topic"),
    ("unsubscribe", 1, 1, "$topic"),
    ("reply", 1, 2, "$rc_or_body, $body = nil"),
];

/// Writes a file the script names, which its class in the builtin table
/// (`env`) does not say.
const ALSO_WRITES_FILES: &[&str] = &["stdin_copy"];

/// Shell syntax and `export`: they can be let through, never faked.
const SYNTAX: &[&str] = &["sh", "export"];

/// The Bus statements.
const STATEMENTS: &[&str] = &["send", "emit"];

/// The classes one fake closes. `fs-read` and `env` hold `require`,
/// `script_path` and `cwd`, and refusing those teaches nothing.
fn closes(class: CapabilityClass) -> bool {
    matches!(
        class,
        CapabilityClass::Process
            | CapabilityClass::FsWrite
            | CapabilityClass::Network
            | CapabilityClass::Bus
            | CapabilityClass::Db
            | CapabilityClass::Jmap
    )
}

fn is_reserved_bus(name: &str) -> bool {
    RESERVED_BUS.iter().any(|(n, ..)| *n == name)
}

/// The class a name belongs to, the evaluator's own routes included.
fn class_of(name: &str) -> CapabilityClass {
    if STATEMENTS.contains(&name) || is_reserved_bus(name) {
        CapabilityClass::Bus
    } else if SYNTAX.contains(&name) {
        CapabilityClass::Process
    } else {
        builtins::capability_category(name)
    }
}

/// The class that a fake for `name` closes, if it closes one: its own class
/// only. A fake `http_get_file` closes `network`, and leaves `write_file` be.
fn closed_by(name: &str) -> Option<CapabilityClass> {
    Some(class_of(name)).filter(|class| closes(*class))
}

/// Every class a real call of `name` would use: its own, the ones its contract
/// adds, and, given `args`, the ones an option brings in, such as `send_mail`'s
/// `host`.
fn classes_used_by(name: &str, args: Option<&[Value]>) -> Vec<CapabilityClass> {
    let mut classes = vec![class_of(name)];
    if let Some(info) = builtins::builtin_info_of(name) {
        classes.extend_from_slice(info.contract.required_caps);
    }
    if ALSO_WRITES_FILES.contains(&name) {
        classes.push(CapabilityClass::FsWrite);
    }
    if let Some(args) = args {
        for cap in builtins::conditional_capabilities(name) {
            if builtins::conditional_cap_engaged(name, args, cap.option) {
                classes.push(cap.capability);
            }
        }
    }
    classes
}

/// Can `name` be a key of the map at all?
fn is_swappable(name: &str) -> bool {
    if ALWAYS_REAL.contains(&name) || name == "require" {
        return false;
    }
    SWAPPABLE_PURE.contains(&name)
        || SYNTAX.contains(&name)
        || class_of(name) != CapabilityClass::Pure
}

fn swappable_names() -> impl Iterator<Item = &'static str> {
    builtins::builtin_entries()
        .map(|info| info.name)
        .chain(RESERVED_BUS.iter().map(|(name, ..)| *name))
        .chain(STATEMENTS.iter().copied())
        .chain(SYNTAX.iter().copied())
        .filter(|name| is_swappable(name))
}

/// The nearest name a map may hold, for a typo.
fn nearest_name(name: &str) -> Option<&'static str> {
    let most = if name.chars().count() <= 4 { 1 } else { 3 };
    swappable_names()
        .map(|candidate| (crate::analyzer::edit_distance(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= most)
        .min()
        .map(|(_, candidate)| candidate)
}

/// How many arguments a real call takes, and how to write the fake.
struct CallShape {
    min: usize,
    /// `None`: no upper limit.
    max: Option<usize>,
    params: String,
}

fn call_shape(name: &str) -> Option<CallShape> {
    if let Some((_, min, max, params)) = RESERVED_BUS.iter().find(|(n, ..)| *n == name) {
        return Some(CallShape {
            min: *min,
            max: Some(*max),
            params: (*params).to_string(),
        });
    }
    let contract = &builtins::builtin_info_of(name)?.contract;
    let params: Vec<String> = contract
        .args
        .iter()
        .map(|arg| {
            if arg.required {
                format!("${}", arg.name)
            } else {
                format!("${} = nil", arg.name)
            }
        })
        .collect();
    Some(CallShape {
        min: contract.arity_min(),
        max: contract.arity_max(),
        params: params.join(", "),
    })
}

/// What one entry of the map holds, as far as the caller can tell.
pub(crate) enum EntryShape<'a> {
    /// A function taking this many parameters (fewest, most).
    Fake(usize, usize),
    Real,
    /// Neither a function nor `"real"`; the type to name in the message.
    Other(&'a str),
    /// Lint only: the value is not written out in the map.
    Unknown,
}

/// Why an entry was refused, as the run time's error code.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EntryFault {
    Name(String),
    Arity(String),
}

/// The one check of a map entry, for the run time and for lint.
pub(crate) fn check_entry(
    name: &str,
    entry: &EntryShape,
    is_extension: bool,
) -> Result<(), EntryFault> {
    let fault = |msg: String| Err(EntryFault::Name(format!("provide: {msg} {SEE}")));
    if ALWAYS_REAL.contains(&name) {
        return fault(format!(
            "'{name}' always stays real; take it out of the map"
        ));
    }
    if name == "require" {
        return fault(
            "'require' can't be swapped; require the module before the provide block".to_string(),
        );
    }
    if !is_extension && !is_swappable(name) {
        if builtins::is_reserved_callable(name) {
            return fault(format!(
                "'{name}' can't be swapped: only builtins that reach outside the script can, \
                 and {}",
                SWAPPABLE_PURE.join(", ")
            ));
        }
        return fault(match nearest_name(name) {
            Some(near) => format!("no builtin is called '{name}'; did you mean '{near}'?"),
            None => format!("no builtin is called '{name}'"),
        });
    }
    match entry {
        EntryShape::Unknown => Ok(()),
        EntryShape::Other(kind) => fault(format!(
            "'{name}' must hold a function or the string \"real\", got {kind}"
        )),
        EntryShape::Real if DEFERRED.contains(&name) => fault(format!(
            "'{name}' can't be real inside the block, because the fakes are gone when it \
             fires; call it before the block, or fake it"
        )),
        EntryShape::Real => Ok(()),
        EntryShape::Fake(..) if SYNTAX.contains(&name) => fault(format!(
            "'{name}' can't take a fake; write {name}: \"real\" to let it through"
        )),
        EntryShape::Fake(..) if STATEMENTS.contains(&name) => fault(format!(
            "'{name}' can't take a fake yet; write {name}: \"real\" to let it through"
        )),
        EntryShape::Fake(min, max) => match call_shape(name) {
            Some(shape) if *min > shape.min || shape.max.is_some_and(|most| *max < most) => {
                Err(EntryFault::Arity(format!(
                    "provide: the fake for '{name}' takes {}, but the builtin takes {}; \
                     write fn({}) {SEE}",
                    count_words(*min, Some(*max)),
                    count_words(shape.min, shape.max),
                    shape.params,
                )))
            }
            _ => Ok(()),
        },
    }
}

fn count_words(min: usize, max: Option<usize>) -> String {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    match max {
        None => format!("{min} or more arguments"),
        Some(max) if max == min => format!("{min} argument{}", plural(min)),
        Some(max) => format!("{min} to {max} arguments"),
    }
}

/// Is a call with `count` arguments one the reserved Bus builtin takes? The
/// builtins in the table answer through their contract instead.
pub(crate) fn reserved_bus_count_fault(name: &str, count: usize) -> Option<String> {
    let (_, min, max, _) = RESERVED_BUS.iter().find(|(n, ..)| *n == name)?;
    (count < *min || count > *max).then(|| {
        format!(
            "{name}: {count} argument(s) not accepted, it takes {}",
            count_words(*min, Some(*max))
        )
    })
}

/// A variadic builtin has no most, so the count waits for the call.
pub(crate) fn too_many_for_fake(name: &str, count: usize, fake_max: usize) -> Option<String> {
    (count > fake_max).then(|| {
        format!(
            "provide: the fake for '{name}' takes at most {fake_max} argument(s), and this \
             call passes {count}; give it more parameters with defaults {SEE}"
        )
    })
}

/// Is this file a test? The rule behind `PROVIDE_TEST_ONLY` and MIX-E1590:
/// under a `test` or `tests` directory, or named `test.mix`, `*-test.mix` or
/// `*_test.mix`. No file (`mix -c`, the REPL) and `-` (stdin) count as tests.
///
/// `start` is the directory a relative path was given in, so that a script
/// that has since changed directory still gets the same answer.
pub(crate) fn is_test_file(file: Option<&str>, start: Option<&Path>) -> bool {
    let Some(file) = file.filter(|file| !file.is_empty() && *file != "-") else {
        return true;
    };
    let given = PathBuf::from(file);
    let from_start = start.map(|dir| dir.join(&given));
    let path = from_start
        .as_ref()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .or_else(|| std::fs::canonicalize(&given).ok())
        .or_else(|| std::path::absolute(from_start.as_ref().unwrap_or(&given)).ok())
        .unwrap_or(given);
    let named = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name == "test.mix" || name.ends_with("-test.mix") || name.ends_with("_test.mix")
        });
    named
        || path.parent().is_some_and(|dir| {
            dir.components().any(|part| {
                let part = part.as_os_str();
                part == "test" || part == "tests"
            })
        })
}

/// The message for a file that is not a test, for the run time and for lint.
pub(crate) fn not_a_test(file: &str) -> String {
    format!(
        "provide is for tests, and {file} isn't one: put it under a test or tests directory, \
         or name it test.mix, *-test.mix or *_test.mix {SEE}"
    )
}

/// One entry of an open block.
pub(crate) enum Entry {
    Fake(Rc<MixFunction>),
    Real,
}

/// One open block: its entries, in the order they were written.
pub(crate) struct Layer(pub(crate) IndexMap<String, Entry>);

impl Layer {
    /// The fake that closes one of `classes` here, with that class.
    fn closed_by(&self, classes: &[CapabilityClass]) -> Option<(&str, CapabilityClass)> {
        self.fakes().find_map(|name| {
            closed_by(name)
                .filter(|class| classes.contains(class))
                .map(|class| (name, class))
        })
    }

    /// The first fake that closes any class.
    fn closes_anything(&self) -> Option<&str> {
        self.fakes().find(|name| closed_by(name).is_some())
    }

    fn fakes(&self) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter(|(_, entry)| matches!(entry, Entry::Fake(_)))
            .map(|(name, _)| name.as_str())
    }
}

/// What a call inside the open blocks does.
pub(crate) enum Verdict {
    /// No block has a say: run the real thing.
    Real,
    /// Run this fake, which belongs to the layer at this depth.
    Fake(usize, Rc<MixFunction>),
    /// Refuse, with this message.
    Refused(String),
}

/// The open `provide` blocks of one invocation, outermost first. It lives in
/// the invocation's own context and never in the shared globals, so a handler
/// or a task, which gets a context of its own, runs the real builtins.
#[derive(Default)]
pub(crate) struct ProvideStack {
    layers: RefCell<Vec<Rc<Layer>>>,
    /// The fakes running now, as (layer depth, name).
    running: RefCell<Vec<(usize, String)>>,
}

/// Closes a block, or marks a fake as finished, however the code between was
/// left: a value, an error, control flow, a panic or a dropped future.
pub(crate) struct Restore {
    stack: Rc<ProvideStack>,
    floor: (usize, usize),
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.stack.rewind(self.floor);
    }
}

impl ProvideStack {
    pub(crate) fn is_empty(&self) -> bool {
        self.layers.borrow().is_empty()
    }

    /// How many blocks are open and fakes are running.
    pub(crate) fn depth(&self) -> (usize, usize) {
        (self.layers.borrow().len(), self.running.borrow().len())
    }

    pub(crate) fn rewind(&self, floor: (usize, usize)) {
        self.layers.borrow_mut().truncate(floor.0);
        self.running.borrow_mut().truncate(floor.1);
    }

    #[must_use]
    pub(crate) fn open(self: &Rc<Self>, layer: Layer) -> Restore {
        let floor = self.depth();
        self.layers.borrow_mut().push(Rc::new(layer));
        Restore {
            stack: Rc::clone(self),
            floor,
        }
    }

    #[must_use]
    pub(crate) fn enter_fake(self: &Rc<Self>, depth: usize, name: &str) -> Restore {
        let floor = self.depth();
        self.running.borrow_mut().push((depth, name.to_string()));
        Restore {
            stack: Rc::clone(self),
            floor,
        }
    }

    /// Decide one call. `shown` is what the script wrote, when that differs
    /// from the map key: `$()` for `sh`.
    ///
    /// The innermost block with a fake for the name wins. `"real"` passes the
    /// call outwards, so an outer fake still catches it. With no fake found,
    /// every block that closed one of the call's classes must have let this
    /// name through.
    pub(crate) fn decide(
        &self,
        name: &str,
        shown: &str,
        args: Option<&[Value]>,
        is_extension: bool,
    ) -> Verdict {
        if ALWAYS_REAL.contains(&name) {
            return Verdict::Real;
        }
        let classes = classes_used_by(name, args);
        let layers = self.layers.borrow();
        let mut refusal = None;
        for (depth, layer) in layers.iter().enumerate().rev() {
            match layer.0.get(name) {
                Some(Entry::Fake(func)) => {
                    if self
                        .running
                        .borrow()
                        .iter()
                        .any(|(at, running)| *at == depth && running == name)
                    {
                        return Verdict::Refused(format!(
                            "{shown}: the fake for '{name}' calls {name} itself, and the real one \
                             is closed inside the provide block {SEE}"
                        ));
                    }
                    return Verdict::Fake(depth, Rc::clone(func));
                }
                Some(Entry::Real) => {}
                None if refusal.is_some() => {}
                None if is_extension => {
                    refusal = layer.closes_anything().map(|fake| {
                        format!(
                            "{shown}: a host extension may reach anything, and this provide \
                             block fakes '{fake}'; add {name}: \"real\", or a fake, to its map \
                             {SEE}"
                        )
                    });
                }
                None => {
                    refusal = layer.closed_by(&classes).map(|(fake, class)| {
                        let fix = if SYNTAX.contains(&name) {
                            format!("{name}: \"real\"")
                        } else {
                            format!("a fake {name}, or {name}: \"real\",")
                        };
                        format!(
                            "{shown}: this provide block fakes '{fake}', which closes the whole \
                             {} class; add {fix} to its map {SEE}",
                            class.as_str()
                        )
                    });
                }
            }
        }
        if let Some(message) = refusal {
            return Verdict::Refused(message);
        }
        if DEFERRED.contains(&name) && !layers.is_empty() {
            return Verdict::Refused(format!(
                "{shown}: can't start inside a provide block, because the fakes are gone when it \
                 fires; call it before the block, or fake it {SEE}"
            ));
        }
        Verdict::Real
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_outward_builtin_is_swappable_and_no_other_pure_one() {
        for info in builtins::builtin_entries() {
            let expected = match info.capability {
                CapabilityClass::Pure => SWAPPABLE_PURE.contains(&info.name),
                _ => !ALWAYS_REAL.contains(&info.name) && info.name != "require",
            };
            assert_eq!(is_swappable(info.name), expected, "{}", info.name);
        }
        for name in SWAPPABLE_PURE.iter().chain(ALWAYS_REAL).chain(DEFERRED) {
            assert!(builtins::builtin_info_of(name).is_some(), "{name}");
        }
        for name in ALSO_WRITES_FILES {
            assert!(builtins::builtin_info_of(name).is_some(), "{name}");
        }
        // The reserved names must stay outside the table; one that gains an
        // entry takes its class and arity from there.
        for (name, ..) in RESERVED_BUS {
            assert!(builtins::builtin_info_of(name).is_none(), "{name}");
            assert!(builtins::is_reserved_callable(name), "{name}");
        }
    }

    #[test]
    fn a_call_uses_every_class_it_reaches_and_a_fake_closes_one() {
        for name in ["http_get_file", "stdin_copy"] {
            assert!(
                classes_used_by(name, None).contains(&CapabilityClass::FsWrite),
                "{name} writes a file"
            );
        }
        assert_eq!(closed_by("http_get_file"), Some(CapabilityClass::Network));
        assert_eq!(closed_by("stdin_copy"), None);
        assert_eq!(closed_by("read_file"), None);
        assert_eq!(closed_by("time"), None);
        assert_eq!(closed_by("publish"), Some(CapabilityClass::Bus));
        assert_eq!(closed_by("reply"), Some(CapabilityClass::Bus));
    }

    #[test]
    fn a_fake_written_from_the_suggested_signature_is_accepted() {
        for name in swappable_names() {
            let Some(shape) = call_shape(name) else {
                continue;
            };
            let source = format!("$f = fn({}) = 1", shape.params);
            let tokens = crate::lexer::Lexer::new(&source).tokenize().unwrap();
            let program = crate::parser::Parser::new(tokens, &source)
                .parse_program()
                .unwrap_or_else(|e| panic!("{name}: {source}: {e}"));
            let crate::ast::StmtKind::Assignment {
                value: crate::ast::Expr::FunctionLiteral { params, .. },
                ..
            } = &program[0].kind
            else {
                panic!("{name}: {source}");
            };
            let (min, max) = crate::scope::param_arity(params);
            assert_eq!(
                check_entry(name, &EntryShape::Fake(min, max), false),
                Ok(()),
                "{name}: {source}"
            );
        }
    }

    #[test]
    fn test_files_are_told_by_directory_or_name() {
        for yes in [
            "/srv/app/tests/a.mix",
            "/srv/app/test/deep/a.mix",
            "/srv/app/test.mix",
            "/srv/app/size-test.mix",
            "/srv/app/size_test.mix",
            "-",
            "",
        ] {
            assert!(is_test_file(Some(yes), None), "{yes}");
        }
        assert!(is_test_file(None, None));
        for no in [
            "/srv/app/a.mix",
            "/srv/app/latest.mix",
            "/srv/app/tests.mix",
            "/srv/app/testsuite/a.mix",
            "/srv/app/my-tests/a.mix",
            "/srv/app/a-test.txt",
        ] {
            assert!(!is_test_file(Some(no), None), "{no}");
        }
        let start = Path::new("/srv/app/tests");
        assert!(is_test_file(Some("a.mix"), Some(start)));
        assert!(!is_test_file(
            Some("../a.mix"),
            Some(Path::new("/srv/app/lib/x"))
        ));
    }
}
