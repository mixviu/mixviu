// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The real devices behind the [`crate::grab`] traits: an evdev keyboard,
//! the uinput re-emitter, and the sysfs attribute naming the active VT.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::Path;

use crate::grab::{
    Console, EV_ABS, EV_KEY, EV_MSC, EV_REL, EV_SYN, Emit, GrabDevice, KEY_BITS_LEN, KeyState,
    is_button,
};

/// The highest key code (`KEY_MAX`).
pub const KEY_MAX: u16 = 0x2ff;

/// One `struct input_event` on 64-bit Linux: a timeval (two i64), type,
/// code and value.
pub const EVENT_SIZE: usize = 24;

/// Where the kernel names the active VT (`tty4`), with `sysfs_notify` on
/// every switch.
pub const CONSOLE_ACTIVE: &str = "/sys/class/tty/tty0/active";

// ioctl numbers, asm-generic encoding. EVIOCGRAB = _IOW('E', 0x90, int);
// EVIOCGKEY(96) = _IOC(_IOC_READ, 'E', 0x18, 96); UI_DEV_SETUP =
// _IOW('U', 3, struct uinput_setup) (92 bytes); UI_SET_*BIT = _IOW('U',
// 100..102, int).
const EVIOCGRAB: libc::c_ulong = 0x4004_4590;
const EVIOCGKEY: libc::c_ulong = 0x8000_4518 | ((KEY_BITS_LEN as libc::c_ulong) << 16);
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_SET_MSCBIT: libc::c_ulong = 0x4004_5568;
const UI_SET_PROPBIT: libc::c_ulong = 0x4004_556e;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_ABS_SETUP: libc::c_ulong = 0x401c_5504;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

const BUS_USB: u16 = 0x03;
pub const VIRTUAL_KEYBOARD: &str = "inputd virtual keyboard";
const VIRTUAL_POINTER: &str = "inputd virtual pointer";
pub const PASSTHROUGH_PREFIX: &str = "inputd passthrough ";

pub fn owns_output(name: &str) -> bool {
    matches!(name, VIRTUAL_KEYBOARD | VIRTUAL_POINTER) || name.starts_with(PASSTHROUGH_PREFIX)
}

fn evdev_read_ioctl(number: u16, size: usize) -> libc::c_ulong {
    0x8000_4500 | libc::c_ulong::from(number) | ((size as libc::c_ulong) << 16)
}

fn check(ret: libc::c_int) -> io::Result<()> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Decode one raw event into `(type, code, value)`.
pub fn decode(event: &[u8; EVENT_SIZE]) -> (u16, u16, i32) {
    (
        u16::from_ne_bytes([event[16], event[17]]),
        u16::from_ne_bytes([event[18], event[19]]),
        i32::from_ne_bytes([event[20], event[21], event[22], event[23]]),
    )
}

/// Encode `(type, code, value)` with a zero timestamp; the kernel stamps
/// uinput events itself.
pub fn encode(kind: u16, code: u16, value: i32) -> [u8; EVENT_SIZE] {
    let mut event = [0u8; EVENT_SIZE];
    event[16..18].copy_from_slice(&kind.to_ne_bytes());
    event[18..20].copy_from_slice(&code.to_ne_bytes());
    event[20..24].copy_from_slice(&value.to_ne_bytes());
    event
}

/// An evdev keyboard node, opened non-blocking.
pub struct EvdevDevice {
    file: File,
    name: String,
    path: String,
}

