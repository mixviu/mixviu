// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{Slot, VERSION};
use std::{
    fs::File,
    io,
    os::fd::AsRawFd,
    ptr::{self, NonNull},
    sync::atomic::{AtomicU64, Ordering::*},
};

pub const SLOT_COUNT: usize = 3;
const HEADER_BYTES: usize = 4096;
const MAX_SLOT_BYTES: usize = 8192 * 4320 * 3 / 2;
const MAGIC: u64 = u64::from_ne_bytes(*b"AVPLAY\0\0");
const READING: u64 = 1 << 63;

/// A page-aligned header, then three tightly packed Y, U, V 8-bit slots.
/// Chroma dimensions round up independently for odd-sized pictures.
#[derive(Clone, Copy)]
pub struct Layout {
    slot_bytes: usize,
}

impl Layout {
    pub fn picture_bytes(width: u32, height: u32) -> io::Result<usize> {
        if width == 0 || height == 0 || width > 8192 || height > 4320 {
            return Err(invalid("picture dimensions outside 8192 x 4320 limit"));
        }
        let (w, h) = (width as usize, height as usize);
        Ok(w * h + 2 * w.div_ceil(2) * h.div_ceil(2))
    }

    pub fn new(slot_bytes: usize) -> io::Result<Self> {
        if !(1..=MAX_SLOT_BYTES).contains(&slot_bytes) {
            return Err(invalid("invalid picture slot capacity"));
        }
        Ok(Self { slot_bytes })
    }

    pub fn slot_bytes(self) -> usize {
        self.slot_bytes
    }

    pub fn file_bytes(self) -> usize {
        HEADER_BYTES + SLOT_COUNT * self.slot_bytes
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Position {
    pub position_ns: u64,
    pub monotonic_ns: u64,
    pub playing: bool,
}

#[repr(C)]
struct SlotHeader {
    owner: AtomicU64,
    bytes: AtomicU64,
}

#[repr(C)]
struct Header {
    magic: AtomicU64,
    version: AtomicU64,
    header_bytes: AtomicU64,
    slot_bytes: AtomicU64,
    slot_count: AtomicU64,
    sequence: AtomicU64,
    position_ns: AtomicU64,
    monotonic_ns: AtomicU64,
    rate: AtomicU64,
    slots: [SlotHeader; SLOT_COUNT],
}

const _: () = assert!(size_of::<Header>() <= HEADER_BYTES);

struct Mapping {
    base: NonNull<u8>,
    len: usize,
}

impl Mapping {
    unsafe fn map(file: &File, len: usize) -> io::Result<Self> {
        // SAFETY: caller keeps file length and contents under protocol control.
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            base: NonNull::new(base.cast()).expect("Linux mmap returned null"),
            len,
        })
    }

    fn header(&self) -> &Header {
        // SAFETY: header fits the mapping, mmap is page-aligned, and all
        // fields are atomics with no invalid bit patterns.
        unsafe { &*self.base.cast::<Header>().as_ptr() }
    }

    fn picture(&self, layout: Layout, index: usize) -> *mut u8 {
        debug_assert!(index < SLOT_COUNT && layout.file_bytes() <= self.len);
        // SAFETY: callers obtain indices from the checked slot array.
        unsafe {
            self.base
                .as_ptr()
                .add(HEADER_BYTES + index * layout.slot_bytes)
        }
    }

