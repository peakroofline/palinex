//! Runs the real program against a made-up home folder that has the log
//! layout of every supported kind: scan, scan again, then the API.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("palinex_e2e_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// A path inside the home folder, with its parent folders created.
    fn path(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    fn write(&self, relative: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.path(relative), content).unwrap();
    }

    fn database(&self) -> PathBuf {
        self.path("palinex/test.db")
    }

    /// The temporary folder of this home. The tests run at the same time, so
    /// they must not share one.
    fn temporary(&self) -> PathBuf {
        let folder = self.0.join("tmp");
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Palinex with nothing of the real user visible to it.
    fn palinex(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_palinex"));
        for name in [
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "GEMINI_CLI_HOME",
            "ANTIGRAVITY_BRAIN_DIR",
            "PI_CODING_AGENT_DIR",
            "DSH_HOME",
            "DSH_SESSIONS_DIR",
            "HERMES_HOME",
            "VIBE_HOME",
            "FIREWORKS_API_KEY",
            "OPENROUTER_API_KEY",
        ] {
            command.env_remove(name);
        }
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", self.0.join("AppData/Roaming"))
            .env("LOCALAPPDATA", self.0.join("AppData/Local"))
            .env("TMPDIR", self.temporary())
            .env("TMP", self.temporary())
            .env("TEMP", self.temporary())
            .env("PALINEX_DB_PATH", self.database())
            .env("PALINEX_CONFIG_PATH", self.0.join("palinex/config.toml"))
            .env("PALINEX_WSL_ROOT", self.0.join("wsl"))
            .env("PALINEX_PRICE_UPDATE", "off");
        command
    }

    fn scan(&self) -> String {
        let output = self.palinex(&["scan"]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}\n{errors}");
        assert!(!text.contains("Warnings:"), "{text}\n{errors}");
        text
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lines(values: &[Value]) -> String {
    values.iter().map(|v| format!("{v}\n")).collect()
}

// ---- logs of each agent ----

/// Two sessions. The second was resumed from the first and repeats its reply.
fn claude_code(home: &Home) {
    let reply = |session: &str, id: &str, output: i64, usage: Value| {
        let mut usage = usage;
        usage["output_tokens"] = json!(output);
        json!({"type": "assistant", "sessionId": session, "cwd": "/work/demo",
               "timestamp": "2026-01-05T10:00:01.000Z", "requestId": format!("req-{id}"),
               "message": {"id": id, "role": "assistant", "model": "claude-opus-5-5",
                           "content": [{"type": "text", "text": "Fixed the zebra parser"}],
                           "usage": usage}})
    };
    let first = json!({"input_tokens": 100, "cache_read_input_tokens": 1000,
        "cache_creation_input_tokens": 200,
        "cache_creation": {"ephemeral_1h_input_tokens": 200}});
    home.write(
        ".claude/projects/-work-demo/a.jsonl",
        // One reply is logged once per content block, with a growing count.
        lines(&[
            reply("a", "m1", 10, first.clone()),
            reply("a", "m1", 40, first.clone()),
        ]),
    );
    home.write(
        ".claude/projects/-work-demo/b.jsonl",
        lines(&[
            reply("b", "m1", 40, first),
            reply("b", "m2", 5, json!({"input_tokens": 10})),
        ]),
    );
}

/// One current session and one that Codex archived and compressed.
fn codex(home: &Home) {
    let usage = json!({"input_tokens": 100, "cached_input_tokens": 40, "output_tokens": 10});
    let log = lines(&[
        json!({"timestamp": "2026-01-05T11:00:00Z", "type": "turn_context",
               "payload": {"model": "gpt-5.5", "cwd": "/work/demo"}}),
        json!({"timestamp": "2026-01-05T11:00:01Z", "type": "response_item",
               "payload": {"type": "message", "role": "assistant",
                           "content": [{"type": "output_text", "text": "Done"}]}}),
        json!({"timestamp": "2026-01-05T11:00:02Z", "type": "event_msg",
               "payload": {"type": "token_count", "info": {
                   "last_token_usage": usage, "total_token_usage": usage}}}),
    ]);
    home.write(".codex/sessions/2026/01/05/rollout-new.jsonl", &log);
    let packed = zstd::encode_all(log.as_bytes(), 3).unwrap();
    home.write(".codex/archived_sessions/rollout-old.jsonl.zst", packed);
}

fn proto_number(key: u8, mut value: u64) -> Vec<u8> {
    let mut out = vec![key << 3];
    while value > 127 {
        out.push((value & 127) as u8 | 128);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

fn proto_bytes(key: u16, value: &[u8]) -> Vec<u8> {
    let tag = key << 3 | 2;
    let mut out = if tag > 127 {
        vec![(tag & 127) as u8 | 128, (tag >> 7) as u8]
    } else {
        vec![tag as u8]
    };
    out.push(value.len() as u8);
    out.extend(value);
    out
}

/// Only the command-line version is installed. Its second conversation was
/// copied from the first one.
fn antigravity(home: &Home) {
    let usage = [
        proto_number(2, 300),
        proto_number(3, 30),
        proto_number(5, 5000),
        proto_bytes(11, b"request-1"),
    ]
    .concat();
    // 2026-01-05T12:00:00Z
    let time = proto_bytes(4, &proto_number(1, 1_767_614_400));
    let generation = [
        proto_bytes(4, &usage),
        proto_bytes(9, &time),
        proto_bytes(19, b"Gemini 4 Neon (High)"),
    ]
    .concat();
    for name in ["c1", "c2"] {
        let path = format!(".gemini/antigravity-cli/conversations/{name}.db");
        let db = Connection::open(home.path(&path)).unwrap();
        db.execute_batch("CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB)")
            .unwrap();
        db.execute(
            "INSERT INTO gen_metadata VALUES (0, ?1)",
            params![proto_bytes(1, &generation)],
        )
        .unwrap();
    }
    home.write(
        ".gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript.jsonl",
        lines(&[
            json!({"type": "USER_INPUT", "source": "USER_EXPLICIT",
                   "created_at": "2026-01-05T11:59:58Z", "content": "Add a test"}),
            json!({"type": "PLANNER_RESPONSE", "created_at": "2026-01-05T12:00:01Z",
                   "content": "Added"}),
        ]),
    );
}

fn opencode(home: &Home) {
    let db = Connection::open(home.path(".local/share/opencode/opencode.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT,
                               time_created INTEGER, time_updated INTEGER);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER,
                               data TEXT);
         INSERT INTO session VALUES ('o1', '/work/demo', 'Demo', 1767618000000, 1767618000000);",
    )
    .unwrap();
    let message = json!({"role": "assistant", "modelID": "auto", "providerID": "fireworks",
        "cost": 0.25, "tokens": {"input": 100, "output": 20, "reasoning": 5,
                                 "cache": {"read": 50, "write": 0}}});
    db.execute(
        "INSERT INTO message VALUES ('m1', 'o1', 1767618000000, ?1)",
        [message.to_string()],
    )
    .unwrap();
}

fn gemini_cli(home: &Home) {
    home.write(
        ".gemini/tmp/demo/chats/session-1.json",
        json!({"sessionId": "g1", "startTime": "2026-01-05T14:00:00Z", "messages": [
            {"type": "user", "content": "Hello", "timestamp": "2026-01-05T14:00:00Z"},
            {"type": "gemini", "model": "gemini-2.5-pro", "content": "Hi",
             "timestamp": "2026-01-05T14:00:01Z",
             "tokens": {"input": 300, "cached": 40, "output": 60, "thoughts": 5}}]})
        .to_string(),
    );
}

fn mistral_vibe(home: &Home) {
    let folder = ".vibe/logs/session/unified/v1";
    let write =
        |path: &str, value: Value| home.write(&format!("{folder}/{path}"), value.to_string());
    write("CURRENT", json!({"generation": "1"}));
    write(
        "generations/1/manifest.json",
        json!({"snapshot_sequence": 1, "projection_state": {"chunks": ["x"]}}),
    );
    write(
        "generations/1/runtime-state.json",
        json!({"session_metadata": {"active_model": "mistral-5-0-flash", "cwd": "/work/demo"}}),
    );
    write(
        "generations/1/checkpoint.json",
        json!({"committed_token_usage": {"input_tokens": 100, "cached_input_tokens": 80,
                                         "output_tokens": 7}}),
    );
    write(
        "chunks/x.json",
        json!([{"id": "e1", "type": "message", "role": "assistant", "createdAt": 1767625200000i64,
                "content": [{"type": "text", "text": "Bonjour"}]}]),
    );
}

// ---- the engine without the app ----

struct Server {
    process: Child,
    /// Every route.
    address: String,
    /// What other `palinex` commands can reach.
    commands: String,
    /// Kept open: the server stops when it cannot print.
    _output: BufReader<ChildStdout>,
}

impl Server {
    fn start(home: &Home, args: &[&str]) -> Self {
        let mut process = home
            .palinex(&["test-engine"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(process.stdout.take().unwrap());
        let mut addresses = output
            .by_ref()
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| line.split("http://").nth(1).map(str::to_string));
        let address = addresses.next().expect("the engine prints its address");
        let commands = addresses
            .next()
            .expect("the engine prints the second address");
        Self {
            process,
            address,
            commands,
            _output: output,
        }
    }

    fn get(&self, path: &str) -> String {
        let response = self.request("GET", path);
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
        body.to_string()
    }

    fn request(&self, method: &str, path: &str) -> String {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        let host = &self.address;
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.get(path)).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

// ---- tests ----

#[derive(Debug, PartialEq)]
struct Usage {
    sessions: i64,
    /// New input, cached input, cache writes, output.
    tokens: [i64; 4],
}

fn usage(database: &Path, source: &str) -> (Usage, f64) {
    let db = Connection::open(database).unwrap();
    db.query_row(
        "SELECT COUNT(DISTINCT s.id), SUM(m.input_tokens), SUM(m.cache_read_tokens),
                SUM(m.cache_write_tokens), SUM(m.output_tokens), SUM(m.estimated_cost_usd)
         FROM sessions s JOIN model_usage m ON m.session_id = s.id WHERE s.source_name = ?1",
        [source],
        |r| {
            let tokens = [r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?];
            let sessions = r.get(0)?;
            Ok((Usage { sessions, tokens }, r.get(5)?))
        },
    )
    .unwrap_or_else(|e| panic!("{source}: {e}"))
}

#[test]
fn every_agent_is_counted_once_and_priced() {
    let home = Home::new("agents");
    claude_code(&home);
    codex(&home);
    antigravity(&home);
    opencode(&home);
    gemini_cli(&home);
    mistral_vibe(&home);
    home.scan();

    // Dollars per million tokens, from the built-in price list.
    let price = |tokens: [i64; 4], rates: [f64; 4]| {
        let total: f64 = tokens.iter().zip(rates).map(|(t, r)| *t as f64 * r).sum();
        total / 1e6
    };
    let cases = [
        // One-hour cache writes cost twice the input price.
        (
            "claude_code",
            2,
            [110, 1000, 200, 45],
            [4.0, 0.2, 8.0, 20.0],
        ),
        ("antigravity", 1, [300, 5000, 0, 30], [3.0, 0.15, 0.0, 15.0]),
        ("gemini_cli", 1, [260, 40, 0, 65], [1.25, 0.125, 0.0, 10.0]),
        ("mistral_vibe", 1, [20, 80, 0, 7], [0.21, 0.025, 0.0, 0.6]),
    ];
    for (source, sessions, tokens, rates) in cases {
        let (found, cost) = usage(&home.database(), source);
        assert_eq!(found, Usage { sessions, tokens }, "{source}");
        let expected = price(tokens, rates);
        assert!(
            (cost - expected).abs() < 1e-9,
            "{source}: {cost} {expected}"
        );
    }
    let (found, cost) = usage(&home.database(), "codex_cli");
    let tokens = [120, 80, 0, 20];
    assert_eq!(
        found,
        Usage {
            sessions: 2,
            tokens
        }
    );
    assert!(cost > 0.0);
    let (found, cost) = usage(&home.database(), "opencode");
    let tokens = [100, 50, 0, 25];
    assert_eq!(
        found,
        Usage {
            sessions: 1,
            tokens
        }
    );
    assert_eq!(cost, 0.25, "the cost OpenCode recorded");
}

#[test]
fn a_second_scan_reads_only_what_changed() {
    let home = Home::new("rescan");
    claude_code(&home);
    codex(&home);
    antigravity(&home);
    opencode(&home);
    gemini_cli(&home);
    mistral_vibe(&home);
    home.scan();
    let before = usage(&home.database(), "claude_code");
    let again = home.scan();
    assert!(again.contains("0 session(s), 0 event(s)"), "{again}");

    let log = home.path(".claude/projects/-work-demo/b.jsonl");
    let mut file = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    let reply = json!({"type": "assistant", "sessionId": "b", "requestId": "req-m3",
        "timestamp": "2026-01-05T10:05:00.000Z",
        "message": {"id": "m3", "role": "assistant", "model": "claude-opus-5-5",
                    "content": "More", "usage": {"input_tokens": 1, "output_tokens": 2}}});
    writeln!(file, "{reply}").unwrap();
    drop(file);
    let changed = home.scan();
    assert!(changed.contains("[claude_code] 1 sessions"), "{changed}");
    let after = usage(&home.database(), "claude_code");
    assert_eq!(after.0.sessions, 2);
    assert_eq!(after.0.tokens, [111, 1000, 200, 47]);
    assert!(after.1 > before.1);
}

#[test]
fn the_api_answers_with_the_scanned_data() {
    let home = Home::new("server");
    claude_code(&home);
    opencode(&home);
    home.scan();
    let server = Server::start(&home, &["--no-scan"]);

    let example = server.json("/example-run.json");
    let hard = server.json("/hard-python-tests.json");
    assert!(example.is_object() && hard.is_object());

    let overview = server.json("/api/overview?range=all");
    assert_eq!(overview["total_sessions"], 3);
    let daily = overview["daily_usage"].as_array().unwrap();
    let tokens = |source: &str| -> i64 {
        let rows = daily.iter().filter(|row| row["source"] == source);
        rows.map(|r| r["tokens"].as_i64().unwrap() + r["cache_tokens"].as_i64().unwrap())
            .sum()
    };
    assert_eq!(tokens("claude_code"), 110 + 1000 + 200 + 45);
    assert_eq!(tokens("opencode"), 100 + 50 + 25);

    let hourly = server.json("/api/usage/hourly?range=all");
    let hours: Vec<&str> = hourly["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["hour"].as_str().unwrap())
        .collect();
    assert!(hours.contains(&"2026-01-05T10:00:00Z"), "{hours:?}");

    let hits = server.json("/api/search?q=zebra");
    assert!(!hits.as_array().unwrap().is_empty());
}

/// Poll the status until the scan ends.
fn wait_for_scan(server: &Server) -> Value {
    for _ in 0..300 {
        let status = server.json("/api/status");
        if status["background_scan"]["scanning"] == false {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("the scan did not end");
}

#[test]
fn only_the_first_scan_is_marked_as_the_first() {
    let home = Home::new("first_scan");
    claude_code(&home);

    let server = Server::start(&home, &[]);
    let status = wait_for_scan(&server);
    let scan = &status["background_scan"];
    assert_eq!(scan["first_scan"], true);
    assert_eq!(scan["last_error"], Value::Null);
    assert!(scan["last_completed_at"].is_string());
    let sources = status["sources"].as_array().unwrap();
    let source = |name: &str| sources.iter().find(|s| s["name"] == name).unwrap();
    assert_eq!(source("claude_code")["detected"], true);
    assert_eq!(source("claude_code")["sessions"], 2);
    assert!(source("claude_code")["last_scanned_at"].is_string());
    assert_eq!(source("codex_cli")["detected"], false);
    drop(server);

    let server = Server::start(&home, &[]);
    assert_eq!(
        wait_for_scan(&server)["background_scan"]["first_scan"],
        false
    );
}

#[test]
fn a_computer_without_agents_starts_empty() {
    let home = Home::new("no_agents");
    let server = Server::start(&home, &[]);
    let status = wait_for_scan(&server);
    assert_eq!(status["background_scan"]["last_error"], Value::Null);
    assert_eq!(status["total_sessions"], 0);
    let sources = status["sources"].as_array().unwrap();
    assert!(!sources.is_empty());
    assert!(sources.iter().all(|s| s["detected"] == false));

    // The guide shows commands that work without `palinex` on the PATH.
    let commands = status["agent_commands"].as_array().unwrap();
    assert_eq!(commands.len(), 2);
    for item in commands {
        let command = item["command"].as_str().unwrap();
        let program = command.split('"').nth(1).unwrap();
        assert!(Path::new(program).is_file(), "{command}");
        assert!(command.ends_with(" mcp"), "{command}");
    }
}

#[test]
fn init_shows_how_to_connect_an_agent_before_the_first_scan() {
    let home = Home::new("init");
    let output = home.palinex(&["init"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("palinex scan"), "{text}");
    assert!(text.contains("claude mcp add palinex -- "), "{text}");
    assert!(text.contains("codex mcp add palinex -- "), "{text}");

    let output = home.palinex(&["init", "--write"]).output().unwrap();
    assert!(!output.status.success());
    assert!(!home.0.join("AGENTS.md").exists());
}

// ---- WSL ----

/// A WSL system with a repository, a Claude Code session in it, and an
/// OpenCode database that still has its last change in the `-wal` file.
/// The session has one more reply for each number in `extra`.
fn wsl_history(home: &Home, distro: &str, extra: usize) -> Connection {
    let user = format!("wsl/{distro}/home/ann");
    home.write(&format!("{user}/app/.git/config"), "");
    home.write(&format!("{user}/app/src/lib.rs"), "");
    let reply = |id: usize| {
        json!({"type": "assistant", "sessionId": format!("{distro}-s"), "cwd": "/home/ann/app/src",
               "timestamp": "2026-01-05T10:00:01.000Z", "requestId": format!("{distro}-{id}"),
               "message": {"id": format!("{distro}-{id}"), "role": "assistant",
                           "model": "claude-opus-5-5",
                           "content": [{"type": "tool_use", "id": format!("t{id}"), "name": "Read",
                                        "input": {"file_path": "/home/ann/app/src/lib.rs"}}],
                           "usage": {"input_tokens": 100, "output_tokens": 10}}})
    };
    let replies: Vec<_> = (0..=extra).map(reply).collect();
    home.write(
        &format!("{user}/.claude/projects/-home-ann-app/s.jsonl"),
        lines(&replies),
    );

    let db = Connection::open(home.path(&format!("{user}/.local/share/opencode/opencode.db")));
    let db = db.unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE IF NOT EXISTS session (id TEXT PRIMARY KEY, directory TEXT, title TEXT,
                                             time_created INTEGER, time_updated INTEGER);
         CREATE TABLE IF NOT EXISTS message (id TEXT PRIMARY KEY, session_id TEXT,
                                             time_created INTEGER, data TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO session VALUES (?1, '/home/ann/app', 'Linux', 1767618000000, 1767618000000)",
        [format!("{distro}-o")],
    )
    .unwrap();
    let message = json!({"role": "assistant", "modelID": "auto", "providerID": "fireworks",
        "tokens": {"input": 7, "output": 3}});
    db.execute(
        "INSERT OR REPLACE INTO message VALUES (?1, ?2, 1767618000000, ?3)",
        params![
            format!("{distro}-m"),
            format!("{distro}-o"),
            message.to_string()
        ],
    )
    .unwrap();
    db
}

fn temporary_copies(home: &Home) -> usize {
    std::fs::read_dir(home.temporary())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("palinex-wsl-"))
        .count()
}

#[test]
fn the_history_in_wsl_adds_to_the_history_of_this_system() {
    let home = Home::new("wsl");
    claude_code(&home);
    let opencode = wsl_history(&home, "Ubuntu", 0);

    let first = home.scan();
    assert!(first.contains(" 4 session(s)"), "{first}");
    assert_eq!(temporary_copies(&home), 0, "a copy of a database stayed");
    let second = home.scan();
    assert!(second.contains(" 0 file(s) indexed"), "{second}");

    let db = Connection::open(home.database()).unwrap();
    let projects: Vec<(String, i64)> = db
        .prepare(
            "SELECT p.root_path, COUNT(*) FROM projects p JOIN sessions s ON s.project_id = p.id
             WHERE p.name = 'app' GROUP BY p.id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // Both agents worked in one repository. Its folder opens from this system.
    assert_eq!(projects.len(), 1, "{projects:?}");
    assert_eq!(projects[0].1, 2);
    assert!(Path::new(&projects[0].0).join("src/lib.rs").is_file());

    let folders: String = db
        .query_row(
            "SELECT root_path FROM sources WHERE name = 'claude_code'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(folders.lines().count(), 2, "{folders}");
    drop(opencode);
}

#[test]
fn a_stopped_wsl_system_is_read_only_on_request() {
    let home = Home::new("wsl_stopped");
    drop(wsl_history(&home, "Ubuntu", 0));
    home.write("wsl/Ubuntu.stopped", "");

    let text = home.scan();
    assert!(text.contains(" 0 session(s)"), "{text}");
    assert!(text.contains("Ubuntu (WSL) is not running"), "{text}");

    let server = Server::start(&home, &["--no-scan"]);
    let status = server.json("/api/status");
    assert_eq!(status["wsl"], json!([{"name": "Ubuntu", "running": false}]));
    assert!(
        server
            .request("POST", "/api/scan?wsl=Other")
            .contains("400 Bad Request")
    );
    assert!(
        server
            .request("POST", "/api/scan?wsl=Ubuntu")
            .contains("200 OK")
    );
    let status = server.json("/api/status");
    assert_eq!(status["wsl"][0]["running"], true);
    assert_eq!(status["total_sessions"], 2);
    drop(server);

    // It stops again. Its sessions, folder and project stay.
    home.write("wsl/Ubuntu.stopped", "");
    // A scan compares the times of a database in seconds.
    std::thread::sleep(Duration::from_millis(1100));
    drop(wsl_history(&home, "Ubuntu", 1));
    let text = home.scan();
    assert!(text.contains(" 0 file(s) indexed"), "{text}");
    assert!(home.0.join("wsl/Ubuntu.stopped").exists());
    let server = Server::start(&home, &["--no-scan"]);
    let status = server.json("/api/status");
    assert_eq!(status["total_sessions"], 2);
    let sources = status["sources"].as_array().unwrap();
    let claude = sources.iter().find(|s| s["name"] == "claude_code").unwrap();
    assert_eq!(claude["detected"], true);
    drop(server);

    let output = home.palinex(&["scan", "--wsl"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains(" 2 file(s) indexed"), "{text}");
    assert!(!text.contains("is not running"), "{text}");
}

#[test]
fn an_open_palinex_starts_wsl_only_when_the_command_asks() {
    let home = Home::new("wsl_open");
    claude_code(&home);
    drop(wsl_history(&home, "Ubuntu", 0));
    home.write("wsl/Ubuntu.stopped", "");
    let server = Server::start(&home, &[]);
    server.wait_for_first_check();
    let text = home.scan();
    assert!(text.contains("Palinex is open"), "{text}");
    assert!(text.contains("Ubuntu (WSL) is not running"), "{text}");
    assert!(home.0.join("wsl/Ubuntu.stopped").exists());

    let output = home.palinex(&["scan", "--wsl"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains(" 2 session(s)"), "{text}");
    assert!(!text.contains("is not running"), "{text}");
    assert_eq!(server.json("/api/status")["total_sessions"], 4);
}

#[test]
fn wsl_can_be_turned_off() {
    let home = Home::new("wsl_off");
    drop(wsl_history(&home, "Ubuntu", 0));
    home.write("palinex/config.toml", "[wsl]\nenabled = false\n");
    let text = home.scan();
    assert!(text.contains(" 0 session(s)"), "{text}");
    assert!(!text.contains("WSL"), "{text}");
}

#[test]
fn a_session_shows_its_calls_its_subagents_and_its_full_text() {
    let home = Home::new("session");
    let entry = |session: &str, second: i64, kind: &str, content: Value| {
        json!({"type": kind, "sessionId": "s1", "cwd": "/work/demo", "gitBranch": "topic",
               "agentId": session, "isSidechain": session != "s1", "uuid": format!("{session}{second}"),
               "timestamp": format!("2026-01-05T10:00:{second:02}.000Z"),
               "requestId": format!("req-{session}{second}"),
               "message": {"id": format!("m-{session}{second}"), "role": kind,
                           "model": "house-model-nobody-knows", "content": content,
                           "usage": {"input_tokens": 100, "output_tokens": 10}}})
    };
    let long = "zebra ".repeat(20_000);
    let result =
        |id: &str, text: &str| json!([{"type": "tool_result", "tool_use_id": id, "content": text}]);
    home.write(
        ".claude/projects/-work-demo/s1.jsonl",
        lines(&[
            entry(
                "s1",
                1,
                "user",
                json!("<some-context>rules</some-context>\nFix the parser"),
            ),
            entry(
                "s1",
                2,
                "assistant",
                json!([
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "make"}},
                {"type": "tool_use", "id": "t2", "name": "Agent", "input": {"prompt": "Look"}}]),
            ),
            entry("s1", 5, "user", result("t1", &long)),
            entry("s1", 9, "user", result("t2", "Found")),
        ]),
    );
    home.write(
        ".claude/projects/-work-demo/s1/subagents/agent-a1.jsonl",
        lines(&[
            entry("a1", 3, "user", json!("Look at the parser")),
            entry(
                "a1",
                4,
                "assistant",
                json!([{"type": "text", "text": "Found"}]),
            ),
        ]),
    );
    home.scan();
    let server = Server::start(&home, &["--no-scan"]);

    let flat = server.json("/api/sessions?limit=10");
    assert_eq!(flat.as_array().unwrap().len(), 2);
    let top = server.json("/api/sessions?limit=10&nest=1");
    let top = top.as_array().unwrap();
    assert_eq!(top.len(), 1);
    assert_eq!(top[0]["title"], "Fix the parser");
    assert_eq!(top[0]["child_count"], 1);
    assert_eq!(top[0]["unpriced"], true);
    let parent = top[0]["id"].as_str().unwrap();
    let below = server.json(&format!("/api/sessions?limit=10&parent={parent}"));
    assert_eq!(below[0]["title"], "Look at the parser");

    let detail = server.json(&format!("/api/sessions/{parent}"));
    assert_eq!(detail["git_branch"], "topic");
    assert_eq!(detail["children"][0]["id"], below[0]["id"]);
    let child = below[0]["id"].as_str().unwrap();
    let child = server.json(&format!("/api/sessions/{child}"));
    assert_eq!(child["parent"]["title"], "Fix the parser");

    // A page that ends after the calls still brings their results.
    let events = detail["events"].as_array().unwrap();
    let calls = events.iter().filter(|e| e["event_type"] == "tool_use");
    let last_call = events
        .iter()
        .rposition(|e| e["event_type"] == "tool_use")
        .unwrap();
    assert_eq!(calls.count(), 2);
    let page = server.json(&format!("/api/sessions/{parent}?limit={}", last_call + 1));
    let later = page["later_results"].as_array().unwrap();
    assert_eq!(later.len(), 2);
    assert_eq!(later[0]["tool_call_id"], "t1");
    assert_eq!(later[0]["is_cut"], true);
    assert!(later[0]["content"].as_str().unwrap().len() < long.len());
    let body = server.json(&format!("/api/events/{}/body", later[0]["id"]));
    assert_eq!(body["text"].as_str().unwrap().trim(), long.trim());
}

/// Threads in the layout of T3 Code. Thread `t` starts in session `one` and
/// goes on in `two`. Thread `u` is a subagent of a run in `two`.
fn t3_code(home: &Home) {
    let db = Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads
             (thread_id TEXT, title TEXT, created_at TEXT, updated_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads
             (provider_thread_id TEXT, thread_id TEXT, first_run_ordinal INTEGER, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_runs
             (run_id TEXT, thread_id TEXT, ordinal INTEGER, provider_thread_id TEXT, status TEXT,
              requested_at TEXT, completed_at TEXT, payload_json TEXT);
         CREATE TABLE orchestration_v2_projection_checkpoints
             (checkpoint_id TEXT, payload_json TEXT);",
    )
    .unwrap();
    for (id, title, payload) in [
        (
            "t",
            "Parser work",
            json!({"branch": "from-t3", "lineage": {"relationshipToParent": null},
                   "pullRequests": [{"number": 7, "url": "https://example.test/7", "snapshot": {"body": "x"}}]}),
        ),
        (
            "u",
            "New thread",
            json!({"lineage": {"relationshipToParent": "subagent", "parentThreadId": "t"},
                   "forkedFrom": {"runId": "r2"}}),
        ),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, ?2, '2026-01-05', '2026-01-05', ?3)",
            params![id, title, payload.to_string()],
        )
        .unwrap();
    }
    for (thread, ordinal, native) in [
        ("t", 2, "two"),
        ("t", 1, "one"),
        ("u", 1, "three"),
        ("t", 3, "gone"),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES (?1, ?2, ?3, ?4)",
            params![
                format!("p-{native}"),
                thread,
                ordinal,
                json!({"nativeThreadRef": {"nativeId": native}}).to_string()
            ],
        )
        .unwrap();
    }
    for (run, ordinal, native, status) in [
        ("r1", 1, "one", "rolled_back"),
        ("r2", 2, "two", "completed"),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES (?1, 't', ?2, ?3, ?4, 'a', 'b', ?5)",
            params![
                run,
                ordinal,
                format!("p-{native}"),
                status,
                json!({"modelSelection": {"model": "m"}, "checkpointId": "c1"}).to_string()
            ],
        )
        .unwrap();
    }
    let checkpoint = json!({"ref": "refs/t3/c1", "files": [{"path": "a.rs", "additions": 3}]});
    db.execute(
        "INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c1', ?1)",
        [checkpoint.to_string()],
    )
    .unwrap();
}

#[test]
fn t3_code_threads_join_the_sessions_of_the_agents() {
    let home = Home::new("t3");
    let handoff = format!(
        "Context handoff (full_thread_summary):\n{}\n\nUser message:\nNow add tests",
        "revert zebra ".repeat(3_000)
    );
    for (minute, session, text) in [
        (1, "one", "Fix the parser"),
        (2, "two", &handoff),
        (3, "three", "Look at it"),
    ] {
        let entry = |kind: &str, second: i64, content: &str| {
            json!({"type": kind, "sessionId": session, "cwd": "/work/demo",
                   "uuid": format!("{session}{second}"), "requestId": format!("r{session}{second}"),
                   "timestamp": format!("2026-01-05T10:{minute:02}:{second:02}.000Z"),
                   "message": {"id": format!("m{session}{second}"), "role": kind, "model": "m",
                               "content": content, "usage": {"input_tokens": 100, "output_tokens": 10}}})
        };
        home.write(
            &format!(".claude/projects/-work-demo/{session}.jsonl"),
            lines(&[entry("user", 1, text), entry("assistant", 2, "Done")]),
        );
    }
    home.scan();
    let tokens = |home: &Home| -> i64 {
        let db = Connection::open(home.database()).unwrap();
        db.query_row(
            "SELECT SUM(input_tokens + output_tokens) FROM model_usage",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let before = tokens(&home);

    t3_code(&home);
    // The logs did not change, so only the threads are new. A third scan
    // changes nothing.
    for _ in 0..2 {
        home.scan();
        assert_eq!(tokens(&home), before);
        let server = Server::start(&home, &["--no-scan"]);
        let top = server.json("/api/sessions?limit=10&nest=1");
        assert_eq!(top.as_array().unwrap().len(), 1, "{top}");
        assert_eq!(top[0]["id"], "claude:one");
        assert_eq!(top[0]["title"], "Parser work");
        assert_eq!(
            (&top[0]["child_count"], &top[0]["continued_count"]),
            (&json!(1), &json!(1))
        );

        let two = server.json("/api/sessions/claude:two");
        assert_eq!(two["session"]["title"], "Parser work");
        assert_eq!(two["session"]["parent_kind"], "thread");
        assert_eq!(two["session"]["correction_signals"], 0);
        assert_eq!(two["parent"]["source_name"], "claude_code");
        assert_eq!(two["git_branch"], "from-t3");
        assert_eq!(two["git_source"], "t3_code");
        assert_eq!(two["children"][0]["id"], "claude:three");
        assert_eq!(two["children"][0]["title"], "Look at it");
        assert_eq!(two["children"][0]["parent_kind"], "subagent");
        let first = two["events"][0]["content"].as_str().unwrap();
        assert!(first.starts_with("<user_request>\nNow add tests\n</user_request>"));
        let body = server.json(&format!("/api/events/{}/body", two["events"][0]["id"]));
        assert!(body["text"].as_str().unwrap().len() > handoff.len());
    }

    let db = Connection::open(home.database()).unwrap();
    let run: (String, String, String) = db
        .query_row(
            "SELECT session_id, status, checkpoint_files_json FROM app_thread_runs WHERE id = 'r1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (run.0.as_str(), run.1.as_str()),
        ("claude:one", "rolled_back")
    );
    assert!(run.2.contains("a.rs"));
    let links: String = db
        .query_row(
            "SELECT pull_requests_json FROM app_threads WHERE id = 't'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(links.contains("example.test/7") && !links.contains("snapshot"));

    // A thread can change agents. A list of one agent still has its session.
    db.execute(
        "UPDATE sessions SET source_name = 'codex_cli' WHERE id = 'claude:two'",
        [],
    )
    .unwrap();
    let server = Server::start(&home, &["--no-scan"]);
    let codex = server.json("/api/sessions?limit=10&nest=1&source=codex_cli");
    assert_eq!(codex[0]["id"], "claude:two", "{codex}");
    drop(server);

    // A layout that Palinex does not know leaves the sessions as they are.
    let t3 = Connection::open(home.path(".t3/userdata/statev2.sqlite")).unwrap();
    t3.execute_batch("ALTER TABLE orchestration_v2_projection_runs RENAME COLUMN status TO state;")
        .unwrap();
    home.scan();
    let issues: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM scan_issues WHERE source_name = 't3_code'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(issues, 1);
    let title: String = db
        .query_row(
            "SELECT title FROM sessions WHERE id = 'claude:two'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(title, "Parser work");

    // Nothing of a thread stays when its sessions are gone.
    db.execute("DELETE FROM sessions", []).unwrap();
    for table in ["app_threads", "app_thread_sessions", "app_thread_runs"] {
        let left: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "{table}");
    }
}

#[test]
fn the_removed_demo_option_does_not_read_the_history() {
    let home = Home::new("demo");
    claude_code(&home);
    let output = home.palinex(&["--demo"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no demo mode"));
    assert!(!home.database().exists());
}

#[test]
fn the_removed_browser_version_does_not_read_the_history() {
    let home = Home::new("browser");
    claude_code(&home);
    for (args, answer) in [
        (&["serve"][..], "no browser version"),
        (&["--no-open"], "no browser version"),
        (&["--port", "8500"], "no browser version"),
        (&["recal"], "no command `recal`"),
    ] {
        let output = home.palinex(args).output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(text.contains(answer), "{args:?}: {text}");
    }
    assert!(!home.database().exists());
}

#[test]
#[cfg(debug_assertions)]
fn test_data_needs_its_own_database() {
    let home = Home::new("seed");
    let mut command = home.palinex(&["seed-test-data"]);
    let output = command.env_remove("PALINEX_DB_PATH").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("PALINEX_DB_PATH"));
}

// ---- the engine ----

impl Server {
    /// The status line of a command's request with these headers.
    fn status(&self, method: &str, path: &str, headers: &str) -> String {
        let mut stream = TcpStream::connect(&self.commands).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\n{headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line.trim().to_string()
    }

    fn wait_for_first_check(&self) {
        for _ in 0..200 {
            let status = self.json("/api/status");
            if !status["background_scan"]["last_completed_at"].is_null() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the first check did not end: {}", self.json("/api/status"));
    }
}

fn claude_message(session: &str, id: &str, text: &str) -> String {
    let message = json!({"type": "assistant", "sessionId": session, "cwd": "/work/demo",
        "requestId": format!("req-{id}"), "timestamp": "2026-01-05T10:05:00.000Z",
        "message": {"id": id, "role": "assistant", "model": "claude-opus-5-5",
                    "content": [{"type": "text", "text": text}],
                    "usage": {"input_tokens": 1, "output_tokens": 2}}});
    format!("{message}\n")
}

#[test]
fn a_live_session_keeps_its_t3_code_thread() {
    let home = Home::new("live_t3");
    t3_code(&home);
    let log = |session: &str| format!(".claude/projects/-work-demo/{session}.jsonl");
    for session in ["one", "two"] {
        home.write(&log(session), claude_message(session, session, "Started"));
    }
    let server = Server::start(&home, &[]);
    server.wait_for_first_check();
    let wait_for = |text: &str, known: i64| {
        let start = Instant::now();
        while server.json(&format!("/api/search?q={text}")) == json!([])
            || server.json("/api/changes")["number"].as_i64().unwrap() <= known
        {
            assert!(start.elapsed() < Duration::from_secs(20), "{text}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    let known = server.json("/api/changes")["number"].as_i64().unwrap();
    let two = home.path(&log("two"));
    let mut file = std::fs::OpenOptions::new().append(true).open(two).unwrap();
    file.write_all(claude_message("two", "live-2", "A quokka arrived").as_bytes())
        .unwrap();
    drop(file);
    wait_for("quokka", known);
    let two = server.json("/api/sessions/claude:two");
    assert_eq!(two["session"]["title"], "Parser work");
    assert_eq!(two["session"]["parent_session_id"], "claude:one");
    assert_eq!(two["git_branch"], "from-t3");

    // A session that starts now joins its thread at once.
    let known = server.json("/api/changes")["number"].as_i64().unwrap();
    home.write(&log("three"), claude_message("three", "live-3", "A wombat"));
    wait_for("wombat", known);
    let three = server.json("/api/sessions/claude:three");
    assert_eq!(three["session"]["parent_session_id"], "claude:two");
}

#[test]
fn a_new_message_appears_without_a_scan() {
    let home = Home::new("live");
    claude_code(&home);
    let server = Server::start(&home, &[]);
    server.wait_for_first_check();
    let known = server.json("/api/changes")["number"].as_i64().unwrap();

    let log = home.path(".claude/projects/-work-demo/b.jsonl");
    let mut file = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    // The file stays open, as some agents keep it.
    file.write_all(claude_message("b", "live-1", "A quokka arrived").as_bytes())
        .unwrap();
    file.flush().unwrap();
    let written = Instant::now();
    let mut number = known;
    while server.json("/api/search?q=quokka") == json!([]) {
        assert!(written.elapsed() < Duration::from_secs(20), "no new data");
        number = server.json(&format!("/api/changes?after={number}"))["number"]
            .as_i64()
            .unwrap();
    }
    assert!(number > known);

    // A new session needs no scan either.
    home.write(
        ".claude/projects/-work-demo/c.jsonl",
        claude_message("c", "live-2", "A numbat arrived"),
    );
    let written = Instant::now();
    while server.json("/api/search?q=numbat") == json!([]) {
        assert!(written.elapsed() < Duration::from_secs(20), "no new data");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn agents_that_start_together_cause_one_scan() {
    let home = Home::new("one_scan");
    claude_code(&home);
    let scans = || {
        let children: Vec<Child> = (0..5)
            .map(|_| {
                let mut scan = home.palinex(&["scan", "--background"]);
                scan.stdout(Stdio::piped()).stderr(Stdio::null());
                scan.spawn().unwrap()
            })
            .collect();
        let outputs = children.into_iter().map(|c| c.wait_with_output().unwrap());
        outputs
            .filter(|o| {
                assert!(o.status.success());
                String::from_utf8_lossy(&o.stdout).contains("session(s)")
            })
            .count()
    };
    assert_eq!(scans(), 1);

    let _ = std::fs::remove_file(home.database());
    let server = Server::start(&home, &[]);
    server.wait_for_first_check();
    assert_eq!(scans(), 0);
}

#[test]
fn one_engine_serves_a_database() {
    let home = Home::new("one_engine");
    claude_code(&home);
    let server = Server::start(&home, &[]);
    server.wait_for_first_check();
    let address = &server.commands;
    let port = address.rsplit_once(':').unwrap().1;

    let second = home.palinex(&["test-engine"]).output().unwrap();
    let text = String::from_utf8_lossy(&second.stdout).into_owned();
    assert!(second.status.success(), "{text}");
    assert!(text.contains(&format!("already open at {port}")), "{text}");

    // This engine has no app, so there is no window to open.
    let host = format!("Host: {address}\r\n");
    let (ok, missing) = ("HTTP/1.1 200 OK", "HTTP/1.1 404 Not Found");
    assert_eq!(server.status("GET", "/api/app", &host), ok);
    assert_eq!(server.status("POST", "/api/app/window", &host), missing);

    // Other programs cannot read the session data or the pages.
    for path in [
        "/",
        "/api/status",
        "/api/overview",
        "/api/search?q=zebra",
        "/api/changes",
    ] {
        assert_eq!(server.status("GET", path, &host), missing, "{path}");
    }

    // The open engine does the scan of the command.
    let text = home.scan();
    assert!(text.contains("Palinex is open"), "{text}");
    assert!(text.contains("0 session(s), 0 event(s)"), "{text}");

    let refused = "HTTP/1.1 403 Forbidden";
    let other_name = format!("Host: attacker.example:{port}\r\n");
    assert_eq!(server.status("GET", "/api/app", &other_name), refused);
    for origin in [
        "https://attacker.example",
        "http://localhost:3000",
        &format!("http://{address}"),
    ] {
        let website = format!("{host}Origin: {origin}\r\n");
        assert_eq!(server.status("POST", "/api/scan", &website), refused);
    }
    assert_eq!(server.status("POST", "/api/scan", &host), ok);
}
