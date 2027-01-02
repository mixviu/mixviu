// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The mix shell. The `mix` engine (`engines/mix`) runs [`main`] with the shell
//! profile; the `mixd` engine runs it with the service profile.

// Crate-wide CLI output policy. Declared before the modules so every
// print!/println!/eprintln! in main, meta, the REPL, and shell surface
// resolves to these BrokenPipe-tolerant writers. Internal process-pipe I/O uses
// `Write` directly and remains under Rust's normal SIGPIPE-ignore policy.
macro_rules! print {
    ($($arg:tt)*) => {{
        crate::write_cli_output(crate::CliStream::Stdout, format_args!($($arg)*), false)
    }};
}

macro_rules! println {
    () => {{ crate::write_cli_output(crate::CliStream::Stdout, format_args!(""), true) }};
    ($($arg:tt)*) => {{
        crate::write_cli_output(crate::CliStream::Stdout, format_args!($($arg)*), true)
    }};
}

macro_rules! eprintln {
    () => {{ crate::write_cli_output(crate::CliStream::Stderr, format_args!(""), true) }};
    ($($arg:tt)*) => {{
        crate::write_cli_output(crate::CliStream::Stderr, format_args!($($arg)*), true)
    }};
}

mod bus;
mod completion;
mod edit;
pub mod editor;
mod exec;
mod job_control;
mod jobs;
mod lint;
mod meta;
mod native_session;
mod node_config;
#[cfg(target_os = "linux")]
mod parent_death;
mod paths;
#[cfg(all(feature = "serve", feature = "service-builtins"))]
mod remote_service;
mod repl;
mod repl_editor;
mod result_fd;
mod script_meta;
pub mod script_worker;
#[cfg(feature = "serve")]
mod serve_runtime;
#[cfg(all(
    test,
    feature = "serve",
    feature = "service-builtins",
    target_os = "linux"
))]
mod serve_workers_test;
#[cfg(feature = "serve")]
pub use serve_runtime::MixServeRuntime;
mod session_execute;
mod session_state;
mod session_status;
mod session_task;
mod shell;
mod shell_handler;
mod stats_coverage;
mod stats_io;

use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::process;

use mix::evaluator::Evaluator;
use mix::manual;
use mix::stats::{ExecutionMode, StatsContext, UsageStats};
use mix::value::Value;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// This component's version, for `mixd --personalities`.
pub const COMPONENT_VERSION: &str = VERSION;

/// Which engine features this build of the shell carries. The `mix` engine
/// asserts both are false at compile time: one Cargo invocation unifies
/// features, so a workspace-wide build would otherwise hand `mix` the
/// service profile silently (engine-split review, DeepSeek finding 1).
pub const HAS_SERVICE_BUILTINS: bool = cfg!(feature = "service-builtins");
pub const HAS_SERVE: bool = cfg!(feature = "serve");

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!("test-hooks requires debug assertions and must never ship in release builds");

mod test_hooks;

#[derive(Clone, Copy)]
enum CliStream {
    Stdout,
    Stderr,
}

/// Write one CLI/meta fragment, treating a closed downstream pipe as normal.
/// Other output failures remain loud because they indicate a real local I/O
/// fault. Ignoring only BrokenPipe is portable and, unlike changing SIGPIPE
/// process-wide, cannot kill Mix's internal child-stdin writer threads.
fn write_cli_output(stream: CliStream, args: std::fmt::Arguments<'_>, newline: bool) {
    fn write_to(mut writer: impl Write, args: std::fmt::Arguments<'_>, newline: bool) {
        let result = writer.write_fmt(args).and_then(|()| {
            if newline {
                writer.write_all(b"\n")
            } else {
                Ok(())
            }
        });
        if let Err(error) = result
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            panic!("failed printing CLI output: {error}");
        }
    }

    match stream {
        CliStream::Stdout => write_to(io::stdout().lock(), args, newline),
        CliStream::Stderr => write_to(io::stderr().lock(), args, newline),
    }
}

/// Recursion-depth cap for scripts run by the `mix` binary.
///
/// The library default ([`mix::DEFAULT_RECURSION_LIMIT`] = 16)
/// is sized conservatively for the smallest realistic embedder stack
/// (~2 MB — tokio worker / `spawn_blocking` / test threads, e.g.
/// maild's per-message filter). The binary runs scripts on the ~8 MB
/// main thread, where the async call path overflows around depth ~210,
/// so it raises the cap to 128 — ordinary deep recursion works while a
/// runaway still returns a clean error instead of a native stack
/// overflow.
const SCRIPT_RECURSION_LIMIT: usize = 128;

/// `--no-traceback` (0.29.0): restore the legacy single-line rendering
/// for uncaught errors. Default is the multi-line traceback
/// (`MixError::render_traceback`) when the error crossed a function or
/// builtin boundary; errors with no frames render single-line either
/// way, so shallow scripts are unaffected.
static NO_TRACEBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The source the current top-level run is executing, `(path, source)` —
/// `path` is the script filename (matching the frames' `file`) or `None` for
/// `-c`/stdin. Set once before execution by [`run_source`]/[`run_command_line`]
/// so [`print_uncaught`] can show the offending source line under an error.
/// Held as the exact bytes handed to the evaluator, so the printed line is
/// always what actually ran — no disk re-read, no staleness, no lie.
static ENTRY_SOURCE: std::sync::Mutex<Option<(Option<String>, String)>> =
    std::sync::Mutex::new(None);

/// Remember the top-level source for error-line rendering.
fn set_entry_source(path: Option<String>, source: &str) {
    if let Ok(mut guard) = ENTRY_SOURCE.lock() {
        *guard = Some((path, source.to_string()));
    }
}

/// The offending source line to print under an uncaught error, `(line_no,
/// text)` — but only when the failure site belongs to the top-level source
/// this process actually executed (a `-c` body, or the main script file).
/// An error raised inside an imported module (a different `file`) yields
/// `None` rather than a possibly-stale disk read: better silent than lying.
fn offending_source_line(e: &mix::error::MixError) -> Option<(usize, String)> {
    let (site_file, line) = e.error_site()?;
    let guard = ENTRY_SOURCE.lock().ok()?;
    let (entry_path, source) = guard.as_ref()?;
    if &site_file != entry_path {
        return None;
    }
    let text = source.lines().nth(line.checked_sub(1)?)?;
    if text.trim().is_empty() {
        return None;
    }
    // Cap a pathological one-liner so the footer stays one terminal line.
    let shown = if text.chars().count() > 200 {
        let head: String = text.chars().take(197).collect();
        format!("{head}...")
    } else {
        text.to_string()
    };
    Some((line, shown))
}

/// Print an uncaught top-level error: traceback by default, legacy
/// single line under `--no-traceback`. Both forms gain a caret-style
/// source-line footer when the failure site is in the top-level source.
fn print_uncaught(e: &mix::error::MixError) {
    if NO_TRACEBACK.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("{e}");
    } else {
        eprintln!("{}", e.render_traceback());
    }
    // Statements carry line precision only (no column), so there is no caret
    // to point — show the offending line under a line-number gutter, rustc's
    // form minus the `^^^` row that a column span would fill.
    if let Some((line, text)) = offending_source_line(e) {
        eprintln!("  {line} | {text}");
    }
}

/// `--strict-arity` (0.29.0, decision D5): run the script/command/serve
/// evaluator in [`mix::ArityMode::Strict`] — user-function calls
/// outside min..=max and builtin calls outside their contract arity
/// raise catchable ARITY_MISMATCH errors instead of the compatible
/// missing->nil / extra-ignored binding.
///
/// A1 step 3 (0.103.0): strict is now the DEFAULT for script/`-c`/serve
/// modes — the compatible binding is opt-in via `--compat-arity`. The
/// REPL never read this flag and still does not: interactive tolerance
/// stays the compatible binding unless `~/.mixrc` sets `$strict_arity`.
static STRICT_ARITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Flags that mean something to `mix` itself. A1 step 1 (TODO-mix):
/// `mix -c '…' --strict-arity` passes the flag to the SCRIPT as an
/// argument — it is not read as a flag — so an operator flipping a knob
/// after the source gets nothing. Warn when a trailing script argument
/// exactly matches one of these, instead of leaving the knob silently
/// unset.
const KNOWN_MIX_FLAGS: &[&str] = &[
    "--strict-arity",
    "--compat-arity",
    "--no-lint",
    "--agent",
    "--no-prelude",
    "--no-traceback",
    "--result-fd",
    "--serve",
    "--gui",
    "--help",
    "-h",
    "--version",
    "-V",
];

fn trailing_flag_args(
    script_args: &[String],
    version_flag_script: bool,
) -> impl Iterator<Item = &str> {
    script_args.iter().map(String::as_str).filter(move |a| {
        KNOWN_MIX_FLAGS.contains(a) && !(version_flag_script && matches!(*a, "--version" | "-V"))
    })
}

/// The warning for each mix flag in `script_args`. `--help` and `-h` draw none
/// when the script handles them, and another text when it seems not to.
fn trailing_flag_warnings(script_args: &[String], source: &str) -> Vec<String> {
    let opted_out = mix::parse_script_header(source).version_flag_script;
    trailing_flag_args(script_args, opted_out)
        .filter_map(|a| {
            if !matches!(a, "--help" | "-h") {
                return Some(format!(
                    "'{a}' after the source is a script argument, not a flag — \
                     mix flags go BEFORE the script/-c source"
                ));
            }
            (!mix::script_answers_help(source, a)).then(|| {
                format!(
                    "'{a}' goes to the script, which does not seem to handle it \
                     and runs as normal; for mix's help, run `mix --help`"
                )
            })
        })
        .collect()
}

fn warn_trailing_flag_args(script_args: &[String], source: &str) {
    for warning in trailing_flag_warnings(script_args, source) {
        eprintln!("mix: warning: {warning}");
    }
}

/// D1 (0.103.4): the `-c`/stdin pre-execution lint gate. A hard-safe
/// diagnostic (arity, dead mutation, push-assign-back, literal-type) is
/// statically provable — the script would raise or corrupt a target
/// anyway — so the gate refuses with exit 2 BEFORE any line runs. The
/// soft diagnostics print to stderr only under `--agent`/`MIX_LINT=warn`.
/// `--no-lint` skips the whole gate. Returns the exit code when refused.
fn exec_lint_gate(source: &str, no_lint: bool, agent_mode: bool) -> Option<i32> {
    if no_lint {
        return None;
    }
    let (hard, soft) = lint::lint_source_for_execution(source);
    for d in &soft {
        if agent_mode {
            eprintln!("{}: {}: {}", d.code, d.severity.wire_name(), d.message);
        }
    }
    if hard.is_empty() {
        return None;
    }
    for d in &hard {
        eprintln!("{}: {}: {}", d.code, d.severity.wire_name(), d.message);
        if let Some(hint) = &d.hint {
            eprintln!("  hint: {hint}");
        }
    }
    eprintln!("mix: refusing to run — fix the above or pass --no-lint to override");
    Some(2)
}

/// Engine handoff (engine-split decision): a shell-profile `mix` given a
/// script that declares `-- host: mixd` re-executes as `mixd` with the same
/// argv, so the script runs under the service profile. `mixd` is looked for
/// beside this binary, then on PATH. Returns the exit code when the script
/// must not run here; None to run it in this process. Only the header
/// decides: an undeclared script runs here, and a service builtin it calls
/// refuses at run time naming `mixd` (lint's MIX-D3025 asks for the header).
fn engine_handoff(source: &str, filename: &str, args: &[String]) -> Option<i32> {
    if mix::builtins::engine_profile() == "service" {
        return None;
    }
    match mix::parse_host_header(source) {
        mix::HostHeader::Declared { host, .. } if host == "mixd" => {}
        _ => return None,
    }
    if let Some(code) = refuse_repeat_handoff(filename) {
        return Some(code);
    }
    let Some(mixd) = find_mixd() else {
        eprintln!(
            "mix: {filename} declares `-- host: mixd`, and this mix is the shell profile; \
             the mixd engine is not installed (looked beside this binary and on PATH)"
        );
        return Some(127);
    };
    Some(exec_mixd(&mixd, &args[1..], filename))
}

/// Set on a mix -> mixd handoff; the service engine clears it at startup.
/// A shell-profile binary that still sees it was handed off to by mistake (a
/// shell build installed as `mixd`) and refuses instead of re-executing.
pub const ENGINE_HANDOFF_ENV: &str = "MIX_ENGINE_HANDOFF";

/// The `mixd` engine: beside this binary first, then on PATH. Never this
/// binary itself.
fn find_mixd() -> Option<std::path::PathBuf> {
    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::canonicalize(exe).ok());
    let not_self = |p: &std::path::PathBuf| {
        p.is_file() && std::fs::canonicalize(p).ok().as_ref() != own.as_ref()
    };
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("mixd")))
        .filter(&not_self);
    beside.or_else(|| {
        env::var_os("PATH").and_then(|paths| {
            env::split_paths(&paths)
                .map(|dir| dir.join("mixd"))
                .find(&not_self)
        })
    })
}

/// A shell-profile binary reached through a handoff: the installed `mixd`
/// is not the service engine. Refuse rather than hand off again.
fn refuse_repeat_handoff(what: &str) -> Option<i32> {
    env::var_os(ENGINE_HANDOFF_ENV)?;
    eprintln!(
        "mix: {what}: handed off to a shell-profile binary ({}); the installed mixd is \
         not the service engine",
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );
    Some(126)
}

/// Replace this process with `mixd run ARGS`; returns only on refusal or
/// exec failure. The explicit `run` (mixd strips exactly one) keeps a script
/// named `run` or `serve` from being read as a mixd subcommand.
fn exec_mixd(mixd: &Path, args: &[String], what: &str) -> i32 {
    if let Some(code) = refuse_repeat_handoff(what) {
        return code;
    }
    #[cfg(target_os = "linux")]
    if let Err(err) = parent_death::handoff() {
        eprintln!("mix: {what}: {err}");
        return 126;
    }
    use std::os::unix::process::CommandExt;
    let err = process::Command::new(mixd)
        .arg0("mixd")
        .arg("run")
        .args(args)
        .env(ENGINE_HANDOFF_ENV, "1")
        .exec();
    eprintln!("mix: {what}: cannot hand off to {}: {err}", mixd.display());
    126
}

/// Shell profile: Bus citizens are served by the mixd engine (engine-split
/// decision). `mix --serve SCRIPT ...` stays as a shim that re-executes the
/// same argv under `mixd`, so existing units keep working.
#[cfg(not(feature = "serve"))]
fn run_serve(script_path: &str, _service_name: &str, _no_prelude: bool) -> i32 {
    if let Some(code) = refuse_repeat_handoff("--serve") {
        return code;
    }
    let Some(mixd) = find_mixd() else {
        eprintln!(
            "mix --serve {script_path}: serving is the mixd engine's job, and mixd is not \
             installed (looked beside this binary and on PATH)"
        );
        return 127;
    };
    let args = process_args();
    exec_mixd(&mixd, &args[1..], "--serve")
}

/// Apply the global CLI arity flag to a freshly built evaluator.
fn apply_arity_mode(eval: &mut Evaluator) {
    if STRICT_ARITY.load(std::sync::atomic::Ordering::Relaxed) {
        eval.set_arity_mode(mix::ArityMode::Strict);
    }
}

/// Limits applied to every script the binary runs (REPL, `-c`, file
/// runner, `--serve`). Only the recursion cap is raised above the lib
/// default; time/collection caps stay unset (the binary does not
/// sandbox its own operator).
pub(crate) fn script_limits() -> mix::EvalLimits {
    mix::EvalLimits {
        recursion_limit: SCRIPT_RECURSION_LIMIT,
        ..Default::default()
    }
}

/// Build the current-thread tokio runtime every binary mode runs on.
/// A failure here is a startup environment problem (fd exhaustion,
/// resource limits) — report it plainly on stderr and exit(1) rather
/// than panicking with a backtrace.
pub(crate) fn build_runtime() -> tokio::runtime::Runtime {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("mix: failed to create tokio runtime: {}", e);
            process::exit(1);
        }
    }
}

