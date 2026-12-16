// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::Serialize;

use crate::devices::owns_output;

pub const PROC_DEVICES: &str = "/proc/bus/input/devices";

#[derive(Debug)]
pub enum Selection {
    Keyboards,
    Name(String),
    Path(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Device {
    pub name: String,
    pub node: String,
    pub vendor: String,
    pub product: String,
    pub pointer: bool,
    #[serde(skip)]
    sysfs: String,
    #[serde(skip)]
    physical: String,
    #[serde(skip)]
    primary: bool,
    #[serde(skip)]
    has_keys: bool,
}

impl Device {
    fn virtual_device(&self) -> bool {
        // UHID-backed Bluetooth keyboards live under /devices/virtual/misc/uhid.
        self.sysfs.starts_with("/devices/virtual/input/")
    }

    fn keyboard(&self, inventory: &[Self]) -> bool {
        self.primary
            || !self.pointer
                && self.has_keys
                && (self.name.ends_with(" Keyboard")
                    || self.name.ends_with(" Consumer Control")
                    || !self.physical.is_empty()
                        && inventory.iter().any(|other| {
                            other.physical == self.physical && (other.primary || other.pointer)
                        }))
    }
}

fn event_node(token: &str) -> bool {
    token
        .strip_prefix("event")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

/// Kernel KEY bitmaps print the highest unsigned-long word first. The
/// existing evdev reader targets 64-bit Linux.
fn has_letters(bitmap: &str) -> bool {
    const LETTER_CODES: [u8; 26] = [
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, // Q–P
        30, 31, 32, 33, 34, 35, 36, 37, 38, // A–L
        44, 45, 46, 47, 48, 49, 50, // Z–M
    ];
    let low = bitmap.split_whitespace().next_back().unwrap_or_default();
    let bits = u64::from_str_radix(low, 16).unwrap_or(0);
    LETTER_CODES.iter().all(|code| bits & (1 << code) != 0)
}

pub fn parse(text: &str) -> Vec<Device> {
    text.split("\n\n")
        .filter_map(|block| {
            let field = |prefix| block.lines().find_map(|line| line.strip_prefix(prefix));
            let name = field("N: Name=")?.trim().trim_matches('"').to_owned();
            let handlers = field("H: Handlers=")?;
            let handler = |name| handlers.split_whitespace().any(|token| token == name);
            let node = handlers
                .split_whitespace()
                .find(|token| event_node(token))?;
            let id = field("I: ").unwrap_or_default();
            let id_value = |prefix| {
                id.split_whitespace()
                    .find_map(|word| word.strip_prefix(prefix))
                    .unwrap_or("0000")
                    .to_owned()
            };
            let bits = |prefix| {
                u64::from_str_radix(field(prefix).unwrap_or_default().trim(), 16).unwrap_or(0)
            };
            let phys = field("P: Phys=").unwrap_or_default();
            let physical = phys
                .rsplit_once("/input")
                .map_or(phys, |(parent, _)| parent);
            let ev_key = bits("B: EV=") & (1 << crate::grab::EV_KEY) != 0;
            let has_letters = ev_key && has_letters(field("B: KEY=").unwrap_or_default());
            let rel = bits("B: REL=");
            Some(Device {
                name,
                node: format!("/dev/input/{node}"),
                vendor: id_value("Vendor="),
                product: id_value("Product="),
                pointer: handlers
                    .split_whitespace()
                    .any(|token| token.starts_with("mouse"))
                    || rel & 3 == 3,
                sysfs: field("S: Sysfs=").unwrap_or_default().to_owned(),
                physical: physical.to_owned(),
                primary: has_letters || handler("kbd") && handler("leds"),
                has_keys: ev_key && handler("kbd"),
            })
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NodeIdentity {
    device: u64,
    inode: u64,
}

impl NodeIdentity {
    pub fn read(path: &str) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

pub struct Candidate {
    pub device: Device,
    pub identity: Option<NodeIdentity>,
    pub skipped: Option<SkipReason>,
    pub explicit: bool,
}

#[derive(PartialEq, Eq)]
pub enum SkipReason {
    Disabled,
    OwnOutput,
    Pointer,
    NotKeyboard,
    Virtual,
    NotSelected,
    EarlierName,
    Unavailable(String),
}

impl SkipReason {
    pub fn text(&self) -> &str {
        match self {
            Self::Disabled => "grabbing disabled",
            Self::OwnOutput => "inputd re-emitter",
            Self::Pointer => "pointer node",
            Self::NotKeyboard => "no keyboard capabilities",
            Self::Virtual => "virtual keyboard requires --grab-name or --grab",
            Self::NotSelected => "does not match selection",
            Self::EarlierName => "an earlier available keyboard node has this name",
            Self::Unavailable(reason) => reason,
        }
    }
}

/// Keep the order reported by the kernel for an exact name match.
pub fn candidates(
    inventory: &[Device],
    selection: Option<&Selection>,
    mut probe: impl FnMut(&str) -> io::Result<NodeIdentity>,
) -> Vec<Candidate> {
    let path_identity = match selection {
        Some(Selection::Path(path)) => probe(path).ok(),
        _ => None,
    };
    let mut matched_name = false;
    inventory
        .iter()
        .map(|device| {
            let identity = probe(&device.node);
            let explicit = match selection {
                Some(Selection::Name(name)) => *name == device.name,
                Some(Selection::Path(path)) => {
                    *path == device.node
                        || path_identity.is_some()
                            && identity.as_ref().ok() == path_identity.as_ref()
                }
                _ => false,
            };
            let skipped = match selection {
                None => Some(SkipReason::Disabled),
                Some(Selection::Path(_) | Selection::Name(_)) if !explicit => {
                    Some(SkipReason::NotSelected)
                }
                _ if owns_output(&device.name) => Some(SkipReason::OwnOutput),
                Some(Selection::Keyboards) if !device.keyboard(inventory) => {
                    Some(if device.pointer {
                        SkipReason::Pointer
                    } else {
                        SkipReason::NotKeyboard
                    })
                }
                Some(Selection::Name(_)) if !device.has_keys => Some(if device.pointer {
                    SkipReason::Pointer
                } else {
                    SkipReason::NotKeyboard
                }),
                Some(Selection::Keyboards) if device.virtual_device() => Some(SkipReason::Virtual),
                Some(Selection::Name(_)) if matched_name => Some(SkipReason::EarlierName),
                _ => match &identity {
                    Ok(_) => {
                        matched_name |= matches!(selection, Some(Selection::Name(_)));
                        None
                    }
                    Err(error) => Some(SkipReason::Unavailable(format!(
                        "node unavailable: {error}"
                    ))),
                },
            };
            Candidate {
                device: device.clone(),
                identity: identity.ok(),
                skipped,
                explicit,
            }
        })
        .collect()
}

#[derive(Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub active: bool,
    pub grabbed: Vec<Device>,
    pub skipped: Vec<Skipped>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(PartialEq, Eq, Serialize)]
pub struct Skipped {
    #[serde(flatten)]
    pub device: Device,
    pub reason: String,
}

/// Subscribe before the first scan. Watch /dev too, as devtmpfs may remove
/// and recreate /dev/input when the last input node goes away.
pub struct InputWatch {
    file: File,
    parent: libc::c_int,
}

impl InputWatch {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no pointers; a successful call returns a new owned fd.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the new fd has no other owner.
        let file = unsafe { File::from_raw_fd(fd) };
        // SAFETY: a live fd and a NUL-terminated path.
        let parent = unsafe {
            libc::inotify_add_watch(fd, c"/dev".as_ptr(), libc::IN_CREATE | libc::IN_MOVED_TO)
        };
        if parent < 0 {
            return Err(io::Error::last_os_error());
        }
        let watch = Self { file, parent };
        watch.watch_input()?;
        Ok(watch)
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    fn watch_input(&self) -> io::Result<()> {
        // SAFETY: a live fd and a NUL-terminated path.
        let result = unsafe {
            libc::inotify_add_watch(
                self.fd(),
                c"/dev/input".as_ptr(),
                libc::IN_CREATE
                    | libc::IN_DELETE
                    | libc::IN_MOVED_TO
                    | libc::IN_MOVED_FROM
                    | libc::IN_ATTRIB
                    | libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF
                    | libc::IN_ONLYDIR,
            )
        };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn changed(&mut self) -> io::Result<bool> {
        let mut changed = false;
        let mut buffer = [0u8; 4096];
        let header = std::mem::size_of::<libc::inotify_event>();
        loop {
            match self.file.read(&mut buffer) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => {
                    let mut events = &buffer[..n];
                    while events.len() >= header {
                        // SAFETY: inotify returned a full header, which may be unaligned.
                        let event = unsafe {
                            events
                                .as_ptr()
                                .cast::<libc::inotify_event>()
                                .read_unaligned()
                        };
                        let end = header + event.len as usize;
                        let name = events[header..end]
                            .split(|&b| b == 0)
                            .next()
                            .unwrap_or_default();
                        events = &events[end..];
                        changed |= if event.wd == self.parent {
                            name == b"input"
                        } else {
                            name.is_empty() || std::str::from_utf8(name).is_ok_and(event_node)
                        };
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        if changed {
            self.watch_input()?;
        }
        Ok(changed)
    }
}

pub fn scan() -> io::Result<Vec<Device>> {
    fs::read_to_string(Path::new(PROC_DEVICES)).map(|text| parse(&text))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::devices::{PASSTHROUGH_PREFIX, VIRTUAL_KEYBOARD};

    pub const FIXTURE: &str = include_str!("../tests/fixtures/proc-devices.txt");

    pub fn fake_node(node: &str) -> io::Result<NodeIdentity> {
        Ok(NodeIdentity {
            device: 1,
            inode: node.rsplit_once("event").unwrap().1.parse().unwrap(),
        })
    }

    pub fn replacement_node(node: &str) -> io::Result<NodeIdentity> {
        fake_node(node).map(|old| NodeIdentity {
            inode: old.inode + 100,
            ..old
        })
    }

    fn selected(inventory: &[Device], selection: Selection) -> Vec<String> {
        candidates(inventory, Some(&selection), fake_node)
            .into_iter()
            .filter(|item| item.skipped.is_none())
            .map(|item| item.device.node)
            .collect()
    }

    #[test]
    fn keyboard_selection_keeps_composite_bindings_and_leaves_pointer_nodes_alone() {
        let devices = parse(FIXTURE);
        assert_eq!(devices[0].name, "USB OPTICAL MOUSE ");
        assert!(devices[0].pointer);
        assert_eq!(devices[2].vendor, "05ac");
        assert_eq!(devices[2].product, "024f");
        assert_eq!(
            selected(&devices, Selection::Keyboards),
            [
                "/dev/input/event15",
                "/dev/input/event4",
                "/dev/input/event5",
                "/dev/input/event1",
                "/dev/input/event22",
                "/dev/input/event23"
            ]
        );
        assert!(
            devices[1].primary,
            "desk4 mouse keyboard advertises letter keys"
        );

        assert_eq!(
            selected(&devices, Selection::Name("keyd virtual keyboard".into())),
            ["/dev/input/event19"]
        );
        assert!(selected(&devices, Selection::Name(VIRTUAL_KEYBOARD.into())).is_empty());
        assert!(selected(&devices, Selection::Path("/dev/input/event16".into())).is_empty());
        for node in [
            "/dev/input/event1",
            "/dev/input/event19",
            "/dev/input/event0",
        ] {
            assert_eq!(selected(&devices, Selection::Path(node.into())), [node]);
        }
        assert_eq!(
            selected(
                &devices,
                Selection::Name("USB OPTICAL MOUSE  Keyboard".into())
            ),
            ["/dev/input/event15"]
        );
    }

    #[test]
    fn flow84_name_selects_first_keyboard_and_reports_other_exact_matches() {
        let name = "Compx Flow84@Lofree";
        let selection = Selection::Name(name.into());
        let mut devices: Vec<_> = parse(FIXTURE)
            .into_iter()
            .filter(|device| device.name == name)
            .collect();
        assert_eq!(
            selected(&devices, Selection::Name(name.into())),
            ["/dev/input/event4"]
        );
        devices.rotate_right(1);
        let named = candidates(&devices, Some(&selection), fake_node);
        assert!(named.iter().all(|item| item.explicit));
        assert_eq!(named[0].device.node, "/dev/input/event6");
        assert!(matches!(named[0].skipped, Some(SkipReason::Pointer)));
        assert_eq!(named[1].device.node, "/dev/input/event4");
        assert!(named[1].skipped.is_none());
        assert_eq!(named[2].device.node, "/dev/input/event5");
        assert!(matches!(named[2].skipped, Some(SkipReason::EarlierName)));
        assert_eq!(
            selected(&devices, Selection::Path("/dev/input/event6".into())),
            ["/dev/input/event6"]
        );
    }

    #[test]
    fn virtual_pointer_and_passthrough_are_refused_for_all_selectors() {
        let mut devices = parse(FIXTURE);
        let mut output = devices[1].clone();
        output.node = "/dev/input/event42".into();
        devices.push(output);
        for name in [
            "inputd virtual pointer".to_owned(),
            format!("{PASSTHROUGH_PREFIX}Keyboard"),
        ] {
            devices.last_mut().unwrap().name = name.clone();
            for selection in [
                Selection::Keyboards,
                Selection::Name(name),
                Selection::Path("/dev/input/event42".into()),
            ] {
                let roster = candidates(&devices, Some(&selection), fake_node);
                assert!(matches!(
                    roster.last().unwrap().skipped,
                    Some(SkipReason::OwnOutput)
                ));
            }
        }
    }

    #[test]
    fn a_full_keyboard_with_pointer_axes_is_selected() {
        let mut devices = parse(FIXTURE);
        devices[1].pointer = true;
        assert!(
            selected(&devices, Selection::Keyboards).contains(&"/dev/input/event15".to_owned())
        );
    }

    #[test]
    fn exact_name_selects_a_virtual_kbd_with_no_letter_keys() {
        let inventory = parse(concat!(
            "N: Name=\"Virtual macros\"\n",
            "S: Sysfs=/devices/virtual/input/input41\n",
            "H: Handlers=kbd event41\n",
            "B: EV=3\n",
            "B: KEY=4000000000000000\n"
        ));
        assert!(!inventory[0].keyboard(&inventory));
        assert_eq!(
            selected(&inventory, Selection::Name("Virtual macros".into())),
            ["/dev/input/event41"]
        );
    }
}
