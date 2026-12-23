//! One worker does every write to the session data: complete checks, changes
//! of single logs, and changes that the user asks for. So they never wait for
//! a database lock, and never see each other's half-finished work.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use rusqlite::{Connection, OptionalExtension};
use tokio::sync::oneshot;

use super::changes::Changes;
use super::lock::EngineLock;
use crate::adapters::growing::GrowingLogs;
use crate::adapters::{
    claude, codex, data_changed, index_source, run_full_scan, t3_code, ScanSummary,
};
use crate::config::AppConfig;
use crate::database::Database;
use crate::discovery::{local_sources, DiscoveredSource};
use crate::server::{is_first_scan, ScanRuntimeStatus};

/// Pages also use memory, so the worker frees it when it has nothing to do.
const TIDY_EVERY: Duration = Duration::from_secs(60);

/// Something an agent wrote.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Change {
    pub source: String,
    /// Set when the source has a reader for one log. Other readers look for
    /// what changed themselves.
    pub log: Option<PathBuf>,
}

type Reply = oneshot::Sender<Result<ScanSummary>>;

enum Job {
    /// Also starts these WSL distros and reads them.
    Check(Vec<String>, Option<Reply>),
    Read(Vec<Change>),
    Run(Box<dyn FnOnce(&Database) + Send>),
    /// Give memory back after a large report.
    Tidy,
}

/// The lock that lets this process write. Another process can still hold it
/// when the engine starts, for example `palinex scan`.
pub struct WriteLock {
    pub held: Option<EngineLock>,
    pub port: u16,
}

#[derive(Clone)]
pub struct Writer {
    db: Database,
    jobs: mpsc::Sender<Job>,
    status: Arc<Mutex<ScanRuntimeStatus>>,
    pub changes: Arc<Changes>,
    checks: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
}

impl Writer {
    pub fn start(
        db: Database,
        config: AppConfig,
        status: Arc<Mutex<ScanRuntimeStatus>>,
        lock: Option<WriteLock>,
    ) -> Self {
        let (jobs, queue) = mpsc::channel();
        let writer = Self {
            db: db.clone(),
            jobs,
            status: status.clone(),
            changes: Arc::default(),
            checks: Arc::default(),
            paused: Arc::default(),
        };
        let worker = Worker {
            db,
            config,
            status,
            changes: writer.changes.clone(),
            checks: writer.checks.clone(),
            logs: GrowingLogs::default(),
        };
        std::thread::Builder::new()
            .name("palinex-writer".to_string())
            .spawn(move || worker.run(queue, lock))
            .expect("start the writer thread");
        writer
    }

    /// Queue a check of every source. `false` when one is queued already.
    fn queue_check(&self, start_wsl: Vec<String>, reply: Option<Reply>) -> bool {
        if self.status.lock().unwrap().scanning {
            return false;
        }
        let first_scan = is_first_scan(&self.db);
        let mut status = self.status.lock().unwrap();
        if status.scanning {
            return false;
        }
        status.start(first_scan);
        self.jobs.send(Job::Check(start_wsl, reply)).is_ok()
    }

    pub fn check(&self) {
        self.queue_check(Vec::new(), None);
    }

    /// Check every source and wait. `None` when a check is running already.
    pub async fn check_now(&self, start_wsl: Vec<String>) -> Option<Result<ScanSummary>> {
        let (reply, result) = oneshot::channel();
        if !self.queue_check(start_wsl, Some(reply)) {
            return None;
        }
        let stopped = |_| Err(anyhow!("The scan stopped before it was finished."));
        Some(result.await.unwrap_or_else(stopped))
    }

    /// The number of finished checks.
    pub fn checks(&self) -> u64 {
        self.checks.load(Ordering::Relaxed)
    }

    /// Read no logs until the user continues. A check that the user asks for
    /// still runs.
    #[cfg_attr(not(all(windows, feature = "desktop")), allow(dead_code))]
    pub fn pause(&self, on: bool) {
        self.paused.store(on, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn read(&self, changes: Vec<Change>) {
        let _ = self.jobs.send(Job::Read(changes));
    }

    pub fn tidy(&self) {
        let _ = self.jobs.send(Job::Tidy);
    }

    /// Do other work that writes, and wait for its result.
    pub async fn run<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Database) -> Result<T> + Send + 'static,
    {
        let (reply, result) = oneshot::channel();
        let job = Box::new(move |db: &Database| {
            let _ = reply.send(work(db));
        });
        let _ = self.jobs.send(Job::Run(job));
        result
            .await
            .unwrap_or_else(|_| Err(anyhow!("The change could not be made.")))
    }
}

struct Worker {
    db: Database,
    config: AppConfig,
    status: Arc<Mutex<ScanRuntimeStatus>>,
    changes: Arc<Changes>,
    checks: Arc<AtomicU64>,
    logs: GrowingLogs,
}

impl Worker {
    fn run(mut self, queue: mpsc::Receiver<Job>, mut lock: Option<WriteLock>) {
        loop {
            let job = match queue.recv_timeout(TIDY_EVERY) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Timeout) => Job::Tidy,
                // Every sender is gone when the engine stopped.
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            if let Some(lock) = &mut lock {
                while lock.held.is_none() {
                    lock.held = EngineLock::take(&self.db.path);
                    match &mut lock.held {
                        Some(held) => held.set_port(lock.port),
                        None => std::thread::sleep(Duration::from_millis(500)),
                    }
                }
            }
            // One job that fails must not stop the ones after it.
            let work = std::panic::AssertUnwindSafe(|| match job {
                Job::Check(start_wsl, reply) => self.check(start_wsl, reply),
                Job::Read(changes) => self.read(changes),
                Job::Run(work) => work(&self.db),
                Job::Tidy => {}
            });
            if std::panic::catch_unwind(work).is_err() {
                self.logs = GrowingLogs::default();
                let mut status = self.status.lock().unwrap();
                if status.scanning {
                    status.scanning = false;
                    status.last_error = Some("The scan stopped after an error.".to_string());
                }
            }
            give_memory_back(&self.db);
        }
    }