impl EvdevDevice {
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        let mut name = [0u8; 256];
        // SAFETY: EVIOCGNAME writes at most the encoded length into this buffer.
        check(unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                evdev_read_ioctl(0x06, name.len()),
                name.as_mut_ptr(),
            )
        })?;
        let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        Ok(Self {
            file,
            name: String::from_utf8_lossy(&name[..len]).into_owned(),
            path: path.to_owned(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    fn bits(&self, number: u16) -> io::Result<u64> {
        let mut bits = 0u64;
        // SAFETY: EVIOCGBIT and EVIOCGPROP write at most the encoded length.
        check(unsafe {
            libc::ioctl(
                self.fd(),
                evdev_read_ioctl(number, size_of::<u64>()),
                &mut bits as *mut u64,
            )
        })?;
        Ok(bits)
    }

    fn abs_info(&self, code: u16) -> io::Result<AbsInfo> {
        let mut info = AbsInfo::default();
        // SAFETY: EVIOCGABS writes a struct input_absinfo into this buffer.
        check(unsafe {
            libc::ioctl(
                self.fd(),
                evdev_read_ioctl(0x40 + code, size_of::<AbsInfo>()),
                &mut info as *mut AbsInfo,
            )
        })?;
        Ok(info)
    }

    fn key_capabilities(&self) -> io::Result<KeyState> {
        let mut keys = KeyState::NONE;
        // SAFETY: EVIOCGBIT(EV_KEY) writes at most the encoded length.
        check(unsafe {
            libc::ioctl(
                self.fd(),
                evdev_read_ioctl(0x20 + EV_KEY, keys.0.len()),
                keys.0.as_mut_ptr(),
            )
        })?;
        Ok(keys)
    }

    /// Every event readable now (empty when none is).
    pub fn read_events(&mut self) -> io::Result<Vec<(u16, u16, i32)>> {
        let mut events = Vec::new();
        let mut buffer = [0u8; EVENT_SIZE * 64];
        loop {
            match self.file.read(&mut buffer) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => {
                    for chunk in buffer[..n].chunks_exact(EVENT_SIZE) {
                        events.push(decode(chunk.try_into().expect("event-sized chunk")));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(events),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl GrabDevice for EvdevDevice {
    fn label(&self) -> &str {
        &self.path
    }

    fn grab(&mut self, on: bool) -> io::Result<()> {
        // Confirm against the open fd as eventN can be reused after a scan.
        if on && owns_output(&self.name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "inputd re-emitter",
            ));
        }
        // SAFETY: an int argument to an ioctl on an fd this struct owns.
        check(unsafe { libc::ioctl(self.fd(), EVIOCGRAB, libc::c_int::from(on)) })
    }

    fn key_state(&mut self) -> io::Result<KeyState> {
        let mut bits = [0u8; KEY_BITS_LEN];
        // SAFETY: EVIOCGKEY writes at most KEY_BITS_LEN bytes, the size
        // encoded in the request, into this caller-owned buffer.
        check(unsafe { libc::ioctl(self.fd(), EVIOCGKEY, bits.as_mut_ptr()) })?;
        Ok(KeyState(bits))
    }

    fn drain(&mut self) -> io::Result<()> {
        self.read_events().map(drop)
    }

    fn open_passthrough(&self) -> io::Result<Option<Box<dyn Emit>>> {
        let rel = self.bits(0x20 + EV_REL)?;
        let abs = self.bits(0x20 + EV_ABS)?;
        if rel | abs == 0 {
            return Ok(None);
        }
        let create = || -> io::Result<Option<Box<dyn Emit>>> {
            let abs = bit_codes(abs)
                .map(|code| self.abs_info(code).map(|info| (code, info)))
                .collect::<io::Result<Vec<_>>>()?;
            PassthroughConfig::build(
                &self.name,
                rel,
                abs,
                self.bits(0x20 + EV_MSC)?,
                self.bits(0x09)?,
                self.key_capabilities()?,
            )
            .map(|config| {
                UinputDevice::create(&config.name, 3, |fd| config.configure(fd))
                    .map(|device| Box::new(device) as Box<dyn Emit>)
            })
            .transpose()
        };
        create().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "cannot set up companion for {} with axes: {error}",
                    self.name
                ),
            )
        })
    }
}

#[repr(C)]
#[derive(Default, Debug, PartialEq, Eq)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct AbsSetup {
    code: u16,
    padding: u16,
    info: AbsInfo,
}

pub(crate) struct PassthroughConfig {
    name: String,
    rel: u64,
    msc: u64,
    props: u64,
    abs: Vec<AbsSetup>,
    pub(crate) buttons: Vec<u16>,
}

fn bit_codes(bits: u64) -> impl Iterator<Item = u16> {
    (0..64).filter(move |&code| bits & (1 << code) != 0)
}

