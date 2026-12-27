// SPDX-License-Identifier: MIT OR Apache-2.0

//! One upload: checks, then the staging file, then blobd, then its row.

use super::*;
use crate::mailstore::files::ChatFile;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;
use tokio::io::AsyncWriteExt;
use tokio_stream::{Stream, StreamExt};

/// An upload that no message uses is forgotten after this.
const KEPT: Duration = Duration::from_secs(24 * 3600);
/// The longest silence while the bytes come in.
const IDLE: Duration = Duration::from_secs(60);
/// The longest for all the bytes: this, and their length at the slowest rate.
const TIME: Duration = Duration::from_secs(600);
const SLOWEST: u64 = 256 * 1024;
/// One account's uploads in progress. blobd takes eight at a time from all.
pub(super) const MAX_AT_ONCE: usize = 4;
/// Free space that an upload may not touch.
const SPARE: u64 = 256 * 1024 * 1024;
const WRITE_SIZE: usize = 1024 * 1024;
const SUFFIX: &str = ".upload";

/// blobd reads the staged file again to hash it, and copies it on a file
/// system without reflinks.
fn put_wait(size: u64) -> Duration {
    Duration::from_secs(30 + size / 10_000_000)
}

pub(super) fn time_for(size: u64) -> Duration {
    TIME + Duration::from_secs(size / SLOWEST)
}

/// A staging file, gone when this is. Only then does its reservation end.
struct OnDisk {
    path: PathBuf,
    reserved: Reserved,
}

impl Drop for OnDisk {
    fn drop(&mut self) {
        self.reserved.files.slow("remove_file");
        if let Err(err) = std::fs::remove_file(&self.path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, "a staged upload was not removed");
        }
    }
}

/// The staging file of one upload. To remove gigabytes can take a while, so
/// that always has a thread of its own, also when the client goes away.
struct Staged(Option<OnDisk>);

impl Staged {
    /// Returns when the file is gone.
    async fn remove(mut self) {
        let file = self.0.take();
        let _ = tokio::task::spawn_blocking(move || drop(file)).await;
    }

    fn path(&self) -> &Path {
        self.0.as_ref().map_or(Path::new(""), |file| &file.path)
    }

    fn wrote(&mut self, bytes: usize) {
        if let Some(file) = &mut self.0 {
            file.reserved.wrote(bytes);
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(file) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || drop(file));
        }
    }
}

/// Uploads in progress. The sums are wide because a client may claim any
/// length.
#[derive(Default)]
pub(super) struct Arriving {
    /// Bytes that they may still write to the disk, blobd's copies included.
    pub(super) to_write: u128,
    /// How many each owner has, and their whole length.
    pub(super) owners: HashMap<String, (usize, u128)>,
}

/// One upload's part of [`Arriving`].
struct Reserved {
    files: Arc<Files>,
    owner: String,
    size: u64,
    to_write: u128,
}

impl Reserved {
    /// Returns also the length of all this owner's uploads in progress.
    fn new(files: &Arc<Files>, owner: &str, size: u64) -> Result<(Self, u64), FileError> {
        let mut arriving = files.arriving();
        let (uploads, bytes) = arriving.owners.entry(owner.into()).or_default();
        if *uploads >= MAX_AT_ONCE {
            return Err(FileError::Busy);
        }
        *uploads += 1;
        *bytes += u128::from(size);
        let all = u64::try_from(*bytes).unwrap_or(u64::MAX);
        drop(arriving);
        let reserved = Self {
            files: files.clone(),
            owner: owner.into(),
            size,
            to_write: 0,
        };
        Ok((reserved, all))
    }

    /// Room for two copies: the staging file, and blobd's own where it can't
    /// share the blocks.
    async fn space(&mut self) -> Result<(), FileError> {
        self.to_write = 2 * u128::from(self.size);
        self.files.arriving().to_write += self.to_write;
        self.files.space().await
    }

