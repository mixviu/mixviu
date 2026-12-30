// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! What each function may touch: `mix lint --needs`, the `needs` list of the
//! machine report, and the check behind `-- lint: needs CLASS, …`
//! (MIX-W2320).
//!
//! A function *needs* a capability class when running it may reach a call of
//! that class: any branch counts, whatever its condition. Classes travel up
//! the calls lint can resolve, over `require()`d modules too, until nothing
//! changes. Each class keeps its shortest path as the example. The file's own
//! top-level code is reported beside its functions.
//!
//! What lint cannot resolve is `unknown`, kept apart from the classes and
//! never a finding: a parameter called as a function, a member of anything
//! but a `$m` bound once to a literal `require()`, a `source`d file.
//!
//! The work is in two steps. [`collect`] walks one file and records what
//! each unit (function, handler, lambda, top level) does itself and which
//! names it calls. [`resolve`] turns those names into units, here or in a
//! module, once every definition is known. [`function_needs`] then joins the
//! files and propagates.

use std::cell::{OnceCell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::*;

/// A function reaches a class its file's `-- lint: needs` does not declare.
pub const UNDECLARED: &str = "MIX-W2320";

/// The classes a file can declare, in the order they are reported. `pure`
/// carries no authority, so it is never a need.
const CLASSES: [CapabilityClass; 8] = [
    CapabilityClass::FsRead,
    CapabilityClass::FsWrite,
    CapabilityClass::Network,
    CapabilityClass::Process,
    CapabilityClass::Env,
    CapabilityClass::Db,
    CapabilityClass::Jmap,
    CapabilityClass::Bus,
];
/// The slot after the classes: calls lint could not follow.
const UNKNOWN: usize = CLASSES.len();
const SLOTS: usize = UNKNOWN + 1;

/// Builtins that carry a class nearly every script would then "need":
/// stopping is not controlling another process, and `require`/`script_path`
/// are how a program finds its own code.
const LEFT_OUT: &[&str] = &["exit", "panic", "require", "script_path"];

/// The Bus builtins the evaluator answers itself. They are missing from the
/// builtin table, so a table lookup would call them pure.
const RESERVED_BUS: &[&str] = &[
    "port_exists",
    "bus_reconnect",
    "noded_register",
    "subscribe",
    "unsubscribe",
    "reply",
];

const WHY_VALUE: &str = "calls a function value lint cannot trace";
const WHY_MEMBER: &str = "calls a member lint cannot trace to a module";
const WHY_EXPORT: &str = "calls a module export lint cannot prove";
const WHY_MISSING: &str = "calls a function this file does not define";
const WHY_REQUIRE: &str = "requires a path that is not a literal";
const WHY_LOAD: &str = "loads a module lint cannot read";
const WHY_SOURCE: &str = "runs another file's code";
const WHY_REDEFINED: &str = "calls a name a sourced file may define";
const WHY_TASK: &str = "starts handlers another file may add to";
const WHY_OPTIONS: &str = "passes options lint cannot read";

/// The most steps an example path shows. A longer one keeps its start and its
/// last call, so a file of long call chains cannot swell the report.
const MAX_STEPS: usize = 8;

/// What one lint run reads through `require()`, over all its files. This
/// repository linted whole reads 306 modules and 2.6 MB, and no file of it leads
/// to more than 31. Past either limit a module is unknown.
const MAX_MODULES: usize = 2_000;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The keys that make a lone trailing map the options of an `http_*` call and
/// not its headers, as the builtins read it.
const HTTP_OPTIONS: &[&str] = &[
    "timeout",
    "idle_timeout",
    "ssl_verify",
    "ca_file",
    "ca_pem",
    "max_redirects",
];

/// Where a builtin with conditional classes reads its options: the headers
/// slot a lone options map may take, and the options slot. The run-time policy
/// has its own rule, `conditional_cap_engaged`, which may ask for more.
fn option_slots(name: &str) -> Option<(Option<usize>, usize)> {
    match name {
        "http_get" => Some((Some(1), 2)),
        "http_post" => Some((Some(2), 3)),
        "http_request" | "http_post_multipart" => Some((Some(3), 4)),
        "http_stream" => Some((Some(4), 5)),
        "http_get_file" => Some((None, 2)),
        "send_mail" => Some((None, 1)),
        _ => None,
    }
}

/// The declarable class spelled `word`.
pub(super) fn class_named(word: &str) -> Option<&'static str> {
    CLASSES.iter().map(|c| c.as_str()).find(|c| *c == word)
}

pub(super) fn class_list() -> String {
    CLASSES.map(|c| c.as_str()).join(", ")
}

// ── the report ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeedsKind {
    /// The file's own code, which runs when it is run or first required.
    TopLevel,
    Function,
    Handler,
    /// A function value no reported unit is seen calling: stored, returned or
    /// passed on. One that is called here counts as part of its caller instead.
    Lambda,
}

impl NeedsKind {
    pub fn wire_name(self) -> &'static str {
        match self {
            NeedsKind::TopLevel => "top-level",
            NeedsKind::Function => "function",
            NeedsKind::Handler => "handler",
            NeedsKind::Lambda => "lambda",
        }
    }
}

/// One class a function can reach, with one shortest example.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassNeed {
    pub class: &'static str,
    /// The calls from the function to the effect: `write_out (30)`, then
    /// `write_file (44)`. The number is the line of the call; a call written
    /// in another file reads `write_file (lib/out.mix:44)`. A path of more
    /// than eight steps has `...` for those before the last.
    pub path: Vec<String>,
}

/// A call lint could not follow, with one shortest example.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownNeed {
    pub why: &'static str,
    pub path: Vec<String>,
}

/// What one function or handler, or the top level, can reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionNeeds {
    pub kind: NeedsKind,
    /// The function's name, the handler's command, `<lambda>` or
    /// `<top level>`.
    pub name: String,
    pub file: Option<String>,
    pub line: usize,
    pub classes: Vec<ClassNeed>,
    pub unknown: Option<UnknownNeed>,
}

impl FunctionNeeds {
    /// `fn save`, `on av.execute` or `top level`.
    pub fn title(&self) -> String {
        match self.kind {
            NeedsKind::TopLevel => "top level".to_string(),
            NeedsKind::Handler => format!("on {}", self.name),
            NeedsKind::Function | NeedsKind::Lambda => format!("fn {}", self.name),
        }
    }

    /// The part after the title in `mix lint --needs`.
    pub fn describe(&self) -> String {
        let mut out = if self.classes.is_empty() {
            "none".to_string()
        } else {
            self.classes
                .iter()
                .map(|need| format!("{} via {}", need.class, need.path.join(" > ")))
                .collect::<Vec<_>>()
                .join("; ")
        };
        if let Some(unknown) = &self.unknown {
            out.push_str(&format!(" | unknown via {}", unknown.path.join(" > ")));
        }
        out
    }
}

/// The file's `-- lint: needs` declaration.
pub(super) struct Declared {
    pub line: usize,
    /// Empty for `none`.
    pub classes: Vec<&'static str>,
}

/// One MIX-W2320 per function and undeclared class.
pub(super) fn undeclared(
    needs: &[FunctionNeeds],
    declared: &Declared,
    file: Option<&str>,
) -> Vec<Diagnostic> {
    let spelled = if declared.classes.is_empty() {
        "none".to_string()
    } else {
        declared.classes.join(", ")
    };
    let mut out = Vec::new();
    for function in needs {
        for need in &function.classes {
            if declared.classes.contains(&need.class) {
                continue;
            }
            out.push(Diagnostic {
                code: UNDECLARED,
                severity: Severity::Warning,
                file: file.map(str::to_string),
                line: Some(function.line),
                column: None,
                message: format!(
                    "{} reaches {}, which `-- lint: needs {spelled}` does not declare: {}",
                    function.title(),
                    need.class,
                    need.path.join(" > ")
                ),
                hint: Some(format!(
                    "add {} to the pragma on line {}, or move the call to a file that declares it",
                    need.class, declared.line
                )),
                fix: None,
            });
        }
    }
    out
}

// ── one file, as written ─────────────────────────────────────────────

