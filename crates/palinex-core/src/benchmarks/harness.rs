//! Runs a benchmark task through a coding agent that is installed on this
//! computer, instead of through a raw model API.
//!
//! A model name such as `claude-code:claude-opus-5-5` selects the agent and the
//! model. The agent works as it always does: it writes files, runs them and
//! corrects itself. It starts in a temporary folder that has the task and
//! nothing else. The hidden tests are not in that folder, and the agent is not
//! told about them.
//!
//! The agent uses the login or the key of the user. Personal settings, plugins
//! and MCP servers stay off where the agent allows it, so that two people can
//! get the same result.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Semaphore;

use super::runner::{ArenaRequest, ArenaResponse};
use super::schema::BenchmarkTaskFull;
use crate::environments::executor::{is_lock_or_generated, is_test_path, split_diff_sections};
use crate::inference::CancellationToken;

/// Folders with this name are never indexed as projects.
pub const WORK_FOLDER: &str = "palinex-harness-";
const TIME_LIMIT: Duration = Duration::from_secs(900);
/// Each agent is a whole program, and many at once slow each other down.
const AT_ONCE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Harness {
    ClaudeCode,
    Codex,
    Antigravity,
    OpenCode,
    Vibe,
    Gemini,
}

impl Harness {
    const ALL: [Harness; 6] = [
        Harness::ClaudeCode,
        Harness::Codex,
        Harness::Antigravity,
        Harness::OpenCode,
        Harness::Vibe,
        Harness::Gemini,
    ];

    /// The part before the colon in a model name.
    pub fn id(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Codex => "codex",
            Harness::Antigravity => "antigravity",
            Harness::OpenCode => "opencode",
            Harness::Vibe => "vibe",
            Harness::Gemini => "gemini-cli",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Antigravity => "Antigravity",
            Harness::OpenCode => "OpenCode",
            Harness::Vibe => "Mistral Vibe",
            Harness::Gemini => "Gemini CLI",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude",
            Harness::Codex => "codex",
            Harness::Antigravity => "agy",
            Harness::OpenCode => "opencode",
            Harness::Vibe => "vibe",
            Harness::Gemini => "gemini",
        }
    }

    /// The name of the same agent in the index.
    fn source(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude_code",
            Harness::Codex => "codex_cli",
            Harness::Antigravity => "antigravity",
            Harness::OpenCode => "opencode",
            Harness::Vibe => "mistral_vibe",
            Harness::Gemini => "gemini_cli",
        }
    }

    /// The file in which this agent looks for instructions.
    fn context_file(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "CLAUDE.md",
            Harness::Gemini => "GEMINI.md",
            _ => "AGENTS.md",
        }
    }

    /// Split `agent:model`. `None` means that this is a plain API model.
    pub fn parse(model: &str) -> Option<(Harness, &str)> {
        let (id, name) = model.trim().split_once(':')?;
        let harness = Self::ALL.into_iter().find(|h| h.id() == id)?;
        let name = name.trim();
        // The name becomes an argument of a command.
        let safe = |c: char| c.is_ascii_alphanumeric() || "-_./:@#[]".contains(c);
        (!name.is_empty() && !name.starts_with('-') && name.chars().all(safe))
            .then_some((harness, name))
    }

    pub fn find(self) -> Option<PathBuf> {
        find_program(self.command())
    }
}

/// Look in PATH, and then where installers put agents. A server that was not
/// started from a terminal often has a short PATH.
fn find_program(name: &str) -> Option<PathBuf> {
    // A measurement never starts the agents of this computer.
    if std::env::var_os("PALINEX_BENCH").is_some() {
        return None;
    }
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()) {
        for folder in [
            ".local/bin",
            ".bun/bin",
            ".opencode/bin",
            ".npm-global/bin",
            "AppData/Roaming/npm",
            "AppData/Roaming/fnm/aliases/default",
            "AppData/Local/agy/bin",
            "scoop/shims",
        ] {
            folders.push(home.join(folder));
        }
    }
    folders.push("/opt/homebrew/bin".into());
    folders.push("/usr/local/bin".into());
    let endings: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    folders
        .iter()
        .flat_map(|folder| {
            endings
                .iter()
                .map(move |e| folder.join(format!("{name}{e}")))
        })
        .find(|file| file.is_file())
}

/// What the agent did, read from its own report.
#[derive(Debug, Default, PartialEq)]
struct Report {
    text: String,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    cost: Option<f64>,
    error: Option<String>,
}

