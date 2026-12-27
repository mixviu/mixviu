// SPDX-License-Identifier: MIT OR Apache-2.0

//! One upload: checks, then the staging file, then blobd, then its row.

use super::*;
use crate::mailstore::files::ChatFile;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncWriteExt;
use tokio_stream::{Stream, StreamExt};

/// An upload that no message uses is forgotten after this.
const KEPT: Duration = Duration::from_secs(24 * 3600);
/// The longest silence while the bytes come in.
const IDLE: Duration = Duration::from_secs(60);
/// Free space that an upload may not touch.
const SPARE: u64 = 256 * 1024 * 1024;
const WRITE_SIZE: usize = 1024 * 1024;
const SUFFIX: &str = ".upload";

/// blobd reads the staged file again to hash it, and copies it on a file
/// system without reflinks.
fn put_wait(size: u64) -> Duration {
    Duration::from_secs(30 + size / 10_000_000)
}

/// A staging file, gone when this is.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, "a staged upload was not removed");
        }
    }
}

/// Bytes that uploads in progress may still write.
struct Coming<'a>(&'a AtomicU64, u64);

impl<'a> Coming<'a> {
    fn new(total: &'a AtomicU64, size: u64) -> Self {
        total.fetch_add(size, Ordering::Relaxed);
        Self(total, size)
    }
}

impl Drop for Coming<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

fn free_space(directory: &Path) -> std::io::Result<u64> {
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path ends in NUL, and statvfs fills `stat` when it returns 0.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        stat.assume_init()
    };
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

fn write_error(err: std::io::Error) -> FileError {
    match err.kind() {
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => FileError::Space,
        _ => FileError::Other(err.into()),
    }
}

impl Files {
    /// Whether files may be used now: blobd answers, and it has no lane that
    /// could reach other nodes.
    pub(crate) async fn offered(&self) -> bool {
        self.blobd
            .call("blob.props.get", json!({"path": "lane"}), OFFER_WAIT)
            .await
            .is_ok_and(|lane| lane["bind"].as_str() == Some(""))
    }

    /// Uploads that a stop left behind. Run before the first upload.
    pub(crate) fn clear_stage(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.stage)?;
        for entry in std::fs::read_dir(&self.stage)? {
            let entry = entry?;
            if entry.file_name().as_bytes().ends_with(SUFFIX.as_bytes()) {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Room for two copies of all that is coming in: the staging file, and
    /// blobd's own where it can't share the blocks.
    fn space(&self) -> Result<(), FileError> {
        let free = free_space(&self.stage).map_err(|err| FileError::Other(err.into()))?;
        #[cfg(test)]
        let free = self.testing.free.lock().unwrap().unwrap_or(free);
        let coming = self.coming.load(Ordering::Relaxed);
        if free < coming.saturating_mul(2).saturating_add(SPARE) {
            return Err(FileError::Space);
        }
        Ok(())
    }

    /// Everything that can be refused before the first byte. `size` counts as
    /// coming in until the returned guard goes.
    async fn admit(&self, owner: &str, size: u64) -> Result<Coming<'_>, FileError> {
        if !self.offered().await {
            return Err(FileError::Unavailable);
        }
        self.room(owner, size).await?;
        let coming = Coming::new(&self.coming, size);
        self.space()?;
        Ok(coming)
    }

    async fn receive<B, E>(
        &self,
        size: u64,
        mut body: impl Stream<Item = Result<B, E>> + Unpin,
    ) -> Result<(Staged, String), FileError>
    where
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let path = self
            .stage
            .join(format!("{}{SUFFIX}", uuid::Uuid::new_v4().simple()));
        let mut options = tokio::fs::OpenOptions::new();
        let file = options
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map_err(write_error)?;
        let staged = Staged(path);
        // The directory's group is blobd's, whatever the umask says.
        file.set_permissions(std::fs::Permissions::from_mode(0o640))
            .await
            .map_err(write_error)?;
        let mut file = tokio::io::BufWriter::with_capacity(WRITE_SIZE, file);
        let mut hash = blake3::Hasher::new();
        let mut got = 0u64;
        loop {
            let chunk = tokio::time::timeout(IDLE, body.next())
                .await
                .map_err(|_| FileError::Incomplete)?;
            let Some(chunk) = chunk else { break };
            let chunk = chunk.map_err(|err| {
                tracing::debug!(%err, "an upload broke off");
                FileError::Incomplete
            })?;
            let chunk = chunk.as_ref();
            got += chunk.len() as u64;
            if got > size {
                return Err(FileError::Incomplete);
            }
            #[cfg(test)]
            if self
                .testing
                .full_after
                .lock()
                .unwrap()
                .is_some_and(|full| got > full)
            {
                return Err(write_error(std::io::ErrorKind::StorageFull.into()));
            }
            hash.update(chunk);
            file.write_all(chunk).await.map_err(write_error)?;
        }
        if got != size {
            return Err(FileError::Incomplete);
        }
        file.flush().await.map_err(write_error)?;
        Ok((staged, hash.finalize().to_hex().to_string()))
    }

