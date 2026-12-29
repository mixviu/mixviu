// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    Chat, Db, Member, PairAddresses, Refusal, Result, SqliteMailStore, admitted_for_groups, anyhow,
    domain, group, member,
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
    let address = aliases::canon(address);
    if let Some(mailbox) = mailbox(db, vec![address.clone()]).await? {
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
    // A target must be a mailbox on this maild. This path has no remote delivery.
    Ok(
        mailbox(db, crate::smtp::envelope::mailbox_addresses(&target))
            .await?
            .map(|mailbox| Person { address, mailbox }),
    )
}

async fn mailbox(db: &Db, addresses: Vec<String>) -> Result<Option<Member>> {
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|_| anyhow!("account DB lock poisoned"))?;
        for address in addresses {
            if let Some(mailbox) = member(&conn, "email", address)? {
                return Ok(Some(mailbox));
            }
        }
        Ok(None)
    })
    .await?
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

pub(super) async fn admitted_addresses(
    runtime: &::props::Runtime,
    sender: &Member,
    from: Option<&str>,
    to: &str,
    peer: Option<&Member>,
) -> Result<bool> {
    let own = domain(&sender.address);
    let other = domain(to);
    let (own_group, other_group) = tokio::join!(group(runtime, own), group(runtime, other));
    let (own_group, other_group) = (own_group?, other_group?);
    let admitted = admitted_for_groups(sender, to, peer, &own_group, &other_group)?;
    let Some(peer) = peer.filter(|_| admitted) else {
        return Ok(false);
    };
    for name in [from.map(domain).unwrap_or(own), domain(&peer.address)] {
        if !name.eq_ignore_ascii_case(own)
            && !name.eq_ignore_ascii_case(other)
            && group(runtime, name).await? != own_group
        {
            return Ok(false);
        }
    }
    Ok(true)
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
