// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::{
    registry::Registry,
    store::{self, Config},
};
use bus::SupervisedClient;
use std::path::PathBuf;

pub fn main() -> anyhow::Result<()> {
    buildinfo::exit_on_version!();
    let _guard = logging::init(
        &logging::LogOpts {
            log_level: Some(logging::LogLevel::Warn),
            ..Default::default()
        },
        &logging::StatsOpts::default(),
        logging::LogDefaults::daemon("olmd").with_stats(false),
    )?;
    // Replace any inherited RUST_LOG before constructing the SDK or Bus client.
    // The daemon exposes no reload handle.
    _guard
        .reload_handle()
        .ok_or_else(|| anyhow::anyhow!("LOGGING"))?
        .reload_filter("warn".parse()?)?;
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
    let connection = SupervisedClient::connect_options("olm", &bus::noded_url())
        .verified_unix(options)
        .fatal_on_registration_rejection(true)
        .connect()
        .await?;
    let Some((_, epoch)) = connection.native_context().await else {
        anyhow::bail!("NATIVE_REQUIRED");
    };
    // SAFETY: geteuid has no arguments or memory effects.
    let uid = unsafe { libc::geteuid() };
    let mut citizen = Registry::new(
        config,
        store::state_root().map_err(anyhow::Error::msg)?,
        uid,
        node,
        epoch,
    )
    .map_err(anyhow::Error::msg)?;
    let mut deliveries = connection
        .deliveries()
        .ok_or_else(|| anyhow::anyhow!("NATIVE_REQUIRED"))?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        let delivery = tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = terminate.recv() => break,
            delivery = deliveries.recv() => match delivery { Some(d) => d, None => anyhow::bail!("BROKER_DISCONNECTED") },
        };
        let command = delivery.command();
        let (rc, value) = handle_delivery(&mut citizen, &connection, &delivery).await;
        connection
            .respond_parts(
                command.generation,
                &command.from,
                &command.command,
                command.id.as_deref(),
                rc,
                &value.to_string(),
            )
            .await?;
    }
    connection.close().await;
    Ok(())
}
/// Admit only a current-generation command received on the protected lane.
pub async fn handle_delivery(
    citizen: &mut Registry,
    connection: &SupervisedClient,
    delivery: &bus::SupervisedDelivery,
) -> (u8, serde_json::Value) {
    let command = delivery.command();
    let context = connection.native_context().await;
    if !delivery.protected_recipient()
        || !context.is_some_and(|(generation, _)| generation == command.generation)
    {
        citizen
            .boundary
            .refusal(&command.command, None, "FORBIDDEN");
        return (10, serde_json::json!({"error_code":"FORBIDDEN"}));
    }
    citizen.set_epoch(context.expect("current native generation").1);
    citizen
        .handle(&command.command, command.args.clone(), delivery.principal())
        .await
}
