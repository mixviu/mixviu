// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The evdev reader, on its own blocking thread. Two modes:
//!
//! - **observe** (safe): no grab, no re-emit, nothing fired; logs what each
//!   key would do. The compositor still sees every key.
//! - **grab**: the interception path through [`Grabber`]. This is the
//!   dead-keyboard risk, and it is recoverable: the kernel releases the
//!   grab and destroys the uinput device (releasing its keys) when this
//!   process's fds close, on any death, SIGKILL included. `--grab-timeout`
//!   exits the process after a fixed time for the first supervised run.
//!
//! The grab loop sleeps in `poll(2)` on input devices, inotify and, when it follows the
//! console, on the active-VT attribute (`POLLPRI | POLLERR`, which sysfs
//! raises on every VT switch). Timers wake it for grab retries and warnings.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use inputd_core::{Fire, Interceptor};
use inputd_schema::SideModifiers;
use tokio::sync::mpsc::UnboundedSender;

use crate::devices::{CONSOLE_ACTIVE, EvdevDevice, SysfsConsole, UinputDevice};
use crate::discovery::{
    self, Candidate, InputWatch, NodeIdentity, Report, Selection, SkipReason, Skipped,
};
use crate::grab::{Console, EV_KEY, Emit, GrabDevice, Grabber};
use crate::service::{Shared, SharedReport};

/// A command the reader resolved, for the Bus side to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiredCommand {
    pub command: String,
    pub args: Option<serde_json::Value>,
    pub service: Option<String>,
}

impl From<Fire> for FiredCommand {
    fn from(fire: Fire) -> Self {
        Self {
            command: fire.command.as_str().to_string(),
            args: fire.args,
            service: fire.service,
        }
    }
}

/// Observe only. Blocks until the device fails.
pub fn run_observe(device: &str, resolver: Shared) -> io::Result<()> {
    let mut dev = EvdevDevice::open(device)?;
    let mut keys = Interceptor::new();
    keys.begin(SideModifiers::NONE);
    tracing::info!(device, "observe only: no grab, no re-emit, nothing fired");
    loop {
        wait_readable(dev.fd())?;
        for (kind, code, value) in dev.read_events()? {
            if kind != EV_KEY {
                continue;
            }
            let step = {
                let resolver = resolver.lock().expect("resolver poisoned");
                keys.key(&resolver, code, value)
            };
            if let Some(fire) = &step.fire {
                tracing::info!(code, value, command = fire.command.as_str(), "would fire");
            } else if !step.emit {
                tracing::info!(code, value, "would swallow");
            }
        }
    }
}

/// How the grab path runs.
pub struct GrabOptions {
    pub selection: Selection,
    /// None holds the grabs on every VT.
    pub vts: Option<Vec<u16>>,
    pub timeout: Option<Duration>,
}

/// Several independent readers write to one uinput device. Only the first
/// press and last release of a code change the virtual keyboard's state.
struct KeyboardOutput<E> {
    device: E,
    held: BTreeMap<u16, usize>,
    failed: bool,
}

struct Output<E>(Rc<RefCell<KeyboardOutput<E>>>);

impl<E> Clone for Output<E> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<E: Emit> Output<E> {
    fn new(device: E) -> Self {
        Self(Rc::new(RefCell::new(KeyboardOutput {
            device,
            held: BTreeMap::new(),
            failed: false,
        })))
    }

    fn failed(&self) -> bool {
        self.0.borrow().failed
    }
}

impl<E: Emit> Emit for Output<E> {
    fn emit(&mut self, kind: u16, code: u16, value: i32) -> io::Result<()> {
        let mut out = self.0.borrow_mut();
        if kind == EV_KEY {
            match value {
                1 => {
                    let count = out.held.entry(code).or_default();
                    *count += 1;
                    if *count > 1 {
                        return Ok(());
                    }
                }
                0 => {
                    let Some(count) = out.held.get_mut(&code) else {
                        return Ok(());
                    };
                    *count -= 1;
                    if *count > 0 {
                        return Ok(());
                    }
                    out.held.remove(&code);
                }
                _ => {}
            }
        }
        let result = out.device.emit(kind, code, value);
        out.failed |= result.is_err();
        result
    }
}

struct LiveReader<D, E> {
    identity: NodeIdentity,
    grabber: Grabber<D, Output<E>>,
}

