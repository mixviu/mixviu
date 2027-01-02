// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! An in-process document in an egui view: [`editor_model::document`], which
//! the terminal editor shares, plus drawing and the widget's events.
//!
//! ```ignore
//! let mut doc = editor::local::Document::open("notes.md")?;
//! let palette = editor::Palette::from_theme(&theme);
//! let view = editor::View::prose();
//! doc.show(ui, &palette, &view);
//! if let Some(refusal) = doc.take_refusal() { /* tell the user */ }
//! if doc.is_dirty() { /* offer to save */ }
//! ```

use std::ops::{Deref, DerefMut};
use std::path::Path;

use editor_model::document;
pub use editor_model::document::{Error, SaveSnapshot, Saved};

#[cfg(test)]
use crate::Selection;
use crate::{Doc, EditCommand, Event, Output, Palette, View};

/// The shared document, with a desktop view.
pub struct Document(document::Document);

impl Deref for Document {
    type Target = document::Document;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Document {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Document {
    /// A new, unsaved document holding `text`, highlighted as `language`
    /// (an edit-service language id such as `markdown`, `rust` or `text`).
    pub fn new(text: &str, language: &str) -> Result<Self, Error> {
        document::Document::new(text, language).map(Self)
    }

    /// Open `path`. The language comes from its name and first line.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        document::Document::open(path).map(Self)
    }

    /// Open bytes already read through an application's storage authority.
    pub fn open_bytes(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        document::Document::open_bytes(path, bytes).map(Self)
    }

    /// Run one editing or motion command.
    pub fn command(&mut self, c: EditCommand, view: &View) -> Result<(), Error> {
        self.0.command(c, view.measure())
    }

    /// The borrowed view the widget draws.
    pub fn doc(&self) -> Doc<'_> {
        Doc {
            text: self.0.text(),
            identity: self.0.identity(),
            revision: self.0.revision(),
            model: self.0.model(),
            highlight: Some(self.0.highlight()),
            diagnostics: &[],
        }
    }

    /// Show the editor in `ui` and apply what it asks for. The widget's
    /// state (scroll, drag, composition) is keyed by this document.
    pub fn show(&mut self, ui: &mut egui::Ui, palette: &Palette, view: &View) -> Output {
        self.show_as(ui, self.0.identity(), palette, view)
    }

    /// [`Self::show`] in a pane with its own id, for an editor that shows one
    /// document after another: the pane notices the switch, so input meant
    /// for the previous document never reaches this one.
    pub fn show_as(
        &mut self,
        ui: &mut egui::Ui,
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        palette: &Palette,
        view: &View,
    ) -> Output {
        let out = crate::show(ui, id_salt, &self.doc(), palette, view);
        for e in &out.events {
            self.apply(e, view);
        }
        out
    }

