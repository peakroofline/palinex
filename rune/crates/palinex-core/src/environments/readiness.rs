use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::{
    CandidateCommit, ChecklistItem, ChecklistStatus, ReadinessSummary,
    REQUIRED_RECONSTRUCTION_ITEMS,
};

pub const MANIFEST_FILES: &[(&str, Option<&str>)] = &[
    ("Cargo.toml", Some("Rust")),
    ("pyproject.toml", Some("Python")),
    ("requirements.txt", Some("Python")),
    ("setup.py", Some("Python")),
    ("setup.cfg", Some("Python")),
    ("package.json", Some("JavaScript/TypeScript")),
    ("go.mod", Some("Go")),
    ("pom.xml", Some("Java")),
    ("build.gradle", Some("Java/Kotlin")),
    ("build.gradle.kts", Some("Kotlin")),
    ("Gemfile", Some("Ruby")),
    ("composer.json", Some("PHP")),
    ("Makefile", None),
    ("CMakeLists.txt", Some("C/C++")),
    ("mix.exs", Some("Elixir")),
    ("pubspec.yaml", Some("Dart")),
    ("deno.json", Some("TypeScript")),
];

#[derive(Debug, Clone, Default)]
pub struct ChecklistSubject {
    pub source_session_id: Option<String>,
    pub repo_path: Option<String>,
    pub language: Option<String>,
    pub verify_cmd: Option<String>,
    pub base_commit: Option<String>,
    pub status: String,
    pub objective: Option<String>,
    pub session_title: Option<String>,
    pub started_at: Option<String>,
    pub test_commands: Vec<String>,
    pub test_runs: i64,
    pub test_failures: i64,
    pub fail_to_pass: i64,
    pub project_manifests: Vec<String>,
    pub verifier_path: Option<String>,
    pub fail_to_pass_verified: bool,
}

#[derive(Debug, Clone)]
pub struct ChecklistEvaluation {
    pub items: Vec<ChecklistItem>,
    pub summary: ReadinessSummary,
    pub suggested_base_commit: Option<String>,
}

fn is_git_repo(path: &Path) -> bool {
    path.join(".git").exists()
}

fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    if !is_git_repo(repo) {
        return None;
    }
    let output = crate::process::command("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn looks_like_sha(value: &str) -> bool {
    let len = value.len();
    (len == 40 || len == 64) && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Read-only probe: find the last commit before a session start timestamp.
pub fn probe_starting_commit(repo: &Path, started_at: Option<&str>) -> Option<String> {
    let started = started_at?.trim();
    if started.is_empty() || !is_git_repo(repo) {
        return None;
    }
    let before_arg = format!("--before={started}");
    let out = git_output(repo, &["log", &before_arg, "-n", "1", "--format=%H"])?;
    let first = out.lines().next()?.trim();
    if looks_like_sha(first) {
        Some(first.to_string())
    } else {
        None
    }
}

/// Cache for `git log --before` starting-commit probes, keyed by
/// `(repo_path, started_at_day)` so multiple sessions in the same repository
/// on the same UTC day share one subprocess spawn.
pub type StartingCommitCache = HashMap<(String, String), Option<String>>;

fn started_at_day(started_at: &str) -> String {
    let trimmed = started_at.trim();
    if trimmed.chars().count() > 10 {
        trimmed.chars().take(10).collect()
    } else {
        trimmed.to_string()
    }
}

/// Deduplicating wrapper around [`probe_starting_commit`]. Probes are keyed by
/// `(repo_path, started_at_day)`; a cached `None` is also reused so missing
/// commits do not trigger repeated `git log` spawns.
pub fn probe_starting_commit_cached(
    repo: &Path,
    started_at: Option<&str>,
    cache: &mut StartingCommitCache,
) -> Option<String> {
    let started = started_at.map(str::trim).filter(|s| !s.is_empty())?;
    let key = (repo.display().to_string(), started_at_day(started));
    if let Some(cached) = cache.get(&key) {
        return cached.clone();
    }
    let probe = probe_starting_commit(repo, Some(started));
    cache.insert(key, probe.clone());
    probe
}

/// Read-only probe: verify that a commit object exists in the repository.
pub fn commit_exists(repo: &Path, commit: &str) -> bool {
    let commit = commit.trim();
    if commit.is_empty() || !is_git_repo(repo) {
        return false;
    }
    let spec = format!("{commit}^{{commit}}");
    crate::process::command("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-e", &spec])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn parse_log_lines(output: &str, label: &str, out: &mut Vec<CandidateCommit>) {
    for line in output.lines() {
        let mut parts = line.splitn(3, '\t');
        let sha = parts.next().unwrap_or("").trim();
        if !looks_like_sha(sha) {
            continue;
        }
        let committed_at = parts
            .next()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let subject = parts
            .next()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if out.iter().any(|c| c.sha == sha) {
            continue;
        }
        out.push(CandidateCommit {
            sha: sha.to_string(),
            committed_at,
            subject,
            label: label.to_string(),
        });
    }
}

/// Read-only probe: gather candidate commits around the historical session.
pub fn probe_candidate_commits(
    repo: &Path,
    started_at: Option<&str>,
    ended_at: Option<&str>,
) -> Vec<CandidateCommit> {
    let mut out = Vec::new();
    if !is_git_repo(repo) {
        return out;
    }
    if let Some(start) = started_at.map(str::trim).filter(|s| !s.is_empty()) {
        let before = format!("--before={start}");
        if let Some(text) = git_output(
            repo,
            &["log", &before, "-n", "1", "--format=%H%x09%cI%x09%s"],
        ) {
            parse_log_lines(&text, "before_session_start", &mut out);
        }
    }
    if let Some(text) = git_output(repo, &["log", "-n", "1", "--format=%H%x09%cI%x09%s"]) {
        parse_log_lines(&text, "repository_head", &mut out);
    }
    if let Some(start) = started_at.map(str::trim).filter(|s| !s.is_empty()) {
        let since = format!("--since={start}");
        let mut args = vec!["log", &since, "-n", "5", "--format=%H%x09%cI%x09%s"];
        let until;
        if let Some(end) = ended_at.map(str::trim).filter(|s| !s.is_empty()) {
            until = format!("--until={end}");
            args.push(&until);
        }
        if let Some(text) = git_output(repo, &args) {
            parse_log_lines(&text, "session_window", &mut out);
        }
    }
    out
}

pub fn parse_project_manifests(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    if let Ok(list) = serde_json::from_str::<Vec<String>>(raw) {
        return list
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    Vec::new()
}

pub fn scan_repo_manifests(repo: Option<&Path>) -> Vec<String> {
    let Some(repo) = repo else {
        return Vec::new();
    };
    if !repo.exists() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (file, _) in MANIFEST_FILES {
        if repo.join(file).exists() {
            found.push((*file).to_string());
        }
    }
    found
}

fn language_from_manifests(manifests: &[String]) -> Option<String> {
    for (file, lang) in MANIFEST_FILES {
        if let Some(lang) = lang {
            if manifests.iter().any(|m| m == file) {
                return Some((*lang).to_string());
            }
        }
    }
    None
}

fn language_from_extension(path: &str) -> Option<&'static str> {
    let lower = path.to_lowercase();
    let ext = lower.rsplit('.').next()?;
    match ext {
        "rs" => Some("Rust"),
        "py" | "pyi" => Some("Python"),
        "ts" | "tsx" => Some("TypeScript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("JavaScript"),
        "go" => Some("Go"),
        "java" => Some("Java"),
        "kt" | "kts" => Some("Kotlin"),
        "cs" => Some("C#"),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => Some("C++"),
        "c" | "h" => Some("C"),
        "rb" => Some("Ruby"),
        "php" => Some("PHP"),
        "swift" => Some("Swift"),
        "scala" => Some("Scala"),
        "sh" | "bash" | "zsh" => Some("Shell"),
        "lua" => Some("Lua"),
        "sql" => Some("SQL"),
        "r" => Some("R"),
        _ => None,
    }
}

pub fn detect_language(
    repo_path: Option<&Path>,
    project_language: Option<&str>,
    edited_files: &[String],
) -> Option<String> {
    if let Some(lang) = project_language.map(str::trim).filter(|l| !l.is_empty()) {
        if !lang.eq_ignore_ascii_case("unknown") {
            return Some(lang.to_string());
        }
    }
    let manifests = scan_repo_manifests(repo_path);
    if let Some(lang) = language_from_manifests(&manifests) {
        return Some(lang);
    }
    let mut counts: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for path in edited_files {
        if let Some(lang) = language_from_extension(path) {
            *counts.entry(lang).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(lang, _)| lang.to_string())
}

/// Evaluate a readiness checklist, reusing cached `git log --before` probes
/// across subjects. The cache key is `(repo_path, started_at_day)`, so N
/// sessions in one repository on one day trigger at most one git probe.
pub fn evaluate_with_probe_cache(
    subject: &ChecklistSubject,
    probe_cache: &mut StartingCommitCache,
) -> ChecklistEvaluation {
    let repo_path: Option<PathBuf> = subject
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let repo_ref = repo_path.as_deref();
    let repo_exists = repo_ref.map(|p| p.exists()).unwrap_or(false);
    let git_repo = repo_ref.map(is_git_repo).unwrap_or(false);
    let suggested_base_commit = if git_repo {
        probe_starting_commit_cached(
            repo_ref.unwrap_or_else(|| Path::new("")),
            subject.started_at.as_deref(),
            probe_cache,
        )
    } else {
        None
    };
    evaluate_checklist(
        subject,
        repo_ref,
        repo_exists,
        git_repo,
        suggested_base_commit,
    )
}

pub fn evaluate(subject: &ChecklistSubject) -> ChecklistEvaluation {
    let repo_path: Option<PathBuf> = subject
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let repo_ref = repo_path.as_deref();
    let repo_exists = repo_ref.map(|p| p.exists()).unwrap_or(false);
    let git_repo = repo_ref.map(is_git_repo).unwrap_or(false);
    let suggested_base_commit = if git_repo {
        probe_starting_commit(
            repo_ref.unwrap_or_else(|| Path::new("")),
            subject.started_at.as_deref(),
        )
    } else {
        None
    };
    evaluate_checklist(
        subject,
        repo_ref,
        repo_exists,
        git_repo,
        suggested_base_commit,
    )
}

fn evaluate_checklist(
    subject: &ChecklistSubject,
    repo_ref: Option<&Path>,
    repo_exists: bool,
    git_repo: bool,
    suggested_base_commit: Option<String>,
) -> ChecklistEvaluation {
    let mut items = Vec::with_capacity(7);

    // 1. developer_objective
    let objective = subject
        .objective
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = subject
        .session_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let objective_item = if let Some(obj) = objective {
        ChecklistItem::new(
            "developer_objective",
            "Developer objective",
            ChecklistStatus::Available,
            format!(
                "Filtered human objective captured ({} characters).",
                obj.chars().count()
            ),
            subject
                .source_session_id
                .as_ref()
                .map(|sid| vec![format!("source_session:{sid}")])
                .unwrap_or_default(),
        )
    } else if let Some(title) = title {
        ChecklistItem::new(
            "developer_objective",
            "Developer objective",
            ChecklistStatus::Partial,
            format!("Only the session title is available ({} characters); no filtered human objective was found.", title.chars().count()),
            subject
                .source_session_id
                .as_ref()
                .map(|sid| vec![format!("source_session:{sid}")])
                .unwrap_or_default(),
        )
    } else {
        ChecklistItem::new(
            "developer_objective",
            "Developer objective",
            ChecklistStatus::Missing,
            "No filtered human objective or session title is available.",
            Vec::new(),
        )
    };
    items.push(objective_item);

    // 2. repository_available
    let repo_item = if git_repo {
        ChecklistItem::new(
            "repository_available",
            "Repository available",
            ChecklistStatus::Available,
            format!(
                "Local git repository found at {}.",
                repo_ref
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ),
            repo_ref
                .map(|p| vec![p.display().to_string()])
                .unwrap_or_default(),
        )
    } else if repo_exists {
        ChecklistItem::new(
            "repository_available",
            "Repository available",
            ChecklistStatus::Partial,
            "Workspace path exists but no .git directory was found.",
            repo_ref
                .map(|p| vec![p.display().to_string()])
                .unwrap_or_default(),
        )
    } else {
        ChecklistItem::new(
            "repository_available",
            "Repository available",
            ChecklistStatus::Missing,
            "No local repository path is available for this candidate.",
            Vec::new(),
        )
    };
    items.push(repo_item);

    // 3. programming_language
    let language_item = match subject
        .language
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("unknown"))
    {
        Some(lang) => ChecklistItem::new(
            "programming_language",
            "Programming language",
            ChecklistStatus::Available,
            format!("Language: {lang}."),
            vec![lang.to_string()],
        ),
        None => ChecklistItem::new(
            "programming_language",
            "Programming language",
            ChecklistStatus::Missing,
            "No programming language detected from project metadata, manifests or edited files.",
            Vec::new(),
        ),
    };
    items.push(language_item);

    // 4. historical_test_evidence
    let unique_commands: Vec<String> = {
        let mut seen = std::collections::BTreeSet::new();
        subject
            .test_commands
            .iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty() && seen.insert(c.clone()))
            .take(5)
            .collect()
    };
    let test_item = if subject.test_runs > 0 {
        ChecklistItem::new(
            "historical_test_evidence",
            "Historical test evidence",
            ChecklistStatus::Available,
            format!(
                "{} deterministic test run(s), {} failure(s) and {} fail-to-pass transition(s) recorded.",
                subject.test_runs, subject.test_failures, subject.fail_to_pass
            ),
            unique_commands,
        )
    } else {
        ChecklistItem::new(
            "historical_test_evidence",
            "Historical test evidence",
            ChecklistStatus::Missing,
            "No deterministic test command recorded in the source session.",
            Vec::new(),
        )
    };
    items.push(test_item);

    // 5. starting_commit
    let configured_base = subject
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let starting_commit_item = if let Some(base) = configured_base {
        if git_repo && commit_exists(repo_ref.unwrap(), base) {
            ChecklistItem::new(
                "starting_commit",
                "Starting commit",
                ChecklistStatus::Available,
                format!(
                    "Configured base commit {} exists in the repository.",
                    &base[..base.len().min(12)]
                ),
                vec![base.to_string()],
            )
        } else if git_repo {
            ChecklistItem::new(
                "starting_commit",
                "Starting commit",
                ChecklistStatus::Missing,
                format!(
                    "Configured base commit {} does not exist in the local repository.",
                    &base[..base.len().min(12)]
                ),
                Vec::new(),
            )
        } else {
            ChecklistItem::new(
                "starting_commit",
                "Starting commit",
                ChecklistStatus::Missing,
                "Base commit cannot be verified without a local git repository.",
                Vec::new(),
            )
        }
    } else if let Some(ref suggested) = suggested_base_commit {
        ChecklistItem::new(
            "starting_commit",
            "Starting commit",
            ChecklistStatus::Available,
            format!(
                "Recovered commit before session start: {}.",
                &suggested[..suggested.len().min(12)]
            ),
            vec![suggested.clone()],
        )
    } else if git_repo
        && subject
            .started_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        ChecklistItem::new(
            "starting_commit",
            "Starting commit",
            ChecklistStatus::Missing,
            "Session start timestamp is unavailable; cannot recover a starting commit.",
            Vec::new(),
        )
    } else if git_repo {
        ChecklistItem::new(
            "starting_commit",
            "Starting commit",
            ChecklistStatus::Missing,
            "No commit was found before the recorded session start time.",
            Vec::new(),
        )
    } else {
        ChecklistItem::new(
            "starting_commit",
            "Starting commit",
            ChecklistStatus::Missing,
            "No local git repository is available to recover a starting commit.",
            Vec::new(),
        )
    };
    items.push(starting_commit_item);

    // 6. dependency_specification
    let disk_manifests = scan_repo_manifests(repo_ref);
    let dependency_item = if !disk_manifests.is_empty() {
        ChecklistItem::new(
            "dependency_specification",
            "Dependency specification",
            ChecklistStatus::Available,
            format!(
                "Dependency/build manifests found: {}.",
                disk_manifests.join(", ")
            ),
            disk_manifests,
        )
    } else if !subject.project_manifests.is_empty() {
        ChecklistItem::new(
            "dependency_specification",
            "Dependency specification",
            ChecklistStatus::Partial,
            format!(
                "Project manifest metadata exists ({}) but files were not found at repo_path.",
                subject.project_manifests.join(", ")
            ),
            subject.project_manifests.clone(),
        )
    } else {
        ChecklistItem::new(
            "dependency_specification",
            "Dependency specification",
            ChecklistStatus::Missing,
            "No dependency or build manifest found.",
            Vec::new(),
        )
    };
    items.push(dependency_item);

    // 7. independent_verifier
    let status = subject.status.trim().to_lowercase();
    let verifier_cmd = subject
        .verify_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verifier_item = if status == "verified" || subject.fail_to_pass_verified {
        ChecklistItem::new(
            "independent_verifier",
            "Independent verifier",
            ChecklistStatus::Available,
            if subject.fail_to_pass_verified {
                "Fail-before / pass-after execution proof verified in an isolated worktree."
                    .to_string()
            } else {
                "Environment is marked verified.".to_string()
            },
            subject
                .verifier_path
                .clone()
                .into_iter()
                .chain(verifier_cmd.map(|s| s.to_string()))
                .collect(),
        )
    } else if let Some(cmd) = verifier_cmd {
        ChecklistItem::new(
            "independent_verifier",
            "Independent verifier",
            ChecklistStatus::Partial,
            "Verification command is configured but has not been independently executed; historical test commands are evidence only.",
            vec![cmd.to_string()],
        )
    } else {
        ChecklistItem::new(
            "independent_verifier",
            "Independent verifier",
            ChecklistStatus::Missing,
            "No independent verifier has been executed.",
            Vec::new(),
        )
    };
    items.push(verifier_item);

    let available_count = items
        .iter()
        .filter(|i| i.status == ChecklistStatus::Available)
        .count() as i64;
    let partial_count = items
        .iter()
        .filter(|i| i.status == ChecklistStatus::Partial)
        .count() as i64;
    let missing_count = items
        .iter()
        .filter(|i| i.status == ChecklistStatus::Missing)
        .count() as i64;
    let reconstruction_ready = REQUIRED_RECONSTRUCTION_ITEMS.iter().all(|key| {
        items
            .iter()
            .find(|i| i.key == *key)
            .map(|i| i.status == ChecklistStatus::Available)
            .unwrap_or(false)
    });
    let independently_verified = status == "verified";
    let summary = ReadinessSummary {
        reconstruction_ready,
        independently_verified,
        available_count,
        partial_count,
        missing_count,
        suggested_base_commit: suggested_base_commit.clone(),
        required_items: REQUIRED_RECONSTRUCTION_ITEMS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };
    ChecklistEvaluation {
        items,
        summary,
        suggested_base_commit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_env_readiness_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("run git");
        assert!(status.success(), "git {:?} failed", args);
    }

    fn commit_with_date(dir: &Path, message: &str, date: &str) -> String {
        let file = format!("file_{}.txt", message.replace(' ', "_"));
        if let Some(parent) = dir.join(&file).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dir.join(&file), message).unwrap();
        run_git(dir, &["add", &file]);
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["commit", "-q", "-m", message])
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("commit");
        assert!(status.success());
        git_output(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn readiness_probes_temp_git_repo_and_produces_transparent_checklist() {
        let dir = temp_dir("checklist");
        // Initialize repo manually so commit dates are deterministic.
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        run_git(&dir, &["add", "Cargo.toml"]);
        let first = commit_with_date(&dir, "before session", "2026-01-01T10:00:00Z");
        let _second = commit_with_date(&dir, "after session", "2026-01-05T10:00:00Z");

        let recovered = probe_starting_commit(&dir, Some("2026-01-03T00:00:00Z")).unwrap();
        assert_eq!(recovered, first);
        assert!(commit_exists(&dir, &first));
        assert!(!commit_exists(&dir, &"0".repeat(40)));

        let commits = probe_candidate_commits(&dir, Some("2026-01-03T00:00:00Z"), None);
        assert!(commits
            .iter()
            .any(|c| c.sha == first && c.label == "before_session_start"));
        assert!(commits.iter().any(|c| c.label == "repository_head"));

        let subject = ChecklistSubject {
            source_session_id: Some("sess-fixture".to_string()),
            repo_path: Some(dir.display().to_string()),
            language: Some("Rust".to_string()),
            verify_cmd: Some("cargo test".to_string()),
            base_commit: None,
            status: "candidate".to_string(),
            objective: Some("Add a deterministic parser test".to_string()),
            session_title: Some("Fixture".to_string()),
            started_at: Some("2026-01-03T00:00:00Z".to_string()),
            test_commands: vec!["cargo test".to_string()],
            test_runs: 2,
            test_failures: 1,
            fail_to_pass: 1,
            project_manifests: vec!["Cargo.toml".to_string()],
            verifier_path: None,
            fail_to_pass_verified: false,
        };
        let eval = evaluate(&subject);
        let get = |key: &str| eval.items.iter().find(|i| i.key == key).unwrap();
        assert_eq!(
            get("developer_objective").status,
            ChecklistStatus::Available
        );
        assert_eq!(
            get("repository_available").status,
            ChecklistStatus::Available
        );
        assert_eq!(
            get("programming_language").status,
            ChecklistStatus::Available
        );
        assert_eq!(
            get("historical_test_evidence").status,
            ChecklistStatus::Available
        );
        assert_eq!(get("starting_commit").status, ChecklistStatus::Available);
        assert_eq!(
            get("dependency_specification").status,
            ChecklistStatus::Available
        );
        assert_eq!(get("independent_verifier").status, ChecklistStatus::Partial);
        assert!(eval.summary.reconstruction_ready);
        assert!(!eval.summary.independently_verified);
        assert_eq!(
            eval.summary.suggested_base_commit.as_deref(),
            Some(first.as_str())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn starting_commit_probe_cache_dedupes_by_repo_and_day() {
        let dir = temp_dir("probe_cache");
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        run_git(&dir, &["add", "Cargo.toml"]);
        let first = commit_with_date(&dir, "before session", "2026-01-01T10:00:00Z");
        let _second = commit_with_date(&dir, "after session", "2026-01-05T10:00:00Z");

        let mut cache = StartingCommitCache::new();
        let morning = probe_starting_commit_cached(&dir, Some("2026-01-03T08:00:00Z"), &mut cache);
        assert_eq!(morning.as_deref(), Some(first.as_str()));
        assert_eq!(cache.len(), 1);
        // Same repo and same day: served from cache, no new entry.
        let evening = probe_starting_commit_cached(&dir, Some("2026-01-03T23:59:59Z"), &mut cache);
        assert_eq!(evening, morning);
        assert_eq!(cache.len(), 1);
        // Different day: one new probe.
        let next_day = probe_starting_commit_cached(&dir, Some("2026-01-04T00:00:00Z"), &mut cache);
        assert_eq!(next_day.as_deref(), Some(first.as_str()));
        assert_eq!(cache.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
