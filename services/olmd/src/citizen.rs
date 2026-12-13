// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{
    boundary::{Boundary, VERBS},
    requests::{self, Kind},
    store::{self, Config},
};
use bus::native_session::BrokerPrincipal;
use matrix_sdk_common::deserialized_responses::{VerificationLevel, VerificationState};
use matrix_sdk_crypto::{
    DecryptionSettings, EncryptionSyncChanges, MegolmError, OlmMachine, OlmMachineBuilder,
    TrustRequirement,
};
use ruma::{DeviceId, OwnedUserId, RoomId, UserId, events::AnyMessageLikeEventContent, serde::Raw};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

pub type Result<T> = std::result::Result<T, &'static str>;
pub struct Citizen {
    pub boundary: Boundary,
    config: Config,
    root: PathBuf,
    uid: u32,
    lease: Option<std::fs::File>,
    account: Option<String>,
    machine: Option<OlmMachine>,
    pending: BTreeMap<String, (Kind, Value)>,
    reset_failed: bool,
}
fn settings() -> DecryptionSettings {
    DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    }
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("ARGUMENT")
}
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| "ARGUMENT")
}
impl Citizen {
    pub fn new(boundary: Boundary, config: Config, root: PathBuf, uid: u32) -> Self {
        Self {
            boundary,
            config,
            root,
            uid,
            lease: None,
            account: None,
            machine: None,
            pending: BTreeMap::new(),
            reset_failed: false,
        }
    }
    fn machine(&self) -> Result<&OlmMachine> {
        if self.reset_failed {
            return Err("STORE");
        }
        self.machine.as_ref().ok_or("NOT_OPEN")
    }
    async fn open(&mut self, value: &Value, reset: bool) -> Result<Value> {
        if self.reset_failed {
            return Err("STORE");
        }
        let user = UserId::parse(text(value, "user_id")?).map_err(|_| "ARGUMENT")?;
        let device: &DeviceId = text(value, "device_id")?.into();
        if device.as_str().len() > 255 {
            return Err("ARGUMENT");
        }
        if let Some(machine) = &self.machine {
            if reset && (machine.user_id() != user || machine.device_id() == device) {
                return Err("NEW_DEVICE_REQUIRED");
            }
            if !reset && (machine.user_id() != user || machine.device_id() != device) {
                return Err("RESET_REQUIRED");
            }
            if !reset {
                return Ok(json!({"user_id":user,"device_id":device}));
            }
        }
        if self.account.as_deref().is_some_and(|a| a != user.as_str()) {
            return Err("RESET_REQUIRED");
        }
        store::private_directory(&self.root, self.uid)?;
        let passphrase = store::secret(&self.config, &self.root, self.uid)?;
        let directory = store::machine_dir(&self.root, user.as_str(), device.as_str());
        if !reset && !directory.exists() {
            // Reset archives also fence retired device IDs after a daemon
            // restart. Never recreate an archived identity as a new machine.
            let parent = directory.parent().ok_or("STORE")?;
            let prefix = format!(
                "{}.reset-",
                directory.file_name().ok_or("STORE")?.to_string_lossy()
            );
            match std::fs::read_dir(parent) {
                Ok(entries) => {
                    for entry in entries {
                        if entry
                            .map_err(|_| "STORE")?
                            .file_name()
                            .to_string_lossy()
                            .starts_with(&prefix)
                        {
                            return Err("NEW_DEVICE_REQUIRED");
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("STORE"),
            }
        }
        let marker = directory.join("device.json");
        let mut rotation = None;
        if reset {
            if directory.exists() {
                return Err("NEW_DEVICE_REQUIRED");
            }
            let old = self.machine.as_ref().ok_or("RESET_REQUIRED")?;
            let old_directory =
                store::machine_dir(&self.root, user.as_str(), old.device_id().as_str());
            rotation = crate::rotation::snapshot(old).await?;
            // A failed reset must never let a later open recreate keys under
            // the retired device ID. Recovery then requires operator repair.
            self.reset_failed = true;
            self.machine = None;
            self.pending.clear();
            let archive = old_directory.with_extension(format!(
                "reset-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| "STORE")?
                    .as_nanos()
            ));
            std::fs::rename(&old_directory, archive).map_err(|_| "STORE")?;
        }
        if self.lease.is_none() || reset {
            self.lease = Some(store::machine_lease(
                &self.root,
                user.as_str(),
                device.as_str(),
                self.uid,
            )?);
            self.account = Some(user.to_string());
        }
        store::private_directory(&directory, self.uid)?;
        let sql = matrix_sdk_sqlite::SqliteCryptoStore::open(&directory, Some(passphrase.as_str()))
            .await
            .map_err(|_| "STORE")?;
        let machine = OlmMachineBuilder::new(&user, device)
            .with_crypto_store(sql)
            .build()
            .await
            .map_err(|_| "STORE")?;
        self.machine = Some(machine);
        crate::rotation::restore(self.machine.as_ref().ok_or("STORE")?, rotation).await?;
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&marker)
                .map_err(|_| "STORE")?;
            file.write_all(json!({"device_id":device}).to_string().as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|_| "STORE")?;
        }
        self.boundary.record(
            if reset { "reset" } else { "machine-created" },
            json!({"device_id":device}),
        );
        self.reset_failed = false;
        Ok(json!({"user_id":user,"device_id":device}))
    }
    async fn drain(&mut self) -> Result<Vec<Value>> {
        // SDK upload requests can receive a fresh ID on each drain. Retain one
        // outstanding batch until acknowledged, including after HTTP errors.
        if !self.pending.is_empty() {
            return Ok(self
                .pending
                .values()
                .map(|(_, value)| value.clone())
                .collect());
        }
        for request in self
            .machine()?
            .outgoing_requests()
            .await
            .map_err(|_| "STORE")?
        {
            let id = request.request_id().as_str();
            if !self.pending.contains_key(id) {
                self.pending
                    .insert(id.into(), requests::outgoing(id, request.request())?);
            }
        }
        Ok(self
            .pending
            .values()
            .map(|(_, value)| value.clone())
            .collect())
    }
    async fn decrypt(&self, events: &[Value]) -> Result<Vec<Value>> {
        let machine = self.machine()?;
        let mut out = Vec::new();
        for supplied in events {
            let room = RoomId::parse(text(supplied, "room")?).map_err(|_| "ARGUMENT")?;
            let event = &supplied["event"];
            let id = event["event_id"].clone();
            let failed =
                |code| json!({"room":room, "event_id":id, "encrypted":true, "error_code":code});
            let raw = Raw::from_json_string(serde_json::to_string(event).map_err(|_| "ARGUMENT")?)
                .map_err(|_| "ARGUMENT")?;
            let decoded = machine.decrypt_room_event(&raw, &room, &settings()).await;
            let value = match decoded {
                Ok(result) => {
                    let trust = match result.encryption_info.verification_state {
                        VerificationState::Verified => "verified",
                        VerificationState::Unverified(VerificationLevel::UnverifiedIdentity) => {
                            "cross_signed"
                        }
                        VerificationState::Unverified(VerificationLevel::MismatchedSender) => {
                            out.push(failed("MISMATCH"));
                            continue;
                        }
                        _ => "unverified",
                    };
                    let plain: Value =
                        serde_json::from_str(result.event.json().get()).map_err(|_| "MISMATCH")?;
                    if plain["room_id"].as_str() != Some(room.as_str()) {
                        failed("MISMATCH")
                    } else {
                        json!({"room":room, "event_id":id, "encrypted":true, "type":plain["type"], "content":plain["content"], "trust":trust})
                    }
                }
                Err(MegolmError::MissingRoomKey(_)) => failed("NO_KEY"),
                Err(_) => failed("MISMATCH"),
            };
            out.push(value);
        }
        Ok(out)
    }
    async fn sync(&mut self, value: &Value) -> Result<Value> {
        let lists = decode(value.get("device_lists").cloned().unwrap_or(json!({})))?;
        let counts = decode(value.get("otk_counts").cloned().unwrap_or(json!({})))?;
        let fallback: Option<Vec<_>> = value
            .get("fallback_keys")
            .filter(|v| !v.is_null())
            .map(|v| decode(v.clone()))
            .transpose()?;
        let to_device = decode(value.get("to_device").cloned().unwrap_or(json!([])))?;
        self.machine()?
            .receive_sync_changes(
                EncryptionSyncChanges {
                    to_device_events: to_device,
                    changed_devices: &lists,
                    one_time_keys_counts: &counts,
                    unused_fallback_keys: fallback.as_deref(),
                    next_batch_token: value
                        .get("next_batch")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                },
                &settings(),
            )
            .await
            .map_err(|_| "SYNC")?;
        let mut events = Vec::new();
        if let Some(rooms) = value["rooms"].as_object() {
            for (room, input) in rooms {
                let room_id = RoomId::parse(room).map_err(|_| "ARGUMENT")?;
                if let Some(members) = input.get("members") {
                    let users: Vec<OwnedUserId> = decode(members.clone())?;
                    self.machine()?
                        .update_tracked_users(users.iter().map(|u| u.as_ref()))
                        .await
                        .map_err(|_| "STORE")?;
                }
                if input["membership_changed"] == true {
                    self.machine()?
                        .discard_room_key(&room_id)
                        .await
                        .map_err(|_| "STORE")?;
                }
                if let Some(content) = input.get("encryption") {
                    crate::rotation::save(self.machine()?, &room_id, content).await?;
                }
                for event in input["events"].as_array().into_iter().flatten() {
                    events.push(json!({"room":room,"event":event}));
                }
            }
        }
        let events = self.decrypt(&events).await?;
        Ok(json!({"events": events, "requests": self.drain().await?}))
    }
    async fn encrypt(&mut self, value: &Value) -> Result<Value> {
        let room = RoomId::parse(text(value, "room")?).map_err(|_| "ARGUMENT")?;
        let users: Vec<OwnedUserId> = decode(value["members"].clone())?;
        self.machine()?
            .update_tracked_users(users.iter().map(|u| u.as_ref()))
            .await
            .map_err(|_| "STORE")?;
        let requests = self.drain().await?;
        if !requests.is_empty() {
            return Ok(json!({"requests": requests}));
        }
        if let Some((id, request)) = self
            .machine()?
            .get_missing_sessions(users.iter().map(|u| u.as_ref()))
            .await
            .map_err(|_| "STORE")?
        {
            let wire = requests::wire(id.as_str(), request)?;
            self.pending
                .insert(id.to_string(), (Kind::Claim, wire.clone()));
            return Ok(json!({"requests":[wire]}));
        }
        let settings = crate::rotation::load(self.machine()?, &room).await?;
        for request in self
            .machine()?
            .share_room_key(&room, users.iter().map(|u| u.as_ref()), settings)
            .await
            .map_err(|_| "ENCRYPT")?
        {
            let wire = requests::device(&request)?;
            self.pending
                .insert(request.txn_id.to_string(), (Kind::Device, wire));
            self.boundary.record("session-shared", json!({"room":room}));
        }
        if !self.pending.is_empty() {
            return Ok(
                json!({"requests":self.pending.values().map(|(_, v)|v.clone()).collect::<Vec<_>>()}),
            );
        }
        let content: Raw<AnyMessageLikeEventContent> = Raw::from_json_string(
            serde_json::to_string(&value["content"]).map_err(|_| "ARGUMENT")?,
        )
        .map_err(|_| "ARGUMENT")?;
        let encrypted = self
            .machine()?
            .encrypt_room_event_raw(&room, text(value, "type")?, &content)
            .await
            .map_err(|_| "ENCRYPT")?;
        Ok(json!({"content":encrypted.content}))
    }
    pub async fn handle(
        &mut self,
        verb: &str,
        value: Value,
        principal: Option<&BrokerPrincipal>,
    ) -> (u8, Value) {
        let result = self.execute(verb, value, principal).await;
        match result {
            Ok(value) => (0, value),
            Err(code) => (10, json!({"error_code":code})),
        }
    }
    pub(crate) async fn execute(
        &mut self,
        verb: &str,
        value: Value,
        principal: Option<&BrokerPrincipal>,
    ) -> Result<Value> {
        self.boundary.admit(verb, principal)?;
        match verb {
            "olm.open" => {
                let result = self.open(&value, false).await?;
                self.boundary.claim(principal.ok_or("FORBIDDEN")?);
                Ok(result)
            }
            "olm.reset" => {
                let result = self.open(&value, true).await?;
                self.boundary.claim(principal.ok_or("FORBIDDEN")?);
                Ok(result)
            }
            "olm.sync" => self.sync(&value).await,
            "olm.decrypt" => Ok(
                json!({"events":self.decrypt(value["events"].as_array().ok_or("ARGUMENT")?).await?}),
            ),
            "olm.encrypt" => self.encrypt(&value).await,
            "olm.sent" => {
                let id = text(&value, "id")?;
                let Some((kind, _)) = self.pending.get(id) else {
                    return Ok(json!({}));
                };
                let kind = *kind;
                let status = value["status"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or("ARGUMENT")?;
                requests::sent(self.machine()?, kind, id, status, &value["body"]).await?;
                self.pending.remove(id);
                Ok(json!({}))
            }
            "olm.status" => Ok(
                json!({"open":self.machine.is_some(),"pending":self.pending.len(),"caller":"uid"}),
            ),
            "olm.actions" => Ok(
                json!({"actions":VERBS.iter().map(|v|json!({"id":v})).collect::<Vec<_>>(),"execute":false,"execute_exception":"until-phase-2c"}),
            ),
            "olm.history" => Ok(self.boundary.history()),
            _ => Err("UNKNOWN_VERB"),
        }
    }
}