/// Something a unit does itself.
#[derive(Clone)]
struct Effect {
    /// Index into [`CLASSES`], or [`UNKNOWN`].
    slot: usize,
    why: &'static str,
    label: String,
    line: usize,
}

/// A function value as written, before names are resolved.
#[derive(Clone)]
enum Target {
    /// A lambda written in place: its unit.
    Unit(usize),
    /// A lambda a variable is bound to: its [`node_id`].
    Node(usize),
    Var(String),
    /// `$root.a.b`, or `$root["a"].b`.
    Member {
        root: String,
        path: Vec<String>,
    },
    Opaque,
}

impl Target {
    fn member(self, field: &str) -> Target {
        match self {
            Target::Var(root) => Target::Member {
                root,
                path: vec![field.to_string()],
            },
            Target::Member { root, mut path } => {
                path.push(field.to_string());
                Target::Member { root, path }
            }
            _ => Target::Opaque,
        }
    }
}

enum Callee {
    /// A word alone as a statement: a call when a function has the name,
    /// otherwise text.
    Bareword(String),
    /// `name(…)` for a name that is no builtin.
    Name { name: String, addressed: bool },
    /// `${name(…)}`. Builtins cannot be called there, so a local or a
    /// function may have the name of one.
    Interpolated(String),
    /// `require("literal")`: the module's top level, on its first load.
    Require(String),
    /// `task_start("command", …)`: the handlers of that name.
    Task(Option<String>),
    /// `$f(…)`, or a callback handed to a builtin that runs it.
    Value(Target),
    /// `object.field(…)`: a member, else a function that takes the object
    /// first, else a send inside `address`.
    Method {
        object: Target,
        /// The object is a literal that can hold no member.
        literal: bool,
        field: String,
        addressed: bool,
    },
}

/// What a call gives back, by `return` or as the last value of its block, when
/// that may be a function.
enum Returned {
    /// The value of a variable.
    Var(String),
    /// The result of a function.
    Call(String),
    /// A word alone: the result of the function of that name, else text.
    Word(String),
    Unproved,
}

struct Call {
    to: Callee,
    label: String,
    line: usize,
}

struct Unit {
    kind: NeedsKind,
    name: String,
    line: usize,
    /// The unit a lambda is written in, whose variables it captures.
    parent: Option<usize>,
    /// Parameters, and locals that may hold a function value.
    callables: HashSet<String>,
    /// Locals bound to the result of the function of their own name.
    own_results: HashSet<String>,
    /// Every local assigned here.
    locals: HashSet<String>,
    globals: HashSet<String>,
    returned: Vec<Returned>,
    effects: Vec<Effect>,
    calls: Vec<Call>,
}

impl Unit {
    fn new(kind: NeedsKind, name: &str, line: usize) -> Unit {
        Unit {
            kind,
            name: name.to_string(),
            line,
            parent: None,
            callables: HashSet::new(),
            own_results: HashSet::new(),
            locals: HashSet::new(),
            globals: HashSet::new(),
            returned: Vec::new(),
            effects: Vec::new(),
            calls: Vec::new(),
        }
    }
}

/// The unit of a file's top-level code.
const TOP: usize = 0;

struct FileUnits {
    /// The file as reports name it.
    label: Option<String>,
    /// Where its relative requires resolve.
    dir: Option<PathBuf>,
    units: Vec<Unit>,
    functions: HashMap<String, Vec<usize>>,
    handlers: HashMap<String, Vec<usize>>,
    lambdas: HashMap<usize, usize>,
    /// Names bound once in the file, to a lambda or a member.
    bound: HashMap<String, Target>,
    /// Every variable and parameter name.
    variables: HashSet<String>,
    /// `$m` bound once to `require("<literal>")` → the literal.
    requires: HashMap<String, String>,
    /// Host functions, which win a bareword call.
    extensions: Extensions,
    /// The file runs another with `source` or `include`.
    includes: bool,
}

struct Collector {
    out: FileUnits,
    /// Names bound once in the file to a map literal, for reading options.
    maps: HashMap<String, Expr>,
    unit: usize,
    line: usize,
    addressed: bool,
    /// Walking `${…}` source, whose nodes are temporary and carry no lines.
    detached: bool,
}

/// Record what every unit of a file does. Names stay unresolved.
fn collect(
    stmts: &[Stmt],
    label: Option<String>,
    dir: Option<PathBuf>,
    extensions: Extensions,
) -> FileUnits {
    let mut collector = Collector::new(stmts, label, dir, extensions);
    collector.stmts(stmts);
    collector.out
}

/// The function value an expression names. `lambda` is its unit when the
/// expression is a lambda the collector has just walked.
fn target_of(expr: &Expr, lambda: Option<usize>) -> Target {
    match expr {
        Expr::FunctionLiteral { .. } => lambda.map_or(Target::Opaque, Target::Unit),
        Expr::Variable(name) => Target::Var(name.clone()),
        Expr::FieldAccess { object, field, .. } => target_of(object, None).member(field),
        Expr::Index { object, index } => match &**index {
            Expr::StringLiteral(key) => target_of(object, None).member(key),
            _ => Target::Opaque,
        },
        _ => Target::Opaque,
    }
}

/// How a path step names the called expression.
fn label_of(expr: &Expr) -> String {
    match expr {
        Expr::Variable(name) => format!("${name}"),
        Expr::FieldAccess { object, field, .. } => format!("{}.{field}", label_of(object)),
        Expr::Index { object, .. } => format!("{}[...]", label_of(object)),
        Expr::FunctionLiteral { .. } => "<lambda>".to_string(),
        _ => "(...)".to_string(),
    }
}

/// Whether a value with this declared shape is a callback the builtin runs.
/// `any` is not: `push($list, $f)` stores the function.
fn is_callback(shape: &TypeShape) -> bool {
    match shape {
        TypeShape::Function => true,
        TypeShape::AnyOf(shapes) => shapes.iter().any(is_callback),
        _ => false,
    }
}

/// Whether the result of a builtin may be a function. `None` for a name that
/// is no builtin.
fn may_return_function(name: &str) -> Option<bool> {
    builtins::is_reserved_callable(name).then(|| {
        builtins::builtin_info_of(name)
            .is_none_or(|info| shape_may_be_function(&info.contract.returns))
    })
}

/// An expression that builds a plain value, never a map or a function.
fn is_plain_literal(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::NumberLiteral(_)
            | Expr::StringLiteral(_)
            | Expr::EscapedQuoteStringLiteral(_)
            | Expr::BoolLiteral(_)
            | Expr::NilLiteral
            | Expr::InterpolatedString(_)
            | Expr::Heredoc(_)
            | Expr::ListLiteral(_)
    )
}

impl Collector {
    fn new(
        stmts: &[Stmt],
        label: Option<String>,
        dir: Option<PathBuf>,
        extensions: Extensions,
    ) -> Collector {
        let counts = binding_site_counts(stmts, false);
        let params = every_param_name(stmts);
        // The rule `check_require_calls` uses: one binding in the whole file, no
        // parameter of that name, and not a variable the runtime rewrites.
        let provable = |name: &str| !params.contains(name) && !INJECTED_VARS.contains(&name);
        let mut requires = literal_require_bindings(stmts, false);
        requires.retain(|name, _| provable(name));
        let includes = has_dynamic_include(stmts).0;
        let mut bound = HashMap::new();
        let mut maps = HashMap::new();
        walk_every_stmt(stmts, &mut |stmt| {
            if let StmtKind::Assignment { name, value } = &stmt.kind
                && counts.get(name) == Some(&1)
                && provable(name)
            {
                match value {
                    Expr::FunctionLiteral { .. } => {
                        bound.insert(name.clone(), Target::Node(node_id(value)));
                    }
                    Expr::FieldAccess { .. } | Expr::Index { .. } => {
                        bound.insert(name.clone(), target_of(value, None));
                    }
                    Expr::MapLiteral(_) => {
                        maps.insert(name.clone(), value.clone());
                    }
                    _ => {}
                }
            }
        });
        if includes {
            // The loaded file may rebind any of them.
            requires.clear();
            bound.clear();
            maps.clear();
        }
        let top = stmts
            .iter()
            .find(|stmt| {
                !matches!(
                    stmt.kind,
                    StmtKind::FunctionDef { .. } | StmtKind::On { .. }
                )
            })
            .or(stmts.first());
        let line = top.map_or(1, |stmt| stmt.line);
        let mut variables = params;
        variables.extend(counts.into_keys());
        Collector {
            out: FileUnits {
                label,
                dir,
                units: vec![Unit::new(NeedsKind::TopLevel, "<top level>", line)],
                functions: HashMap::new(),
                handlers: HashMap::new(),
                lambdas: HashMap::new(),
                bound,
                variables,
                requires,
                extensions,
                includes,
            },
            maps,
            unit: TOP,
            line: 0,
            addressed: false,
            detached: false,
        }
    }

