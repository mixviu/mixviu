// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::props::aliases;

pub(super) fn first_line(
    conn: &Mutex<Connection>,
    store: &SqliteMailStore,
    sender: &Member,
    request: &Start,
    line_id: &str,
    named: &[files::Named],
) -> Result<Option<Line>> {
    let from = request.from.as_deref().map(aliases::canon);
    let Some(id) = store.chat_for_first_line(
        sender.account,
        None,
        &request.topic,
        line_id,
        &aliases::canon(&request.to),
        from.as_deref(),
    )?
    else {
        return Ok(None);
    };
    let Some(chat) = store.chat(sender.account, &id)? else {
        return Ok(None);
    };
    let Some(mut stored) = store.chat_replay(sender.account, &chat, line_id)? else {
        return Ok(None);
    };
    if stored.line.state != LineState::Delivered {
        // A crash can leave the sender's state behind the peer's receipt.
        // Nothing else repairs it once the alias has moved, so finish it here.
        let peer = {
            let db = conn
                .lock()
                .map_err(|_| anyhow!("account DB lock poisoned"))?;
            member(&db, "chat_key", &chat.peer_key)?
        };
        let Some(peer) = peer else {
            return Ok(None);
        };
        if !store.chat_receipt(peer.account, &chat.for_peer(&sender.key), line_id)? {
            return Ok(None);
        }
        store.finish_chat_line(sender.account, &mut stored.line, LineState::Delivered)?;
    }
    let raw = store.mds().get_blob(&stored.blob)?;
    check_text(&raw, &request.text)?;
    if !same_files(
        &stored.files,
        named.iter().map(|file| (&file.hash, &file.name)),
    ) {
        return Err(Refusal::DifferentFiles.into());
    }
    Ok(Some(stored.line))
}

pub(super) fn check_text<'a>(raw: &'a [u8], text: &str) -> Result<mail_parser::Message<'a>> {
    let parsed = parse(raw)?;
    let original = parsed
        .body_text(0)
        .ok_or_else(|| anyhow!("chat copy has no text body"))?;
    if original != text {
        return Err(Refusal::DifferentText.into());
    }
    Ok(parsed)
}