    /// Apply one widget event. A refusal is kept for [`Self::take_refusal`].
    pub fn apply(&mut self, event: &Event, view: &View) {
        let result = match event {
            Event::Command(c) => self.command(c.clone(), view),
            Event::Scrolled(s) => {
                self.0.model_mut().scroll = *s;
                Ok(())
            }
            Event::Preedit(p) => {
                self.0.model_mut().set_preedit(!p.is_empty());
                Ok(())
            }
            Event::Undo => self.0.undo(),
            Event::Redo => self.0.redo(),
            Event::Focus(_) | Event::Layout(_) | Event::Clipboard(_) => Ok(()),
        };
        if let Err(e) = result {
            self.0.refuse(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Motion;
    use std::fs;

    fn view() -> View {
        View::default()
    }

    fn run(doc: &mut Document, c: EditCommand) {
        doc.command(c, &view()).unwrap();
    }

    fn typed(doc: &mut Document, s: &str) {
        for c in s.chars() {
            run(doc, EditCommand::Insert(c.to_string()));
        }
    }

    fn to(offset: usize) -> EditCommand {
        EditCommand::Move {
            to: Motion::To(offset),
            extend: false,
        }
    }

    #[test]
    fn typing_undo_and_redo() {
        let mut doc = Document::new("", "text").unwrap();
        assert!(!doc.is_dirty());
        typed(&mut doc, "hello");
        assert_eq!(doc.contents(), "hello");
        assert_eq!(doc.selection().head, 5);
        assert!(doc.is_dirty());
        run(&mut doc, EditCommand::Newline);
        typed(&mut doc, "world");
        assert_eq!(doc.contents(), "hello\nworld");
        doc.undo().unwrap();
        assert_ne!(
            doc.contents(),
            "hello\nworld",
            "undo takes the last group back"
        );
        while !doc.contents().is_empty() {
            let before = doc.contents();
            doc.undo().unwrap();
            assert_ne!(
                doc.contents(),
                before,
                "every undo changes something until empty"
            );
        }
        doc.undo().unwrap();
        assert!(
            doc.take_refusal().is_none(),
            "nothing to undo is no refusal"
        );
        doc.redo().unwrap();
        assert!(!doc.contents().is_empty());
        assert!(doc.selection().head <= doc.text().len());
    }

    #[test]
    fn selections_and_deletes() {
        let mut doc = Document::new("one two three", "text").unwrap();
        run(&mut doc, EditCommand::SelectWord(5));
        assert_eq!(doc.selection(), Selection { anchor: 4, head: 7 });
        run(&mut doc, EditCommand::Delete);
        assert_eq!(doc.contents(), "one  three");
        run(
            &mut doc,
            EditCommand::Move {
                to: Motion::DocEnd,
                extend: false,
            },
        );
        run(&mut doc, EditCommand::DeleteWordLeft);
        assert_eq!(doc.contents(), "one  ");
    }

    #[test]
    fn refusals_are_kept_for_the_owner() {
        let mut doc = Document::new("", "text").unwrap();
        let huge = "x".repeat(edit::limits::MAX_REQUEST_TEXT_BYTES + 1);
        doc.apply(&Event::Command(EditCommand::Insert(huge.clone())), &view());
        assert!(matches!(doc.take_refusal(), Some(Error::Text(_))));
        assert_eq!(doc.contents(), "");
        doc.set_contents(&huge).unwrap();
        assert_eq!(
            doc.contents().len(),
            huge.len(),
            "a reload has no request limit"
        );
    }

    #[test]
    fn tabs_follow_makefiles_and_the_file_itself() {
        let dir = tempfile::tempdir().unwrap();
        let make = dir.path().join("Makefile");
        fs::write(&make, "all:\n").unwrap();
        let mut doc = Document::open(&make).unwrap();
        run(&mut doc, to(5));
        run(&mut doc, EditCommand::Tab);
        assert_eq!(doc.contents(), "all:\n\t");
        let mut doc = Document::new("fn x() {\n\tgo();\n}\n", "rust").unwrap();
        run(&mut doc, to(0));
        run(&mut doc, EditCommand::Tab);
        assert!(
            doc.contents().starts_with('\t'),
            "indented with tabs already"
        );
        let mut doc = Document::new("a:\n  b: 1\n", "yaml").unwrap();
        run(&mut doc, to(0));
        run(&mut doc, EditCommand::Tab);
        assert!(doc.contents().starts_with(' '));
    }

    #[test]
    fn save_keeps_line_endings_bom_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        fs::write(&path, b"\xEF\xBB\xBFone\r\ntwo\r\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut doc = Document::open(&path).unwrap();
        assert_eq!(doc.language(), "markdown");
        run(&mut doc, to(3));
        run(&mut doc, EditCommand::Newline);
        typed(&mut doc, "1.5");
        assert!(doc.is_dirty());
        doc.save().unwrap();
        assert!(!doc.is_dirty());
        assert_eq!(
            fs::read(&path).unwrap(),
            b"\xEF\xBB\xBFone\r\n1.5\r\ntwo\r\n"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["notes.md"], "no temporary file is left");
    }

    #[test]
    fn snapshot_save_keeps_the_view_and_does_not_mark_new_edits_clean() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("macro.mix");
        fs::write(&path, b"\xEF\xBB\xBFone\r\n").unwrap();
        let mut doc = Document::open(&path).unwrap();
        typed(&mut doc, "first ");
        let selection = doc.selection();
        let snapshot = doc.save_snapshot().unwrap();
        typed(&mut doc, "second ");
        let saved = snapshot.write().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"\xEF\xBB\xBFfirst one\r\n");
        assert!(!doc.complete_save(&saved));
        assert!(doc.is_dirty());
        assert_eq!(doc.contents(), "first second one\r\n");
        assert!(doc.selection().head > selection.head);
        let mut other = Document::open(&path).unwrap();
        assert!(!other.complete_save(&saved));
        let saved = doc.save_snapshot().unwrap().write().unwrap();
        assert!(doc.complete_save(&saved));
        assert!(!doc.is_dirty());
        assert_eq!(doc.contents(), "first second one\r\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_made_read_only_after_open_is_not_replaced_by_either_save_api() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("readonly.mix");
        fs::write(&path, "original").unwrap();
        let mut doc = Document::open(&path).unwrap();
        typed(&mut doc, "edit ");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        assert!(doc.save().is_err());
        assert!(doc.save_snapshot().unwrap().write().is_err());
        assert!(doc.is_dirty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o444
        );
    }

    #[test]
    fn save_writes_through_a_link_and_never_follows_a_stray_temporary_name() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.md");
        let link = dir.path().join("link.md");
        fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let victim = dir.path().join("victim");
        fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join("link.md.saving")).unwrap();
        let mut doc = Document::open(&link).unwrap();
        run(&mut doc, to(3));
        typed(&mut doc, "!");
        doc.save().unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "old!");
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(doc.path(), Some(link.as_path()));
    }

    /// Nobody can be asked here, and a refusal would leave no way to save.
    #[test]
    fn a_file_with_two_names_is_saved_under_both() {
        let dir = tempfile::tempdir().unwrap();
        let (path, other) = (dir.path().join("a.md"), dir.path().join("b.md"));
        fs::write(&path, "one").unwrap();
        fs::hard_link(&path, &other).unwrap();
        let mut doc = Document::open(&path).unwrap();
        typed(&mut doc, "1 ");
        doc.save().unwrap();
        assert!(!doc.is_dirty());
        assert_eq!(fs::read_to_string(&other).unwrap(), "1 one");
        typed(&mut doc, "2 ");
        let saved = doc.save_snapshot().unwrap().write().unwrap();
        assert!(doc.complete_save(&saved));
        assert_eq!(fs::read_to_string(&other).unwrap(), "1 2 one");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_new_document_needs_a_path_to_save() {
        let mut doc = Document::new("x", "text").unwrap();
        assert!(matches!(doc.save(), Err(Error::NoPath)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.txt");
        doc.save_as(&path).unwrap();
        assert_eq!(doc.path(), Some(path.as_path()));
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
    }

    #[test]
    fn transport_acknowledgement_preserves_new_edits_selection_and_undo() {
        let mut doc = Document::new("", "mix").unwrap();
        typed(&mut doc, "first");
        let saved = doc.contents();
        let selection = doc.selection();
        assert!(doc.acknowledge_saved_text(&saved));
        assert!(!doc.is_dirty());
        assert_eq!(doc.selection(), selection);
        typed(&mut doc, " second");
        let edited = doc.contents();
        assert!(!doc.acknowledge_saved_text(&saved));
        assert!(doc.is_dirty());
        doc.undo().unwrap();
        assert_ne!(doc.contents(), edited);
    }

    #[test]
    fn markdown_is_highlighted() {
        let doc = Document::new("# Title\n\nSome *text*.\n", "markdown").unwrap();
        let mut budget = editor_model::highlight::SliceBudget::default();
        let spans = doc
            .doc()
            .highlight
            .unwrap()
            .with_spans(doc.text(), 1, &mut budget, |s| s.map(<[_]>::to_vec))
            .unwrap();
        assert!(!spans.is_empty(), "the heading has spans");
    }
}
