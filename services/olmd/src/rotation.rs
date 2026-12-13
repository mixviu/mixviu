// SPDX-License-Identifier: MIT OR Apache-2.0
//! Persist only public room rotation metadata through the encrypted SDK store.
//! SDK outbound sessions retain their limits, but a newly rotated session uses
//! the settings passed by the caller. An in-memory cache would lose those
//! limits after an ordinary process restart.
use matrix_sdk_crypto::{OlmMachine, olm::EncryptionSettings};
use ruma::RoomId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};
const KEY: &str = "mix.olmd.rotation.v1";
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Policy {
    millis: Option<u64>,
    messages: Option<u64>,
}
type Policies = BTreeMap<String, Policy>;
async fn policies(machine: &OlmMachine) -> Result<Policies, &'static str> {
    Ok(match snapshot(machine).await? {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| "STORE")?,
        None => BTreeMap::new(),
    })
}
pub(crate) async fn save(
    machine: &OlmMachine,
    room: &RoomId,
    content: &Value,
) -> Result<(), &'static str> {
    if content["algorithm"] != "m.megolm.v1.aes-sha2" {
        return Err("ALGORITHM");
    }
    let policy = Policy {
        millis: content["rotation_period_ms"].as_u64(),
        messages: content["rotation_period_msgs"].as_u64(),
    };
    let mut all = policies(machine).await?;
    if all.get(room.as_str()) == Some(&policy) {
        return Ok(());
    }
    all.insert(room.to_string(), policy);
    let bytes = serde_json::to_vec(&all).map_err(|_| "STORE")?;
    machine
        .store()
        .set_custom_value(KEY, bytes)
        .await
        .map_err(|_| "STORE")
}
pub(crate) async fn load(
    machine: &OlmMachine,
    room: &RoomId,
) -> Result<EncryptionSettings, &'static str> {
    let mut settings = EncryptionSettings::default();
    if let Some(policy) = policies(machine).await?.get(room.as_str()) {
        if let Some(n) = policy.millis {
            settings.rotation_period = Duration::from_millis(n);
        }
        if let Some(n) = policy.messages {
            settings.rotation_period_msgs = n;
        }
    }
    Ok(settings)
}
/// Safe to carry across a device reset: this value has no ratchets or keys.
pub(crate) async fn snapshot(machine: &OlmMachine) -> Result<Option<Vec<u8>>, &'static str> {
    machine
        .store()
        .get_custom_value(KEY)
        .await
        .map_err(|_| "STORE")
}
pub(crate) async fn restore(
    machine: &OlmMachine,
    bytes: Option<Vec<u8>>,
) -> Result<(), &'static str> {
    if let Some(bytes) = bytes {
        machine
            .store()
            .set_custom_value(KEY, bytes)
            .await
            .map_err(|_| "STORE")?;
    }
    Ok(())
}
