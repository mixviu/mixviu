// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::requests::{self, Kind};
use matrix_sdk_crypto::{
    DecryptionSettings, EncryptionSyncChanges, OlmMachine, OlmMachineBuilder, TrustRequirement,
    store::MemoryStore, types::requests::AnyOutgoingRequest,
};
use ruma::{room_id, serde::Raw, user_id};
use serde_json::{Value, json};

async fn upload(machine: &OlmMachine) -> Value {
    for r in machine.outgoing_requests().await.unwrap() {
        if let AnyOutgoingRequest::KeysUpload(_) = r.request() {
            let (_, wire) = requests::outgoing(r.request_id().as_str(), r.request()).unwrap();
            requests::sent(
                machine,
                Kind::Upload,
                r.request_id().as_str(),
                200,
                &json!({"one_time_key_counts":{"signed_curve25519":50}}),
            )
            .await
            .unwrap();
            return wire["body"].clone();
        }
    }
    panic!("a new memory machine must upload its device and one-time keys");
}
async fn deliver(
    machine: &OlmMachine,
    requests: &[std::sync::Arc<matrix_sdk_crypto::types::requests::ToDeviceRequest>],
    sender: &str,
) {
    let mut events = Vec::new();
    for request in requests {
        let wire = crate::requests::device(request).unwrap();
        assert_eq!(request.event_type.to_string(), "m.room.encrypted");
        assert!(wire["path"].as_str().unwrap().contains("m.room.encrypted"));
        assert!(!wire["body"].to_string().contains("m.room_key"));
        assert!(!wire["body"].to_string().contains("session_key"));
        for (user, devices) in &request.messages {
            if user == machine.user_id() {
                for content in devices.values() {
                    events.push(
                        serde_json::from_value(
                            json!({"sender":sender,"type":request.event_type,"content":content}),
                        )
                        .unwrap(),
                    );
                }
            }
        }
    }
    let counts = Default::default();
    let lists = Default::default();
    machine
        .receive_sync_changes(
            EncryptionSyncChanges {
                to_device_events: events,
                changed_devices: &lists,
                one_time_keys_counts: &counts,
                unused_fallback_keys: None,
                next_batch_token: None,
            },
            &DecryptionSettings {
                sender_device_trust_requirement: TrustRequirement::Untrusted,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn memory_machines_exchange_rotate_and_decrypt_a_late_key_without_network() {
    let alice = user_id!("@alice:example.test");
    let bob = user_id!("@bob:example.test");
    let room = room_id!("!encrypted:example.test");
    let store = std::sync::Arc::new(MemoryStore::new());
    let a = OlmMachineBuilder::new(alice, "A".into())
        .with_crypto_store(store.clone())
        .build()
        .await
        .unwrap();
    let b = OlmMachine::new(bob, "B".into()).await;
    let ak = upload(&a).await;
    let bk = upload(&b).await;
    let query = json!({"device_keys":{alice.as_str():{"A":ak["device_keys"]},bob.as_str():{"B":bk["device_keys"]}}});
    for m in [&a, &b] {
        m.update_tracked_users([alice, bob]).await.unwrap();
        for r in m.outgoing_requests().await.unwrap() {
            if matches!(r.request(), AnyOutgoingRequest::KeysQuery(_)) {
                requests::sent(m, Kind::Query, r.request_id().as_str(), 200, &query)
                    .await
                    .unwrap();
            }
        }
    }
    let (claim_id, _) = a
        .get_missing_sessions([bob].into_iter())
        .await
        .unwrap()
        .unwrap();
    let first = bk["one_time_keys"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    requests::sent(
        &a,
        Kind::Claim,
        claim_id.as_str(),
        200,
        &json!({"one_time_keys":{bob.as_str():{"B":{first.0:first.1}}}}),
    )
    .await
    .unwrap();
    crate::rotation::save(
        &a,
        room,
        &json!({"algorithm":"m.megolm.v1.aes-sha2","rotation_period_msgs":1}),
    )
    .await
    .unwrap();
    let encryption = crate::rotation::load(&a, room).await.unwrap();
    let shares = a
        .share_room_key(room, [alice, bob].into_iter(), encryption.clone())
        .await
        .unwrap();
    for r in &shares {
        requests::sent(&a, Kind::Device, r.txn_id.as_str(), 200, &json!({}))
            .await
            .unwrap();
    }
    let plain = Raw::from_json_string(
        json!({"msgtype":"m.text","body":"synthetic late-key message"}).to_string(),
    )
    .unwrap();
    let content = a
        .encrypt_room_event_raw(room, "m.room.message", &plain)
        .await
        .unwrap()
        .content;
    let encrypted = Raw::from_json_string(json!({"type":"m.room.encrypted","event_id":"$late","sender":alice,"origin_server_ts":1,"content":content}).to_string()).unwrap();
    let decryption = DecryptionSettings {
        sender_device_trust_requirement: TrustRequirement::Untrusted,
    };
    assert!(
        b.decrypt_room_event(&encrypted, room, &decryption)
            .await
            .is_err()
    );
    deliver(&b, &shares, alice.as_str()).await;
    let result = b
        .decrypt_room_event(&encrypted, room, &decryption)
        .await
        .unwrap();
    let decoded: Value = serde_json::from_str(result.event.json().get()).unwrap();
    assert_eq!(decoded["content"]["body"], "synthetic late-key message");
    drop(a);
    let a = OlmMachineBuilder::new(alice, "A".into())
        .with_crypto_store(store)
        .build()
        .await
        .unwrap();
    let encryption = crate::rotation::load(&a, room).await.unwrap();
    assert_eq!(
        encryption.rotation_period_msgs, 1,
        "rotation limits survive an ordinary machine restart"
    );
    let rotated = a
        .share_room_key(room, [alice, bob].into_iter(), encryption)
        .await
        .unwrap();
    assert!(!rotated.is_empty());
    for r in &rotated {
        requests::sent(&a, Kind::Device, r.txn_id.as_str(), 200, &json!({}))
            .await
            .unwrap();
    }
    let next = a
        .encrypt_room_event_raw(room, "m.room.message", &plain)
        .await
        .unwrap()
        .content;
    let old: Value = serde_json::from_str(content.json().get()).unwrap();
    let new: Value = serde_json::from_str(next.json().get()).unwrap();
    assert_ne!(old["session_id"], new["session_id"]);
    let next = Raw::from_json_string(json!({"type":"m.room.encrypted","event_id":"$rotated","sender":alice,"origin_server_ts":2,"content":next}).to_string()).unwrap();
    assert!(
        b.decrypt_room_event(&next, room, &decryption)
            .await
            .is_err()
    );
    deliver(&b, &rotated, alice.as_str()).await;
    assert!(b.decrypt_room_event(&next, room, &decryption).await.is_ok());
    assert!(
        b.decrypt_room_event(&encrypted, room, &decryption)
            .await
            .is_ok()
    );
}