/// Wait for SIGTERM (systemd stop) or Ctrl-C, whichever fires first, and return
/// which one it was.
///
/// The number is load-bearing for `--result-fd`: a task supervisor ends its
/// child with SIGTERM, and the result frame has to say so rather than present a
/// killed evaluation as a successful nil.
///
/// Inlined here so mix has no dependency on the cos-side
/// `mix-lib-daemon` crate; behaviour-parity with that crate's
/// `shutdown_signal()`.
async fn shutdown_signal() -> i32 {
    #[cfg(all(unix, feature = "serve"))]
    if SERVE_SIGNALS.load(std::sync::atomic::Ordering::Relaxed) {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::quit()) {
            Ok(mut quit) => {
                return tokio::select! {
                    signal = term_or_interrupt() => signal,
                    _ = quit.recv() => {
                        tracing::info!(signal = libc::SIGQUIT, "shutdown signal received");
                        libc::SIGQUIT
                    }
                };
            }
            Err(error) => eprintln!("mix: failed to register SIGQUIT handler: {error}"),
        }
    }
    term_or_interrupt().await
}

async fn term_or_interrupt() -> i32 {
    #[cfg(unix)]
    let signal = {
        // Register both streams BEFORE reading the latches. A signal that
        // arrived earlier is in a latch; one that arrives later wakes a
        // stream. Reading the latch first would leave a window in which a
        // signal is in neither place.
        let sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
        let sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
        if let Some(latched) = latched_shutdown_signal() {
            latched
        } else {
            // Registration failure leaves the other signal as the available
            // graceful path; do not bypass the evaluator's final stats flush.
            match (sigint, sigterm) {
                (Ok(mut sigint), Ok(mut sigterm)) => tokio::select! {
                    _ = sigint.recv() => libc::SIGINT,
                    _ = sigterm.recv() => libc::SIGTERM,
                },
                (Ok(mut sigint), Err(e)) => {
                    eprintln!("mix: failed to register SIGTERM handler: {}", e);
                    let _ = sigint.recv().await;
                    libc::SIGINT
                }
                (Err(e), _) => {
                    eprintln!("mix: failed to register SIGINT handler: {}", e);
                    libc::SIGINT
                }
            }
        }
    };

    #[cfg(not(unix))]
    let signal = {
        let ctrl_c = tokio::signal::ctrl_c();
        match latched_shutdown_signal() {
            Some(latched) => latched,
            None => {
                ctrl_c.await.ok();
                libc::SIGINT
            }
        }
    };

    tracing::info!(signal, "shutdown signal received");
    signal
}

/// Longest a non-interactive mix may outlive a SIGTERM before the backstop
/// forces it out. Must exceed the slowest graceful path: `--serve` spends up
/// to `DEREGISTER_GRACE` (5 s) + `CLASSC_DRAIN_GRACE` (5 s) + the owned-spawn
/// `SWEEP_GRACE` (2 s), plus up to 5 s for native workers in the service
/// profile. `MIX_SIGTERM_BACKSTOP_SECS` overrides the per-mode default.
const SIGTERM_BACKSTOP_GRACE: std::time::Duration = std::time::Duration::from_secs(15);
#[cfg(all(unix, feature = "serve"))]
static SERVE_SIGNALS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(all(unix, feature = "serve"))]
static SIGQUIT_RECEIVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// The evaluator consumes its cooperative flag before returning an error.
// Keep the actual CLI signal separate from both that flag and error prose.
static SIGINT_RECEIVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SIGTERM_RECEIVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn received_sigint() -> bool {
    SIGINT_RECEIVED.load(std::sync::atomic::Ordering::Relaxed)
}

fn received_sigterm() -> bool {
    SIGTERM_RECEIVED.load(std::sync::atomic::Ordering::Relaxed)
}

/// A shutdown signal that arrived before anyone was listening for it. The
/// recorders in [`arm_sigterm_backstop`] latch both signals from arm time, so
/// a signal delivered during a startup await is not lost.
fn latched_shutdown_signal() -> Option<i32> {
    if received_sigint() {
        Some(libc::SIGINT)
    } else if received_sigterm() {
        Some(libc::SIGTERM)
    } else {
        #[cfg(all(unix, feature = "serve"))]
        if SIGQUIT_RECEIVED.load(std::sync::atomic::Ordering::Relaxed) {
            return Some(libc::SIGQUIT);
        }
        None
    }
}

/// Run a startup await (broker connect, prelude load) that happens before the
/// steady-state shutdown wait. A SIGINT or SIGTERM that lands first wins, so a
/// stalled startup still answers the signal instead of running to completion.
async fn until_shutdown<T>(startup: impl std::future::Future<Output = T>) -> Result<T, i32> {
    let outcome = tokio::select! {
        biased;
        signal = shutdown_signal() => Err(signal),
        value = startup => Ok(value),
    };
    // A CPU-only prelude can consume the cooperative flag and finish this
    // poll before the shutdown arm is polled again. The recorded signal
    // still wins over its startup result, including PRELUDE_FAILED.
    match latched_shutdown_signal() {
        Some(signal) => Err(signal),
        None => outcome,
    }
}

fn signal_exit_code(signal: i32, framed: bool) -> i32 {
    if !framed && signal == libc::SIGINT && std::io::stdin().is_terminal() {
        0
    } else {
        128 + signal
    }
}

/// Startup interruptions and execution outcomes share the result channel and
/// exit contract. Framed SIGINT always exits 130, including on terminal stdin.
fn finish_command_result(
    res: Result<Result<Value, mix::error::MixError>, i32>,
    result_fd: Option<crate::result_fd::ResultFd>,
) -> i32 {
    let framed = result_fd.is_some();
    if let Some(result_fd) = result_fd {
        let payload = match &res {
            Err(signal) => crate::result_fd::Payload::Error(format!(
                "interrupted by signal {signal} before the evaluation finished"
            )),
            Ok(Ok(value)) => crate::result_fd::Payload::Value(value.clone()),
            Ok(Err(error)) => crate::result_fd::Payload::Error(format!("{error}")),
        };
        if let Err(error) = result_fd.write(&payload) {
            // Loud, because a missing frame is reported by the supervisor as
            // `result_missing` and otherwise gives the operator no explanation.
            eprintln!("mix: --result-fd: could not write the result frame: {error}");
        }
    }
    match res {
        Err(signal) => signal_exit_code(signal, framed),
        Ok(Ok(_)) => 0,
        Ok(Err(mix::error::MixError::ExitRequest { code })) => code,
        Ok(Err(e)) => {
            print_uncaught(&e);
            1
        }
    }
}

/// Make SIGTERM final in non-interactive modes (script, `-c`, `--serve`).
///
/// tokio's SIGTERM handler replaces the default terminate disposition, and
/// on the current-thread runtime delivery is only a wake-up for the
/// `shutdown_signal()` arm of a `select!`. A builtin blocked in a synchronous
/// syscall — `append_file` opening a FIFO nobody reads — holds that one
/// thread, the arm is never polled, and the process ignores SIGTERM for ever
/// (`desk_scenes_gate.mix` sat a week under `timeout 10`, 2026-10-02).
///
/// This thread hears the same signal through signal_hook (it chains with
/// tokio's handler), gives the graceful path its grace, then sweeps owned
/// children and exits 128+SIGTERM. A graceful exit inside the grace never
/// reaches it. The REPL is not armed: an interactive shell ignores SIGTERM.
fn arm_sigterm_backstop(serve: bool) {
    static ARMED: std::sync::Once = std::sync::Once::new();
    ARMED.call_once(|| {
        // SAFETY: the handler only stores into a static atomic. Record arrival
        // before the evaluator's handler can consume its own interrupt flag.
        if let Err(error) = unsafe {
            signal_hook::low_level::register(libc::SIGINT, || {
                SIGINT_RECEIVED.store(true, std::sync::atomic::Ordering::Relaxed);
            })
        } {
            eprintln!("mix: failed to record SIGINT: {error}");
        }
        // Same latch for SIGTERM: the recorder replaces the default
        // disposition from arm time, so a SIGTERM during a startup await
        // must be remembered until `shutdown_signal()` can observe it.
        // SAFETY: the handler only stores into a static atomic.
        if let Err(error) = unsafe {
            signal_hook::low_level::register(libc::SIGTERM, || {
                SIGTERM_RECEIVED.store(true, std::sync::atomic::Ordering::Relaxed);
            })
        } {
            eprintln!("mix: failed to record SIGTERM: {error}");
        }
        let mut watched = vec![libc::SIGTERM];
        #[cfg(all(unix, feature = "serve"))]
        if serve {
            SERVE_SIGNALS.store(true, std::sync::atomic::Ordering::Relaxed);
            // SAFETY: the handler only stores into a static atomic.
            if let Err(error) = unsafe {
                signal_hook::low_level::register(libc::SIGQUIT, || {
                    SIGQUIT_RECEIVED.store(true, std::sync::atomic::Ordering::Relaxed);
                })
            } {
                eprintln!("mix: failed to record SIGQUIT: {error}");
            }
            watched.push(libc::SIGQUIT);
        }
        let grace = env::var("MIX_SIGTERM_BACKSTOP_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(std::time::Duration::from_secs)
            .unwrap_or(SIGTERM_BACKSTOP_GRACE + std::time::Duration::from_secs(if serve { 5 } else { 0 }));
        let mut signals = match signal_hook::iterator::Signals::new(watched.drain(..)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("mix: failed to arm SIGTERM backstop: {e}");
                return;
            }
        };
        let spawned = std::thread::Builder::new()
            .name("mix-sigterm-backstop".into())
            .spawn(move || {
                let Some(signal) = signals.forever().next() else {
                    return;
                };
                std::thread::sleep(grace);
                let name = if signal == libc::SIGTERM { "SIGTERM" } else { "SIGQUIT" };
                eprintln!(
                    "mix: {name} not honoured within {}s (evaluation blocked in a system call); forcing exit",
                    grace.as_secs()
                );
                owned_spawns_sweep();
                session_task::sweep();
                process::exit(128 + signal);
            });
        if let Err(e) = spawned {
            eprintln!("mix: failed to arm SIGTERM backstop: {e}");
        }
        arm_sigint_standing();
    });
}

/// How long a `catch`/`finally` may compute after a SIGINT before the
/// interrupt is raised again. Cleanup that only does a little work
/// finishes inside it; one that loops does not.
const SIGINT_CLEANUP_GRACE: std::time::Duration = std::time::Duration::from_secs(1);
/// Cadence of the standing interrupt once the grace has run out.
const SIGINT_REASSERT_EVERY: std::time::Duration = std::time::Duration::from_millis(20);

/// Keep a SIGINT standing in non-interactive modes (TODO-mix 2026-10-09).
///
/// The first SIGINT is cooperative: an evaluator checkpoint converts the
/// shared flag into a catchable `interrupted` error and CLEARS it, so a
/// `catch` can run its cleanup. The shutdown arm of the caller's `select!`
/// then ends the process, but only once the runtime is polled again — and
/// a catch that keeps computing never yields, so the process ignored the
/// signal for ever. This thread hears the same SIGINT, waits out the
/// cleanup grace, then re-raises the flag on a short cadence. Each raise
/// interrupts whatever Mix is still running (the catch body, a `finally`,
/// an enclosing catch) until the evaluation unwinds and the recorded
/// signal decides the exit (130, with an error frame under --result-fd).
fn arm_sigint_standing() {
    let mut signals = match signal_hook::iterator::Signals::new([libc::SIGINT]) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mix: failed to arm SIGINT persistence: {e}");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("mix-sigint-standing".into())
        .spawn(move || {
            if signals.forever().next().is_none() {
                return;
            }
            std::thread::sleep(SIGINT_CLEANUP_GRACE);
            // Past the grace, catch no longer resumes the work: the unwind
            // reaches the host whatever a `catch` does with the error.
            mix::interrupt::set_standing();
            loop {
                mix::interrupt::raise();
                std::thread::sleep(SIGINT_REASSERT_EVERY);
            }
        });
    if let Err(e) = spawned {
        eprintln!("mix: failed to arm SIGINT persistence: {e}");
    }
}

fn print_help() {
    // Single source of truth shared with the `mix help` subcommand / REPL:
    // a markdown-friendly discovery overview that signposts `mix builtins`
    // for the full function remit rather than duplicating it here.
    print!("{}", meta::help_overview_string(VERSION));
    println!(
        "  --gui [args...]  Launch a fresh Term frontend (MIX_TERM_EXE overrides); Bus window reuse deferred until authenticated per-user identity (P0-I)."
    );
}

/// Resolve installed Term only; injected installation and lookup inputs keep
/// tests independent of their executable. An explicit override fails closed.
fn resolve_term(
    override_bin: Option<std::ffi::OsString>,
    mix: Option<std::ffi::OsString>,
    installed_bin: impl FnOnce() -> std::path::PathBuf,
    mut lookup: impl FnMut(&Path) -> Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    if let Some(path) = override_bin {
        return lookup(Path::new(&path)).ok_or_else(|| {
            "mix --gui: MIX_TERM_EXE must name an executable frontend file".to_string()
        });
    }
    // The Term frontend is searched in the development, installed
    // and PATH tiers. An explicit MIX_TERM_EXE still overrides them.
    for name in TERM_FRONTENDS {
        if let Some(root) = &mix
            && let Some(path) = lookup(&Path::new(root).join("bin").join(name))
        {
            return Ok(path);
        }
    }
    let installed_bin = installed_bin();
    for name in TERM_FRONTENDS {
        if let Some(path) = lookup(&installed_bin.join(name)) {
            return Ok(path);
        }
    }
    TERM_FRONTENDS
        .into_iter()
        .find_map(|name| lookup(Path::new(name)))
        // Derived from TERM_FRONTENDS, never spelled out again. Two sibling
        // error strings in other crates drifted stale the moment this order
        // changed, which is what a hand-written copy of a list does.
        .ok_or_else(|| {
            format!(
                "mix --gui: no MixViu terminal frontend is installed (looked for {} in the resolved prefix bin directory and on PATH). Install the desktop package.",
                TERM_FRONTENDS.join(" then ")
            )
        })
}

/// Maintained frontend names, shared with PATH lookup. BTerm is archived.
const TERM_FRONTENDS: [&str; 1] = ["term"];

/// Is `path` an unqualified frontend name — one that must reach `which`
/// untouched so PATH is actually searched?
fn is_bare_frontend_name(path: &Path) -> bool {
    TERM_FRONTENDS.iter().any(|name| path == Path::new(name))
}

/// Reuse the public `which` builtin's regular-file + kernel X_OK check,
/// including ACLs. Absolute candidates bypass PATH inside that same builtin,
/// so an unqualified frontend name must be handed over UNCHANGED or it becomes
/// a `<cwd>`-relative path and PATH is never consulted.
fn term_lookup(path: &Path) -> Option<std::path::PathBuf> {
    let path = if is_bare_frontend_name(path) {
        path.to_path_buf()
    } else {
        std::path::absolute(path).ok()?
    };
    match mix::builtins::call_builtin("which", vec![Value::String(path.to_str()?.to_string())]) {
        Ok(Some(Value::String(ref found))) => std::path::absolute(found).ok(),
        _ => None,
    }
}

/// Refuse a resolved frontend that is not a launchable executable IMAGE — an
/// ELF binary or a `#!` script. This is what stops execvp's ENOEXEC→/bin/sh
/// fallback from running an arbitrary +x text file as a shell (empirically a
/// silent `exit 0`). Read errors are treated as "not launchable".
#[cfg(unix)]
fn require_executable_image(path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut head = [0u8; 4];
    let n = fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let is_elf = n >= 4 && head == *b"\x7fELF";
    let is_shebang = n >= 2 && head[..2] == *b"#!";
    if is_elf || is_shebang {
        Ok(())
    } else {
        Err(format!(
            "{} is not a launchable executable (expected an ELF binary or a #! script); \
             refusing to run it as a shell",
            path.display()
        ))
    }
}