#[derive(Clone, Copy)]
struct Retry {
    at: Instant,
    delay: Duration,
}

impl Retry {
    fn next(previous: Option<Self>, now: Instant) -> Self {
        let delay = previous.map_or(Duration::from_millis(500), |retry| {
            (retry.delay * 2).min(Duration::from_secs(5))
        });
        Self {
            at: now + delay,
            delay,
        }
    }
}

struct FailedReader {
    identity: NodeIdentity,
    reason: String,
    retry: Retry,
}

struct Readers<D, E> {
    devices: Vec<Candidate>,
    live: BTreeMap<String, LiveReader<D, E>>,
    failures: BTreeMap<String, FailedReader>,
    out: Output<E>,
    vts: Option<Vec<u16>>,
    vt: Option<u16>,
}

impl<D: GrabDevice, E: Emit> Readers<D, E> {
    fn new(out: E, vts: Option<Vec<u16>>, vt: Option<u16>) -> Self {
        Self {
            devices: Vec::new(),
            live: BTreeMap::new(),
            failures: BTreeMap::new(),
            out: Output::new(out),
            vts,
            vt,
        }
    }

    fn active(&self) -> bool {
        self.vts
            .as_ref()
            .is_none_or(|vts| self.vt.is_some_and(|vt| vts.contains(&vt)))
    }

    fn update(
        &mut self,
        devices: Vec<Candidate>,
        now: Instant,
        mut open: impl FnMut(&str) -> io::Result<D>,
    ) -> io::Result<()> {
        self.failures.retain(|node, failure| {
            devices.iter().any(|item| {
                item.device.node == *node
                    && item.skipped.is_none()
                    && item.identity == Some(failure.identity)
            })
        });
        let stale: Vec<_> = self
            .live
            .iter()
            .filter(|(node, reader)| {
                !devices.iter().any(|item| {
                    item.device.node == **node
                        && item.skipped.is_none()
                        && item.identity == Some(reader.identity)
                })
            })
            .map(|(node, _)| node.clone())
            .collect();
        for node in stale {
            self.remove(&node)?;
        }
        self.devices = devices;
        for item in &self.devices {
            let node = &item.device.node;
            if let Some(identity) = item.identity
                && item.skipped.is_none()
                && !self.live.contains_key(node)
                && self
                    .failures
                    .get(node)
                    .is_none_or(|failure| now >= failure.retry.at)
            {
                let result = open(node)
                    .map_err(|error| io::Error::new(error.kind(), format!("open failed: {error}")))
                    .and_then(|device| {
                        let mut grabber = Grabber::new(device, self.out.clone(), self.vts.clone());
                        grabber.console(self.vt, now)?;
                        Ok(grabber)
                    });
                match result {
                    Ok(grabber) => {
                        self.failures.remove(node);
                        self.live
                            .insert(node.clone(), LiveReader { identity, grabber });
                    }
                    Err(error) if self.out.failed() => return Err(error),
                    Err(error) => {
                        record_failure(&mut self.failures, node.clone(), identity, &error, now);
                    }
                }
            }
        }
        Ok(())
    }

    fn remove(&mut self, node: &str) -> io::Result<()> {
        if let Some(mut reader) = self.live.remove(node) {
            // EVIOCGRAB can fail after unplug. Closing the fd still releases
            // the kernel grab, and shutdown has already released its keys.
            let result = reader.grabber.shutdown();
            if self.out.failed() {
                return result.and(Err(io::Error::other("uinput re-emitter failed")));
            }
        }
        Ok(())
    }

    fn retire(&mut self, failed: Vec<(String, io::Error)>, now: Instant) -> io::Result<()> {
        for (node, error) in failed {
            if self.out.failed() {
                return Err(error);
            }
            tracing::warn!(%node, %error, "keyboard reader stopped");
            let identity = self.live[&node].identity;
            self.remove(&node)?;
            record_failure(&mut self.failures, node, identity, &error, now);
        }
        Ok(())
    }

    fn console(&mut self, vt: Option<u16>, now: Instant) -> io::Result<()> {
        self.vt = vt;
        let failed = self
            .live
            .iter_mut()
            .filter_map(|(node, reader)| {
                reader
                    .grabber
                    .console(vt, now)
                    .err()
                    .map(|error| (node.clone(), error))
            })
            .collect();
        self.retire(failed, now)
    }

