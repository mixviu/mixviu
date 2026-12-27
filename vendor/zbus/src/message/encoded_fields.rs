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
            Some(known) => Self::Known(known.into_iter().map(|field| message.slice(field)).collect()),
            None => Self::All(message.slice(PRIMARY_HEADER_SIZE..)),
        }
    }

    pub fn decode(&self) -> Result<Fields<'_>> {
        match self {
            Self::All(fields) => Ok(fields.deserialize()?.0),
            Self::Known(known) => {
                let mut fields = Fields::new();
                for field in known {
                    let ((code, value), _) = field.deserialize::<(FieldCode, Value<'_>)>()?;
                    fields.set::<zvariant::Error>(code, value)?;
                }
                Ok(fields)
            }
        }
    }
}

/// Where the known fields of `message` lie, if it has unknown ones as well.
///
/// `None` leaves the header to the ordinary decoder: all of its fields are known, or it is
/// malformed (0 is not a valid code), which that decoder reports.
fn known_fields(message: &[u8], endian: Endian) -> Option<Vec<Range<usize>>> {
    let mut cursor = Cursor {
        bytes: message,
        pos: PRIMARY_HEADER_SIZE,
        endian,
    };
    let len = cursor.length()?;
    let end = cursor.pos.checked_add(len)?;
    cursor.bytes = message.get(..end)?;

    let mut known = Vec::new();
    let mut unknown = false;
    while cursor.pos < end {
        cursor.align(8)?;
        let start = cursor.pos;
        let code = *cursor.take(1)?.first()?;
        cursor.skip_variant()?;
        match code {
            0 => return None,
            1..=9 => known.push(start..cursor.pos),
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
        self.take(1)?;
        Some(signature)
    }

    /// Skip a variant: its signature, and the value that follows.
    ///
    /// Variants nest as deep as the message is long, so what is left of the outer signatures is
    /// kept on the heap, not on the call stack. An array is skipped by its length.
    fn skip_variant(&mut self) -> Option<()> {
        let mut left = vec![self.signature()?];
        while let Some(signature) = left.pop() {
            let Some((&kind, mut rest)) = signature.split_first() else {
                continue;
            };
            let mut inner = None;
            match kind {
                b'y' => self.take(1).map(|_| ())?,
                b'n' | b'q' => self.fixed(2).map(|_| ())?,
                b'b' | b'i' | b'u' | b'h' => self.fixed(4).map(|_| ())?,
                b'x' | b't' | b'd' => self.fixed(8).map(|_| ())?,
                b's' | b'o' => {
                    let len = self.length()?;
                    self.take(len.checked_add(1)?)?;
                }
                b'g' => self.signature().map(|_| ())?,
                b'(' => self.align(8)?,
                b')' => (),
                b'a' => {
                    let len = self.length()?;
                    let (element, after) = split_type(rest)?;
                    self.align(alignment(*element.first()?))?;
                    self.take(len)?;
                    rest = after;
                }
                b'v' => inner = Some(self.signature()?),
                _ => return None,
            }
            if !rest.is_empty() {
                left.push(rest);
            }
            left.extend(inner);
        }

        Some(())
    }
}

/// `signature`, split after the first complete type in it.
fn split_type(signature: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut depth = 0usize;
    for (i, kind) in signature.iter().enumerate() {
        match kind {
            b'a' => continue,
            b'(' | b'{' => depth += 1,
            b')' | b'}' => depth = depth.checked_sub(1)?,
            _ => (),
        }
        if depth == 0 {
            return Some(signature.split_at(i + 1));
        }
    }

    None
}

fn alignment(kind: u8) -> usize {
    match kind {
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}