struct Call {
    args: Vec<String>,
    envs: Vec<(&'static str, String)>,
    /// `None` when the prompt is an argument.
    stdin: Option<String>,
}

/// The command for one task. `program` is the only program that the agent may
/// start, next to its own tools for files.
fn call(harness: Harness, model: &str, prompt: &str, program: &str, out: &Path) -> Call {
    let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut envs = Vec::new();
    let mut stdin = Some(prompt.to_string());
    let args = match harness {
        Harness::ClaudeCode => {
            let mut args = list(&[
                "-p",
                "--model",
                model,
                "--output-format",
                "json",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--setting-sources",
                "project",
                "--permission-mode",
                "acceptEdits",
                "--tools",
                "Read,Write,Edit,Glob,Grep,Bash",
                "--allowedTools",
            ]);
            args.push(format!("Bash({program}:*)"));
            args
        }
        Harness::Codex => list(&[
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--ephemeral",
            "--ignore-user-config",
            "-s",
            "workspace-write",
            "-c",
            "approval_policy=never",
            "-m",
            model,
            "-",
        ]),
        Harness::Antigravity => {
            stdin = None;
            list(&[
                "-p",
                prompt,
                "--model",
                model,
                "--output-format",
                "stream-json",
                "--mode",
                "accept-edits",
                "--disable-slash-commands",
            ])
        }
        Harness::OpenCode => {
            let rules = serde_json::json!({"permission": {
                "edit": "allow",
                "bash": {"*": "deny", format!("{program} *"): "allow"},
                "external_directory": "deny",
                "webfetch": "deny"
            }});
            envs.push(("OPENCODE_CONFIG_CONTENT", rules.to_string()));
            list(&[
                "run",
                "--standalone",
                "--format",
                "json",
                "--archived",
                "-m",
                model,
            ])
        }
        Harness::Vibe => {
            let mut args = list(&[
                "-p",
                "--output",
                "text",
                "--trust",
                "--approval-policy",
                "smart-approve",
                "--max-turns",
                "60",
                "--model",
                model,
                "--output-dir",
            ]);
            args.push(out.to_string_lossy().to_string());
            args
        }
        Harness::Gemini => list(&[
            "--skip-trust",
            "--approval-mode",
            "auto_edit",
            "-o",
            "json",
            "-m",
            model,
            "-p",
            "",
        ]),
    };
    Call { args, envs, stdin }
}

fn number(value: &Value) -> i64 {
    value.as_i64().unwrap_or(0)
}

fn message(value: &Value) -> Option<String> {
    let text = value
        .as_str()
        .map(str::to_string)
        .or_else(|| value["message"].as_str().map(str::to_string))
        .or_else(|| value["data"]["message"].as_str().map(str::to_string))?;
    (!text.trim().is_empty()).then_some(text)
}

/// Each line that is a JSON object.
fn json_lines(text: &str) -> impl Iterator<Item = Value> + '_ {
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(Value::is_object)
}

/// A JSON object that can have other text before it.
fn json_object(text: &str) -> Value {
    text.match_indices('{')
        .find_map(|(at, _)| {
            serde_json::Deserializer::from_str(&text[at..])
                .into_iter::<Value>()
                .next()?
                .ok()
        })
        .unwrap_or(Value::Null)
}

