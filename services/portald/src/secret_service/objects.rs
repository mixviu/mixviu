// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::secrets_crypto;
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::time::Instant;
use zbus::{
    names::UniqueName,
    zvariant::{Type, Value as Variant},
};

const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) enum Cipher {
    Plain,
    Aes(Zeroizing<[u8; 16]>),
}

pub(super) struct Session {
    pub owner: String,
    pub cipher: Cipher,
}

pub(super) struct Pending {
    pub owner: String,
    pub deadline: Instant,
}

pub(super) struct Done {
    pub dismissed: bool,
    pub unlocked: Vec<String>,
}

#[derive(Default)]
pub(super) struct Objects {
    pub items: BTreeSet<String>,
    announced: BTreeMap<String, [bool; 2]>,
    pub sessions: HashMap<OwnedObjectPath, Session>,
    pub prompts: HashMap<String, Pending>,
    pub early: Option<HashMap<String, Done>>,
    pub item_revision: u64,
    pub serial: u64,
    owners: HashMap<String, std::sync::Weak<AtomicBool>>,
}

// D-Bus (oayays). Keep the D-Bus owned bytes wrapped until serialization ends.
#[derive(serde::Serialize, serde::Deserialize, Type)]
pub(super) struct Secret {
    pub session: OwnedObjectPath,
    parameters: Vec<u8>,
    value: Vec<u8>,
    content_type: String,
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.parameters.zeroize();
        self.value.zeroize();
        self.content_type.zeroize();
    }
}

impl Cipher {
    pub fn encode(&self, session: &OwnedObjectPath, value: &Value) -> Result<Secret> {
        let encoded = value["secret"].as_str().ok_or_else(Error::unavailable)?;
        let mut clear = Zeroizing::new(Vec::with_capacity(encoded.len()));
        STANDARD
            .decode_vec(encoded, &mut clear)
            .map_err(|_| Error::unavailable())?;
        let (parameters, bytes) = match self {
            Self::Plain => (Vec::new(), std::mem::take(&mut *clear)),
            Self::Aes(key) => {
                let (iv, mut ciphertext) = secrets_crypto::seal(key, &clear)
                    .map_err(|_| Error::failed("Could not encode the secret."))?;
                (iv.to_vec(), std::mem::take(&mut *ciphertext))
            }
        };
        let mut wire = Secret {
            session: session.clone(),
            parameters,
            value: bytes,
            content_type: String::new(),
        };
        wire.content_type = value["content_type"]
            .as_str()
            .ok_or_else(Error::unavailable)?
            .to_owned();
        Ok(wire)
    }

    pub fn decode(&self, mut wire: Secret) -> Result<Json> {
        let bytes = Zeroizing::new(std::mem::take(&mut wire.value));
        let clear = match self {
            Self::Plain if wire.parameters.is_empty() => bytes,
            Self::Plain => return Err(Error::invalid()),
            Self::Aes(key) => secrets_crypto::open(key, &wire.parameters, bytes)
                .map_err(|_| Error::failed("The secret was encoded incorrectly."))?,
        };
        let mut body = json!({});
        body["secret"] = Value::String(STANDARD.encode(&*clear));
        body["content_type"] = Value::String(std::mem::take(&mut wire.content_type));
        Ok(Json(body))
    }
}

impl Objects {
    pub fn track_owner(&mut self, who: &str) -> Arc<AtomicBool> {
        self.owners.retain(|_, owner| owner.strong_count() != 0);
        if let Some(owner) = self.owners.get(who).and_then(std::sync::Weak::upgrade) {
            return owner;
        }
        let alive = Arc::new(AtomicBool::new(true));
        self.owners.insert(who.to_owned(), Arc::downgrade(&alive));
        alive
    }

    pub fn owner_left(&mut self, who: &str) {
        if let Some(owner) = self.owners.remove(who).and_then(|owner| owner.upgrade()) {
            owner.store(false, Ordering::Release);
        }
    }

