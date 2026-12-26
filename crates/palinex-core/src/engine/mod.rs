//! The part of Palinex that keeps running: it reads logs as they grow, does
//! all writing to the session data, and answers the app. Other `palinex`
//! commands reach it through a local port that accepts only a few requests.

pub mod app;
pub mod changes;
pub mod lock;
pub mod queue;
mod watch;

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::Result;
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::watch as signal;
use tokio::task::JoinHandle;

use crate::config::AppConfig;
use crate::database::Database;
use crate::server::{api_scan, build_router, AppState, ScanRuntimeStatus};
use lock::EngineLock;
use queue::{WriteLock, Writer};

pub struct Options {
    pub db: Database,
    pub config: AppConfig,
    /// Check every log at the start.
    pub check_first: bool,
    /// `None` in tests.
    pub app: Option<Arc<dyn app::DesktopApp>>,
}

pub enum Started {
    Running(Engine),
    /// Another Palinex has this database open and listens at this port.
    AlreadyOpen(u16),
}

pub struct Engine {
    /// Every route, for calls inside this process.
    pub router: Router,
    pub writer: Writer,
    stop: StopHandle,
    server: JoinHandle<std::io::Result<()>>,
    price_updates: JoinHandle<()>,
    _watching: watch::Watching,
}

#[derive(Clone)]
pub struct StopHandle(signal::Sender<bool>);

impl StopHandle {
    pub fn stop(&self) {
        self.0.send_replace(true);
    }
}