    fn effect(&mut self, class: CapabilityClass, label: &str) {
        // `pure` has no slot.
        if let Some(slot) = CLASSES.iter().position(|c| *c == class) {
            self.effect_at(slot, "", label);
        }
    }

    fn unknown(&mut self, why: &'static str, label: &str) {
        self.effect_at(UNKNOWN, why, label);
    }

    fn effect_at(&mut self, slot: usize, why: &'static str, label: &str) {
        let line = self.line;
        self.out.units[self.unit].effects.push(Effect {
            slot,
            why,
            label: label.to_string(),
            line,
        });
    }

    fn call_to(&mut self, to: Callee, label: String) {
        let line = self.line;
        self.out.units[self.unit]
            .calls
            .push(Call { to, label, line });
    }

    /// Walk `body` as a unit of its own. Nothing of it is charged to the
    /// unit it is written in: that takes a call.
    fn in_unit(&mut self, unit: Unit, body: impl FnOnce(&mut Self)) -> usize {
        let id = self.out.units.len();
        self.out.units.push(unit);
        let outer = std::mem::replace(&mut self.unit, id);
        let addressed = std::mem::replace(&mut self.addressed, false);
        body(self);
        self.unit = outer;
        self.addressed = addressed;
        id
    }

    /// A function or lambda: its parameter defaults may run on a call.
    fn function(&mut self, mut unit: Unit, params: &[Param], body: &FunctionBody) -> usize {
        unit.callables = params.iter().map(|p| p.name.clone()).collect();
        self.in_unit(unit, |c| {
            for default in params.iter().filter_map(|p| p.default.as_ref()) {
                c.expr(default);
            }
            match body {
                FunctionBody::Block(stmts) => {
                    c.stmts(stmts);
                    c.block_value(stmts);
                }
                FunctionBody::Expression(e) => {
                    c.expr(e);
                    c.returns(e);
                }
            }
        })
    }

    /// A local that may hold a function value shadows a function of its name
    /// inside this unit. `$config = config()` is everywhere, so what that
    /// function returns decides it, once every function is known.
    fn binds(&mut self, name: &str, value: Option<&Expr>) {
        let unit = &mut self.out.units[self.unit];
        unit.locals.insert(name.to_string());
        let names = match value {
            Some(Expr::FunctionCall { name: called, .. }) if called == name => {
                match may_return_function(name) {
                    Some(false) => return,
                    Some(true) => &mut unit.callables,
                    None => &mut unit.own_results,
                }
            }
            Some(value) if !may_be_callable(value) => return,
            _ => &mut unit.callables,
        };
        names.insert(name.to_string());
    }

    /// Note the value a function's block ends with. Without a `return`, a call
    /// gives that back, or nil when the run time took its fast path.
    ///
    /// No catch-all arm: a new kind of statement has to say what its value is.
    fn block_value(&mut self, stmts: &[Stmt]) {
        let Some(last) = stmts.last() else { return };
        match &last.kind {
            StmtKind::Expression(Expr::StringLiteral(name)) => {
                self.out.units[self.unit]
                    .returned
                    .push(Returned::Word(name.clone()));
            }
            StmtKind::Expression(e) => self.returns(e),
            StmtKind::If {
                then_body,
                else_ifs,
                else_body,
                ..
            } => {
                self.block_value(then_body);
                for (_, body) in else_ifs {
                    self.block_value(body);
                }
                self.block_value(else_body.as_deref().unwrap_or_default());
            }
            StmtKind::Select {
                cases, otherwise, ..
            } => {
                for (_, body) in cases {
                    self.block_value(body);
                }
                self.block_value(otherwise.as_deref().unwrap_or_default());
            }
            // The value of `finally` is dropped.
            StmtKind::TryCatch {
                try_body, catch, ..
            } => {
                self.block_value(try_body);
                if let Some(clause) = catch {
                    self.block_value(&clause.body);
                }
            }
            StmtKind::Address { body, .. } | StmtKind::Provide { body, .. } => {
                self.block_value(body);
            }
            StmtKind::Chain { left, right, .. } => {
                self.block_value(std::slice::from_ref(&**left));
                self.block_value(std::slice::from_ref(&**right));
            }
            // The file they run decides, and `includes` leaves nothing proved.
            StmtKind::Source { .. } | StmtKind::Include { .. } => {}
            // `returns` has noted it.
            StmtKind::Return(_) => {}
            // Text, a status or a reply.
            StmtKind::Send { .. }
            | StmtKind::Emit { .. }
            | StmtKind::Sh { .. }
            | StmtKind::PipeToExternal { .. } => {}
            // Nil.
            StmtKind::Global(_)
            | StmtKind::Assignment { .. }
            | StmtKind::FieldAssignment { .. }
            | StmtKind::IndexAssignment { .. }
            | StmtKind::PathAssignment { .. }
            | StmtKind::For { .. }
            | StmtKind::ForEach { .. }
            | StmtKind::While { .. }
            | StmtKind::Loop { .. }
            | StmtKind::Break(_)
            | StmtKind::Continue(_)
            | StmtKind::BreakIf(..)
            | StmtKind::ContinueIf(..)
            | StmtKind::FunctionDef { .. }
            | StmtKind::On { .. }
            | StmtKind::Print { .. }
            | StmtKind::Parse { .. }
            | StmtKind::Die(_)
            | StmtKind::Export { .. }
            | StmtKind::Alias { .. } => {}
        }
    }

    /// Note a returned value that may be a function.
    fn returns(&mut self, value: &Expr) {
        let returned = match value {
            Expr::Variable(name) => Returned::Var(name.clone()),
            Expr::FunctionCall { name, .. } => match may_return_function(name) {
                Some(false) => return,
                Some(true) => Returned::Unproved,
                None => Returned::Call(name.clone()),
            },
            Expr::Ternary {
                then_branch,
                else_branch,
                ..
            } => {
                self.returns(then_branch);
                return self.returns(else_branch);
            }
            Expr::BinaryOp {
                op: BinOp::And | BinOp::Or | BinOp::NilCoalesce,
                left,
                right,
            } => {
                self.returns(left);
                return self.returns(right);
            }
            value if may_be_callable(value) => Returned::Unproved,
            _ => return,
        };
        self.out.units[self.unit].returned.push(returned);
    }