fn read_report(harness: Harness, stdout: &str, out: &Path) -> Report {
    let mut report = Report::default();
    match harness {
        Harness::ClaudeCode => {
            let v = json_object(stdout);
            report.text = v["result"].as_str().unwrap_or("").to_string();
            report.input = number(&v["usage"]["input_tokens"]);
            report.output = number(&v["usage"]["output_tokens"]);
            report.cache_read = number(&v["usage"]["cache_read_input_tokens"]);
            report.cache_write = number(&v["usage"]["cache_creation_input_tokens"]);
            report.cost = v["total_cost_usd"].as_f64();
            if v["is_error"].as_bool() == Some(true) {
                report.error = message(&v["result"]).or(Some("the agent failed".to_string()));
            }
        }
        Harness::Codex => {
            for event in json_lines(stdout) {
                match event["type"].as_str().unwrap_or("") {
                    "item.completed" if event["item"]["type"] == "agent_message" => {
                        report.text = event["item"]["text"].as_str().unwrap_or("").to_string();
                    }
                    "turn.completed" => {
                        let cached = number(&event["usage"]["cached_input_tokens"]);
                        report.input += number(&event["usage"]["input_tokens"]) - cached;
                        report.cache_read += cached;
                        report.output += number(&event["usage"]["output_tokens"]);
                        report.error = None;
                    }
                    "turn.failed" => report.error = message(&event["error"]),
                    _ => {}
                }
            }
        }
        Harness::Antigravity => {
            let mut last_step = None;
            for event in json_lines(stdout) {
                let step = &event["step_update"];
                if let Some(text) = step["text_delta"].as_str() {
                    let index = step["step_index"].as_i64();
                    if index != last_step {
                        report.text.clear();
                        last_step = index;
                    }
                    report.text.push_str(text);
                }
                report.input += number(&step["usage"]["input_tokens"]);
                report.output += number(&step["usage"]["output_tokens"]);
                report.cache_read += number(&step["usage"]["cache_read_tokens"]);
                let result = &event["result"];
                if result["status"].as_str().is_some_and(|s| s != "SUCCESS") {
                    report.error = message(&result["error"]).or(message(&result["status"]));
                }
            }
        }
        Harness::OpenCode => {
            for event in json_lines(stdout) {
                let part = &event["part"];
                match event["type"].as_str().unwrap_or("") {
                    "text" => report.text = part["text"].as_str().unwrap_or("").to_string(),
                    "step_finish" => {
                        let tokens = &part["tokens"];
                        report.input += number(&tokens["input"]);
                        report.output += number(&tokens["output"]) + number(&tokens["reasoning"]);
                        report.cache_read += number(&tokens["cache"]["read"]);
                        report.cache_write += number(&tokens["cache"]["write"]);
                        if let Some(cost) = part["cost"].as_f64() {
                            report.cost = Some(report.cost.unwrap_or(0.0) + cost);
                        }
                    }
                    "error" => report.error = message(&event["error"]),
                    _ => {}
                }
            }
        }
        Harness::Vibe => {
            report.text = stdout.trim().to_string();
            let v = std::fs::read_to_string(out.join("export.json"))
                .map(|text| json_object(&text))
                .unwrap_or(Value::Null);
            let cached = number(&v["usage"]["cached_input_tokens"]);
            report.input = number(&v["usage"]["input_tokens"]) - cached;
            report.cache_read = cached;
            report.output = number(&v["usage"]["output_tokens"]);
            report.cost = v["cost_usd"].as_f64();
            report.error = message(&v["error"]);
        }
        Harness::Gemini => {
            let v = json_object(stdout);
            report.text = v["response"].as_str().unwrap_or("").to_string();
            for model in v["stats"]["models"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                let tokens = &model["tokens"];
                let cached = number(&tokens["cached"]);
                report.input += number(&tokens["prompt"]) - cached;
                report.cache_read += cached;
                report.output += number(&tokens["candidates"]) + number(&tokens["thoughts"]);
            }
            report.error = message(&v["error"]);
        }
    }
    // An agent with a subscription can report a cost of zero. The list price
    // makes it comparable with the others.
    report.cost = report.cost.filter(|cost| *cost > 0.0);
    report
}

fn list_price(model: &str, report: &Report) -> Option<f64> {
    if report.cost.is_some() {
        return report.cost;
    }
    let short = model.rsplit('/').next().unwrap_or(model);
    // `gemini-4-hydrogen-high` is a setting of `gemini-4-hydrogen`.
    let plain = ["-xhigh", "-high", "-medium", "-low", "-minimal"]
        .iter()
        .find_map(|end| short.strip_suffix(end));
    [Some(model), Some(short), plain]
        .into_iter()
        .flatten()
        .find_map(|name| {
            crate::rates::table().cost(&crate::rates::Usage {
                model: name,
                input: report.input,
                output: report.output,
                cache_read: report.cache_read,
                cache_write: report.cache_write,
                ..Default::default()
            })
        })
}