impl Engine {
    pub async fn start(options: Options) -> Result<Started> {
        let Options {
            db,
            config,
            check_first,
            app,
        } = options;
        let mut held = EngineLock::take(&db.path);
        if held.is_none() {
            if let Some(port) = open_palinex(&db).await {
                return Ok(Started::AlreadyOpen(port));
            }
            // A scan holds the lock. The writer waits until it is done.
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        if let Some(lock) = &mut held {
            lock.set_port(port);
        }

        crate::sources::apply_filter(&db.conn.lock().unwrap(), false)?;
        let scan_status = Arc::new(Mutex::new(ScanRuntimeStatus::default()));
        let lock = WriteLock { held, port };
        let writer = Writer::start(db.clone(), config.clone(), scan_status.clone(), Some(lock));
        // Queued before the first page opens, so that page shows the scan.
        if check_first {
            writer.check();
        }
        let state = Arc::new(AppState {
            db: db.clone(),
            fireworks_client: Arc::new(RwLock::new(config.fireworks.client())),
            config: config.clone(),
            scan_status,
            writer: writer.clone(),
        });
        let price_updates = crate::price_list::spawn_updates(state.clone());
        let watching = watch::start(writer.clone(), db, config);

        let (stop, mut stopped) = signal::channel(false);
        // The session data stays inside this process.
        let outside = Router::new()
            .route("/api/scan", post(api_scan))
            .with_state(state.clone())
            .merge(app::routes_for_commands(app.clone()));
        let outside = guard(outside, port);
        let router = build_router(state).merge(app::routes(app));
        let server = tokio::spawn(async move {
            let serve = axum::serve(listener, outside).with_graceful_shutdown({
                let mut stopped = stopped.clone();
                async move {
                    let _ = stopped.wait_for(|stop| *stop).await;
                }
            });
            // A command can wait for a long scan, so do not wait for it.
            tokio::select! {
                result = serve => result,
                _ = async {
                    let _ = stopped.wait_for(|stop| *stop).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                } => Ok(()),
            }
        });
        Ok(Started::Running(Self {
            router,
            writer,
            stop: StopHandle(stop),
            server,
            price_updates,
            _watching: watching,
        }))
    }

    pub fn stop_handle(&self) -> StopHandle {
        self.stop.clone()
    }

    /// Wait until the engine stopped.
    pub async fn wait(self) -> Result<()> {
        let result = self.server.await?;
        self.price_updates.abort();
        Ok(result?)
    }
}

/// The port of the engine that holds the lock. One that just started has no
/// port yet.
async fn open_palinex(db: &Database) -> Option<u16> {
    let holder = lock::holder(&db.path)?;
    if holder.port > 0 {
        return Some(holder.port);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let port = lock::holder(&db.path)?.port;
    (port > 0).then_some(port)
}

/// Index what is new and return. `background` is for the MCP server, which
/// needs one scan, not one for each agent that starts.
pub async fn scan(db: &Database, config: &AppConfig, background: bool) -> Result<()> {
    let mut told = false;
    let _lock = loop {
        if let Some(lock) = EngineLock::take(&db.path) {
            break lock;
        }
        if background {
            return Ok(());
        }
        if let Some(port) = open_palinex(db).await {
            println!("Palinex is open and does the scan.");
            let client = reqwest::Client::builder().no_proxy().build()?;
            // One scan for each distro to start, or one scan of what runs.
            let stopped = crate::wsl::distros().into_iter().filter(|d| !d.running);
            let mut scans: Vec<_> = stopped
                .filter(|d| config.wsl.start.contains(&d.name))
                .map(|d| vec![("wsl", d.name)])
                .collect();
            if scans.is_empty() {
                scans.push(Vec::new());
            }
            for wsl in scans {
                let scan = client
                    .post(format!("http://127.0.0.1:{port}/api/scan"))
                    .query(&wsl);
                let answer = scan.send().await?;
                if answer.status() == StatusCode::CONFLICT {
                    println!("A scan is already in progress.");
                    return Ok(());
                }
                queue::print_scan_summary(&answer.error_for_status()?.json().await?);
            }
            tell_about_stopped_wsl(config);
            return Ok(());
        }
        if !told {
            println!("Another scan is running. This one starts after it.");
            told = true;
        }
    };
    if background && scanned_in_last_minute(db)? {
        return Ok(());
    }
    crate::price_list::update_if_due(Default::default()).await;
    let summary = crate::adapters::run_full_scan(&mut db.conn.lock().unwrap(), config)?;
    queue::print_scan_summary(&summary);
    tell_about_stopped_wsl(config);
    Ok(())
}

fn tell_about_stopped_wsl(config: &AppConfig) {
    if !config.wsl.enabled {
        return;
    }
    // The list from before the scan is out of date.
    crate::wsl::scan_ended();
    for distro in crate::wsl::distros().iter().filter(|d| !d.running) {
        println!(
            "{} (WSL) is not running, so this scan did not read it. `palinex scan --wsl` starts it.",
            distro.name
        );
    }
}

fn scanned_in_last_minute(db: &Database) -> Result<bool> {
    let last: Option<String> =
        db.conn
            .lock()
            .unwrap()
            .query_row("SELECT MAX(last_scanned_at) FROM sources", [], |r| r.get(0))?;
    let last = last.and_then(|time| chrono::DateTime::parse_from_rfc3339(&time).ok());
    let age = last.map(|time| (chrono::Utc::now() - time.to_utc()).num_seconds());
    Ok(age.is_some_and(|age| (0..60).contains(&age)))
}

/// Only programs on this computer can use the port. The `Host` check stops a
/// website that points its own name at this computer. The `Origin` check stops
/// requests from every website.
fn guard(app: Router, port: u16) -> Router {
    app.layer(middleware::from_fn(
        move |request: Request, next: Next| async move {
            match is_allowed(request.method(), request.headers(), port) {
                true => next.run(request).await,
                false => {
                    (StatusCode::FORBIDDEN, "Only Palinex can use this port.\n").into_response()
                }
            }
        },
    ))
}

fn is_allowed(method: &Method, headers: &HeaderMap, port: u16) -> bool {
    let is_ours = |host: &str| {
        host.rsplit_once(':').is_some_and(|(name, p)| {
            ["127.0.0.1", "localhost"].contains(&name) && p.parse() == Ok(port)
        })
    };
    let text = |name| headers.get(name).map(|v| v.to_str().unwrap_or_default());
    if !text(header::HOST).is_some_and(is_ours) {
        return false;
    }
    if [Method::GET, Method::HEAD].contains(method) {
        return true;
    }
    // Programs other than browsers send no origin.
    headers.get(header::ORIGIN).is_none()
}

#[derive(Deserialize)]
struct ChangesQuery {
    /// The number of the last answer. Without it, the answer comes at once.
    after: Option<i64>,
}

/// Answers when a session changed, or after 25 seconds.
async fn api_changes(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ChangesQuery>,
) -> Response {
    let changes = &state.writer.changes;
    let limit = Duration::from_secs(25);
    let since = match query.after {
        Some(known) => changes.wait(known, limit).await,
        None => {
            let number = changes.since(0).number;
            changes.since(number)
        }
    };
    Json(since).into_response()
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/changes", axum::routing::get(api_changes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websites_cannot_use_the_port() {
        let allowed = |method: Method, host: &str, origin: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            if let Some(origin) = origin {
                headers.insert(header::ORIGIN, origin.parse().unwrap());
            }
            is_allowed(&method, &headers, 8472)
        };
        let (get, post) = (Method::GET, Method::POST);
        assert!(allowed(get.clone(), "127.0.0.1:8472", None));
        assert!(allowed(get.clone(), "localhost:8472", None));
        assert!(!allowed(get.clone(), "127.0.0.1:8473", None));
        assert!(!allowed(get.clone(), "127.0.0.1", None));
        assert!(!allowed(get, "attacker.example:8472", None));
        assert!(allowed(post.clone(), "127.0.0.1:8472", None));
        for origin in ["https://attacker.example", "http://localhost:3000", "null"] {
            assert!(!allowed(post.clone(), "localhost:8472", Some(origin)));
        }
        assert!(!is_allowed(&post, &HeaderMap::new(), 8472));
    }
}
