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

#[derive(Default)]
pub(super) struct Objects {
    pub items: BTreeSet<String>,
    pub sessions: HashMap<OwnedObjectPath, Session>,
    pub prompts: HashMap<String, Pending>,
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
        Ok(())
    }

    pub async fn reconcile(
        &mut self,
        face: &Arc<Face>,
        conn: &Connection,
        previous: &BTreeSet<String>,
        next: BTreeSet<String>,
    ) -> Result<()> {
        let missing: Vec<_> = previous.difference(&next).cloned().collect();
        for id in missing {
            self.remove_item(conn, &id).await?;
        }
        for id in next {
            self.add_item(face, conn, &id).await?;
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
        self.prompts.insert(
            id.to_owned(),
            Pending {
                owner: who.to_owned(),
                deadline: Instant::now() + PROMPT_TIMEOUT,
            },
        );
        Ok(p)
    }

    pub async fn complete(
        conn: &Connection,
        id: &str,
        pending: Pending,
        dismissed: bool,
        unlocked: Paths,
    ) -> Result<()> {
        let p = prompt_path(id);
        let destination = UniqueName::try_from(pending.owner).map_err(|_| Error::invalid())?;
        let signal = conn
            .emit_signal(
                Some(destination),
                &p,
                PROMPT,
                "Completed",
                &(dismissed, Variant::new(unlocked)),
            )
            .await;
        let remove = conn
            .object_server()
            .remove::<interfaces::Prompt, _>(&p)
            .await;
        signal.and(remove.map(|_| ())).map_err(internal)
    }
}

impl Face {
    pub async fn dismiss_where(
        &self,
        conn: &Connection,
        predicate: impl Fn(&Pending) -> bool,
        cancel_remote: bool,
    ) {
        let matching = {
            let mut objects = self.objects.lock().await;
            let ids: Vec<_> = objects
                .prompts
                .iter()
                .filter(|(_, p)| predicate(p))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| objects.prompts.remove(&id).map(|p| (id, p)))
                .collect::<Vec<_>>()
        };
        futures_util::future::join_all(matching.into_iter().map(|(id, pending)| async move {
            let owner = pending.owner.clone();
            let _ = Objects::complete(conn, &id, pending, true, Vec::new()).await;
            if cancel_remote {
                let _ = self
                    .store_direct(&owner, "secret.prompt.cancel", json!({"prompt":id}), true)
                    .await;
            }
        }))
        .await;
    }
}

pub(super) fn prompt_path(id: &str) -> OwnedObjectPath {
    path(format!("{ROOT}/prompt/{id}"))
}
