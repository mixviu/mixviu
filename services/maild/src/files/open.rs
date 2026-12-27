// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one place that reads blobd's bytes. Today that is its own file, which
//! this node's `blob` group may read. Whatever replaces that replaces
//! [`Files::open`], and nothing else.

use super::*;
use std::os::unix::fs::OpenOptionsExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_stream::Stream;

const READ_SIZE: u64 = 256 * 1024;

/// Verified to be the file that was asked for, but not read yet.
pub(super) struct Opened(std::fs::File);

impl Files {
    /// The size and type that maild recorded, when this account may have it.
    pub(super) async fn find(
        self: &Arc<Self>,
        set: SetId,
        hash: String,
    ) -> Result<Option<(String, u64)>, FileError> {
        let row = self.blocking(move |files| {
            Ok(table::readable(&files.mds, &set, &hash, files.now())?)
        });
        Ok(row.await?)
    }

    /// Open this blob. The caller has checked who asks.
    pub(super) async fn open(self: &Arc<Self>, hash: &str, size: u64) -> Result<Opened, FileError> {
        if !self.offered().await {
            return Err(FileError::Unavailable);
        }
        let unavailable = |err: &dyn std::fmt::Display| {
            tracing::warn!(%err, "a file in blobd could not be opened");
            FileError::Unavailable
        };
        let args = json!({"blob": blob_id(hash)});
        let answer = self.blobd.call("blob.path", args, CALL_WAIT).await;
        let answer = answer.map_err(|err| unavailable(&err))?;
        let path = PathBuf::from(answer["path"].as_str().unwrap_or_default());
        // blobd names its files by hash, so a wrong path can't be a right one.
        if !path.is_absolute() || path.file_name() != Some(hash.as_ref()) {
            return Err(unavailable(&"blobd gave another path"));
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
        opened.await.map_err(|err| unavailable(&err))
    }
}

impl Opened {
    /// `length` bytes from `start`, a piece at a time. The open file stays
    /// readable even if the last pin goes meanwhile.
    pub(super) async fn stream(
        self,
        start: u64,
        length: u64,
    ) -> std::io::Result<impl Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static> {
        let mut file = tokio::fs::File::from_std(self.0);
        file.seek(std::io::SeekFrom::Start(start)).await?;
        Ok(async_stream::try_stream! {
            let mut left = length;
            while left > 0 {
                let mut piece = vec![0; left.min(READ_SIZE) as usize];
                file.read_exact(&mut piece).await?;
                left -= piece.len() as u64;
                yield piece;
            }
        })
    }
}
