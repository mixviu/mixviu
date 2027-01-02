// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Keys in, edits and frames out. No terminal here.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::{Path, PathBuf};

use edit::limits::{MAX_OPS_PER_TXN, MAX_REQUEST_TEXT_BYTES};
use edit::text::Text;
use edit::view::{MeasureCfg, Round, next_grapheme, offset_at, prev_grapheme, visual_of};
use editor_model::document::{Document, Error, Expect, SaveError};
use editor_model::find::{self, Kind, Query};
use editor_model::model::{EditCommand, Motion, cut_range, line_of};
use tty::{Frame, Key, Mods, Named};

use crate::view;

/// Replace asks at each place; a list of more would only fill the memory.
const MAX_MATCHES: usize = 1_000_000;

const HELP: &[&str] = &[
    "mix edit: nano's keys.  ^X is Ctrl+X, M-X is Alt+X.",
    "",
    "^X  save and leave                ^S  save",
    "^O  save under a name             ^R  insert a file",
    "",
    "^W  search        ^Q  search backwards",
    "M-W next match    M-Q previous match    (Alt+C while searching: match case)",
    "^\\ or M-R  replace",
    "",
    "^K  cut the line, or the marked text; repeat to gather lines",
    "^U  paste         M-6 copy",
    "M-A or ^6  set or drop the mark; Shift+arrows mark too",
    "M-U undo          M-E redo",
    "^D  delete        M-Backspace, ^Delete  delete a word",
    "",
    "^A ^E  start, end of line         ^Y ^V  page up, down",
    "^Left ^Right  by word             ^Home ^End or M-\\ M-/  start, end of file",
    "^_ or M-G  go to a line, or line,column",
    "^L  redraw        ^C  cancel a question",
];

/// What saving is to do, kept while a question is open.
#[derive(Debug, Clone)]
struct Saving {
    path: PathBuf,
    /// Where `path` led when it was chosen: a question can stand for hours.
    at: PathBuf,
    expect: Expect,
    in_place: bool,
    leave: bool,
}

