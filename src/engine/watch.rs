//! Notices what agents write to their logs.
//!
//! Windows reports a write only when the program closes the file. Claude Code
//! closes its log after each line, but Codex and every agent with a SQLite
//! database keep it open. So Palinex also looks at the size and time of the
//! newest logs every 2 seconds, or every 10 when nobody used them for a day.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use notify::{RecursiveMode, Watcher};

use super::queue::{Change, Writer};
use crate::config::AppConfig;
use crate::database::Database;
use crate::discovery::{discover_sources, DiscoveredSource};

const QUIET: Duration = Duration::from_secs(2);
/// With the time to notice a write and to read it, this stays below 15.
const LONGEST_WAIT: Duration = Duration::from_secs(12);
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// A log without a change for `OLD_AFTER` gets one look in this many.
const LOOKS_FOR_OLD: u32 = 5;
const OLD_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
const GROWING_FOR: Duration = Duration::from_secs(10 * 60);
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);
/// Logs of one source to look at, newest first. Logs that grow come on top.
const LOGS_PER_SOURCE: usize = 6;

/// Changes that wait until their log is quiet.
#[derive(Default)]
struct Waiting(HashMap<Change, (Instant, Instant)>);

impl Waiting {
    fn add(&mut self, change: Change, now: Instant) {
        self.0.entry(change).or_insert((now, now)).1 = now;
    }

    fn due_at((first, last): (Instant, Instant)) -> Instant {
        (last + QUIET).min(first + LONGEST_WAIT)
    }

    fn next(&self) -> Option<Instant> {
        self.0.values().map(|times| Self::due_at(*times)).min()
    }

    fn take(&mut self, now: Instant) -> Vec<Change> {
        let due = self.0.extract_if(|_, times| Self::due_at(*times) <= now);
        due.map(|(change, _)| change).collect()
    }
}

fn is_antigravity_app(folder: &Path) -> bool {
    let name = folder.file_name().unwrap_or_default();
    name.to_string_lossy().starts_with("antigravity")
}

/// The folder to watch for a source, and whether to watch what is below it.
fn folder(source: &DiscoveredSource) -> Option<(PathBuf, bool)> {
    let root = &source.root_path;
    if root.is_file() {
        return Some((root.parent()?.to_path_buf(), false));
    }
    Some(match source.name.as_str() {
        // The apps of Antigravity are next to each other, and one reader
        // reads all of them.
        "antigravity" if is_antigravity_app(root.parent()?) => {
            (root.parent()?.parent()?.to_path_buf(), true)
        }
        _ => (root.clone(), true),
    })
}

/// The log that a file belongs to, when it belongs to one.
fn log_of(source: &str, path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix("-wal").unwrap_or(name);
    let path = path.with_file_name(name);
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let is_log = match source {
        "claude_code" | "pi" | "copilot_cli" => extension == "jsonl",
        "codex_cli" => name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"),
        "cursor" => name == "state.vscdb",
        "gemini_cli" => ["json", "jsonl"].contains(&extension),
        // The open app also writes other databases, which have no messages.
        "antigravity" => {
            let is_conversation = extension == "db" && path.iter().any(|p| p == "conversations");
            (is_conversation || name == "transcript.jsonl")
                && path.ancestors().any(is_antigravity_app)
        }
        "mistral_vibe" => name == "CURRENT" || ["json", "jsonl"].contains(&extension),
        _ => ["db", "sqlite", "sqlite3", "jsonl"].contains(&extension),
    };
    is_log.then_some(path)
}

fn change(source: &DiscoveredSource, log: &Path) -> Change {
    let one_log = match source.name.as_str() {
        "claude_code" => true,
        // An archived log can be a copy of a current one.
        "codex_cli" => {
            log.starts_with(&source.root_path) && log.extension().is_some_and(|e| e == "jsonl")
        }
        _ => false,
    };
    Change {
        source: source.name.clone(),
        log: one_log.then(|| log.to_path_buf()),
    }
}

/// Size and time of a log and of the write-ahead log of a database.
fn stamp(log: &Path) -> (u64, Option<SystemTime>) {
    let of = |path: &Path| {
        let data = std::fs::metadata(path).ok()?;
        // Reading a database can create an empty one.
        (data.len() > 0).then(|| (data.len(), data.modified().ok()))
    };
    let (size, time) = of(log).unwrap_or_default();
    // Each look costs time, and only a database has a second file.
    if log.extension().is_some_and(|e| e == "jsonl" || e == "json") {
        return (size, time);
    }
    let mut wal = log.as_os_str().to_os_string();
    wal.push("-wal");
    match of(Path::new(&wal)) {
        Some((more, later)) => (size + more, time.max(later)),
        None => (size, time),
    }
}

struct Log {
    change: Change,
    stamp: (u64, Option<SystemTime>),
    changed_at: Option<Instant>,
}

