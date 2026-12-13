// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! The broker client.
//!
//! A [`Connection`] is one WebSocket to the broker (noded): it registers a
//! service name, correlates requests with their responses and surfaces
//! everything else the broker sends as [`IncomingCommand`]s. It is a single
//! dial: when the socket drops, its incoming stream ends.
//!
//! A [`SupervisedClient`] wraps a connection and owns the connect, register,
//! replay-subscriptions, pump loop. Its incoming stream survives broker
//! restarts, its outbound calls fail fast with a typed error while the
//! broker is away, and every recorded topic subscription is replayed before
//! it reports `Connected` again. Services that must stay registered for the
//! life of a session use it.
//!
//! [`noded_url`] finds the broker: `MIX_NODED_URL`, `MIX_BUS_SOCKET`,
//! the node configuration's Unix socket, then the local runtime Unix socket.

mod connection;
mod contextual;
mod error;
mod locate;
mod supervised;

pub use crate::native_client::IncomingCommand;
pub use connection::Connection;
pub use contextual::{BoundedDeliveryEvent, BoundedDeliveryReceiver};
pub use error::{ClientError, RegistrationRejected, RegistrationRejectionKind, SupervisedError};
pub use locate::{
    DEFAULT_NODED_URL, node_config_path, noded_url, noded_url_with_config, url_from_node_config,
};
pub use supervised::{
    ConnState, MAX_INITIAL_ATTEMPTS, RECONNECT_BACKOFF_MAX, SubscriptionRegistry, SupervisedClient,
    SupervisedConnectOptions, SupervisedDelivery, initial_connect_backoff_budget,
};
