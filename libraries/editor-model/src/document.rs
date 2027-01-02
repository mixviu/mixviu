// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! An in-process document: the text editor without a daemon or a screen.
//!
//! [`Document`] owns an [`edit::buffer::Buffer`] (the same buffer the edit
//! service keeps), the editing model and the highlighter, and applies editing
//! commands to them. Undo groups typing the way the edit service does. The
//! desktop view (`editor::local`) and the terminal view (`editor-tty`) both
//! draw one of these.
//!
//! Open and save keep the file's byte-order mark and line endings; what else
//! a save keeps, and when it refuses, is `edit-disk`'s contract. A document
//! opened from disk refuses to save over a file that changed since.

use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use edit::anchor::Selection;
use edit::buffer::{Applied, Buffer, Cas, Eol, FileMeta, LaneSel, OpSpec, TxnRequest};
use edit::error::{CoreError, reason};
use edit::limits::MAX_BUFFER_BYTES;
use edit::origin::{Origin, OriginKind, Via};
use edit::pos::RangeSpec;
use edit::text::Text;
use edit::view::MeasureCfg;
pub use edit_disk::{Expect, InPlace, SaveError};

use crate::highlight::Highlight;
use crate::model::{EditCfg, EditCommand, EditorModel, line_comment_for};
use crate::types::{DeltaKind, LocalEdit, ViewDelta};

/// Largest file opened: the text limit plus a byte-order mark.
const MAX_FILE_BYTES: u64 = MAX_BUFFER_BYTES as u64 + 3;

/// Process-unique document identities.
static NEXT_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// The origin local edits are recorded under.
const LOCAL_LABEL: &str = "editor";

/// Lines scanned for the file's own indentation.
const INDENT_SCAN_LINES: usize = 1000;

