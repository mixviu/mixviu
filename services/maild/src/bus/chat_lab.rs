// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use ::bus::BusMessage;
use crate::chat_lab::{CHANGES, clock, fixture_member};
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Readers {
    tasks: BTreeMap<String, tokio::task::JoinHandle<()>>,
}

impl Drop for Readers {
    fn drop(&mut self) {
        for task in self.tasks.values() {
            task.abort();
        }
    }
}

impl Readers {
    pub async fn watch(
        &mut self, connection: &Arc<VerifiedConnection>, db: &db::Db,
        cmd: &IncomingCommand, caller: Caller<'_>,
    ) -> (i32, String) {
        let refused = || (10, json!({"error":"fixture watch refused"}).to_string());
        if !matches!(caller, Caller::Local(_)) || !matches!(cmd.from.as_str(), "chat-alex" | "chat-sam") {
            return refused();
        }
        let args = resolve_args(cmd);
        let Some(token) = args["token"].as_str() else {return refused()};
        let Some(account) = crate::auth::tokens::authenticate_bearer(db, token).await else {return refused()};
        if !fixture_member(db, account).unwrap_or(false) {
            return refused();
        }
        if let Some(old) = self.tasks.remove(&cmd.from) {
            old.abort();
        }
        let mut changes = CHANGES.subscribe();
        let name = cmd.from.clone();
        let connection = connection.clone();
        self.tasks.insert(cmd.from.clone(), tokio::spawn(async move {
            loop {
                let change = match changes.recv().await {
                    Ok(change) if change.account == account => Some(change),
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => None,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let mut msg = BusMessage::new().with_header("type", "event")
                    .with_header("from", "maild").with_header("to", &name)
                    .with_header("command", "maild.chat-lab.changed");
                let sent = clock();
                msg.body = match change {
                    Some(c) => json!({"account":account,"chat":c.chat,"seq":c.seq,"filed":c.filed,"sent":sent}),
                    None => json!({"account":account,"gap":true,"sent":sent}),
                }.to_string();
                if connection.client().send_raw(&msg).await.is_err() {
                    break;
                }
                eprintln!("CHAT_EVENT account={account}");
            }
        }));
        (0, json!({"account":account}).to_string())
    }
}