    fn stmts(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            let outer = self.line;
            if !self.detached {
                self.line = stmt.line;
            }
            self.stmt(stmt);
            self.line = outer;
        }
    }

    /// No catch-all arm: a new kind of statement has to say what it touches.
    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Break(_) | StmtKind::Continue(_) => {}
            StmtKind::Global(names) => {
                self.out.units[self.unit]
                    .globals
                    .extend(names.iter().cloned());
            }
            StmtKind::Expression(Expr::StringLiteral(name)) if is_plain_name(name) => {
                self.call_to(Callee::Bareword(name.clone()), name.clone());
            }
            StmtKind::Expression(e)
            | StmtKind::Die(e)
            | StmtKind::BreakIf(e, _)
            | StmtKind::ContinueIf(e, _)
            | StmtKind::Parse { source: e, .. } => {
                self.expr(e);
            }
            StmtKind::Assignment { name, value } => {
                self.expr(value);
                self.binds(name, Some(value));
            }
            StmtKind::FieldAssignment { value, .. } => {
                self.expr(value);
            }
            StmtKind::IndexAssignment { index, value, .. } => {
                self.expr(index);
                self.expr(value);
            }
            StmtKind::PathAssignment { path, value, .. } => {
                for seg in path {
                    if let PathSeg::Index(e) = seg {
                        self.expr(e);
                    }
                }
                self.expr(value);
            }
            StmtKind::If {
                condition,
                then_body,
                else_ifs,
                else_body,
            } => self.branches(condition, then_body, else_ifs, else_body.as_deref()),
            StmtKind::For {
                start,
                end,
                step,
                body,
                ..
            } => {
                self.expr(start);
                self.expr(end);
                if let Some(step) = step {
                    self.expr(step);
                }
                self.stmts(body);
            }
            StmtKind::ForEach {
                var,
                index_var,
                iterable,
                body,
                ..
            } => {
                self.expr(iterable);
                self.binds(var, None);
                if let Some(index) = index_var {
                    self.binds(index, None);
                }
                self.stmts(body);
            }
            StmtKind::While {
                condition, body, ..
            } => {
                self.expr(condition);
                self.stmts(body);
            }
            StmtKind::Loop { body, .. } => self.stmts(body),
            StmtKind::FunctionDef { name, params, body } => {
                let unit = Unit::new(NeedsKind::Function, name, self.line);
                let id = self.function(unit, params, body);
                self.out.functions.entry(name.clone()).or_default().push(id);
            }
            StmtKind::Return(value) => {
                if let Some(value) = value {
                    self.expr(value);
                    self.returns(value);
                }
            }
            StmtKind::Select {
                value,
                cases,
                otherwise,
            } => {
                self.expr(value);
                for (case, body) in cases {
                    self.expr(case);
                    self.stmts(body);
                }
                if let Some(body) = otherwise {
                    self.stmts(body);
                }
            }
            StmtKind::Print { args, .. } => {
                for arg in args {
                    self.expr(arg);
                }
            }
            StmtKind::TryCatch {
                try_body,
                catch,
                finally_body,
            } => {
                self.stmts(try_body);
                if let Some(clause) = catch {
                    self.stmts(&clause.body);
                }
                if let Some(body) = finally_body {
                    self.stmts(body);
                }
            }
            // Writes the environment every thread and child reads, which the
            // run-time policy gates as `process`.
            StmtKind::Export { name, value } => {
                self.expr(value);
                self.binds(name, Some(value));
                self.effect(CapabilityClass::Process, "export");
            }
            StmtKind::Alias { name, command } => {
                for e in name.iter().chain(command) {
                    self.expr(e);
                }
            }
            StmtKind::Send {
                target,
                command,
                args,
            } => self.bus("send", target, command, args),
            StmtKind::Emit {
                target,
                command,
                args,
            } => self.bus("emit", target, command, args),
            StmtKind::Address { target, body } => {
                self.expr(target);
                self.effect(CapabilityClass::Bus, "address");
                let addressed = std::mem::replace(&mut self.addressed, true);
                self.stmts(body);
                self.addressed = addressed;
            }
            // The body runs in place. A faked call still counts as the real one:
            // only tests hold a `provide`.
            StmtKind::Provide { fakes, body } => {
                self.expr(fakes);
                self.stmts(body);
            }
            // Registering runs nothing: a message starts the body later.
            StmtKind::On { command, body, .. } => {
                let unit = Unit::new(NeedsKind::Handler, command, self.line);
                let id = self.in_unit(unit, |c| c.stmts(body));
                self.out
                    .handlers
                    .entry(command.clone())
                    .or_default()
                    .push(id);
            }
            StmtKind::Source { path } => self.other_file("source", path),
            StmtKind::Include { path } => self.other_file("include", path),
            StmtKind::Sh { command } => {
                self.expr(command);
                self.effect(CapabilityClass::Process, "sh");
            }
            StmtKind::PipeToExternal {
                stmt: inner,
                command,
            } => {
                self.stmts(std::slice::from_ref(inner.as_ref()));
                let program = command.split_whitespace().next().unwrap_or("");
                self.effect(CapabilityClass::Process, &format!("| {program}"));
            }
            StmtKind::Chain { left, right, .. } => {
                self.stmts(std::slice::from_ref(left.as_ref()));
                self.stmts(std::slice::from_ref(right.as_ref()));
            }
        }
    }

    fn branches(
        &mut self,
        condition: &Expr,
        then_body: &[Stmt],
        else_ifs: &[(Expr, Vec<Stmt>)],
        else_body: Option<&[Stmt]>,
    ) {
        self.expr(condition);
        self.stmts(then_body);
        for (condition, body) in else_ifs {
            self.expr(condition);
            self.stmts(body);
        }
        if let Some(body) = else_body {
            self.stmts(body);
        }
    }

    fn bus(&mut self, word: &str, target: &Expr, command: &Expr, args: &[(String, Expr)]) {
        self.expr(target);
        self.expr(command);
        for (_, value) in args {
            self.expr(value);
        }
        self.effect(CapabilityClass::Bus, word);
    }

    fn other_file(&mut self, word: &str, path: &Expr) {
        self.expr(path);
        self.effect(CapabilityClass::FsRead, word);
        self.unknown(WHY_SOURCE, word);
    }

    /// Walk an expression. Returns the unit of a lambda, for the caller that
    /// runs it on the spot. No catch-all arm, as in [`Self::stmt`].
    fn expr(&mut self, expr: &Expr) -> Option<usize> {
        match expr {
            Expr::NumberLiteral(_)
            | Expr::StringLiteral(_)
            | Expr::EscapedQuoteStringLiteral(_)
            | Expr::BoolLiteral(_)
            | Expr::NilLiteral
            | Expr::Variable(_) => {}
            Expr::InterpolatedString(parts) | Expr::Heredoc(parts) => {
                for part in parts {
                    match part {
                        StringPart::Literal(_) | StringPart::EnvVar(_) => {}
                        StringPart::Variable(spec) => self.interpolation(spec),
                        StringPart::CommandSub(_) => {
                            self.effect(CapabilityClass::Process, "$(...)");
                        }
                    }
                }
            }
            Expr::BinaryOp { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::UnaryOp { operand, .. } => {
                self.expr(operand);
            }
            Expr::Ternary {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(cond);
                self.expr(then_branch);
                self.expr(else_branch);
            }
            Expr::If(e) => {
                self.branches(
                    &e.condition,
                    &e.then_body,
                    &e.else_ifs,
                    e.else_body.as_deref(),
                );
            }
            Expr::FunctionCall { name, args } => self.call(name, args),
            Expr::FunctionLiteral { params, body } => {
                let mut unit = Unit::new(NeedsKind::Lambda, "<lambda>", self.line);
                unit.parent = Some(self.unit);
                let id = self.function(unit, params, body);
                if !self.detached {
                    self.out.lambdas.insert(node_id(expr), id);
                }
                return Some(id);
            }
            Expr::ValueCall { callee, args } => {
                let lambda = self.expr(callee);
                for arg in args {
                    self.expr(arg);
                }
                self.call_to(Callee::Value(target_of(callee, lambda)), label_of(callee));
            }
            Expr::MethodCall {
                object,
                field,
                args,
            } => {
                self.expr(object);
                for arg in args {
                    self.expr(arg);
                }
                let to = Callee::Method {
                    object: target_of(object, None),
                    literal: is_plain_literal(object),
                    field: field.clone(),
                    addressed: self.addressed,
                };
                self.call_to(to, format!("{}.{field}", label_of(object)));
            }
            Expr::Index { object, index } => {
                self.expr(object);
                self.expr(index);
            }
            Expr::FieldAccess { object, .. } => {
                self.expr(object);
            }
            Expr::ListLiteral(items) => {
                for item in items {
                    self.expr(item);
                }
            }
            Expr::MapLiteral(entries) => {
                for (_, value) in entries {
                    self.expr(value);
                }
            }
            Expr::Send {
                target,
                command,
                args,
            } => self.bus("send", target, command, args),
            Expr::Sh(command) => {
                self.expr(command);
                self.effect(CapabilityClass::Process, "sh");
            }
            Expr::CommandSub(_) => self.effect(CapabilityClass::Process, "$(...)"),
        }
        None
    }

    /// `name(args)`.
    fn call(&mut self, name: &str, args: &[Expr]) {
        let lambdas: Vec<Option<usize>> = args.iter().map(|arg| self.expr(arg)).collect();
        if !builtins::is_reserved_callable(name) {
            let to = Callee::Name {
                name: name.to_string(),
                addressed: self.addressed,
            };
            self.call_to(to, name.to_string());
            return;
        }
        if LEFT_OUT.contains(&name) {
            if name == "require" {
                match args {
                    [Expr::StringLiteral(path)] => {
                        self.call_to(Callee::Require(path.clone()), name.to_string());
                    }
                    _ => self.unknown(WHY_REQUIRE, name),
                }
            }
            return;
        }
        if RESERVED_BUS.contains(&name) {
            self.effect(CapabilityClass::Bus, name);
            return;
        }
        let Some(info) = builtins::builtin_info_of(name) else {
            return;
        };
        self.effect(info.capability, name);
        for class in info.contract.required_caps {
            self.effect(*class, name);
        }
        for class in crate::provide::also_uses(name) {
            self.effect(class, name);
        }
        for cond in info.contract.cond_caps {
            match self.option_engaged(name, args, cond.option) {
                Some(true) => self.effect(cond.capability, name),
                Some(false) => {}
                None => self.unknown(WHY_OPTIONS, name),
            }
        }
        if name == "task_start" {
            let command = match args.first() {
                Some(Expr::StringLiteral(command)) => Some(command.clone()),
                _ => None,
            };
            self.call_to(Callee::Task(command), name.to_string());
        }
        for (i, arg) in args.iter().enumerate() {
            let runs = info
                .contract
                .args
                .get(i)
                .is_some_and(|declared| is_callback(&declared.kind));
            if runs && !is_plain_literal(arg) {
                self.call_to(Callee::Value(target_of(arg, lambdas[i])), name.to_string());
            }
        }
    }

    /// Whether the call passes `option` where the builtin reads its options.
    /// `None` when an argument lint cannot read decides it.
    fn option_engaged(&self, name: &str, args: &[Expr], option: &str) -> Option<bool> {
        let (headers, options) = option_slots(name)?;
        // `http_request(method, url, {timeout: 1})` has no body.
        let headers = match headers {
            Some(_) if name == "http_request" && args.len() == 3 => Some(2),
            _ => headers,
        };
        let arg = |i: usize| {
            args.get(i).map(|arg| match arg {
                Expr::Variable(name) => self.maps.get(name).unwrap_or(arg),
                _ => arg,
            })
        };
        let (map, only_options) = match (arg(options), headers.and_then(arg)) {
            (Some(map), _) => (map, false),
            (None, Some(map)) => (map, true),
            (None, None) => return Some(false),
        };
        let Expr::MapLiteral(entries) = map else {
            let plain = is_plain_literal(map) || matches!(map, Expr::FunctionLiteral { .. });
            return plain.then_some(false);
        };
        if only_options
            && !entries
                .iter()
                .all(|(key, _)| HTTP_OPTIONS.contains(&key.as_str()))
        {
            // They are headers.
            return Some(false);
        }
        let Some((_, value)) = entries.iter().rev().find(|(key, _)| key == option) else {
            return Some(false);
        };
        match value {
            _ if option != "append" => Some(true),
            Expr::BoolLiteral(append) => Some(*append),
            value => is_plain_literal(value).then_some(false),
        }
    }

    /// `${path}`, `${f(x)}`, `${m.k[i]}` and the fallback after `??`/`?:`,
    /// split the way the evaluator splits them. A head called here reaches
    /// functions only, never builtins.
    fn interpolation(&mut self, spec: &str) {
        let detached = std::mem::replace(&mut self.detached, true);
        let (path, fallback) = split_interp_coalesce(spec);
        if path.contains(['[', '(']) {
            let mut value = Target::Opaque;
            let mut label = String::new();
            for (i, segment) in split_interp_segments(path).into_iter().enumerate() {
                let (base, suffixes) = split_segment_suffixes(segment);
                let mut head = i == 0
                    && suffixes
                        .iter()
                        .any(|suffix| matches!(suffix, InterpSuffix::Call(_)));
                if i > 0 {
                    value = value.member(base);
                    label = format!("{label}.{base}");
                } else {
                    value = Target::Var(base.to_string());
                    label = if head {
                        base.to_string()
                    } else {
                        format!("${base}")
                    };
                }
                for suffix in suffixes {
                    match suffix {
                        InterpSuffix::Index(src) => {
                            let index = self.fragments(src);
                            value = match index.as_slice() {
                                [Expr::StringLiteral(key)] => value.member(key),
                                _ => Target::Opaque,
                            };
                            label.push_str("[...]");
                            head = false;
                        }
                        InterpSuffix::Call(src) => {
                            self.fragments(src);
                            let to = if !head {
                                Callee::Value(value)
                            } else {
                                Callee::Interpolated(base.to_string())
                            };
                            self.call_to(to, label.clone());
                            value = Target::Opaque;
                            head = false;
                        }
                    }
                }
            }
        }
        if let Some((_, src)) = fallback
            && let Some(stmts) = parse_interp_source(src)
        {
            self.stmts(&stmts);
        }
        self.detached = detached;
    }

    /// Walk the expressions inside a `[…]` or `(…)` suffix.
    fn fragments(&mut self, src: &str) -> Vec<Expr> {
        let mut out = Vec::new();
        for stmt in parse_interp_source(src).unwrap_or_default() {
            if let StmtKind::Expression(e) = stmt.kind {
                self.expr(&e);
                out.push(e);
            }
        }
        out
    }
}