fn run_gui() -> i32 {
    // P2.2c starts a fresh instance. Requesting a window from an existing
    // instance over Bus is deferred until authenticated per-user identity
    // (P0-I) exists; do not guess an instance or fake a Bus request here.
    let frontend = match resolve_term(
        env::var_os("MIX_TERM_EXE"),
        env::var_os("MIX_ROOT"),
        || ::paths::bin(""),
        term_lookup,
    ) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    // A resolved +x file that is neither an ELF image nor a `#!` script would
    // hit execvp's POSIX ENOEXEC fallback to /bin/sh: it would silently run the
    // file AS a shell script and exit 0 without ever launching a frontend
    // (spawn-and-wait has the same fallback). Refuse it so `--gui` can never
    // succeed by running a non-frontend as a shell.
    #[cfg(unix)]
    if let Err(error) = require_executable_image(&frontend) {
        eprintln!("mix --gui: {error}");
        return 1;
    }
    // Use Command's direct argv execution, as exec::command_for does for
    // external programs. Keep cwd, environment and stdio inherited. Forward
    // OS argv unchanged (any non-UTF-8 argv would already have aborted the
    // process at the initial env::args() collection — a pre-existing,
    // binary-wide limitation, not something --gui can widen).
    let forwarded = process_args_os()
        .into_iter()
        .skip_while(|arg| arg != "--gui")
        .skip(1);
    let mut command = process::Command::new(&frontend);
    command.args(forwarded);
    // "Open here": a terminal launched from a shell opens in that shell's
    // directory. Stamp the invoking cwd as TERM_CWD so the frontend's child
    // shell starts there, but never override an explicit TERM_CWD a caller
    // (a desktop launcher targeting a project) already set.
    if env::var_os("TERM_CWD").is_none()
        && let Ok(cwd) = env::current_dir()
    {
        command.env("TERM_CWD", cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        eprintln!(
            "mix --gui: exec {} failed: {error}; trying spawn-and-wait",
            frontend.display()
        );
    }
    match command.status() {
        Ok(status) => exec::exit_code(status),
        Err(error) => {
            eprintln!(
                "mix --gui: could not launch {}: {error}",
                frontend.display()
            );
            1
        }
    }
}

/// One-shot stats subcommand: load stats from disk, dispatch, exit.
/// Separate from the REPL meta-command path so scripts and cron jobs
/// can query stats without starting an interactive session. The REPL
/// path still works identically — both call `cmd_stats_dispatch`
/// against the same on-disk `current.json` under
/// `$XDG_STATE_HOME/mix/` (default `~/.local/state/mix/`).
fn run_stats_subcommand(sub_args: &[String]) -> i32 {
    let args_slice: Vec<&str> = sub_args.iter().map(String::as_str).collect();
    stats_io::cmd_stats_dispatch(&args_slice, None)
}

/// One-shot meta-command subcommand: build a minimal Evaluator, load
/// prelude so builtin inspection works, dispatch to `meta::dispatch`.
/// Counterpart to `run_stats_subcommand` for every other REPL meta
/// command (`help`, `builtins`, `keywords`, `man`, `mesh`, `ports`,
/// `build`, `test`, etc.).
///
/// The Evaluator is mostly empty — no user vars, no aliases, no
/// user-defined functions — because a one-shot CLI doesn't have
/// REPL session state. Commands that inspect session state (`vars`,
/// `aliases`, `functions`, `type`, `context`) will show empty
/// results, which is the correct behaviour: there IS no session.
/// `mix agent ...`: run agentd's CLI script with this same binary and
/// return its exit code.
fn run_agent_cli(args: &[String]) -> i32 {
    run_component_cli("agent", "agentd", "agent_cli.mix", args)
}

/// `mix peers ...`: run peersd's CLI script with this same binary and
/// return its exit code.
fn run_peers_cli(args: &[String]) -> i32 {
    run_component_cli("peers", "peersd", "peers_cli.mix", args)
}

/// `mix remote ...`: noded's command line, likewise.
fn run_remote_cli(args: &[String]) -> i32 {
    run_component_cli("remote", "noded", "remote_cli.mix", args)
}

/// The signer belongs to the containing shell engine, not this library.
/// Re-enter its leading-argument dispatch so REPL and CLI share one parser.
pub(crate) fn run_mesh_cli(args: &[String]) -> i32 {
    if mix::builtins::engine_profile() == "service" {
        eprintln!("mix mesh: the signer requires the mix shell engine; invoke mix mesh");
        return 2;
    }
    run_this_mix("mesh", args)
}

/// Run `mix NAME ARGS` with this same binary and return its exit code.
fn run_this_mix(name: &str, args: &[String]) -> i32 {
    let exe = match std::env::current_exe() {
        // An upgrade replaced the file this shell was started from: run the
        // one that is there now.
        Ok(exe) => exe
            .to_str()
            .and_then(|e| e.strip_suffix(" (deleted)"))
            .map_or_else(|| exe.clone(), std::path::PathBuf::from),
        Err(error) => {
            eprintln!("mix {name}: cannot find this mix binary: {error}");
            return 1;
        }
    };
    match std::process::Command::new(exe)
        .arg(name)
        .args(args)
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("mix {name}: {error}");
            1
        }
    }
}

/// Subcommands with their own exit code, so `meta::dispatch` cannot serve
/// them. The command line and the prompt each dispatch these themselves.
pub(crate) const RESERVED_COMMANDS: &[&str] = &[
    "stats", "lint", "edit", "agent", "peers", "remote", "mesh", "try", "install",
];

/// What the prompt runs for a reserved subcommand. `stats` is not here: it
/// needs the live collector. `mesh`, `try` and `install` belong to the command
/// line, so they run in a child.
pub(crate) fn reserved_cli(name: &str) -> Option<fn(&[String]) -> i32> {
    Some(match name {
        "lint" => |args| lint::run_lint(args, VERSION),
        // The editor in a child: whatever goes wrong there, the shell stays.
        "edit" => |args| {
            if edit::opens_editor(args) {
                run_this_mix("edit", args)
            } else {
                edit::run_edit(args)
            }
        },
        "agent" => run_agent_cli,
        "peers" => run_peers_cli,
        "remote" => run_remote_cli,
        "mesh" => run_mesh_cli,
        "try" => |args| run_this_mix("try", args),
        "install" => |args| run_this_mix("install", args),
        _ => return None,
    })
}

/// Run `<prefix>/lib/<component>/<script>` with this same binary, passing
/// `args` through, and return the script's own exit code.
fn run_component_cli(name: &str, component: &str, script: &str, args: &[String]) -> i32 {
    let script = ::paths::root(::paths::Root::Prefix)
        .join("lib")
        .join(component)
        .join(script);
    if !script.is_file() {
        eprintln!(
            "mix {name}: {} is not installed (it ships with {component})",
            script.display()
        );
        return 1;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("mix {name}: cannot find this mix binary: {error}");
            return 1;
        }
    };
    // A CLI may re-run itself (agent's `send --wait` runs under `--serve`):
    // with this same binary, not whatever mix is installed in the prefix.
    match std::process::Command::new(&exe)
        .arg(&script)
        .args(args)
        .env("MIX_AGENT_CLI_EXE", &exe)
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("mix {name}: {error}");
            1
        }
    }
}

fn run_meta_subcommand(sub_args: &[String]) -> i32 {
    if sub_args.first().map(String::as_str) == Some("mesh") {
        return run_mesh_cli(&sub_args[1..]);
    }
    if sub_args.first().map(String::as_str) == Some("layout") {
        return meta::run_layout(&sub_args[1..]);
    }
    let rt = build_runtime();
    // `mix status` reports uptime from START_TIME; the meta one-shot path
    // never went through the main-line init, so it printed "uptime: ?".
    meta::init_start_time();

    rt.block_on(async {
        let mut eval = Evaluator::new();
        eval.set_bus_handler(std::rc::Rc::new(bus::MixBusHandler::new()));
        mix::interrupt::init(eval.interrupt_flag());
        // `mix check` and `mix self check` parse and run nothing, so a prelude
        // neither prints in front of them nor decides their exit code.
        let command = sub_args.first().map(String::as_str);
        let parses_only = matches!(command, Some("check" | "self"));
        if !parses_only && let Err(e) = eval.load_prelude().await {
            eprintln!("{e}");
            return 1;
        }

        // `mix doctor` one-shot: return its health exit code (0/1) so it can
        // gate `mix doctor && …`. Handled here rather than in `dispatch`, which
        // is shared with the REPL where a process::exit would kill the session.
        if sub_args.first().map(String::as_str) == Some("doctor") {
            return meta::run_doctor(&eval, VERSION);
        }
        let args_slice: Vec<&str> = sub_args.iter().map(String::as_str).collect();
        let _exec_hint = meta::dispatch(&args_slice, &eval, VERSION);
        // B12: a lookup miss (man/builtins/type/explain/unknown) exits 1
        // so `mix type X && …` cannot lie about a name that resolves
        // nowhere.
        if meta::meta_missed() {
            return 1;
        }
        // `dispatch` returns Some(path) only for REPL-exec-chain
        // commands like `build` that restart the REPL into a new
        // binary. In one-shot mode there's no REPL to exec back
        // into, so we just exit after the command returns.
        0i32
    })
}

/// Names the one-shot CLI accepts as meta commands (before trying
/// the argument as a script filename). Matching one of these sends
/// the remaining args to `run_meta_subcommand`. Scripts with these
/// names in the CWD are shadowed — users who need to run a script
/// named e.g. `build` should invoke it as `./build` or `mix ./build`.
///
/// Kept as an explicit allowlist rather than "try meta first, fall
/// back to script" so dispatch is deterministic and future meta
/// commands are opt-in visible at this layer.
/// B6: how a script run ended — either it ran (with its own result), or
/// the process received a termination signal while racing the run. The
/// signal number is what becomes the exit code (128+sig), so it must be
/// carried distinctly instead of flattened into `Ok(())`.
enum ScriptOutcome {
    Ran(Result<(), mix::error::MixError>),
    Signal(i32),
}

const META_CLI_COMMANDS: &[&str] = &[
    "layout",
    "vars",
    "aliases",
    "functions",
    "all",
    "type",
    "config",
    "build",
    "clean",
    "update",
    "test",
    "self",
    "status",
    "doctor",
    // `version` matches the REPL meta-command spelling (`mix version`), so a
    // plumbed REPL line falling through to external execution — and any
    // script/CLI caller — gets the version line instead of "Error reading
    // 'version'". `--version`/`-V` are handled by flag parsing before this.
    "version",
    "check",
    "diff",
    "mesh",
    "ports",
    "ping",
    "tutorial",
    "examples",
    "man",
    "help",
    "keywords",
    "builtins",
    "what",
    "apropos",
    "syntax",
    "operators",
    "fix",
    "extend",
    "review",
    "explain",
    "evolve",
    "dogfood",
    "fuzz",
    "teach",
    "context",
    "snapshot",
    "ask",
    "chat",
    "deploy",
    "health",
    "logs",
    "claude-start",
    "claude-stop",
    "claude-status",
    "watch",
];

#[cfg(feature = "quickstart")]
mod quickstart;

fn run_source(
    source: &str,
    filename: Option<&str>,
    script_args: &[String],
    no_prelude: bool,
    provenance: Option<mix::ScriptProvenance>,
    globals: &[(&str, Value)],
) -> i32 {
    // `args()` reads this. It must be told, not left to guess from the
    // process argv — a flag before the script name shifts that by one.
    mix::set_script_argv(script_args.to_vec());
    // Remember the source (keyed by the same filename the frames carry) so an
    // uncaught error can show its offending line.
    set_entry_source(filename.map(str::to_string), source);
    arm_sigterm_backstop(false);
    let rt = build_runtime();

    // SPEC 18 Phase 2 WS3-C.7d — wrap the whole `block_on` body in a
    // `LocalSet`. The Class C dispatch path spawns each
    // async-handler chain on the ambient LocalSet via
    // `tokio::task::spawn_local`; without one in scope, the first
    // Class C dispatch would panic (`spawn_local called from outside
    // of a task::LocalSet`). Pure Class S scripts run unchanged inside
    // the LocalSet — `spawn_local` is only called when at least one
    // matching `on <cmd>` handler is `async`.
    let local = tokio::task::LocalSet::new();
    let (outcome, stats) = rt.block_on(local.run_until(async {
        let mut eval = Evaluator::new();
        eval.set_limits(script_limits());
        apply_arity_mode(&mut eval);
        // `script_version()` reads this: the entry script's provenance.
        eval.set_script_provenance(provenance.map(std::sync::Arc::new));
        eval.set_bus_handler(std::rc::Rc::new(bus::MixBusHandler::new()));
        // Make `source x` fall back to the REPL-style shell
        // classifier when `x` contains bareword shell lines (matches
        // .mixrc semantics). Pure-Mix files still hit the whole-file
        // parse path and never invoke the handler.
        eval.set_shell_handler(std::rc::Rc::new(shell_handler::ReplShellHandler::new()));
        mix::interrupt::init(eval.interrupt_flag());

        // Register AI extension functions
        repl::register_ai_extensions(&mut eval);

        // script_path() reads the entry's absolute path, resolved before the
        // prelude (a user prelude override may chdir()) and before any script
        // code runs.
        if let Some(name) = filename {
            eval.set_entry_script(name);
        }

        // Load prelude
        if !no_prelude {
            match until_shutdown(eval.load_prelude()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    eprintln!("{e}");
                    return (ScriptOutcome::Ran(Err(e)), eval.take_stats());
                }
                Err(sig) => return (ScriptOutcome::Signal(sig), eval.take_stats()),
            }
        }

        if stats_io::stats_enabled() {
            let context = if filename == Some("-") {
                StatsContext::new(ExecutionMode::Stdin, None)
            } else {
                StatsContext::new(ExecutionMode::Script, filename.map(Path::new))
            };
            eval.attach_stats(UsageStats::for_execution(context));
            if let Some(mut stats) = eval.stats_mut() {
                stats.increment_commands();
            }
        }

        // Set positional arguments
        if let Some(name) = filename {
            eval.set_global("0", Value::String(name.to_string()));
            // Record the script path so `include` can resolve relative to
            // the running file's directory (and so top-level diagnostics
            // attribute to the script, not "<unknown>").
            eval.set_file(name);
        }
        for (i, arg) in script_args.iter().enumerate() {
            eval.set_global(&(i + 1).to_string(), Value::String(arg.clone()));
        }
        for (name, value) in globals {
            eval.set_global(name, value.clone());
        }

        // Race script execution against Ctrl-C directly.
        // tokio::signal::ctrl_c() in the select ensures the IO driver
        // is polled even during pure timer sleeps, which a spawned task
        // approach cannot guarantee on current_thread.
        let outcome = tokio::select! {
            biased;
            sig = shutdown_signal() => ScriptOutcome::Signal(sig),
            res = async {
                eval.execute_script_source(source).await?;
                if eval.handler_count() > 0 {
                    eval.run_event_pump().await?;
                }
                Ok::<_, mix::error::MixError>(())
            } => ScriptOutcome::Ran(res),
        };
        // A caught cooperative interrupt can finish evaluation in this poll.
        // The recorded stop request still takes precedence over its result.
        let outcome = match latched_shutdown_signal() {
            Some(signal) => ScriptOutcome::Signal(signal),
            None => outcome,
        };
        (outcome, eval.take_stats())
    }));
    if let Some(stats) = stats {
        stats_io::flush_batch(stats);
    }
    match outcome {
        // B6/D8 (TODO-mix 2026-09-24): a script killed by a signal exits
        // 128+signal, so a cancelled job can never read as success. The
        // one historical carve-out: SIGINT on an interactive terminal
        // keeps the clean 0 (Ctrl-C at a TTY is the operator, not a
        // cancellation).
        ScriptOutcome::Signal(sig) => signal_exit_code(sig, false),
        ScriptOutcome::Ran(Ok(_)) => 0,
        ScriptOutcome::Ran(Err(mix::error::MixError::ExitRequest { code })) => code,
        ScriptOutcome::Ran(Err(e)) => {
            print_uncaught(&e);
            1
        }
    }
}

