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
mod project_intel;
mod provenance;
mod quality;
mod raven;
mod redaction;
mod semantic;
mod semantic_dev;
mod server;
mod tasks;
mod workload;

use anyhow::{anyhow, bail, Result};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

use crate::adapters::{run_full_scan, ScanSummary};
use crate::config::AppConfig;
use crate::database::Database;
use crate::inference::FireworksClient;
use crate::server::{build_router, AppState, ScanRuntimeStatus};

fn print_usage() {
    println!(
        "palinex {} — local-first AI programming intelligence\n\n\
USAGE:\n\
  palinex [serve] [OPTIONS]      Start the local dashboard (127.0.0.1:8472) and open the browser\n\
  palinex scan [OPTIONS]         Run an incremental scan and exit\n\
  palinex status [--project-id <id>]  Show repository intelligence for the current directory or project\n\
  palinex resume [--budget compact|standard|detailed] [--project-id <id>]\n\
                                 Print a coding-agent handoff for the current directory or project\n\
  palinex doctor [--project-id <id>] [--all]\n\
                                 Check configuration and diagnostics for a project or globally\n\n\
OPTIONS:\n\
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

fn flag_value(args: &[String], name: &str) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == name {
            return iter.next().cloned();
        }
        if let Some(rest) = arg.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Some(rest.to_string());
        }
    }
    None
}

fn subcommand_of(args: &[String]) -> Option<&str> {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(arg.as_str(), "--port" | "--project-id" | "--budget") {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn parse_project_id(args: &[String]) -> Result<Option<i64>> {
    match flag_value(args, "--project-id") {
        Some(raw) => raw
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| anyhow!("Invalid --project-id value: {raw}")),
        None => Ok(None),
    }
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

fn print_recent_projects(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT id, name, root_path FROM projects ORDER BY updated_at DESC, id DESC LIMIT 10",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let projects = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if projects.is_empty() {
        println!("No projects have been indexed yet. Run `palinex scan` first.");
    } else {
        println!("Recent indexed projects:");
        for (id, name, root_path) in projects {
            println!("  #{id}  {name}  {root_path}");
        }
    }
    Ok(())
}

fn run_status(args: &[String]) -> Result<()> {
    let explicit = parse_project_id(args)?;
    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    let cwd = std::env::current_dir()?;
    let project_id = match explicit {
        Some(id) => Some(id),
        None => project_intel::resolve_project_for_cwd(&conn, &cwd)?,
    };
    let Some(project_id) = project_id else {
        println!(
            "No indexed project matches current directory: {}",
            cwd.display()
        );
        print_recent_projects(&conn)?;
        return Ok(());
    };
    match project_intel::get_project_intelligence(&conn, project_id)? {
        Some(intel) => {
            println!("{}", intel.format_cli_summary().trim_end());
        }
        None => {
            if explicit.is_some() {
                bail!(
                    "Project #{project_id} was not found in {}.",
                    db.path.display()
                );
            }
            println!(
                "No indexed project matches current directory: {}",
                cwd.display()
            );
            print_recent_projects(&conn)?;
        }
    }
    Ok(())
}

fn run_resume(args: &[String]) -> Result<()> {
    let explicit = parse_project_id(args)?;
    let budget_raw = flag_value(args, "--budget").unwrap_or_else(|| "standard".to_string());
    let budget = project_intel::HandoffBudget::from_str_lossy(&budget_raw);
    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    let cwd = std::env::current_dir()?;
    let project_id = match explicit {
        Some(id) => id,
        None => project_intel::resolve_project_for_cwd(&conn, &cwd)?.ok_or_else(|| {
            anyhow!(
                "No indexed project matches {}. Run `palinex scan` or pass --project-id.",
                cwd.display()
            )
        })?,
    };
    let handoff = project_intel::generate_project_handoff(&conn, project_id, budget, Some(&cwd))?;
    if handoff.markdown.ends_with('\n') {
        print!("{}", handoff.markdown);
    } else {
        println!("{}", handoff.markdown);
    }
    Ok(())
}

fn run_doctor(args: &[String]) -> Result<()> {
    let explicit = parse_project_id(args)?;
    let all = args.iter().any(|a| a == "--all");
    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    let project_id = if all {
        None
    } else if let Some(id) = explicit {
        Some(id)
    } else {
        let cwd = std::env::current_dir()?;
        project_intel::resolve_project_for_cwd(&conn, &cwd).unwrap_or(None)
    };
    let report = project_intel::compute_config_diagnostics(&conn, project_id)?;
    println!("{}", report.format_cli_report().trim_end());
    Ok(())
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

    match subcommand_of(&args) {
        Some("status") => return run_status(&args),
        Some("resume") => return run_resume(&args),
        Some("doctor") => return run_doctor(&args),
        _ => {}
    }

    let scan_only =
        matches!(subcommand_of(&args), Some("scan")) || args.iter().any(|a| a == "scan");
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
        let mut conn = db.conn.lock().unwrap();
        let summary = run_full_scan(&mut conn, &config)?;
        print_scan_summary(&summary);
        return Ok(());
    }

    if scan_only {
        return Ok(());
    }

    let scan_status = Arc::new(Mutex::new(ScanRuntimeStatus::default()));
    let state = Arc::new(AppState {
        db: db.clone(),
        fireworks: FireworksClient::from_env(),
        config: config.clone(),
        scan_status: scan_status.clone(),
        demo_mode: demo_flag,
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