// ── names to units ───────────────────────────────────────────────────

#[derive(Clone)]
enum Node {
    /// A unit of the same file.
    Here(usize),
    /// An exported function of a module, or its top level.
    Module {
        key: ModuleKey,
        function: Option<String>,
    },
}

struct Edge {
    to: Node,
    label: String,
    line: usize,
}

#[derive(Default)]
struct Resolved {
    effects: Vec<Effect>,
    edges: Vec<Edge>,
}

/// A module as other files reach it.
struct NeedsModule {
    /// `None` when they are decided at run time.
    exports: Option<ModuleExports>,
    units: FileUnits,
    resolved: OnceCell<Rc<Vec<Resolved>>>,
}

/// A set of host functions, and its place in the cache's list of them.
#[derive(Clone)]
struct Extensions {
    id: usize,
    names: Rc<HashSet<String>>,
}

/// A canonical path, and the id of the host functions it was read under: they
/// decide what its calls mean.
type ModuleKey = (usize, PathBuf);

struct ModuleTable {
    extensions: Vec<Rc<HashSet<String>>>,
    modules: HashMap<ModuleKey, Option<Rc<NeedsModule>>>,
    /// Bytes read so far.
    bytes: u64,
    max_modules: usize,
    max_bytes: u64,
}

/// Modules already read. Clones share the table, so one lint run over many
/// files parses each module once; make a fresh one for a run that must see
/// edits.
#[derive(Clone)]
pub struct NeedsCache(Rc<RefCell<ModuleTable>>);

impl Default for NeedsCache {
    fn default() -> Self {
        NeedsCache::with_limits(MAX_MODULES, MAX_BYTES)
    }
}

impl std::fmt::Debug for NeedsCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NeedsCache({} modules)", self.0.borrow().modules.len())
    }
}

impl NeedsCache {
    /// A table that reads at most this many modules and bytes.
    pub fn with_limits(max_modules: usize, max_bytes: u64) -> NeedsCache {
        NeedsCache(Rc::new(RefCell::new(ModuleTable {
            extensions: Vec::new(),
            modules: HashMap::new(),
            bytes: 0,
            max_modules,
            max_bytes,
        })))
    }

    /// A module already read. The table is free again on return: resolving a
    /// module reads others into it.
    fn known(&self, key: &ModuleKey) -> Option<Rc<NeedsModule>> {
        self.0.borrow().modules.get(key).cloned().flatten()
    }

