// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Capture file saving and default save destinations.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::Builder;

use crate::capture::encode::frame::Frame;

#[derive(Debug)]
pub struct SaveError {
    pub temp: PathBuf,
    pub cause: io::Error,
}

pub type SaveResult = Result<PathBuf, SaveError>;

/// Try a move on the caller's thread. Deliver the result there or, if a copy
/// is needed, on the save worker.
pub fn save_recording(
    temp: PathBuf,
    target: PathBuf,
    complete: impl Fn(SaveResult) + Clone + Send + 'static,
) {
    start_save(
        temp,
        target,
        Builder::new(),
        |from, to| fs::rename(from, to),
        copy_recording,
        complete,
    );
}

fn start_save(
    temp: PathBuf,
    target: PathBuf,
    builder: Builder,
    try_move: impl FnOnce(&Path, &Path) -> io::Result<()>,
    copy: impl FnOnce(&Path, &mut File) -> io::Result<()> + Send + 'static,
    complete: impl Fn(SaveResult) + Clone + Send + 'static,
) {
    if try_move(&temp, &target).is_ok() {
        complete(Ok(target));
        return;
    }

    let input = temp.clone();
    let worker_complete = complete.clone();
    let worker = move || {
        let result = copy_to_target(&input, &target, copy, File::sync_all);
        worker_complete(
            result
                .map(|()| target)
                .map_err(|cause| SaveError { temp: input, cause }),
        );
    };
    if let Err(error) = builder.name("viud-save".into()).spawn(worker) {
        complete(Err(SaveError {
            temp,
            cause: io::Error::other(format!("could not start the save worker ({error})")),
        }));
    }
}

fn copy_to_target(
    temp: &Path,
    target: &Path,
    copy: impl FnOnce(&Path, &mut File) -> io::Result<()>,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = partial_file_path(target, "save");
    // Stopping the compositor during the copy can leave this partial behind.
    let mut file = File::create_new(&partial)?;
    let copied = copy(temp, &mut file).and_then(|()| sync(&file));
    drop(file);
    if let Err(error) = copied.and_then(|()| fs::rename(&partial, target)) {
        if let Err(cleanup) = fs::remove_file(&partial) {
            warn!(
                "cannot remove partial recording {}: {cleanup}",
                partial.display()
            );
        }
        return Err(error);
    }
    if let Err(error) = remove_saved_source(temp, target) {
        warn!(
            "cannot remove saved recording's temp file {}: {error}",
            temp.display()
        );
    }
    Ok(())
}

/// After publishing, remove the source on a worker if it still names a
/// different file. The rename can leave both paths naming the published file
/// through different spellings of the same directory.
pub fn remove_saved_source(source: &Path, published: &Path) -> io::Result<()> {
    let source_entry = fs::symlink_metadata(source)?;
    let published_entry = fs::symlink_metadata(published)?;
    if (source_entry.dev(), source_entry.ino()) == (published_entry.dev(), published_entry.ino()) {
        return Ok(());
    }
    fs::remove_file(source)
}

pub(super) fn partial_file_path(target: &Path, kind: &str) -> PathBuf {
    static NEXT_PARTIAL: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT_PARTIAL.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(
        ".{}-{sequence}.viud-{kind}.tmp",
        std::process::id()
    ))
}

fn copy_recording(temp: &Path, file: &mut File) -> io::Result<()> {
    let mut source = File::open(temp)?;
    io::copy(&mut source, file)?;
    file.set_permissions(source.metadata()?.permissions())
}

/// Encode `frame` as a PNG at `path` (BGRA→RGBA swap). Creates parent dirs.
pub fn save_png(frame: &Frame, path: &Path) -> std::io::Result<()> {
    let mut rgba = frame.bgra.clone();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2); // BGRA -> RGBA
    }
    let img = image::RgbaImage::from_raw(frame.width, frame.height, rgba).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame dims/buffer mismatch",
        )
    })?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    img.save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// Default save directory for the media kind (XDG user dir, else ~/Pictures|Videos).
pub fn default_dir(video: bool) -> PathBuf {
    let key = if video {
        "XDG_VIDEOS_DIR"
    } else {
        "XDG_PICTURES_DIR"
    };
    if let Ok(d) = std::env::var(key)
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(if video { "Videos" } else { "Pictures" })
}

