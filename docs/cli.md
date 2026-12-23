# Command line

```bash
palinex                                         # Start the dashboard on 127.0.0.1:8472 (or 8473 to 8480) and read logs as they grow
palinex --no-scan                               # Skip the full scan at the start; new changes are still read
palinex --port <PORT>                           # Bind a specific loopback port
palinex --no-open                               # Start the server without opening the browser
palinex scan                                    # Run an incremental scan and exit; an open Palinex does the scan if there is one
palinex scan --wsl                              # On Windows: also start the WSL systems that are stopped, and read them
palinex status [--project-id <id>] [--json]     # Show canonical project intelligence for the current directory
palinex resume [--task "<desc>"] [--session <id>] [--budget compact|standard|detailed] [--copy] [--json]
                                                # Print a task-focused deterministic offline handoff brief
palinex recall "<query>" [--project-id <id>] [--all] [--limit <n>] [--json]
                                                # Recall historical fixes, commands and decisions offline
palinex doctor [--all] [--dismiss <id>] [--reactivate <id>] [--json]
                                                # Surface actionable configuration and workflow findings
palinex init [--write]                          # Show project knowledge and agent setup; --write adds a marked block to AGENTS.md
palinex mcp [--no-scan]                         # Local stdio MCP server (tools: palinex_context, palinex_recall)
palinex --help                                  # Show usage, flags and environment variables
palinex --version                               # Print the crate version
```

`palinex status`, `palinex resume`, `palinex recall` and `palinex doctor` default to the canonical project containing the current working directory, including nested subdirectories and Git worktrees. Use `--project-id <id>` to target another indexed project. `palinex doctor --all` produces a global report.

## Connect a coding agent over MCP

```bash
claude mcp add palinex -- palinex mcp    # Claude Code
codex mcp add palinex -- palinex mcp     # Codex
```

If `palinex` is not on your `PATH`, run `palinex init`. It prints these commands with the full path of the binary, also before the first scan.

The agent can call `palinex_context` at the start of a task and `palinex_recall` when a command fails. Answers come from the local index and cover only the project in the working directory. The text an agent receives becomes part of its conversation, so it reaches that agent's model provider. Secrets are redacted first, and general chat messages are not offered as project rules.
