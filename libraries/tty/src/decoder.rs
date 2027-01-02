// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Terminal input bytes to keys.
//!
//! ESC is always a prefix, as in nano: there is no timer that decides it stood
//! alone. Over a slow link a timer would split an arrow key's sequence and type
//! its tail into the text. A lone Escape press therefore waits, harmlessly, for
//! the next key. Anything not understood is one [`Key::Unknown`], never text.

use crate::keys::{self, Mods, Named};

/// Longest control sequence kept; a longer one is still read to its end.
const MAX_SEQUENCE: usize = 64;
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// One character as typed.
    Char(char),
    /// A control byte, 0 to 31, or 127 for Backspace.
    Control(u8),
    /// Alt with an ASCII character or a control byte (Alt+Backspace is 127).
    Alt(char),
    Named(Named, Mods),
    /// A bracketed paste, line endings as `\n`.
    Paste(String),
    /// A paste over the limit; all of it was read and dropped.
    PasteTooLong,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Decoder {
    pending: Vec<u8>,
    paste: Option<Vec<u8>>,
    overflow: bool,
    max_paste: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(1024 * 1024)
    }
}

impl Decoder {
    pub fn new(max_paste: usize) -> Self {
        Self {
            pending: Vec::new(),
            paste: None,
            overflow: false,
            max_paste,
        }
    }

    pub fn feed(&mut self, byte: u8) -> Option<Key> {
        if self.paste.is_some() {
            return self.feed_paste(byte);
        }
        if self.pending.is_empty() {
            match byte {
                0x1b => {
                    self.pending.push(byte);
                    return None;
                }
                0..=31 | 127 => return Some(Key::Control(byte)),
                _ => {}
            }
        }
        if self.pending.len() < MAX_SEQUENCE {
            self.pending.push(byte);
        }
        if self.pending[0] == 0x1b {
            self.feed_escape(byte)
        } else {
            match std::str::from_utf8(&self.pending) {
                Ok(s) => {
                    let c = s.chars().next();
                    self.pending.clear();
                    c.map(Key::Char)
                }
                Err(e) if e.error_len().is_none() => None,
                Err(_) => {
                    let started = self.pending.len() > 1;
                    self.pending.clear();
                    // The byte that broke a character may start the next one.
                    if started {
                        self.feed(byte)
                    } else {
                        Some(Key::Unknown)
                    }
                }
            }
        }
    }

    fn feed_escape(&mut self, byte: u8) -> Option<Key> {
        let done = match self.pending.len() {
            0 | 1 => return None,
            2 => match byte {
                b'[' | b'O' => return None,
                // Escape, then a key's own sequence: the Escape was alone.
                0x1b => {
                    self.pending.truncate(1);
                    return None;
                }
                _ => true,
            },
            // The Linux console's F1 to F5 are `ESC [ [ X`.
            3 if byte == b'[' && self.pending[1] == b'[' => return None,
            // A control byte cannot be part of a sequence: it was cut short.
            _ if byte < 0x20 => {
                self.pending.clear();
                return self.feed(byte);
            }
            _ => (0x40..=0x7e).contains(&byte),
        };
        if !done {
            return None;
        }
        let sequence = std::mem::take(&mut self.pending);
        Some(match &sequence[1..] {
            b"[200~" => {
                self.paste = Some(Vec::new());
                self.overflow = false;
                return None;
            }
            [b] if b.is_ascii() => Key::Alt(char::from(*b)),
            s => keys::decode(s).map_or(Key::Unknown, |(k, m)| Key::Named(k, m)),
        })
    }

    fn feed_paste(&mut self, byte: u8) -> Option<Key> {
        let paste = self.paste.as_mut()?;
        paste.push(byte);
        if !paste.ends_with(PASTE_END) {
            // Keep enough to still see the end of a paste that is too long.
            if paste.len() > self.max_paste + PASTE_END.len() {
                self.overflow = true;
                let keep = paste.len() - (PASTE_END.len() - 1);
                paste.drain(..keep);
            }
            return None;
        }
        let mut bytes = self.paste.take()?;
        bytes.truncate(bytes.len() - PASTE_END.len());
        if std::mem::take(&mut self.overflow) || bytes.len() > self.max_paste {
            return Some(Key::PasteTooLong);
        }
        let text = String::from_utf8_lossy(&bytes);
        Some(Key::Paste(text.replace("\r\n", "\n").replace('\r', "\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(d: &mut Decoder, bytes: &[u8]) -> Vec<Key> {
        bytes.iter().filter_map(|b| d.feed(*b)).collect()
    }

    fn all(bytes: &[u8]) -> Vec<Key> {
        decode(&mut Decoder::default(), bytes)
    }

    #[test]
    fn characters_controls_and_alt() {
        assert_eq!(
            all("aé界\x18\x7f\x1bu\x1b\x7f".as_bytes()),
            [
                Key::Char('a'),
                Key::Char('é'),
                Key::Char('界'),
                Key::Control(0x18),
                Key::Control(0x7f),
                Key::Alt('u'),
                Key::Alt('\x7f'),
            ]
        );
    }

    #[test]
    fn a_split_or_unknown_sequence_never_becomes_text() {
        let mut d = Decoder::default();
        assert!(decode(&mut d, b"\x1b").is_empty());
        assert!(decode(&mut d, b"[").is_empty());
        assert_eq!(
            decode(&mut d, b"A"),
            [Key::Named(Named::Up, Mods::NONE)],
            "however long the pauses were"
        );
        assert_eq!(all(b"\x1b[?62;4cx"), [Key::Unknown, Key::Char('x')]);
        let mut long = b"\x1b[".to_vec();
        long.extend(std::iter::repeat_n(b'1', 500));
        long.extend(b"~x");
        assert_eq!(all(&long), [Key::Unknown, Key::Char('x')]);
        assert_eq!(
            all(b"\x1b\x1b[A"),
            [Key::Named(Named::Up, Mods::NONE)],
            "a lone Escape before an arrow"
        );
    }

    #[test]
    fn broken_utf8_loses_only_itself() {
        assert_eq!(all(b"\xffa"), [Key::Unknown, Key::Char('a')]);
        assert_eq!(all(b"\xe7\x95a"), [Key::Char('a')]);
    }

    #[test]
    fn a_paste_is_one_key_and_its_controls_do_nothing() {
        assert_eq!(
            all(b"\x1b[200~a\r\nb\rc\x18\x1b[A\x1b[201~x"),
            [Key::Paste("a\nb\nc\x18\x1b[A".into()), Key::Char('x')]
        );
    }

    #[test]
    fn a_paste_over_the_limit_is_dropped_whole() {
        let mut d = Decoder::new(10);
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend(b"0123456789");
        bytes.extend(b"\x1b[201~");
        assert_eq!(decode(&mut d, &bytes), [Key::Paste("0123456789".into())]);
        assert_eq!(
            decode(&mut d, b"\x1b[200~012345678\r\n\x1b[201~"),
            [Key::PasteTooLong]
        );
        let mut bytes = b"\x1b[200~".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 5000));
        bytes.extend(b"\x1b[201~y");
        assert_eq!(decode(&mut d, &bytes), [Key::PasteTooLong, Key::Char('y')]);
    }
}
