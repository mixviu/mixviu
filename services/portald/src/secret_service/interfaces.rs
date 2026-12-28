// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{
    objects::{Cipher, Secret, Session},
    *,
};
use crate::secrets_crypto;
use zbus::{
    object_server::{Interface, SignalEmitter},
    zvariant::{OwnedValue, Value as Variant},
};

type Secrets = HashMap<OwnedObjectPath, Secret>;
type PropertiesMap = HashMap<String, OwnedValue>;
const PROP_IFACE: &str = "org.freedesktop.DBus.Properties";
const ITEM_LABEL: &str = "org.freedesktop.Secret.Item.Label";
const ITEM_ATTRIBUTES: &str = "org.freedesktop.Secret.Item.Attributes";

// Clone the interface, connection and sender before detaching the work from the reply.
macro_rules! call {
    ($face:expr, $this:expr, $object:ident, $header:ident, $conn:ident, $owner:ident,
     $budget:expr, $undo:expr, $body:block) => {{
        let $object = (*$this).clone();
        let $conn = $conn.clone();
        let $owner = sender(&$header)?.to_owned();
        bounded(
            $face.clone(),
            $conn.clone(),
            $owner.clone(),
            $budget,
            async move {
                let $conn = &$conn;
                let $owner = $owner.as_str();
                $body
            },
            $undo,
        )
    }};
}

#[derive(Clone)]
pub(super) struct Service(pub Arc<Face>);
#[derive(Clone)]
pub(super) struct Collection(pub Arc<Face>);
#[derive(Clone)]
pub(super) struct Item {
    pub face: Arc<Face>,
    pub id: String,
}
#[derive(Clone)]
pub(super) struct SessionObject(pub Arc<Face>, pub OwnedObjectPath);
#[derive(Clone)]
pub(super) struct Prompt {
    pub face: Arc<Face>,
    pub id: String,
}

async fn search(
    face: &Arc<Face>,
    conn: &Connection,
    owner: &str,
    attributes: Json,
) -> Result<(Paths, Paths)> {
    let who = face.ready(owner, conn).await?;
    let (unlocked, locked) = face.search(who, attributes).await?;
    let mut objects = face.objects.lock().await;
    for id in unlocked.iter().chain(&locked) {
        objects.add_item(face, conn, id).await?;
    }
    Ok((
        unlocked.iter().map(|id| item_path(id)).collect(),
        locked.iter().map(|id| item_path(id)).collect(),
    ))
}