    pub fn cipher(&self, who: &str, session: &OwnedObjectPath) -> Result<&Cipher> {
        self.sessions
            .get(session)
            .filter(|s| s.owner == who)
            .map(|s| &s.cipher)
            .ok_or_else(Error::session)
    }

    pub async fn add_item(&mut self, face: &Arc<Face>, conn: &Connection, id: &str) -> Result<()> {
        if self.items.contains(id) {
            return Ok(());
        }
        let p = item_path(id);
        let object = interfaces::Item {
            face: face.clone(),
            id: id.to_owned(),
        };
        interfaces::export(conn, p, object, interfaces::Properties::item(face, id)).await?;
        self.items.insert(id.to_owned());
        Ok(())
    }

    pub async fn remove_item(&mut self, conn: &Connection, id: &str) -> Result<()> {
        if self.items.remove(id) {
            let p = item_path(id);
            conn.object_server()
                .remove::<interfaces::Properties, _>(&p)
                .await
                .map_err(internal)?;
            conn.object_server()
                .remove::<interfaces::Item, _>(&p)
                .await
                .map_err(internal)?;
        }
        self.announced.remove(id);
        Ok(())
    }

    pub async fn announce_item(
        &mut self,
        face: &Arc<Face>,
        conn: &Connection,
        id: &str,
    ) -> Result<()> {
        self.add_item(face, conn, id).await?;
        let announced = self.announced.entry(id.to_owned()).or_default();
        for (done, collection) in announced.iter_mut().zip([LOGIN, DEFAULT]) {
            if !*done {
                #[cfg(test)]
                if face.checkpoint(collection).await {
                    return Err(Error::unavailable());
                }
                emit_item(conn, collection, "ItemCreated", &item_path(id)).await?;
                *done = true;
            }
        }
        Ok(())
    }

    pub async fn reconcile(
        &mut self,
        face: &Arc<Face>,
        conn: &Connection,
        previous: &BTreeSet<String>,
        next: BTreeSet<String>,
        signal: bool,
    ) -> Result<()> {
        let missing: Vec<_> = previous.difference(&next).cloned().collect();
        for id in missing {
            if signal && self.items.contains(&id) {
                item_signal(conn, "ItemDeleted", &id).await?;
            }
            self.remove_item(conn, &id).await?;
        }
        for id in next {
            if signal {
                self.announce_item(face, conn, &id).await?;
            } else {
                // The initial collection is published with the name itself.
                self.add_item(face, conn, &id).await?;
                self.announced.insert(id, [true; 2]);
            }
        }
        Ok(())
    }

    pub async fn new_prompt(
        &mut self,
        face: &Arc<Face>,
        conn: &Connection,
        id: &str,
        who: &str,
    ) -> Result<OwnedObjectPath> {
        let p = prompt_path(id);
        conn.object_server()
            .at(
                &p,
                interfaces::Prompt {
                    face: face.clone(),
                    id: id.to_owned(),
                },
            )
            .await
            .map_err(internal)?;
        #[cfg(test)]
        face.checkpoint("prompt exported").await;
        self.prompts.insert(
            id.to_owned(),
            Pending {
                owner: who.to_owned(),
                deadline: Instant::now() + PROMPT_TIMEOUT,
            },
        );
        Ok(p)
    }
}

pub(super) async fn item_signal(conn: &Connection, signal: &str, id: &str) -> Result<()> {
    let p = item_path(id);
    for collection in [LOGIN, DEFAULT] {
        emit_item(conn, collection, signal, &p).await?;
    }
    Ok(())
}

async fn emit_item(
    conn: &Connection,
    collection: &str,
    signal: &str,
    item: &OwnedObjectPath,
) -> Result<()> {
    conn.emit_signal(None::<&str>, collection, COLLECTION, signal, &(item,))
        .await
        .map_err(internal)
}

