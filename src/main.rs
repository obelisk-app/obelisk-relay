#![recursion_limit = "512"]
#![warn(clippy::missing_errors_doc)]
#![warn(clippy::missing_panics_doc)]
#![warn(clippy::missing_safety_doc)]
#![warn(clippy::clone_on_ref_ptr)]
#![warn(clippy::default_trait_access)]
#![warn(clippy::explicit_deref_methods)]
#![warn(clippy::explicit_iter_loop)]
#![warn(clippy::implicit_clone)]
#![warn(clippy::unnecessary_to_owned)]
#![warn(clippy::redundant_clone)]
#![warn(clippy::needless_collect)]
#![warn(clippy::missing_const_for_fn)]
#![warn(clippy::module_name_repetitions)]

use anyhow::{Context, Result};
use clap::Parser;
use groups_relay::{compaction, config, groups::Groups, server, RelayDatabase};
use nostr_sdk::RelayUrl;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tokio_util_watchdog::Watchdog;

#[derive(Parser, Debug)]
#[command(
    name = "Nip 29",
    version = "0.1.0",
    about = "Adds nip 29 functionality to the provided Nostr relay"
)]
struct Args {
    /// Path to config directory
    #[arg(short, long, default_value = "config")]
    config_dir: String,

    /// Override target WebSocket URL
    #[arg(short, long)]
    relay_url: Option<String>,

    /// Override source address
    #[arg(short, long)]
    local_addr: Option<String>,
}

fn setup_tracing() -> tracing_appender::non_blocking::WorkerGuard {
    #[cfg(feature = "console")]
    {
        use std::time::Duration;
        console_subscriber::ConsoleLayer::builder()
            .server_addr(([0, 0, 0, 0], 6669))
            .retention(Duration::from_secs(3600)) // Keep task history for 1 hour
            .init();
        let (_non_blocking, guard) = tracing_appender::non_blocking(std::io::stdout());
        return guard;
    }

    #[cfg(not(feature = "console"))]
    {
        use tracing_subscriber::{fmt, EnvFilter};

        let env_filter = EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("info,groups_relay=debug,relay_builder=debug"));

        // Create non-blocking stdout writer
        let (non_blocking, guard) = tracing_appender::non_blocking(std::io::stdout());

        fmt()
            .with_writer(non_blocking)
            .with_env_filter(env_filter)
            .with_timer(fmt::time::SystemTime)
            .with_target(true)
            .with_thread_ids(false)
            .with_thread_names(false)
            .with_file(false)
            .with_line_number(false)
            .with_level(true)
            .init();

        guard // Return the guard to keep it alive
    }
}

fn main() -> Result<()> {
    // Keep the guard alive for the entire program duration
    let _guard = setup_tracing();

    // Build runtime with explicit worker thread count to prevent deadlock
    // on low-CPU machines. Default is num_cpus, but with only 2 workers,
    // any race in park/wake coordination can freeze the entire runtime.
    // Also increased blocking thread pool for heavy LMDB load.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(8)
        .max_blocking_threads(2048)
        .thread_keep_alive(Duration::from_secs(60))
        .build()
        .expect("Failed to create Tokio runtime");

    runtime.block_on(async_main())
}

async fn async_main() -> Result<()> {
    // Initialize watchdog to detect runtime stalls
    // With panic(false), it logs diagnostics but doesn't crash
    let _watchdog = Watchdog::builder()
        .heartbeat_period(Duration::from_secs(1))
        .watchdog_timeout(Duration::from_secs(10))
        .triggered_metrics_duration(Duration::from_secs(3))
        .triggered_metrics_collections(30)
        .task_dump_deadline(Duration::from_secs(10))
        .panic(false)
        .thread_name("groups-relay-watchdog")
        .build();

    tracing::info!("Watchdog initialized with 10s timeout");

    let args = Args::parse();
    let config = config::Config::new(&args.config_dir).context("Failed to load configuration")?;
    let mut relay_settings = config
        .get_settings()
        .context("Failed to get relay settings")?;

    // A fresh deployment ships no key, and older ones inherited the committed
    // default whose private half is public. Mint a unique identity before
    // anything signs with it.
    relay_settings.relay_secret_key = config::ensure_relay_identity(
        std::path::Path::new(&args.config_dir),
        &relay_settings.relay_secret_key,
    )
    .context("Failed to establish relay identity")?;

    let mut settings = config::Settings {
        relay_url: relay_settings.relay_url.clone(),
        local_addr: relay_settings.local_addr.clone(),
        admin_keys: relay_settings.admin_pubkeys.clone(),
        moderator_keys: relay_settings.moderator_pubkeys.clone(),
        whitelisted_pubkeys: relay_settings.whitelisted_pubkeys.clone(),
        websocket: relay_settings.websocket.clone(),
        db_path: relay_settings.db_path.clone(),
        max_limit: relay_settings.max_limit,
        max_subscriptions: relay_settings.max_subscriptions,
        relay_name: relay_settings.relay_name.clone(),
        relay_description: relay_settings.relay_description.clone(),
        relay_icon: relay_settings.relay_icon.clone(),
        event_retention: relay_settings.event_retention,
        enable_event_pruner: relay_settings.enable_event_pruner,
        prune_interval: relay_settings.prune_interval,
        prune_kinds: relay_settings.prune_kinds.clone(),
        prune_retention_by_kind: relay_settings.prune_retention_by_kind.clone(),
        pubkey_rate_limit_per_minute: relay_settings.pubkey_rate_limit_per_minute,
        connection_rate_limit_per_minute: relay_settings.connection_rate_limit_per_minute,
        global_rate_limit_per_minute: relay_settings.global_rate_limit_per_minute,
        force_public_groups: relay_settings.force_public_groups,
        enable_indexed_search: relay_settings.enable_indexed_search,
        advertise_indexed_search: relay_settings.advertise_indexed_search,
        obelisk_index: relay_settings.obelisk_index.clone(),
        wot: relay_settings.wot.clone(),
    };

    if let Some(target_url) = args.relay_url {
        settings.relay_url = target_url;
    }

    if let Some(local_addr) = args.local_addr {
        settings.local_addr = local_addr;
    }

    // Validate URL
    let _relay_url = RelayUrl::parse(&settings.relay_url)
        .unwrap_or_else(|_| panic!("Invalid relay_url scheme: {}", settings.relay_url));

    let relay_keys = relay_settings.relay_keys()?;
    let legacy_path = std::path::Path::new(&args.config_dir).join("legacy-group-state.json");
    let legacy = match std::fs::read(legacy_path) {
        Ok(data) => Some(serde_json::from_slice(&data).context("Invalid legacy group state")?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("Cannot read legacy group state"),
    };
    let _cancellation_token = CancellationToken::new();

    // Reclaim free-list slack if the admin console staged a compaction. This has
    // to run here, with nothing holding the environment open: the copy is taken
    // from a snapshot, so any write landing after it would be lost when the copy
    // replaces the original. Blocking on purpose.
    compaction::run_pending(&settings.db_path, "config");

    // Create database (CryptoHelper is created internally)
    let database = RelayDatabase::new(settings.db_path.clone()).await?;
    let database = Arc::new(database);
    let groups = Arc::new(
        Groups::load_groups_with_pins(
            Arc::clone(&database),
            relay_keys.public_key(),
            settings.relay_url.clone(),
            settings.force_public_groups,
            legacy,
        )
        .await?,
    );

    server::run_server(settings, relay_keys, database, groups).await?;

    Ok(())
}