async fn get_secrets(
    face: &Arc<Face>,
    who: &str,
    items: &[OwnedObjectPath],
    session: &OwnedObjectPath,
    skip_unknown: bool,
) -> Result<Secrets> {
    // This also gives the correct fault precedence for an empty batch.
    let props = face.health(who).await?;
    let mut requested: BTreeSet<_> = {
        let objects = face.objects.lock().await;
        objects.cipher(who, session)?;
        items
            .iter()
            .filter_map(item_id)
            .filter(|id| !skip_unknown || objects.items.contains(*id))
            .collect()
    };
    if requested.is_empty() || props.0["state"] == "absent" {
        return if skip_unknown {
            Ok(HashMap::new())
        } else {
            Err(Error::missing())
        };
    }
    let reply = match face
        .store(who, "secret.item.get", json!({"ids": requested}))
        .await
    {
        Err(Error::NoSuchObject(_)) if skip_unknown => {
            let (unlocked, locked) = face.search(who, Json(json!({}))).await?;
            let present: BTreeSet<_> = unlocked.into_iter().chain(locked).collect();
            requested.retain(|id| present.contains(*id));
            if requested.is_empty() {
                return Ok(HashMap::new());
            }
            face.store(who, "secret.item.get", json!({"ids": requested}))
                .await?
        }
        other => other?,
    };
    let objects = face.objects.lock().await;
    let cipher = objects.cipher(who, session)?;
    let items = reply.0["items"].as_array().ok_or_else(Error::unavailable)?;
    items
        .iter()
        .map(|item| {
            let id = item["id"]
                .as_str()
                .filter(|id| requested.contains(id))
                .ok_or_else(Error::unavailable)?;
            Ok((item_path(id), cipher.encode(session, item)?))
        })
        .collect()
}

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    #[zbus(out_args("output", "result"))]
    async fn open_session(
        &self,
        algorithm: &str,
        input: Variant<'_>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Variant<'static>, OwnedObjectPath)> {
        let algorithm = algorithm.to_owned();
        let input = OwnedValue::try_from(input).map_err(|_| Error::invalid())?;
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |(_, path)| Undo::Session(path.clone()),
            {
                let alive = object.0.objects.lock().await.track_owner(owner);
                let who = object.0.ready(owner, conn).await?;
                object.0.health(who).await?;
                let mut objects = object.0.objects.lock().await;
                if !object.0.owned.load(Ordering::Acquire) || !alive.load(Ordering::Acquire) {
                    return Err(Error::unavailable());
                }
                if objects.sessions.len() >= 256
                    || objects.sessions.values().filter(|s| s.owner == who).count() >= 16
                {
                    return Err(Error::failed(
                        "The Secret Service session limit was reached.",
                    ));
                }
                let (output, cipher) = match algorithm.as_str() {
                    "plain" => (Variant::new(""), Cipher::Plain),
                    "dh-ietf1024-sha256-aes128-cbc-pkcs7" => {
                        let peer = Vec::<u8>::try_from(input).map_err(|_| Error::invalid())?;
                        let (public, key) =
                            secrets_crypto::exchange(&peer).map_err(|_| Error::invalid())?;
                        (Variant::new(public.to_vec()), Cipher::Aes(key))
                    }
                    _ => return Err(Error::unsupported()),
                };
                objects.serial += 1;
                let prefix = conn.unique_name().ok_or_else(Error::unavailable)?.as_str()[1..]
                    .replace('.', "_");
                let p = path(format!("{ROOT}/session/s{prefix}_{}", objects.serial));
                conn.object_server()
                    .at(&p, SessionObject(object.0.clone(), p.clone()))
                    .await
                    .map_err(internal)?;
                #[cfg(test)]
                object.0.checkpoint("session exported").await;
                objects.sessions.insert(
                    p.clone(),
                    Session {
                        owner: who.to_owned(),
                        cipher,
                    },
                );
                Ok((output, p))
            }
        )
        .await
    }

    #[zbus(out_args("unlocked", "locked"))]
    async fn search_items(
        &self,
        attributes: Attributes,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Paths, Paths)> {
        let attributes = Json::attributes(attributes);
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            { search(&object.0, conn, owner, attributes).await }
        )
        .await
    }

    #[zbus(out_args("unlocked", "prompt"))]
    async fn unlock(
        &self,
        objects: Paths,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Paths, OwnedObjectPath)> {
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |(_, path)| Undo::Prompt(path.clone()),
            {
                let alive = object.0.objects.lock().await.track_owner(owner);
                let who = object.0.ready(owner, conn).await?;
                object.0.health(who).await?;
                let collection = objects
                    .iter()
                    .any(|p| matches!(p.as_str(), LOGIN | DEFAULT));
                let mut requested: BTreeSet<_> = {
                    let served = object.0.objects.lock().await;
                    objects
                        .iter()
                        .filter_map(item_id)
                        .filter(|id| served.items.contains(*id))
                        .collect()
                };
                if !collection && requested.is_empty() {
                    return Ok((Vec::new(), path("/")));
                }
                let _prompt_order = object.0.prompt_order.lock().await;
                if !alive.load(Ordering::Acquire) || !object.0.owned.load(Ordering::Acquire) {
                    return Err(Error::unavailable());
                }
                let epoch = object.0.prompt_epoch.load(Ordering::Acquire);
                object.0.objects.lock().await.early = Some(HashMap::new());
                let body = if collection {
                    json!({})
                } else {
                    json!({"ids":requested})
                };
                let reply = async {
                    match object.0.store(who, "secret.unlock", body).await {
                        Err(Error::NoSuchObject(_)) if !collection => {
                            let (unlocked, locked) = object.0.search(who, Json(json!({}))).await?;
                            let present: BTreeSet<_> = unlocked.into_iter().chain(locked).collect();
                            requested.retain(|id| present.contains(*id));
                            if requested.is_empty() {
                                return Ok(Json(json!({"unlocked":[]})));
                            }
                            object
                                .0
                                .store(who, "secret.unlock", json!({"ids":requested}))
                                .await
                        }
                        reply => reply,
                    }
                }
                .await;
                let mut served = object.0.objects.lock().await;
                let mut early = served.early.take().unwrap_or_default();
                let reply = reply?;
                if let Some(prompt) = reply.0.get("prompt") {
                    let id = prompt
                        .as_str()
                        .filter(|id| valid_id(id))
                        .ok_or_else(Error::unavailable)?;
                    let prompt = if alive.load(Ordering::Acquire)
                        && object.0.owned.load(Ordering::Acquire)
                        && epoch == object.0.prompt_epoch.load(Ordering::Acquire)
                    {
                        served.new_prompt(&object.0, conn, id, who).await
                    } else {
                        Err(Error::unavailable())
                    };
                    let completed = early
                        .remove(id)
                        .and_then(|done| served.prompts.remove(id).map(|pending| (pending, done)));
                    drop(served);
                    drop(_prompt_order);
                    if let Some((pending, done)) = completed {
                        object.0.settle_done(conn, id, pending, done).await;
                    }
                    if prompt.is_err() {
                        let _ = object
                            .0
                            .store_direct(who, "secret.prompt.cancel", json!({"prompt":id}), true)
                            .await;
                    }
                    return Ok((Vec::new(), prompt?));
                }
                let unlocked = ids(&reply.0["unlocked"])?;
                for id in &unlocked {
                    served.add_item(&object.0, conn, id).await?;
                }
                let paths = objects
                    .into_iter()
                    .filter(|p| {
                        matches!(p.as_str(), LOGIN | DEFAULT)
                            || item_id(p).is_some_and(|id| unlocked.iter().any(|i| i == id))
                    })
                    .collect();
                Ok((paths, path("/")))
            }
        )
        .await
    }

    #[zbus(out_args("locked", "prompt"))]
    async fn lock(
        &self,
        objects: Paths,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Paths, OwnedObjectPath)> {
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                let who = object.0.ready(owner, conn).await?;
                if object.0.health(who).await?.0["protection"] == "key-file" {
                    return Ok((Vec::new(), path("/")));
                }
                let paths: Paths = {
                    let served = object.0.objects.lock().await;
                    objects
                        .into_iter()
                        .filter(|p| {
                            matches!(p.as_str(), LOGIN | DEFAULT)
                                || item_id(p).is_some_and(|id| served.items.contains(id))
                        })
                        .collect()
                };
                if !paths.is_empty() {
                    object.0.store(who, "secret.lock", json!({})).await?;
                }
                Ok((paths, path("/")))
            }
        )
        .await
    }

    async fn get_secrets(
        &self,
        items: Paths,
        session: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<Secrets> {
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                let who = object.0.ready(owner, conn).await?;
                get_secrets(&object.0, who, &items, &session, true).await
            }
        )
        .await
    }

    async fn read_alias(
        &self,
        name: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath> {
        let default = name == "default";
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                object.0.health(object.0.ready(owner, conn).await?).await?;
                Ok(path(if default { LOGIN } else { "/" }))
            }
        )
        .await
    }

    async fn set_alias(
        &self,
        name: &str,
        collection: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        let default = name == "default";
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                object.0.health(object.0.ready(owner, conn).await?).await?;
                if default && collection.as_str() == LOGIN {
                    Ok(())
                } else {
                    Err(Error::unsupported())
                }
            }
        )
        .await
    }

    #[zbus(out_args("collection", "prompt"))]
    async fn create_collection(
        &self,
        _properties: PropertiesMap,
        alias: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath)> {
        let session = alias == "session";
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                object.0.health(object.0.ready(owner, conn).await?).await?;
                if session {
                    return Err(Error::unsupported());
                }
                Ok((path(LOGIN), path("/")))
            }
        )
        .await
    }

    // The property declarations provide introspection. The Properties
    // interface below uses one live snapshot even for GetAll.
    #[zbus(property)]
    fn collections(&self) -> Paths {
        vec![path(LOGIN)]
    }

    #[zbus(signal)]
    async fn collection_changed(
        emitter: &SignalEmitter<'_>,
        collection: &OwnedObjectPath,
    ) -> zbus::Result<()>;
}

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn search_items(
        &self,
        attributes: Attributes,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<Paths> {
        let attributes = Json::attributes(attributes);
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                let (mut unlocked, locked) = search(&object.0, conn, owner, attributes).await?;
                unlocked.extend(locked);
                Ok(unlocked)
            }
        )
        .await
    }

    #[zbus(out_args("item", "prompt"))]
    async fn create_item(
        &self,
        mut properties: PropertiesMap,
        secret: Secret,
        replace: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath)> {
        let mut body = Json(json!({"replace":replace}));
        let label = properties
            .remove(ITEM_LABEL)
            .map_or_else(|| Ok(String::new()), String::try_from)
            .map(|label| body.0["label"] = label.into());
        let attributes = properties
            .remove(ITEM_ATTRIBUTES)
            .map_or_else(|| Ok(Attributes::new()), Attributes::try_from)
            .map(|attributes| body.0["attributes"] = Json::attributes(attributes).0.take());
        drop(properties);
        let input = label
            .and(attributes)
            .map(|()| body)
            .map_err(|_| Error::invalid());
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            WRITE_BUDGET,
            |_| Undo::None,
            {
                let who = object.0.ready(owner, conn).await?;
                object.0.health(who).await?;
                let session = secret.session.clone();
                let mut secret = object
                    .0
                    .objects
                    .lock()
                    .await
                    .cipher(who, &session)?
                    .decode(secret)?;
                let mut body = input?;
                body.0["secret"] = secret.0["secret"].take();
                body.0["content_type"] = secret.0["content_type"].take();
                let reply = object
                    .0
                    .store(who, "secret.item.create", body.0.take())
                    .await?;
                let id = reply.0["id"]
                    .as_str()
                    .filter(|id| valid_id(id))
                    .ok_or_else(Error::unavailable)?;
                let mut objects = object.0.objects.lock().await;
                objects.cipher(who, &session)?;
                objects.add_item(&object.0, conn, id).await?;
                Ok((item_path(id), path("/")))
            }
        )
        .await
    }

    async fn delete(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath> {
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                object.0.health(object.0.ready(owner, conn).await?).await?;
                Err(Error::unsupported())
            }
        )
        .await
    }

    #[zbus(property)]
    fn label(&self) -> &str {
        "Login"
    }
    #[zbus(property)]
    fn items(&self) -> Paths {
        Vec::new()
    }
    #[zbus(property)]
    fn locked(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn created(&self) -> u64 {
        0
    }
    #[zbus(property)]
    fn modified(&self) -> u64 {
        0
    }

    #[zbus(signal)]
    async fn item_created(emitter: &SignalEmitter<'_>, item: &OwnedObjectPath) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn item_changed(emitter: &SignalEmitter<'_>, item: &OwnedObjectPath) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn item_deleted(emitter: &SignalEmitter<'_>, item: &OwnedObjectPath) -> zbus::Result<()>;
}

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    async fn get_secret(
        &self,
        session: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<Secret> {
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                let who = object.face.ready(owner, conn).await?;
                let p = item_path(&object.id);
                get_secrets(&object.face, who, std::slice::from_ref(&p), &session, false)
                    .await?
                    .remove(&p)
                    .ok_or_else(Error::missing)
            }
        )
        .await
    }

    async fn set_secret(
        &self,
        secret: Secret,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            WRITE_BUDGET,
            |_| Undo::None,
            {
                let who = object.face.ready(owner, conn).await?;
                object.face.health(who).await?;
                let session = secret.session.clone();
                let mut body = object
                    .face
                    .objects
                    .lock()
                    .await
                    .cipher(who, &session)?
                    .decode(secret)?;
                body.0["id"] = json!(object.id);
                object
                    .face
                    .store(who, "secret.item.set", body.0.take())
                    .await?;
                object.face.objects.lock().await.cipher(who, &session)?;
                Ok(())
            }
        )
        .await
    }

    async fn delete(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath> {
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            WRITE_BUDGET,
            |_| Undo::None,
            {
                let who = object.face.ready(owner, conn).await?;
                object.face.health(who).await?;
                object
                    .face
                    .store(who, "secret.item.delete", json!({"ids":[object.id]}))
                    .await?;
                Ok(path("/"))
            }
        )
        .await
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    fn label(&self) -> &str {
        ""
    }
    #[zbus(property)]
    fn set_label(&self, label: &str) -> zbus::fdo::Result<()> {
        let _ = label;
        Err(zbus::fdo::Error::Failed(
            "Use the Secret Service properties interface.".into(),
        ))
    }
    #[zbus(property(emits_changed_signal = "invalidates"))]
    fn attributes(&self) -> Attributes {
        HashMap::new()
    }
    #[zbus(property)]
    fn set_attributes(&self, attributes: Attributes) -> zbus::fdo::Result<()> {
        let _ = attributes;
        Err(zbus::fdo::Error::Failed(
            "Use the Secret Service properties interface.".into(),
        ))
    }
    #[zbus(property)]
    fn locked(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn created(&self) -> u64 {
        0
    }
    #[zbus(property)]
    fn modified(&self) -> u64 {
        0
    }
}

#[zbus::interface(name = "org.freedesktop.Secret.Session")]
impl SessionObject {
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        call!(
            self.0,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                let who = object.0.ready(owner, conn).await?;
                object.0.close_session(conn, who, &object.1).await
            }
        )
        .await
    }
}

