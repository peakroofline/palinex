//! `palinex init`: show what is known about the current project and how to
//! connect coding agents to it. Changes nothing without `--write`, and then
//! only a marked block in `AGENTS.md`.

use std::path::Path;

use anyhow::{anyhow, Result};
use serde::Serialize;

use super::{has_flag, prepare_project, resolve_project_scope};
use crate::analytics::SourceStatus;
use crate::context_retrieval::{assemble_task_handoff, AssembledHandoff, ContextQuery};
use crate::database::Database;

const BLOCK_START: &str = "<!-- palinex:start -->";
const BLOCK_END: &str = "<!-- palinex:end -->";

/// The command that connects one coding agent to `palinex mcp`.
#[derive(Debug, Clone, Serialize)]
pub struct AgentCommand {
    /// Name of the agent in the `sources` table.
    pub source: &'static str,
    pub agent: String,
    pub command: String,
}

/// An AppImage runs from a folder that exists only while it runs, so its own
/// file counts.
pub(crate) fn program() -> std::io::Result<std::path::PathBuf> {
    match std::env::var_os("APPIMAGE").filter(|path| !path.is_empty()) {
        Some(file) => Ok(file.into()),
        None => std::env::current_exe(),
    }
}

/// These name this program by its full path, because a downloaded binary is
/// usually not on the PATH and has another file name.
pub fn agent_commands() -> Vec<AgentCommand> {
    let program = program()
        .map(|path| format!("\"{}\"", path.display()))
        .unwrap_or_else(|_| "palinex".to_string());
    [
        ("claude_code", "Claude Code", "claude"),
        ("codex_cli", "Codex", "codex"),
    ]
    .into_iter()
    .map(|(source, agent, cli)| AgentCommand {
        source,
        agent: agent.to_string(),
        command: format!("{cli} mcp add palinex -- {program} mcp"),
    })
    .collect()
}

/// The commands for this computer. An agent that was found in WSL needs one to
/// run there. It starts this same program, so there is one history.
pub fn agent_commands_for(sources: &[SourceStatus]) -> Vec<AgentCommand> {
    let program = program()
        .ok()
        .and_then(|path| crate::wsl::linux_path(&path.to_string_lossy()));
    let mut commands = Vec::new();
    for native in agent_commands() {
        let folders = sources
            .iter()
            .find(|s| s.name == native.source && s.detected)
            .map(|s| s.root_path.as_str())
            .unwrap_or_default();
        let mut distros: Vec<_> = folders.lines().map(crate::wsl::distro_of).collect();
        distros.dedup();
        if distros.is_empty() {
            distros.push(None);
        }
        for distro in distros {
            match (distro, &program) {
                (None, _) => commands.push(native.clone()),
                (Some(distro), Some(program)) => commands.push(AgentCommand {
                    agent: format!("{} in {distro}", native.agent),
                    command: native.command.split_once('"').map_or_else(
                        || native.command.clone(),
                        |(start, _)| format!("{start}\"{program}\" mcp"),
                    ),
                    ..native.clone()
                }),
                _ => {}
            }
        }
    }
    commands
}

fn print_agent_commands() {
    println!("Connect your agent (run one in the project folder, then restart the agent):");
    for AgentCommand { agent, command, .. } in agent_commands() {
        println!("  {agent:<12} {command}");
    }
    println!("  Keep this program where it is. If you move it, connect the agent again.");
    println!("  Other        command: this program, argument: `mcp`, transport: stdio\n");
}

/// Short, shareable instructions: stable facts only, no local paths.
fn instruction_block(handoff: &AssembledHandoff) -> String {
    let entries = |kind: &str| {
        handoff
            .sections
            .iter()
            .flat_map(|s| s.entries.iter())
            .filter(|e| e.item_kind == kind)
            .map(|e| e.text.clone())
            .collect::<Vec<_>>()
    };
    let mut lines = vec![BLOCK_START.to_string(), "## Recorded workflow".to_string()];
    lines.push(String::new());
    if entries("environment_prerequisite")
        .iter()
        .any(|t| t.to_ascii_lowercase().contains("vcvars"))
    {
        lines.push(
            "- On Windows, build inside the Visual Studio x64 environment (`vcvars64.bat`)."
                .to_string(),
        );
    }
    for text in entries("verified_command") {
        if let Some(command) = text.split('`').nth(1) {
            lines.push(format!("- Verify with `{command}`."));
        }
    }
    lines.push("- At the start of a task, call `palinex_context` if it is available.".to_string());
    lines.push(BLOCK_END.to_string());
    lines.join("\n")
}

/// Replace the marked block, or append it. Everything else is kept.
fn merge_block(existing: &str, block: &str) -> String {
    if let (Some(start), Some(end)) = (existing.find(BLOCK_START), existing.find(BLOCK_END)) {
        if start < end {
            return format!(
                "{}{block}{}",
                &existing[..start],
                &existing[end + BLOCK_END.len()..]
            );
        }
    }
    if existing.trim().is_empty() {
        return format!("{block}\n");
    }
    format!("{}\n\n{block}\n", existing.trim_end())
}

pub fn run_init(args: &[String]) -> Result<()> {
    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    crate::sources::apply_filter(&conn, true)?;
    let explicit = super::parse_project_id(args)?;
    let Some(project_id) = resolve_project_scope(&conn, explicit)? else {
        let message = "No recorded sessions for this directory yet. Run `palinex scan`, then run `palinex init` again.";
        // Nothing can be written without recorded facts.
        if has_flag(args, "--write") {
            return Err(anyhow!(message));
        }
        println!("{message}\n");
        print_agent_commands();
        return Ok(());
    };
    let root = prepare_project(&conn, project_id)?
        .ok_or_else(|| anyhow!("The project has no recorded root directory."))?;
    let handoff = assemble_task_handoff(
        &conn,
        &ContextQuery {
            project_id,
            project_root: Some(root.clone()),
            ..ContextQuery::default()
        },
    )?;
    println!("{}", handoff.markdown);

    print_agent_commands();

    let block = instruction_block(&handoff);
    let path = root.join("AGENTS.md");
    if has_flag(args, "--write") {
        write_block(&path, &block)?;
        println!("Updated the marked Palinex block in {}.", path.display());
    } else {
        println!("Proposed block for {}:\n\n{block}\n", path.display());
        println!("Nothing was changed. Run `palinex init --write` to add it.");
    }
    Ok(())
}

fn write_block(path: &Path, block: &str) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        // Never overwrite a file that could not be read.
        Err(err) => return Err(err.into()),
    };
    std::fs::write(path, merge_block(&existing, block))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_added_once_and_user_text_is_kept() {
        let first = merge_block(
            "# Rules\nBe kind.\n",
            "<!-- palinex:start -->A<!-- palinex:end -->",
        );
        assert!(first.starts_with("# Rules\nBe kind.\n"));
        let second = merge_block(
            &format!("{first}After.\n"),
            "<!-- palinex:start -->B<!-- palinex:end -->",
        );
        assert!(second.contains("Be kind.") && second.contains("After."));
        assert!(second.contains(">B<") && !second.contains(">A<"));
        assert_eq!(second.matches(BLOCK_START).count(), 1);
    }
}