/// Run a `-c` (and `-i -c`) one-shot command line through the SAME
/// classifier the interactive REPL uses, so a mix-login-shell honours the
/// universal shell `-c` contract: `ssh host hostname` / `mix -c 'mix status'`
/// dispatch as commands, while `mix -c 'print(1 + 1)'` and every other Mix
/// statement still evaluate as Mix.
///
/// - `load_rc`: `-i` was given (≈ `bash -ci`) — source ~/.mixrc first so
///   aliases + the toolkit's PATH are in scope before classifying. Without
///   it, aliases stay empty (≈ `bash -c`).
/// - Classification (`shell::classify_input`) is shell-first: a first word on
///   PATH (or `mix`, a SHELL_BUILTIN) → external command; `print`/`if`/`$…`
///   and anything that parses as a real Mix statement → Mix.
/// - A dispatched command's exit status becomes mix's exit code.
/// - A leading `time` is a MODIFIER, resolved before both (see
///   `shell::strip_time_prefix`), so `ssh host 'time shwho'` times the command
///   instead of hunting PATH for a `time` binary that does not exist.
fn run_command_line(
    code: &str,
    load_rc: bool,
    script_args: &[String],
    no_prelude: bool,
    result_fd: Option<crate::result_fd::ResultFd>,
) -> i32 {
    mix::set_script_argv(script_args.to_vec());
    // `-c`/stdin has no file, so its frames carry `file: None`; store under
    // `None` to match, enabling the offending-line footer for `-c` too.
    set_entry_source(None, code);
    arm_sigterm_backstop(false);
    let rt = build_runtime();
    let local = tokio::task::LocalSet::new();
    let (exit_code, stats) = rt.block_on(local.run_until(async {
        let mut eval = Evaluator::new();
        eval.set_limits(script_limits());
        apply_arity_mode(&mut eval);
        eval.set_bus_handler(std::rc::Rc::new(bus::MixBusHandler::new()));
        // Same per-line shell fallback the REPL/.mixrc rely on.
        eval.set_shell_handler(std::rc::Rc::new(shell_handler::ReplShellHandler::new()));
        mix::interrupt::init(eval.interrupt_flag());
        repl::register_ai_extensions(&mut eval);
        if !no_prelude {
            match until_shutdown(eval.load_prelude()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    eprintln!("{e}");
                    return (1, eval.take_stats());
                }
                Err(sig) => return (finish_command_result(Err(sig), result_fd), eval.take_stats()),
            }
        }
        for (idx, arg) in script_args.iter().enumerate() {
            eval.set_global(&(idx + 1).to_string(), Value::String(arg.clone()));
        }
        if load_rc {
            match until_shutdown(repl::load_mixrc_async(&mut eval)).await {
                Ok(Some(code)) => return (code, eval.take_stats()),
                Ok(None) => {}
                Err(sig) => return (finish_command_result(Err(sig), result_fd), eval.take_stats()),
            }
        }
        if stats_io::stats_enabled() {
            eval.attach_stats(UsageStats::for_execution(StatsContext::new(
                ExecutionMode::C,
                None,
            )));
            if let Some(mut stats) = eval.stats_mut() {
                stats.increment_commands();
            }
        }

        let exit_code = async {

        // Genuinely-empty input (blank line / `#` or `--` comment) is a clean
        // no-op. Any OTHER input the classifier collapses to Empty is a parse
        // error it has already printed to stderr — that must NOT exit 0.
        //
        // EVERY line must be blank-or-comment, not just the first. The original
        // `trimmed.starts_with("--")` is correct for a REPL line, where the
        // input IS one line — but `-c` carries whole programs, and a program
        // whose FIRST line is a comment was silently discarded and reported
        // success:
        //
        //     mix -c '-- set up
        //     print("RAN")'      ->  no output, exit 0
        //
        // Silent discard with exit 0 is the worst available failure mode: a
        // script that never ran is indistinguishable from one that did nothing.
        // Comments are the normal way to open a generated script, so this hit
        // exactly the machine-authored case.
        let trimmed = code.trim();
        let all_comment_or_blank = trimmed.lines().all(|l| {
            let t = l.trim();
            t.is_empty() || t.starts_with('#') || t.starts_with("--")
        });
        if trimmed.is_empty() || all_comment_or_blank {
            return 0;
        }

        // `time <line>` — a modifier, not a command (bash's `time` is a keyword;
        // there is no `time` binary to exec). Resolved BEFORE alias expansion so
        // the wrapped head still expands (`time ll` → `time ls -l`), and before
        // classification so it wraps whatever the rest turns out to be: external
        // command, pipeline, chain, bareword function, or Mix code.
        let (timed, code) = match shell::strip_time_prefix(trimmed) {
            Some("") => {
                eprintln!("mix: time: usage: time <command | mix expression>");
                return 2;
            }
            Some(rest) => (true, rest),
            None => (false, code),
        };

        // Expand aliases up front (mirrors the REPL at repl.rs:185), then
        // classify + dispatch the EXPANDED line — so `-i -c '<alias>'` runs
        // the alias's expansion, not the bare alias name.
        let (line, alias_name) = {
            let aliases = eval.aliases();
            let alias_name = code
                .split_whitespace()
                .next()
                .filter(|name| aliases.contains_key(*name))
                .map(str::to_string);
            (shell::expand_alias(code, &aliases), alias_name)
        };
        if let Some(alias_name) = alias_name
            && let Some(mut stats) = eval.stats_mut()
        {
            stats.track_alias(&alias_name);
        }
        let kind = {
            let aliases = eval.aliases();
            let functions = eval.function_names();
            shell::classify_input_fns(&line, &aliases, &functions)
        };
        // Report elapsed on every exit path — the arms below return early (see
        // shell::TimeGuard). Armed only for the arms that RUN something, mirroring
        // the REPL: a line that never executed (`time # comment`, `time print(`)
        // has no duration to report, and an elapsed there would time nothing but
        // the error path.
        let executing = !matches!(
            kind,
            shell::InputKind::Empty
                | shell::InputKind::Incomplete
                | shell::InputKind::OpenQuote(_)
                | shell::InputKind::ParseError(_)
        );
        let mut timer = shell::TimeGuard::armed(timed && executing);
        match kind {
            // Only genuinely-empty input (a blank line, a `#`/`--` comment, or
            // an alias that expands to one) reaches here as Empty — a clean
            // no-op, exit 0. A definitive Mix lex/parse error is ParseError now,
            // not Empty, so it is no longer silently collapsed to a 0-or-1 guess.
            shell::InputKind::Empty => 0,
            shell::InputKind::ParseError(msg) => {
                eprintln!("{}", msg);
                1
            }
            shell::InputKind::OpenQuote(msg) => {
                eprintln!("mix: -c: {msg}");
                1
            }
            shell::InputKind::Incomplete => {
                eprintln!("mix: -c: incomplete input (unterminated block, string, or expression)");
                // The parser knows which block is open, and since which line.
                if let Err(error) = shell::probe_parse_mix_result(&line)
                    && shell::is_incomplete_error(&error)
                {
                    eprintln!("{error}");
                }
                1
            }
            shell::InputKind::MixCode(stmts) => {
                if stmts.is_empty() {
                    return 0;
                }
                // Race execution (+ the event pump, for any `on` handlers)
                // against Ctrl-C, exactly as run_source does, so a `-c` body
                // that registers handlers can still be interrupted.
                // The VALUE is kept, not discarded, when a result fd is
                // present. `-c` has never echoed it to stdout, so nothing is
                // being suppressed here — the property the task contract wants
                // (stdout is the program's text, the value travels the fd)
                // already held, and this preserves it rather than creating it.
                // Err(signal) is the shutdown arm. It has to stay distinguishable
                // all the way to the frame: a task's supervisor ends it with
                // SIGTERM, so folding that into `Ok(Value::Nil)` wrote a
                // SUCCESSFUL result for a killed evaluation — a cancelled task
                // and a task that genuinely returned nil became the same report.
                let res: Result<Result<Value, mix::error::MixError>, i32> = tokio::select! {
                    biased;
                    signal = shutdown_signal() => Err(signal),
                    r = async {
                        let value = eval.execute(&stmts).await?;
                        if eval.handler_count() > 0 {
                            eval.run_event_pump().await?;
                        }
                        Ok(value)
                    } => Ok(r),
                };
                // A catch can consume the cooperative flag and return Ok in
                // the same poll. Honour the recorded signal before framing.
                let res = match latched_shutdown_signal() {
                    Some(signal) => Err(signal),
                    None => res,
                };
                finish_command_result(res, result_fd)
            }
            shell::InputKind::FunctionCommand { name, args } => {
                // Bareword call of a defined function under `-c` (`mix -i -c
                // 'sc restart nginx'`) — dispatch as `sc("restart", "nginx")`.
                // Race against Ctrl-C like the MixCode arm; exit 0 on success,
                // 1 on a Mix runtime error (the function's own `$rc`/side effects
                // carry the real command status, exactly as a paren call would).
                let res: Result<Result<(), mix::error::MixError>, i32> = tokio::select! {
                    biased;
                    sig = shutdown_signal() => Err(sig),
                    r = async {
                        eval.call_function_by_name_with_args(&name, &args).await?;
                        if eval.handler_count() > 0 {
                            eval.run_event_pump().await?;
                        }
                        Ok(())
                    } => Ok(r),
                };
                let res = match latched_shutdown_signal() {
                    Some(signal) => Err(signal),
                    None => res,
                };
                match res {
                    Err(signal) => signal_exit_code(signal, false),
                    Ok(Ok(_)) => 0,
                    Ok(Err(mix::error::MixError::ExitRequest { code })) => code,
                    Ok(Err(e)) => {
                        print_uncaught(&e);
                        1
                    }
                }
            }
            shell::InputKind::ExternalCommand(command) => {
                // Split control ops (&&/||/;) on the LITERAL line STRUCTURALLY
                // (no resolver, no expansion) — so a variable's value can never
                // inject a control operator (no command injection), and a
                // `$(...)` is NOT run until its piece is selected for execution.
                let items = match exec::split_command_list(&command) {
                    Ok(i) => i,
                    Err(e) => {
                        eprintln!("{}", e);
                        return 1;
                    }
                };
                // B3/$?-refusal runs on EVERY path — the lone-command
                // interception below would otherwise skip it.
                if let Err(msg) = exec::refuse_bash_keywords_in(Some(&command), &items) {
                    eprintln!("mix: {msg}");
                    return 2;
                }
                // A LONE command is parsed+expanded once (running any `$(...)`
                // exactly once) so the in-process builtins below can intercept
                // it: `exit`/`cd`/`exec` and the REPL-launching bare `mix`. (REPL-only
                // builtins jobs/fg/bg/pushd/popd/history/unalias have no meaning
                // under `-c` and spawn-and-fail — acceptable.)
                if items.len() == 1 {
                    let pipeline = match exec::parse_pipeline(items[0].1, &eval) {
                        Ok(p) => p,
                        Err(e) => {
                            eprintln!("{}", e);
                            return 1;
                        }
                    };
                    if let Some(seg) = pipeline.segments.first()
                        && let Some(mut stats) = eval.stats_mut()
                    {
                        stats.track_command(&seg.program);
                    }
                    if let Some(code) = exec::builtin_exec(&pipeline, &eval, || {
                        if result_fd.is_some() {
                            return Err("exec would bypass --result-fd; run the target with run_argv instead");
                        }
                        Ok(())
                    }) {
                        return code;
                    }
                    if pipeline.segments.len() == 1 {
                        let seg = &pipeline.segments[0];
                        match seg.program.as_str() {
                            "exit" => {
                                return seg
                                    .args
                                    .first()
                                    .and_then(|s| s.parse::<i32>().ok())
                                    .unwrap_or(0);
                            }
                            // The canonical in-process cd (exec::builtin_cd) —
                            // `-c` gains `cd` (→HOME), `cd -`, and `~`-expansion,
                            // matching the REPL and sourced files.
                            "cd" => return exec::builtin_cd(&seg.args),
                            "mix" if seg.args.is_empty() => {
                                eprintln!(
                                    "mix: -c: bare 'mix' would start an interactive REPL — ignored"
                                );
                                return 0;
                            }
                            _ => {}
                        }
                    }
                    return match exec::execute_pipeline(&pipeline) {
                        Ok(exec::PipelineResult::Managed(_)) => unreachable!("noninteractive policy"),
                        Ok(exec::PipelineResult::Done(status)) => exec::exit_code(status),
                        // One-shot `-c`: the process exits immediately, so the
                        // `&` child is re-parented to init and reaped there —
                        // leaking it here is correct (no JobTable exists).
                        // Backgrounded: the child was SPAWNED and we return now, so
                        // the only thing a timer could report is spawn latency —
                        // which would read as the command's runtime. Cancel it.
                        Ok(exec::PipelineResult::Background(_)) => {
                            timer.disarm();
                            if timed {
                                eprintln!("mix: time: backgrounded (&) — not timed");
                            }
                            0
                        }
                        Err(e) => {
                            eprintln!("mix: {}", exec::launch_error(&pipeline, &e));
                            127
                        }
                    };
                }
                // Run a chain with &&/||/; short-circuit, expanding (and running
                // any `$(...)` in) each piece only when its connector selects it;
                // returns the last executed command's exit code (signal-killed ->
                // 128+sig; spawn error -> 127, control flow continues). No
                // JobTable in a one-shot `-c` — a `&` piece is reaped detached.
                let outcome = exec::execute_command_list_outcome(&items, &eval, None);
                if let Some(mut stats) = eval.stats_mut() {
                    for command in &outcome.commands {
                        stats.track_command(command);
                    }
                }
                // Background is read from what the chain actually RAN, not from a
                // scan of the pieces: a `&` in a branch the connectors skip
                // (`false && sleep 5 &`) spawns nothing, so that line still has a
                // real foreground duration and stays timeable.
                if outcome.backgrounded {
                    timer.disarm();
                    if timed {
                        eprintln!("mix: time: backgrounded (&) — not timed");
                    }
                }
                outcome.code
            }
        }
        }
        .await;
        (exit_code, eval.take_stats())
    }));
    if let Some(stats) = stats {
        stats_io::flush_batch(stats);
    }
    exit_code
}

/// Strip a leading `mix-` so a POSIX user name (`mix-<d>`) never
/// leaks into the Bus namespace as a service name. The Bus namespace
/// uses the bare `<d>` token (SPEC-10 / SPEC 18 §3.1); `mix-` is the
/// system-user prefix only.
fn strip_mix_prefix(s: &str) -> String {
    s.strip_prefix("mix-")
        .or_else(|| s.strip_prefix("mixos-"))
        .unwrap_or(s)
        .to_string()
}

/// Derive the Bus service name for `mix --serve`.
///
/// SPEC 18 §3.1 / SPEC-10: the Bus service name is the `<d>` token (the
/// POSIX user `mix-<d>` minus the `mix-` prefix). `--name` wins;
/// otherwise the default is the script's file stem — **never** the
/// `mix-*` POSIX form (a leading `mix-` is stripped from either
/// source so an install that names the script/flag after the system
/// user still yields the canonical Bus identity:
/// `/usr/local/lib/mix/statecache.mix` → `statecache`). An
/// empty derivation is rejected: an anonymous `--serve` is a launch
/// error (the caller exits non-zero), never a nameless citizen.
fn derive_serve_name(explicit: Option<&str>, script_path: &str) -> Result<String, String> {
    if let Some(n) = explicit {
        let n = strip_mix_prefix(n.trim());
        if !is_valid_bus_name(&n) {
            return Err(format!(
                "--name resolved to '{n}', which is not a valid Bus service name \
                 (must be non-empty and not start with '.')"
            ));
        }
        return Ok(n);
    }
    let stem = std::path::Path::new(script_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    let name = strip_mix_prefix(stem);
    if !is_valid_bus_name(&name) {
        return Err(format!(
            "cannot derive a Bus service name from '{script_path}'; \
             pass --name <svc> (anonymous --serve is not permitted)"
        ));
    }
    Ok(name)
}

/// A Bus service name is the bare SPEC-10 `<d>` token: non-empty and
/// not a leading-dot hidden-file artefact. A dotfile-only script path
/// (`/x/.mix`, `.foo`) has `file_stem()` == the whole `.`-led name, so
/// the empty check alone would let a non-Bus identity (`.foo`) register
/// — §3.1 requires the default be the Bus form or a launch error. The
/// `mix-` POSIX prefix is stripped by the caller before this check;
/// full token-charset validation is the broker's job, not the
/// launcher's (kept narrow to avoid WS3 scope creep).
fn is_valid_bus_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.')
}