    fn extensions(&self, names: &[String]) -> Extensions {
        let names: HashSet<String> = names.iter().cloned().collect();
        let known = &mut self.0.borrow_mut().extensions;
        let id = known
            .iter()
            .position(|other| **other == names)
            .unwrap_or_else(|| {
                known.push(Rc::new(names));
                known.len() - 1
            });
        Extensions {
            id,
            names: Rc::clone(&known[id]),
        }
    }

    /// `None` when the file is missing, does not parse or is past the limits.
    fn load(
        &self,
        path: &Path,
        literal: &str,
        extensions: &Extensions,
    ) -> Option<(ModuleKey, Rc<NeedsModule>)> {
        if !path.is_file() {
            return None;
        }
        let at = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let key = (extensions.id, at);
        if self.0.borrow().modules.contains_key(&key) {
            return self.known(&key).map(|module| (key, module));
        }
        {
            let mut table = self.0.borrow_mut();
            let bytes = table.bytes + std::fs::metadata(path).ok()?.len();
            if table.modules.len() >= table.max_modules || bytes > table.max_bytes {
                return None;
            }
            table.bytes = bytes;
        }
        let module = parse_module(path).map(|stmts| {
            let here = std::env::current_dir().ok();
            let shown = here
                .and_then(|dir| key.1.strip_prefix(dir).ok().map(Path::to_path_buf))
                .unwrap_or_else(|| key.1.clone());
            let units = collect(
                &stmts,
                Some(shown.display().to_string()),
                canonical_dir(path),
                extensions.clone(),
            );
            Rc::new(NeedsModule {
                exports: module_exports(&stmts, path, literal),
                units,
                resolved: OnceCell::new(),
            })
        });
        self.0
            .borrow_mut()
            .modules
            .insert(key.clone(), module.clone());
        module.map(|module| (key, module))
    }
}

/// Where a call may land. Both may hold: a function of the name exists and a
/// variable may shadow it.
#[derive(Default)]
struct Landing {
    nodes: Vec<Node>,
    unknown: Option<&'static str>,
    bus: bool,
}

impl Landing {
    fn unknown(why: &'static str) -> Landing {
        Landing {
            unknown: Some(why),
            ..Landing::default()
        }
    }

    fn node(node: Node) -> Landing {
        Landing {
            nodes: vec![node],
            ..Landing::default()
        }
    }
}

struct Resolver<'a> {
    file: &'a FileUnits,
    cache: &'a NeedsCache,
}

fn resolve(file: &FileUnits, cache: &NeedsCache) -> Rc<Vec<Resolved>> {
    let resolver = Resolver { file, cache };
    let units = file.units.iter().enumerate().map(|(id, unit)| {
        let mut out = Resolved {
            effects: unit.effects.clone(),
            edges: Vec::new(),
        };
        for call in &unit.calls {
            let landing = resolver.land(id, &call.to);
            let effect = |slot, why| Effect {
                slot,
                why,
                label: call.label.clone(),
                line: call.line,
            };
            if landing.bus {
                let bus = CLASSES.iter().position(|c| *c == CapabilityClass::Bus);
                out.effects.extend(bus.map(|slot| effect(slot, "")));
            }
            if let Some(why) = landing.unknown {
                out.effects.push(effect(UNKNOWN, why));
            }
            for to in landing.nodes {
                out.edges.push(Edge {
                    to,
                    label: call.label.clone(),
                    line: call.line,
                });
            }
        }
        out
    });
    Rc::new(units.collect())
}

