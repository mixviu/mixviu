// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use mds::{Flags, Tags};

const LIMITED: &str = "mixviu-agentmail-limited";

pub(super) fn marked_draft(state: &AppState) -> ItemId {
    let source = draft(state);
    state
        .mailstore
        .set_keywords(
            1,
            source,
            Flags(Flags::SEEN | Flags::DRAFT | Flags::FLAGGED),
            Tags::from(vec![LIMITED.to_owned()]),
        )
        .unwrap();
    source
}

async fn sent_copy(state: &AppState, due: i64) -> crate::mailstore::EmailRecord {
    assert_eq!(
        release_due(state, move || due).await.unwrap(),
        Outcome::Released
    );
    finish_filing(state).await.unwrap();
    let sent = items(state, 1, MailboxRole::Sent);
    assert_eq!(sent.len(), 1);
    state.mailstore.get_email(1, sent[0]).unwrap()
}

#[tokio::test]
async fn deleted_draft_keeps_held_keywords_in_sent() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = marked_draft(state);
    let (_, due) = hold(state, request(source, "300", &["bob@example.com"])).await;
    state.mailstore.delete_email(1, source).unwrap();

    let copy = sent_copy(state, due).await;
    assert_eq!(copy.keywords, Flags(Flags::SEEN | Flags::FLAGGED));
    assert_eq!(copy.tags, Tags::from(vec![LIMITED.to_owned()]));
    let entry = queue::list(&state.db.conn, 1).await.unwrap().remove(0);
    let payload = queue::scheduled_payload(&state.db, entry.id, state.mailstore.authserv_id())
        .await
        .unwrap()
        .unwrap();
    assert!(!String::from_utf8_lossy(&payload).contains(LIMITED));
}

#[tokio::test]
async fn edited_draft_keeps_its_edits_and_sent_uses_the_accepted_snapshot() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = marked_draft(state);
    let mut args = request(source, "300", &["bob@example.com"]);
    args["create"]["a"][key::PROPERTY] = "held".into();
    let (id, due) = hold(state, args.clone()).await;

    // Simulate an in-place body edit under the same email id.
    let store = &state.mailstore;
    let edited = String::from_utf8_lossy(MESSAGE).replace("Original body.", "Edited body.");
    let hash = store.put_blob(edited.as_bytes()).unwrap();
    let set = crate::mailstore::account_id_to_setid(1);
    store
        .mds()
        .with_set_tx(&set, |tx| {
            tx.tx()
                .execute(
                    "UPDATE item SET blob_hash=?1 WHERE id=?2",
                    params![mds::blob::hex(&hash), source.0.to_string()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    store
        .set_keywords(1, source, Flags(Flags::DRAFT), Tags::new())
        .unwrap();
    assert_eq!(hold(state, args).await, (id, due));

    let copy = sent_copy(state, due).await;
    assert_ne!(copy.id, source);
    assert_eq!(store.read_blob(copy.blob_hash).unwrap(), MESSAGE);
    assert_eq!(copy.keywords, Flags(Flags::SEEN | Flags::FLAGGED));
    assert_eq!(copy.tags, Tags::from(vec![LIMITED.to_owned()]));
    assert_eq!(items(state, 1, MailboxRole::Drafts), vec![source]);
    let draft = store.get_email(1, source).unwrap();
    assert_eq!(draft.blob_hash, hash);
    assert_eq!(draft.keywords, Flags(Flags::DRAFT));
    assert!(draft.tags.is_empty());
}

#[tokio::test]
async fn update_patches_the_restored_keywords() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = marked_draft(state);
    let mut args = request(source, "300", &["bob@example.com"]);
    args["onSuccessUpdateEmail"] = json!({"#a":{"keywords/$flagged":null,"keywords/filed":true}});
    let (_, due) = hold(state, args).await;
    state.mailstore.delete_email(1, source).unwrap();

    let copy = sent_copy(state, due).await;
    assert_eq!(copy.keywords, Flags(Flags::SEEN));
    assert_eq!(copy.tags, Tags::from(vec![LIMITED.into(), "filed".into()]));
}

#[tokio::test]
async fn old_hold_without_keywords_files_seen_only() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = marked_draft(state);
    let (_, due) = hold(state, request(source, "300", &["bob@example.com"])).await;
    execute(state, r#"UPDATE scheduled_submissions SET filing='"Sent"'"#);
    state.mailstore.delete_email(1, source).unwrap();

    let copy = sent_copy(state, due).await;
    assert_eq!(copy.keywords, Flags(Flags::SEEN));
    assert!(copy.tags.is_empty());
}

#[tokio::test]
async fn replacement_captures_the_named_drafts_keywords_again() {
    let (_dir, built) = fixture().await;
    let state = &built.app_state;
    let source = draft(state);
    let (id, _) = hold(state, request(source, "300", &["bob@example.com"])).await;
    state
        .mailstore
        .set_keywords(
            1,
            source,
            Flags(Flags::DRAFT | Flags::ANSWERED | Flags::DELETED),
            Tags::from(vec![LIMITED.into()]),
        )
        .unwrap();
    let mut args = request(source, "600", &["bob@example.com"]);
    args["update"] = json!({id:{"undoStatus":"canceled"}});
    let (replacement, _) = hold(state, args).await;
    state.mailstore.delete_email(1, source).unwrap();

    // Moving the same snapshot again still works without a live draft.
    let mut args = request(source, "900", &["bob@example.com"]);
    args["update"] = json!({replacement:{"undoStatus":"canceled"}});
    let (_, due) = hold(state, args).await;
    let copy = sent_copy(state, due).await;
    assert_eq!(copy.keywords, Flags(Flags::SEEN | Flags::ANSWERED));
    assert_eq!(copy.tags, Tags::from(vec![LIMITED.into()]));
}