    fn retry_deadline(&self) -> Option<Instant> {
        self.failures.values().map(|failure| failure.retry.at).min()
    }

    fn report(&self) -> Report {
        let mut report = Report {
            active: self.active(),
            ..Report::default()
        };
        for item in &self.devices {
            let reader = self.live.get(&item.device.node);
            if reader.is_some_and(|reader| reader.grabber.is_grabbed()) {
                report.grabbed.push(item.device.clone());
                continue;
            }
            let reason = if let Some(reason) = &item.skipped {
                reason.text().to_owned()
            } else if let Some(failure) = self.failures.get(&item.device.node) {
                failure.reason.clone()
            } else if !report.active {
                "VT inactive".to_owned()
            } else {
                reader
                    .map_or("reader unavailable", |r| r.grabber.pending_reason())
                    .to_owned()
            };
            report.skipped.push(Skipped {
                device: item.device.clone(),
                reason,
            });
        }
        report
    }
}

fn record_failure(
    failures: &mut BTreeMap<String, FailedReader>,
    node: String,
    identity: NodeIdentity,
    error: &io::Error,
    now: Instant,
) {
    let retry = Retry::next(failures.get(&node).map(|failure| failure.retry), now);
    failures.insert(
        node,
        FailedReader {
            identity,
            reason: error.to_string(),
            retry,
        },
    );
}

const MISSING_GRAB_DELAY: Duration = Duration::from_secs(10);

#[derive(Default)]
struct MissingGrab {
    episode: Option<(Instant, bool)>,
}

impl MissingGrab {
    fn update(&mut self, now: Instant, active: bool, grabbed: bool) -> bool {
        if !active || grabbed {
            self.episode = None;
            return false;
        }
        let (at, warned) = self
            .episode
            .get_or_insert((now + MISSING_GRAB_DELAY, false));
        if !*warned && now >= *at {
            *warned = true;
            return true;
        }
        false
    }

    fn deadline(&self) -> Option<Instant> {
        self.episode
            .and_then(|(at, warned)| (!warned).then_some(at))
    }
}