struct Watch {
    writer: Writer,
    config: AppConfig,
    db: Database,
    sources: Vec<DiscoveredSource>,
    /// The folder of each source. Finding it reads the disk, and an open app
    /// can change many files each second.
    folders: Vec<Option<(PathBuf, bool)>>,
    watched: HashSet<PathBuf>,
    logs: HashMap<PathBuf, Log>,
    waiting: Waiting,
    looks: u32,
}

impl Watch {
    fn log_changed(&mut self, source: usize, log: PathBuf, now: Instant) {
        let source = &self.sources[source];
        let stamp = stamp(&log);
        if self
            .logs
            .get(&log)
            .is_some_and(|known| known.stamp == stamp)
        {
            return;
        }
        let change = change(source, &log);
        self.waiting.add(change.clone(), now);
        let changed_at = Some(now);
        self.logs.insert(
            log,
            Log {
                change,
                stamp,
                changed_at,
            },
        );
    }

    fn file_changed(&mut self, path: &Path, now: Instant) {
        // The folder of one source can contain the folder of another.
        for source in 0..self.sources.len() {
            let folder = &self.folders[source];
            let below = folder.as_ref().is_some_and(|(f, _)| path.starts_with(f));
            let archived = self.sources[source].name == "codex_cli"
                && path.iter().any(|part| part == "archived_sessions");
            if !below && !archived {
                continue;
            }
            if let Some(log) = log_of(&self.sources[source].name, path) {
                self.log_changed(source, log, now);
            }
        }
    }

    fn look(&mut self, now: Instant) {
        self.looks = self.looks.wrapping_add(1);
        let all = self.looks.is_multiple_of(LOOKS_FOR_OLD);
        for (path, log) in &mut self.logs {
            let is_old = |time: SystemTime| time.elapsed().is_ok_and(|age| age > OLD_AFTER);
            if !all && log.stamp.1.is_none_or(is_old) {
                continue;
            }
            let new = stamp(path);
            if new != log.stamp {
                log.stamp = new;
                log.changed_at = Some(now);
                self.waiting.add(log.change.clone(), now);
            }
        }
    }

    /// Find new agents to watch, and the newest logs to look at.
    fn refresh(&mut self, watcher: &mut impl Watcher, now: Instant) {
        self.sources = discover_sources(&self.config);
        self.sources.retain(|s| s.detected);
        self.folders = self.sources.iter().map(folder).collect();
        for (source, folder) in self.sources.iter().zip(&self.folders) {
            let archive = (source.name == "codex_cli")
                .then(|| Some((source.root_path.parent()?.join("archived_sessions"), true)))
                .flatten()
                .filter(|(path, _)| path.is_dir());
            for (path, below) in folder.clone().into_iter().chain(archive) {
                let mode = match below {
                    true => RecursiveMode::Recursive,
                    false => RecursiveMode::NonRecursive,
                };
                if !self.watched.contains(&path) && watcher.watch(&path, mode).is_ok() {
                    self.watched.insert(path);
                }
            }
        }
        let newest = self.newest_logs().unwrap_or_default();
        self.logs.retain(|path, log| {
            log.changed_at.is_some_and(|t| now - t < GROWING_FOR) || newest.contains_key(path)
        });
        for (path, change) in newest {
            // A check may have read it just before its last line.
            let modified = std::fs::metadata(&path).and_then(|data| data.modified());
            let age = modified.ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|age| age < Duration::from_secs(60))
                && !self.logs.contains_key(&path)
            {
                self.waiting.add(change.clone(), now);
            }
            self.logs.entry(path).or_insert_with_key(|path| Log {
                change,
                stamp: stamp(path),
                changed_at: None,
            });
        }
    }

    fn newest_logs(&self) -> anyhow::Result<HashMap<PathBuf, Change>> {
        let conn = self.db.read_conn()?;
        let mut stmt = conn.prepare(
            "SELECT file_path FROM file_index WHERE source_name = ?1
             ORDER BY last_modified DESC LIMIT 1000",
        )?;
        let mut newest = HashMap::new();
        for source in &self.sources {
            let mut logs = Vec::new();
            for key in stmt.query_map([&source.name], |r| r.get::<_, String>(0))? {
                let key = key?;
                // `database#session` for sessions in a database.
                let path = Path::new(key.split('#').next().unwrap_or(&key));
                let Some(log) = log_of(&source.name, path) else {
                    continue;
                };
                if !logs.contains(&log) && log.is_file() {
                    logs.push(log);
                }
                if logs.len() == LOGS_PER_SOURCE {
                    break;
                }
            }
            newest.extend(logs.into_iter().map(|log| {
                let change = change(source, &log);
                (log, change)
            }));
        }
        Ok(newest)
    }
}

enum Signal {
    Files(notify::Result<notify::Event>),
    Stop,
}