impl Face {
    pub async fn settle_done(
        self: &Arc<Self>,
        conn: &Connection,
        id: &str,
        pending: Pending,
        done: Done,
    ) {
        let mut paths = Vec::new();
        let mut dismissed = done.dismissed;
        if !dismissed {
            let mut objects = self.objects.lock().await;
            for item in done.unlocked {
                if objects.add_item(self, conn, &item).await.is_err() {
                    dismissed = true;
                    paths.clear();
                    break;
                }
                paths.push(item_path(&item));
            }
        }
        let _ = self
            .finish_prompt(conn, id, pending, dismissed, paths, false)
            .await;
    }

    pub async fn close_session(
        &self,
        conn: &Connection,
        who: &str,
        path: &OwnedObjectPath,
    ) -> Result<()> {
        let mut objects = self.objects.lock().await;
        objects.cipher(who, path)?;
        #[cfg(test)]
        self.checkpoint("session closing").await;
        match conn
            .object_server()
            .remove::<interfaces::SessionObject, _>(path)
            .await
        {
            Ok(_) | Err(zbus::Error::InterfaceNotFound) => {}
            Err(error) => return Err(internal(error)),
        }
        objects.sessions.remove(path);
        Ok(())
    }

    async fn complete(
        &self,
        conn: &Connection,
        id: &str,
        who: &str,
        dismissed: bool,
        unlocked: Paths,
    ) -> Result<()> {
        let p = prompt_path(id);
        let destination = UniqueName::try_from(who).map_err(|_| Error::invalid())?;
        let body = (dismissed, Variant::new(unlocked));
        // Never cancel an in-progress write or retry a successful one. Once
        // claimed, a prompt has exactly one task responsible for its signal.
        while !conn.is_closed() {
            #[cfg(test)]
            let failed = self.checkpoint("prompt emitting").await;
            #[cfg(not(test))]
            let failed = false;
            if !failed
                && conn
                    .emit_signal(Some(destination.clone()), &p, PROMPT, "Completed", &body)
                    .await
                    .is_ok()
            {
                break;
            }
            let alive = tokio::time::timeout(TIMEOUT, async {
                zbus::fdo::DBusProxy::new(conn)
                    .await?
                    .name_has_owner(destination.clone().into())
                    .await
            })
            .await;
            if matches!(alive, Ok(Ok(false))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        conn.object_server()
            .remove::<interfaces::Prompt, _>(&p)
            .await
            .map_err(internal)?;
        Ok(())
    }

    pub async fn finish_prompt(
        &self,
        conn: &Connection,
        id: &str,
        pending: Pending,
        dismissed: bool,
        unlocked: Paths,
        cancel_remote: bool,
    ) -> Result<()> {
        let cancel = async {
            if cancel_remote {
                self.store_direct(
                    &pending.owner,
                    "secret.prompt.cancel",
                    json!({"prompt":id}),
                    true,
                )
                .await?;
            }
            Ok(())
        };
        let (signal, cancelled) = tokio::join!(
            self.complete(conn, id, &pending.owner, dismissed, unlocked),
            cancel
        );
        signal.and(cancelled)
    }

    pub async fn dismiss_where(
        &self,
        conn: &Connection,
        predicate: impl Fn(&str, &Pending) -> bool,
        cancel_remote: bool,
    ) {
        let matching = self.take_prompts(predicate).await;
        futures_util::future::join_all(matching.into_iter().map(|(id, pending)| async move {
            let _ = self
                .finish_prompt(conn, &id, pending, true, Vec::new(), cancel_remote)
                .await;
        }))
        .await;
    }

    pub async fn take_prompts(
        &self,
        predicate: impl Fn(&str, &Pending) -> bool,
    ) -> Vec<(String, Pending)> {
        let mut objects = self.objects.lock().await;
        objects
            .prompts
            .extract_if(|id, prompt| predicate(id, prompt))
            .collect()
    }
}

pub(super) fn prompt_path(id: &str) -> OwnedObjectPath {
    path(format!("{ROOT}/prompt/{id}"))
}
