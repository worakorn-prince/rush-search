//! Binary entry point for `rush-search`.
//! Loads configuration, initialises tracing (stderr only), serves stdio.

use clap::Parser;
use rush_search::config::{AppConfig, resolve_log_level};
use rush_search::serve_stdio;
use std::io;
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

    if let Err(e) = serve_stdio(config).await {
        tracing::error!("rush-search server error: {e}");
        std::process::exit(1);
    }

    tracing::info!("rush-search shut down");
}
