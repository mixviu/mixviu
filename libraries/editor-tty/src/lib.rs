// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The terminal text editor: `mix edit FILE`.
//!
//! A terminal view of [`editor_model::document::Document`], the document the
//! desktop editor panes use, with the keys of `nano -t -x -c`: Ctrl+X saves
//! and leaves without asking, no key list takes up rows, and the position
//! always shows. Behaviour is nano's where fingers would notice; no code,
//! help text or syntax file of nano is used.
//!
//! [`editor::Editor`] turns keys into edits and frames and never touches the
//! terminal, so it is tested without one. [`run`] gives it a [`tty::Screen`].
//!
//! Text is not lost when a save fails (the editor stays open), when the file
//! changed on disk (it asks), or when the terminal goes away (the text goes to
//! `NAME.save`, readable by its owner only).

mod editor;
mod view;

use std::ffi::OsStr;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use edit_disk::{SaveError, SpareCopy};
use editor_model::document::Document;
use tty::{Input, Screen};

pub use editor::Editor;

/// What to open and where to put the cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Target {
    /// `None`: a new document that asks for its name when saved.
    pub path: Option<PathBuf>,
    /// 1-based; negative counts from the end.
    pub line: Option<i64>,
    /// 1-based screen column.
    pub column: Option<usize>,
}

impl Target {
    /// `[+LINE[,COLUMN]] [FILE]`, as nano takes it. `None`: something else.
    pub fn parse(args: &[String]) -> Option<Self> {
        let (position, rest) = match args.split_first() {
            Some((first, rest)) if first.starts_with('+') => (Some(&first[1..]), rest),
            _ => (None, args),
        };
        let path = match rest {
            [] => None,
            // Not with a position too: three arguments are the exact edit.
            [dashes, path] if dashes == "--" && position.is_none() => Some(path),
            [path] if !path.is_empty() && (!path.starts_with('-') || path.len() == 1) => Some(path),
            _ => return None,
        };
        let (line, column) = match position {
            Some(p) => editor::parse_position(p)?,
            None => (None, None),
        };
        Some(Self {
            path: path.map(PathBuf::from),
            line,
            column,
        })
    }
}

/// Whether the editor can run: standard input and output are a terminal.
pub fn available() -> bool {
    Screen::available()
}

/// Edit until the person leaves. Errors are for the caller to print, after the
/// terminal is back to normal, as is a warning about a save that succeeded.
pub fn run(target: &Target) -> Result<Option<String>, String> {
    let shown = |path: &Path| path.display().to_string();
    let doc = match &target.path {
        Some(path) => Document::open_or_new(path).map_err(|e| format!("{}: {e}", shown(path)))?,
        None => Document::new("", "text").map_err(|e| e.to_string())?,
    };
    let mut editor = Editor::new(doc);
    if target.line.is_some() || target.column.is_some() {
        editor.go_to(target.line, target.column);
    }
    let mut screen = Screen::open(edit::limits::MAX_REQUEST_TEXT_BYTES)
        .map_err(|e| format!("cannot use this terminal: {e}"))?;
    let ended = catch_unwind(AssertUnwindSafe(|| session(&mut editor, &mut screen)));
    drop(screen);
    let why = match ended {
        Ok(Ok(true)) => return Ok(editor.warning().map(str::to_string)),
        Ok(Ok(false)) => "interrupted, or the terminal went away".to_string(),
        Ok(Err(e)) => format!("the terminal failed: {e}"),
        Err(_) => "the editor failed (a bug)".to_string(),
    };
    if !editor.is_dirty() {
        return Err(why);
    }
    Err(match keep_copy(editor.target(), &editor.bytes()) {
        Ok(copy) => format!("{why}; your unsaved text is in {}", shown(&copy.path)),
        Err(e) => format!("{why}; your unsaved text could not be kept: {e}"),
    })
}

/// `false`: the terminal went away.
fn session(editor: &mut Editor, screen: &mut Screen) -> io::Result<bool> {
    while !editor.finished() {
        // Keys that arrived together are drawn once.
        let input = match screen.buffered() {
            Some(key) => Input::Key(key),
            None => {
                let (columns, rows) = screen.size();
                screen.draw(&editor.frame(columns, rows))?;
                screen.wait_input()?
            }
        };
        match input {
            Input::Key(key) => {
                if editor.key(&key) {
                    screen.repaint();
                }
                if editor.asks() {
                    let (columns, rows) = screen.size();
                    screen.draw(&editor.frame(columns, rows))?;
                    screen.forget_input();
                }
            }
            Input::Resize => {}
            Input::Hangup => return Ok(false),
        }
    }
    Ok(true)
}

/// Beside the file itself (`target` is resolved); where that fails, under the
/// home directory.
pub(crate) fn keep_copy(target: Option<&Path>, bytes: &[u8]) -> Result<SpareCopy, SaveError> {
    let name = target
        .and_then(Path::file_name)
        .unwrap_or(OsStr::new("mix-edit"));
    let within = |folder: &Path| -> Result<SpareCopy, SaveError> {
        edit_disk::save_copy(&std::fs::canonicalize(folder)?.join(name), bytes)
    };
    let beside = match target {
        Some(target) => edit_disk::save_copy(target, bytes),
        None => within(Path::new(".")),
    };
    beside.or_else(|first| match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => within(Path::new(&home)).map_err(|_| first),
        _ => Err(first),
    })
}

#[cfg(test)]
mod tests;