/// SPEC 18 §3.5 (WS5) bounded grace for the deregister RPC: a wedged
/// or unreachable broker must not hang process exit. Exceeding it →
/// best-effort supervisor stop + non-zero exit (operator/systemd
/// signal). 5 s is generous for a single intra-mesh `noded.deregister`
/// round-trip; Phase-1 default, no config surface yet.
const DEREGISTER_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How `run_serve`'s pump/init future terminated, mapped to an exit
/// code after the supervisor is stopped.
enum ServeOutcome {
    /// SIGINT/SIGTERM observed directly or through the recorded signal.
    Interrupted,
    /// A signal during replacement evaluator startup retains 128+signal.
    StartupSignal(i32),
    /// The pump returned `Ok` — a genuine shutdown, not a transient
    /// drop. Covers BOTH the Ch02 `QUIT` universal (WS4 pump break)
    /// and the supervised-receiver `None` fatal terminal. Transport
    /// liveness is NOT implied here; it is determined by the
    /// post-select deregister outcome (a clean `QUIT` typically leaves
    /// the socket live; a `None` terminal typically means it is gone).
    PumpEnded,
    /// The init body or pump raised a non-interrupt `MixError`.
    Error,
    /// Script control flow requested an exact process status. Language-level
    /// `finally` blocks have already run; serve still performs its bounded
    /// deregister/drain path before returning this code to the caller.
    ExitRequested(i32),
}

/// Initialize serve-mode logging via the shared `logging` core
/// (the bus logging crate every mix daemon now uses): native
/// **journald** with correct PRIORITY + structured fields, and an
/// automatic **stderr fallback** when no journal socket is present
/// (dev / non-systemd). `RUST_LOG`-overridable. Replaces the old
/// bespoke stderr-only subscriber — journald is strictly better than
/// "stderr captured by systemd" (priority mapping + queryable fields).
///
/// The file sink stays off (serve preset `log_file = None`): a SPEC-10
/// system citizen (`mix-statecache`) has no usable `HOME`
/// (SPEC 18 §3.6 / WS3 consult MAJOR 3), and journald is the durable
/// channel. Per-service identity is still carried as a structured
/// `service = <bus-name>` field on every serve/supervisor log line,
/// never the process name `mix-shell`.
///
/// Returns the `LogHandle`, which the caller MUST hold for the serve
/// lifetime — it owns the subscriber guards and the live-reload handle;
/// dropping it flushes. (Mix has no `mix-lib-props-store`, so the
/// live SPEC-12 `<svc>.log` swap that webd/maild get is not wired here;
/// `RUST_LOG` + restart is the control surface until a Mix-native Bus
/// command drives the reload handle via props-core.)
#[cfg(feature = "serve")]
fn init_serve_tracing() -> logging::LogHandle {
    // EnvFilter directives match the runtime tracing *target* = each
    // crate's compiled name, NOT its Cargo package name. Getting this
    // wrong silently drops the SPEC 18 §9 observability markers (a
    // mismatched directive is not an error — it just never matches):
    //   * library crate `mix-shell` compiles as `mix_shell` → the §3.5
    //     shutdown markers in this file log under target `mix_shell`,
    //     whichever binary runs the shell;
    //   * `mix` has `[lib] name = "mix"` → the WS6
    //     §3.4 panic marker + pump lines log under `mix::…`;
    //   * `mix-lib-client` has `[lib] name = "::bus::native_client"` → the
    //     §3.3 `supervised_reconnect` replay marker;
    //   * `mix-lib-bus` has `[lib] name = "::bus"`.
    // Verified end-to-end against the WS8 acceptance harness — do not
    // "tidy" these back to package names. `RUST_LOG` overrides it.
    //
    // stderr sink: the `serve` defaults are journald-primary, and the
    // library's `Auto` stderr rule turns stderr OFF whenever the journald
    // socket is present (true on any systemd box) so a supervised citizen
    // doesn't double-log. That is right under systemd, but it means an
    // INTERACTIVE `mix --serve foo.mix` in a terminal shows NOTHING — a
    // handler fault answers the caller the fixed rc 15 HANDLER_FAULT reply
    // (the §3.4 wire-masking is deliberate; the real error is a
    // `tracing::error!`) and the developer never sees the real error. So
    // when stderr is a TTY (a foreground dev run, never a systemd unit),
    // force the stderr sink ON — the fault detail lands right in the
    // terminal. A systemd/redirected run (stderr not a TTY) keeps the
    // journald-primary default unchanged; `journalctl -t mix-shell` is the
    // channel there.
    use std::io::IsTerminal;
    let opts = logging::LogOpts {
        log_stderr: if std::io::stderr().is_terminal() {
            Some(logging::TriState::Always)
        } else {
            None
        },
        ..Default::default()
    };
    match logging::init(
        &opts,
        &logging::StatsOpts::default(),
        logging::LogDefaults::serve("mix-shell")
            .with_filter("mix=info,mix_shell=info,::bus::native_client=info,::bus=info"),
    ) {
        Ok(handle) => handle,
        Err(e) => {
            // Startup failure: a serve citizen without its logging channel
            // is misconfigured — fail fast under systemd with a plain
            // stderr message, not a panic backtrace.
            eprintln!("mix: --serve: logging init failed: {}", e);
            process::exit(1);
        }
    }
}

/// `mix --serve <script> [--name <svc>]`: run a Mix script as a
/// long-lived **supervised** Bus daemon citizen (SPEC 18 Phase 1 WS3).
///
/// Differs from [`run_source`] in three load-bearing ways:
///
/// 1. The transport is the WS1
///    [`SupervisedClient`](::bus::native_client::SupervisedClient), not a
///    one-shot anonymous `NodedClient`: a `noded` bounce is a
///    transient drop the citizen reconnects/re-registers/replays
///    through (§3.3), not a process death.
/// 2. The pump is **unconditional and non-terminating** — a resident
///    daemon, not a script with an optional `handler_count()>0` event
///    tail. It exits only on a fatal terminal (supervised receiver
///    `None`) or interrupt.
/// 3. An exhausted *initial* connect budget is a typed fatal → exit
///    non-zero (§3.1), so a misconfigured citizen fails fast under
///    systemd rather than spinning silently.
///
/// Returns a process exit code (the caller `process::exit`s it).
/// Mix installs no tracing subscriber, so a serve failure that only reached
/// `tracing` was invisible: exit 1 and no output anywhere. Every fatal or
/// reverted serve outcome also prints one stderr line (the unit journal when
/// run under systemd, the caller's terminal or log file otherwise).
#[cfg(feature = "serve")]
fn serve_stderr(service_name: &str, what: &str, error: &dyn std::fmt::Display) {
    eprintln!("mix --serve {service_name}: {what}: {error}");
}

