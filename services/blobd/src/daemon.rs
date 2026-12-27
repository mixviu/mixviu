// Lifted from src/main.rs so the mixd engine can run blobd as an argv[0]
// personality (mixviu engine-split lab). src/main.rs is now a wrapper.
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use tracing::{error, info, warn};

use crate::citizen::Citizen;
use crate::core::config::Config;
use crate::core::store::{Store, StoreError, StoreOptions};
use crate::lane::LaneBindError;
use crate::refusal;

#[derive(Parser)]
#[command(
    name = "blobd",
    version,
    about = "Node blob store: content-addressed bytes, owner pins, quotas, GC"
)]
struct Cli {
    /// Flat `key: value` configuration file (see docs/blobd).
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,
}

pub fn main() -> anyhow::Result<()> {
    // --version/-V first, before the tokio runtime exists: a thread- or
    // fd-starved host must still get an answer, not a runtime-build panic.
    buildinfo::exit_on_version!();
    // Logging next, before anything else can fail quietly (the
    // 2026-09-26 live-gate lesson: a silent daemon costs a full
    // diagnosis run). The dnsd/wgd logging-only shape — journald-primary,
    // RUST_LOG/EnvFilter honoured (the unit sets
    // RUST_LOG=blobd=info), stats off. The identity is the
    // hyphenated package name; logging derives the EnvFilter target
    // `blobd` from it. The handle is bound for the whole of
    // `main` (drop = final flush).
    let _log_guard = logging::init(
        &logging::LogOpts::default(),
        &logging::StatsOpts::default(),
        logging::LogDefaults::daemon("blobd").with_stats(false),
    )
    .expect("logging init failed");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build the tokio runtime");
    let result = runtime.block_on(async_main());
    // spawn_blocking cannot be aborted once started. A slow local put or GC
    // must not turn the bounded dispatch drain into an unbounded runtime drop.
    runtime.shutdown_timeout(crate::shutdown::CLOSE_TIMEOUT);
    result
}