/// Why a document could not be opened, edited or saved.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// Not UTF-8, too large, or another refusal of the buffer.
    Text(CoreError),
    /// Save without a path.
    NoPath,
    /// The file on disk is not as expected, or cannot be replaced safely.
    Disk(SaveError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Text(e) => f.write_str(&e.message),
            Self::NoPath => f.write_str("the document has no file yet"),
            Self::Disk(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<SaveError> for Error {
    fn from(e: SaveError) -> Self {
        match e {
            SaveError::Io(e) => Self::Io(e),
            e => Self::Disk(e),
        }
    }
}

impl From<CoreError> for Error {
    fn from(e: CoreError) -> Self {
        Self::Text(e)
    }
}

pub struct Document {
    buffer: Buffer,
    meta: FileMeta,
    path: Option<PathBuf>,
    /// Where `path` led when the text came from there.
    target: Option<PathBuf>,
    /// What a save to `path` must find there.
    disk: Expect,
    language: String,
    /// Tab inserts a tab: Makefiles, Go, and files already indented with tabs.
    indent_tabs: bool,
    model: EditorModel,
    highlight: Highlight,
    identity: u64,
    view_gen: u64,
    origin: Origin,
    /// The last edit the buffer refused, for the owner to report.
    refusal: Option<Error>,
}

/// Owned file bytes and document version, safe to write on a worker while
/// the original document remains visible and editable.
pub struct SaveSnapshot {
    identity: u64,
    revision: u64,
    path: PathBuf,
    target: Option<PathBuf>,
    bytes: Vec<u8>,
    disk: Expect,
}

#[derive(Debug)]
pub struct Saved {
    identity: u64,
    revision: u64,
    path: PathBuf,
    target: Option<PathBuf>,
    disk: Expect,
}

impl SaveSnapshot {
    pub fn write(self) -> Result<Saved, Error> {
        let target = led_to(&self.path, self.target.as_deref())?;
        refuse_read_only(&target)?;
        let (done, _) = edit_disk::save_or_write_over(&target, &self.bytes, &self.disk)?;
        Ok(Saved {
            identity: self.identity,
            revision: self.revision,
            path: self.path,
            target: Some(target),
            disk: Expect::Base(done.base),
        })
    }

    /// Supply an application's confined storage writer while retaining the
    /// document/revision receipt used by asynchronous saves.
    pub fn write_with(
        self,
        write: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
    ) -> Result<Saved, Error> {
        write(&self.path, &self.bytes)?;
        Ok(Saved {
            identity: self.identity,
            revision: self.revision,
            path: self.path,
            target: None,
            // That writer's own rules decide what it may replace.
            disk: Expect::Anything,
        })
    }
}

impl Document {
    /// A new, unsaved document holding `text`, highlighted as `language`
    /// (an edit-service language id such as `markdown`, `rust` or `text`).
    pub fn new(text: &str, language: &str) -> Result<Self, Error> {
        let (buffer, meta) = Buffer::from_bytes(text.as_bytes())?;
        let mut doc = Self::with_buffer(buffer, meta, None, language);
        doc.buffer.mark_saved();
        Ok(doc)
    }

    /// Open `path`. The language comes from its name and first line.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let target = match edit_disk::resolve(path) {
            Ok(target) => target,
            Err(e) => {
                // Reading mostly says more plainly what is wrong.
                edit_disk::read(path, MAX_FILE_BYTES)?;
                return Err(e.into());
            }
        };
        let (base, bytes) = edit_disk::read(&target, MAX_FILE_BYTES)?;
        let mut doc = Self::open_bytes(path, &bytes)?;
        doc.target = Some(target);
        doc.disk = Expect::Base(base);
        Ok(doc)
    }

    /// Open `path`, or start it empty when no such file exists yet.
    pub fn open_or_new(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        match Self::open(path) {
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                // Refuses a link to nothing and a missing directory now, not
                // when there is text to lose.
                let target = edit_disk::resolve(path)?;
                let mut doc = Self::open_bytes(path, b"")?;
                doc.target = Some(target);
                doc.disk = Expect::Absent;
                Ok(doc)
            }
            other => other,
        }
    }

    /// Open bytes already read through an application's storage authority.
    pub fn open_bytes(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        let (mut buffer, meta) = Buffer::from_bytes(bytes)?;
        buffer.mark_saved();
        let first_line =
            String::from_utf8_lossy(bytes.split(|b| *b == b'\n').next().unwrap_or_default());
        let language = edit::lang::detect(Some(path), &first_line);
        Ok(Self::with_buffer(
            buffer,
            meta,
            Some(path.to_path_buf()),
            language,
        ))
    }

    fn with_buffer(buffer: Buffer, meta: FileMeta, path: Option<PathBuf>, language: &str) -> Self {
        let indent_tabs = matches!(language, "go" | "makefile")
            || path.as_deref().is_some_and(is_makefile)
            || indents_with_tabs(buffer.text());
        Self {
            highlight: Highlight::for_language(language, path.as_deref()),
            buffer,
            meta,
            path,
            target: None,
            disk: Expect::Anything,
            language: language.to_string(),
            indent_tabs,
            model: EditorModel::default(),
            identity: NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed),
            view_gen: 0,
            origin: Origin::new(OriginKind::Human, LOCAL_LABEL),
            refusal: None,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn language(&self) -> &str {
        &self.language
    }

    pub fn text(&self) -> &Text {
        self.buffer.text()
    }

    /// The whole text as a string.
    pub fn contents(&self) -> String {
        let mut s = String::with_capacity(self.buffer.len());
        self.buffer.read(0..self.buffer.len(), &mut s);
        s
    }

    pub fn model(&self) -> &EditorModel {
        &self.model
    }

    /// The model, for the owner to set a selection or scroll directly.
    pub fn model_mut(&mut self) -> &mut EditorModel {
        &mut self.model
    }

    pub fn selection(&self) -> Selection {
        self.model.sel
    }

    /// Changed since it was opened or last saved.
    pub fn is_dirty(&self) -> bool {
        self.buffer.is_dirty()
    }

    /// A transport owner has saved this exact text. Preserve the cursor and
    /// undo history; newer, different edits must remain dirty.
    pub fn acknowledge_saved_text(&mut self, text: &str) -> bool {
        if self.contents() != text {
            return false;
        }
        self.buffer.mark_saved();
        true
    }

    pub fn save_snapshot(&self) -> Result<SaveSnapshot, Error> {
        Ok(SaveSnapshot {
            identity: self.identity,
            revision: self.buffer.rev(),
            path: self.path.clone().ok_or(Error::NoPath)?,
            target: self.target.clone(),
            bytes: self.bytes(),
            disk: self.disk,
        })
    }

    /// Acknowledge only the version actually written. Edits made during the
    /// write stay dirty, and a receipt cannot mark another document saved.
    pub fn complete_save(&mut self, saved: &Saved) -> bool {
        let current = saved.identity == self.identity
            && saved.revision == self.buffer.rev()
            && self.path.as_ref() == Some(&saved.path);
        if current {
            self.buffer.mark_saved();
        }
        // The file is this version now even when newer edits stay unsaved.
        if saved.identity == self.identity && self.path.as_ref() == Some(&saved.path) {
            self.disk = saved.disk;
            self.target.clone_from(&saved.target);
        }
        current
    }

    /// The last edit the buffer refused since this was last called (a paste
    /// over the 1 MiB request limit, for one).
    pub fn take_refusal(&mut self) -> Option<Error> {
        self.refusal.take()
    }

    /// Keep a refusal for [`Self::take_refusal`].
    pub fn refuse(&mut self, e: Error) {
        self.refusal = Some(e);
    }

    pub fn revision(&self) -> u64 {
        self.buffer.rev()
    }

    /// Process-unique, for state a view keys by document.
    pub fn identity(&self) -> u64 {
        self.identity
    }

    pub fn highlight(&self) -> &Highlight {
        &self.highlight
    }

    /// The line ending new lines get.
    pub fn eol(&self) -> &'static str {
        if self.meta.eol == Eol::Crlf {
            "\r\n"
        } else {
            "\n"
        }
    }

    /// The file's bytes as a save would write them.
    pub fn bytes(&self) -> Vec<u8> {
        self.buffer.to_bytes(&self.meta)
    }

    fn cfg(&self, measure: MeasureCfg) -> EditCfg {
        EditCfg {
            measure,
            insert_spaces: !self.indent_tabs,
            eol: self.eol(),
            line_comment: line_comment_for(&self.language),
        }
    }

    /// Run one editing or motion command, measured as the view draws.
    pub fn command(&mut self, c: EditCommand, measure: MeasureCfg) -> Result<(), Error> {
        let cfg = self.cfg(measure);
        match self.model.command(self.buffer.text(), &cfg, c) {
            Some(edit) => self.edit(edit),
            None => Ok(()),
        }
    }

    /// Replace ranges of the current text as one undo step and put the caret
    /// at `caret`, in the new text.
    pub fn replace(
        &mut self,
        items: Vec<(Range<usize>, String)>,
        caret: usize,
    ) -> Result<(), Error> {
        self.edit(LocalEdit {
            items,
            coalesce: false,
            caret_after: Selection {
                anchor: caret,
                head: caret,
            },
        })
    }

    fn edit(&mut self, edit: LocalEdit) -> Result<(), Error> {
        let ops = edit
            .items
            .into_iter()
            .map(|(r, text)| OpSpec::Replace {
                range: RangeSpec::Offsets([r.start, r.end]),
                text,
            })
            .collect();
        let req = TxnRequest {
            ops,
            cas: Cas::Latest,
            coalesce: edit.coalesce,
            cursor: None,
            op_id: None,
        };
        let applied = self.buffer.apply(req, &self.origin, via(), now_ms())?;
        self.delta(&applied, DeltaKind::Local);
        self.model.sel = edit.caret_after;
        Ok(())
    }

    /// Undo the last group of edits; nothing to undo is not an error.
    pub fn undo(&mut self) -> Result<(), Error> {
        match self
            .buffer
            .undo(LaneSel::Own, &self.origin, via(), now_ms())
        {
            Ok(applied) => {
                self.delta(&applied, DeltaKind::Undo);
                self.caret_after_history(&applied);
                Ok(())
            }
            Err(e) if e.reason == Some(reason::NOTHING_TO_UNDO) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Redo the last undone group; nothing to redo is not an error.
    pub fn redo(&mut self) -> Result<(), Error> {
        match self
            .buffer
            .redo(LaneSel::Own, &self.origin, via(), now_ms())
        {
            Ok(applied) => {
                self.delta(&applied, DeltaKind::Redo);
                self.caret_after_history(&applied);
                Ok(())
            }
            Err(e) if e.reason == Some(reason::NOTHING_TO_REDO) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Replace the whole text, as a reload from disk or a regenerated
    /// document: only the changed middle is replaced, it is recorded as a
    /// reload (Undo does not take it back), and it has no size limit beyond
    /// the buffer's.
    pub fn set_contents(&mut self, text: &str) -> Result<(), Error> {
        if let Some(applied) = self.buffer.reload_minimal(text, via(), now_ms())? {
            self.delta(&applied, DeltaKind::Reload);
            self.model.clamp(self.buffer.text());
        }
        Ok(())
    }

    fn delta(&mut self, applied: &Applied, kind: DeltaKind) {
        self.view_gen += 1;
        // No origin: the model marks other origins' changes, and every edit
        // here is the user's own.
        let d = ViewDelta {
            edits: applied.edits.clone(),
            origin: None,
            kind,
            rev: applied.rev,
            view_gen: self.view_gen,
        };
        self.model.apply_delta(&d);
        self.highlight.apply_delta(self.buffer.text(), &d);
    }

    /// After undo or redo the caret goes to the end of the last span it put
    /// back, or where it removed text.
    fn caret_after_history(&mut self, applied: &Applied) {
        let at = applied
            .changed
            .last()
            .map(|r| r.end)
            .or_else(|| applied.edits.last().map(|e| e.offset))
            .unwrap_or(self.model.sel.head)
            .min(self.buffer.len());
        self.model.sel = Selection {
            anchor: at,
            head: at,
        };
    }

    /// Where the document's own path led when its text came from there.
    pub fn target(&self) -> Option<&Path> {
        self.target.as_deref()
    }

    /// What a save to the document's own path must find there.
    pub fn disk(&self) -> Expect {
        self.disk
    }

    /// Write the document to its path. Refuses when the file is not the one
    /// that was opened. A file that cannot be replaced without changing its
    /// owner, links or attributes is written over, as these callers have nobody
    /// to ask.
    pub fn save(&mut self) -> Result<(), Error> {
        let path = self.path.clone().ok_or(Error::NoPath)?;
        refuse_read_only(&path)?;
        self.save_unasked(&path, self.target.clone(), self.disk)
    }

    /// Write the document to `path`, which becomes its path. A symbolic link
    /// stays a link: its target is written. Another path than its own is
    /// overwritten, as the person just chose it.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        refuse_read_only(path)?;
        let (at, expect) = if self.path.as_deref() == Some(path) {
            (self.target.clone(), self.disk)
        } else {
            (None, Expect::Anything)
        };
        self.save_unasked(path, at, expect)
    }

    fn save_unasked(
        &mut self,
        path: &Path,
        at: Option<PathBuf>,
        expect: Expect,
    ) -> Result<(), Error> {
        let target = writable_target(path, at.as_deref())?;
        let (saved, _) = edit_disk::save_or_write_over(&target, &self.bytes(), &expect)?;
        self.saved_as(path, target, &saved);
        Ok(())
    }

    fn saved_as(&mut self, path: &Path, target: PathBuf, saved: &edit_disk::Saved) {
        self.buffer.mark_saved();
        self.target = Some(target);
        self.disk = Expect::Base(saved.base);
        if self.path.as_deref() != Some(path) {
            self.path = Some(path.to_path_buf());
        }
    }

    /// A save for a caller that can ask. `in_place` writes
    /// over the file itself, after [`SaveError::NeedsInPlace`] and the
    /// person's agreement. A read-only file is refused only when the system
    /// would refuse this user. `at` is where `path` led when the person chose
    /// it. `false`: saved, but not yet safe from a power cut.
    pub fn save_to(
        &mut self,
        path: &Path,
        at: &Path,
        expect: Expect,
        in_place: bool,
    ) -> Result<bool, Error> {
        let target = writable_target(path, Some(at))?;
        let bytes = self.bytes();
        let saved = if in_place {
            edit_disk::save_in_place(&target, &bytes, &expect)?
        } else {
            edit_disk::save(&target, &bytes, &expect)?
        };
        self.saved_as(path, target, &saved);
        Ok(saved.durable)
    }
}

/// The file a save to `path` writes. A save replaces it, which its write
/// permission would not stop, so that is asked here.
fn writable_target(path: &Path, at: Option<&Path>) -> Result<PathBuf, Error> {
    let target = led_to(path, at)?;
    if target.exists() && !edit_disk::can_write(&target) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
    }
    Ok(target)
}

/// Where `path` leads, refused when that is no longer `at`: whoever may rename a
/// folder on the way could otherwise send the text, even root's, elsewhere.
fn led_to(path: &Path, at: Option<&Path>) -> Result<PathBuf, Error> {
    let target = edit_disk::resolve(path)?;
    if at.is_some_and(|at| at != target) {
        return Err(SaveError::Moved.into());
    }
    Ok(target)
}

/// The desktop's saves refuse a file marked read-only whoever runs them. Only
/// [`Document::save_to`] lets root past, as `sudo mix edit` must.
fn refuse_read_only(path: &Path) -> Result<(), Error> {
    if path.metadata().is_ok_and(|m| m.permissions().readonly()) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "file is read-only").into());
    }
    Ok(())
}

fn is_makefile(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    matches!(name, "Makefile" | "makefile" | "GNUmakefile")
        || path.extension().is_some_and(|e| e == "mk")
}

/// The first indented line among the first [`INDENT_SCAN_LINES`] starts with
/// a tab.
fn indents_with_tabs(text: &Text) -> bool {
    for line in 1..=text.line_count().min(INDENT_SCAN_LINES) {
        let Some(start) = text.line_start(line) else {
            break;
        };
        match text.chunk_at(start).first() {
            Some(b'\t') => return true,
            Some(b' ') => return false,
            _ => {}
        }
    }
    false
}

fn via() -> Via {
    Via {
        from: None,
        broker_origin: "local".into(),
        broker_peer: None,
        broker_service: None,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