/// Watches until it is dropped.
pub struct Watching(mpsc::Sender<Signal>);

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.0.send(Signal::Stop);
    }
}

pub fn start(writer: Writer, db: Database, config: AppConfig, check_first: bool) -> Watching {
    let (signals, received) = mpsc::channel();
    let files = signals.clone();
    let watch = Watch {
        writer,
        config,
        db,
        sources: Vec::new(),
        folders: Vec::new(),
        watched: HashSet::new(),
        logs: HashMap::new(),
        waiting: Waiting::default(),
        looks: 0,
    };
    std::thread::Builder::new()
        .name("palinex-watch".to_string())
        .spawn(move || {
            let send = move |event| {
                let _ = files.send(Signal::Files(event));
            };
            match notify::recommended_watcher(send) {
                Ok(watcher) => watch.run(watcher, &received, check_first),
                Err(e) => {
                    eprintln!("Log folders are not watched: {e}");
                    watch.run(notify::NullWatcher, &received, check_first);
                }
            }
        })
        .expect("start the watch thread");
    Watching(signals)
}

impl Watch {
    fn run(
        mut self,
        mut watcher: impl Watcher,
        signals: &mpsc::Receiver<Signal>,
        check_first: bool,
    ) {
        let mut now = Instant::now();
        let mut wall_clock = SystemTime::now();
        let (mut looked, mut checked) = (now, now);
        let mut checks = self.writer.checks();
        let mut check = false;
        self.refresh(&mut watcher, now);
        if check_first {
            self.writer.check();
        }
        loop {
            let next = looked + LOOK_EVERY;
            let due = self.waiting.next().filter(|_| !self.writer.is_paused());
            let next = due.map_or(next, |due| due.min(next));
            let signal = signals.recv_timeout(next.saturating_duration_since(now));
            now = Instant::now();
            match signal {
                Ok(Signal::Files(Ok(event))) => {
                    // Windows lost some events, because there were too many.
                    check |= event.need_rescan();
                    for path in &event.paths {
                        self.file_changed(path, now);
                    }
                }
                Ok(Signal::Files(Err(_))) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Signal::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            }
            if now >= looked + LOOK_EVERY {
                self.look(now);
                looked = now;
            }
            // This loop never waits for a minute, so the computer slept.
            check |= wall_clock
                .elapsed()
                .is_ok_and(|t| t > Duration::from_secs(60));
            wall_clock = SystemTime::now();
            // Changes wait while the user pauses scanning.
            if self.writer.is_paused() {
                continue;
            }
            let due = self.waiting.take(now);
            if !due.is_empty() {
                self.writer.read(due);
            }
            if check || now >= checked + CHECK_EVERY {
                check = false;
                checked = now;
                self.writer.check();
            }
            if checks != self.writer.checks() {
                checks = self.writer.checks();
                self.refresh(&mut watcher, now);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_until_a_log_is_quiet_but_not_forever() {
        let change = |name: &str| Change {
            source: name.to_string(),
            log: None,
        };
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        let mut waiting = Waiting::default();
        waiting.add(change("quiet"), at(0.0));
        assert!(waiting.take(at(1.9)).is_empty());
        waiting.add(change("quiet"), at(1.9));
        assert!(waiting.take(at(3.8)).is_empty());
        assert_eq!(waiting.take(at(3.9)), [change("quiet")]);
        assert_eq!(waiting.next(), None);

        for second in 0..12 {
            waiting.add(change("busy"), at(second as f64));
            assert!(waiting.take(at(second as f64 + 0.9)).is_empty());
        }
        assert_eq!(waiting.next(), Some(at(12.0)));
        assert_eq!(waiting.take(at(12.0)), [change("busy")]);
    }

    #[test]
    fn knows_the_logs_of_each_agent() {
        let log = |source: &str, path: &str| log_of(source, Path::new(path));
        let same = |path: &str| Some(PathBuf::from(path));
        assert_eq!(log("claude_code", "/p/a.jsonl"), same("/p/a.jsonl"));
        assert_eq!(log("claude_code", "/p/a.txt"), None);
        assert_eq!(log("codex_cli", "/s/a.jsonl.zst"), same("/s/a.jsonl.zst"));
        assert_eq!(
            log("opencode", "/o/opencode.db-wal"),
            same("/o/opencode.db")
        );
        assert_eq!(log("opencode", "/o/opencode.db-shm"), None);
        assert_eq!(log("cursor", "/c/settings.json"), None);
        assert_eq!(log("antigravity", "/.gemini/tmp/transcript.jsonl"), None);
        let app = "/.gemini/antigravity-cli";
        let chat = format!("{app}/conversations/a.db");
        assert_eq!(log("antigravity", &format!("{chat}-wal")), same(&chat));
        assert_eq!(log("antigravity", &format!("{app}/state.db")), None);
    }
}