#[cfg(feature = "serve")]
fn run_serve(script_path: &str, service_name: &str, no_prelude: bool) -> i32 {
    // Held for the entire serve lifetime: owns the journald/stderr
    // subscriber guards + the live-reload handle. Dropping it on
    // `run_serve` return flushes pending log writes.
    let _log = init_serve_tracing();
    arm_sigterm_backstop(true);

    // Anchor the script path to an absolute one BEFORE any script code runs:
    // a citizen's init body may `chdir`, and RELOAD re-reads this path — a
    // relative path would then resolve against the changed directory and
    // reload a different file (or none). Fall back to the given path if the
    // file does not exist yet (the read below reports it).
    // The record names the script by the path it was invoked with (a
    // symlink keeps its own name), exactly as the cold `--version` query does.
    let invoked_path = script_path.to_string();
    let script_path_abs = std::fs::canonicalize(script_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| script_path.to_string());
    let script_path = script_path_abs.as_str();

    let (source, initial_provenance) =
        match script_meta::read_script_text_as(script_path, &invoked_path) {
            Ok((s, p)) => (s, script_meta::shared(p)),
            Err(e) => {
                tracing::error!(
                    service = %service_name,
                    script = %script_path,
                    error = %e,
                    "serve: cannot read script"
                );
                serve_stderr(service_name, "cannot read script", &e);
                return 1;
            }
        };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(service = %service_name, error = %e, "serve: cannot build runtime");
            serve_stderr(service_name, "cannot build runtime", &e);
            return 1;
        }
    };

    // SPEC 18 Phase 2 WS3-C.7d — serve mode runs the event pump and
    // dispatches Class C chains via `tokio::task::spawn_local`. The
    // pump body therefore MUST execute inside a `LocalSet`; otherwise
    // the first async-handler arrival panics at the spawn site.
    let local = tokio::task::LocalSet::new();
    let exit_code = rt.block_on(local.run_until(async {
        let stmts = {
            let mut lexer = mix::lexer::Lexer::new(&source);
            let tokens = match lexer.tokenize() {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!(
                        service = %service_name,
                        error = %format!("{e}"),
                        "serve: lex error"
                    );
                    serve_stderr(service_name, "lex error", &e);
                    return 1;
                }
            };
            let mut parser = mix::parser::Parser::new(tokens, &source);
            match parser.parse_program() {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!(
                        service = %service_name,
                        error = %format!("{e}"),
                        "serve: parse error"
                    );
                    serve_stderr(service_name, "parse error", &e);
                    return 1;
                }
            }
        };

        let noded_url = node_config::resolve_noded_url();
        tracing::info!(
            service = %service_name,
            noded_url = %noded_url,
            "serve: connecting (supervised)"
        );
        // A mix --serve citizen (e.g. statecache) has no binary of its
        // own — its provenance IS the mix binary's build, so noded.list
        // reports which mix runs it (version-discovery contract). Built
        // once here; the supervisor re-sends it on every reconnect.
        let bi = buildinfo::build_info!();
        let provenance = ::bus::RegisterProvenance::from_parts(
            bi.pkg,
            bi.version,
            bi.git_sha,
            bi.git_dirty,
            bi.build_time,
            buildinfo::now_rfc3339(),
        );
        // The initial connect can stall for the whole registration budget.
        // A SIGINT/SIGTERM during it answers at once: nothing is registered
        // yet and there is no evaluator to drain, so exit 128+signal.
        let mut options = ::bus::native_client::SupervisedClient::connect_options(service_name, &noded_url)
            .with_provenance(provenance);
        if source.lines().any(|line| line.trim() == "-- bus-metadata: 2") {
            let (mut unix, _) = match node_config::NativeEnvironment::capture().resolve() {
                Ok(resolved) => resolved,
                Err(error) => {
                    serve_stderr(service_name, "cannot resolve verified broker", &error);
                    return 1;
                }
            };
            unix.require_native_session = true;
            options = options.verified_unix(unix);
        }
        let connect = options.connect();
        let supervised = match until_shutdown(connect).await {
            Err(signal) => {
                tracing::info!(
                    service = %service_name,
                    signal,
                    "serve: interrupted during initial broker connect; exiting"
                );
                return 128 + signal;
            }
            Ok(Ok(s)) => std::sync::Arc::new(s),
            Ok(Err(e)) => {
                // Typed fatal (SPEC 18 §3.1): the initial connect+register
                // budget is exhausted. Fail fast, exit non-zero — do NOT
                // spin against a broker that will never answer.
                tracing::error!(
                    service = %service_name,
                    error = %e,
                    "serve: initial broker connect failed; exiting non-zero (SPEC 18 §3.1)"
                );
                serve_stderr(service_name, "initial broker connect/register failed", &e);
                return 1;
            }
        };
        tracing::info!(service = %service_name, "serve: connected and registered");

        // Evaluator construction, shared by first boot and every hot-reload
        // (SPEC 18 RELOAD, `_plan/2026-09-13-mix-citizen-hot-reload.md`):
        // identical wiring, so a reloaded citizen is indistinguishable from
        // a freshly started one — same runtime-reserved Ch07 L0+ surface
        // (HELP/INFO/QUIT/RELOAD + <svc>.props.{get,list,describe},
        // consulted pre-dispatch so an author `on` handler naming a
        // reserved command cannot shadow it, DECIDED §7-Q4), same prelude,
        // limits, stats. The SupervisedClient is shared — the broker
        // connection and registration outlive any single evaluator.
        // The bus handler owns the single incoming-message receiver (taken
        // once from the supervised client), so it MUST be shared across
        // reloads — a fresh handler would find the receiver already taken
        // and its pump would exit immediately. Built once, cloned into every
        // evaluator.
        let bus_handler = std::rc::Rc::new(bus::MixServeHandler::new(supervised.clone()));
        // Process identity, shared across every generation so uptime/started_at
        // survive a reload and lifecycle.generation confirms a swap took.
        let identity = std::rc::Rc::new(serve_runtime::ReloadIdentity::new());
        // interrupt::init is once-only. Publish one canonical flag before
        // any prelude runs and share it across every evaluator generation.
        let interrupt_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        mix::interrupt::init(interrupt_flag.clone());
        let build_serve_eval = async |reload_candidate| {
            let mut eval = Evaluator::new();
            eval.set_interrupt_flag(interrupt_flag.clone());
            // Same entry identity as a script run: resolved before the prelude
            // or the init body can chdir().
            eval.set_entry_script(script_path);
            eval.set_limits(script_limits());
            apply_arity_mode(&mut eval);
            eval.set_bus_handler(bus_handler.clone());
            eval.set_serve_runtime(std::rc::Rc::new(
                serve_runtime::MixServeRuntime::with_script_path(
                    service_name,
                    script_path,
                    identity.clone(),
                ).with_bus(supervised.clone()),
            ));
            eval.set_reload_candidate(reload_candidate);
            #[cfg(feature = "service-builtins")]
            remote_service::install(service_name, &mut eval);
            #[cfg(all(test, feature = "service-builtins", target_os = "linux"))]
            serve_workers_test::register(&mut eval);
            repl::register_ai_extensions(&mut eval);
            if !no_prelude {
                // The serve-evaluator builder returns an Evaluator, not a
                // result: a failed prelude here prints loudly and the
                // citizen starts on the partially-loaded state (pre-B10
                // behaviour for this one path, kept visible rather than
                // silent).
                if let Err(e) = eval.load_prelude().await {
                    eprintln!("{e}");
                }
            }
            if stats_io::stats_enabled() {
                eval.attach_stats(UsageStats::for_execution(StatsContext::new(
                    ExecutionMode::Serve,
                    Some(Path::new(script_path)),
                )));
                if let Some(mut stats) = eval.stats_mut() {
                    stats.increment_commands();
                }
            }
            eval.set_global("0", Value::String(script_path.to_string()));
            // `include` resolves relative to the serve script's directory.
            eval.set_file(script_path);
            eval
        };

        // The prelude load is a startup await too; interrupt it the same way.
        // The registration is already live here. Exit without deregistering,
        // as a crash would, and leave the name to the broker's connection-close
        // teardown.
        let mut eval = match until_shutdown(build_serve_eval(false)).await {
            Ok(eval) => eval,
            Err(signal) => {
                tracing::info!(
                    service = %service_name,
                    signal,
                    "serve: interrupted during evaluator startup; exiting"
                );
                return 128 + signal;
            }
        };
        // Per evaluator, so each RELOAD generation answers
        // `script_version()` for its own file: an old-generation handler
        // still draining reads the old record, the replacement's init the
        // new one, and a reverted reload never touched the old one.
        eval.set_script_provenance(initial_provenance);

        // Serve mode ALWAYS enters the pump after the init body — it is
        // a resident daemon, not a script with an optional event tail.
        //
        // SPEC 18 §3.5 (WS5) — the THREE shutdown triggers converge on
        // ONE graceful path:
        //   * SIGTERM (the systemd stop signal), SIGQUIT and Ctrl-C, via
        //     the inlined `shutdown_signal()`;
        //   * the Ch02 `QUIT` universal, via the WS4 `"quit"` pump break
        //     (`run_event_pump` returns `Ok` → `PumpEnded`).
        // The select! below stops accepting inbound by completing the pump
        // future. The native worker drain then delivers terminal records
        // before deregistration. The post-select deregister (bounded by
        // `DEREGISTER_GRACE`) cleans the broker registry. Phase 2 WS3-C.7f
        // `Evaluator::drain_class_c_for_shutdown` joins/aborts
        // in-flight Class C tasks and synthesizes §3.4 shutdown
        // replies for any pending-request handles (when the socket is
        // still live — see `allow_synth_replies` derivation below).
        // Class S chains never spawn — they run inline on the pump
        // future and finish/cancel with it.
        // The pump runs inside a loop so a reserved `RELOAD` (a clean pump
        // end with the reload flag set) can hot-swap the evaluator without
        // ever leaving this function — the broker connection, registration,
        // and signal wiring all survive. Load-beside-swap: the OLD
        // evaluator stays alive until the new script's top-level has
        // executed successfully; any failure resumes the old one, state
        // intact. Every other pump end falls through to the shutdown path
        // exactly as before.
        // ONE shutdown future for the whole serve lifetime — pinned so it is
        // never re-registered (a per-iteration re-register would leave a
        // signal-delivery gap across a reload), and raced against BOTH the
        // pump AND the reload's init body so a hanging/sleeping new script
        // is still killable by SIGTERM/Ctrl-C (codex arm MAJOR-3).
        // A signal latched during startup is returned on the first poll, so
        // the loop never starts the init body after an interrupt.
        let shutdown = shutdown_signal();
        tokio::pin!(shutdown);
        // Grace for draining a generation's in-flight Class C work at a swap
        // point (not process shutdown; the connection lives on).
        let reload_drain = std::time::Duration::from_secs(2);
        // `stmts` is the FIRST generation's init body, executed once on entry;
        // a reload executes its own `new_stmts` inline in the reload branch,
        // so this is never re-executed after iteration one.
        let mut needs_exec = true;
        let outcome = loop {
            let do_exec = needs_exec;
            needs_exec = false;
            let iter_outcome = tokio::select! {
                biased;
                _ = &mut shutdown => {
                    tracing::info!(
                        service = %service_name,
                        "serve: shutdown signal received; graceful shutdown (SPEC 18 §3.5)"
                    );
                    ServeOutcome::Interrupted
                }
                res = async {
                    if do_exec {
                        eval.execute(&stmts).await?;
                    }
                    eval.run_event_pump().await?;
                    Ok::<_, mix::error::MixError>(())
                } => match res {
                    Ok(()) => ServeOutcome::PumpEnded,
                    Err(mix::error::MixError::ExitRequest { code }) => {
                        ServeOutcome::ExitRequested(code)
                    }
                    Err(e) => {
                        let msg = format!("{e}");
                        if received_sigint() {
                            ServeOutcome::Interrupted
                        } else {
                            tracing::error!(
                                service = %service_name,
                                error = %msg,
                                "serve: script error"
                            );
                            serve_stderr(service_name, "script error", &msg);
                            ServeOutcome::Error
                        }
                    }
                }
            };

            if !(matches!(iter_outcome, ServeOutcome::PumpEnded) && eval.take_reload_request()) {
                break iter_outcome;
            }

            // ── hot-reload (SPEC 18 RELOAD) ─────────────────────────────
            // The runtime already parse-validated and replied rc:0; a race
            // (file changed since) or a runtime failure in the new init
            // body reverts to the old evaluator — loudly, never silently.
            tracing::info!(service = %service_name, "serve: RELOAD accepted; building replacement evaluator");
            let (new_source, new_provenance) = match script_meta::read_script_text_as(script_path, &invoked_path) {
                Ok((s, p)) => (s, script_meta::shared(p)),
                Err(e) => {
                    tracing::error!(service = %service_name, error = %e,
                        "serve: reload REVERTED — script re-read failed; old script resumes");
                    serve_stderr(service_name, "reload reverted (script re-read failed; old script resumes)", &e);
                    continue;
                }
            };
            let new_stmts = match mix::lexer::Lexer::new(&new_source)
                .tokenize()
                .and_then(|t| mix::parser::Parser::new(t, &new_source).parse_program())
            {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!(service = %service_name, error = %format!("{e}"),
                        "serve: reload REVERTED — source no longer parses (changed since validation?); old script resumes");
                    serve_stderr(service_name, "reload reverted (source no longer parses; old script resumes)", &e);
                    continue;
                }
            };
            let mut new_eval = tokio::select! {
                biased;
                signal = &mut shutdown => break ServeOutcome::StartupSignal(signal),
                new_eval = build_serve_eval(true) => {
                    // As at first boot, cooperative interruption can finish
                    // the prelude before the shutdown arm is polled again.
                    if let Some(signal) = latched_shutdown_signal() {
                        break ServeOutcome::StartupSignal(signal);
                    }
                    new_eval
                }
            };
            // The replacement's own record; the old evaluator keeps its own.
            new_eval.set_script_provenance(new_provenance);
            // The builder marked the candidate before loading the prelude
            // so its init body can branch on
            // `is_reload_candidate()` (passive preparation: no starts, no
            // stopping old behaviour, no persisted writes). Cleared on
            // success before the swap; a failed candidate is discarded
            // with the flag set. The owner id scopes the legacy
            // `die_with_parent` registry for generation-specific sweeps:
            // the commit retires every OTHER owner's children (the old
            // generation's), a revert retires exactly this candidate's.
            let candidate_owner = new_eval.native_owner_id();

            // NOTE: the old generation's legacy die_with_parent children are
            // deliberately NOT swept here (pre-init). A failed candidate
            // reverts to the old evaluator with them intact; the committed
            // swap sweeps them below, right before the commit hook starts
            // the replacement's behaviour. Managed native children
            // (exit_event) stay in the old evaluator's registry until its
            // post-drain retirement either way — a failed candidate does
            // not terminate them.

            // Execute the new init body RACED against shutdown: a new script
            // whose top-level sleeps/hangs must still yield to SIGTERM. A
            // top-level `sleep()` can dispatch native events, so a candidate
            // can spawn Class C tasks during init. Cancel those tasks if the
            // candidate is discarded so they cannot outlive its evaluator.
            let exec_res = tokio::select! {
                biased;
                _ = &mut shutdown => {
                    let drained = new_eval.drain_class_c_for_shutdown(reload_drain, true).await;
                    new_eval.close_native_events();
                    tracing::info!(service = %service_name,
                        aborted = drained.aborted, synth_sent = drained.synth_sent,
                        "serve: SIGTERM/Ctrl-C during reload init; cancelled replacement, shutting down");
                    break ServeOutcome::Interrupted;
                }
                r = new_eval.execute(&new_stmts) => r,
            };
            match exec_res {
                Ok(_) => {
                    #[cfg(feature = "service-builtins")]
                    eval.drain_native_workers().await;
                    // Old evaluator's in-flight Class C work is drained with
                    // synth replies BEFORE it drops — the connection is live,
                    // so a stranded caller gets a terminal reply, not silence.
                    let drained = eval.drain_class_c_for_shutdown(reload_drain, true).await;
                    eval.close_native_events();
                    // Flush the retiring generation's usage stats before it
                    // drops — otherwise a reloaded citizen discards every
                    // bucket since the last reload (only the FINAL evaluator
                    // is flushed at exit).
                    if let Some(stats) = eval.take_stats() {
                        stats_io::flush_batch(stats);
                    }
                    eval = new_eval;
                    eval.set_reload_candidate(false);
                    // Bump the shared identity ONLY here, once the swap has
                    // committed — so a caller polling lifecycle.generation
                    // sees it advance exactly once per live swap, never on a
                    // refused or reverted reload.
                    identity.committed_reload();
                    // Retire the old generation's legacy die_with_parent
                    // children AFTER the swap committed and the old managed
                    // children were reaped — and BEFORE the commit hook can
                    // start the replacement's behaviour, so old and new
                    // behaviour never overlap. Scoped: the candidate's own
                    // init-time starts (owner == candidate_owner) survive.
                    let swept = match owned_spawns_sweep_except(candidate_owner).await {
                        Ok(swept) => swept,
                        Err(error) => {
                            tracing::error!(service = %service_name, %error,
                                "serve: child retirement failed; stopping before commit hook");
                            break ServeOutcome::Error;
                        }
                    };
                    if swept > 0 {
                        tracing::info!(service = %service_name, swept,
                            "serve: RELOAD ended the old generation's owned children");
                    }
                    // Queue the local, native-only commit event. The pump
                    // dispatches it on the next loop iteration, independent
                    // of the broker connection; exactly one per generation.
                    eval.queue_lifecycle_commit(identity.generation());
                    tracing::info!(
                        service = %service_name,
                        handler_count = eval.handler_count(),
                        aborted = drained.aborted,
                        synth_sent = drained.synth_sent,
                        "serve: hot-reload complete; new script live"
                    );
                }
                Err(e) => {
                    // Cancel any Class C tasks the failed init admitted, so
                    // the discarded evaluator leaves nothing replying behind
                    // the resumed old one.
                    let drained = new_eval.drain_class_c_for_shutdown(reload_drain, true).await;
                    new_eval.close_native_events();
                    // Sweep exactly what the failed candidate spawned: its
                    // legacy die_with_parent starts would otherwise leak.
                    // The old generation's registry entries are untouched —
                    // it resumes with its children intact.
                    let swept = match owned_spawns_sweep_by(candidate_owner).await {
                        Ok(swept) => swept,
                        Err(error) => {
                            tracing::error!(service = %service_name, %error,
                                "serve: candidate child retirement failed; stopping");
                            break ServeOutcome::Error;
                        }
                    };
                    tracing::error!(service = %service_name, error = %format!("{e}"),
                        aborted = drained.aborted, synth_sent = drained.synth_sent, swept,
                        "serve: reload REVERTED — new init body failed; old script resumes with state intact");
                    serve_stderr(service_name, "reload reverted (new init body failed; old script resumes)", &e);
                }
            }
        };

        #[cfg(feature = "service-builtins")]
        eval.drain_native_workers().await;

        // Long-poll HTTP is cancellable process work, not a reason to spend
        // the reply-drain grace waiting for a remote server. Leave the
        // evaluator interruption flag alone so handler cleanup/replies work.
        eval.cancel_http_for_shutdown();

        // Fence ordinary outbound work and reconnect publication, then remove
        // the registration while retaining the delivery-generation transport.
        // The bounded reply drain below completes before explicit socket close.
        // Cancellation of deregistration stops and closes the supervisor.
        let (deregistered, allow_synth_replies, drain_grace) = match tokio::time::timeout(
            DEREGISTER_GRACE,
            supervised.deregister_for_drain(),
        )
        .await
        {
            Ok(Ok(())) => {
                tracing::info!(service = %service_name, "serve: deregistered cleanly");
                (true, true, mix::evaluator::CLASSC_DRAIN_GRACE)
            }
            Ok(Err(::bus::native_client::SupervisedError::Disconnected)) => {
                // No live socket: the broker already dropped this name
                // on WS-close (fatal terminal, or a noded bounce mid
                // shutdown). The registry is already clean — nothing to
                // deregister, so this is a clean stop, not a failure.
                // Drain with ZERO grace: any pending Class C tasks
                // cannot reach the wire, so waiting helps no caller.
                tracing::info!(
                    service = %service_name,
                    "serve: connection already gone; broker dropped name on WS-close"
                );
                (true, false, std::time::Duration::ZERO)
            }
            Ok(Err(e)) => {
                // RPC-level error on a call that did reach a live
                // connection (per `SupervisedError::Transport` doc) or
                // another non-Disconnected failure variant. The broker
                // registry may retain the name (`deregistered=false` →
                // non-zero exit), but the WS may still be live enough
                // to deliver synth replies; attempt them and let
                // `synth_failed` count any misses (cheaper than blanket
                // suppression that would hide live-socket-in-error
                // cases). Keep full drain grace — handlers may have
                // local cleanup that doesn't depend on the
                // (already-failed) deregister.
                tracing::warn!(
                    service = %service_name,
                    error = %e,
                    "serve: deregister RPC failed; broker registry may retain the name"
                );
                (false, true, mix::evaluator::CLASSC_DRAIN_GRACE)
            }
            Err(_elapsed) => {
                tracing::warn!(
                    service = %service_name,
                    grace_s = DEREGISTER_GRACE.as_secs(),
                    "serve: deregister grace exceeded; best-effort supervisor stop"
                );
                // `deregister()` was dropped mid-flight by the timeout.
                // It sends the supervisor stop signal as its FIRST
                // action (before any await), so the supervisor is
                // already winding down regardless of where the cancel
                // landed; the supervisor observes that signal at its
                // explicit select checkpoints (idle wait, backoff
                // sleep, post-connect) and stops promptly — though an
                // in-progress `NodedClient::connect`/RPC inside the
                // reconnect loop runs to its own completion before the
                // next check. This `shutdown()` is the meaningful join
                // for the sub-case where the cancel landed *before* the
                // handle was taken (handle still in the Mutex); for the
                // other sub-cases it is an idempotent no-op. The hard
                // backstop that nothing (Tokio task or in-progress
                // connect/RPC) outlives process intent is the
                // unconditional `process::exit()` of run_serve's return;
                // a possibly-stale broker name is the §3.5
                // grace-exceeded case (non-zero exit below + broker
                // WS-close peer teardown), not a leak.
                //
                // Post-shutdown: any synth reply would land on a
                // `SupervisedError::ShuttingDown` arm; suppress and
                // use ZERO drain — supervisor is gone, no reason to
                // wait further.
                supervised.shutdown().await;
                (false, false, std::time::Duration::ZERO)
            }
        };

        // No new broker requests can target this name. Drain in-flight chains
        // with bounded joins and one total reply budget, then close transport.
        let drain_outcome = eval
            .drain_class_c_for_shutdown(drain_grace, allow_synth_replies)
            .await;
        supervised.close().await;
        eval.close_native_events();
        let drain_unclean = drain_outcome.aborted > 0 || drain_outcome.synth_failed > 0;
        if drain_unclean {
            tracing::warn!(
                service = %service_name,
                initial_tasks = drain_outcome.initial_tasks,
                initial_pending = drain_outcome.initial_pending,
                drained_clean = drain_outcome.drained_clean,
                aborted = drain_outcome.aborted,
                synth_sent = drain_outcome.synth_sent,
                synth_failed = drain_outcome.synth_failed,
                synth_skipped_no_socket = drain_outcome.synth_skipped_no_socket,
                allow_synth_replies,
                "serve: Class C drain completed with survivors or synth failures (SPEC 18 §3.5/C.7f)"
            );
        } else {
            tracing::info!(
                service = %service_name,
                initial_tasks = drain_outcome.initial_tasks,
                initial_pending = drain_outcome.initial_pending,
                drained_clean = drain_outcome.drained_clean,
                aborted = drain_outcome.aborted,
                synth_sent = drain_outcome.synth_sent,
                synth_failed = drain_outcome.synth_failed,
                synth_skipped_no_socket = drain_outcome.synth_skipped_no_socket,
                allow_synth_replies,
                "serve: Class C drain completed (SPEC 18 §3.5/C.7f)"
            );
        }

        let exit_code = match outcome {
            ServeOutcome::Error => 1,
            ServeOutcome::StartupSignal(signal) => 128 + signal,
            // The script's explicit status is exact even if best-effort serve
            // teardown logged a deregister/drain failure above.
            ServeOutcome::ExitRequested(code) => code,
            ServeOutcome::Interrupted | ServeOutcome::PumpEnded => {
                if deregistered {
                    tracing::info!(service = %service_name, "serve: exited cleanly");
                    0
                } else {
                    // §3.5: grace exceeded / deregister failed — exit
                    // non-zero so systemd records an unclean stop and an
                    // operator can investigate a possibly-stale name.
                    1
                }
            }
        };
        if let Some(stats) = eval.take_stats() {
            stats_io::flush_batch(stats);
        }
        exit_code
    }));
    drop(local);
    // ureq workers own Rust records only and cannot be aborted mid-syscall.
    // Their evaluator waits are cancelled above; joining the blocking pool
    // here would keep a cleanly stopped citizen alive until HTTP timeout.
    // run_serve returns directly to process exit, which closes their sockets.
    rt.shutdown_background();
    exit_code
}

