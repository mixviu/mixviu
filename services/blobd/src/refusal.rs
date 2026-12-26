//! Refusal texts: the fatal startup refusals with their one way out, and
//! the byte lane's answer to a write it will not serve.
//!
//! A refusal must reach the operator on both channels before the exit:
//! stderr via `eprintln!` (a binary run by hand must see the reason without
//! `journalctl`) and journald via `tracing::error!`. Unit tests below pin
//! the operator-facing texts; no repository gate matches them verbatim.

use std::net::SocketAddr;
use std::path::Path;

use tracing::error;

/// The body of the lane's HTTP 401 to a write from another host under
/// `lane_auth: local-writes`.
pub fn ticket_required() -> serde_json::Value {
    serde_json::json!({
        "error": "ticket_required",
        "hint": "put it on your own node's blobd, then have the target run blob.fetch",
    })
}

/// Report `message` on stderr and journald, then exit 2.
pub fn fatal(message: &str) -> ! {
    eprintln!("{message}");
    error!("{message}");
    std::process::exit(2);
}

/// The mesh bind proof failed: `bind` is not this node's routed mesh
/// address.
pub fn not_mesh(bind: SocketAddr, mesh_addr: &str) -> String {
    let shown = if mesh_addr.is_empty() {
        "<absent>"
    } else {
        mesh_addr
    };
    format!(
        "lane_bind {bind} is not this node's routed mesh address (mesh_addr {shown:?}) — the lane serves only the mesh; refusing to start"
    )
}

/// The mesh bind proof failed by class: `bind` is `class` (loopback,
/// link-local, multicast, unspecified, broadcast or non-private), not a
/// private inner address, whatever `mesh_addr` says.
pub fn not_inner(bind: SocketAddr, class: &str) -> String {
    format!(
        "lane_bind {bind} is refused as {class}: a lane binds only a private inner address (RFC 1918, RFC 6598 or IPv6 ULA) — the lane serves the inner network only; set mesh_addr and lane_bind to the node's inner address; refusing to start"
    )
}

/// Another instance holds the root's flock: one GC owner per root.
pub fn root_locked(path: &Path) -> String {
    format!(
        "another instance holds {}; one GC owner per root — exiting",
        path.display()
    )
}

/// The config file could not be read.
pub fn config_read(path: &Path, error: &std::io::Error) -> String {
    format!("read config {}: {error}", path.display())
}

/// The config file did not parse or validate.
pub fn config_parse(path: &Path, error: &str) -> String {
    format!("parse config {}: {error}", path.display())
}

/// The lane's TCP bind failed after the mesh bind proof passed.
pub fn lane_bind_io(bind: SocketAddr, error: &std::io::Error) -> String {
    format!("bind byte lane {bind}: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_mesh_keeps_the_operator_text() {
        assert_eq!(
            not_mesh("127.0.0.1:4210".parse().unwrap(), "10.7.0.9"),
            "lane_bind 127.0.0.1:4210 is not this node's routed mesh address (mesh_addr \"10.7.0.9\") — the lane serves only the mesh; refusing to start"
        );
        // An absent mesh_addr shows as the quoted <absent> token, not "".
        assert_eq!(
            not_mesh("127.0.0.1:4210".parse().unwrap(), ""),
            "lane_bind 127.0.0.1:4210 is not this node's routed mesh address (mesh_addr \"<absent>\") — the lane serves only the mesh; refusing to start"
        );
    }

    #[test]
    fn not_inner_names_the_address_and_its_class() {
        assert_eq!(
            not_inner("127.0.0.1:4210".parse().unwrap(), "loopback"),
            "lane_bind 127.0.0.1:4210 is refused as loopback: a lane binds only a private inner address (RFC 1918, RFC 6598 or IPv6 ULA) — the lane serves the inner network only; set mesh_addr and lane_bind to the node's inner address; refusing to start"
        );
        assert_eq!(
            not_inner("192.0.2.5:4210".parse().unwrap(), "non-private"),
            "lane_bind 192.0.2.5:4210 is refused as non-private: a lane binds only a private inner address (RFC 1918, RFC 6598 or IPv6 ULA) — the lane serves the inner network only; set mesh_addr and lane_bind to the node's inner address; refusing to start"
        );
    }

    #[test]
    fn ticket_required_keeps_the_wire_text() {
        assert_eq!(
            ticket_required().to_string(),
            r#"{"error":"ticket_required","hint":"put it on your own node's blobd, then have the target run blob.fetch"}"#
        );
    }

    #[test]
    fn root_locked_keeps_the_flock_text() {
        assert_eq!(
            root_locked(Path::new("/var/lib/mix/blobd")),
            "another instance holds /var/lib/mix/blobd; one GC owner per root — exiting"
        );
    }

    #[test]
    fn config_messages_keep_their_texts() {
        assert_eq!(
            config_read(Path::new("/etc/blobd.conf"), &std::io::Error::other("nope")),
            "read config /etc/blobd.conf: nope"
        );
        assert_eq!(
            config_parse(Path::new("/etc/blobd.conf"), "root: bad value"),
            "parse config /etc/blobd.conf: root: bad value"
        );
    }

    #[test]
    fn lane_bind_io_keeps_the_bind_text() {
        assert_eq!(
            lane_bind_io(
                "10.7.0.9:4210".parse().unwrap(),
                &std::io::Error::other("address in use"),
            ),
            "bind byte lane 10.7.0.9:4210: address in use"
        );
    }
}
