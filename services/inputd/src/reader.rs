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
use crate::discovery::{self, Candidate, InputWatch, NodeIdentity, Report, Selection, Skipped};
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

struct Readers<D, E> {
    devices: Vec<Candidate>,
    live: BTreeMap<String, LiveReader<D, E>>,
    failures: BTreeMap<String, String>,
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
        self.failures.clear();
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
            {
                match open(node) {
                    Ok(device) => {
                        let mut grabber = Grabber::new(device, self.out.clone(), self.vts.clone());
                        match grabber.console(self.vt, now) {
                            Ok(()) => {
                                self.live
                                    .insert(node.clone(), LiveReader { identity, grabber });
                            }
                            Err(error) if self.out.failed() => return Err(error),
                            Err(error) => {
                                self.failures.insert(node.clone(), error.to_string());
                            }
                        }
                    }
                    Err(error) => {
                        self.failures.insert(node.clone(), error.to_string());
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

    fn retire(&mut self, failed: Vec<(String, io::Error)>) -> io::Result<()> {
        for (node, error) in failed {
            if self.out.failed() {
                return Err(error);
            }
            tracing::warn!(%node, %error, "keyboard reader stopped");
            self.remove(&node)?;
            self.failures.insert(node, error.to_string());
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
        self.retire(failed)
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
                reason.clone()
            } else if let Some(error) = self.failures.get(&item.device.node) {
                error.clone()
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
    let mut grabbed = false;
    let mut refresh = true;
    let mut changed = true;
    loop {
        let now = Instant::now();
        if refresh {
            match scan() {
                Ok(devices) => {
                    readers.update(devices, now, EvdevDevice::open)?;
                    scan_error = None;
                }
                Err(error) => {
                    tracing::warn!(%error, "could not scan input devices");
                    scan_error = Some(error.to_string());
                }
            }
        }
        if refresh || changed {
            let mut report = readers.report();
            report.error = scan_error.clone();
            grabbed = !report.grabbed.is_empty();
            log_devices(&report, &options.selection);
            *status.lock().expect("device report poisoned") = Some(report);
        }
        if missing.update(now, readers.active(), grabbed) {
            tracing::warn!("no keyboard grabbed for 10 seconds while the grab VT is active");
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
            let was_grabbed = reader.grabber.is_grabbed();
            let result = read_ready(&mut reader.grabber, pfd.revents, &resolver, &fire_tx)
                .and_then(|()| reader.grabber.tick(now));
            changed |= was_grabbed != reader.grabber.is_grabbed();
            if let Err(error) = result {
                failed.push((node, error));
            }
        }
        changed |= !failed.is_empty();
        readers.retire(failed)?;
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

fn log_devices(report: &Report, selection: &Selection) {
    tracing::info!(
        active = report.active,
        grabbed = report.grabbed.len(),
        "keyboard grab status"
    );
    for device in &report.grabbed {
        tracing::info!(name = %device.name, node = %device.node,
            id = %format_args!("{}:{}", device.vendor, device.product), "grabbed keyboard");
    }
    for skipped in &report.skipped {
        let device = &skipped.device;
        let named = matches!(selection, Selection::Name(name) if *name == device.name);
        if named
            || device.pointer
            || skipped.reason != "no keyboard capabilities"
                && skipped.reason != "name does not match"
                && skipped.reason != "node does not match"
                && !device.name.starts_with("inputd virtual ")
        {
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
    use crate::discovery::tests::{FIXTURE, fake_node};
    use crate::grab::KeyState;

    #[derive(Default)]
    struct FakeDevice(bool);

    impl GrabDevice for FakeDevice {
        fn grab(&mut self, on: bool) -> io::Result<()> {
            self.0 = on;
            Ok(())
        }

        fn key_state(&mut self) -> io::Result<KeyState> {
            Ok(KeyState::NONE)
        }

        fn drain(&mut self) -> io::Result<()> {
            Ok(())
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
    fn hotplug_adds_and_removes_readers_and_preserves_other_devices_held_keys() {
        let now = Instant::now();
        let mut readers = Readers::new(FakeOutput::default(), Some(vec![4]), Some(4));
        let resolver = inputd_core::Resolver::new(inputd_core::default_keymap());
        let inventory = discovery::parse(FIXTURE);
        let at = inventory
            .iter()
            .find(|d| d.node == "/dev/input/event3")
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
