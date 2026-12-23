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
#[cfg(all(windows, feature = "desktop"))]
mod desktop;
mod discovery;
mod engine;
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
mod process;
mod project_intel;
mod project_memory;
mod provenance;
mod quality;
mod rates;
mod raven;
mod redaction;
mod remediation;
mod removed_projects;
mod reports;
mod semantic;
mod semantic_dev;
mod server;
mod sources;
mod tasks;
mod trends;
mod window;
mod workload;

use anyhow::Result;

use crate::config::AppConfig;
use crate::database::Database;
use crate::engine::{Engine, Started};

#[cfg(all(windows, feature = "desktop"))]
const START_USAGE: &str = "palinex [--hidden]             Open the app; --hidden starts it in the tray without a window\n\
palinex serve [OPTIONS]        Start only the local dashboard and open the browser\n";
#[cfg(not(all(windows, feature = "desktop")))]
const START_USAGE: &str = "palinex [serve] [OPTIONS]      Start the local dashboard (127.0.0.1:8472, or the next free port) and open the browser\n";

fn print_usage() {
    println!(
        "palinex {} — local-first AI programming intelligence\n\n\
USAGE:\n\
{START_USAGE}\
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
  --no-scan                      Skip the check of all logs at the start; new messages still appear\n\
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

fn port_of(args: &[String]) -> Option<u16> {
    let mut pairs = args.windows(2);
    pairs.find(|w| w[0] == "--port")?[1].parse().ok()
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("palinex {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    #[cfg(all(windows, feature = "desktop"))]
    if desktop::is_wanted(&args) {
        return desktop::run(&args);
    }
    run(args)
}

#[tokio::main]
async fn run(args: Vec<String>) -> Result<()> {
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
    let port = port_of(&args);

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
        let background = args.iter().any(|a| a == "--background");
        return engine::scan(&db, &config, background).await;
    }

    if scan_only {
        return Ok(());
    }

    let options = engine::Options {
        db,
        config,
        port,
        demo: demo_flag,
        check_first: !no_scan,
        app: None,
    };
    let (url, running) = match Engine::start(options).await? {
        Started::Running(engine) => (engine.url.clone(), Some(engine)),
        Started::AlreadyOpen(url) => (url, None),
    };
    match running {
        Some(_) => println!("Dashboard running at {url}\nPress Ctrl+C to stop."),
        None => println!("Palinex is already open at {url}"),
    }
    if !no_open {
        let _ = webbrowser::open(&url);
    }
    if let Some(engine) = running {
        let stop = engine.stop_handle();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            println!("\nShutting down Palinex...");
            stop.stop();
        });
        engine.wait().await?;
    }
    Ok(())
}