fn check_syntax(source: &str, filename: &str) -> i32 {
    let mut lexer = mix::lexer::Lexer::new(source);
    match lexer.tokenize() {
        Ok(tokens) => {
            let mut parser = mix::parser::Parser::new(tokens, source);
            match parser.parse_program() {
                Ok(_) => {
                    println!("{}: OK", filename);
                    0
                }
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}

/// Stack size for the evaluation thread. The evaluator's async frames
/// are large in unoptimized builds (~64 KiB each in debug), so the
/// default ~8 MiB main-thread stack overflows at ~120 native recursion
/// frames — BELOW the 128 recursion-depth cap, turning runaway Mix
/// recursion into an uncatchable native stack overflow instead of the
/// clean "recursion depth exceeded" error. Running `real_main` on a
/// dedicated 64 MiB thread (the rustc approach) gives the cap ~10x
/// headroom in debug and even more in release. Children spawned with
/// PR_SET_PDEATHSIG key off this thread's lifetime, which now ends
/// microseconds before process exit — semantically unchanged.
const MAIN_STACK_SIZE: usize = 64 * 1024 * 1024;

/// The whole shell program, as the `mix` and `mixd` engines run it.
/// argv as this process should see it. An engine binary that carries the
/// shell (`mixd run FILE`, `mixd serve FILE`) rewrites its own argv once,
/// before `main`, through [`main_with_args`]; every reader below goes through
/// here rather than `std::env::args`.
static ARGS_OVERRIDE: std::sync::OnceLock<Vec<std::ffi::OsString>> = std::sync::OnceLock::new();

pub fn process_args_os() -> Vec<std::ffi::OsString> {
    ARGS_OVERRIDE
        .get()
        .cloned()
        .unwrap_or_else(|| env::args_os().collect())
}

/// `process_args_os` as UTF-8, panicking on non-UTF-8 like `env::args`.
pub fn process_args() -> Vec<String> {
    process_args_os()
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .unwrap_or_else(|arg| panic!("invalid unicode in argument: {arg:?}"))
        })
        .collect()
}

/// Run the shell with a rewritten argv (argv[0] included). Used by engines
/// that carry the shell under another name; `main` reads the real argv.
pub fn main_with_args(args: Vec<std::ffi::OsString>) -> process::ExitCode {
    let _ = ARGS_OVERRIDE.set(args);
    main()
}

/// Register the shell engine's existing stamp before settings or routing.
/// mixd also calls this before choosing a service personality.
pub fn register_build_snapshot() {
    let _ = buildinfo::build_info!();
}

pub fn main() -> process::ExitCode {
    #[cfg(target_os = "linux")]
    if let Err(err) = parent_death::capture() {
        eprintln!("mix: {err}");
        return process::ExitCode::from(126);
    }
    register_build_snapshot();
    // Reached through a mix -> mixd handoff, yet this is not the service
    // engine: the installed `mixd` is a shell-profile build. Refuse before
    // argv is interpreted (the handoff's leading `run` is not a filename).
    if mix::builtins::engine_profile() != "service" && env::var_os(ENGINE_HANDOFF_ENV).is_some() {
        eprintln!(
            "mix: handed off to a shell-profile binary ({}); the installed mixd is not the \
             service engine",
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
        return process::ExitCode::from(126);
    }
    // `--version` answers from a COLD process, before anything below runs:
    // no base-env capture, no session lane, no Bus dispatch, no evaluation
    // thread, no prelude, no rc. Mark's contract (2026-09-21) is that a
    // version query does nothing except report the version and the build
    // hash — including while another mix is already running, which is the
    // case that made the old placement wrong: the arm lived inside
    // `real_main`, so `mix --version` had already started a native session.
    {
        let args: Vec<String> = process_args();
        if let Some(text) = meta::version_request(&args, VERSION) {
            println!("{text}");
            return process::ExitCode::SUCCESS;
        }
        // `mix SCRIPT --version` (and `--serve SCRIPT`, `mix -`): the same
        // cold answer for a script. The script is read, never parsed or run.
        let reserved = |s: &str| {
            // `mesh` is dispatched by the containing mix engine before this
            // parser; it must never be interpreted as a script-version query.
            RESERVED_COMMANDS.contains(&s) || META_CLI_COMMANDS.contains(&s)
        };
        match script_meta::script_version_request(&args, &reserved) {
            script_meta::Answer::Print(line) => {
                println!("{line}");
                return process::ExitCode::SUCCESS;
            }
            script_meta::Answer::Fail(msg) => {
                eprintln!("{msg}");
                std::process::exit(1);
            }
            script_meta::Answer::NotQuery => {}
        }
    }
    // Before native_session::start(), because that begins Bus dispatch and a
    // shell.task.submit can arrive immediately. Every invocation mode serves
    // the task commands, so capturing this from the REPL alone would leave a
    // `mix -c` session handing tasks an environment with no PATH at all.
    session_task::capture_base_env();
    native_session::start();
    job_control::stage_entry();
    let handle = std::thread::Builder::new()
        .name("mix-eval".into())
        .stack_size(MAIN_STACK_SIZE)
        .spawn(eval_thread_main)
        .expect("spawn mix evaluation thread");
    let code = handle.join().unwrap_or(101);
    // A panicked evaluation thread never reached its sweep; PDEATHSIG has
    // already killed the direct children, this reaches their groups.
    owned_spawns_sweep();
    // Kill-on-drop: pdeathsig reaches each task LEADER when its supervisor
    // thread goes, but nothing would reach the leader's own children. This is
    // the only point every invocation mode passes through on the way out.
    session_task::sweep();
    std::process::exit(code);
}

/// End `spawn(argv, {die_with_parent: true})` children with this process.
/// Idempotent — the registry drains on the first call.
pub(crate) fn owned_spawns_sweep() {
    owned_spawns_sweep_count();
}

/// [`owned_spawns_sweep`], reporting how many groups it ended.
#[cfg(target_os = "linux")]
pub(crate) fn owned_spawns_sweep_count() -> usize {
    mix::builtins::owned_spawns::sweep()
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn owned_spawns_sweep_count() -> usize {
    0
}

/// Generation-scoped retire for the hot-reload commit: end every legacy
/// `die_with_parent` child except the replacement evaluator's own
/// init-time starts, reporting how many groups were signalled.
#[cfg(target_os = "linux")]
pub(crate) async fn owned_spawns_sweep_except(owner: u64) -> Result<usize, tokio::task::JoinError> {
    // Creation stays on the long-lived evaluation thread (PDEATHSIG's
    // owner). Retirement owns only Send-safe pids; keep its bounded
    // blocking grace off that thread while it remains alive awaiting us.
    tokio::task::spawn_blocking(move || mix::builtins::owned_spawns::sweep_owned_except(owner))
        .await
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn owned_spawns_sweep_except(
    _owner: u64,
) -> Result<usize, tokio::task::JoinError> {
    Ok(0)
}

/// Generation-scoped retire for a failed reload candidate: end exactly the
/// legacy `die_with_parent` children the discarded candidate spawned,
/// leaving the old generation's registrations running.
#[cfg(target_os = "linux")]
pub(crate) async fn owned_spawns_sweep_by(owner: u64) -> Result<usize, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || mix::builtins::owned_spawns::sweep_owned_by(owner)).await
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn owned_spawns_sweep_by(_owner: u64) -> Result<usize, tokio::task::JoinError> {
    Ok(0)
}

/// The evaluation thread's body: run, then end `spawn(argv, {die_with_parent:
/// true})` children — SIGTERM their groups, grace, SIGKILL — on THIS thread,
/// before it exits, because their PDEATHSIG is keyed to it and would otherwise
/// SIGKILL them first with no chance to clean up (TODO-mix P2).
fn eval_thread_main() -> i32 {
    // This thread lives until exit and sweeps before it ends, so it is the
    // one host allowed to create owned children.
    #[cfg(target_os = "linux")]
    let _ = mix::builtins::owned_spawns::enable();
    let code = real_main();
    owned_spawns_sweep();
    code
}

fn real_main() -> i32 {
    // Freeze the process-wide kill-switch decision before any prelude or rc
    // code can mutate the environment.
    let _ = stats_io::stats_enabled();
    let args: Vec<String> = process_args();

    // A1 step 1 (TODO-mix strict-arity sweep): `MIX_STRICT_ARITY=1` is the
    // env-level equivalent of `--strict-arity` — the knob scripts and
    // supervisors set ahead of the step-3 default flip. Read it BEFORE the
    // arg loop so a trailing flag warning can't race the mode decision.
    if matches!(
        env::var("MIX_STRICT_ARITY").as_deref(),
        Ok("1" | "true" | "yes" | "on")
    ) {
        STRICT_ARITY.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    // No arguments → REPL
    if args.len() < 2 {
        return repl::run_repl();
    }

    let mut i = 1;
    let mut no_prelude = false;
    let mut interactive_rc = false;
    let mut no_lint = false;
    // D1 (0.103.4): --agent or MIX_LINT=warn prints the gate's SOFT
    // diagnostics to stderr (the hard set refuses regardless).
    let mut agent_mode = matches!(
        env::var("MIX_LINT").as_deref(),
        Ok("warn" | "1" | "true" | "yes")
    );
    let mut result_fd: Option<crate::result_fd::ResultFd> = None;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                print_help();
                return 0;
            }
            // Normally unreachable: `main()` answers a version query before
            // this thread exists. Kept so the flag is still honoured if
            // `real_main` is ever reached another way, and delegating to the
            // same function so the two can never drift.
            "--version" | "-V" => {
                println!(
                    "{}",
                    meta::version_request(&args, VERSION)
                        .unwrap_or_else(|| meta::version_line_build(VERSION))
                );
                return 0;
            }
            "--builtins" => {
                meta::cmd_builtins(&[], VERSION);
                return 0;
            }
            "--check" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("mix: --check requires a filename");
                    return 1;
                }
                let filename = &args[i];
                let source = match fs::read_to_string(filename) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("Error reading '{}': {}", filename, e);
                        return 1;
                    }
                };
                return check_syntax(&source, filename);
            }
            // Every arm below that `continue`s (a flag that may precede a
            // script path) must also be in `script_meta::NEUTRAL_FLAGS`, or
            // `mix <flag> SCRIPT --version` runs the script instead of
            // answering for it.
            "-i" => {
                // Interactive-config one-shot, à la `bash -ci`: load ~/.mixrc
                // (aliases + toolkit PATH) before the `-c` command runs.
                interactive_rc = true;
                i += 1;
                continue;
            }
            "-c" | "-ci" | "-ic" => {
                // `-ci`/`-ic` are the combined `bash -ci` spelling.
                if args[i] != "-c" {
                    interactive_rc = true;
                }
                i += 1;
                if i >= args.len() {
                    eprintln!("mix: -c requires a code string");
                    return 1;
                }
                let code = &args[i];
                let script_args: Vec<String> = args[i + 1..].to_vec();
                warn_trailing_flag_args(&script_args, code);
                if let Some(exit) = exec_lint_gate(code, no_lint, agent_mode) {
                    return exit;
                }
                return run_command_line(code, interactive_rc, &script_args, no_prelude, result_fd);
            }
            "--result-fd" => {
                i += 1;
                let raw = args.get(i).and_then(|value| value.parse::<i32>().ok());
                let Some(raw) = raw else {
                    eprintln!("mix: --result-fd requires a descriptor number");
                    return 2;
                };
                // `-c` is the only mode that produces a value to frame. Without
                // one the flag would be accepted and then quietly ignored,
                // which is the same silent-no-result failure the validation
                // below exists to prevent — so refuse it here too.
                //
                // It must match how the loop below actually PARSES, not merely
                // whether the token appears: `-c` takes the next argument as
                // its source, so a trailing `-c` with nothing after it — or one
                // that a script path has already consumed as an argument — is
                // not a `-c` mode at all. Searching for the token alone
                // accepted `mix --result-fd 3 script.mix -c` and then ran the
                // script, silently framing nothing.
                let has_code_mode = args[i + 1..]
                    .iter()
                    .position(|arg| arg == "-c")
                    .is_some_and(|at| {
                        // Every token before it must be a flag; the first
                        // non-flag is a script path, and the mode is settled.
                        args[i + 1..][..at].iter().all(|arg| arg.starts_with('-'))
                            && args[i + 1..].len() > at + 1
                    });
                if !has_code_mode {
                    eprintln!("mix: --result-fd is only meaningful with -c <source>");
                    return 2;
                }
                // Refuse at startup, before any user code runs. A task promised
                // a structured result that silently produced none is the
                // failure with no symptom.
                match crate::result_fd::ResultFd::validate(raw) {
                    Ok(validated) => result_fd = Some(validated),
                    Err(error) => {
                        eprintln!("mix: {error}");
                        return 2;
                    }
                }
                i += 1;
                continue;
            }
            "--no-prelude" => {
                no_prelude = true;
                i += 1;
                continue;
            }
            "--no-traceback" => {
                NO_TRACEBACK.store(true, std::sync::atomic::Ordering::Relaxed);
                i += 1;
                continue;
            }
            "--strict-arity" => {
                STRICT_ARITY.store(true, std::sync::atomic::Ordering::Relaxed);
                i += 1;
                continue;
            }
            "--compat-arity" => {
                // A1 step 3 (0.103.0): the escape hatch — strict arity is
                // the default for script/-c/serve modes; this restores the
                // compatible missing->nil / extra-ignored binding.
                STRICT_ARITY.store(false, std::sync::atomic::Ordering::Relaxed);
                i += 1;
                continue;
            }
            "--no-lint" => {
                // D1 (0.103.4): the escape hatch for the -c/stdin
                // pre-execution lint gate.
                no_lint = true;
                i += 1;
                continue;
            }
            "--agent" => {
                // D1 (0.103.4): print the SOFT diagnostics (the ones the
                // gate does not refuse on) to stderr before running.
                agent_mode = true;
                i += 1;
                continue;
            }
            "--gui" => return run_gui(),
            "--serve" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("mix: --serve requires a script path");
                    eprintln!("Usage: mix --serve <script> [--name <svc>]");
                    return 1;
                }
                let script_path = args[i].clone();
                i += 1;
                // Trailing options after the script path: `--name <svc>`
                // and `--no-prelude`, in any order. Anything else is a
                // usage error (deterministic, no positional script
                // args in serve mode — a daemon has no argv).
                let mut explicit_name: Option<String> = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--name" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("mix: --name requires a value");
                                return 1;
                            }
                            explicit_name = Some(args[i].clone());
                            i += 1;
                        }
                        "--no-prelude" => {
                            no_prelude = true;
                            i += 1;
                        }
                        other => {
                            eprintln!("mix: unexpected argument after --serve script: '{}'", other);
                            eprintln!("Usage: mix --serve <script> [--name <svc>]");
                            return 1;
                        }
                    }
                }
                let name = match derive_serve_name(explicit_name.as_deref(), &script_path) {
                    Ok(n) => n,
                    Err(e) => {
                        eprintln!("mix: {}", e);
                        return 1;
                    }
                };
                return run_serve(&script_path, &name, no_prelude);
            }
            "-" => {
                // Read the program from stdin. This is the residue-free
                // remote-exec transport: `ssh host /usr/local/bin/mix -`
                // pipes the script over the stdin byte channel, so it is
                // never written to remote disk and never sits in an argv
                // position — no shell re-quoting, nothing to clean up.
                // Explicit only: bare `mix` with piped stdin still starts
                // the REPL (see main()'s args.len() < 2 guard), so an
                // accidental pipe can't silently execute a script.
                // A `-- version-flag: script` opt-out made the cold path
                // read stdin already; run those bytes.
                let bytes = match script_meta::take_preread_stdin() {
                    Some(bytes) => bytes,
                    None => {
                        let mut bytes = Vec::new();
                        if let Err(e) = io::stdin().read_to_end(&mut bytes) {
                            eprintln!("mix: error reading script from stdin: {}", e);
                            return 1;
                        }
                        bytes
                    }
                };
                let provenance = script_meta::provenance(None, &bytes, None);
                let Ok(source) = String::from_utf8(bytes) else {
                    eprintln!(
                        "mix: error reading script from stdin: stream did not contain valid UTF-8"
                    );
                    return 1;
                };
                let script_args: Vec<String> = args[i + 1..].to_vec();
                warn_trailing_flag_args(&script_args, &source);
                if let Some(exit) = exec_lint_gate(&source, no_lint, agent_mode) {
                    return exit;
                }
                return run_source(
                    &source,
                    Some("-"),
                    &script_args,
                    no_prelude,
                    Some(provenance),
                    &[],
                );
            }
            arg if arg.starts_with('-') => {
                eprintln!("mix: unknown option '{}'", arg);
                eprintln!("Try 'mix --help' for usage.");
                return 1;
            }
            "stats" => {
                // One-shot `mix stats [subcmd ...]`. Bypass the REPL,
                // load stats from disk, dispatch to the shared
                // `cmd_stats_dispatch` used by the REPL meta-command.
                // Any remaining args are forwarded as the subcommand.
                let sub_args: Vec<String> = args[i + 1..].to_vec();
                return run_stats_subcommand(&sub_args);
            }
            entry @ ("try" | "install") => {
                #[cfg(feature = "quickstart")]
                return quickstart::run(entry, &args[i + 1..], no_prelude);
                #[cfg(not(feature = "quickstart"))]
                {
                    eprintln!(
                        "mix {entry} is available in mixit; run mix share/quickstart/{entry}-mixviu.mix from the source tree."
                    );
                    return 1;
                }
            }
            "lint" => {
                // `mix lint` owns its exit code (0/1/2 — the CI
                // contract), so it CANNOT ride the meta path, which
                // exits 0 unconditionally. A CWD script named `lint`
                // is shadowed like the meta names — run it as ./lint.
                let sub_args: Vec<String> = args[i + 1..].to_vec();
                return lint::run_lint(&sub_args, VERSION);
            }
            "agent" => {
                // `mix agent` is agentd's command line, a Mix script
                // installed at <prefix>/lib/agentd/agent_cli.mix. It owns
                // its exit code (2 = waiting on a human, 124 = timed out),
                // so like lint and edit it cannot ride the meta path. A
                // CWD script named `agent` is shadowed; run it as ./agent.
                let sub_args: Vec<String> = args[i + 1..].to_vec();
                return run_agent_cli(&sub_args);
            }
            "peers" => {
                // `mix peers` is peersd's command line, a Mix script
                // installed at <prefix>/lib/peersd/peers_cli.mix; it owns
                // its exit code like `mix agent`. A CWD script named
                // `peers` is shadowed; run it as ./peers.
                let sub_args: Vec<String> = args[i + 1..].to_vec();
                return run_peers_cli(&sub_args);
            }
            "remote" => {
                return run_remote_cli(&args[i + 1..]);
            }
            "edit" => {
                // `mix edit` owns its exit code (0 edited / 1 absent /
                // 2 ambiguous / 3 usage), which is the whole point of
                // the subcommand — so like `lint` it cannot ride the
                // meta path, which exits 0 unconditionally. A CWD
                // script named `edit` is shadowed; run it as ./edit.
                let sub_args: Vec<String> = args[i + 1..].to_vec();
                return edit::run_edit(&sub_args);
            }
            name if META_CLI_COMMANDS.contains(&name) => {
                // One-shot meta command — `mix help`, `mix builtins`,
                // `mix keywords`, `mix mesh`, etc. Dispatches through
                // the shared `meta::dispatch` used by the REPL, but
                // with a minimal Evaluator (no user session state).
                let sub_args: Vec<String> = args[i..].to_vec();
                let code = run_meta_subcommand(&sub_args);
                return code;
            }
            _ => {
                // First non-flag argument is the script filename
                let filename = &args[i];
                let (source, provenance) = match script_meta::read_script_text(filename) {
                    Ok(read) => read,
                    Err(e) => {
                        eprintln!("Error reading '{}': {}", filename, e);
                        return 1;
                    }
                };
                if let Some(code) = engine_handoff(&source, filename, &args) {
                    return code;
                }
                let script_args: Vec<String> = args[i + 1..].to_vec();
                warn_trailing_flag_args(&script_args, &source);
                return run_source(
                    &source,
                    Some(filename),
                    &script_args,
                    no_prelude,
                    Some(provenance),
                    &[],
                );
            }
        }
    }

    // If we get here with no script, start REPL
    repl::run_repl()
}

