mod activity;
mod adapters;
mod analytics;
mod assets;
mod benchmarks;
mod cli;
mod config;
mod context_retrieval;
mod database;
mod date_range;
mod demo_mode;
mod discovery;
mod environments;
mod evolution;
mod fireworks_settings;
mod inference;
mod insights;
mod model_catalog;
mod opportunities;
mod optimizer;
mod prepared;
mod price_list;
mod pricing;
mod project_intel;
mod project_memory;
mod provenance;
mod quality;
mod rates;
mod raven;
mod redaction;
mod remediation;
mod removed_projects;
mod semantic;
mod semantic_dev;
mod server;
mod sources;
mod tasks;
mod trends;
mod window;
mod workload;

use anyhow::Result;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use tokio::net::TcpListener;

use crate::adapters::{run_full_scan, ScanSummary};
use crate::config::AppConfig;
use crate::database::Database;
use crate::server::{build_router, AppState, ScanRuntimeStatus};

fn print_usage() {
    println!(
        "palinex {} — local-first AI programming intelligence\n\n\
USAGE:\n\
  palinex [serve] [OPTIONS]      Start the local dashboard (127.0.0.1:8472) and open the browser\n\
  palinex scan [OPTIONS]         Run an incremental scan and exit\n\
  palinex status [--project-id <id>] [--json]\n\
                                  Show repository intelligence for the current directory or project\n\
  palinex resume [OPTIONS]       Print a task-aware coding-agent handoff for the current directory or project\n\
  palinex recall \"<query>\" [OPTIONS]\n\
                                  Unified offline recall across projects (memory, recipes, transcripts)\n\
  palinex init [--write]         Show project knowledge and how to connect agents; --write adds a block to AGENTS.md\n\
  palinex mcp [--no-scan]        Local stdio MCP server that gives agents project context and recall\n\
  palinex doctor [OPTIONS]       Check configuration, diagnostics, and actionable remediation findings\n\n\
RESUME OPTIONS:\n\
  --task \"<description>\"         Focus retrieval on an upcoming task\n\
  --session <id>                 Weight evidence from one recorded session\n\
  --budget compact|standard|detailed|<tokens>\n\
                                  Token budget for the handoff (default: standard)\n\
  --include-stale                Keep file references that no longer exist on disk\n\
  --copy                         Copy the handoff markdown to the OS clipboard (piped, no shell)\n\
  --json                         Print structured JSON instead of markdown\n\
  --project-id <id>              Use an explicit project (never the current directory)\n\n\
RECALL OPTIONS:\n\
  --project-id <id>              Scope recall to one project (default: project containing cwd)\n\
  --all                          Search across all indexed projects\n\
  --limit <n>                    Maximum results (default: 5)\n\
  --json                         Print structured JSON\n\n\
DOCTOR OPTIONS:\n\
  --dismiss <recommendation_id>  Dismiss one remediation recommendation\n\
  --reactivate <recommendation_id>\n\
                                  Reactivate a dismissed recommendation\n\
  --project-id <id>              Scope to one project; --all checks every project\n\
  --json                         Print structured JSON\n\n\
OTHER OPTIONS:\n\
  --demo                         Seed a synthetic demo workspace in an isolated temp DB (skips local scan)\n\
  --port <PORT>                  Bind a specific loopback port (falls back to an OS-assigned port if busy)\n\
  --no-open                      Start the server without opening the browser\n\
  --no-scan                      Skip the background startup scan and serve cached data immediately\n\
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

fn print_scan_summary(summary: &ScanSummary) {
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

fn spawn_background_scan(
    db: Database,
    config: AppConfig,
    scan_status: Arc<Mutex<ScanRuntimeStatus>>,
) {
    {
        let mut status = scan_status.lock().unwrap();
        status.scanning = true;
        status.last_started_at = Some(chrono::Utc::now().to_rfc3339());
        status.last_error = None;
    }

    tokio::spawn(async move {
        let db_for_scan = db.clone();
        let config_for_scan = config.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<ScanSummary> {
            // Use a dedicated read-write WAL connection for real database files so
            // HTTP reads stay responsive while the startup scan runs.
            if db_for_scan.path.as_os_str() != ":memory:" && db_for_scan.path.is_file() {
                let mut conn = db_for_scan.concurrent_rw_conn()?;
                let result = run_full_scan(&mut conn, &config_for_scan);
                if result.is_ok() {
                    let _ = crate::insights::invalidate_cache(&conn);
                }
                result
            } else {
                let mut conn = db_for_scan.conn.lock().unwrap();
                let result = run_full_scan(&mut conn, &config_for_scan);
                if result.is_ok() {
                    let _ = crate::insights::invalidate_cache(&conn);
                }
                result
            }
        })
        .await;

        match result {
            Ok(Ok(summary)) => {
                print_scan_summary(&summary);
                let mut status = scan_status.lock().unwrap();
                status.scanning = false;
                status.last_completed_at = Some(chrono::Utc::now().to_rfc3339());
                status.last_error = None;
                drop(status);
                server::warm_caches(db.clone());
            }
            Ok(Err(err)) => {
                eprintln!("Background scan failed: {err}");
                let mut status = scan_status.lock().unwrap();
                status.scanning = false;
                status.last_error = Some(err.to_string());
            }
            Err(join_err) => {
                eprintln!("Background scan task failed: {join_err}");
                let mut status = scan_status.lock().unwrap();
                status.scanning = false;
                status.last_error = Some(format!("background scan task failed: {join_err}"));
            }
        }
    });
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

    match cli::subcommand_of(&args) {
        Some("status") => return cli::run_status(&args),
        Some("resume") => return cli::run_resume(&args),
        Some("doctor") => return cli::run_doctor(&args),
        Some("init") => return cli::init::run_init(&args),
        Some("mcp") => return cli::mcp::run_mcp(&args),
        Some("recall") => return cli::run_recall_cli(&args),
        _ => {}
    }

    let scan_only =
        matches!(cli::subcommand_of(&args), Some("scan")) || args.iter().any(|a| a == "scan");
    let demo_flag = args.iter().any(|a| a == "--demo");
    let no_open = args.iter().any(|a| a == "--no-open");
    let no_scan = args.iter().any(|a| a == "--no-scan");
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

    if demo_flag {
        let mut conn = db.conn.lock().unwrap();
        demo_mode::seed_demo_database(&mut conn)?;
        println!("Demo mode active: synthetic workspace ready.");
    } else if scan_only {
        price_list::update_if_due(Default::default()).await;
        let mut conn = db.conn.lock().unwrap();
        let summary = run_full_scan(&mut conn, &config)?;
        print_scan_summary(&summary);
        return Ok(());
    }

    if scan_only {
        return Ok(());
    }

    sources::apply_filter(&db.conn.lock().unwrap(), false)?;
    let scan_status = Arc::new(Mutex::new(ScanRuntimeStatus::default()));
    let state = Arc::new(AppState {
        db: db.clone(),
        fireworks_client: Arc::new(RwLock::new(config.fireworks.client())),
        config: config.clone(),
        scan_status: scan_status.clone(),
        demo_mode: demo_flag,
    });

    if !demo_flag {
        price_list::spawn_updates(state.clone());
    }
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

    if !demo_flag && !no_scan {
        spawn_background_scan(db.clone(), config.clone(), scan_status.clone());
    }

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