#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(
        &self,
        _window_id: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            { object.finish(false, owner, conn).await }
        )
        .await
    }

    async fn dismiss(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            { object.finish(true, owner, conn).await }
        )
        .await
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &SignalEmitter<'_>,
        dismissed: bool,
        result: Variant<'_>,
    ) -> zbus::Result<()>;
}

impl Prompt {
    async fn finish(&self, dismiss: bool, owner: &str, conn: &Connection) -> Result<()> {
        let who = self.face.ready(owner, conn).await?;
        let pending = {
            let mut objects = self.face.objects.lock().await;
            if !objects
                .prompts
                .get(&self.id)
                .is_some_and(|p| p.owner == who)
            {
                return Err(Error::missing());
            }
            if dismiss {
                objects.prompts.remove(&self.id)
            } else {
                None
            }
        };
        if let Some(pending) = pending {
            return self
                .face
                .finish_prompt(conn, &self.id, pending, true, Vec::new(), true)
                .await;
        }
        let result = self
            .face
            .store(who, "secret.prompt.show", json!({"prompt":self.id}))
            .await;
        if result.is_err() {
            let pending = self.face.objects.lock().await.prompts.remove(&self.id);
            if let Some(pending) = pending.filter(|p| p.owner == who) {
                let _ = self
                    .face
                    .finish_prompt(conn, &self.id, pending, true, Vec::new(), true)
                    .await;
            }
        }
        if matches!(result, Err(Error::PromptUnavailable(_))) {
            return Ok(());
        }
        result.map(|_| ())
    }
}

