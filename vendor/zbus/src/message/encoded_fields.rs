// MixViu patch, not upstream code: see PATCHES.md (RUSTSEC-2026-0724).

use std::ops::Range;

use zvariant::{Endian, Value, serialized::Data};

use super::{FieldCode, Fields, header::PRIMARY_HEADER_SIZE};
use crate::Result;

/// The encoded header fields of a message, without those whose code zbus doesn't know.
///
/// The D-Bus specification requires unknown fields to be ignored. Their values are skipped as
/// bytes and never decoded: a value that zbus can't decode, such as the handle of a file
/// descriptor that didn't come, must not fail the message either.
pub(crate) enum EncodedFields<'bytes, 'fds> {
    /// Every field is known, or the fields can't be told apart: decoded as one array.
    All(Data<'bytes, 'fds>),
    /// The known fields of a header that has unknown ones as well.
    Known(Vec<Data<'bytes, 'fds>>),
}

impl<'bytes, 'fds> EncodedFields<'bytes, 'fds> {
    /// The fields of `message`, which starts at the first byte of the message.
    pub fn new(message: &Data<'bytes, 'fds>) -> Self {
        match known_fields(message, message.context().endian()) {
            Some(known) => Self::Known(
                known
                    .into_iter()
                    .filter(|field| !field.is_empty())
                    .map(|field| message.slice(field))
                    .collect(),
            ),
            None => Self::All(message.slice(PRIMARY_HEADER_SIZE..)),
        }
    }

    pub fn decode(&self) -> Result<Fields<'_>> {
        match self {
            Self::All(fields) => Ok(fields.deserialize()?.0),
            Self::Known(known) => {
                let mut fields = Fields::new();
                for field in known {
                    decode_field(field, &mut fields)?;
                }
                Ok(fields)
            }
        }
    }
}

fn decode_field<'a>(field: &'a Data<'_, '_>, fields: &mut Fields<'a>) -> Result<()> {
    let ((code, value), _) = field.deserialize::<(FieldCode, Value<'_>)>()?;
    fields.set::<zvariant::Error>(code, value)?;
    Ok(())
}

/// Where the known fields of `message` lie, if it has unknown ones as well.
///
/// `None` leaves the header to the ordinary decoder. This is the usual path for known fields
/// only. If scanning fails in a header with an unknown code, that decoder rejects the header.
fn known_fields(message: &Data<'_, '_>, endian: Endian) -> Option<[Range<usize>; 9]> {
    let mut cursor = Cursor {
        bytes: message,
        pos: PRIMARY_HEADER_SIZE,
        endian,
    };
    let len = cursor.length()?;
    let end = cursor.pos.checked_add(len)?;
    cursor.bytes = message.get(..end)?;

    let mut known: [Range<usize>; 9] = Default::default();
    let mut unknown = false;
    while cursor.pos < end {
        cursor.align(8)?;
        let start = cursor.pos;
        let code = *cursor.take(1)?.first()?;
        cursor.skip_variant(Depth::default())?;
        match code {
            0 => return None,
            1..=9 => {
                let previous = &mut known[usize::from(code - 1)];
                if !Range::is_empty(previous) {
                    // Fields::set keeps the last value, but it checks every occurrence.
                    let field = message.slice(previous.clone());
                    decode_field(&field, &mut Fields::new()).ok()?;
                }
                *previous = start..cursor.pos;
            }
            _ => unknown = true,
        }
    }

    unknown.then_some(known)
}

/// A place in the bytes of a message, whose alignment counts from the first of them.
struct Cursor<'b> {
    bytes: &'b [u8],
    pos: usize,
    endian: Endian,
}

impl<'b> Cursor<'b> {
    fn take(&mut self, len: usize) -> Option<&'b [u8]> {
        let end = self.pos.checked_add(len)?;
        let taken = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(taken)
    }

    fn align(&mut self, alignment: usize) -> Option<()> {
        let aligned = self.pos.checked_next_multiple_of(alignment)?;
        self.take(aligned - self.pos).map(|_| ())
    }

    /// A value of a fixed size, which is its alignment too.
    fn fixed(&mut self, size: usize) -> Option<&'b [u8]> {
        self.align(size)?;
        self.take(size)
    }

    fn length(&mut self) -> Option<usize> {
        let bytes = self.fixed(4)?.try_into().ok()?;
        let length = match self.endian {
            Endian::Little => u32::from_le_bytes(bytes),
            Endian::Big => u32::from_be_bytes(bytes),
        };
        usize::try_from(length).ok()
    }

    /// The characters of a signature, without the 0 that ends it.
    fn signature(&mut self) -> Option<&'b [u8]> {
        let len = usize::from(*self.take(1)?.first()?);
        let signature = self.take(len)?;
        (self.take(1)? == [0]).then_some(signature)
    }

    /// Skip a variant: its signature, and the value that follows.
    ///
    /// A field made of consecutive variants can run past the depth limit if it ends in a basic
    /// value. Keep accepting that shape for compatibility. Each step leaves nothing to resume.
    fn skip_variant(&mut self, mut depth: Depth) -> Option<()> {
        let field_variant = depth.containers == 0;
        depth = depth.container()?;
        let mut signature = self.signature()?;
        while signature == b"v" {
            depth = match depth.container() {
                Some(next) => next,
                None if field_variant => depth,
                None => return None,
            };
            signature = self.signature()?;
        }
        skip_type(signature, depth, Some(self))?.is_empty().then_some(())
    }
}

