// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    Chat, ChatAccess, Db, Member, PairAddresses, Refusal, Result, SqliteMailStore, anyhow, domain,
    group, group_domain, member, pair_access,
};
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
    let spellings = address_spellings(address);
    if let Some(mailbox) = mailbox(db.conn.clone(), spellings.clone()).await? {
        return Ok(Some(Person {
            address: mailbox.address.clone(),
            mailbox,
        }));
    }
    // The domains and aliases runtimes share maild's property store.
    for address in spellings {
        if let Some(target) = aliases::chat_target(domains.store().as_ref(), &address)
            .await
            .map_err(|_| AliasUnavailable)?
        {
            // A target must be a mailbox on this maild. There is no remote delivery.
            let mailbox = mailbox(db.conn.clone(), address_spellings(&target)).await?;
            return Ok(mailbox.map(|mailbox| Person { address, mailbox }));
        }
    }
    Ok(None)
}

pub(super) fn address_spellings(address: &str) -> Vec<String> {
    crate::smtp::envelope::mailbox_addresses(&aliases::canon(address))
}

pub(super) async fn from_address(
    db: &Db,
    domains: &::props::Runtime,
    sender: &Member,
    requested: Option<&str>,
) -> Result<Option<String>> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    let from = person(db, domains, requested)
        .await?
        .filter(|person| person.mailbox.key == sender.key)
        .ok_or(Refusal::Recipient)?;
    Ok((from.address != sender.address).then_some(from.address))
}

async fn mailbox(
    conn: std::sync::Arc<std::sync::Mutex<rusqlite::Connection>>,
    addresses: Vec<String>,
) -> Result<Option<Member>> {
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        mailbox_at(&conn, addresses)
    })
    .await?
}

pub(super) fn mailbox_at(
    conn: &rusqlite::Connection,
    addresses: Vec<String>,
) -> Result<Option<Member>> {
    for address in addresses {
        if let Some(mailbox) = member(conn, "email", address)? {
            return Ok(Some(mailbox));
        }
    }
    Ok(None)
}

pub(super) async fn refresh_members(
    db: &Db,
    sender: &Member,
    peer: &Member,
) -> Result<(Member, Member)> {
    let conn = db.conn.clone();
    let (sender_id, peer_id) = (sender.account, peer.account);
    let (current_sender, current_peer) = tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        Ok::<_, anyhow::Error>((
            member(&conn, "id", sender_id)?.ok_or(Refusal::Recipient)?,
            member(&conn, "id", peer_id)?.ok_or(Refusal::Recipient)?,
        ))
    })
    .await??;
    if current_sender.key != sender.key || current_peer.key != peer.key {
        return Err(Refusal::Recipient.into());
    }
    Ok((current_sender, current_peer))
}

pub(super) async fn owns_address(
    db: &Db,
    domains: &::props::Runtime,
    mailbox: &Member,
    address: Option<&str>,
) -> Result<bool> {
    match address {
        None => Ok(true),
        Some(address) => Ok(person(db, domains, address)
            .await?
            .is_some_and(|person| person.mailbox.key == mailbox.key)),
    }
}

pub(super) async fn address_access(
    db: &Db,
    runtime: &::props::Runtime,
    sender: &Member,
    from: Option<&str>,
    to: &str,
    peer: Option<&Member>,
) -> Result<Option<ChatAccess>> {
    let own = group_domain(domain(&sender.address));
    let other = group_domain(domain(to));
    let (own_group, other_group) = tokio::join!(group(runtime, &own), group(runtime, &other));
    let (own_group, other_group) = (own_group?, other_group?);
    let access = {
        let conn = db
            .conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        sender.check(&conn, &[to.to_owned()])?;
        pair_access(sender, peer, &own_group, &other_group)
    };
    let Some(peer) = peer.filter(|_| access.is_some()) else {
        return Ok(None);
    };
    for name in [from.map(domain).unwrap_or(&own), domain(&peer.address)] {
        let name = group_domain(name);
        if name != own && name != other && group(runtime, &name).await? != own_group {
            return Ok(None);
        }
    }
    Ok(access)
}

pub(super) fn check_binding(
    store: &SqliteMailStore,
    sender: &Member,
    peer: &Member,
    chat: &Chat,
) -> Result<()> {
    let addresses = &chat.addresses;
    if store.chat(sender.account, &chat.id)?.is_some_and(|stored| {
        stored.peer_key != peer.key || stored.addresses != *addresses || stored.topic != chat.topic
    }) {
        return Err(Refusal::Recipient.into());
    }
    if addresses != &PairAddresses::default()
        && store.chat(peer.account, &chat.id)?.is_some_and(|stored| {
            stored.peer_key != sender.key
                || stored.addresses.mine != addresses.theirs
                || stored.addresses.theirs != addresses.mine
                || stored.topic != chat.topic
        })
    {
        return Err(Refusal::Recipient.into());
    }
    Ok(())
}