pub(super) async fn export<I: Interface>(
    conn: &Connection,
    p: OwnedObjectPath,
    interface: I,
    properties: Properties,
) -> Result<()> {
    let server = conn.object_server();
    server.at(&p, interface).await.map_err(internal)?;
    if server.interface::<_, Properties>(&p).await.is_ok() {
        return Ok(());
    }
    match server.remove::<zbus::fdo::Properties, _>(&p).await {
        Ok(_) | Err(zbus::Error::InterfaceNotFound) => {}
        Err(error) => return Err(internal(error)),
    }
    #[cfg(test)]
    properties.face.checkpoint("properties removed").await;
    server.at(&p, properties).await.map_err(internal)?;
    Ok(())
}

// zbus's generated GetAll suppresses errors from individual properties. For
// this interface an unreadable store must fail the entire property read.
#[derive(Clone)]
pub(super) struct Properties {
    face: Arc<Face>,
    interface: &'static str,
    id: Option<String>,
}

impl Properties {
    pub fn new(face: &Arc<Face>, interface: &'static str) -> Self {
        Self {
            face: face.clone(),
            interface,
            id: None,
        }
    }

    pub fn item(face: &Arc<Face>, id: &str) -> Self {
        Self {
            face: face.clone(),
            interface: ITEM,
            id: Some(id.to_owned()),
        }
    }