    fn wrote(&mut self, bytes: usize) {
        let bytes = self.to_write.min(bytes as u128);
        self.to_write -= bytes;
        self.files.arriving().to_write -= bytes;
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        let mut arriving = self.files.arriving();
        arriving.to_write -= self.to_write;
        if let Some((uploads, bytes)) = arriving.owners.get_mut(&self.owner) {
            *uploads -= 1;
            *bytes -= u128::from(self.size);
            if *uploads == 0 {
                arriving.owners.remove(&self.owner);
            }
        }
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

    pub(super) fn arriving(&self) -> MutexGuard<'_, Arriving> {
        self.arriving.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the disk has room for all that is still to be written.
    async fn space(self: &Arc<Self>) -> Result<(), FileError> {
        let free = self.blocking(|files| {
            files.slow("statvfs");
            Ok(free_space(&files.stage)?)
        });
        let free = free.await?;
        #[cfg(test)]
        let free = self.testing.free.lock().unwrap().unwrap_or(free);
        if u128::from(free) < self.arriving().to_write + u128::from(SPARE) {
            return Err(FileError::Space);
        }
        Ok(())
    }

    /// Everything that can be refused before the first byte. blobd knows
    /// nothing of uploads in progress, so they are counted here. The share
    /// comes first, so that nobody can reserve more of the disk than that.
    async fn admit(self: &Arc<Self>, owner: &str, size: u64) -> Result<Reserved, FileError> {
        if !self.offered().await {
            return Err(FileError::Unavailable);
        }
        let (mut reserved, all) = Reserved::new(self, owner, size)?;
        self.room(owner, all).await?;
        reserved.space().await?;
        Ok(reserved)
    }

    /// Make the staging file. One that comes too late for its client goes
    /// again.
    async fn staging_file(
        &self,
        reserved: Reserved,
    ) -> Result<(tokio::fs::File, Staged), FileError> {
        let path = self
            .stage
            .join(format!("{}{SUFFIX}", uuid::Uuid::new_v4().simple()));
        let made = tokio::task::spawn_blocking(move || {
            let mut options = std::fs::OpenOptions::new();
            let file = options.write(true).create_new(true).open(&path)?;
            // This thread may wait, so an error comes after the file is gone.
            let staged = OnDisk { path, reserved };
            #[cfg(test)]
            if staged
                .reserved
                .files
                .testing
                .no_mode
                .load(Ordering::Relaxed)
            {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            // The directory's group is blobd's, whatever the umask says.
            file.set_permissions(std::fs::Permissions::from_mode(0o640))?;
            let staged = Staged(Some(staged));
            Ok::<_, std::io::Error>((tokio::fs::File::from_std(file), staged))
        });
        made.await
            .map_err(|err| FileError::Other(err.into()))?
            .map_err(write_error)
    }

    /// Returns the hash of the bytes, once the file has them all.
    async fn receive<B, E>(
        &self,
        size: u64,
        file: tokio::fs::File,
        staged: &mut Staged,
        mut body: impl Stream<Item = Result<B, E>> + Unpin,
    ) -> Result<String, FileError>
    where
        B: AsRef<[u8]>,
        E: std::fmt::Display,
    {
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
            staged.wrote(chunk.len());
        }
        if got != size {
            return Err(FileError::Incomplete);
        }
        file.flush().await.map_err(write_error)?;
        Ok(hash.finalize().to_hex().to_string())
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
        let reserved = self.admit(&owner, size).await?;
        let (file, mut staged) = self.staging_file(reserved).await?;
        let received = self.receive(size, file, &mut staged, body);
        let received = tokio::time::timeout(time_for(size), received).await;
        let hash = match received.unwrap_or(Err(FileError::Slow)) {
            Ok(hash) => hash,
            Err(err) => {
                // With the answer, the space is there for another try.
                staged.remove().await;
                return Err(err);
            }
        };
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
        // Two puts, each with a question before and after it.
        let wait = 2 * (OFFER_WAIT + put_wait(file.size) + CALL_WAIT);
        let lane = self.lane(&set).read_owned().await;
        let held = self.hold(lane, set, owner, vec![file.hash.clone()], wait);
        let mut taken = match held.await {
            Ok(taken) => taken,
            Err(err) => {
                staged.remove().await;
                return Err(err);
            }
        };
        let put = taken.put(staged.path(), &file).await;
        // blobd counts and stores it now, or won't.
        staged.remove().await;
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
            // The bytes may have taken hours, and blobd's lane come up since.
            if !files.offered().await {
                return Err(FileError::Unavailable);
            }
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
                    files.space().await?;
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