impl PassthroughConfig {
    fn build(
        original_name: &str,
        rel: u64,
        abs: Vec<(u16, AbsInfo)>,
        msc: u64,
        props: u64,
        keys: KeyState,
    ) -> Option<Self> {
        if rel == 0 && abs.is_empty() {
            return None;
        }
        Some(Self {
            name: format!("{PASSTHROUGH_PREFIX}{original_name}"),
            rel,
            msc,
            props,
            abs: abs
                .into_iter()
                .map(|(code, info)| AbsSetup {
                    code,
                    padding: 0,
                    info,
                })
                .collect(),
            buttons: keys
                .down_codes()
                .into_iter()
                .filter(|&code| is_button(code))
                .collect(),
        })
    }

    fn configure(&self, fd: RawFd) -> io::Result<()> {
        for (kind, request, bits) in [
            (EV_REL, UI_SET_RELBIT, self.rel),
            (EV_MSC, UI_SET_MSCBIT, self.msc),
        ] {
            if bits != 0 {
                set_uinput_bit(fd, UI_SET_EVBIT, kind)?;
                for code in bit_codes(bits) {
                    set_uinput_bit(fd, request, code)?;
                }
            }
        }
        if !self.abs.is_empty() {
            set_uinput_bit(fd, UI_SET_EVBIT, EV_ABS)?;
            for axis in &self.abs {
                // SAFETY: UI_ABS_SETUP reads this struct uinput_abs_setup.
                check(unsafe { libc::ioctl(fd, UI_ABS_SETUP, axis as *const AbsSetup) })?;
            }
        }
        if !self.buttons.is_empty() {
            set_uinput_bit(fd, UI_SET_EVBIT, EV_KEY)?;
            for &code in &self.buttons {
                set_uinput_bit(fd, UI_SET_KEYBIT, code)?;
            }
        }
        for prop in bit_codes(self.props) {
            set_uinput_bit(fd, UI_SET_PROPBIT, prop)?;
        }
        Ok(())
    }
}

fn set_uinput_bit(fd: RawFd, request: libc::c_ulong, code: u16) -> io::Result<()> {
    // SAFETY: all UI_SET_*BIT requests take an int on a live uinput fd.
    check(unsafe { libc::ioctl(fd, request, libc::c_int::from(code)) })
}

/// An owned uinput device, destroyed on drop (and by the kernel when the
/// process exits, which also releases every key it holds).
pub struct UinputDevice {
    file: File,
}

impl UinputDevice {
    /// The re-emitter for the grab path: every key code.
    pub fn keyboard() -> io::Result<Self> {
        Self::key_output(VIRTUAL_KEYBOARD, 1, &[])
    }

    /// The injector for `input.key` and `input.pointer.*`: keys, buttons
    /// and relative axes.
    pub fn pointer() -> io::Result<Self> {
        const REL_X: u16 = 0x00;
        const REL_Y: u16 = 0x01;
        const REL_HWHEEL: u16 = 0x06;
        const REL_WHEEL: u16 = 0x08;
        Self::key_output(VIRTUAL_POINTER, 2, &[REL_X, REL_Y, REL_WHEEL, REL_HWHEEL])
    }

    fn key_output(name: &str, product: u16, axes: &[u16]) -> io::Result<Self> {
        Self::create(name, product, |fd| {
            set_uinput_bit(fd, UI_SET_EVBIT, EV_KEY)?;
            for code in 0..=KEY_MAX {
                set_uinput_bit(fd, UI_SET_KEYBIT, code)?;
            }
            if !axes.is_empty() {
                set_uinput_bit(fd, UI_SET_EVBIT, EV_REL)?;
                for &code in axes {
                    set_uinput_bit(fd, UI_SET_RELBIT, code)?;
                }
            }
            Ok(())
        })
    }