pub fn run_grab(
    options: GrabOptions,
    resolver: Shared,
    fire_tx: UnboundedSender<FiredCommand>,
    status: SharedReport,
) -> io::Result<()> {
    let mut watch = InputWatch::new()?;
    let out = UinputDevice::keyboard()?;
    let mut console = options
        .vts
        .as_ref()
        .map(|_| SysfsConsole::open(Path::new(CONSOLE_ACTIVE)))
        .transpose()?;
    // Let the compositor discover the re-emitter before taking any grab.
    std::thread::sleep(Duration::from_millis(300));
    if let Some(timeout) = options.timeout {
        std::thread::spawn(move || {
            std::thread::sleep(timeout);
            std::process::exit(0);
        });
    }
    tracing::info!(selection = ?options.selection, vts = ?options.vts, "starting keyboard grab");
    let vt = console.as_mut().map(Console::active).transpose()?.flatten();
    let mut readers = Readers::new(out, options.vts, vt);
    let scan = || {
        discovery::scan().map(|devices| {
            discovery::candidates(&devices, Some(&options.selection), NodeIdentity::read)
        })
    };
    let mut missing = MissingGrab::default();
    let mut scan_error = None;
    let mut scan_retry: Option<Retry> = None;
    let mut last_explicit_issue = None;
    let mut grabbed = false;
    let mut refresh = true;
    let mut changed = true;
    loop {
        let now = Instant::now();
        let reader_retry = if scan_error.is_none() {
            readers.retry_deadline()
        } else {
            None
        };
        refresh |= scan_retry.is_some_and(|retry| now >= retry.at)
            || reader_retry.is_some_and(|at| now >= at);
        if refresh {
            match scan() {
                Ok(devices) => {
                    readers.update(devices, now, EvdevDevice::open)?;
                    scan_error = None;
                }
                Err(error) => {
                    let message = error.to_string();
                    if scan_error.as_ref() != Some(&message) {
                        tracing::warn!(%error, "could not scan input devices; retrying");
                    }
                    scan_error = Some(message);
                }
            }
            if scan_error.is_some()
                || readers
                    .devices
                    .iter()
                    .any(|item| matches!(item.skipped, Some(SkipReason::Unavailable(_))))
            {
                if scan_retry.is_none_or(|retry| now >= retry.at) {
                    scan_retry = Some(Retry::next(scan_retry, now));
                }
            } else {
                scan_retry = None;
            }
        }
        if refresh || changed {
            let mut report = readers.report();
            report.error = scan_error.clone();
            grabbed = !report.grabbed.is_empty();
            let issue = explicit_issue(
                &options.selection,
                &readers.devices,
                &report,
                NodeIdentity::read,
            );
            if issue != last_explicit_issue {
                if let Some(reason) = &issue {
                    tracing::error!(selection = ?options.selection, %reason,
                        hint = "Check the device path, name and access, or use --grab-keyboards for automatic discovery",
                        "explicit device grab unavailable");
                }
                last_explicit_issue = issue;
            }
            let mut status = status.lock().expect("device report poisoned");
            if status.as_ref() != Some(&report) {
                log_devices(&report, status.as_ref(), &readers.devices);
                *status = Some(report);
            }
        }
        if missing.update(now, readers.active(), grabbed) {
            tracing::warn!(
                seconds = MISSING_GRAB_DELAY.as_secs(),
                "no keyboard grabbed while the grab VT is active"
            );
            let _ = fire_tx.send(FiredCommand {
                command: "notify.send".into(),
                service: Some("notify".into()),
                args: Some(serde_json::json!({
                    "summary": "No keyboard grabbed",
                    "body": "inputd has no keyboard grab on the active VT. Operator bindings are unavailable.",
                    "app": "inputd",
                    "source": "inputd"
                })),
            });
        }

        let mut fds = vec![
            pollfd(watch.fd(), libc::POLLIN),
            pollfd(
                console.as_ref().map_or(-1, SysfsConsole::fd),
                libc::POLLPRI | libc::POLLERR,
            ),
        ];
        for reader in readers.live.values_mut() {
            fds.push(pollfd(reader.grabber.device_mut().fd(), libc::POLLIN));
        }
        let deadline = readers
            .live
            .values()
            .filter_map(|r| r.grabber.deadline())
            .chain(scan_retry.map(|retry| retry.at))
            .chain(
                scan_error
                    .is_none()
                    .then(|| readers.retry_deadline())
                    .flatten(),
            )
            .chain(missing.deadline())
            .min();
        let timeout = deadline.map_or(-1, |at| {
            let wait = at.saturating_duration_since(Instant::now());
            i32::try_from(wait.as_millis() + 1).unwrap_or(i32::MAX)
        });
        // SAFETY: a valid array of pollfd of the given length.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        refresh = false;
        changed = false;
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        let now = Instant::now();
        let vt_changed = fds[1].revents & (libc::POLLPRI | libc::POLLERR) != 0;
        // Take the new VT state into account before handling any key events.
        // Keep the poll snapshot associated with the same node even if a VT
        // transition retires a reader.
        let ready_nodes: Vec<_> = readers.live.keys().cloned().zip(&fds[2..]).collect();
        if vt_changed && let Some(console) = console.as_mut() {
            readers.console(console.active()?, now)?;
            changed = true;
        }
        let mut failed = Vec::new();
        for (node, pfd) in ready_nodes {
            let Some(reader) = readers.live.get_mut(&node) else {
                continue;
            };
            let was = (reader.grabber.is_grabbed(), reader.grabber.pending_reason());
            let result = read_ready(&mut reader.grabber, pfd.revents, &resolver, &fire_tx)
                .and_then(|()| reader.grabber.tick(now));
            changed |= was != (reader.grabber.is_grabbed(), reader.grabber.pending_reason());
            if let Err(error) = result {
                failed.push((node, error));
            }
        }
        changed |= !failed.is_empty();
        readers.retire(failed, now)?;
        if fds[0].revents & DEVICE_GONE != 0 {
            return Err(io::Error::other("input directory watcher stopped"));
        }
        if fds[0].revents & libc::POLLIN != 0 {
            refresh = watch.changed()?;
        }
    }
}

const DEVICE_GONE: libc::c_short = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;