impl Resolver<'_> {
    /// Every definition of `name` in this file: which one a call reaches
    /// depends on what has run, so all of them count.
    fn functions(&self, name: &str) -> Vec<Node> {
        let ids = self.file.functions.get(name);
        ids.into_iter()
            .flatten()
            .map(|id| Node::Here(*id))
            .collect()
    }

    /// A file this one runs may define any name.
    fn redefinable(&self) -> Option<&'static str> {
        self.file.includes.then_some(WHY_REDEFINED)
    }

    /// A call of `name` that has definitions here. Something else may still
    /// answer it: a variable that holds a function, or a definition in a file
    /// this one runs.
    fn defined(&self, unit: usize, name: &str, nodes: Vec<Node>) -> Landing {
        let unknown = if self.shadowed(unit, name) {
            // The variable comes first.
            Some(WHY_VALUE)
        } else {
            self.redefinable()
        };
        Landing {
            nodes,
            unknown,
            bus: false,
        }
    }

    /// Whether a variable that may hold a function answers a call of `name`
    /// before a function of that name does: one of this unit's own frame, one a
    /// lambda captures, or one of the file's own code, which every function of
    /// a `require()`d module sees as a local. The file's own code finds the
    /// function first.
    fn shadowed(&self, unit: usize, name: &str) -> bool {
        let mut at = Some(unit);
        while let Some(id) = at {
            if id != TOP && self.holds_function(id, name) {
                return true;
            }
            at = self.file.units[id].parent;
        }
        unit != TOP && self.holds_function(TOP, name)
    }

    /// Whether what a unit binds to `$name` may be a function.
    fn holds_function(&self, id: usize, name: &str) -> bool {
        let unit = &self.file.units[id];
        unit.callables.contains(name)
            || (unit.own_results.contains(name) && self.returns_function(name))
    }

    /// Whether calling `name` may give a function back: false only when every
    /// value it can end with is proved to be something else.
    fn returns_function(&self, name: &str) -> bool {
        let top = &self.file.units[TOP].callables;
        let mut names = vec![name];
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some(name) = names.pop() {
            if !seen.insert(name) {
                continue;
            }
            let Some(ids) = self.file.functions.get(name) else {
                // The prelude's return numbers.
                if prelude_function_names().contains(name) && !self.file.includes {
                    continue;
                }
                return true;
            };
            if self.file.includes || self.file.extensions.names.contains(name) {
                return true;
            }
            for unit in ids.iter().map(|id| &self.file.units[*id]) {
                for returned in &unit.returned {
                    match returned {
                        Returned::Unproved => return true,
                        Returned::Word(word) if !self.file.functions.contains_key(word) => {}
                        Returned::Call(called) | Returned::Word(called) => {
                            if unit.callables.contains(called) || top.contains(called) {
                                return true;
                            }
                            names.push(called);
                        }
                        Returned::Var(var) => {
                            if unit.callables.contains(var)
                                || top.contains(var)
                                || unit.globals.contains(var)
                                || !unit.locals.contains(var)
                            {
                                return true;
                            }
                            if unit.own_results.contains(var) {
                                names.push(var);
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// A call inside an interpolation finds what [`Self::shadowed`] describes,
    /// then a named function. It never finds a builtin, and the file's own code
    /// never finds a variable.
    fn interpolated(&self, unit: usize, name: &str) -> Landing {
        let nodes = self.functions(name);
        if !nodes.is_empty() {
            return self.defined(unit, name, nodes);
        }
        if self.shadowed(unit, name) {
            return self.value(&Target::Var(name.to_string()), 0);
        }
        if builtins::is_reserved_callable(name) {
            // The call raises, or its `??` answers, unless a sourced file
            // defines the name.
            return Landing {
                unknown: self.redefinable(),
                ..Landing::default()
            };
        }
        self.undefined(name, false)
    }

    /// `name(…)` for a name that is no builtin.
    fn name(&self, unit: usize, name: &str, addressed: bool) -> Landing {
        if self.file.extensions.names.contains(name) {
            return Landing::unknown(WHY_MISSING);
        }
        let nodes = self.functions(name);
        if !nodes.is_empty() {
            return self.defined(unit, name, nodes);
        }
        // A prelude function is a function like the file's own: only a
        // callable variable comes before it.
        let prelude = prelude_function_names().contains(name);
        if self.file.variables.contains(name) && (!prelude || self.shadowed(unit, name)) {
            // Inside `address` a variable that holds no function leaves the
            // call a send.
            return Landing {
                bus: addressed,
                ..self.value(&Target::Var(name.to_string()), 0)
            };
        }
        self.undefined(name, addressed)
    }

    fn land(&self, unit: usize, to: &Callee) -> Landing {
        match to {
            Callee::Bareword(name) => {
                let nodes = self.functions(name);
                if nodes.is_empty() {
                    // Text, unless a sourced file defines it.
                    Landing {
                        unknown: self.redefinable(),
                        ..Landing::default()
                    }
                } else {
                    self.defined(unit, name, nodes)
                }
            }
            Callee::Interpolated(name) => self.interpolated(unit, name),
            Callee::Name { name, addressed } => self.name(unit, name, *addressed),
            Callee::Require(path) => {
                let at = resolve_require_path(path, self.file.dir.as_deref());
                match self.cache.load(&at, path, &self.file.extensions) {
                    Some((key, _)) => Landing::node(Node::Module {
                        key,
                        function: None,
                    }),
                    None => Landing::unknown(WHY_LOAD),
                }
            }
            Callee::Task(command) => {
                let ids = command
                    .as_ref()
                    .and_then(|command| self.file.handlers.get(command));
                // Handlers belong to the program, not the file: another file may
                // register the name, and `on @.save` answers `svc.save` when
                // served as `svc`.
                Landing {
                    nodes: ids
                        .into_iter()
                        .flatten()
                        .map(|id| Node::Here(*id))
                        .collect(),
                    unknown: Some(WHY_TASK),
                    bus: false,
                }
            }
            Callee::Value(target) => self.value(target, 0),
            Callee::Method {
                object,
                literal,
                field,
                addressed,
            } => {
                let module = self.module(object);
                if let Some((key, module)) = &module
                    && let Some(landing) = export(key, module, field)
                {
                    return landing;
                }
                // No such member, when lint can tell: the object becomes the
                // first argument of an extension or a function.
                let no_member = *literal || module.is_some();
                let mut landing = if self.file.extensions.names.contains(field) {
                    Landing::unknown(WHY_MISSING)
                } else {
                    let nodes = self.functions(field);
                    if nodes.is_empty() {
                        self.undefined(field, *addressed)
                    } else {
                        Landing {
                            nodes,
                            unknown: self.redefinable(),
                            bus: false,
                        }
                    }
                };
                if !no_member {
                    landing.unknown = Some(WHY_MEMBER);
                }
                landing
            }
        }
    }

    /// A name no function here has: the prelude's are pure, and inside
    /// `address` the rest are sends.
    fn undefined(&self, name: &str, addressed: bool) -> Landing {
        let prelude = prelude_function_names().contains(name);
        if prelude || addressed {
            Landing {
                bus: !prelude,
                unknown: self.redefinable(),
                ..Landing::default()
            }
        } else {
            Landing::unknown(WHY_MISSING)
        }
    }

    /// What calling a function value runs. `depth` bounds `$a = $b.c` chains.
    fn value(&self, target: &Target, depth: usize) -> Landing {
        match target {
            Target::Unit(id) => Landing::node(Node::Here(*id)),
            Target::Node(node) => match self.file.lambdas.get(node) {
                Some(id) => Landing::node(Node::Here(*id)),
                None => Landing::unknown(WHY_VALUE),
            },
            Target::Var(name) => match self.file.bound.get(name) {
                Some(bound) if depth < 8 => self.value(bound, depth + 1),
                _ => Landing::unknown(WHY_VALUE),
            },
            Target::Member { root, path } => {
                let Some((field, parents)) = path.split_last() else {
                    return Landing::unknown(WHY_VALUE);
                };
                let object = if parents.is_empty() {
                    Target::Var(root.clone())
                } else {
                    Target::Member {
                        root: root.clone(),
                        path: parents.to_vec(),
                    }
                };
                self.module(&object)
                    .and_then(|(key, module)| export(&key, &module, field))
                    .unwrap_or_else(|| Landing::unknown(WHY_MEMBER))
            }
            Target::Opaque => Landing::unknown(WHY_VALUE),
        }
    }

    /// The module a value provably holds: `$m` bound once to a literal
    /// `require()`, or an export of one bound the same way.
    fn module(&self, target: &Target) -> Option<(ModuleKey, Rc<NeedsModule>)> {
        let (root, path): (&str, &[String]) = match target {
            Target::Var(name) => (name, &[]),
            Target::Member { root, path } => (root, path),
            _ => return None,
        };
        let extensions = &self.file.extensions;
        let literal = self.file.requires.get(root)?;
        let at = resolve_require_path(literal, self.file.dir.as_deref());
        let mut found = self.cache.load(&at, literal, extensions)?;
        for field in path {
            let exports = found.1.exports.as_ref()?;
            let literal = exports.requires.get(field)?;
            let at = resolve_require_path(literal, exports.dir.as_deref());
            found = self.cache.load(&at, literal, extensions)?;
        }
        found.1.exports.is_some().then_some(found)
    }
}

/// A call of `field` on a module. `None` when it exports no such name.
fn export(key: &ModuleKey, module: &NeedsModule, field: &str) -> Option<Landing> {
    let exports = module.exports.as_ref()?;
    if exports.functions.contains_key(field) {
        return Some(Landing::node(Node::Module {
            key: key.clone(),
            function: Some(field.to_string()),
        }));
    }
    exports
        .maybe
        .contains(field)
        .then(|| Landing::unknown(WHY_EXPORT))
}

// ── propagation ──────────────────────────────────────────────────────

/// How a unit reaches a slot, on a shortest path.
#[derive(Clone, Copy)]
struct Reach {
    /// The first call on it, as an edge of the unit and the node it leads to.
    /// `None` when the unit has the effect itself.
    next: Option<(usize, usize)>,
    /// The unit whose own effect ends the path, and that effect.
    end: (usize, usize),
    steps: usize,
}

enum Source<'a> {
    Root(&'a FileUnits),
    Module(Rc<NeedsModule>),
}

impl Source<'_> {
    fn units(&self) -> &FileUnits {
        match self {
            Source::Root(units) => units,
            Source::Module(module) => &module.units,
        }
    }
}

struct Graph<'a> {
    files: Vec<Source<'a>>,
    resolved: Vec<Rc<Vec<Resolved>>>,
    /// Node of each file's unit 0.
    base: Vec<usize>,
    /// Node → (file, unit).
    nodes: Vec<(usize, usize)>,
    reach: Vec<[Option<Reach>; SLOTS]>,
}

impl<'a> Graph<'a> {
    /// The file and every module its calls lead into.
    fn build(root: &'a FileUnits, cache: &NeedsCache) -> Graph<'a> {
        let mut graph = Graph {
            files: Vec::new(),
            resolved: Vec::new(),
            base: Vec::new(),
            nodes: Vec::new(),
            reach: Vec::new(),
        };
        let mut placed: HashMap<ModuleKey, usize> = HashMap::new();
        graph.place(Source::Root(root), resolve(root, cache));
        let mut next = 0;
        while next < graph.files.len() {
            let resolved = Rc::clone(&graph.resolved[next]);
            for edge in resolved.iter().flat_map(|unit| &unit.edges) {
                if let Node::Module { key, .. } = &edge.to
                    && !placed.contains_key(key)
                    && let Some(module) = cache.known(key)
                {
                    placed.insert(key.clone(), graph.files.len());
                    let resolved = module
                        .resolved
                        .get_or_init(|| resolve(&module.units, cache))
                        .clone();
                    graph.place(Source::Module(module), resolved);
                }
            }
            next += 1;
        }
        graph.propagate(&placed);
        graph
    }

    fn place(&mut self, source: Source<'a>, resolved: Rc<Vec<Resolved>>) {
        let file = self.files.len();
        self.base.push(self.nodes.len());
        self.nodes
            .extend((0..source.units().units.len()).map(|unit| (file, unit)));
        self.files.push(source);
        self.resolved.push(resolved);
    }

    fn node(&self, file: usize, to: &Node, placed: &HashMap<ModuleKey, usize>) -> Option<usize> {
        match to {
            Node::Here(unit) => Some(self.base[file] + unit),
            Node::Module { key, function } => {
                let file = *placed.get(key)?;
                let unit = match function {
                    Some(name) => *self.files[file].units().functions.get(name)?.first()?,
                    None => TOP,
                };
                Some(self.base[file] + unit)
            }
        }
    }

    /// Breadth-first from the effects back over the calls, once per slot, so
    /// the first hop found is on a shortest path and cycles end.
    fn propagate(&mut self, placed: &HashMap<ModuleKey, usize>) {
        let mut callers: Vec<Vec<(usize, usize)>> = vec![Vec::new(); self.nodes.len()];
        for (node, &(file, unit)) in self.nodes.iter().enumerate() {
            for (i, edge) in self.resolved[file][unit].edges.iter().enumerate() {
                if let Some(to) = self.node(file, &edge.to, placed) {
                    callers[to].push((node, i));
                }
            }
        }
        self.reach = vec![[None; SLOTS]; self.nodes.len()];
        for slot in 0..SLOTS {
            let mut queue = VecDeque::new();
            for (node, &(file, unit)) in self.nodes.iter().enumerate() {
                let effects = &self.resolved[file][unit].effects;
                if let Some(i) = effects.iter().position(|effect| effect.slot == slot) {
                    self.reach[node][slot] = Some(Reach {
                        next: None,
                        end: (node, i),
                        steps: 1,
                    });
                    queue.push_back(node);
                }
            }
            while let Some(node) = queue.pop_front() {
                let Some(reach) = self.reach[node][slot] else {
                    continue;
                };
                for &(caller, edge) in &callers[node] {
                    if self.reach[caller][slot].is_none() {
                        self.reach[caller][slot] = Some(Reach {
                            next: Some((edge, node)),
                            steps: reach.steps + 1,
                            ..reach
                        });
                        queue.push_back(caller);
                    }
                }
            }
        }
    }

    /// The example path from `node`, and why it ends in an unknown.
    fn path(&self, node: usize, slot: usize) -> Option<(Vec<String>, &'static str)> {
        let home = self.nodes[node].0;
        let step = |file: usize, label: &str, line: usize| match &self.files[file].units().label {
            Some(name) if file != home => format!("{label} ({name}:{line})"),
            _ => format!("{label} ({line})"),
        };
        let whole = self.reach[node][slot]?;
        // Room for the `...` and the last step.
        let shown = if whole.steps > MAX_STEPS {
            MAX_STEPS - 2
        } else {
            whole.steps - 1
        };
        let mut steps = Vec::new();
        let mut at = node;
        while steps.len() < shown
            && let Some((i, to)) = self.reach[at][slot]?.next
        {
            let (file, unit) = self.nodes[at];
            let edge = &self.resolved[file][unit].edges[i];
            steps.push(step(file, &edge.label, edge.line));
            at = to;
        }
        if shown + 1 < whole.steps {
            steps.push("...".to_string());
        }
        let (last, i) = whole.end;
        let (file, unit) = self.nodes[last];
        let effect = &self.resolved[file][unit].effects[i];
        steps.push(step(file, &effect.label, effect.line));
        Some((steps, effect.why))
    }
}

/// The units that get a line. A lambda has none when one that does have a
/// line is seen calling it: its needs are in that one's. Lambdas that only
/// call each other all keep theirs.
fn reported(units: &[Unit], resolved: &[Resolved]) -> Vec<bool> {
    let calls = |id: usize| {
        resolved[id]
            .edges
            .iter()
            .filter_map(move |edge| match edge.to {
                Node::Here(to) if to != id => Some(to),
                _ => None,
            })
    };
    let mut has_caller = vec![false; units.len()];
    for to in (0..units.len()).flat_map(calls) {
        has_caller[to] = true;
    }
    let is_lambda = |id: usize| units[id].kind == NeedsKind::Lambda;
    let mut next: Vec<usize> = (0..units.len())
        .filter(|&id| !is_lambda(id) || !has_caller[id])
        .collect();
    let mut covered = vec![false; units.len()];
    while let Some(id) = next.pop() {
        for to in calls(id) {
            if !std::mem::replace(&mut covered[to], true) {
                next.push(to);
            }
        }
    }
    (0..units.len())
        .map(|id| !is_lambda(id) || !covered[id])
        .collect()
}

/// What the top level and every function and handler of a file can reach, in
/// line order.
pub(super) fn function_needs(
    stmts: &[Stmt],
    file: Option<&str>,
    cfg: &AnalyzerConfig,
) -> Vec<FunctionNeeds> {
    if stmts.is_empty() {
        return Vec::new();
    }
    let dir = file.and_then(|f| canonical_dir(Path::new(f)));
    let extensions = cfg.needs_cache.extensions(&cfg.extensions);
    let root = collect(stmts, file.map(str::to_string), dir, extensions);
    let graph = Graph::build(&root, &cfg.needs_cache);
    let reported = reported(&root.units, &graph.resolved[0]);
    let mut out = Vec::new();
    for (id, unit) in root.units.iter().enumerate() {
        if !reported[id] {
            continue;
        }
        let classes = CLASSES
            .iter()
            .enumerate()
            .filter_map(|(slot, class)| {
                let (path, _) = graph.path(id, slot)?;
                Some(ClassNeed {
                    class: class.as_str(),
                    path,
                })
            })
            .collect();
        let unknown = graph
            .path(id, UNKNOWN)
            .map(|(path, why)| UnknownNeed { why, path });
        out.push(FunctionNeeds {
            kind: unit.kind,
            name: unit.name.clone(),
            file: file.map(str::to_string),
            line: unit.line,
            classes,
            unknown,
        });
    }
    out.sort_by_key(|function| function.line);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A callable missing from the builtin table reads as pure here. The
    /// evaluator's own Bus names are the ones that are not.
    #[test]
    fn every_special_form_outside_the_table_is_accounted_for() {
        for name in INLINE_SPECIAL_FORMS {
            assert!(
                builtins::builtin_info_of(name).is_some()
                    || RESERVED_BUS.contains(name)
                    || *name == "quit",
                "'{name}' has no table entry: give it a class in needs.rs"
            );
        }
        for name in LEFT_OUT {
            assert!(builtins::builtin_info_of(name).is_some(), "{name}");
        }
    }

    /// A builtin that gains a conditional class needs its options slot here,
    /// or every call of it is unknown.
    #[test]
    fn every_conditional_class_has_an_options_slot() {
        for info in builtins::builtin_entries() {
            if !info.contract.cond_caps.is_empty() {
                assert!(option_slots(info.name).is_some(), "{}", info.name);
            }
        }
    }

    /// Lint's own reading of the options agrees with the run-time policy, but
    /// for the form fields of a multipart post: the policy asks for the class
    /// when one has the option's name, and the call never uses it.
    #[cfg(feature = "http")]
    #[test]
    fn options_are_read_where_the_policy_reads_them() {
        use crate::value::Value;

        let none = Extensions {
            id: 0,
            names: Rc::default(),
        };
        let collector = Collector::new(&[], None, None, none);
        for info in builtins::builtin_entries() {
            if info.name == "http_post_multipart" {
                continue;
            }
            for cond in info.contract.cond_caps {
                let (_, last) = option_slots(info.name).unwrap();
                for count in 1..=last + 1 {
                    for at in 0..count {
                        for keys in [vec![cond.option], vec![cond.option, "accept"]] {
                            let mut args = vec![Expr::NilLiteral; count];
                            let mut values = vec![Value::Nil; count];
                            let entry = |key: &&str| (key.to_string(), Expr::BoolLiteral(true));
                            args[at] = Expr::MapLiteral(keys.iter().map(entry).collect());
                            let entry = |key: &&str| (key.to_string(), Value::Bool(true));
                            values[at] = Value::map(keys.iter().map(entry).collect());
                            assert_eq!(
                                collector.option_engaged(info.name, &args, cond.option),
                                Some(builtins::conditional_cap_engaged(
                                    info.name,
                                    &values,
                                    cond.option
                                )),
                                "{} with {keys:?} in slot {at} of {count}",
                                info.name
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_class_is_named_as_the_policy_names_it() {
        assert_eq!(class_named("fs-read"), Some("fs-read"));
        assert_eq!(class_named("pure"), None);
        assert_eq!(class_named("unknown"), None);
        assert_eq!(
            class_list(),
            "fs-read, fs-write, network, process, env, db, jmap, bus"
        );
    }
}