#[cfg(test)]
mod reserved_command_tests {
    use super::{RESERVED_COMMANDS, reserved_cli};

    /// `edit`, then `remote`, `lint`, `try` and `install`, each worked on the
    /// command line and not at the prompt. That the prompt uses this table is
    /// tested in `engines/mix/tests/edit_repl.rs`.
    #[test]
    fn every_reserved_command_has_something_for_the_prompt_to_run() {
        // The prompt gives `stats` its own arm.
        for name in RESERVED_COMMANDS.iter().filter(|name| **name != "stats") {
            assert!(reserved_cli(name).is_some(), "mix {name} at the prompt");
        }
    }
}

#[cfg(test)]
mod trailing_flag_tests {
    use super::{KNOWN_MIX_FLAGS, trailing_flag_args, trailing_flag_warnings};

    #[test]
    fn a_script_with_help_of_its_own_draws_no_help_warning() {
        let warnings = |source: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            trailing_flag_warnings(&args, source)
        };
        let spec = r#"$g = getopt(args(), {help: {short: "h"}})"#;
        assert!(warnings(spec, &["--help", "-h"]).is_empty());
        // Any other mix flag still draws its warning there.
        let strict = warnings(spec, &["--help", "--strict-arity"]);
        assert_eq!(strict.len(), 1, "{strict:?}");
        assert!(strict[0].starts_with("'--strict-arity' after the source is a script argument"));
        // The flag in a usage text only.
        for flag in ["--help", "-h"] {
            let none = warnings(r#"print("usage: tool [--help | -h]")"#, &[flag]);
            assert_eq!(none.len(), 1, "{none:?}");
            assert!(none[0].starts_with(&format!("'{flag}' goes to the script")));
            assert!(none[0].contains("does not seem to handle it"), "{none:?}");
            assert!(none[0].contains("`mix --help`"), "{none:?}");
        }
        // Each flag by itself: this script knows no `-h`.
        let long = "$g = getopt(args(), {help: {}})";
        assert!(warnings(long, &["--help"]).is_empty());
        assert_eq!(warnings(long, &["-h"]).len(), 1);
    }

    #[test]
    fn script_version_flag_opt_out_only_suppresses_version_flags() {
        let args: Vec<String> = KNOWN_MIX_FLAGS.iter().map(|a| (*a).to_owned()).collect();
        let warnings: Vec<&str> = trailing_flag_args(&args, true).collect();
        let expected: Vec<&str> = KNOWN_MIX_FLAGS
            .iter()
            .copied()
            .filter(|a| !matches!(*a, "--version" | "-V"))
            .collect();
        assert_eq!(warnings, expected);
        assert!(warnings.contains(&"--no-lint"));
    }

    #[test]
    fn without_opt_out_all_known_flags_warn() {
        let args: Vec<String> = KNOWN_MIX_FLAGS.iter().map(|a| (*a).to_owned()).collect();
        assert_eq!(
            trailing_flag_args(&args, false).collect::<Vec<_>>(),
            KNOWN_MIX_FLAGS
        );
    }

    #[test]
    fn ordinary_script_arguments_do_not_warn() {
        let args = vec!["value".to_owned(), "--version=1.2.3".to_owned()];
        assert_eq!(trailing_flag_args(&args, false).count(), 0);
        assert_eq!(trailing_flag_args(&args, true).count(), 0);
    }
}

#[cfg(test)]
mod gui_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn require_executable_image_rejects_non_elf_non_shebang() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().expect("create temporary test directory");
        let dir = temp.path();
        let write_exec = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            let mut f = fs::File::create(&p).unwrap();
            f.write_all(bytes).unwrap();
            let mut perm = f.metadata().unwrap().permissions();
            perm.set_mode(0o755);
            fs::set_permissions(&p, perm).unwrap();
            p
        };
        // ELF magic and a #! script are launchable images and pass.
        let elf = write_exec("elfish", b"\x7fELF\x02\x01\x01");
        assert!(require_executable_image(&elf).is_ok());
        let script = write_exec("scripty", b"#!/bin/sh\nexit 0\n");
        assert!(require_executable_image(&script).is_ok());
        // A +x bare-shell file (no shebang) is exactly the ENOEXEC→/bin/sh trap
        // and MUST be rejected so `--gui` cannot silently exit 0 running a shell.
        let bare = write_exec("bareshell", b"echo hi\nexit 0\n");
        assert!(require_executable_image(&bare).is_err());
        // A missing path is not launchable.
        assert!(require_executable_image(&dir.join("nope")).is_err());
    }

    /// The PATH tier's candidates must reach `which` as BARE names.
    ///
    /// `which` treats an absolute argument as the candidate itself, so a name
    /// that gets absolutised is looked for at `<cwd>/<name>` and PATH is never
    /// consulted. That is exactly what shipped with the T1 rename: the
    /// resolution list gained `bterm` while the lookup's exemption still named
    /// only `term`, so a `bterm` installed solely on PATH could not be found
    /// and `mix --gui` reported no frontend installed at all.
    ///
    /// Proven able to fail: restore the old literal `path == Path::new("term")`
    /// in `is_bare_frontend_name` and the `bterm` candidate reds.
    #[test]
    fn path_tier_candidates_reach_which_as_bare_names() {
        let mut seen = Vec::new();
        let _ = resolve_term(
            None,
            Some("/test-root".into()),
            || "/test-install/bin".into(),
            |path| {
                seen.push(path.to_path_buf());
                None
            },
        );
        let path_tier = &seen[seen.len() - TERM_FRONTENDS.len()..];
        for candidate in path_tier {
            assert_eq!(
                candidate.parent(),
                Some(Path::new("")),
                "PATH tier handed a qualified path: {candidate:?}"
            );
            assert!(
                is_bare_frontend_name(candidate),
                "{candidate:?} would be absolutised, so PATH is never searched"
            );
        }
        // And a qualified path is still absolutised rather than PATH-searched.
        assert!(!is_bare_frontend_name(Path::new("/test-install/bin/bterm")));
        assert!(!is_bare_frontend_name(Path::new("./term")));
        assert!(!is_bare_frontend_name(Path::new("bterm")));
    }

    #[test]
    fn resolution_order_and_missing_frontend() {
        let mut seen = Vec::new();
        let error = resolve_term(
            None,
            Some("/test-root".into()),
            || "/test-install/bin".into(),
            |path| {
                seen.push(path.to_path_buf());
                None
            },
        )
        .unwrap_err();
        // Development builds precede installed and PATH copies of Term.
        assert_eq!(
            seen,
            ["/test-root/bin/term", "/test-install/bin/term", "term",]
                .map(std::path::PathBuf::from)
        );
        assert!(error.starts_with("mix --gui: no MixViu terminal frontend is installed"));
        assert!(error.ends_with("Install the desktop package."));
        // The message must state the order actually tried. Pinning only the
        // ends let two sibling error strings in other crates go stale the
        // moment D10 flipped the order, each naming a sequence its own list
        // no longer used.
        assert!(
            error.contains(&TERM_FRONTENDS.join(" then ")),
            "the error must name the frontends in TERM_FRONTENDS order: {error}"
        );
        for (winner, expected) in seen.iter().enumerate() {
            let mut index = 0;
            let found = resolve_term(
                None,
                Some("/test-root".into()),
                || "/test-install/bin".into(),
                |path| {
                    let selected = index == winner;
                    index += 1;
                    selected.then(|| path.to_path_buf())
                },
            )
            .unwrap();
            assert_eq!(&found, expected);
            assert_eq!(index, winner + 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn executable_override_and_rejections() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fake-term");
        fs::write(&file, b"test fixture, never executed").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            resolve_term(
                Some(file.clone().into_os_string()),
                None,
                || panic!("override must bypass installed lookup"),
                term_lookup
            )
            .unwrap(),
            file
        );
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        for path in [&file, dir.path(), &dir.path().join("missing")] {
            let error = resolve_term(
                Some(path.as_os_str().to_owned()),
                None,
                || panic!("override must bypass installed lookup"),
                term_lookup,
            )
            .unwrap_err();
            assert!(error.contains("MIX_TERM_EXE must name an executable"));
        }
    }
}

#[cfg(test)]
mod serve_name_tests {
    use super::{derive_serve_name, strip_mix_prefix};

    #[test]
    fn strips_only_a_leading_mix_prefix() {
        assert_eq!(strip_mix_prefix("mix-statecache"), "statecache");
        assert_eq!(strip_mix_prefix("statecache"), "statecache");
        // Not a prefix match — left intact.
        assert_eq!(strip_mix_prefix("my-mix-thing"), "my-mix-thing");
        // Only the FIRST `mix-` is stripped (single strip_prefix).
        assert_eq!(strip_mix_prefix("mix-mix-x"), "mix-x");
        assert_eq!(strip_mix_prefix("mix-"), "");
        assert_eq!(strip_mix_prefix("mixos-statecache"), "statecache");
        assert_eq!(strip_mix_prefix("mixos-mixos-x"), "mixos-x");
        assert_eq!(
            derive_serve_name(Some("mixos-foo"), "/x/statecache.mix").unwrap(),
            "foo"
        );
        assert_eq!(
            derive_serve_name(None, "/opt/mix/mixos-statecache.mix").unwrap(),
            "statecache"
        );
    }

    #[test]
    fn default_name_is_the_script_stem_in_bus_form() {
        // The reference citizen: POSIX user mix-statecache,
        // Bus service name statecache.
        assert_eq!(
            derive_serve_name(None, "/usr/local/lib/mix/statecache.mix").unwrap(),
            "statecache"
        );
        // Bare filename, no directory, no extension.
        assert_eq!(derive_serve_name(None, "worker").unwrap(), "worker");
        // A script accidentally named after the POSIX user still
        // yields the canonical Bus identity (never `mix-*`).
        assert_eq!(
            derive_serve_name(None, "/opt/mix-statecache.mix").unwrap(),
            "statecache"
        );
    }

    #[test]
    fn explicit_name_wins_and_is_canonicalised() {
        assert_eq!(
            derive_serve_name(Some("probe"), "/x/statecache.mix").unwrap(),
            "probe"
        );
        // `--name mix-foo` is still canonicalised to the Bus form.
        assert_eq!(
            derive_serve_name(Some("mix-foo"), "/x/statecache.mix").unwrap(),
            "foo"
        );
        assert_eq!(
            derive_serve_name(Some("  spaced  "), "/x/s.mix").unwrap(),
            "spaced"
        );
    }

    #[test]
    fn anonymous_serve_is_rejected() {
        // No --name and no derivable stem (empty / root path).
        assert!(derive_serve_name(None, "").is_err());
        assert!(derive_serve_name(None, "/").is_err());
        // `--name` present but empty (or only the strippable prefix /
        // whitespace) is a launch error, not a nameless citizen.
        assert!(derive_serve_name(Some(""), "/x/s.mix").is_err());
        assert!(derive_serve_name(Some("   "), "/x/s.mix").is_err());
        assert!(derive_serve_name(Some("mix-"), "/x/s.mix").is_err());
    }

    #[test]
    fn dotfile_only_stem_is_not_a_valid_bus_name() {
        // `Path::file_stem()` of a hidden file is the whole `.`-led
        // name (`.foo`, `.mix`) — that is NOT a Bus identity, so the
        // default path must reject it rather than register `.foo`.
        assert!(derive_serve_name(None, ".foo").is_err());
        assert!(derive_serve_name(None, "/etc/.mix").is_err());
        assert!(derive_serve_name(None, "/srv/.statecache").is_err());
        // The same invariant applies to an explicit `--name`.
        assert!(derive_serve_name(Some(".bad"), "/x/statecache.mix").is_err());
        // A normal stem that merely *contains* a dot is unaffected
        // (file_stem already drops the extension).
        assert_eq!(
            derive_serve_name(None, "/x/state.cache.mix").unwrap(),
            "state.cache"
        );
    }

    /// `serve_name()` (0.91.0) answers the DERIVED name, through the same
    /// seam `run_serve`'s `build_serve_eval` uses: the derivation feeds
    /// `MixServeRuntime::with_script_path`, which `set_serve_runtime`
    /// installs. The broker connect in front of it is not needed to prove
    /// the plumbing, so this drives the evaluator directly.
    #[cfg(feature = "serve")]
    #[tokio::test(flavor = "current_thread")]
    async fn serve_name_builtin_answers_the_derived_name() {
        use mix::evaluator::{Evaluator, SharedBuf};
        use mix::lexer::Lexer;
        use mix::parser::Parser;
        use std::rc::Rc;

        async fn probe(explicit: Option<&str>, script: &str) -> String {
            let name = derive_serve_name(explicit, script).unwrap();
            let rt = crate::serve_runtime::MixServeRuntime::with_script_path(
                name,
                script,
                Rc::new(crate::serve_runtime::ReloadIdentity::new()),
            );
            let source = "print(serve_name())\n";
            let stmts = Parser::new(Lexer::new(source).tokenize().unwrap(), source)
                .parse_program()
                .unwrap();
            let stdout = SharedBuf::new();
            let mut eval =
                Evaluator::with_output(Box::new(stdout.clone()), Box::new(SharedBuf::new()));
            eval.set_serve_runtime(Rc::new(rt));
            eval.execute(&stmts).await.unwrap();
            stdout.to_string_lossy()
        }

        // --name wins.
        assert_eq!(probe(Some("probe"), "/x/quoin-panel.mix").await, "probe\n");
        // Stem fallback, with the `mix-` prefix normalised away.
        assert_eq!(probe(None, "/x/quoin-panel.mix").await, "quoin-panel\n");
        assert_eq!(probe(None, "/opt/mix-statecache.mix").await, "statecache\n");
    }
}
