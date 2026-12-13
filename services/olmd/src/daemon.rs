// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{
    boundary::Boundary,
    citizen::Citizen,
    store::{self, Config},
};
use bus::native_client::{Delivery, NodedClient, UnixConnectOutcome};
use std::path::PathBuf;

pub fn main() -> anyhow::Result<()> {
    buildinfo::exit_on_version!();
    let _guard = logging::init(
        &logging::LogOpts::default(),
        &logging::StatsOpts::default(),
        logging::LogDefaults::daemon("olmd").with_stats(false),
    )?;
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() == 4 && args[1] == "--provision" {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(crate::provision::run(
                std::path::Path::new(&args[2]),
                std::path::Path::new(&args[3]),
            ))
            .map_err(anyhow::Error::msg);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve())
}
async fn serve() -> anyhow::Result<()> {
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or_else(|| anyhow::anyhow!("CONFIG"))?
        .join("mix/olmd.conf.mix");
    let config: Config =
        config::load_conf_mix_path(&path).map_err(|_| anyhow::anyhow!("CONFIG"))?;
    if config.caller != "uid" {
        anyhow::bail!("CALLER_POLICY");
    }
    let node = config::node::load_node_config()?
        .ok_or_else(|| anyhow::anyhow!("NODE_CONFIG"))?
        .node;
    let account = bus::client_helpers::resolve_broker_account()?;
    let mut options = bus::client_helpers::unix_connect_options(account)?;
    options.require_native_session = true;
    options.allow_unverified_tcp_fallback = false;
    let UnixConnectOutcome::VerifiedUnix(connection) =
        NodedClient::connect_unix("olm", &bus::noded_url(), &options, None).await?
    else {
        anyhow::bail!("NATIVE_REQUIRED");
    };
    let epoch = connection.session_context().await?.broker_epoch;
    // SAFETY: geteuid has no arguments or memory effects.
    let uid = unsafe { libc::geteuid() };
    let boundary = Boundary::new(uid, node, epoch, &config.caller).map_err(anyhow::Error::msg)?;
    let mut citizen = Citizen::new(
        boundary,
        config,
        store::state_root().map_err(anyhow::Error::msg)?,
        uid,
    );
    loop {
        let delivery = tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
                delivery = connection.recv_shared() => match delivery { Some(d) => d, None => anyhow::bail!("BROKER_DISCONNECTED") },
        };
        if delivery.delivery() == Delivery::Gap {
            anyhow::bail!("BROKER_GAP");
        }
        let command = delivery.command();
        let (rc, value) = if delivery.delivery() == Delivery::Refuse {
            (10, serde_json::json!({"error_code":"BUSY"}))
        } else {
            citizen
                .handle(
                    &command.command,
                    command.args.clone(),
                    delivery.trusted_context(),
                )
                .await
        };
        connection
            .client()
            .respond_parts(
                &command.from,
                &command.command,
                command.id.as_deref(),
                rc,
                &value.to_string(),
            )
            .await?;
    }
    connection.client().close().await;
    Ok(())
}