    /// Take in one file for the account behind `set` and `owner`. Returns its
    /// row and when that runs out.
    pub(crate) async fn upload<B, E>(
        self: &Arc<Self>,
        set: SetId,
        owner: String,
        name: String,
        kind: String,
        size: u64,
        body: impl Stream<Item = Result<B, E>> + Unpin,
    ) -> Result<(ChatFile, i64), FileError>
    where
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
        let _coming = self.admit(&owner, size).await?;
        let (staged, hash) = self.receive(size, body).await?;
        let file = ChatFile {
            hash,
            name,
            kind,
            size,
        };
        let files = self.clone();
        // From here a client that goes away changes nothing.
        tokio::spawn(async move { files.keep(set, owner, file, staged).await })
            .await
            .map_err(|err| FileError::Other(err.into()))?
    }

    async fn keep(
        self: &Arc<Self>,
        set: SetId,
        owner: String,
        file: ChatFile,
        staged: Staged,
    ) -> Result<(ChatFile, i64), FileError> {
        // Two puts, each with a question after it.
        let wait = 2 * (put_wait(file.size) + CALL_WAIT);
        let lane = self.lane(&set).read_owned().await;
        let mut taken = self
            .hold(lane, set, owner, vec![file.hash.clone()], wait)
            .await?;
        let put = taken.put(&staged.0, &file).await;
        self.point("put");
        let filed = match put {
            Ok(()) => {
                let expires = self.now() + millis(KEPT);
                self.blocking(move |files| {
                    let expires = table::add_upload(&files.mds, &set, &file, expires)?;
                    Ok((file, expires))
                })
                .await
                .map_err(FileError::Other)
            }
            Err(err) => Err(err),
        };
        self.point("uploaded");
        taken.finish().await;
        filed
    }
}

impl Taken {
    /// Give blobd the staged bytes, pinned for this owner. It gets no name or
    /// type: it would show the first person's to everyone.
    async fn put(&mut self, staged: &Path, file: &ChatFile) -> Result<(), FileError> {
        let files = self.files.clone();
        for _ in 0..2 {
            let args = json!({"path": staged, "mode": "reflink", "owner": self.owner});
            let answer = files.blobd.call("blob.put", args, put_wait(file.size));
            match answer.await {
                Ok(answer) => {
                    if answer["blob"] == blob_id(&file.hash) && answer["size"] == file.size {
                        self.unknown = false;
                        return Ok(());
                    }
                    tracing::error!("blobd stored other bytes than the upload's");
                    return Err(FileError::Unavailable);
                }
                Err(CallError::Refused(text)) => {
                    files.room(&self.owner, file.size).await?;
                    files.space()?;
                    tracing::warn!(error = text, "blobd refused an upload");
                    return Err(FileError::Unavailable);
                }
                Err(CallError::Failed(text)) => {
                    if files.pinned(&self.owner, &file.hash).await {
                        self.unknown = false;
                        return Ok(());
                    }
                    // It may still take effect, also when the next is refused.
                    self.unknown = true;
                    tracing::warn!(error = text, "no answer to an upload's blob.put");
                }
            }
        }
        Err(FileError::Unavailable)
    }
}