    fn create(
        name: &str,
        product: u16,
        configure: impl FnOnce(RawFd) -> io::Result<()>,
    ) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        let mut setup = UinputSetup {
            id: InputId {
                bustype: BUS_USB,
                vendor: 0x1d5b,
                product,
                version: 1,
            },
            name: [0u8; 80],
            ff_effects_max: 0,
        };
        let len = name.floor_char_boundary(setup.name.len() - 1);
        setup.name[..len].copy_from_slice(&name.as_bytes()[..len]);
        set_uinput_bit(fd, UI_SET_EVBIT, EV_SYN)?;
        configure(fd)?;
        // SAFETY: a live uinput fd and a pointer to struct uinput_setup.
        unsafe {
            check(libc::ioctl(
                fd,
                UI_DEV_SETUP,
                &setup as *const UinputSetup as *const libc::c_void,
            ))?;
            check(libc::ioctl(fd, UI_DEV_CREATE))?;
        }
        Ok(Self { file })
    }

    #[cfg(test)]
    pub fn with_test_file(file: File) -> Self {
        Self { file }
    }

    pub fn write_event(&mut self, event: &[u8; EVENT_SIZE]) -> io::Result<()> {
        self.file.write_all(event)
    }
}

impl Emit for UinputDevice {
    fn emit(&mut self, kind: u16, code: u16, value: i32) -> io::Result<()> {
        self.write_event(&encode(kind, code, value))
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        // SAFETY: a no-argument ioctl on an fd we own; best effort, the fd
        // close removes the device anyway.
        unsafe {
            libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

/// The active-VT attribute. The caller polls [`SysfsConsole::fd`] for
/// `POLLPRI | POLLERR` and calls [`Console::active`] on every wake, which
/// re-reads from the start (and re-arms the notification).
pub struct SysfsConsole {
    file: File,
}

impl SysfsConsole {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self { file })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl Console for SysfsConsole {
    fn active(&mut self) -> io::Result<Option<u16>> {
        self.file.rewind()?;
        let mut text = String::new();
        self.file.read_to_string(&mut text)?;
        Ok(parse_active(&text))
    }
}

/// `tty4\n` -> 4. Anything else (a serial console, an empty read) -> None.
pub fn parse_active(text: &str) -> Option<u16> {
    let number = text.trim().strip_prefix("tty")?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().filter(|&vt| vt > 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::discovery::tests::FIXTURE;

    pub(crate) fn fixture_config(node: &str) -> Option<PassthroughConfig> {
        let handler = node.rsplit('/').next().unwrap();
        let block = FIXTURE
            .split("\n\n")
            .find(|block| {
                block.lines().any(|line| {
                    line.starts_with("H: Handlers=")
                        && line.split_whitespace().any(|word| word == handler)
                })
            })
            .unwrap();
        let field = |prefix| block.lines().find_map(|line| line.strip_prefix(prefix));
        let bits = |prefix| field(prefix).map_or(0, |hex| u64::from_str_radix(hex, 16).unwrap());
        let mut keys = KeyState::NONE;
        let words = field("B: KEY=")
            .unwrap_or_default()
            .split_whitespace()
            .rev();
        for (word, bytes) in words.zip(keys.0.chunks_exact_mut(8)) {
            bytes.copy_from_slice(&u64::from_str_radix(word, 16).unwrap().to_le_bytes());
        }
        PassthroughConfig::build(
            field("N: Name=").unwrap().trim_matches('"'),
            bits("B: REL="),
            bit_codes(bits("B: ABS="))
                .map(|code| {
                    (
                        code,
                        AbsInfo {
                            value: 3,
                            minimum: -5,
                            maximum: 127,
                            fuzz: 2,
                            flat: 1,
                            resolution: i32::from(code),
                        },
                    )
                })
                .collect(),
            bits("B: MSC="),
            bits("B: PROP="),
            keys,
        )
    }

    #[test]
    fn passthrough_config_mirrors_the_desk4_composite_capabilities() {
        let mouse = fixture_config("/dev/input/event15").unwrap();
        let flow = fixture_config("/dev/input/event5").unwrap();
        assert_eq!(mouse.name, "inputd passthrough USB OPTICAL MOUSE  Keyboard");
        assert_eq!(flow.name, "inputd passthrough Compx Flow84@Lofree");
        for config in [&mouse, &flow] {
            assert_eq!(config.rel, 1 << 6 | 1 << 12);
            assert_eq!(config.msc, 1 << 4);
            assert_eq!(config.props, 0);
            assert_eq!(config.buttons, [0x100]);
        }
        assert_eq!(
            fixture_config("/dev/input/event7").unwrap().buttons,
            [0x110, 0x111, 0x112, 0x113, 0x114]
        );
        assert_eq!(
            mouse.abs.iter().map(|axis| axis.code).collect::<Vec<_>>(),
            [32]
        );
        assert_eq!(
            flow.abs.iter().map(|axis| axis.code).collect::<Vec<_>>(),
            [32, 40]
        );
        assert_eq!(
            mouse.abs[0].info,
            AbsInfo {
                value: 3,
                minimum: -5,
                maximum: 127,
                fuzz: 2,
                flat: 1,
                resolution: 32
            }
        );
        let caps = PassthroughConfig::build(
            "relative pointer",
            1,
            vec![],
            0,
            (1 << 2) | (1 << 4),
            KeyState::NONE,
        )
        .unwrap();
        assert_eq!(bit_codes(caps.props).collect::<Vec<_>>(), [2, 4]);
    }

    #[test]
    fn desk4_keyboards_with_only_scan_codes_need_no_companion() {
        for node in ["/dev/input/event1", "/dev/input/event4"] {
            assert!(fixture_config(node).is_none(), "{node}");
        }
    }

    #[test]
    fn events_encode_and_decode() {
        let event = encode(EV_KEY, 106, -3);
        assert_eq!(&event[..16], &[0; 16]);
        assert_eq!(decode(&event), (EV_KEY, 106, -3));
    }

    #[test]
    fn ioctl_numbers_match_the_kernel_encoding() {
        // _IOC(dir, type, nr, size) = dir<<30 | size<<16 | type<<8 | nr.
        let ioc = |dir: u64, kind: u8, nr: u8, size: u64| {
            (dir << 30 | size << 16 | u64::from(kind) << 8 | u64::from(nr)) as libc::c_ulong
        };
        assert_eq!(EVIOCGRAB, ioc(1, b'E', 0x90, 4));
        assert_eq!(EVIOCGKEY, ioc(2, b'E', 0x18, 96));
        assert_eq!(
            UI_DEV_SETUP,
            ioc(1, b'U', 3, std::mem::size_of::<UinputSetup>() as u64)
        );
        assert_eq!(UI_SET_EVBIT, ioc(1, b'U', 100, 4));
        assert_eq!(UI_SET_KEYBIT, ioc(1, b'U', 101, 4));
        assert_eq!(UI_SET_RELBIT, ioc(1, b'U', 102, 4));
        assert_eq!(UI_SET_MSCBIT, ioc(1, b'U', 104, 4));
        assert_eq!(UI_SET_PROPBIT, ioc(1, b'U', 110, 4));
        assert_eq!(UI_ABS_SETUP, ioc(1, b'U', 4, size_of::<AbsSetup>() as u64));
        assert_eq!(
            evdev_read_ioctl(0x40 + 32, size_of::<AbsInfo>()),
            ioc(2, b'E', 0x40 + 32, 24)
        );
        assert_eq!(evdev_read_ioctl(0x20 + EV_REL, 8), ioc(2, b'E', 0x22, 8));
    }

    #[test]
    fn active_console_text_parses() {
        assert_eq!(parse_active("tty4\n"), Some(4));
        assert_eq!(parse_active("tty12"), Some(12));
        for bad in ["", "\n", "tty", "tty0", "ttyS0", "tty-1", "pts/3", "4"] {
            assert_eq!(parse_active(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_console_is_re_read_from_the_start_on_each_wake() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("active");
        std::fs::write(&path, "tty1\n").unwrap();
        let mut console = SysfsConsole::open(&path).unwrap();
        assert_eq!(console.active().unwrap(), Some(1));
        // Same open file: the next read must start at offset 0 again.
        std::fs::write(&path, "tty4\n").unwrap();
        assert_eq!(console.active().unwrap(), Some(4));
        assert_eq!(console.active().unwrap(), Some(4));
    }
}