fn pollfd(fd: libc::c_int, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

fn read_ready<E: Emit>(
    grabber: &mut Grabber<EvdevDevice, E>,
    events: libc::c_short,
    resolver: &Shared,
    fire_tx: &UnboundedSender<FiredCommand>,
) -> io::Result<()> {
    if events & DEVICE_GONE != 0 {
        return Err(io::Error::other("input device went away"));
    }
    if events & libc::POLLIN != 0 {
        let events = grabber.device_mut().read_events()?;
        let resolver = resolver.lock().expect("resolver poisoned");
        for fire in grabber.events(&resolver, &events)? {
            let _ = fire_tx.send(fire.into());
        }
    }
    Ok(())
}

fn explicit_issue(
    selection: &Selection,
    devices: &[Candidate],
    report: &Report,
    probe: impl FnOnce(&str) -> io::Result<NodeIdentity>,
) -> Option<String> {
    if matches!(selection, Selection::Keyboards) || !report.grabbed.is_empty() {
        return None;
    }
    if let Some(error) = &report.error {
        return Some(format!("could not scan input devices: {error}"));
    }
    let mut matched = devices
        .iter()
        .zip(&report.skipped)
        .filter(|(item, _)| item.explicit);
    if let Some((_, skipped)) = matched.clone().find(|(item, _)| item.skipped.is_none()) {
        return (!matches!(
            skipped.reason.as_str(),
            "VT inactive" | "waiting for keys to be released"
        ))
        .then(|| format!("{}: {}", skipped.device.node, skipped.reason));
    }
    if let Some((_, skipped)) = matched
        .clone()
        .find(|(item, _)| matches!(item.skipped, Some(SkipReason::Unavailable(_))))
    {
        return Some(format!("{}: {}", skipped.device.node, skipped.reason));
    }
    if let Some((_, skipped)) = matched.next() {
        if let Selection::Name(name) = selection {
            return Some(format!(
                "no keyboard-capable node named {name:?} is eligible ({}: {})",
                skipped.device.node, skipped.reason
            ));
        }
        return Some(format!("{}: {}", skipped.device.node, skipped.reason));
    }
    Some(match selection {
        Selection::Path(path) => match probe(path) {
            Ok(_) => format!("{path} does not identify an event node in /proc/bus/input/devices"),
            Err(error) => format!("{path}: {error}"),
        },
        Selection::Name(name) => format!("no event node named {name:?} in /proc/bus/input/devices"),
        Selection::Keyboards => unreachable!(),
    })
}

fn log_devices(report: &Report, previous: Option<&Report>, devices: &[Candidate]) {
    if previous.is_none_or(|old| old.active != report.active || old.grabbed != report.grabbed) {
        tracing::info!(
            active = report.active,
            grabbed = report.grabbed.len(),
            "keyboard grab status"
        );
    }
    if previous.is_some_and(|old| old.active != report.active) {
        return;
    }
    for device in &report.grabbed {
        if previous.is_some_and(|old| old.grabbed.contains(device)) {
            continue;
        }
        tracing::info!(name = %device.name, node = %device.node,
            id = %format_args!("{}:{}", device.vendor, device.product), "grabbed keyboard");
    }
    for skipped in &report.skipped {
        let device = &skipped.device;
        if previous.is_some_and(|old| old.skipped.contains(skipped)) {
            continue;
        }
        if devices.iter().any(|item| {
            item.device.node == device.node
                && (item.explicit
                    || !matches!(
                        item.skipped,
                        Some(
                            SkipReason::NotKeyboard
                                | SkipReason::NotSelected
                                | SkipReason::OwnOutput
                        )
                    ))
        }) {
            tracing::info!(name = %device.name, node = %device.node, reason = %skipped.reason,
                id = %format_args!("{}:{}", device.vendor, device.product), "skipped input device");
        }
    }
}
/// Block until `fd` is readable.
fn wait_readable(fd: libc::c_int) -> io::Result<()> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut pfd, 1, -1) };
        if ready >= 0 {
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(io::Error::other("input device went away"));
            }
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::tests::{FIXTURE, fake_node, replacement_node};
    use crate::grab::KeyState;

    #[derive(Default)]
    struct FakeDevice {
        grabbed: bool,
        refuse_grab: bool,
        passthrough: Option<Rc<RefCell<Vec<PassthroughAction>>>>,
    }

    impl GrabDevice for FakeDevice {
        fn grab(&mut self, on: bool) -> io::Result<()> {
            if on && self.refuse_grab {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            self.grabbed = on;
            Ok(())
        }

        fn key_state(&mut self) -> io::Result<KeyState> {
            Ok(KeyState::NONE)
        }

        fn drain(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn open_passthrough(&self) -> io::Result<Option<Box<dyn Emit>>> {
            Ok(self.passthrough.as_ref().map(|log| {
                log.borrow_mut().push(PassthroughAction::Opened);
                Box::new(FakePassthrough(Rc::clone(log))) as Box<dyn Emit>
            }))
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum PassthroughAction {
        Opened,
        Event(u16, u16, i32),
        Closed,
    }

    struct FakePassthrough(Rc<RefCell<Vec<PassthroughAction>>>);

    impl Emit for FakePassthrough {
        fn emit(&mut self, kind: u16, code: u16, value: i32) -> io::Result<()> {
            self.0
                .borrow_mut()
                .push(PassthroughAction::Event(kind, code, value));
            Ok(())
        }
    }

    impl Drop for FakePassthrough {
        fn drop(&mut self) {
            self.0.borrow_mut().push(PassthroughAction::Closed);
        }
    }

    #[derive(Default)]
    struct FakeOutput(Vec<(u16, u16, i32)>);

    impl Emit for FakeOutput {
        fn emit(&mut self, kind: u16, code: u16, value: i32) -> io::Result<()> {
            self.0.push((kind, code, value));
            Ok(())
        }
    }

    #[test]
    fn desk4_composites_keep_wheel_frames_and_drop_companions_on_vt_switch() {
        use crate::devices::tests::fixture_config;
        use crate::grab::{EV_ABS, EV_MSC, EV_REL, EV_SYN, SYN_DROPPED, SYN_REPORT};
        use PassthroughAction::{Closed, Event, Opened};

        let now = Instant::now();
        let mut readers = Readers::new(FakeOutput::default(), Some(vec![5]), Some(5));
        let inventory = discovery::parse(FIXTURE);
        let resolver = inputd_core::Resolver::new(inputd_core::default_keymap());
        let mouse = Rc::new(RefCell::new(Vec::new()));
        let flow = Rc::new(RefCell::new(Vec::new()));
        // The captured mixed interfaces advertise BTN_0 alongside ordinary keys.
        const BTN_0: u16 = 0x100;
        let nodes = discovery::candidates(&inventory, Some(&Selection::Keyboards), fake_node);
        readers
            .update(nodes, now, |node| {
                let passthrough = fixture_config(node).map(|config| {
                    assert!(config.buttons.contains(&BTN_0));
                    match node {
                        "/dev/input/event15" => Rc::clone(&mouse),
                        "/dev/input/event5" => Rc::clone(&flow),
                        _ => panic!("{node} should not get a companion"),
                    }
                });
                Ok(FakeDevice {
                    passthrough,
                    ..FakeDevice::default()
                })
            })
            .unwrap();
        for node in ["/dev/input/event15", "/dev/input/event5"] {
            assert!(readers.report().grabbed.iter().any(|d| d.node == node));
            let grabber = &mut readers.live.get_mut(node).unwrap().grabber;
            grabber
                .events(
                    &resolver,
                    &[
                        (EV_MSC, 4, 0x70004),
                        (EV_KEY, 30, 1),
                        (EV_KEY, BTN_0, 1),
                        (EV_REL, 6, 1),
                        (EV_REL, 12, 120),
                        (EV_ABS, 32, 2),
                        (EV_SYN, SYN_REPORT, 0),
                        (EV_REL, 6, 7),
                        (EV_SYN, SYN_DROPPED, 0),
                        (EV_REL, 6, 70),
                        (EV_ABS, 32, 70),
                        (EV_KEY, BTN_0, 1),
                        (EV_SYN, SYN_REPORT, 0),
                    ],
                )
                .unwrap();
            grabber.events(&resolver, &[(EV_REL, 6, 8)]).unwrap();
        }
        readers.console(Some(4), now).unwrap();
        assert!(readers.report().grabbed.is_empty());
        for (node, log) in [("/dev/input/event15", mouse), ("/dev/input/event5", flow)] {
            let grabber = &mut readers.live.get_mut(node).unwrap().grabber;
            grabber
                .events(&resolver, &[(EV_REL, 6, 9), (EV_SYN, SYN_REPORT, 0)])
                .unwrap();
            assert_eq!(
                *log.borrow(),
                [
                    Opened,
                    Event(EV_MSC, 4, 0x70004),
                    Event(EV_KEY, BTN_0, 1),
                    Event(EV_REL, 6, 1),
                    Event(EV_REL, 12, 120),
                    Event(EV_ABS, 32, 2),
                    Event(EV_SYN, SYN_REPORT, 0),
                    Event(EV_KEY, BTN_0, 0),
                    Event(EV_SYN, SYN_REPORT, 0),
                    Closed,
                ]
            );
            grabber.console(Some(5), now).unwrap();
            assert_eq!(log.borrow().last(), Some(&Opened));
            grabber.shutdown().unwrap();
            assert_eq!(log.borrow().last(), Some(&Closed));
        }
        assert_eq!(
            readers
                .out
                .0
                .borrow()
                .device
                .0
                .iter()
                .filter(|e| e.0 == EV_KEY)
                .copied()
                .collect::<Vec<_>>(),
            [(EV_KEY, 30, 1), (EV_KEY, 30, 0)].repeat(2)
        );
    }

    #[test]
    fn without_a_vt_filter_the_grab_is_taken_and_held() {
        let now = Instant::now();
        let mut readers = Readers::new(FakeOutput::default(), None, None);
        let inventory = discovery::parse(FIXTURE);
        let devices = || {
            discovery::candidates(
                &inventory,
                Some(&Selection::Path("/dev/input/event1".into())),
                fake_node,
            )
        };
        readers
            .update(devices(), now, |_| Ok(FakeDevice::default()))
            .unwrap();
        readers.console(Some(5), now).unwrap();
        readers.console(None, now).unwrap();
        readers
            .update(devices(), now, |_| panic!("already open"))
            .unwrap();
        assert_eq!(readers.report().grabbed[0].node, "/dev/input/event1");
        assert!(
            readers
                .live
                .get_mut("/dev/input/event1")
                .unwrap()
                .grabber
                .device_mut()
                .grabbed
        );
    }

    #[test]
    fn open_and_grab_failures_recover_on_retry_deadlines() {
        let now = Instant::now();
        let inventory = discovery::parse(FIXTURE);
        let selection = Selection::Path("/dev/input/event1".into());
        let devices = || discovery::candidates(&inventory, Some(&selection), fake_node);
        let mut readers = Readers::new(FakeOutput::default(), None, None);
        readers
            .update(devices(), now, |_| {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            })
            .unwrap();
        let mut at = now;
        assert!(
            explicit_issue(&selection, &readers.devices, &readers.report(), fake_node)
                .unwrap()
                .contains("open failed")
        );
        for ms in [500, 1000, 2000, 4000, 5000, 5000] {
            let deadline = at + Duration::from_millis(ms);
            assert_eq!(readers.retry_deadline(), Some(deadline));
            readers
                .update(devices(), at, |_| panic!("retry is not due"))
                .unwrap();
            at = deadline;
            readers
                .update(devices(), at, |_| {
                    Ok(FakeDevice {
                        refuse_grab: true,
                        ..FakeDevice::default()
                    })
                })
                .unwrap();
        }
        readers
            .update(devices(), at + Duration::from_secs(5), |_| {
                Ok(FakeDevice::default())
            })
            .unwrap();
        assert_eq!(readers.retry_deadline(), None);
        assert_eq!(readers.report().grabbed.len(), 1);
    }

    #[test]
    fn same_event_node_with_new_inode_releases_held_keys_and_reopens() {
        let now = Instant::now();
        let mut readers = Readers::new(FakeOutput::default(), None, None);
        let inventory = discovery::parse(FIXTURE);
        let selection = Selection::Path("/dev/input/event1".into());
        let resolver = inputd_core::Resolver::new(inputd_core::default_keymap());
        let devices = discovery::candidates(&inventory, Some(&selection), fake_node);
        readers
            .update(devices, now, |_| Ok(FakeDevice::default()))
            .unwrap();
        readers
            .live
            .get_mut("/dev/input/event1")
            .unwrap()
            .grabber
            .event(&resolver, EV_KEY, 30, 1)
            .unwrap();
        let devices = discovery::candidates(&inventory, Some(&selection), replacement_node);
        let mut reopened = false;
        readers
            .update(devices, now, |_| {
                reopened = true;
                Ok(FakeDevice::default())
            })
            .unwrap();
        assert!(reopened);
        assert_eq!(readers.report().grabbed.len(), 1);
        assert!(readers.out.0.borrow().device.0.contains(&(EV_KEY, 30, 0)));
    }

    #[test]
    fn explicit_missing_or_refused_device_reports_why() {
        let mut readers = Readers::new(FakeOutput::default(), None, None);
        let inventory = discovery::parse(FIXTURE);
        for (selection, reason) in [
            (
                Selection::Path("/dev/input/event99".into()),
                "/dev/input/event99:",
            ),
            (
                Selection::Name("Absent keyboard".into()),
                "no event node named",
            ),
            (
                Selection::Name("USB OPTICAL MOUSE ".into()),
                "no keyboard-capable node named",
            ),
            (
                Selection::Path("/dev/input/event16".into()),
                "inputd re-emitter",
            ),
        ] {
            let devices = discovery::candidates(&inventory, Some(&selection), fake_node);
            readers
                .update(devices, Instant::now(), |_| -> io::Result<FakeDevice> {
                    panic!("missing or refused device must not be opened")
                })
                .unwrap();
            let issue = explicit_issue(&selection, &readers.devices, &readers.report(), |_| {
                Err(io::Error::from(io::ErrorKind::NotFound))
            })
            .unwrap();
            assert!(issue.contains(reason), "{issue}");
        }
    }

    #[test]
    fn hotplug_adds_and_removes_readers_and_preserves_other_devices_held_keys() {
        let now = Instant::now();
        let mut readers = Readers::new(FakeOutput::default(), Some(vec![4]), Some(4));
        let resolver = inputd_core::Resolver::new(inputd_core::default_keymap());
        let inventory = discovery::parse(FIXTURE);
        let at = inventory
            .iter()
            .find(|d| d.node == "/dev/input/event1")
            .unwrap()
            .clone();
        let flow = inventory
            .iter()
            .find(|d| d.node == "/dev/input/event4")
            .unwrap()
            .clone();
        // Fake watcher delivery: startup scan, attach, then removal.
        let mut watcher = [vec![at.clone()], vec![at, flow.clone()], vec![flow]].into_iter();
        let mut rescan = |readers: &mut Readers<FakeDevice, FakeOutput>| {
            let devices = discovery::candidates(
                &watcher.next().unwrap(),
                Some(&Selection::Keyboards),
                fake_node,
            );
            readers
                .update(devices, now, |_| Ok(FakeDevice::default()))
                .unwrap();
        };
        rescan(&mut readers);
        assert_eq!(readers.report().grabbed.len(), 1);
        rescan(&mut readers);
        assert_eq!(readers.report().grabbed.len(), 2);
        const KEY_A: u16 = 30;
        for reader in readers.live.values_mut() {
            reader.grabber.event(&resolver, EV_KEY, KEY_A, 1).unwrap();
        }
        rescan(&mut readers);
        let report = readers.report();
        assert_eq!(report.grabbed.len(), 1);
        assert_eq!(report.grabbed[0].node, "/dev/input/event4");
        readers.console(Some(5), now).unwrap();
        let report = readers.report();
        assert!(report.grabbed.is_empty());
        assert_eq!(report.skipped[0].reason, "VT inactive");
        let keyboard = readers.out.0.borrow();
        let keys: Vec<_> = keyboard
            .device
            .0
            .iter()
            .filter(|e| e.0 == EV_KEY)
            .copied()
            .collect();
        assert_eq!(keys, [(EV_KEY, KEY_A, 1), (EV_KEY, KEY_A, 0)]);
    }

    #[test]
    fn missing_grab_warns_once_per_active_episode_and_resets_on_recovery_or_vt_exit() {
        let start = Instant::now();
        let delay = MISSING_GRAB_DELAY;
        let mut missing = MissingGrab::default();
        assert!(!missing.update(start, false, false));
        assert_eq!(missing.deadline(), None);
        assert!(!missing.update(start, true, false));
        assert_eq!(missing.deadline(), Some(start + delay));
        assert!(!missing.update(start + delay - Duration::from_millis(1), true, false));
        assert!(missing.update(start + delay, true, false));
        assert_eq!(missing.deadline(), None);
        let later = start + delay * 2;
        assert!(!missing.update(later, true, false));
        assert!(!missing.update(later, true, true));
        assert!(!missing.update(later, true, false));
        assert_eq!(missing.deadline(), Some(later + delay));
        assert!(!missing.update(later + delay, false, false));
        assert_eq!(missing.deadline(), None);
        assert!(!missing.update(later + delay, true, false));
        assert!(missing.update(later + delay * 2, true, false));
    }
}
