// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one place that reads blobd's bytes. Today that is its own file, which
//! this node's `blob` group may read. Whatever replaces that replaces
//! [`Reading::open`], and nothing else.

use super::*;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::sync::MutexGuard;
use tokio_stream::Stream;

const READ_SIZE: u64 = 256 * 1024;
/// Pieces that wait for a client which reads slowly.
const AHEAD: usize = 2;
/// The longest for a download: this, and the time that the bytes handed over so
/// far need at the slowest rate.
const TIME: Duration = Duration::from_secs(600);
const SLOWEST: u64 = 64 * 1024;

pub(super) fn time_for(sent: u64) -> Duration {
    TIME + Duration::from_secs(sent / SLOWEST)
}

/// The downloads of one file by one account.
#[derive(Default)]
pub(super) struct Readers {
    count: usize,
    /// A give-back left the pin because of them.
    pin_left: bool,
}

/// One download, until its file is closed. That long the file keeps its pin,
/// and so its place in the account's share, whatever else is deleted.
///
/// It is counted before [`Reading::find`] asks whether the account has the
/// file. A give-back goes the other way: it settles what the account no longer
/// has, then asks for downloads, and until it ends the account's lane lets
/// nothing new in. So it sees this download, or this download finds no file,
/// and neither waits for the other.
pub(super) struct Reading {
    files: Arc<Files>,
    set: SetId,
    hash: String,
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut all = self.files.readers();
        let key = (self.set, std::mem::take(&mut self.hash));
        let Some(readers) = all.get_mut(&key) else {
            return;
        };
        readers.count -= 1;
        if readers.count == 0 {
            let pin_left = readers.pin_left;
            all.remove(&key);
            if pin_left {
                self.files.look(self.set);
            }
        }
    }
}

/// Verified to be the file that was asked for, but not read yet. The file is
/// closed before its download is forgotten: fields go in this order.
pub(super) struct Opened {
    file: std::fs::File,
    _reading: Reading,
}

impl Files {
    fn readers(&self) -> MutexGuard<'_, HashMap<(SetId, String), Readers>> {
        self.readers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether this account has a download of the file, whose end is then a
    /// reason to look at its pins.
    pub(super) fn is_read(&self, set: SetId, hash: &str) -> bool {
        let mut all = self.readers();
        let readers = all.get_mut(&(set, hash.to_owned()));
        readers.is_some_and(|readers| {
            readers.pin_left = true;
            true
        })
    }

    /// Begin a download, before anything else is known of the file.
    pub(super) fn reading(self: &Arc<Self>, set: SetId, hash: &str) -> Reading {
        let hash = hash.to_owned();
        self.readers().entry((set, hash.clone())).or_default().count += 1;
        Reading {
            files: self.clone(),
            set,
            hash,
        }
    }

    /// Why not: for good when blobd says that the bytes are gone, and just now
    /// for anything else.
    async fn not_opened(&self, hash: &str, error: &str) -> FileError {
        let args = json!({"blob": blob_id(hash)});
        let stat = self.blobd.call("blob.stat", args, CALL_WAIT).await;
        let gone = stat.is_ok_and(|stat| stat["present"] == false);
        tracing::warn!(error, gone, "a file in blobd could not be opened");
        if gone {
            FileError::Gone
        } else {
            FileError::Unavailable
        }
    }
}

impl Reading {
    /// The size and type that maild recorded, when this account may have it.
    pub(super) async fn find(&self) -> Result<Option<(String, u64)>, FileError> {
        let (set, hash) = (self.set, self.hash.clone());
        let row = self
            .files
            .blocking(move |files| Ok(table::readable(&files.mds, &set, &hash, files.now())?));
        Ok(row.await?)
    }

    /// Open the file. The caller has checked who asks.
    pub(super) async fn open(self, size: u64) -> Result<Opened, FileError> {
        let (files, hash) = (self.files.clone(), self.hash.clone());
        if !files.offered().await {
            return Err(FileError::Unavailable);
        }
        let args = json!({"blob": blob_id(&hash)});
        let answer = match files.blobd.call("blob.path", args, CALL_WAIT).await {
            Ok(answer) => answer,
            Err(CallError::Refused(text)) => return Err(files.not_opened(&hash, &text).await),
            Err(CallError::Failed(text)) => {
                tracing::warn!(error = text, "blobd gave no path to a file");
                return Err(FileError::Unavailable);
            }
        };
        let path = PathBuf::from(answer["path"].as_str().unwrap_or_default());
        // blobd names its files by hash, so a wrong path can't be a right one.
        if !path.is_absolute() || path.file_name() != Some(hash.as_ref()) {
            tracing::error!("blobd gave the path of another file");
            return Err(FileError::Unavailable);
        }
        let opened = files.blocking(move |_| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            let found = file.metadata()?;
            anyhow::ensure!(
                found.is_file() && found.len() == size,
                "it is not a file of the recorded size"
            );
            Ok(Opened {
                file,
                _reading: self,
            })
        });
        match opened.await {
            Ok(opened) => Ok(opened),
            Err(err) => Err(files.not_opened(&hash, &err.to_string()).await),
        }
    }
}

impl Opened {
    fn read(&self, start: u64, length: usize) -> std::io::Result<Vec<u8>> {
        let mut piece = vec![0; length];
        self.file.read_exact_at(&mut piece, start)?;
        Ok(piece)
    }

    /// `length` bytes from `start`, a piece at a time. A task has the file, and
    /// closes it in time also when the client reads nothing and nobody polls
    /// this stream.
    pub(super) fn stream(
        self,
        start: u64,
        length: u64,
    ) -> impl Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static {
        let (pieces, mut ready) = mpsc::channel(AHEAD);
        let opened = Arc::new(self);
        tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            let mut sent = 0;
            while sent < length {
                let size = (length - sent).min(READ_SIZE) as usize;
                // A read that outlives this task still has the file open, and
                // so a part of `opened`.
                let file = opened.clone();
                let read = tokio::task::spawn_blocking(move || file.read(start + sent, size));
                let hand_over = async {
                    let read = read.await.unwrap_or_else(|err| Err(err.into()));
                    let whole = read.is_ok();
                    // The other end goes away with the client.
                    pieces.send(read).await.is_ok() && whole
                };
                let end = started + time_for(sent);
                if tokio::time::timeout_at(end, hand_over).await != Ok(true) {
                    return;
                }
                sent += size as u64;
            }
        });
        async_stream::try_stream! {
            let mut left = length;
            while left > 0 {
                // An early end must not look like a whole file.
                let piece: std::io::Result<Vec<u8>> = ready
                    .recv()
                    .await
                    .unwrap_or_else(|| Err(std::io::ErrorKind::TimedOut.into()));
                let piece = piece?;
                left -= piece.len() as u64;
                yield piece;
            }
        }
    }
}
