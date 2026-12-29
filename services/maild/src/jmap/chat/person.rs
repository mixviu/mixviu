// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Db, Member, Result, anyhow, member};
use crate::props::aliases;

pub(super) struct Person {
    pub address: String,
    pub mailbox: Member,
}

#[derive(Debug)]
pub(super) struct AliasUnavailable;

impl std::fmt::Display for AliasUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Chat addresses could not be checked. Try again later.")
    }
}

impl std::error::Error for AliasUnavailable {}

pub(super) async fn person(
    db: &Db,
    domains: &::props::Runtime,
    address: &str,
) -> Result<Option<Person>> {
    let address = aliases::canon(address);
    if let Some(mailbox) = mailbox(db, address.clone()).await? {
        return Ok(Some(Person {
            address: mailbox.address.clone(),
            mailbox,
        }));
    }
    // The domains and aliases runtimes share maild's property store.
    let Some(target) = aliases::chat_target(domains.store().as_ref(), &address)
        .await
        .map_err(|_| AliasUnavailable)?
    else {
        return Ok(None);
    };
    Ok(mailbox(db, target)
        .await?
        .map(|mailbox| Person { address, mailbox }))
}

async fn mailbox(db: &Db, address: String) -> Result<Option<Member>> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        member(&conn, "email", address)
    })
    .await?
}
