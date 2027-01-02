// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Named keys and the xterm sequences that carry them.

/// A key with a name rather than a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Named {
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    /// F1 to F12.
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Mods {
    pub const NONE: Self = Self {
        shift: false,
        alt: false,
        ctrl: false,
    };

    /// xterm's modifier parameter: 1, plus 1 shift, 2 alt and 4 control.
    fn parameter(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }

    /// Bits above control (meta, and some terminals' lock bits) are ignored.
    fn from_parameter(n: u32) -> Self {
        let bits = n.saturating_sub(1);
        Self {
            shift: bits & 1 != 0,
            alt: bits & 2 != 0,
            ctrl: bits & 4 != 0,
        }
    }
}

/// Keys whose sequence ends in a letter: `CSI X`, or `CSI 1 ; m X`.
const LETTERS: &[(Named, u8)] = &[
    (Named::Up, b'A'),
    (Named::Down, b'B'),
    (Named::Right, b'C'),
    (Named::Left, b'D'),
    (Named::Home, b'H'),
    (Named::End, b'F'),
    (Named::F(1), b'P'),
    (Named::F(2), b'Q'),
    (Named::F(3), b'R'),
    (Named::F(4), b'S'),
];

/// Keys whose sequence ends in a tilde: `CSI n ~`, or `CSI n ; m ~`.
const NUMBERS: &[(Named, u32)] = &[
    (Named::Insert, 2),
    (Named::Delete, 3),
    (Named::PageUp, 5),
    (Named::PageDown, 6),
    (Named::F(5), 15),
    (Named::F(6), 17),
    (Named::F(7), 18),
    (Named::F(8), 19),
    (Named::F(9), 20),
    (Named::F(10), 21),
    (Named::F(11), 23),
    (Named::F(12), 24),
];

/// Other terminals' numbers for the same keys (rxvt, the Linux console).
const OTHER_NUMBERS: &[(Named, u32)] = &[
    (Named::Home, 1),
    (Named::Home, 7),
    (Named::End, 4),
    (Named::End, 8),
    (Named::F(1), 11),
    (Named::F(2), 12),
    (Named::F(3), 13),
    (Named::F(4), 14),
];

/// What a terminal sends for `key` in normal (not application) cursor mode.
/// `None` for a function key beyond F12.
pub fn encode(key: Named, mods: Mods) -> Option<Vec<u8>> {
    let m = mods.parameter();
    if let Some((_, letter)) = LETTERS.iter().find(|(k, _)| *k == key) {
        let letter = char::from(*letter);
        return Some(
            match (m, key) {
                (1, Named::F(_)) => format!("\x1bO{letter}"),
                (1, _) => format!("\x1b[{letter}"),
                _ => format!("\x1b[1;{m}{letter}"),
            }
            .into_bytes(),
        );
    }
    let (_, number) = NUMBERS.iter().find(|(k, _)| *k == key)?;
    Some(
        if m == 1 {
            format!("\x1b[{number}~")
        } else {
            format!("\x1b[{number};{m}~")
        }
        .into_bytes(),
    )
}

/// The key a complete `CSI` or `SS3` sequence names, without its leading ESC.
pub(crate) fn decode(sequence: &[u8]) -> Option<(Named, Mods)> {
    let (&last, rest) = sequence.split_last()?;
    let letter = |b: u8| LETTERS.iter().find(|(_, l)| *l == b).map(|(k, _)| *k);
    if rest == b"O" {
        return Some((letter(last)?, Mods::NONE));
    }
    let parameters = std::str::from_utf8(rest.strip_prefix(b"[")?).ok()?;
    // The Linux console's F1 to F5.
    if let Some(b'[') = parameters.bytes().next() {
        return (parameters.len() == 1 && (b'A'..=b'E').contains(&last))
            .then(|| (Named::F(last - b'A' + 1), Mods::NONE));
    }
    let mut parts = parameters.split(';');
    let first = parts.next().unwrap_or_default();
    let mods = match parts.next() {
        Some(m) => Mods::from_parameter(m.parse().ok()?),
        None => Mods::NONE,
    };
    if parts.next().is_some() {
        return None;
    }
    if last == b'~' {
        let number: u32 = first.parse().ok()?;
        return NUMBERS
            .iter()
            .chain(OTHER_NUMBERS)
            .find(|(_, n)| *n == number)
            .map(|(k, _)| (*k, mods));
    }
    matches!(first, "" | "1")
        .then(|| letter(last))
        .flatten()
        .map(|k| (k, mods))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decoder, Key};

    #[test]
    fn every_key_with_every_modifier_survives_the_round_trip() {
        let keys = LETTERS
            .iter()
            .map(|(k, _)| *k)
            .chain(NUMBERS.iter().map(|(k, _)| *k));
        for key in keys {
            for bits in 0..8u8 {
                let mods = Mods {
                    shift: bits & 1 != 0,
                    alt: bits & 2 != 0,
                    ctrl: bits & 4 != 0,
                };
                let bytes = encode(key, mods).unwrap();
                let mut d = Decoder::default();
                let got: Vec<Key> = bytes.iter().filter_map(|b| d.feed(*b)).collect();
                assert_eq!(got, [Key::Named(key, mods)], "{bytes:?}");
            }
        }
        assert_eq!(encode(Named::F(13), Mods::NONE), None);
    }

    #[test]
    fn other_terminals_spellings_are_read() {
        for (bytes, key) in [
            (&b"\x1bOA"[..], Named::Up),
            (b"\x1bOH", Named::Home),
            (b"\x1b[1~", Named::Home),
            (b"\x1b[7~", Named::Home),
            (b"\x1b[4~", Named::End),
            (b"\x1b[8~", Named::End),
            (b"\x1b[11~", Named::F(1)),
            (b"\x1b[[A", Named::F(1)),
        ] {
            let mut d = Decoder::default();
            let got: Vec<Key> = bytes.iter().filter_map(|b| d.feed(*b)).collect();
            assert_eq!(got, [Key::Named(key, Mods::NONE)], "{bytes:?}");
        }
    }
}