/// Timestamped default save path, e.g. `~/Pictures/viud-capture-1718000000.png`.
pub fn default_path(video: bool) -> PathBuf {
    let ext = if video { "mp4" } else { "png" };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    default_dir(video).join(format!("viud-capture-{ts}.{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    const RECORDING: &[u8] = b"the whole recording";

    struct Recording {
        root: PathBuf,
        temp: PathBuf,
        target: PathBuf,
    }

    impl Recording {
        fn new() -> Self {
            let root = partial_file_path(&std::env::temp_dir().join("recording"), "save-test");
            fs::create_dir(&root).unwrap();
            let temp = root.join("original.mp4");
            fs::write(&temp, RECORDING).unwrap();
            let target = root.join("saved.mp4");
            Self { root, temp, target }
        }
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn refuse_move(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::CrossesDevices.into())
    }

    #[test]
    fn recording_save_same_filesystem_moves_on_caller() {
        let files = Recording::new();
        let inode = fs::metadata(&files.temp).unwrap().ino();
        let caller = thread::current().id();
        let (tx, rx) = mpsc::channel();
        save_recording(files.temp.clone(), files.target.clone(), move |result| {
            tx.send((thread::current().id(), result)).unwrap();
        });
        let (completed_on, result) = rx.try_recv().expect("the move completes inline");
        assert_eq!(completed_on, caller);
        assert_eq!(result.unwrap(), files.target);
        assert_eq!(fs::metadata(&files.target).unwrap().ino(), inode);
        assert!(!files.temp.exists());
    }

    #[test]
    fn recording_save_refused_move_copies_on_worker() {
        let files = Recording::new();
        let caller = thread::current().id();
        let (tx, rx) = mpsc::channel();
        let target_during_copy = files.target.clone();
        let (copy_tx, copy_rx) = mpsc::channel();
        start_save(
            files.temp.clone(),
            files.target.clone(),
            Builder::new(),
            refuse_move,
            move |temp, output| {
                copy_tx
                    .send((
                        thread::current().id(),
                        thread::current().name().map(str::to_owned),
                        target_during_copy.exists(),
                    ))
                    .unwrap();
                copy_recording(temp, output)
            },
            move |result| tx.send(result).unwrap(),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap(),
            files.target
        );
        let (copied_on, worker, target_existed) = copy_rx.try_recv().unwrap();
        assert_ne!(copied_on, caller);
        assert_eq!(worker.as_deref(), Some("viud-save"));
        assert!(!target_existed);
        assert_eq!(fs::read(&files.target).unwrap(), RECORDING);
        assert!(!files.temp.exists());
        assert_eq!(fs::read_dir(&files.root).unwrap().count(), 1);
    }

    #[test]
    fn recording_save_copy_keeps_a_target_aliasing_the_source() {
        let files = Recording::new();
        let alias = files.root.join("alias");
        std::os::unix::fs::symlink(&files.root, &alias).unwrap();
        let target = alias.join(files.temp.file_name().unwrap());
        let (tx, rx) = mpsc::channel();
        start_save(
            files.temp.clone(),
            target.clone(),
            Builder::new(),
            refuse_move,
            copy_recording,
            move |result| tx.send(result).unwrap(),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap(),
            target
        );
        assert_eq!(fs::read(&target).unwrap(), RECORDING);
    }

    #[test]
    fn recording_save_failed_copy_preserves_source_and_existing_target() {
        for old_target in [None, Some(&b"older recording"[..])] {
            let files = Recording::new();
            if let Some(old_target) = old_target {
                fs::write(&files.target, old_target).unwrap();
            }
            let (tx, rx) = mpsc::channel();
            start_save(
                files.temp.clone(),
                files.target.clone(),
                Builder::new(),
                refuse_move,
                |_, output| {
                    output.write_all(b"partial bytes")?;
                    Err(io::Error::other("disk full"))
                },
                move |result| tx.send(result).unwrap(),
            );
            let error = rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap_err();
            assert_eq!(error.temp, files.temp);
            assert_eq!(error.cause.to_string(), "disk full");
            assert_eq!(fs::read(&files.temp).unwrap(), RECORDING);
            if let Some(old_target) = old_target {
                assert_eq!(fs::read(&files.target).unwrap(), old_target);
            } else {
                assert!(!files.target.exists());
            }
            assert_eq!(
                fs::read_dir(&files.root).unwrap().count(),
                1 + usize::from(old_target.is_some())
            );
        }
    }

    #[test]
    fn recording_save_sync_failure_preserves_source_and_target() {
        let files = Recording::new();
        fs::write(&files.target, b"older recording").unwrap();
        let result = copy_to_target(&files.temp, &files.target, copy_recording, |partial| {
            assert_eq!(partial.metadata().unwrap().len(), RECORDING.len() as u64);
            assert_eq!(fs::read(&files.target).unwrap(), b"older recording");
            assert_eq!(fs::read(&files.temp).unwrap(), RECORDING);
            Err(io::Error::other("writeback failed"))
        });
        assert_eq!(result.unwrap_err().to_string(), "writeback failed");
        assert_eq!(fs::read(&files.temp).unwrap(), RECORDING);
        assert_eq!(fs::read(&files.target).unwrap(), b"older recording");
        assert_eq!(fs::read_dir(&files.root).unwrap().count(), 2);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn recording_save_thread_start_failure_reports_source() {
        let files = Recording::new();
        let (tx, rx) = mpsc::channel();
        start_save(
            files.temp.clone(),
            files.target.clone(),
            Builder::new().stack_size(1 << 60),
            refuse_move,
            copy_recording,
            move |result| tx.send(result).unwrap(),
        );
        let error = rx
            .try_recv()
            .expect("thread start failure is reported inline")
            .unwrap_err();
        assert_eq!(error.temp, files.temp);
        assert!(
            error
                .cause
                .to_string()
                .contains("could not start the save worker")
        );
        assert_eq!(fs::read(&files.temp).unwrap(), RECORDING);
        assert!(!files.target.exists());
        assert_eq!(fs::read_dir(&files.root).unwrap().count(), 1);
    }
}