    unsafe fn open(file: &File) -> io::Result<(Self, Layout)> {
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| invalid("picture memory file too large"))?;
        if !(HEADER_BYTES..=HEADER_BYTES + SLOT_COUNT * MAX_SLOT_BYTES).contains(&len) {
            return Err(invalid("invalid picture memory file size"));
        }
        // SAFETY: inherited from open's caller.
        let mapping = unsafe { Self::map(file, len)? };
        let header = mapping.header();
        if header.magic.load(Acquire) != MAGIC
            || header.version.load(Relaxed) != u64::from(VERSION)
            || header.header_bytes.load(Relaxed) != HEADER_BYTES as u64
            || header.slot_count.load(Relaxed) != SLOT_COUNT as u64
        {
            return Err(invalid("unsupported picture memory header"));
        }
        let capacity = usize::try_from(header.slot_bytes.load(Relaxed))
            .map_err(|_| invalid("invalid picture slot capacity"))?;
        let layout = Layout::new(capacity)?;
        if layout.file_bytes() != len {
            return Err(invalid(
                "picture slot layout does not match memory file size",
            ));
        }
        Ok((mapping, layout))
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this object owns this mapping.
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}

pub struct PictureReader {
    mapping: Mapping,
    layout: Layout,
}

// SAFETY: `Mapping` owns an immutable mmap region whose header fields are
// atomics and whose slot payload reads are bracketed by an atomic
// compare_exchange (`READING` bit). `PictureReader` never exposes unsynchronised
// mutable references into the mapping, so it is safe to send and share across
// threads (e.g. background frame reader + paint/Mix position reader).
unsafe impl Send for PictureReader {}
unsafe impl Sync for PictureReader {}

impl PictureReader {
    /// Initialise the memory file before inheriting it into the helper.
    ///
    /// # Safety
    /// The caller has exclusive access during creation. Until both mappings
    /// are gone, nobody may resize this file or edit it outside the protocol.
    pub unsafe fn create(file: &File, layout: Layout) -> io::Result<Self> {
        file.set_len(layout.file_bytes() as u64)?;
        // SAFETY: the caller controls the file during and after creation.
        let mapping = unsafe { Mapping::map(file, layout.file_bytes())? };
        let header = Header {
            magic: AtomicU64::new(0),
            version: AtomicU64::new(u64::from(VERSION)),
            header_bytes: AtomicU64::new(HEADER_BYTES as u64),
            slot_bytes: AtomicU64::new(layout.slot_bytes as u64),
            slot_count: AtomicU64::new(SLOT_COUNT as u64),
            sequence: AtomicU64::new(0),
            position_ns: AtomicU64::new(0),
            monotonic_ns: AtomicU64::new(0),
            rate: AtomicU64::new(0),
            slots: std::array::from_fn(|_| SlotHeader {
                owner: AtomicU64::new(0),
                bytes: AtomicU64::new(0),
            }),
        };
        // SAFETY: no other process is using the mmap yet.
        unsafe { ptr::write(mapping.base.cast::<Header>().as_ptr(), header) };
        mapping.header().magic.store(MAGIC, Release);
        Ok(Self { mapping, layout })
    }

    /// Copy a published slot. Send its Release only after copying.
    pub fn copy(&self, slot: Slot, destination: &mut [u8]) -> io::Result<()> {
        let index = usize::from(slot.slot);
        let meta = slot_header(&self.mapping, slot)?;
        meta.owner
            .compare_exchange(slot.serial, slot.serial | READING, AcqRel, Relaxed)
            .map_err(|_| invalid("picture slot is not published"))?;
        let bytes = destination.len();
        let result = if bytes > self.layout.slot_bytes || bytes as u64 != meta.bytes.load(Relaxed) {
            Err(invalid("incorrect picture byte count"))
        } else {
            // SAFETY: this reader owns the slot and checked the copy length.
            unsafe {
                ptr::copy_nonoverlapping(
                    self.mapping.picture(self.layout, index),
                    destination.as_mut_ptr(),
                    bytes,
                );
            }
            Ok(())
        };
        meta.owner.store(slot.serial, Release);
        result
    }

