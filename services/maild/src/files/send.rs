// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pins for a line on its way: the sender's and the other person's.

use super::*;
use crate::mailstore::files::ChatFile;

/// A file as a client names it in a send.
#[derive(Clone)]
pub(crate) struct Named {
    pub hash: String,
    pub name: String,
}

impl Files {
    /// Pin these for the sender, if every one is theirs to send. One lane is
    /// kept from the question to the pin, so no expiry comes between. None
    /// when the account doesn't have one of them.
    pub(crate) async fn claim(
        self: &Arc<Self>,
        set: SetId,
        owner: String,
        wanted: Vec<Named>,
    ) -> Result<Option<(Taken, Vec<ChatFile>)>, FileError> {
        let lane = self.lane(&set).read_owned().await;
        let found = self
            .blocking(move |files| {
                let mut found = Vec::new();
                for Named { hash, name } in wanted {
                    let row = table::readable(&files.mds, &set, &hash, files.now())?;
                    let Some((kind, size)) = row else {
                        return Ok(None);
                    };
                    found.push(ChatFile {
                        hash,
                        name,
                        kind,
                        size,
                    });
                }
                Ok(Some(found))
            })
            .await?;
        let Some(found) = found else {
            return Ok(None);
        };
        let taken = self.pin_all(lane, set, owner, &found).await?;
        Ok(Some((taken, found)))
    }

    /// Pin these for an account whose right to them is already known.
    pub(crate) async fn take(
        self: &Arc<Self>,
        set: SetId,
        owner: String,
        files: &[ChatFile],
    ) -> Result<Taken, FileError> {
        let lane = self.lane(&set).read_owned().await;
        self.pin_all(lane, set, owner, files).await
    }

    async fn pin_all(
        self: &Arc<Self>,
        lane: OwnedRwLockReadGuard<()>,
        set: SetId,
        owner: String,
        files: &[ChatFile],
    ) -> Result<Taken, FileError> {
        // Asked for each person, because blobd's lane may have come up since.
        if !self.offered().await {
            return Err(FileError::Unavailable);
        }
        let sizes: BTreeMap<_, _> = files.iter().map(|file| (&file.hash, file.size)).collect();
        let hashes = sizes.keys().map(|hash| hash.to_string()).collect();
        let wait = 2 * CALL_WAIT * sizes.len() as u32;
        let mut taken = self.hold(lane, set, owner, hashes, wait).await?;
        for (hash, size) in sizes {
            if let Err(err) = taken.pin(hash, size).await {
                taken.finish().await;
                return Err(err);
            }
        }
        self.point("pinned");
        Ok(taken)
    }

    /// Only a definite absence makes a group copy undeliverable.
    pub(crate) async fn missing(&self, files: &[ChatFile]) -> bool {
        for file in files {
            if self
                .blobd
                .call("blob.stat", json!({"blob":blob_id(&file.hash)}), CALL_WAIT)
                .await
                .is_ok_and(|stat| stat["present"] == false)
            {
                return true;
            }
        }
        false
    }

    /// One side's line is filed. Tests stop here.
    pub(crate) fn filed(&self, side: &str) {
        self.point(side);
    }
}