#[derive(Debug, Clone)]
enum Yes {
    Save(Saving),
    Discard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Want {
    SaveAs { leave: bool },
    InsertFile,
    Search { back: bool },
    ReplaceWhat,
    ReplaceWith,
    GoTo,
}

#[derive(Debug, Clone)]
struct Prompt {
    want: Want,
    text: String,
    at: usize,
}

/// Matches still to decide on, in the text's present coordinates.
#[derive(Debug, Clone)]
struct Replacing {
    rest: VecDeque<Range<usize>>,
    with: String,
    /// Where the caret was, to go back to.
    origin: usize,
    done: usize,
}

#[derive(Debug, Clone)]
enum Mode {
    Edit,
    Prompt(Prompt),
    Ask(String, Yes),
    Replace(Replacing),
    Help(usize),
}

#[derive(Debug, Clone, Copy)]
struct Mark {
    at: usize,
    /// Made by Shift and a motion; the next plain key drops it.
    soft: bool,
}

enum Go {
    To(Motion),
    LineStart,
    Page { down: bool },
}

pub struct Editor {
    doc: Document,
    measure: MeasureCfg,
    /// First line shown, 1-based, and how many were shown last.
    top: usize,
    rows: usize,
    centre: bool,
    mark: Option<Mark>,
    clip: String,
    /// The last key cut or copied, so the next one adds to the clip.
    gathering: bool,
    searched: String,
    match_case: bool,
    found: Option<Range<usize>>,
    mode: Mode,
    message: String,
    finished: bool,
    /// Said after leaving: the last save may not survive a power cut.
    warning: Option<String>,
    /// Whether the key just handled put a new question on the screen.
    asks: bool,
    /// Characters in the text, at a revision.
    total: Option<(u64, usize)>,
}

/// `LINE`, `LINE,COLUMN` or `,COLUMN`.
pub fn parse_position(s: &str) -> Option<(Option<i64>, Option<usize>)> {
    let (line, column) = match s.trim().split_once([',', ':']) {
        Some((l, c)) => (
            l.trim(),
            Some(c.trim().parse::<usize>().ok().filter(|c| *c > 0)?),
        ),
        None => (s.trim(), None),
    };
    let line = match line {
        "" if column.is_some() => None,
        l => Some(l.parse::<i64>().ok().filter(|l| *l != 0)?),
    };
    Some((line, column))
}

/// Lines as a person counts them: a final newline does not start another.
fn lines(text: &Text) -> usize {
    text.line_count() - usize::from(text.is_empty() || ends_with_newline(text))
}

fn ends_with_newline(text: &Text) -> bool {
    !text.is_empty() && text.chunk_at(text.len() - 1).first() == Some(&b'\n')
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn characters(text: &Text, end: usize) -> usize {
    let (mut at, mut n) = (0, 0);
    while at < end {
        let chunk = text.chunk_at(at);
        if chunk.is_empty() {
            break;
        }
        let chunk = &chunk[..chunk.len().min(end - at)];
        n += chunk.iter().filter(|b| **b & 0xc0 != 0x80).count();
        at += chunk.len();
    }
    n
}

fn read(text: &Text, range: Range<usize>) -> String {
    let mut s = String::with_capacity(range.len());
    text.read(range, &mut s);
    s
}

/// A path as typed: `~/` is the home directory.
fn typed_path(s: &str) -> PathBuf {
    match (s.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => PathBuf::from(s),
    }
}

/// Said on opening, so that nobody types for an hour first.
fn cannot_write(path: &Path) -> bool {
    let at = match edit_disk::resolve(path) {
        Ok(p) if p.exists() => p,
        Ok(p) => p.parent().unwrap_or(Path::new("/")).to_path_buf(),
        Err(_) => return false,
    };
    !edit_disk::can_write(&at)
}

fn motion(key: &Key) -> Option<(Go, bool)> {
    Some(match key {
        Key::Named(named, m) => {
            let go = match (named, m.ctrl) {
                (Named::Left, true) => Go::To(Motion::WordLeft),
                (Named::Right, true) => Go::To(Motion::WordRight),
                (Named::Home, true) => Go::To(Motion::DocStart),
                (Named::End, true) => Go::To(Motion::DocEnd),
                (Named::Left, false) => Go::To(Motion::Left),
                (Named::Right, false) => Go::To(Motion::Right),
                (Named::Home, false) => Go::LineStart,
                (Named::End, false) => Go::To(Motion::End),
                (Named::Up, _) => Go::To(Motion::Up),
                (Named::Down, _) => Go::To(Motion::Down),
                (Named::PageUp, _) => Go::Page { down: false },
                (Named::PageDown, _) => Go::Page { down: true },
                _ => return None,
            };
            (go, m.shift)
        }
        Key::Control(b) => {
            let go = match b {
                0x00 => Go::To(Motion::WordRight),
                0x01 => Go::LineStart,
                0x02 => Go::To(Motion::Left),
                0x05 => Go::To(Motion::End),
                0x06 => Go::To(Motion::Right),
                0x0e => Go::To(Motion::Down),
                0x10 => Go::To(Motion::Up),
                0x16 => Go::Page { down: true },
                0x19 => Go::Page { down: false },
                _ => return None,
            };
            (go, false)
        }
        Key::Alt(' ') => (Go::To(Motion::WordLeft), false),
        Key::Alt('\\' | '|') => (Go::To(Motion::DocStart), false),
        Key::Alt('/' | '?') => (Go::To(Motion::DocEnd), false),
        _ => return None,
    })
}

fn key_name(key: &Key) -> String {
    match key {
        Key::Control(b) if *b < 32 => format!("^{}", char::from(b + b'@')),
        Key::Alt(c) if !c.is_control() => format!("M-{}", c.to_ascii_uppercase()),
        _ => "That key".into(),
    }
}

impl Editor {
    pub fn new(doc: Document) -> Self {
        let message = match doc.path() {
            Some(p) if cannot_write(p) => {
                "You cannot write this file: leave, and use sudo mix edit".into()
            }
            Some(_) if doc.disk() == Expect::Absent => "New file".into(),
            Some(_) => format!("Read {}", plural(lines(doc.text()), "line")),
            None => String::new(),
        };
        Self {
            doc,
            measure: MeasureCfg {
                tab_size: 8,
                ambiguous_wide: false,
            },
            top: 1,
            rows: 20,
            centre: false,
            mark: None,
            clip: String::new(),
            gathering: false,
            searched: String::new(),
            match_case: false,
            found: None,
            mode: Mode::Edit,
            message,
            finished: false,
            warning: None,
            asks: false,
            total: None,
        }
    }

    /// The person has left; there is nothing more to draw.
    pub fn finished(&self) -> bool {
        self.finished
    }

    pub fn is_dirty(&self) -> bool {
        self.doc.is_dirty()
    }

    pub fn path(&self) -> Option<&Path> {
        self.doc.path()
    }

    /// The file itself, links followed when it was opened or saved.
    pub fn target(&self) -> Option<&Path> {
        self.doc.target()
    }

    /// The text as a save would write it.
    pub fn bytes(&self) -> Vec<u8> {
        self.doc.bytes()
    }

    /// For after the screen is gone.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// The last key raised a yes or no question, or ended a prompt early: keys
    /// typed before that was drawn were meant for something else.
    pub fn asks(&self) -> bool {
        self.asks
    }

    /// The last thing said on the status row.
    pub fn message(&self) -> &str {
        &self.message
    }

    fn caret(&self) -> usize {
        self.doc.selection().head
    }

    /// Put the caret at a 1-based line (negative: from the end) and column.
    pub fn go_to(&mut self, line: Option<i64>, column: Option<usize>) {
        let text = self.doc.text();
        let count = text.line_count().max(1);
        let line = match line {
            None => line_of(text, self.caret()),
            Some(n) if n < 0 => {
                count.saturating_sub(usize::try_from(n.unsigned_abs() - 1).unwrap_or(usize::MAX))
            }
            Some(n) => usize::try_from(n).unwrap_or(usize::MAX),
        }
        .clamp(1, count);
        let cells = column.unwrap_or(1).saturating_sub(1);
        let to = offset_at(text, &self.measure, line, cells, Round::Left);
        self.go(Go::To(Motion::To(to)), false);
        self.centre = true;
    }

    /// Act on one key. `true`: repaint the whole screen.
    pub fn key(&mut self, key: &Key) -> bool {
        self.message.clear();
        self.found = None;
        self.asks = false;
        if *key == Key::Control(0x0c) {
            self.centre = true;
            if let Mode::Replace(r) = &self.mode {
                self.found = r.rest.front().cloned();
            }
            return true;
        }
        match std::mem::replace(&mut self.mode, Mode::Edit) {
            Mode::Edit => self.edit_key(key),
            Mode::Prompt(p) => self.prompt_key(p, key),
            Mode::Ask(text, yes) => self.ask_key(text, yes, key),
            Mode::Replace(r) => self.replace_key(r, key),
            Mode::Help(top) => self.help_key(top, key),
        }
        false
    }

    fn edit_key(&mut self, key: &Key) {
        let gathering = std::mem::take(&mut self.gathering);
        if let Some((go, extend)) = motion(key) {
            return self.go(go, extend);
        }
        match key {
            Key::Char(c) => self.command(EditCommand::Insert(c.to_string())),
            Key::Control(b'\t') => self.command(EditCommand::Insert("\t".into())),
            Key::Control(b'\r' | b'\n') => {
                self.command(EditCommand::Insert(self.doc.eol().into()));
            }
            Key::Control(0x08 | 0x7f) => self.command(EditCommand::Backspace),
            Key::Control(0x04) => self.command(EditCommand::Delete),
            Key::Named(Named::Delete, Mods { ctrl: true, .. }) => {
                self.command(EditCommand::DeleteWordRight);
            }
            Key::Named(Named::Delete, _) => self.command(EditCommand::Delete),
            Key::Alt('\x7f' | '\x08') => self.command(EditCommand::DeleteWordLeft),
            Key::Paste(s) => {
                let s = s.replace('\n', self.doc.eol());
                self.insert(s);
            }
            Key::PasteTooLong => {
                self.message = "That paste is over 1 MB: nothing was pasted".into();
            }
            Key::Control(0x0b) => self.take(true, gathering),
            Key::Alt('6') => self.take(false, gathering),
            Key::Control(0x15) => self.paste(),
            Key::Control(0x1e) | Key::Alt('a' | 'A') => {
                self.mark = match self.mark {
                    Some(_) => None,
                    None => Some(Mark {
                        at: self.caret(),
                        soft: false,
                    }),
                };
                self.message = if self.mark.is_some() {
                    "Mark set".into()
                } else {
                    "Mark dropped".into()
                };
            }
            Key::Alt('u' | 'U') => self.history(Document::undo, "Nothing to undo"),
            Key::Alt('e' | 'E') => self.history(Document::redo, "Nothing to redo"),
            Key::Control(0x18) => self.leave(),
            Key::Control(0x13) => self.save_now(false),
            Key::Control(0x0f) => self.ask_name(false),
            Key::Control(0x12) => self.prompt(Want::InsertFile, String::new()),
            Key::Control(0x17) => self.prompt(Want::Search { back: false }, String::new()),
            Key::Control(0x11) => self.prompt(Want::Search { back: true }, String::new()),
            Key::Alt('w' | 'W') => self.search(false),
            Key::Alt('q' | 'Q') => self.search(true),
            Key::Control(0x1c) | Key::Alt('r' | 'R') => {
                self.prompt(Want::ReplaceWhat, String::new());
            }
            Key::Control(0x1f) | Key::Alt('g' | 'G') => self.prompt(Want::GoTo, String::new()),
            Key::Control(0x07) | Key::Named(Named::F(1), _) => self.mode = Mode::Help(0),
            // The position always shows, which is all nano's ^C does here.
            Key::Control(0x03) => {}
            other => self.message = format!("{} does nothing here (^G: help)", key_name(other)),
        }
    }

    fn go(&mut self, go: Go, extend: bool) {
        let caret = self.caret();
        match self.mark {
            None if extend => {
                self.mark = Some(Mark {
                    at: caret,
                    soft: true,
                });
            }
            Some(Mark { soft: true, .. }) if !extend => self.mark = None,
            _ => {}
        }
        let to = match go {
            Go::To(m) => m,
            Go::LineStart => {
                let text = self.doc.text();
                Motion::To(text.line_start(line_of(text, caret)).unwrap_or(0))
            }
            Go::Page { down } => {
                // Two lines stay in sight.
                let n = self.rows.saturating_sub(2).max(1);
                if down {
                    self.top += n;
                    Motion::PageDown(n)
                } else {
                    self.top = self.top.saturating_sub(n).max(1);
                    Motion::PageUp(n)
                }
            }
        };
        let moved = self
            .doc
            .command(EditCommand::Move { to, extend: false }, self.measure);
        if let Err(e) = moved {
            self.message = e.to_string();
        }
    }

    /// Make one insertion or one deletion, moving a mark with the text.
    fn change(&mut self, edit: impl FnOnce(&mut Document) -> Result<(), Error>) -> bool {
        let (length, caret) = (self.doc.text().len(), self.caret());
        if let Err(e) = edit(&mut self.doc) {
            self.message = e.to_string();
            return false;
        }
        let (now, start) = (self.doc.text().len(), caret.min(self.caret()));
        self.mark = self.mark.filter(|m| !m.soft).map(|mut m| {
            if m.at > start {
                m.at = if now >= length {
                    m.at + (now - length)
                } else {
                    m.at.saturating_sub(length - now).max(start)
                };
            }
            m
        });
        true
    }

    fn command(&mut self, c: EditCommand) {
        let measure = self.measure;
        self.change(|doc| doc.command(c, measure));
    }

    /// Insert as one undo step of its own.
    fn insert(&mut self, s: String) -> bool {
        let at = self.caret();
        let after = at + s.len();
        self.change(|doc| doc.replace(vec![(at..at, s)], after))
    }

    fn history(&mut self, step: fn(&mut Document) -> Result<(), Error>, nothing: &str) {
        let before = self.doc.revision();
        self.mark = None;
        if let Err(e) = step(&mut self.doc) {
            self.message = e.to_string();
        } else if self.doc.revision() == before {
            self.message = nothing.into();
        }
    }

    /// Cut or copy the marked text or the line, adding to the clip when the
    /// last key did the same.
    fn take(&mut self, cut: bool, gathering: bool) {
        let text = self.doc.text();
        let caret = self.caret();
        let range = match self.mark {
            Some(m) => m.at.min(caret)..m.at.max(caret),
            None => cut_range(text, &self.doc.selection()),
        };
        self.gathering = gathering;
        if range.is_empty() {
            self.message = if cut {
                "Nothing to cut"
            } else {
                "Nothing to copy"
            }
            .into();
            return;
        }
        // Refused before anything goes: what is cut must be pasteable.
        let kept = if gathering { self.clip.len() } else { 0 };
        if kept + range.len() + 2 > MAX_REQUEST_TEXT_BYTES {
            self.message = "Too much for one cut or copy (1 MB)".into();
            return;
        }
        let mut taken = read(text, range.clone());
        if self.mark.is_none() && !taken.ends_with('\n') {
            taken.push_str(self.doc.eol());
        }
        let after = range.end;
        if cut && !self.change(|doc| doc.replace(vec![(range.clone(), String::new())], range.start))
        {
            return;
        }
        if !cut && self.mark.is_none() {
            self.go(Go::To(Motion::To(after)), false);
        }
        self.mark = None;
        if !gathering {
            self.clip.clear();
        }
        self.clip.push_str(&taken);
        self.gathering = true;
    }

    fn paste(&mut self) {
        if self.clip.is_empty() {
            self.message = "Nothing to paste".into();
        } else {
            self.insert(self.clip.clone());
        }
    }

    // ---- Saving ----

    fn leave(&mut self) {
        if self.doc.is_dirty() {
            self.save_now(true);
        } else {
            self.finished = true;
        }
    }

    fn save_now(&mut self, leave: bool) {
        match self.doc.path().map(Path::to_path_buf) {
            None => self.ask_name(leave),
            Some(_) if !self.doc.is_dirty() && self.doc.disk() != Expect::Absent => {
                self.message = "No changes to save".into();
            }
            Some(path) => match self.leads_to(&path) {
                Ok(at) => self.save(Saving {
                    path,
                    at,
                    expect: self.doc.disk(),
                    in_place: false,
                    leave,
                }),
                Err(e) => self.not_saved(leave, &e.to_string()),
            },
        }
    }

    /// Where `path` leads; the document's own, where it led when opened.
    fn leads_to(&self, path: &Path) -> Result<PathBuf, SaveError> {
        match self.doc.target() {
            Some(at) if self.doc.path() == Some(path) => Ok(at.to_path_buf()),
            _ => edit_disk::resolve(path),
        }
    }

    fn ask_name(&mut self, leave: bool) {
        let name = self
            .doc
            .path()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
        self.prompt(Want::SaveAs { leave }, name);
    }

    fn save_as(&mut self, name: &str, leave: bool) {
        let own = self.doc.path().map(Path::to_path_buf);
        let path = match own {
            // Also for a name that is not UTF-8, which the prompt cannot hold.
            Some(p) if p.to_string_lossy() == name => p,
            _ => typed_path(name),
        };
        let at = match self.leads_to(&path) {
            Ok(at) => at,
            Err(e) => return self.not_saved(leave, &e.to_string()),
        };
        let mine = self.doc.path() == Some(path.as_path());
        let exists = path.symlink_metadata().is_ok();
        let saving = Saving {
            expect: match (mine, exists) {
                (true, _) => self.doc.disk(),
                (false, true) => Expect::Anything,
                (false, false) => Expect::Absent,
            },
            path,
            at,
            in_place: false,
            leave,
        };
        if exists && !mine {
            self.ask(
                format!("{name} exists. Overwrite it? [y/N]"),
                Yes::Save(saving),
            );
        } else {
            self.save(saving);
        }
    }

    fn save(&mut self, s: Saving) {
        // As nano does: a text file ends with a newline.
        let text = self.doc.text();
        if self.doc.is_dirty() && !text.is_empty() && !ends_with_newline(text) {
            let (end, caret) = (text.len(), self.caret());
            let eol = self.doc.eol().to_string();
            // Refused only at the largest size: then it is saved without.
            let _ = self.doc.replace(vec![(end..end, eol)], caret);
        }
        let mut copy = None;
        if s.in_place {
            match crate::keep_copy(Some(&s.at), &self.doc.bytes()) {
                Ok(kept) => copy = Some(kept),
                Err(e) => {
                    return self.not_saved(s.leave, &format!("no copy could be kept first ({e})"));
                }
            }
        }
        let saved = self.doc.save_to(&s.path, &s.at, s.expect, s.in_place);
        let untouched = matches!(saved, Err(Error::Disk(_)));
        if (saved.is_ok() || untouched)
            && let Some(kept) = copy.take()
        {
            kept.remove();
        }
        match saved {
            Ok(durable) => {
                self.message = format!("Wrote {}", plural(lines(self.doc.text()), "line"));
                self.warning = (!durable).then(|| {
                    "saved, but the disk did not confirm it: a power cut now could lose it".into()
                });
                if let Some(warning) = &self.warning {
                    self.message = warning.clone();
                }
                self.finished = s.leave;
            }
            Err(Error::Disk(SaveError::NeedsInPlace(why))) if !s.in_place => {
                self.ask(
                    format!(
                        "This file cannot be replaced safely: {}. Write over it instead? \
                         A crash meanwhile could damage it. [y/N]",
                        why.why()
                    ),
                    Yes::Save(Saving {
                        in_place: true,
                        ..s
                    }),
                );
            }
            Err(Error::Disk(e @ (SaveError::Changed | SaveError::Gone | SaveError::Appeared)))
                if s.expect != Expect::Anything =>
            {
                self.ask(
                    format!("Careful: {e}. Write yours over it? [y/N]"),
                    Yes::Save(Saving {
                        expect: Expect::Anything,
                        in_place: false,
                        ..s
                    }),
                );
            }
            Err(e) => {
                let mut why = e.to_string();
                if let Some(kept) = copy {
                    why.push_str(&format!("; your text is in {}", kept.path.display()));
                }
                self.not_saved(s.leave, &why);
            }
        }
    }

    fn ask(&mut self, question: String, yes: Yes) {
        self.mode = Mode::Ask(question, yes);
        self.asks = true;
    }

    /// Never a dead end: a failed ^X offers the way out.
    fn not_saved(&mut self, leave: bool, why: &str) {
        if leave {
            self.ask(
                format!("Not saved: {why}. Leave and lose the changes? [y/N]"),
                Yes::Discard,
            );
        } else {
            self.message = format!("Not saved: {why}");
        }
    }

    fn ask_key(&mut self, text: String, yes: Yes, key: &Key) {
        match (key, yes) {
            (Key::Char('y' | 'Y'), Yes::Save(s)) => self.save(s),
            (Key::Char('y' | 'Y'), Yes::Discard) => self.finished = true,
            (Key::Char('n' | 'N') | Key::Control(0x03 | b'\r' | b'\n'), yes) => match yes {
                Yes::Save(s) => self.not_saved(s.leave, "you said no"),
                Yes::Discard => self.message = "Still here, not saved".into(),
            },
            (_, yes) => self.mode = Mode::Ask(text, yes),
        }
    }

    // ---- Prompts ----

    fn prompt(&mut self, want: Want, text: String) {
        let at = text.len();
        self.mode = Mode::Prompt(Prompt { want, text, at });
    }

    fn label(&self, want: &Want) -> String {
        let last = if self.searched.is_empty() {
            String::new()
        } else {
            format!(" [{}]", self.searched)
        };
        let case = if self.match_case { " (case)" } else { "" };
        match want {
            Want::SaveAs { .. } => "File name to write: ".into(),
            Want::InsertFile => "File to insert: ".into(),
            Want::Search { back: false } => format!("Search{case}{last}: "),
            Want::Search { back: true } => format!("Search backwards{case}{last}: "),
            Want::ReplaceWhat => format!("Search to replace{case}{last}: "),
            Want::ReplaceWith => "Replace with: ".into(),
            Want::GoTo => "Go to line,column: ".into(),
        }
    }

    fn prompt_key(&mut self, mut p: Prompt, key: &Key) {
        match key {
            Key::Control(b'\r' | b'\n') => return self.answer(p),
            Key::Control(0x03) => {
                self.message = "Cancelled".into();
                return;
            }
            Key::Char(c) => {
                p.text.insert(p.at, *c);
                p.at += c.len_utf8();
            }
            Key::Paste(s) => {
                let first = s.lines().next().unwrap_or_default();
                p.text.insert_str(p.at, first);
                p.at += first.len();
            }
            // Going on without it would replace with nothing.
            Key::PasteTooLong => {
                self.message = "That paste is over 1 MB: cancelled".into();
                self.asks = true;
                return;
            }
            Key::Alt('c' | 'C') if matches!(p.want, Want::Search { .. } | Want::ReplaceWhat) => {
                self.match_case = !self.match_case;
            }
            Key::Control(0x0b) => {
                p.text.clear();
                p.at = 0;
            }
            Key::Control(0x01) | Key::Named(Named::Home, _) => p.at = 0,
            Key::Control(0x05) | Key::Named(Named::End, _) => p.at = p.text.len(),
            Key::Control(0x02) | Key::Named(Named::Left, _) => {
                p.at = prev_grapheme(&view::one_line(&p.text), p.at);
            }
            Key::Control(0x06) | Key::Named(Named::Right, _) => {
                p.at = next_grapheme(&view::one_line(&p.text), p.at);
            }
            Key::Control(0x08 | 0x7f) => {
                let from = prev_grapheme(&view::one_line(&p.text), p.at);
                p.text.replace_range(from..p.at, "");
                p.at = from;
            }
            Key::Control(0x04) | Key::Named(Named::Delete, _) => {
                let to = next_grapheme(&view::one_line(&p.text), p.at);
                p.text.replace_range(p.at..to, "");
            }
            _ => {}
        }
        self.mode = Mode::Prompt(p);
    }

    fn answer(&mut self, p: Prompt) {
        match p.want {
            Want::SaveAs { .. } | Want::InsertFile | Want::GoTo if p.text.is_empty() => {
                self.message = "Cancelled".into();
            }
            Want::SaveAs { leave } => self.save_as(&p.text, leave),
            Want::InsertFile => self.insert_file(&typed_path(&p.text)),
            Want::GoTo => match parse_position(&p.text) {
                Some((line, column)) => self.go_to(line, column),
                None => self.message = "Give a line, or line,column".into(),
            },
            Want::Search { .. } | Want::ReplaceWhat
                if p.text.is_empty() && self.searched.is_empty() =>
            {
                self.message = "Cancelled".into();
            }
            Want::Search { back } => {
                if !p.text.is_empty() {
                    self.searched = p.text;
                }
                self.search(back);
            }
            Want::ReplaceWhat => {
                if !p.text.is_empty() {
                    self.searched = p.text;
                }
                self.prompt(Want::ReplaceWith, String::new());
            }
            Want::ReplaceWith => self.start_replacing(p.text),
        }
    }

    fn insert_file(&mut self, path: &Path) {
        let bytes = match edit_disk::read(path, MAX_REQUEST_TEXT_BYTES as u64) {
            Ok((_, bytes)) => bytes,
            Err(e) => {
                self.message = format!("{}: {e}", path.display());
                return;
            }
        };
        let Ok(s) = String::from_utf8(bytes) else {
            self.message = format!("{}: not UTF-8 text", path.display());
            return;
        };
        let s = s.strip_prefix('\u{feff}').unwrap_or(&s);
        let s = s.replace("\r\n", "\n").replace('\n', self.doc.eol());
        let n = s.lines().count();
        if s.is_empty() || self.insert(s) {
            self.message = format!("Inserted {}", plural(n, "line"));
        }
    }

    // ---- Searching ----

    fn search(&mut self, back: bool) {
        if self.searched.is_empty() {
            self.message = "Nothing searched for yet".into();
            return;
        }
        let caret = self.caret();
        let from = if back {
            caret..caret
        } else {
            // From the next character, so a match at the caret is passed.
            caret..next_grapheme(self.doc.text(), caret)
        };
        let plan = find::plan(
            &self.doc.contents(),
            &from,
            &Query {
                pattern: &self.searched,
                regex: false,
                case: self.match_case,
                kind: if back { Kind::Prev } else { Kind::Next },
                replacement: None,
                expand: false,
            },
        );
        match plan.map(|p| p.next) {
            Err(e) => self.message = e,
            Ok(None) => self.message = format!("\"{}\" not found", self.searched),
            Ok(Some(r)) => {
                if r.start == caret {
                    self.message = "This is the only one".into();
                } else if (r.start < caret) != back {
                    self.message = "Search wrapped".into();
                }
                self.go(Go::To(Motion::To(r.start)), false);
                self.found = Some(r);
            }
        }
    }

    fn start_replacing(&mut self, with: String) {
        let pattern = match find::compile(&self.searched, false, self.match_case) {
            Ok(p) => p,
            Err(e) => {
                self.message = e;
                return;
            }
        };
        let text = self.doc.contents();
        let caret = self.caret();
        let within = self
            .mark
            .take()
            .map_or(0..text.len(), |m| m.at.min(caret)..m.at.max(caret));
        let all: Vec<_> = pattern
            .find_iter(&text[within.clone()])
            .map(|m| m.start() + within.start..m.end() + within.start)
            .take(MAX_MATCHES + 1)
            .collect();
        if all.len() > MAX_MATCHES {
            self.message = "Found in over a million places: mark a part of the text first".into();
            self.asks = true;
            return;
        }
        // From the caret to the end, then once around.
        let (after, before): (VecDeque<_>, VecDeque<_>) =
            all.into_iter().partition(|r| r.start >= caret);
        let mut rest = after;
        rest.extend(before);
        if rest.is_empty() {
            self.message = format!("\"{}\" not found", self.searched);
            return;
        }
        self.next_replacement(Replacing {
            rest,
            with,
            origin: caret,
            done: 0,
        });
    }

    /// Show the next match and ask, or finish.
    fn next_replacement(&mut self, r: Replacing) {
        match r.rest.front().cloned() {
            Some(next) => {
                self.go(Go::To(Motion::To(next.start)), false);
                self.found = Some(next);
                self.mode = Mode::Replace(r);
            }
            None => self.stop_replacing(&r),
        }
    }

    fn stop_replacing(&mut self, r: &Replacing) {
        self.go(Go::To(Motion::To(r.origin)), false);
        self.message = format!("Replaced {}", plural(r.done, "time"));
    }

    fn replace_key(&mut self, mut r: Replacing, key: &Key) {
        match key {
            Key::Char('y' | 'Y') => {
                let Some(at) = r.rest.pop_front() else {
                    return self.stop_replacing(&r);
                };
                let after = at.start + r.with.len();
                if let Err(e) = self.doc.replace(vec![(at.clone(), r.with.clone())], after) {
                    self.message = e.to_string();
                    return;
                }
                r.done += 1;
                let moved = |o: usize| {
                    if o >= at.end {
                        o - at.len() + r.with.len()
                    } else {
                        o.min(at.start)
                    }
                };
                for next in &mut r.rest {
                    *next = moved(next.start)..moved(next.end);
                }
                r.origin = moved(r.origin);
                self.next_replacement(r);
            }
            Key::Char('n' | 'N') => {
                r.rest.pop_front();
                self.next_replacement(r);
            }
            Key::Char('a' | 'A')
                if r.rest.len() > MAX_OPS_PER_TXN
                    || r.rest.len().saturating_mul(r.with.len()) > MAX_REQUEST_TEXT_BYTES =>
            {
                self.stop_replacing(&r);
                self.message = "Too much to replace at once (10000 places or 1 MB)".into();
            }
            Key::Char('a' | 'A') => {
                let mut ranges: Vec<_> = r.rest.drain(..).collect();
                ranges.sort_by_key(|m| m.start);
                let mut origin = r.origin;
                for m in ranges.iter().rev() {
                    if origin >= m.end {
                        origin = origin - m.len() + r.with.len();
                    } else if origin > m.start {
                        origin = m.start;
                    }
                }
                let n = ranges.len();
                let items = ranges.into_iter().map(|m| (m, r.with.clone())).collect();
                if let Err(e) = self.doc.replace(items, origin) {
                    self.message = e.to_string();
                    return;
                }
                r.done += n;
                r.origin = origin;
                self.stop_replacing(&r);
            }
            Key::Control(0x03) => self.stop_replacing(&r),
            _ => {
                self.found = r.rest.front().cloned();
                self.mode = Mode::Replace(r);
            }
        }
    }

    fn help_key(&mut self, top: usize, key: &Key) {
        let page = self.rows.saturating_sub(2).max(1);
        let last = HELP.len().saturating_sub(self.rows);
        self.mode = match motion(key) {
            Some((Go::To(Motion::Down), _)) => Mode::Help((top + 1).min(last)),
            Some((Go::To(Motion::Up), _)) => Mode::Help(top.saturating_sub(1)),
            Some((Go::Page { down: true }, _)) => Mode::Help((top + page).min(last)),
            Some((Go::Page { down: false }, _)) => Mode::Help(top.saturating_sub(page)),
            _ => Mode::Edit,
        };
    }

    // ---- Drawing ----

    fn position(&mut self) -> String {
        let text = self.doc.text();
        let caret = self.caret();
        let revision = self.doc.revision();
        let total = match self.total {
            Some((at, n)) if at == revision => n,
            _ => characters(text, text.len()),
        };
        let here = visual_of(text, &self.measure, caret);
        let end = visual_of(
            text,
            &self.measure,
            editor_model::model::content_end(text, here.line),
        );
        let before = characters(text, caret);
        let percent = |n: usize, of: usize| (n * 100).checked_div(of).unwrap_or(100);
        let out = format!(
            "line {}/{} ({}%), col {}/{}, char {}/{} ({}%)",
            here.line,
            text.line_count(),
            percent(here.line, text.line_count()),
            here.cells + 1,
            end.cells + 1,
            before,
            total,
            percent(before, total),
        );
        self.total = Some((revision, total));
        out
    }

    /// Keep the caret in sight: by a line at the edges, centred after a jump.
    fn scroll(&mut self) {
        let text = self.doc.text();
        let line = line_of(text, self.caret());
        let half = self.rows / 2;
        let last = self.top + self.rows - 1;
        if self.centre || line + half < self.top || line > last + half {
            self.top = line.saturating_sub(half);
        } else if line < self.top {
            self.top = line;
        } else if line > last {
            self.top = line + 1 - self.rows;
        }
        self.centre = false;
        // No blank rows below the end while there is text above.
        let lowest = (text.line_count() + 1).saturating_sub(self.rows);
        self.top = self.top.min(lowest).max(1);
    }

    /// The screen as it should now be, `rows` rows of at most `columns`.
    pub fn frame(&mut self, columns: usize, rows: usize) -> Frame {
        let columns = columns.max(1);
        let title = rows >= 3;
        let most = (rows / 2).max(1);
        // The bottom rows, and the cursor when it is in them.
        let mut cursor = None;
        let bottom: Vec<String> = match &self.mode {
            Mode::Prompt(p) => {
                let label = view::fit(&self.label(&p.want), (columns * 2 / 3).max(1));
                let used = view::width(&label);
                let room = columns.saturating_sub(used).max(1);
                let text = view::one_line(&p.text);
                let cells = visual_of(&text, &self.measure, p.at).cells;
                let first = view::first_cell(cells, room);
                cursor = Some((used + cells - first, 0));
                let typed = view::line(&text, &self.measure, 1, first, room, &[], false);
                vec![format!("\x1b[7m{label}\x1b[27m{typed}")]
            }
            Mode::Ask(question, _) => {
                let wrapped = view::wrap(question, columns);
                cursor = wrapped
                    .last()
                    .map(|r| (view::width(r).min(columns - 1), wrapped.len().min(most) - 1));
                let skip = wrapped.len().saturating_sub(most);
                wrapped.into_iter().skip(skip).collect()
            }
            Mode::Replace(_) => {
                vec![view::fit(
                    "Replace this one?  y yes  n no  a all the rest  ^C stop",
                    columns,
                )]
            }
            Mode::Help(_) => vec![view::fit("Any other key goes back", columns)],
            Mode::Edit => {
                let position = self.position();
                let message = self.message.clone();
                let room = columns.saturating_sub(view::width(&position));
                if message.is_empty() {
                    vec![view::fit(&position, columns)]
                } else if view::width(&message) + 2 <= room {
                    let gap = room - view::width(&message);
                    vec![format!(
                        "{}{}{position}",
                        view::fit(&message, room),
                        " ".repeat(gap)
                    )]
                } else {
                    let mut wrapped = view::wrap(&message, columns);
                    wrapped.truncate(most);
                    wrapped
                }
            }
        };
        self.rows = rows
            .saturating_sub(usize::from(title) + bottom.len())
            .max(1);
        if rows <= 1 && !matches!(self.mode, Mode::Edit) {
            return Frame {
                rows: bottom.into_iter().take(1).collect(),
                cursor: Some((cursor.map_or(0, |c| c.0).min(columns - 1), 0)),
            };
        }

        let mut out = Vec::with_capacity(rows);
        if title {
            let name = self
                .doc
                .path()
                .map_or_else(|| "New file".into(), |p| p.to_string_lossy().into_owned());
            let state = if self.doc.is_dirty() { "Modified " } else { "" };
            out.push(view::bar(" mix edit", &name, state, columns));
        }
        if let Mode::Help(top) = self.mode {
            out.extend(
                (top..top + self.rows).map(|n| view::fit(HELP.get(n).unwrap_or(&""), columns)),
            );
        } else {
            self.scroll();
            let text = self.doc.text();
            let caret = self.caret();
            let here = visual_of(text, &self.measure, caret);
            let first = view::first_cell(here.cells, columns);
            let mut reversed: Vec<Range<usize>> = self.found.iter().cloned().collect();
            if let Some(m) = self.mark {
                reversed.push(m.at.min(caret)..m.at.max(caret));
            }
            for line in self.top..self.top + self.rows {
                let first = if line == here.line { first } else { 0 };
                out.push(view::line(
                    text,
                    &self.measure,
                    line,
                    first,
                    columns,
                    &reversed,
                    true,
                ));
            }
            if cursor.is_none() {
                cursor = Some((
                    (here.cells - first).min(columns - 1),
                    here.line - self.top + usize::from(title),
                ));
                out.extend(bottom);
                out.truncate(rows);
                return Frame { rows: out, cursor };
            }
        }
        let edge = out.len();
        out.extend(bottom);
        out.truncate(rows);
        Frame {
            rows: out,
            cursor: cursor
                .map(|(column, row)| (column.min(columns - 1), (edge + row).min(rows - 1))),
        }
    }
}