    /// A dead or preempted writer may leave an odd sequence. Keep the last
    /// snapshot if a fresh one isn't available.
    pub fn position(&self) -> Option<Position> {
        let header = self.mapping.header();
        for _ in 0..8 {
            let sequence = header.sequence.load(SeqCst);
            if sequence % 2 == 0 {
                let position = Position {
                    position_ns: header.position_ns.load(SeqCst),
                    monotonic_ns: header.monotonic_ns.load(SeqCst),
                    playing: header.rate.load(SeqCst) == 1,
                };
                if sequence == header.sequence.load(SeqCst) {
                    return Some(position);
                }
            }
        }
        None
    }
}

pub struct PictureWriter {
    mapping: Mapping,
    layout: Layout,
    serial: u64,
}

impl PictureWriter {
    /// # Safety
    /// The file is under protocol control, is never resized after creation,
    /// and has only one writer for its lifetime.
    pub unsafe fn open(file: &File) -> io::Result<Self> {
        // SAFETY: inherited from the caller.
        let (mapping, layout) = unsafe { Mapping::open(file)? };
        let writer = Self {
            mapping,
            layout,
            serial: 0,
        };
        // SAFETY: sysconf reads the host page size and takes no pointers.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = usize::try_from(page)
            .ok()
            .filter(|page| *page > 0 && HEADER_BYTES.is_multiple_of(*page))
            .unwrap_or(HEADER_BYTES);
        for offset in (HEADER_BYTES..writer.mapping.len).step_by(page) {
            // SAFETY: no picture has been published yet; each offset is in bounds.
            unsafe { writer.mapping.base.as_ptr().add(offset).write_volatile(0) };
        }
        Ok(writer)
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Publish a picture, or drop it immediately when all slots are held.
    pub fn publish(&mut self, planes: [&[u8]; 3]) -> io::Result<Option<Slot>> {
        let bytes = planes
            .into_iter()
            .try_fold(0usize, |sum, plane| sum.checked_add(plane.len()))
            .filter(|&bytes| bytes > 0 && bytes <= self.layout.slot_bytes)
            .ok_or_else(|| invalid("picture does not fit its slot"))?;
        let Some((index, meta)) = self
            .mapping
            .header()
            .slots
            .iter()
            .enumerate()
            .find(|(_, meta)| meta.owner.load(Acquire) == 0)
        else {
            return Ok(None);
        };
        self.serial += 1;
        if self.serial >= READING {
            return Err(invalid("picture serial exhausted"));
        }
        let mut destination = self.mapping.picture(self.layout, index);
        for plane in planes {
            // SAFETY: the single writer owns this free slot and checked total length.
            unsafe {
                ptr::copy_nonoverlapping(plane.as_ptr(), destination, plane.len());
                destination = destination.add(plane.len());
            }
        }
        meta.bytes.store(bytes as u64, Relaxed);
        meta.owner.store(self.serial, Release);
        Ok(Some(Slot {
            slot: index as u8,
            serial: self.serial,
        }))
    }

    pub fn release(&mut self, slot: Slot) -> io::Result<()> {
        slot_header(&self.mapping, slot)?
            .owner
            .compare_exchange(slot.serial, 0, AcqRel, Relaxed)
            .map_err(|_| invalid("picture slot cannot be released"))?;
        Ok(())
    }

    pub fn set_position(&mut self, position: Position) {
        let header = self.mapping.header();
        // A single writer brackets atomic fields with an odd/even sequence.
        // Sequential consistency orders both reader checks around the data.
        header.sequence.fetch_add(1, SeqCst);
        header.position_ns.store(position.position_ns, SeqCst);
        header.monotonic_ns.store(position.monotonic_ns, SeqCst);
        header.rate.store(u64::from(position.playing), SeqCst);
        header.sequence.fetch_add(1, SeqCst);
    }
}

fn slot_header(mapping: &Mapping, slot: Slot) -> io::Result<&SlotHeader> {
    if !(1..READING).contains(&slot.serial) {
        return Err(invalid("invalid picture serial"));
    }
    mapping
        .header()
        .slots
        .get(usize::from(slot.slot))
        .ok_or_else(|| invalid("invalid picture slot"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
