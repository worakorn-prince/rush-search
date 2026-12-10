//! Binary entry point for `rush-search`.
//! Loads configuration, initialises tracing (stderr only), serves stdio.
//! Optionally serves a loopback-only admin HTTP page.

use clap::Parser;
use rush_search::admin::{parse_admin_bind, start_admin};
use rush_search::cache::Cache;
use rush_search::config::{AppConfig, resolve_log_level};
use rush_search::serve_stdio;
use std::io;
use std::sync::Arc;
use tracing_subscriber::{EnvFilter, fmt};

#[derive(Parser, Debug)]
#[command(name = "rush-search", version = env!("CARGO_PKG_VERSION"))]
struct Cli {
    #[arg(
        long,
        help = "tracing log level (error, warn, info, debug, trace); overrides config/env when provided"
    )]
    log_level: Option<String>,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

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

    // --- Admin HTTP page (loopback-only, disabled by default) ---
    if config.admin.enabled {
        match parse_admin_bind(&config.admin.bind) {
            Ok(bind) => match Cache::new(&config) {
                Ok(cache) => {
                    let cache = Arc::new(cache);
                    match start_admin(config.clone(), cache, bind).await {
                        Ok((addr, _handle)) => {
                            tracing::warn!(
                                "admin listening on http://{} (loopback-only, no auth)",
                                addr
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

    if let Err(e) = serve_stdio(config).await {
        tracing::error!("rush-search server error: {e}");
        std::process::exit(1);
    }

    tracing::info!("rush-search shut down");
}
