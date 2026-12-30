// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Shared property-store namespaces for maild.
//!
//! Each managed namespace gets its own submodule with a
//! `NamespaceSpec` + `SqliteTableMapping` + hooks. The Serve path
//! wires them into a single `PropsRouter` and dispatches
//! `maild.props.*` Bus requests through it.

mod account_guard_store;
pub mod account_overrides;
pub mod accounts;
pub mod aliases;
pub(crate) mod chat_neighbours;
pub mod domains;
pub mod engine_config;
pub mod retention;
pub mod tls_identities;

/// Refuse to make a mailbox or an alias with the name of a private token address
/// that was given out: it would take over the mail sent to the token.
async fn refuse_issued_token(
    vtokens: &crate::vtoken::VtokenStore,
    address: &str,
) -> Result<(), ::props::hooks::HookError> {
    match vtokens.is_issued(address).await {
        Ok(false) => Ok(()),
        Ok(true) => Err(::props::hooks::HookError::validation(format!(
            "{address} is already a private token address; choose another name"
        ))),
        Err(e) => Err(::props::hooks::HookError::hook(format!(
            "token registry read failed: {e}"
        ))),
    }
}
