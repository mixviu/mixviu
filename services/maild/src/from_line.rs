// SPDX-License-Identifier: MIT OR Apache-2.0

//! From policy for new, immediate submissions only.

use std::collections::BTreeSet;
use std::sync::Arc;

use ::props::Runtime;
use anyhow::Result;
use arc_swap::ArcSwap;
use maild_auth::{Domain, MailAuthSigner};

use crate::config::FromLineMode;
use crate::db::Db;
use crate::maillog::sanitize;
use crate::props::aliases;
use crate::smtp::inbound::{from_mailboxes, spf_domain};

#[derive(Clone)]
pub(crate) struct Policy {
    pub mode: FromLineMode,
    pub signer: Arc<ArcSwap<Option<Arc<MailAuthSigner>>>>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: FromLineMode::Log,
            signer: Arc::new(ArcSwap::from_pointee(None)),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Forbidden(String),
    Unavailable,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden(address) => write!(
                f,
                "You cannot send as {address}. Use your account address or an enabled alias."
            ),
            Self::Unavailable => f.write_str("Cannot check From domains. Please retry later."),
        }
    }
}

impl std::error::Error for Error {}

/// The A-label in small letters. A domain that is no DNS name, such as an
/// address literal, compares as its text in small letters.
fn fold(domain: &str) -> String {
    let domain = domain.trim();
    spf_domain(domain).unwrap_or_else(|| domain.to_ascii_lowercase())
}

struct Domains {
    exact: BTreeSet<String>,
    signer: Arc<Option<Arc<MailAuthSigner>>>,
}

impl Domains {
    async fn read(db: &Db, aliases: &Arc<Runtime>) -> Result<Self> {
        let mut exact = BTreeSet::new();
        for domain in db.distinct_account_domains().await? {
            exact.insert(fold(&domain));
        }
        let rows = aliases.store().list(&aliases::namespace_name()).await?;
        for row in rows.value {
            // An unreadable state still counts as ours.
            if aliases::is_enabled(&row.value).unwrap_or(true)
                && let Some((_, domain)) = row.key.key.rsplit_once('@')
            {
                exact.insert(fold(domain));
            }
        }
        Ok(Self {
            exact,
            signer: db.from_line.signer.load_full(),
        })
    }

    fn is_local(&self, domain: &str) -> bool {
        self.exact.contains(domain)
            || self
                .signer
                .as_deref()
                .is_some_and(|signer| signer.lookup_active(&Domain::new(domain)).is_ok())
    }
}

pub(crate) async fn check(
    db: &Db,
    aliases: &Arc<Runtime>,
    account: &str,
    via: &'static str,
    bytes: &[u8],
) -> Result<(), Error> {
    let mode = db.from_line.mode;
    let warn = |address: &str, reason: &str| {
        let mode = match mode {
            FromLineMode::Log => "log",
            FromLineMode::Refuse => "refuse",
        };
        tracing::warn!(
            rule = "from_line",
            account = %sanitize(account),
            from = %sanitize(address),
            via,
            mode,
            reason,
            "Immediate submission From check"
        );
    };
    let message = mail_parser::MessageParser::default().parse_headers(bytes);
    let mut seen = BTreeSet::new();
    let mut domains = None;
    // A line that gives no address says nothing here, even beside a good one.
    let mut unreadable = message.as_ref().is_none_or(|m| {
        m.header_values("From")
            .any(|field| field.as_address().is_none())
    });
    for mailbox in message.as_ref().into_iter().flat_map(from_mailboxes) {
        let Some((local, domain)) = mailbox.address().and_then(|a| a.rsplit_once('@')) else {
            unreadable = true;
            continue;
        };
        let domain = fold(domain);
        let address = format!("{}@{domain}", local.to_ascii_lowercase());
        if local.is_empty() || domain.is_empty() {
            unreadable = true;
            continue;
        }
        if !seen.insert(address.clone()) {
            continue;
        }
        // The common case needs no domain scan. An authorised sender is
        // allowed regardless of which domains this server hosts.
        if aliases::sender_authorized(aliases, &address, account).await {
            continue;
        }
        if domains.is_none() {
            match Domains::read(db, aliases).await {
                Ok(snapshot) => domains = Some(snapshot),
                Err(error) => {
                    tracing::error!(%error, via, "From check cannot read the local domains");
                    if mode == FromLineMode::Refuse {
                        return Err(Error::Unavailable);
                    }
                    warn(&address, "domains_unavailable");
                    return Ok(());
                }
            }
        }
        if domains.as_ref().is_some_and(|d| d.is_local(&domain)) {
            if mode == FromLineMode::Refuse {
                return Err(Error::Forbidden(sanitize(&address)));
            }
            warn(&address, "forbidden");
            return Ok(());
        }
    }
    if unreadable || seen.is_empty() {
        warn("", "unreadable");
    }
    Ok(())
}
