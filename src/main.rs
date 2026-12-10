//! Binary entry point for `rush-search`.
//! Loads configuration, initialises tracing (stderr only), serves stdio.
//! Optionally serves a loopback-only admin HTTP page.

use clap::{Parser, Subcommand};
use rush_search::AppServer;
use rush_search::admin::{parse_admin_bind, start_admin_with_aggregator};
use rush_search::aggregator::EngineStats;
use rush_search::cache::Cache;
use rush_search::config::{AppConfig, resolve_log_level};
use rush_search::server::serve_stdio_with_server;
use std::io;
use std::sync::Arc;
use tracing_subscriber::{EnvFilter, fmt};

#[derive(Parser, Debug)]
#[command(name = "rush-search", version = env!("CARGO_PKG_VERSION"))]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "tracing log level (error, warn, info, debug, trace); overrides config/env when provided"
    )]
    log_level: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run local health checks (config, cache, keystore, engines) and exit.
    /// Performs no network access.
    Doctor,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    // `doctor` is a one-shot health report: it loads the configuration itself,
    // prints the report to stdout and exits without serving stdio.
    if matches!(cli.command, Some(Command::Doctor)) {
        use std::io::Write as _;
        let report = rush_search::doctor::run_doctor();
        print!("{}", report.format());
        let _ = io::stdout().flush();
        let code = report.exit_code();
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    // Load configuration before initialising tracing so we can use its log level.
    let config = match AppConfig::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rush-search: failed to load configuration: {e}");
            std::process::exit(1);
        }
    };

    // config.log_level is the source of truth (env / .env / defaults merged);
    // an explicit CLI --log-level overrides it.
    let log_level = resolve_log_level(&config.log_level, cli.log_level.as_deref());
    let filter = EnvFilter::try_new(&log_level)
        .or_else(|_| EnvFilter::try_new(&config.log_level))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    fmt()
        .with_writer(io::stderr)
        .with_env_filter(filter)
        .with_target(false)
        .with_thread_ids(false)
        .init();

    tracing::info!("rush-search starting (version {})", rush_search::VERSION);

    // Shared with the MCP server below so /api/status reports live counters.
    let engine_stats = Arc::new(EngineStats::new());

    // Build the MCP server first so the admin page can share its live
    // aggregator (circuit-breaker states) instead of a fresh one.
    let server = match AppServer::new_with_engine_stats(config.clone(), Arc::clone(&engine_stats)) {
        Ok(server) => server,
        Err(e) => {
            tracing::error!("rush-search server error: {e}");
            std::process::exit(1);
        }
    };
    let aggregator = server.aggregator();

    // --- Admin HTTP page (loopback-only, disabled by default) ---
    if config.admin.enabled {
        match parse_admin_bind(&config.admin.bind) {
            Ok(bind) => match Cache::new(&config) {
                Ok(cache) => {
                    let cache = Arc::new(cache);
                    match start_admin_with_aggregator(
                        config.clone(),
                        cache,
                        bind,
                        Arc::clone(&engine_stats),
                        Arc::clone(&aggregator),
                    )
                    .await
                    {
                        Ok((addr, _handle)) => {
                            let auth_note = if config
                                .admin
                                .token
                                .as_deref()
                                .is_some_and(|token| !token.trim().is_empty())
                            {
                                "token required except /healthz"
                            } else {
                                "no auth"
                            };
                            tracing::warn!(
                                "admin listening on http://{} (loopback-only, {})",
                                addr,
                                auth_note
                            );
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "admin server failed to start, skipping");
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "admin cache failed to open, skipping admin");
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "invalid admin bind, skipping admin");
            }
        }
    }

    if let Err(e) = serve_stdio_with_server(server).await {
        tracing::error!("rush-search server error: {e}");
        std::process::exit(1);
    }

    tracing::info!("rush-search shut down");
}