async fn async_main() -> anyhow::Result<()> {
    let signal = crate::citizen::shutdown_signal()?;
    let shutdown = crate::shutdown::Shutdown::default();
    let cli = Cli::parse();
    let cfg = match &cli.config {
        Some(path) => {
            let parsed = std::fs::read_to_string(path)
                .map_err(|e| refusal::config_read(path, &e))
                .and_then(|text| Config::parse(&text).map_err(|e| refusal::config_parse(path, &e)));
            match parsed {
                Ok(cfg) => cfg,
                Err(message) => refusal::fatal(&message),
            }
        }
        None => Config::default(),
    };

    // Default root: the unit's StateDirectory as systemd hands it over
    // ($STATE_DIRECTORY), else mix:var/blobd. Not the XDG
    // resolver: under the unit's HOME redirect a non-root uid resolves
    // that inside the state dir, not to it.
    let root = cfg.root.clone().unwrap_or_else(|| {
        crate::core::config::default_root(std::env::var("STATE_DIRECTORY").ok().as_deref())
    });

    // `origin` is the node name from node.conf.mix — props-legible,
    // never an IP. `mesh_addr` (the same source noded uses) is what the
    // lane's bind is proved against.
    let node = config::node::load_node_config();
    let (origin, mesh_addr) = match &node {
        Ok(Some(node)) => (node.node.clone(), node.mesh_addr.clone()),
        Ok(None) | Err(_) => {
            warn!("node.conf.mix not found; origin falls back to \"localhost\"");
            ("localhost".to_string(), String::new())
        }
    };

    // The verified Unix endpoint and broker account, before any state
    // opens: blobd registers at Bus principal v2 or not at all.
    let (broker_options, broker_url) = crate::citizen::broker_options()?;

    let store = match Store::open_with_uploads(
        &root,
        StoreOptions::from_config(&cfg, origin),
        crate::core::store::UploadLimits::from_config(&cfg)?,
    ) {
        Ok(store) => Arc::new(store),
        Err(StoreError::Locked(path)) => {
            refusal::fatal(&refusal::root_locked(&path));
        }
        Err(error) => return Err(error.into()),
    };
    let report = store.startup_report();
    if !report.orphans.is_empty() {
        warn!(
            "startup reconcile found {} orphan CAS file(s); run blob.gc to sweep",
            report.orphans.len()
        );
    }

    // Lifecycle maintenance is independent of broker connectivity and whether
    // a byte lane is configured. Never overlap sweeps or block the executor.
    let sweep_store = Arc::clone(&store);
    let sweep = crate::shutdown::AbortTask(tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let store = Arc::clone(&sweep_store);
            match tokio::task::spawn_blocking(move || store.sweep_uploads()).await {
                Ok(Ok(())) => {}
                other => warn!("upload expiry sweep: {other:?}"),
            }
        }
    }));

    // The byte lane. The bind proof runs before any socket is opened —
    // fail closed: the bind IP must be a private inner address (RFC 1918,
    // RFC 6598 or an IPv6 ULA) and this node's own mesh_addr — never
    // unspecified, loopback, link-local, multicast or non-private, even
    // when mesh_addr says so, and never another interface. The listener
    // is bound before the citizen is constructed, so lane.bind/lane.port
    // props only exist once the socket is actually listening.
    let mut lane_task = None;
    let lane = match cfg.lane_bind {
        Some(bind) => {
            let listener = match crate::lane::MeshProvenBind::bind(bind, &mesh_addr).await {
                Ok(listener) => listener,
                Err(LaneBindError::NotInner(class)) => {
                    refusal::fatal(&refusal::not_inner(bind, class));
                }
                Err(LaneBindError::NotMesh) => {
                    refusal::fatal(&refusal::not_mesh(bind, &mesh_addr));
                }
                Err(LaneBindError::Io(e)) => {
                    refusal::fatal(&refusal::lane_bind_io(bind, &e));
                }
            };
            let addr = listener
                .local_addr()
                .map_err(|e| anyhow::anyhow!("byte lane local_addr: {e}"))?;
            let lane_store = Arc::clone(&store);
            let max_uploads = cfg.lane_max_uploads;
            let upload_deadline = std::time::Duration::from_secs(cfg.lane_upload_deadline_secs);
            let lane_auth = cfg.lane_auth;
            let lane_shutdown = shutdown.clone();
            lane_task = Some(crate::shutdown::AbortTask(tokio::spawn(async move {
                if let Err(error) = crate::lane::serve_lane_until(
                    listener,
                    lane_store,
                    max_uploads,
                    upload_deadline,
                    lane_auth,
                    lane_shutdown,
                )
                .await
                {
                    error!("byte lane stopped: {error}");
                }
            })));
            info!("byte lane listening on {addr}");
            Some(addr)
        }
        None => None,
    };

    let instance = cfg.name.clone().unwrap_or_else(|| "default".to_string());
    // The fetch machinery resolves remote lanes and publishes its
    // completion events through blobd's own broker connection (the
    // citizen keeps the slot current across reconnects).
    let fetcher = Arc::new(crate::fetch::Fetcher::production(
        Arc::clone(&store),
        &cfg,
        lane,
        &instance,
    ));
    let citizen = Arc::new(Citizen::new(
        store,
        cfg.service_name(),
        instance,
        lane,
        fetcher,
    ));
    let result = crate::citizen::serve_until(
        citizen,
        cfg.command_max_concurrent,
        signal,
        shutdown.clone(),
        &broker_url,
        &broker_options,
    )
    .await;
    drop(sweep);
    shutdown.stop.cancel();
    if let Some(mut lane) = lane_task
        && tokio::time::timeout(crate::shutdown::DRAIN_TIMEOUT, &mut lane.0)
            .await
            .is_err()
    {
        shutdown.cancel.cancel();
        let _ = tokio::time::timeout(crate::shutdown::CLOSE_TIMEOUT, &mut lane.0).await;
    }
    result
}