#[derive(Clone, Copy, Default)]
struct Depth {
    arrays: u8,
    structures: u8,
    containers: u8,
}

impl Depth {
    fn container(mut self) -> Option<Self> {
        self.containers += 1;
        (self.containers <= 64).then_some(self)
    }

    fn array(self) -> Option<Self> {
        let mut depth = self.container()?;
        depth.arrays += 1;
        (depth.arrays <= 32).then_some(depth)
    }

    fn structure(self) -> Option<Self> {
        let mut depth = self.container()?;
        depth.structures += 1;
        (depth.structures <= 32).then_some(depth)
    }
}

/// Consume one complete type and, if a cursor is supplied, skip the corresponding value.
fn skip_type<'s>(
    signature: &'s [u8],
    depth: Depth,
    mut cursor: Option<&mut Cursor<'_>>,
) -> Option<&'s [u8]> {
    let (&kind, rest) = signature.split_first()?;
    match kind {
        b'a' => {
            let depth = depth.array()?;
            let after = skip_array_element(rest, depth, None)?;
            if let Some(cursor) = cursor {
                let len = cursor.length()?;
                cursor.align(alignment(*rest.first()?))?;
                let start = cursor.pos;
                cursor.take(len)?;

                let element = &rest[..rest.len() - after.len()];
                // Only variant signatures depend on the value. Other array contents can be
                // skipped by length, even if zvariant could not decode their values.
                if element.contains(&b'v') {
                    let mut array = Cursor {
                        bytes: &cursor.bytes[..cursor.pos],
                        pos: start,
                        endian: cursor.endian,
                    };
                    while array.pos < array.bytes.len() {
                        skip_array_element(element, depth, Some(&mut array))?;
                    }
                }
            }
            Some(after)
        }
        b'(' => {
            let depth = depth.structure()?;
            if let Some(cursor) = cursor.as_deref_mut() {
                cursor.align(8)?;
            }
            let mut rest = skip_type(rest, depth, cursor.as_deref_mut())?;
            loop {
                if let Some(after) = rest.strip_prefix(b")") {
                    return Some(after);
                }
                rest = skip_type(rest, depth, cursor.as_deref_mut())?;
            }
        }
        b'v' => {
            if let Some(cursor) = cursor {
                cursor.skip_variant(depth)?;
            } else {
                depth.container()?;
            }
            Some(rest)
        }
        kind if is_basic(kind) => {
            if let Some(cursor) = cursor {
                match kind {
                    b's' | b'o' => {
                        let len = cursor.length()?;
                        cursor.take(len.checked_add(1)?)?;
                    }
                    b'g' => {
                        cursor.signature()?;
                    }
                    _ => {
                        cursor.fixed(alignment(kind))?;
                    }
                }
            }
            Some(rest)
        }
        _ => None,
    }
}

fn skip_array_element<'s>(
    signature: &'s [u8],
    depth: Depth,
    mut cursor: Option<&mut Cursor<'_>>,
) -> Option<&'s [u8]> {
    let Some(entry) = signature.strip_prefix(b"{") else {
        return skip_type(signature, depth, cursor);
    };
    let depth = depth.structure()?;
    if !is_basic(*entry.first()?) {
        return None;
    }
    if let Some(cursor) = cursor.as_deref_mut() {
        cursor.align(8)?;
    }
    let rest = skip_type(entry, depth, cursor.as_deref_mut())?;
    skip_type(rest, depth, cursor)?.strip_prefix(b"}")
}

fn is_basic(kind: u8) -> bool {
    matches!(
        kind,
        b'y' | b'n' | b'q' | b'b' | b'i' | b'u' | b'h' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
    )
}

fn alignment(kind: u8) -> usize {
    match kind {
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}