    /// Use a connection of its own, so the dashboard can read meanwhile. It is
    /// closed after the job, which gives its memory back.
    fn with_connection<T>(&self, work: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        if self.db.path.is_file() {
            work(&mut self.db.concurrent_rw_conn()?)
        } else {
            work(&mut self.db.conn.lock().unwrap())
        }
    }

    fn check(&mut self, start_wsl: Vec<String>, reply: Option<Reply>) {
        let mut config = self.config.clone();
        config.wsl.start = start_wsl;
        let result = self.with_connection(|conn| run_full_scan(conn, &config));
        {
            let mut status = self.status.lock().unwrap();
            status.scanning = false;
            match &result {
                Ok(_) => status.last_completed_at = Some(chrono::Utc::now().to_rfc3339()),
                Err(e) => status.last_error = Some(e.to_string()),
            }
        }
        self.checks.fetch_add(1, Ordering::Relaxed);
        match &result {
            Ok(summary) => {
                print_scan_summary(summary);
                self.changes.add(summary.changed.clone());
            }
            Err(e) => eprintln!("The scan failed: {e}"),
        }
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    }

    fn read(&mut self, changes: Vec<Change>) {
        let sources = local_sources(&self.config);
        let mut logs = std::mem::take(&mut self.logs);
        let result = self.with_connection(|conn| read_changes(conn, &sources, &changes, &mut logs));
        logs.trim();
        self.logs = logs;
        match result {
            Ok(changed) => self.changes.add(changed),
            // The next change or check reads the log again.
            Err(e) => eprintln!("A change was not read: {e}"),
        }
    }
}

/// Read only the logs that changed. Returns the sessions with new messages.
pub fn read_changes(
    conn: &mut Connection,
    sources: &[DiscoveredSource],
    changes: &[Change],
    logs: &mut GrowingLogs,
) -> Result<Vec<String>> {
    let newest_project = |conn: &Connection| {
        conn.query_row("SELECT MAX(id) FROM projects", [], |r| {
            r.get::<_, Option<i64>>(0)
        })
    };
    let known_project = newest_project(conn)?;
    let mut summary = ScanSummary::default();
    let mut read = HashSet::new();
    for change in changes {
        let source = sources
            .iter()
            .find(|s| s.name == change.source && s.detected);
        let enabled = conn
            .query_row(
                "SELECT enabled FROM sources WHERE name = ?1",
                [&change.source],
                |r| r.get::<_, bool>(0),
            )
            .optional()?;
        let (Some(source), true) = (source, enabled.unwrap_or(true)) else {
            continue;
        };
        match (change.source.as_str(), &change.log) {
            ("claude_code", Some(log)) => {
                let mut point = logs.claude.remove(log);
                claude::index_claude_log(conn, log, &mut point, &mut summary)?;
                logs.claude.extend(point.map(|p| (log.clone(), p)));
            }
            ("codex_cli", Some(log)) => {
                let mut point = logs.codex.remove(log);
                codex::index_codex_log(conn, &source.root_path, log, &mut point, &mut summary)?;
                logs.codex.extend(point.map(|p| (log.clone(), p)));
            }
            _ => index_source(conn, &source.name, &source.root_path, &mut summary)?,
        }
        read.insert(&source.name);
    }
    let now = chrono::Utc::now().to_rfc3339();
    for source in read {
        conn.execute(
            "UPDATE sources SET last_scanned_at = ?2 WHERE name = ?1",
            [source, &now],
        )?;
    }
    if newest_project(conn)? != known_project {
        crate::discovery::recompute_project_identities(conn)?;
    }
    if summary.sessions_indexed > 0 {
        // The next full check records a problem with T3 Code.
        if let Some(home) = crate::discovery::home_dir() {
            let _ = t3_code::sync_live(conn, &home, &mut logs.t3_code);
        }
    }
    if !summary.changed.is_empty() {
        data_changed(conn)?;
    }
    Ok(summary.changed)
}

/// Free memory that finished work no longer needs. Without this, SQLite keeps
/// its pages and Windows keeps the freed blocks, together more than 100 MB.
fn give_memory_back(db: &Database) {
    if let Ok(conn) = db.conn.try_lock() {
        let _ = conn.execute_batch("PRAGMA shrink_memory;");
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        extern "system" {
            fn GetProcessHeap() -> *mut c_void;
            fn HeapCompact(heap: *mut c_void, flags: u32) -> usize;
            fn HeapSetInformation(
                heap: *mut c_void,
                class: i32,
                information: *const c_void,
                size: usize,
            ) -> i32;
        }
        const OPTIMIZE_RESOURCES: i32 = 3;
        // The version of this structure, and no flags.
        let information = [1u32, 0];
        // SAFETY: without a heap, the first call empties the caches of every
        // heap. The process heap always exists. Both calls lock what they use.
        unsafe {
            HeapSetInformation(
                std::ptr::null_mut(),
                OPTIMIZE_RESOURCES,
                information.as_ptr().cast(),
                std::mem::size_of_val(&information),
            );
            HeapCompact(GetProcessHeap(), 0);
        }
    }
}

pub fn print_scan_summary(summary: &ScanSummary) {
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