/// A folder that is removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(kind: &str) -> Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "{WORK_FOLDER}{}-{}-{}-{kind}",
            std::process::id(),
            chrono::Utc::now().timestamp_millis(),
            COUNT.fetch_add(1, Ordering::SeqCst),
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // A program that just stopped can hold a file for a moment.
        for _ in 0..5 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn stop(child: &mut std::process::Child) {
    if cfg!(windows) {
        let _ = crate::process::command("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// What a program prints, read while it runs.
struct Output {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
}

impl Output {
    fn of(stream: Option<impl Read + Send + 'static>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let shared = bytes.clone();
        let reader = std::thread::spawn(move || {
            let Some(mut stream) = stream else { return };
            let mut part = [0u8; 8192];
            while let Ok(size) = stream.read(&mut part) {
                let mut all = shared.lock().unwrap();
                if size == 0 || all.len() > 32 * 1024 * 1024 {
                    break;
                }
                all.extend_from_slice(&part[..size]);
            }
        });
        Self { bytes, reader }
    }

    fn len(&self) -> usize {
        self.bytes.lock().unwrap().len()
    }

    fn says(&self, words: &str) -> bool {
        String::from_utf8_lossy(&self.bytes.lock().unwrap()).contains(words)
    }

    /// Call this after the program has ended. An agent can leave a helper
    /// behind that keeps the stream open, so do not wait for its end.
    fn finish(self) -> String {
        let started = Instant::now();
        while !self.reader.is_finished() && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        String::from_utf8_lossy(&self.bytes.lock().unwrap()).to_string()
    }
}

/// Antigravity prints this when its work is done and a command seems to run
/// still. Often the command has ended and Antigravity never does.
const IDLE: &str = "root agent idle; waiting for";
const IDLE_LIMIT: Duration = Duration::from_secs(15);

struct Finished {
    ok: bool,
    stdout: String,
    stderr: String,
    took: Duration,
}

/// Start a program, give it the input, and wait.
fn run(
    program: &Path,
    call: &Call,
    folder: &Path,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<Finished> {
    let mut command = crate::process::command(program);
    command
        .args(&call.args)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("NO_COLOR", "1");
    // Palinex itself can run inside an agent. The new one must not notice.
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_string();
        if name == "CLAUDECODE" || name.starts_with("CLAUDE_CODE_") {
            command.env_remove(&key);
        }
    }
    for (key, value) in &call.envs {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("could not start {}", program.display()))?;
    if let Some(mut input) = child.stdin.take() {
        let text = call.stdin.clone().unwrap_or_default();
        std::thread::spawn(move || input.write_all(text.as_bytes()));
    }
    let stdout = Output::of(child.stdout.take());
    let stderr = Output::of(child.stderr.take());
    let started = Instant::now();
    let mut printed = 0;
    let mut quiet_since = Instant::now();
    let (ok, took) = loop {
        if let Some(status) = child.try_wait()? {
            break (status.success(), started.elapsed());
        }
        let now = stdout.len() + stderr.len();
        if now != printed {
            printed = now;
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() > IDLE_LIMIT && stderr.says(IDLE) {
            stop(&mut child);
            break (true, quiet_since - started);
        }
        if cancel.is_cancelled() {
            stop(&mut child);
            return Err(anyhow!("inference cancelled"));
        }
        if started.elapsed() > limit {
            stop(&mut child);
            return Err(anyhow!(
                "the agent did not finish in {} minutes",
                limit.as_secs() / 60
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok(Finished {
        ok,
        stdout: stdout.finish(),
        stderr: stderr.finish(),
        took,
    })
}

/// The first line that says what went wrong.
fn complaint(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let line = lines
        .iter()
        .find(|l| l.to_ascii_lowercase().contains("error"))
        .or(lines.last())
        .copied()
        .unwrap_or("the agent stopped without an answer");
    line.chars().take(300).collect()
}

fn git(folder: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Result<Vec<u8>> {
    let mut command = crate::process::command("git");
    command.arg("-C").arg(folder).args(args);
    command.env("GIT_TERMINAL_PROMPT", "0");
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().context("could not run git")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            error.trim().chars().take(300).collect::<String>()
        ));
    }
    Ok(output.stdout)
}

/// Copy a commit into an empty folder as a new repository with one commit.
/// The later history, which has the solution, is not there.
fn copy_commit(repo: &Path, commit: &str, folder: &Path, scratch: &Path) -> Result<()> {
    let index = scratch.join("index");
    let envs = [("GIT_INDEX_FILE", index.as_path())];
    git(repo, &["read-tree", commit], &envs)?;
    let prefix = format!("--prefix={}/", folder.to_string_lossy().replace('\\', "/"));
    git(repo, &["checkout-index", "-a", "-f", &prefix], &envs)?;
    git(folder, &["init", "-q"], &[])?;
    for (key, value) in [
        ("user.name", "palinex"),
        ("user.email", "palinex@localhost"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(folder, &["config", key, value], &[])?;
    }
    git(folder, &["add", "-A"], &[])?;
    git(
        folder,
        &["commit", "-q", "--allow-empty", "-m", "start"],
        &[],
    )?;
    Ok(())
}

/// What the agent changed, without tests and generated files. The real tests
/// are added later, so a changed test cannot help.
fn changes(folder: &Path) -> Result<String> {
    git(folder, &["add", "-A"], &[])?;
    let diff = git(folder, &["diff", "--cached", "--no-color", "HEAD"], &[])?;
    let diff = String::from_utf8_lossy(&diff).to_string();
    Ok(split_diff_sections(&diff)
        .into_iter()
        .filter(|(path, _)| !is_test_path(path) && !is_lock_or_generated(path))
        .filter(|(path, _)| !matches!(path.as_str(), "AGENTS.md" | "CLAUDE.md" | "GEMINI.md"))
        .map(|(_, section)| section)
        .collect::<Vec<_>>()
        .join(""))
}

/// The program that a test command starts, such as `cargo` or `uv`.
fn test_program(verify_cmd: &str) -> String {
    verify_cmd
        .rsplit("&&")
        .next()
        .unwrap_or(verify_cmd)
        .split_whitespace()
        .find(|word| !word.contains('='))
        .unwrap_or("python")
        .trim_matches(|c| c == '"' || c == '\'')
        .to_string()
}

fn solve(
    harness: Harness,
    model: &str,
    request: &ArenaRequest,
    task: &BenchmarkTaskFull,
    cancel: &CancellationToken,
) -> Result<ArenaResponse> {
    let program = harness
        .find()
        .ok_or_else(|| anyhow!("{} is not installed", harness.name()))?;
    let work = Folder::new("work")?;
    let out = Folder::new("out")?;
    let spec: Value = serde_json::from_str(&task.verification_spec_json).unwrap_or(Value::Null);
    let is_repo = task.verification_type == "git_patch_test";
    let is_python = task.verification_type == "python_exec";

    let mut test_with = "python".to_string();
    let prompt = if is_repo {
        let text = |key: &str| spec[key].as_str().unwrap_or("").trim().to_string();
        let (repo, commit, check) = (text("repo_path"), text("base_commit"), text("verify_cmd"));
        copy_commit(Path::new(&repo), &commit, &work.0, &out.0)?;
        test_with = test_program(&check);
        format!(
            "{}\n\nMake this change in the repository in the current folder. Do not change the tests. You can check your work with: {check}",
            task.prompt
        )
    } else {
        let file = if is_python {
            "solution.py"
        } else {
            "answer.txt"
        };
        format!(
            "{}\n\nDo not only reply with the answer: save it as {file} in the current folder. Work only in this folder.{}",
            request.prompt,
            if is_python { " You can run Python to check your work. Stop when the file is complete." } else { "" }
        )
    };
    if let Some(context) = request.system_context.as_deref() {
        std::fs::write(work.0.join(harness.context_file()), context)?;
    }

    let call = call(harness, model, &prompt, &test_with, &out.0);
    let done = run(&program, &call, &work.0, TIME_LIMIT, cancel)?;
    let report = read_report(harness, &done.stdout, &out.0);

    let saved = if is_repo {
        changes(&work.0)?
    } else if is_python {
        std::fs::read_to_string(work.0.join("solution.py")).unwrap_or_default()
    } else {
        std::fs::read_to_string(work.0.join("answer.txt")).unwrap_or_default()
    };
    let answer = match (saved.trim().is_empty(), is_python) {
        (false, true) => format!("```python\n{saved}\n```"),
        (false, false) => saved,
        // Some agents answer in the chat and save nothing.
        (true, _) => report.text.clone(),
    };
    if answer.trim().is_empty() || (saved_nothing(&answer, &report) && !done.ok) {
        let reason = report.error.unwrap_or_else(|| complaint(&done.stderr));
        return Err(anyhow!("{}: {reason}", harness.name()));
    }
    Ok(ArenaResponse {
        cost_usd: list_price(model, &report),
        input_tokens: report.input + report.cache_read + report.cache_write,
        output_tokens: report.output,
        latency_ms: done.took.as_millis() as i64,
        model: request.model.clone(),
        response_text: answer,
    })
}

fn saved_nothing(answer: &str, report: &Report) -> bool {
    answer == report.text
}

/// Run one task. The caller has checked that the user allows local programs.
pub async fn generate(
    request: ArenaRequest,
    task: BenchmarkTaskFull,
    cancel: &CancellationToken,
) -> Result<ArenaResponse> {
    static SLOTS: Semaphore = Semaphore::const_new(AT_ONCE);
    let (harness, model) = Harness::parse(&request.model)
        .map(|(h, m)| (h, m.to_string()))
        .ok_or_else(|| anyhow!("unknown coding agent in '{}'", request.model))?;
    let _slot = tokio::select! {
        _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
        slot = SLOTS.acquire() => slot?,
    };
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || solve(harness, &model, &request, &task, &cancel)).await?
}

/// A guess for the spend limit, before anything is known.
pub fn estimate_cost_usd(model: &str) -> Option<f64> {
    let (_, name) = Harness::parse(model)?;
    let typical = Report {
        input: 10_000,
        output: 6_000,
        cache_read: 60_000,
        cache_write: 10_000,
        ..Default::default()
    };
    list_price(name, &typical)
        .filter(|c| *c > 0.0)
        .or(Some(0.1))
}

#[derive(Debug, Clone, Serialize)]
pub struct HarnessModel {
    /// `agent:model`
    pub id: String,
    /// Sessions in the index in the last 90 days.
    pub sessions: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HarnessInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub models: Vec<HarnessModel>,
}

/// Only these can list their models. The list takes seconds.
fn lists_models(harness: Harness) -> bool {
    matches!(harness, Harness::Antigravity | Harness::OpenCode)
}

/// The models that an agent lists itself. Ask once and keep the answer.
fn listed_models(harness: Harness) -> Vec<String> {
    static LISTS: OnceLock<Mutex<HashMap<Harness, Vec<String>>>> = OnceLock::new();
    if !lists_models(harness) {
        return Vec::new();
    }
    let lists = LISTS.get_or_init(Default::default);
    if let Some(list) = lists.lock().unwrap().get(&harness) {
        return list.clone();
    }
    let ask = || -> Result<Vec<String>> {
        let program = harness.find().context("not installed")?;
        let call = Call {
            args: vec!["models".to_string()],
            envs: Vec::new(),
            stdin: None,
        };
        let limit = Duration::from_secs(30);
        let done = run(
            &program,
            &call,
            &std::env::temp_dir(),
            limit,
            &CancellationToken::new(),
        )?;
        Ok(done
            .stdout
            .lines()
            .filter_map(|line| line.split('\t').next())
            .map(|name| name.trim().to_string())
            .filter(|name| Harness::parse(&format!("{}:{name}", harness.id())).is_some())
            .filter(|name| name.contains(['-', '/']))
            .collect())
    };
    let list = ask().unwrap_or_default();
    if !list.is_empty() {
        lists.lock().unwrap().insert(harness, list.clone());
    }
    list
}

/// Models that the user had in this agent lately, most used first.
fn used_models(conn: &Connection, harness: Harness) -> Vec<(String, i64)> {
    let since = (chrono::Utc::now() - chrono::Duration::days(90)).to_rfc3339();
    let ask = || -> Result<Vec<(String, i64)>> {
        let mut query = conn.prepare(
            "SELECT m.model, COUNT(DISTINCT s.id) AS n
             FROM model_usage m JOIN sessions s ON s.id = m.session_id
             WHERE s.source_name = ?1 AND s.started_at >= ?2
             GROUP BY m.model ORDER BY n DESC LIMIT 12",
        )?;
        let rows = query.query_map([harness.source(), &since], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    ask().unwrap_or_default()
}

/// Agents on this computer, each with the models to offer. `quick` leaves out
/// the agents that take seconds to answer.
pub fn installed(used: &HashMap<Harness, Vec<(String, i64)>>, quick: bool) -> Vec<HarnessInfo> {
    let info = |harness: Harness| HarnessInfo {
        id: harness.id(),
        name: harness.name(),
        models: offer(
            harness,
            used.get(&harness).cloned().unwrap_or_default(),
            listed_models(harness),
        ),
    };
    std::thread::scope(|scope| {
        let found: Vec<_> = Harness::ALL
            .into_iter()
            .filter(|h| !(quick && lists_models(*h)))
            .filter(|h| h.find().is_some())
            .map(|h| scope.spawn(move || info(h)))
            .collect();
        found
            .into_iter()
            .filter_map(|thread| thread.join().ok())
            .filter(|info| !info.models.is_empty())
            .collect()
    })
}

pub fn used_by_all(conn: &Connection) -> HashMap<Harness, Vec<(String, i64)>> {
    Harness::ALL
        .into_iter()
        .map(|h| (h, used_models(conn, h)))
        .collect()
}

/// Used models first. When an agent lists its models, only those can run, and
/// the list has the full name of a model that the index knows by a short one.
fn offer(harness: Harness, used: Vec<(String, i64)>, listed: Vec<String>) -> Vec<HarnessModel> {
    let mut found: Vec<(String, i64)> = Vec::new();
    let mut add = |name: String, sessions: i64| {
        if Harness::parse(&format!("{}:{name}", harness.id())).is_some()
            && !found.iter().any(|(have, _)| *have == name)
        {
            found.push((name, sessions));
        }
    };
    for (name, sessions) in used {
        if name.starts_with('<') || name == "unknown" {
            continue;
        }
        if listed.is_empty() {
            add(name, sessions);
        } else if let Some(full) = listed
            .iter()
            .find(|l| **l == name || l.ends_with(&format!("/{name}")))
        {
            add(full.clone(), sessions);
        }
    }
    if harness == Harness::ClaudeCode {
        for name in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
            add(name.to_string(), 0);
        }
    }
    for name in listed {
        add(name, 0);
    }
    found
        .into_iter()
        .map(|(name, sessions)| HarnessModel {
            id: format!("{}:{name}", harness.id()),
            sessions,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_name_selects_the_agent() {
        assert_eq!(
            Harness::parse("claude-code:claude-opus-5-5"),
            Some((Harness::ClaudeCode, "claude-opus-5-5"))
        );
        assert_eq!(
            Harness::parse("opencode:fireworks-ai/accounts/fireworks/models/glm-5p3"),
            Some((
                Harness::OpenCode,
                "fireworks-ai/accounts/fireworks/models/glm-5p3"
            ))
        );
        for other in [
            "auto",
            "deepseek/deepseek-chat:free",
            "codex:",
            "codex:--yolo",
            "codex:a b",
            "codex:a&b",
        ] {
            assert_eq!(Harness::parse(other), None, "{other}");
        }
    }

    #[test]
    fn reports_of_all_agents_are_read() {
        let none = Path::new("no-such-folder");
        let claude = read_report(
            Harness::ClaudeCode,
            r#"{"is_error":false,"result":"done","total_cost_usd":0.25,"usage":{"input_tokens":4,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"output_tokens":7}}"#,
            none,
        );
        assert_eq!((claude.text.as_str(), claude.cost), ("done", Some(0.25)));
        assert_eq!((claude.input, claude.cache_read, claude.output), (4, 20, 7));

        let codex = read_report(
            Harness::Codex,
            "{\"type\":\"turn.started\"}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":100,\"cached_input_tokens\":60,\"output_tokens\":5}}",
            none,
        );
        assert_eq!(
            (codex.text.as_str(), codex.input, codex.cache_read),
            ("ok", 40, 60)
        );
        let failed = read_report(
            Harness::Codex,
            "{\"type\":\"turn.failed\",\"error\":{\"message\":\"spend limit\"}}",
            none,
        );
        assert_eq!(failed.error.as_deref(), Some("spend limit"));

        let agy = read_report(
            Harness::Antigravity,
            r#"{"event":"init"}
{"event":"step_update","step_update":{"step_index":1,"text_delta":"thinking"}}
{"event":"step_update","step_update":{"step_index":3,"text_delta":"h","usage":{"input_tokens":9,"output_tokens":3,"cache_read_tokens":8}}}
{"event":"step_update","step_update":{"step_index":3,"text_delta":"i"}}
{"event":"result","result":{"status":"SUCCESS","usage":{"input_tokens":9}}}"#,
            none,
        );
        assert_eq!((agy.text.as_str(), agy.input, agy.error), ("hi", 9, None));

        let opencode = read_report(
            Harness::OpenCode,
            "{\"type\":\"step_finish\",\"part\":{\"cost\":0.1,\"tokens\":{\"input\":1,\"output\":2,\"reasoning\":3,\"cache\":{\"read\":4,\"write\":0}}}}\n{\"type\":\"step_finish\",\"part\":{\"cost\":0.2,\"tokens\":{\"input\":1,\"output\":2,\"reasoning\":0,\"cache\":{\"read\":4,\"write\":0}}}}",
            none,
        );
        assert!((opencode.cost.unwrap() - 0.3).abs() < 1e-9);
        assert_eq!((opencode.output, opencode.cache_read), (7, 8));
    }

    #[test]
    fn offers_used_models_that_the_agent_can_run() {
        let names = |models: Vec<HarnessModel>| -> Vec<String> {
            models.into_iter().map(|m| m.id).collect()
        };
        let used = vec![("glm".to_string(), 9), ("gone".to_string(), 5)];
        let listed = vec!["a/other".to_string(), "b/glm".to_string()];
        assert_eq!(
            names(offer(Harness::OpenCode, used, listed)),
            ["opencode:b/glm", "opencode:a/other"]
        );
        let used = vec![("<synthetic>".to_string(), 9), ("gpt-6".to_string(), 1)];
        assert_eq!(
            names(offer(Harness::Codex, used, Vec::new())),
            ["codex:gpt-6"]
        );
    }

    #[test]
    fn a_repository_is_copied_without_its_future() {
        let repo = Folder::new("test-repo").unwrap();
        let put = |name: &str, text: &str| std::fs::write(repo.0.join(name), text).unwrap();
        let commit = |text: &str| {
            git(&repo.0, &["add", "-A"], &[]).unwrap();
            let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c"];
            let mut args = who.to_vec();
            args.extend(["commit.gpgsign=false", "commit", "-q", "-m", text]);
            git(&repo.0, &args, &[]).unwrap();
        };
        git(&repo.0, &["init", "-q"], &[]).unwrap();
        put("app.py", "x = 1\n");
        commit("before");
        put("app.py", "x = 2\n");
        commit("the secret fix");

        let (work, scratch) = (Folder::new("w").unwrap(), Folder::new("s").unwrap());
        copy_commit(&repo.0, "HEAD~1", &work.0, &scratch.0).unwrap();
        let read = || std::fs::read_to_string(work.0.join("app.py")).unwrap();
        assert_eq!(read().trim(), "x = 1");
        let log = git(&work.0, &["log", "--all", "--format=%s"], &[]).unwrap();
        assert_eq!(String::from_utf8_lossy(&log).trim(), "start");

        std::fs::write(work.0.join("app.py"), "x = 3\n").unwrap();
        std::fs::write(work.0.join("test_app.py"), "cheat\n").unwrap();
        let diff = changes(&work.0).unwrap();
        assert!(diff.contains("+x = 3") && !diff.contains("cheat"), "{diff}");
        // The real repository is as it was.
        assert_eq!(
            git(&repo.0, &["status", "--porcelain"], &[]).unwrap(),
            b"".to_vec()
        );
    }

    #[test]
    fn an_agent_that_is_done_but_does_not_end_is_stopped() {
        let (program, args) = if cfg!(windows) {
            let line = format!("echo {IDLE} 1 task 1>&2& ping -n 60 127.0.0.1 >nul");
            ("cmd.exe", vec!["/c".to_string(), line])
        } else {
            let line = format!("echo '{IDLE} 1 task' >&2; sleep 60");
            ("/bin/sh", vec!["-c".to_string(), line])
        };
        let call = Call {
            args,
            envs: Vec::new(),
            stdin: None,
        };
        let done = run(
            Path::new(program),
            &call,
            &std::env::temp_dir(),
            Duration::from_secs(50),
            &CancellationToken::new(),
        )
        .unwrap();
        // The idle time is not time that the agent needed.
        assert!(done.ok && done.took < Duration::from_secs(5));
    }

    /// The program ends at once, but its helper runs on with the same output.
    #[test]
    fn a_helper_that_stays_does_not_block_the_run() {
        let (program, args) = if cfg!(windows) {
            let line = "echo done& start /b ping -n 15 127.0.0.1";
            ("cmd.exe", vec!["/c", line])
        } else {
            ("/bin/sh", vec!["-c", "echo done; sleep 15 &"])
        };
        let call = Call {
            args: args.into_iter().map(str::to_string).collect(),
            envs: Vec::new(),
            stdin: None,
        };
        let started = Instant::now();
        let done = run(
            Path::new(program),
            &call,
            &std::env::temp_dir(),
            Duration::from_secs(60),
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(
            done.ok && done.stdout.starts_with("done"),
            "{}",
            done.stdout
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_test_program_is_found_in_a_command() {
        assert_eq!(test_program("cargo test --all"), "cargo");
        assert_eq!(test_program("cd sub && uv run pytest -q"), "uv");
        assert_eq!(test_program("CI=1 npm test"), "npm");
    }
}
