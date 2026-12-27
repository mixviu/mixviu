// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one place that reads blobd's bytes. Today that is its own file, which
//! this node's `blob` group may read. Whatever replaces that replaces
//! [`Files::open`], and nothing else.

use super::*;
use std::os::unix::fs::OpenOptionsExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_stream::Stream;

const READ_SIZE: u64 = 256 * 1024;
/// Pieces that wait for a client which reads slowly.
const AHEAD: usize = 2;
/// The longest for a whole download: this, and its length at the slowest rate.
const TIME: Duration = Duration::from_secs(600);
const SLOWEST: u64 = 64 * 1024;

pub(super) fn time_for(length: u64) -> Duration {
    TIME + Duration::from_secs(length / SLOWEST)
}

/// Verified to be the file that was asked for, but not read yet.
pub(super) struct Opened(std::fs::File);

impl Files {
    /// The size and type that maild recorded, when this account may have it.
    pub(super) async fn find(
        self: &Arc<Self>,
        set: SetId,
        hash: String,
    ) -> Result<Option<(String, u64)>, FileError> {
        let row =
            self.blocking(move |files| Ok(table::readable(&files.mds, &set, &hash, files.now())?));
        Ok(row.await?)
    }

    /// Open this blob. The caller has checked who asks.
    pub(super) async fn open(self: &Arc<Self>, hash: &str, size: u64) -> Result<Opened, FileError> {
        if !self.offered().await {
            return Err(FileError::Unavailable);
        }
        let args = json!({"blob": blob_id(hash)});
        let answer = match self.blobd.call("blob.path", args, CALL_WAIT).await {
            Ok(answer) => answer,
            Err(CallError::Refused(text)) => return Err(self.not_opened(hash, &text).await),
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
        let opened = self.blocking(move |_| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)?;
            let found = file.metadata()?;
            anyhow::ensure!(
                found.is_file() && found.len() == size,
                "it is not a file of the recorded size"
            );
            Ok(Opened(file))
        });
        match opened.await {
            Ok(opened) => Ok(opened),
            Err(err) => Err(self.not_opened(hash, &err.to_string()).await),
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

impl Opened {
    /// `length` bytes from `start`, a piece at a time. The open file stays
    /// readable even if the last pin goes meanwhile, but then its blocks count
    /// against nobody. So a task has the file, and closes it in time also when
    /// the client reads nothing and nobody polls this stream.
    pub(super) async fn stream(
        self,
        start: u64,
        length: u64,
    ) -> std::io::Result<impl Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static> {
        let mut file = tokio::fs::File::from_std(self.0);
        file.seek(std::io::SeekFrom::Start(start)).await?;
        let (pieces, mut ready) = mpsc::channel(AHEAD);
        tokio::spawn(tokio::time::timeout(time_for(length), async move {
            let mut left = length;
            while left > 0 {
                let mut piece = vec![0; left.min(READ_SIZE) as usize];
                left -= piece.len() as u64;
                let read = file.read_exact(&mut piece).await;
                let failed = read.is_err();
                // The other end goes away with the client.
                if pieces.send(read.map(|_| piece)).await.is_err() || failed {
                    return;
                }
            }
        }));
        Ok(async_stream::try_stream! {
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
        })
    }
}
