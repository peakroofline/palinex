mod activity;
mod adapters;
mod analytics;
mod assets;
mod benchmarks;
mod config;
mod database;
mod date_range;
mod demo_mode;
mod discovery;
mod environments;
mod evolution;
mod inference;
mod insights;
mod opportunities;
mod optimizer;
mod pricing;
mod provenance;
mod quality;
mod redaction;
mod semantic;
mod semantic_dev;
mod server;
mod tasks;
mod workload;

use anyhow::Result;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;

use crate::adapters::run_full_scan;
use crate::config::AppConfig;
use crate::database::Database;
use crate::inference::FireworksClient;
use crate::server::{build_router, AppState};

fn print_usage() {
    println!(
        "palinex {} — local-first AI programming intelligence\n\n\
USAGE:\n\
  palinex [OPTIONS]              Scan local data, start the local dashboard (127.0.0.1:8472), and open the browser\n\
  palinex scan [OPTIONS]         Run an incremental scan and exit\n\n\
OPTIONS:\n\
  --demo                         Seed a synthetic demo workspace in an isolated temp DB (skips local scan)\n\
  --port <PORT>                  Bind a specific loopback port (falls back to an OS-assigned port if busy)\n\
  --no-open                      Start the server without opening the browser\n\
  -h, --help                     Print this help and exit\n\
  -V, --version                  Print version and exit\n\n\
ENVIRONMENT:\n\
  PALINEX_DB_PATH                Override the local SQLite database path\n\
  PALINEX_CONFIG_PATH            Override the config.toml path\n\
  FIREWORKS_API_KEY              Opt-in API key for Fireworks AI features\n\
  FIREWORKS_BASE_URL             Override the Fireworks AI API base URL",
        env!("CARGO_PKG_VERSION")
    );
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("palinex {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let scan_only = args.iter().any(|a| a == "scan");
    let demo_flag = args.iter().any(|a| a == "--demo");
    let no_open = args.iter().any(|a| a == "--no-open");
    let port: u16 = args
        .windows(2)
        .find(|w| w[0] == "--port")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(8472);

    println!("Palinex v{}", env!("CARGO_PKG_VERSION"));

    let config = AppConfig::load().unwrap_or_else(|e| {
        eprintln!("Config warning: {e}. Using defaults.");
        AppConfig::default()
    });

    let db = if demo_flag {
        let demo_path = std::env::var("PALINEX_DB_PATH")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("palinex-demo.db"));
        Database::open(&demo_path)?
    } else {
        Database::open_default()?
    };
    println!("Database: {}", db.path.display());

    {
        let mut conn = db.conn.lock().unwrap();
        if demo_flag {
            demo_mode::seed_demo_database(&mut conn)?;
            println!("Demo mode active: synthetic workspace ready.");
        } else {
            let summary = run_full_scan(&mut conn, &config)?;
            println!(
                "Scan complete: {} source(s) detected, {} file(s) indexed, {} skipped, {} session(s), {} event(s).",
                summary.sources_detected,
                summary.files_scanned,
                summary.files_skipped,
                summary.sessions_indexed,
                summary.events_indexed
            );
            if !summary.errors.is_empty() {
                println!(
                    "Warnings: {} file(s) skipped due to parse issues.",
                    summary.errors.len()
                );
            }
        }
    }

    if scan_only {
        return Ok(());
    }

    let state = Arc::new(AppState {
        db,
        fireworks: FireworksClient::from_env(),
        config,
    });

    let app = build_router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?,
    };
    let bound = listener.local_addr()?;
    let url = format!("http://{bound}");
    println!("Dashboard running at {url}");
    println!("Press Ctrl+C to stop.");

    if !no_open {
        let _ = webbrowser::open(&url);
    }

    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            println!("\nShutting down Palinex...");
        })
        .await?;

    Ok(())
}