    async fn read(&self, interface: &str, owner: &str, conn: &Connection) -> Result<PropertiesMap> {
        let who = self.face.ready(owner, conn).await?;
        let props = self.face.health(who).await?;
        if interface != self.interface {
            return Err(Error::Dbus(zbus::fdo::Error::UnknownInterface(
                "Unknown Secret Service interface.".into(),
            )));
        }
        let mut map = HashMap::new();
        match interface {
            SERVICE => insert(&mut map, "Collections", Variant::new(vec![path(LOGIN)]))?,
            COLLECTION => {
                let reply = self
                    .face
                    .store(who, "secret.search", json!({"attributes":{}}))
                    .await?;
                let mut current = ids(&reply.0["unlocked"])?;
                current.extend(ids(&reply.0["locked"])?);
                let mut paths = Vec::new();
                let mut objects = self.face.objects.lock().await;
                for id in current {
                    objects.add_item(&self.face, conn, &id).await?;
                    paths.push(item_path(&id));
                }
                insert(&mut map, "Items", Variant::new(paths))?;
                insert(&mut map, "Label", Variant::new("Login"))?;
                insert(
                    &mut map,
                    "Locked",
                    Variant::new(props.0["state"] == "locked"),
                )?;
                insert(&mut map, "Created", Variant::new(0u64))?;
                insert(&mut map, "Modified", Variant::new(0u64))?;
            }
            ITEM => {
                let id = self.id.as_deref().ok_or_else(Error::missing)?;
                let mut item = self
                    .face
                    .store(who, "secret.item.info", json!({"id":id}))
                    .await?;
                let attrs: Attributes = serde_json::from_value(item.0["attributes"].take())
                    .map_err(|_| Error::unavailable())?;
                let label = item.0["label"].as_str().ok_or_else(Error::unavailable)?;
                insert(&mut map, "Attributes", Variant::new(attrs))?;
                insert(&mut map, "Label", Variant::new(label))?;
                insert(
                    &mut map,
                    "Locked",
                    Variant::new(item.0["locked"].as_bool().ok_or_else(Error::unavailable)?),
                )?;
                for (field, wire) in [("created", "Created"), ("modified", "Modified")] {
                    insert(
                        &mut map,
                        wire,
                        Variant::new(item.0[field].as_u64().ok_or_else(Error::unavailable)?),
                    )?;
                }
            }
            _ => return Err(Error::missing()),
        }
        Ok(map)
    }
}

