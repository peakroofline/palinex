//! Command-line entry points for Palinex subcommands.
//!
//! All subcommands here are offline and read the existing indexed SQLite
//! database. None of them runs a full ingestion scan. Project freshness
//! checks always use the recorded project root path (resolved from the
//! `projects` table), never the process cwd.

pub mod clipboard;
pub mod init;
pub mod mcp;
pub mod recall;

use anyhow::{anyhow, bail, Result};
use rusqlite::Connection;
use serde_json::json;

use crate::context_retrieval::{assemble_task_handoff, ContextBudget, ContextQuery};
use crate::database::Database;
use crate::project_intel;
use crate::project_memory;
use crate::remediation::{self, RecommendationState};

/// Flags that consume the following argument as their value.
const VALUE_FLAGS: &[&str] = &[
    "--port",
    "--project-id",
    "--budget",
    "--task",
    "--session",
    "--dismiss",
    "--reactivate",
    "--limit",
];

pub fn flag_value(args: &[String], name: &str) -> Option<String> {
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

pub fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

pub fn subcommand_of(args: &[String]) -> Option<&str> {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if VALUE_FLAGS.iter().any(|flag| arg == flag) {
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

pub fn parse_project_id(args: &[String]) -> Result<Option<i64>> {
    match flag_value(args, "--project-id") {
        Some(raw) => raw
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| anyhow!("Invalid --project-id value: {raw}")),
        None => Ok(None),
    }
}

fn positional_after<'a>(args: &'a [String], subcommand: &str) -> Option<&'a str> {
    let mut found = false;
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if !found {
            if arg == subcommand {
                found = true;
            }
            continue;
        }
        if VALUE_FLAGS.iter().any(|flag| arg == flag) {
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

fn recent_projects_json(conn: &Connection) -> Result<Vec<serde_json::Value>> {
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
    let mut out = Vec::new();
    for row in rows {
        let (id, name, root_path) = row?;
        out.push(json!({ "id": id, "name": name, "root_path": root_path }));
    }
    Ok(out)
}

fn print_recent_projects(conn: &Connection) -> Result<()> {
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

/// Resolve the project scope for CLI commands. An explicit `--project-id`
/// always wins; otherwise the canonical project containing the cwd is used.
fn resolve_project_scope(conn: &Connection, explicit: Option<i64>) -> Result<Option<i64>> {
    match explicit {
        Some(id) => Ok(Some(id)),
        None => {
            let cwd = std::env::current_dir()?;
            project_intel::resolve_project_for_cwd(conn, &cwd)
        }
    }
}

/// Manifests whose change can make recorded commands stale.
const MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "package-lock.json",
    "pyproject.toml",
    "requirements.txt",
    "go.mod",
    "AGENTS.md",
    "CLAUDE.md",
];

/// Resolve the recorded project root and bring project memory up to date.
/// The refresh is skipped while neither the indexed evidence nor a manifest
/// has changed, for at most one hour.
pub(crate) fn prepare_project(
    conn: &Connection,
    project_id: i64,
) -> Result<Option<std::path::PathBuf>> {
    let root = project_intel::project_root_path(conn, project_id)?;
    let mut fingerprint =
        crate::prepared::evidence_fingerprint(conn, project_id, "s.project_id = ?1")?;
    fingerprint.push_str(&format!("|{}", chrono::Utc::now().timestamp() / 3600));
    for name in MANIFESTS {
        let modified = root
            .as_ref()
            .and_then(|r| std::fs::metadata(r.join(name)).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        fingerprint.push_str(&format!("|{modified}"));
    }
    crate::prepared::get_or_build(
        conn,
        &format!("memory_refresh:{project_id}"),
        &fingerprint,
        || project_memory::refresh_project_memory(conn, project_id, root.as_deref()).map(|_| true),
    )
    .ok();
    Ok(root)
}

pub fn run_status(args: &[String]) -> Result<()> {
    let explicit = parse_project_id(args)?;
    let json_output = has_flag(args, "--json");
    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    crate::sources::apply_filter(&conn, true)?;
    let cwd = std::env::current_dir()?;
    let project_id = resolve_project_scope(&conn, explicit)?;
    let Some(project_id) = project_id else {
        if json_output {
            let payload = json!({
                "project": serde_json::Value::Null,
                "cwd": cwd.to_string_lossy(),
                "recent_projects": recent_projects_json(&conn)?,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
            return Ok(());
        }
        println!(
            "No indexed project matches current directory: {}",
            cwd.display()
        );
        print_recent_projects(&conn)?;
        return Ok(());
    };
    match project_intel::get_project_intelligence(&conn, project_id)? {
        Some(intel) => {
            if json_output {
                println!("{}", serde_json::to_string_pretty(&intel)?);
            } else {
                println!("{}", intel.format_cli_summary().trim_end());
            }
        }
        None => {
            if json_output {
                let payload = json!({
                    "project": serde_json::Value::Null,
                    "error": format!("Project #{project_id} was not found in {}.", db.path.display()),
                    "recent_projects": recent_projects_json(&conn)?,
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
                return Ok(());
            }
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

pub fn run_resume(args: &[String]) -> Result<()> {
    let explicit = parse_project_id(args)?;
    let budget_raw = flag_value(args, "--budget").unwrap_or_else(|| "standard".to_string());
    let budget = ContextBudget::from_str_lossy(&budget_raw);
    let task = flag_value(args, "--task")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let session_id = flag_value(args, "--session")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let include_stale = has_flag(args, "--include-stale");
    let json_output = has_flag(args, "--json");
    let copy = has_flag(args, "--copy");

    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    crate::sources::apply_filter(&conn, true)?;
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

    // Freshness checks always use the recorded project root path, never the
    // process cwd (which may be a nested subdirectory or a worktree).
    let root = prepare_project(&conn, project_id)?;

    let query = ContextQuery {
        project_id,
        task,
        source_session_id: session_id,
        relevant_paths: Vec::new(),
        branch: None,
        budget,
        include_stale,
        project_root: root,
    };
    let handoff = assemble_task_handoff(&conn, &query)?;
    let markdown = handoff.markdown.clone();

    if copy {
        match clipboard::copy_to_clipboard(&markdown) {
            Ok(()) => eprintln!("Copied handoff markdown to the clipboard."),
            Err(err) => {
                eprintln!("Clipboard unavailable ({err}); printing the handoff to stdout instead.")
            }
        }
    }

    if json_output {
        println!("{}", serde_json::to_string_pretty(&handoff)?);
    } else if markdown.ends_with('\n') {
        print!("{markdown}");
    } else {
        println!("{markdown}");
    }
    Ok(())
}

pub fn run_doctor(args: &[String]) -> Result<()> {
    let explicit = parse_project_id(args)?;
    let all = has_flag(args, "--all");
    let json_output = has_flag(args, "--json");
    let dismiss = flag_value(args, "--dismiss")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let reactivate = flag_value(args, "--reactivate")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    crate::sources::apply_filter(&conn, true)?;
    let project_id = if all {
        None
    } else {
        resolve_project_scope(&conn, explicit).unwrap_or(None)
    };

    if let Some(id) = dismiss.as_deref() {
        match remediation::set_recommendation_state(&conn, id, RecommendationState::Dismissed)? {
            Some(rec) => {
                if json_output {
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                } else {
                    println!(
                        "Dismissed recommendation {} ({}).",
                        rec.recommendation_id,
                        rec.category.as_str()
                    );
                }
            }
            None => bail!("Recommendation '{id}' was not found."),
        }
        if reactivate.is_none() {
            return Ok(());
        }
    }
    if let Some(id) = reactivate.as_deref() {
        match remediation::set_recommendation_state(&conn, id, RecommendationState::Actionable)? {
            Some(rec) => {
                if json_output {
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                } else {
                    println!(
                        "Reactivated recommendation {} ({}).",
                        rec.recommendation_id,
                        rec.category.as_str()
                    );
                }
            }
            None => bail!("Recommendation '{id}' was not found."),
        }
        if dismiss.is_none() {
            return Ok(());
        }
    }

    let refreshed = remediation::refresh_recommendations(&conn, project_id)?;
    let recommendations = remediation::list_recommendations(&conn, project_id, false, 5)?;
    let diagnostics = project_intel::compute_config_diagnostics(&conn, project_id)?;

    if json_output {
        let payload = json!({
            "project_id": project_id,
            "remediation": {
                "generated_at": refreshed.generated_at,
                "summary": refreshed.summary,
                "recommendations": recommendations,
            },
            "diagnostics": diagnostics,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    if recommendations.is_empty() {
        println!("No actionable remediation findings detected.");
    } else {
        println!("Actionable findings ({} shown):", recommendations.len());
        for (idx, rec) in recommendations.iter().enumerate() {
            println!(
                "\n[{}] {} ({}, confidence {})",
                idx + 1,
                rec.category.as_str(),
                rec.state.as_str(),
                rec.confidence.as_str()
            );
            println!("Problem: {}", rec.problem_description);
            println!(
                "Evidence: {}",
                if rec.evidence_refs.is_empty() {
                    "none recorded".to_string()
                } else {
                    rec.evidence_refs.join(", ")
                }
            );
            println!("Proposed intervention: {}", rec.proposed_intervention);
            println!("Expected tradeoffs: {}", rec.expected_tradeoffs);
            println!("Verification: {}", rec.verification_method);
            println!("ID: {}", rec.recommendation_id);
        }
    }
    println!("\nConfiguration diagnostics\n");
    println!("{}", diagnostics.format_cli_report().trim_end());
    Ok(())
}

pub fn run_recall_cli(args: &[String]) -> Result<()> {
    let query = positional_after(args, "recall").ok_or_else(|| {
        anyhow!("Usage: palinex recall \"<query>\" [--project-id <id>] [--all] [--json]")
    })?;
    let query = query.trim();
    if query.is_empty() {
        bail!("Recall query must not be empty.");
    }
    let json_output = has_flag(args, "--json");
    let all = has_flag(args, "--all");
    let explicit = parse_project_id(args)?;
    let limit = flag_value(args, "--limit")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(5)
        .max(1);

    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    crate::sources::apply_filter(&conn, true)?;
    let project_id = if all {
        None
    } else if let Some(id) = explicit {
        Some(id)
    } else {
        match resolve_project_scope(&conn, None)? {
            Some(id) => Some(id),
            None => {
                eprintln!(
                    "No indexed project matches the current directory; searching across all projects."
                );
                None
            }
        }
    };

    if let Some(pid) = project_id {
        prepare_project(&conn, pid)?;
    }

    let response = recall::run_recall(&conn, project_id, query, limit)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        print!("{}", response.format_cli());
    }
    Ok(())
}
