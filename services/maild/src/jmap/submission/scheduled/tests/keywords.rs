// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use mds::{Flags, Tags};

const LIMITED: &str = "mixviu-agentmail-limited";

fn marked_draft(state: &AppState) -> ItemId {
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
}