fn insert(target: &mut PropertiesMap, name: &str, value: Variant<'_>) -> Result<()> {
    target.insert(
        name.to_owned(),
        OwnedValue::try_from(value).map_err(|_| Error::unavailable())?,
    );
    Ok(())
}

#[zbus::interface(name = "org.freedesktop.DBus.Properties")]
impl Properties {
    async fn get(
        &self,
        interface: &str,
        name: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedValue> {
        let interface = interface.to_owned();
        let name = name.to_owned();
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            {
                object
                    .read(&interface, owner, conn)
                    .await?
                    .remove(&name)
                    .ok_or_else(|| {
                        Error::Dbus(zbus::fdo::Error::UnknownProperty(
                            "Unknown Secret Service property.".into(),
                        ))
                    })
            }
        )
        .await
    }

    async fn get_all(
        &self,
        interface: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<PropertiesMap> {
        let interface = interface.to_owned();
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            READ_BUDGET,
            |_| Undo::None,
            { object.read(&interface, owner, conn).await }
        )
        .await
    }

    async fn set(
        &self,
        interface: &str,
        name: &str,
        value: OwnedValue,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        let input = (|| {
            if interface != self.interface {
                return Err(Error::Dbus(zbus::fdo::Error::UnknownInterface(
                    "Unknown Secret Service interface.".into(),
                )));
            }
            let (key, mut value) = match (interface, name) {
                (ITEM, "Label") => (
                    "label",
                    Json(Value::String(
                        String::try_from(value).map_err(|_| Error::invalid())?,
                    )),
                ),
                (ITEM, "Attributes") => (
                    "attributes",
                    Json::attributes(Attributes::try_from(value).map_err(|_| Error::invalid())?),
                ),
                (ITEM, "Locked" | "Created" | "Modified")
                | (COLLECTION, "Items" | "Label" | "Locked" | "Created" | "Modified")
                | (SERVICE, "Collections") => {
                    return Err(Error::Dbus(zbus::fdo::Error::PropertyReadOnly(
                        "The Secret Service property is read-only.".into(),
                    )));
                }
                _ => {
                    return Err(Error::Dbus(zbus::fdo::Error::UnknownProperty(
                        "Unknown Secret Service property.".into(),
                    )));
                }
            };
            let id = self.id.as_deref().ok_or_else(Error::missing)?;
            let mut body = Json(json!({"id":id}));
            body.0[key] = value.0.take();
            Ok(body)
        })();
        call!(
            self.face,
            self,
            object,
            header,
            conn,
            owner,
            WRITE_BUDGET,
            |_| Undo::None,
            {
                let who = object.face.ready(owner, conn).await?;
                let mut body = input?;
                object.face.health(who).await?;
                object
                    .face
                    .store(who, "secret.item.set", body.0.take())
                    .await?;
                Ok(())
            }
        )
        .await
    }

    #[zbus(signal)]
    async fn properties_changed(
        emitter: &SignalEmitter<'_>,
        interface: &str,
        changed: PropertiesMap,
        invalidated: Vec<&str>,
    ) -> zbus::Result<()>;
}

pub(super) async fn changed(
    conn: &Connection,
    at: &str,
    interface: &str,
    names: &[&str],
) -> Result<()> {
    conn.emit_signal(
        None::<&str>,
        at,
        PROP_IFACE,
        "PropertiesChanged",
        &(interface, PropertiesMap::new(), names),
    )
    .await
    .map_err(internal)
}
