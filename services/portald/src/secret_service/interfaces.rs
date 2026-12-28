// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::{
    objects::{Cipher, Secret, Session},
    *,
};
use crate::secrets_crypto;
use zbus::{
    ObjectServer,
    object_server::{Interface, SignalEmitter},
    zvariant::{OwnedValue, Value as Variant},
};

type Secrets = HashMap<OwnedObjectPath, Secret>;
type PropertiesMap = HashMap<String, OwnedValue>;
const PROP_IFACE: &str = "org.freedesktop.DBus.Properties";
const ITEM_LABEL: &str = "org.freedesktop.Secret.Item.Label";
const ITEM_ATTRIBUTES: &str = "org.freedesktop.Secret.Item.Attributes";

pub(super) struct Service(pub Arc<Face>);
pub(super) struct Collection(pub Arc<Face>);
pub(super) struct Item {
    pub face: Arc<Face>,
    pub id: String,
}
pub(super) struct SessionObject(pub Arc<Face>, pub OwnedObjectPath);
pub(super) struct Prompt {
    pub face: Arc<Face>,
    pub id: String,
}

async fn search(
    face: &Arc<Face>,
    conn: &Connection,
    header: &Header<'_>,
    attributes: Attributes,
) -> Result<(Paths, Paths)> {
    let who = face.ready(header, conn).await?;
    let mut objects = face.objects.lock().await;
    let (unlocked, locked) = face.search(who, json!(attributes)).await?;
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
    conn: &Connection,
    who: &str,
    items: &[OwnedObjectPath],
    session: &OwnedObjectPath,
    skip_unknown: bool,
) -> Result<Secrets> {
    let mut objects = face.objects.lock().await;
    // This also gives the correct fault precedence for an empty batch.
    let props = face.health(who).await?;
    objects.cipher(who, session)?;
    let mut requested: BTreeSet<_> = items
        .iter()
        .filter_map(item_id)
        .filter(|id| !skip_unknown || objects.items.contains(*id))
        .collect();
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
            objects.reconcile(face, conn, who).await?;
            requested.retain(|id| objects.items.contains(*id));
            if requested.is_empty() {
                return Ok(HashMap::new());
            }
            face.store(who, "secret.item.get", json!({"ids": requested}))
                .await?
        }
        other => other?,
    };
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
        let who = self.0.ready(&header, conn).await?;
        self.0.health(who).await?;
        let mut objects = self.0.objects.lock().await;
        if !self.0.owned.load(Ordering::Acquire) {
            return Err(Error::unavailable());
        }
        if objects.sessions.len() >= 256
            || objects.sessions.values().filter(|s| s.owner == who).count() >= 16
        {
            return Err(Error::failed(
                "The Secret Service session limit was reached.",
            ));
        }
        let dbus = zbus::fdo::DBusProxy::new(conn)
            .await
            .map_err(|_| Error::unavailable())?;
        let name = header.sender().ok_or_else(Error::invalid)?;
        if !dbus
            .name_has_owner(name.clone().into())
            .await
            .map_err(|_| Error::session())?
        {
            return Err(Error::session());
        }
        let (output, cipher) = match algorithm {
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
        let prefix =
            conn.unique_name().ok_or_else(Error::unavailable)?.as_str()[1..].replace('.', "_");
        let p = path(format!("{ROOT}/session/s{prefix}_{}", objects.serial));
        conn.object_server()
            .at(&p, SessionObject(self.0.clone(), p.clone()))
            .await
            .map_err(internal)?;
        objects.sessions.insert(
            p.clone(),
            Session {
                owner: who.to_owned(),
                cipher,
            },
        );
        Ok((output, p))
    }

    #[zbus(out_args("unlocked", "locked"))]
    async fn search_items(
        &self,
        attributes: Attributes,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Paths, Paths)> {
        search(&self.0, conn, &header, attributes).await
    }

    #[zbus(out_args("unlocked", "prompt"))]
    async fn unlock(
        &self,
        objects: Paths,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Paths, OwnedObjectPath)> {
        let who = self.0.ready(&header, conn).await?;
        let mut served = self.0.objects.lock().await;
        if !self.0.owned.load(Ordering::Acquire) {
            return Err(Error::unavailable());
        }
        let collection = objects
            .iter()
            .any(|p| matches!(p.as_str(), LOGIN | DEFAULT));
        let requested: Vec<_> = objects.iter().filter_map(item_id).collect();
        if !collection && requested.is_empty() {
            self.0.health(who).await?;
            return Ok((Vec::new(), path("/")));
        }
        let dbus = zbus::fdo::DBusProxy::new(conn)
            .await
            .map_err(|_| Error::unavailable())?;
        if !dbus
            .name_has_owner(header.sender().ok_or_else(Error::invalid)?.clone().into())
            .await
            .map_err(|_| Error::unavailable())?
        {
            return Err(Error::unavailable());
        }
        let body = if collection {
            json!({})
        } else {
            json!({"ids":requested})
        };
        let reply = self.0.store(who, "secret.unlock", body).await?;
        if let Some(prompt) = reply.0.get("prompt") {
            let id = prompt
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or_else(Error::unavailable)?;
            let p = served.new_prompt(&self.0, conn, id, who).await?;
            return Ok((Vec::new(), p));
        }
        let unlocked = ids(&reply.0["unlocked"])?;
        for id in &unlocked {
            served.add_item(&self.0, conn, id).await?;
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

    #[zbus(out_args("locked", "prompt"))]
    async fn lock(
        &self,
        objects: Paths,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(Paths, OwnedObjectPath)> {
        let who = self.0.ready(&header, conn).await?;
        self.0.health(who).await?;
        let served = self.0.objects.lock().await;
        let paths: Paths = objects
            .into_iter()
            .filter(|p| {
                matches!(p.as_str(), LOGIN | DEFAULT)
                    || item_id(p).is_some_and(|id| served.items.contains(id))
            })
            .collect();
        if !paths.is_empty() {
            self.0.store(who, "secret.lock", json!({})).await?;
        }
        Ok((paths, path("/")))
    }

    async fn get_secrets(
        &self,
        items: Paths,
        session: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<Secrets> {
        let who = self.0.ready(&header, conn).await?;
        get_secrets(&self.0, conn, who, &items, &session, true).await
    }

    async fn read_alias(
        &self,
        name: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath> {
        self.0.health(self.0.ready(&header, conn).await?).await?;
        Ok(path(if name == "default" { LOGIN } else { "/" }))
    }

    async fn set_alias(
        &self,
        name: &str,
        collection: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        self.0.health(self.0.ready(&header, conn).await?).await?;
        if name == "default" && collection.as_str() == LOGIN {
            Ok(())
        } else {
            Err(Error::unsupported())
        }
    }

    #[zbus(out_args("collection", "prompt"))]
    async fn create_collection(
        &self,
        _properties: PropertiesMap,
        alias: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath)> {
        self.0.health(self.0.ready(&header, conn).await?).await?;
        if alias == "session" {
            return Err(Error::unsupported());
        }
        Ok((path(LOGIN), path("/")))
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
        let (mut unlocked, locked) = search(&self.0, conn, &header, attributes).await?;
        unlocked.extend(locked);
        Ok(unlocked)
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
        let who = self.0.ready(&header, conn).await?;
        let mut objects = self.0.objects.lock().await;
        let props = self.0.health(who).await?;
        if props.0["state"] == "locked" {
            return Err(Error::IsLocked("Call secret.unlock first.".into()));
        }
        let cipher = objects.cipher(who, &secret.session)?;
        let mut body = cipher.decode(secret)?;
        let label = properties
            .remove(ITEM_LABEL)
            .and_then(|v| String::try_from(v).ok())
            .ok_or_else(Error::invalid)?;
        body.0["label"] = label.into();
        let attributes = properties
            .remove(ITEM_ATTRIBUTES)
            .and_then(|v| Attributes::try_from(v).ok())
            .ok_or_else(Error::invalid)?;
        body.0["attributes"] = json!(attributes);
        body.0["replace"] = replace.into();
        let reply = self
            .0
            .store(who, "secret.item.create", body.0.take())
            .await?;
        let id = reply.0["id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or_else(Error::unavailable)?;
        objects.add_item(&self.0, conn, id).await?;
        Ok((item_path(id), path("/")))
    }

    async fn delete(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath> {
        self.0.health(self.0.ready(&header, conn).await?).await?;
        Err(Error::unsupported())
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
        let who = self.face.ready(&header, conn).await?;
        let p = item_path(&self.id);
        get_secrets(
            &self.face,
            conn,
            who,
            std::slice::from_ref(&p),
            &session,
            false,
        )
        .await?
        .remove(&p)
        .ok_or_else(Error::missing)
    }

    async fn set_secret(
        &self,
        secret: Secret,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        let who = self.face.ready(&header, conn).await?;
        self.face.health(who).await?;
        let objects = self.face.objects.lock().await;
        let mut body = objects.cipher(who, &secret.session)?.decode(secret)?;
        body.0["id"] = json!(self.id);
        self.face
            .store(who, "secret.item.set", body.0.take())
            .await?;
        Ok(())
    }

    async fn delete(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<OwnedObjectPath> {
        let who = self.face.ready(&header, conn).await?;
        self.face
            .store(who, "secret.item.delete", json!({"ids":[self.id]}))
            .await?;
        Ok(path("/"))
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
        #[zbus(object_server)] server: &ObjectServer,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        let who = self.0.ready(&header, conn).await?;
        self.0.health(who).await?;
        let mut objects = self.0.objects.lock().await;
        objects.cipher(who, &self.1)?;
        objects.sessions.remove(&self.1);
        server.remove::<Self, _>(&self.1).await.map_err(internal)?;
        Ok(())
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
        self.finish(false, &header, conn).await
    }

    async fn dismiss(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        self.finish(true, &header, conn).await
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &SignalEmitter<'_>,
        dismissed: bool,
        result: Variant<'_>,
    ) -> zbus::Result<()>;
}

impl Prompt {
    async fn finish(&self, dismiss: bool, header: &Header<'_>, conn: &Connection) -> Result<()> {
        let who = self.face.ready(header, conn).await?;
        let mut objects = self.face.objects.lock().await;
        if !objects
            .prompts
            .get(&self.id)
            .is_some_and(|p| p.owner == who)
        {
            return Err(Error::missing());
        }
        let verb = if dismiss {
            "secret.prompt.cancel"
        } else {
            "secret.prompt.show"
        };
        let result = self.face.store(who, verb, json!({"prompt":self.id})).await;
        if dismiss || result.is_err() {
            objects.complete(conn, &self.id, true, Vec::new()).await?;
        }
        if matches!(result, Err(Error::PromptUnavailable(_))) {
            let _ = self
                .face
                .store(who, "secret.prompt.cancel", json!({"prompt":self.id}))
                .await;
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
    server
        .remove::<zbus::fdo::Properties, _>(&p)
        .await
        .map_err(internal)?;
    server.at(&p, properties).await.map_err(internal)?;
    Ok(())
}

// zbus's generated GetAll suppresses errors from individual properties. For
// this interface an unreadable store must fail the entire property read.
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

    async fn read(
        &self,
        interface: &str,
        header: &Header<'_>,
        conn: &Connection,
    ) -> Result<PropertiesMap> {
        let who = self.face.ready(header, conn).await?;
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
                let mut objects = self.face.objects.lock().await;
                let reply = self
                    .face
                    .store(who, "secret.search", json!({"attributes":{}}))
                    .await?;
                let mut current = ids(&reply.0["unlocked"])?;
                current.extend(ids(&reply.0["locked"])?);
                let mut paths = Vec::new();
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
        self.read(interface, &header, conn)
            .await?
            .remove(name)
            .ok_or_else(|| {
                Error::Dbus(zbus::fdo::Error::UnknownProperty(
                    "Unknown Secret Service property.".into(),
                ))
            })
    }

    async fn get_all(
        &self,
        interface: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<PropertiesMap> {
        self.read(interface, &header, conn).await
    }

    async fn set(
        &self,
        interface: &str,
        name: &str,
        value: OwnedValue,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> Result<()> {
        let who = self.face.ready(&header, conn).await?;
        self.face.health(who).await?;
        let Some(id) = self.id.as_deref().filter(|_| interface == ITEM) else {
            return Err(Error::unsupported());
        };
        let body = match name {
            "Label" => {
                let label = String::try_from(value).map_err(|_| Error::invalid())?;
                json!({"id":id,"label":label})
            }
            "Attributes" => {
                let attributes = Attributes::try_from(value).map_err(|_| Error::invalid())?;
                json!({"id":id,"attributes":attributes})
            }
            _ => return Err(Error::unsupported()),
        };
        self.face.store(who, "secret.item.set", body).await?;
        Ok(())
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
