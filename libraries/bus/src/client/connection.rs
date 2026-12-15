// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Typed compatibility surface over the canonical native ABP client.

use super::{ClientError, IncomingCommand};
use crate::{
    BusMessage,
    native_client::{NativeIncomingReceiver, NodedClient},
};
use std::collections::BTreeMap;
use std::sync::Mutex;
use tokio::sync::mpsc;

/// One registered broker connection. Explicit close provides deterministic
/// teardown; the native client owns framing, correlation and socket lifetime.
pub struct Connection {
    name: String,
    inner: NodedClient,
    incoming: Mutex<Option<ConnectionIncoming>>,
    protected_recipient: bool,
    native_epoch: Option<crate::native_session::HexBytes<16>>,
}

pub(crate) enum ConnectionIncoming {
    Legacy(NativeIncomingReceiver),
    #[cfg(unix)]
    Unix(crate::native_client::unix::VerifiedIncoming, bool),
}

impl ConnectionIncoming {
    pub(crate) async fn recv(
        &mut self,
    ) -> Option<(
        crate::native_client::BoundedIncomingEvent,
        Option<crate::native_session::BrokerPrincipal>,
        bool,
        bool,
    )> {
        match self {
            Self::Legacy(receiver) => receiver
                .recv()
                .await
                .map(|event| (event, None, false, false)),
            #[cfg(unix)]
            Self::Unix(receiver, command_due) => {
                use crate::native_client::unix::{Delivery, VerifiedIncoming};
                use std::sync::atomic::Ordering;
                let delivery = match receiver {
                    VerifiedIncoming::Unbounded(receiver) => receiver.recv().await,
                    VerifiedIncoming::Bounded {
                        commands,
                        refusals,
                        gap,
                        lost,
                    } => {
                        // At most one control event may overtake queued work.
                        // Leave counters/flags pending until the next turn.
                        if *command_due && let Ok(command) = commands.try_recv() {
                            // The reader enqueues only `VerifiedCommand::new`
                            // on this lane (native.rs, NativeSender::VerifiedBounded):
                            // gaps travel on the `gap` flag and refusals on
                            // their own lane, so no marker can be skipped here.
                            debug_assert!(command.delivery() == Delivery::Command);
                            *command_due = false;
                            let (command, principal) = command.into_parts();
                            return Some((
                                crate::native_client::BoundedIncomingEvent::Command(command),
                                principal,
                                true,
                                false,
                            ));
                        }
                        let dropped = lost.swap(0, Ordering::Relaxed);
                        if dropped != 0 {
                            *command_due = true;
                            return Some((
                                crate::native_client::BoundedIncomingEvent::Overflow { dropped },
                                None,
                                true,
                                false,
                            ));
                        }
                        if gap.swap(false, Ordering::AcqRel) {
                            *command_due = true;
                            return Some((
                                crate::native_client::BoundedIncomingEvent::Overflow { dropped: 1 },
                                None,
                                true,
                                false,
                            ));
                        }
                        tokio::select! {
                            biased;
                            command = commands.recv() => match command {
                                Some(command) => Some(command),
                                None => refusals.recv().await,
                            },
                            refused = refusals.recv() => match refused {
                                Some(refused) => Some(refused),
                                None => commands.recv().await,
                            },
                        }
                    }
                };
                delivery.map(|delivery| {
                    if delivery.delivery() == Delivery::Gap {
                        *command_due = true;
                        return (
                            crate::native_client::BoundedIncomingEvent::Overflow { dropped: 1 },
                            None,
                            true,
                            false,
                        );
                    }
                    let refuse = delivery.delivery() == Delivery::Refuse;
                    *command_due = refuse;
                    let (command, principal) = delivery.into_parts();
                    (
                        crate::native_client::BoundedIncomingEvent::Command(command),
                        if refuse { None } else { principal },
                        true,
                        refuse,
                    )
                })
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct ConnectionOptions {
    #[cfg(unix)]
    pub unix: Option<crate::native_client::UnixConnectOptions>,
    pub provenance: Option<crate::RegisterProvenance>,
    pub commands: Option<Vec<crate::CommandDescriptor>>,
    pub command_names: Option<Vec<String>>,
    pub capacity: Option<usize>,
    /// Answer id-bearing requests the bounded lane drops with a correlated
    /// `BUSY` reply. Off by default: a dropped request is then silent.
    pub refuse_overflowed_requests: bool,
}

impl Connection {
    pub(crate) fn set_command_names(&self, names: Vec<String>) {
        self.inner.set_command_names(names);
    }
    pub async fn connect(name: &str, url: &str) -> Result<Self, ClientError> {
        Self::connect_with_options(name, url, &ConnectionOptions::default()).await
    }

    pub(crate) async fn connect_with_options(
        name: &str,
        url: &str,
        options: &ConnectionOptions,
    ) -> Result<Self, ClientError> {
        #[cfg(unix)]
        if let Some(unix) = &options.unix {
            // Only the RPC builder may select a bound; never silently turn a
            // lossy policy into a verified one or accept two capacity sources.
            if unix.incoming_capacity.is_some() {
                return Err(ClientError::Native(anyhow::anyhow!(
                    "set verified incoming capacity through bounded_incoming_rpc"
                )));
            }
            if let Some(capacity) = options.capacity {
                if !options.refuse_overflowed_requests {
                    return Err(ClientError::Native(anyhow::anyhow!(
                        "verified supervision requires bounded_incoming_rpc, not lossy bounded_incoming"
                    )));
                }
                if !(1..=1024).contains(&capacity) {
                    return Err(ClientError::Native(anyhow::anyhow!(
                        "invalid verified incoming capacity: expected 1..=1024"
                    )));
                }
            }
            let mut unix = unix.clone();
            unix.incoming_capacity = options.capacity;
            match NodedClient::connect_unix(name, url, &unix, options.provenance.clone())
                .await
                .map_err(unix_client_error)?
            {
                crate::native_client::UnixConnectOutcome::VerifiedUnix(connection) => {
                    let native_epoch = Some(
                        connection
                            .session_context()
                            .await
                            .map_err(|_| {
                                ClientError::Native(anyhow::anyhow!("native hello failed"))
                            })?
                            .broker_epoch,
                    );
                    let (inner, incoming) = connection.into_supervised_parts();
                    if let Some(commands) = &options.commands {
                        inner.set_commands(commands.clone());
                    }
                    if let Some(names) = &options.command_names {
                        inner.set_command_names(names.clone());
                    }
                    return Ok(Self {
                        name: name.to_owned(),
                        inner,
                        incoming: Mutex::new(Some(ConnectionIncoming::Unix(incoming, false))),
                        protected_recipient: true,
                        native_epoch,
                    });
                }
                crate::native_client::UnixConnectOutcome::UnverifiedTcp { client, unix_error } => {
                    if options.capacity.is_some() {
                        client.close().await;
                        return Err(ClientError::Native(anyhow::anyhow!(
                            "bounded verified supervision refuses unbounded TCP fallback"
                        )));
                    }
                    if let Some(commands) = &options.commands {
                        client.set_commands(commands.clone());
                    }
                    if let Some(names) = &options.command_names {
                        client.set_command_names(names.clone());
                    }
                    tracing::warn!(service = name, error = %unix_error, "native endpoint missing; TCP recipient is unprotected");
                    let incoming = client
                        .take_native_incoming()
                        .await
                        .map(ConnectionIncoming::Legacy);
                    return Ok(Self {
                        name: name.to_owned(),
                        inner: client,
                        incoming: Mutex::new(incoming),
                        protected_recipient: false,
                        native_epoch: None,
                    });
                }
            }
        }
        if options.refuse_overflowed_requests && options.capacity == Some(0) {
            return Err(ClientError::Native(anyhow::anyhow!(
                "bounded incoming capacity must be non-zero"
            )));
        }
        let inner = NodedClient::connect_with_provenance_and_capacity(
            name,
            url,
            options.provenance.clone(),
            options.capacity,
            options.commands.clone(),
            options.command_names.clone(),
            options.refuse_overflowed_requests,
        )
        .await
        .map_err(ClientError::from_native)?;
        let incoming = inner.take_native_incoming().await;
        Ok(Self {
            name: name.to_owned(),
            inner,
            incoming: Mutex::new(incoming.map(ConnectionIncoming::Legacy)),
            protected_recipient: false,
            native_epoch: None,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn protected_recipient(&self) -> bool {
        self.protected_recipient
    }
    pub(crate) fn native_epoch(&self) -> Option<crate::native_session::HexBytes<16>> {
        self.native_epoch
    }
    pub fn is_connected(&self) -> bool {
        self.inner.is_connected()
    }
    pub fn take_incoming(&self) -> Option<mpsc::UnboundedReceiver<IncomingCommand>> {
        let mut incoming = self
            .incoming
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if matches!(
            &*incoming,
            Some(ConnectionIncoming::Legacy(
                NativeIncomingReceiver::Unbounded(_)
            ))
        ) {
            match incoming.take() {
                Some(ConnectionIncoming::Legacy(NativeIncomingReceiver::Unbounded(receiver))) => {
                    Some(receiver)
                }
                _ => unreachable!("unbounded receiver checked under lock"),
            }
        } else {
            None
        }
    }

    pub(crate) fn take_native_incoming(&self) -> Option<ConnectionIncoming> {
        self.incoming
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    pub async fn call_typed(
        &self,
        to: &str,
        command: &str,
        args: serde_json::Value,
    ) -> Result<crate::PortReply, ClientError> {
        self.inner
            .call_typed(to, command, args)
            .await
            .map_err(ClientError::from_native)
    }

    pub async fn send(
        &self,
        to: &str,
        command: &str,
        args: serde_json::Value,
    ) -> Result<(), ClientError> {
        self.inner
            .send(to, command, args)
            .await
            .map_err(ClientError::from_native)
    }

    pub async fn list_services(&self) -> Result<Vec<String>, ClientError> {
        self.inner
            .list_services()
            .await
            .map_err(ClientError::from_native)
    }

    pub async fn call(
        &self,
        to: &str,
        command: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, ClientError> {
        let body = if args.is_null() {
            String::new()
        } else {
            serde_json::to_string(&args)?
        };
        self.call_with_headers(to, command, &BTreeMap::new(), &body)
            .await
    }

    pub async fn call_with_headers(
        &self,
        to: &str,
        command: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> Result<serde_json::Value, ClientError> {
        let (rc, body, error) = self
            .call_with_headers_raw(to, command, headers, body)
            .await?;
        if rc >= crate::RC_ERROR {
            let mut response = BusMessage::new().with_body(&body);
            if let Some(error) = error {
                response.set("error", &error);
            }
            return Err(ClientError::Refused {
                rc,
                message: response.error_message(),
            });
        }
        Ok(if body.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&body).unwrap_or(serde_json::Value::String(body))
        })
    }

    pub async fn call_with_headers_raw(
        &self,
        to: &str,
        command: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> Result<(u8, String, Option<String>), ClientError> {
        self.inner
            .call_with_headers_raw(to, command, headers, body)
            .await
            .map_err(ClientError::from_native)
    }

    /// [`Self::call_with_headers_raw`] waiting up to `limit` for the response.
    pub async fn call_with_headers_raw_within(
        &self,
        to: &str,
        command: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
        limit: std::time::Duration,
    ) -> Result<(u8, String, Option<String>), ClientError> {
        self.inner
            .call_with_headers_raw_within(to, command, headers, body, limit)
            .await
            .map_err(ClientError::from_native)
    }

    pub async fn send_with_headers(
        &self,
        to: &str,
        command: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> Result<(), ClientError> {
        self.inner
            .send_with_headers(to, command, headers, body)
            .await
            .map_err(ClientError::from_native)
    }

    pub async fn respond_parts(
        &self,
        to: &str,
        command: &str,
        id: Option<&str>,
        rc: u8,
        body: &str,
    ) -> Result<(), ClientError> {
        self.inner
            .respond_parts(to, command, id, rc, body)
            .await
            .map_err(ClientError::from_native)
    }
    pub async fn deregister(&self) -> Result<(), ClientError> {
        self.inner
            .deregister()
            .await
            .map_err(ClientError::from_native)
    }
    pub async fn close(&self) {
        self.inner.close().await;
    }
    pub async fn send_raw(&self, message: &BusMessage) -> Result<(), ClientError> {
        self.inner
            .send_raw(message)
            .await
            .map_err(ClientError::from_native)
    }
}

#[cfg(unix)]
fn unix_client_error(error: crate::native_client::ConnectError) -> ClientError {
    // Endpoint diagnostics wrap the protocol error. Preserve registration
    // rejection through that chain so the supervisor's fatal policy is shared.
    let mut cause: &dyn std::error::Error = &error;
    loop {
        if let Some(rejection) = cause.downcast_ref::<crate::RegistrationRejected>() {
            return ClientError::Rejected(rejection.clone());
        }
        match cause.source() {
            Some(source) => cause = source,
            None => break,
        }
    }
    ClientError::Native(anyhow::Error::new(error))
}
