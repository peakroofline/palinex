# Palinex

**See what your coding agents did, what they cost, and hand the work to the next one.**

```bash
palinex --demo                         # Explore with a self-contained synthetic workspace (no API key needed)
palinex                                # Scan local coding-agent history and launch dashboard on 127.0.0.1:8472
palinex status                         # Inspect canonical project intelligence for the current directory
palinex resume --task "Fix ..." --copy # Generate a task-focused offline handoff brief and copy to clipboard
palinex recall "MSVC linker error"     # Recover previously discovered commands, fixes, and decisions offline
palinex doctor                         # Surface actionable diagnostics with interventions and verification steps
palinex init                           # Show what is known about this project and how to connect your agent
palinex mcp                            # Local MCP server: agents fetch project context themselves
```

Palinex reads the session logs that coding agents already keep on your computer. It puts 11 agents into one searchable history, shows tokens and cost for each, and writes handoff briefs so a new agent can continue where the last one stopped.

It is a single Rust binary with a built-in dashboard and SQLite. Indexing, search, usage, handoffs and diagnostics work offline and need no API key.

## Quick Start

Requires [Rust](https://rustup.rs) 1.85 or later.

```bash
git clone https://github.com/peakroofline/palinex.git
cd palinex
cargo build --release
./target/release/palinex --demo   # synthetic data, nothing of yours is read
./target/release/palinex          # your own history, at http://127.0.0.1:8472
```

The first scan reads all logs and can take several minutes for a long history. Later scans read only what changed.

---

## Core Workflow

**Recover previous work → Diagnose failures → Extract a reproducible task → Evaluate an alternative → Continue development**

1. **Recover previous work** — Index local sessions from 11 coding agents into one schema, then inspect canonical project intelligence and generate an offline cross-agent handoff.
2. **Diagnose failures** — Surface truncation, repeated reads, verification friction, recurring blockers, and workflow inefficiencies from your own history.
3. **Extract a reproducible task** — Turn a historical session, commit, or synthetic specification into a deterministic benchmark task with an executable verification gate.
4. **Evaluate an alternative** — Compare models, context artifacts, and execution budgets in **Compare models** and inspect matched outcomes on your own tasks.
5. **Continue development** — Copy the generated handoff brief or apply reviewed context artifacts back into the repository.

---

## Measured Results & Reproducibility

### Experiment F — Does a handoff beat a handwritten notes file?

180 read-only runs: 9 "find the code that does this" tasks in 3 repositories (Rust, Python, JavaScript), 4 conditions, 5 repeats each. Every run used the same agent and model (Claude Code, `claude-haiku-5-5`) in random order. Tasks, answer keys and the handwritten notes were fixed before any handoff for them was generated, and handoffs were not edited.

| Context given to the agent | Correct | Tool calls | Agent time | Input tokens | Cost per run |
| --- | :---: | :---: | :---: | :---: | :---: |
| None | 43 / 45 | 7.8 | 16.0 s | 84,100 | $0.0048 |
| Short handwritten notes | 43 / 45 | 5.7 | 12.6 s | 57,200 | $0.0039 |
| Previous `palinex resume` | 42 / 45 | 5.1 | 13.3 s | 61,200 | $0.0044 |
| **Current `palinex resume`** | 42 / 45 | 5.2 | 12.7 s | 56,200 | $0.0036 |

- **Against no context:** 34% fewer tool calls (95% interval 22% to 45%) and 25% lower cost (15% to 34%), with similar accuracy.
- **Against handwritten notes:** no significant difference. Palinex produced context of similar value without anyone writing it.
- **Against the previous version:** no fewer tool calls, but 19% lower cost (5% to 31%).
- **A miss:** on one task the handoff named a similar function in the wrong file, and 3 of 5 runs followed it. Handoffs are hints to verify.

Limits: one small model, lookup tasks only, three repositories by one developer. Time excludes about one second to create a handoff.

### Experiment A — Cross-Agent Handoff Evaluation (`palinex resume`)

To test whether Palinex's 100% offline handoff brief reduces redundant exploration when switching coding agents, we ran three paired takeover tasks on the Palinex repository comparing fresh read-only agents **without Palinex** versus **with `palinex resume --budget detailed`** (verified directly from agent transcripts):

| Task | Without Palinex (Tools / Shell Cmds) | With `palinex resume` (Tools / Shell Cmds) | Tool Call Reduction | Recovered Windows `vcvars64.bat` Constraint? |
| --- | :---: | :---: | :---: | :---: |
| **T1** — Arena & Matched Leaderboard | 40 tools (11 cmds) | 30 tools (8 cmds) | **-25.0%** | Baseline: No · Palinex: **Yes** |
| **T2** — Frontend SPA & Responsive UI | 20 tools (10 cmds) | 5 tools (2 cmds) | **-75.0%** | Baseline: No · Palinex: **Yes** |
| **T3** — Project Intel & Diagnostics | 34 tools (22 cmds) | 15 tools (6 cmds) | **-55.9%** | Baseline: Yes · Palinex: **Yes** |
| **Total (3 paired tasks)** | **94 tools (43 cmds)** | **50 tools (16 cmds)** | **-46.8% tools (-62.8% cmds)** | **1/3 (33%) → 3/3 (100%)** |

Every Palinex-assisted agent also finished faster (57s to 4m 01s faster per task) at **\$0.00 API cost** because `palinex resume` runs deterministically offline.

### Experiment B — Historical Git Reconstruction Funnel

To measure real-world viability of historical fail-to-pass Git reconstruction without cherry-picking, we ran Palinex's discovery, preflight, Git mining, and isolated worktree verification gate across a 943-session local corpus:

| Funnel Stage | Observed Count | Notes |
| --- | :---: | --- |
| Historical sessions examined | 943 | Across 98 indexed projects |
| Top environment candidates discovered | 50 | Across 11 local `.git` repositories on disk |
| Sampled for end-to-end reconstruction | 10 | Tested sequentially with `timeout_secs=45` |
| Preflight passed | 10 / 10 | Validated repo availability & Git state |
| Mined with non-empty code + test patches | 7 / 10 | 2 rejected for empty `code_patch`; 1 missing commit in session window |
| **Independently verified fail-before → pass-after** | **2 / 7** | Both `uv run pytest` tasks (`status=verified`, `7/7` checklist items); remaining 5 hit compile timeouts or local JS/venv setup issues |

### Experiment C — Controlled Output-Budget Sweeps (Fireworks `auto`)

On a frozen 8-task structured-output benchmark using Fireworks (`model: auto`, `attempts_per_task: 1`, `temperature: 0.0`), raising the maximum output-token budget from 512 to 2,048 improved evaluation coverage and sharply reduced truncated responses:

| Max Output Tokens | Evaluated Tasks | Evaluation Coverage | Truncation Errors |
| --- | --- | --- | --- |
| 512 | 2 / 8 | 25.0% | 6 |
| 2,048 | 7 / 8 | 87.5% | 1 |

Evaluation coverage improved from **25.0% (2/8)** to **87.5% (7/8)**, cutting truncation errors from **6 to 1**, an **83.3% reduction in truncation errors** (**+62.5 percentage points** of evaluation coverage).

We also ran a 4-budget live sweep on Palinex's 5-task executable Python suite (`python_exec`, including 3/3 mutation-killing tests, total cost ~\$0.02 on Fireworks `auto`):

| Max Output Tokens | Evaluated | Coverage | Passed (`unittest` + mutants) | Truncated | Median Latency | Est. Cost |
| --- | :---: | :---: | :---: | :---: | :---: | :---: |
| 512 | 2 / 5 | 40.0% | 2 / 5 | 3 | 1,845 ms | \$0.0011 |
| 1,024 | 5 / 5 | 100.0% | 5 / 5 | 0 | 1,447 ms | \$0.0043 |
| 2,048 | 3 / 5 | 60.0% | 3 / 5 | 2 | 1,330 ms | \$0.0029 |
| 4,096 | 5 / 5 | 100.0% | 5 / 5 | 0 | 1,183 ms | \$0.0117 |

Palinex's paired-only diagnostics (`GET /api/diagnostics`) automatically paired the `512` and `4,096` runs on the same benchmark, model, execution mode, and context (`40.0% → 100.0%` coverage) while noting that every evaluated response passed 100% — separating output truncation from code-quality failures.

These were controlled experiments on frozen suites. They are not universal claims across all models, tasks, or providers.

### Inspect the Fixture Offline

Everything needed to inspect and verify the result without spending API credits is in [`examples/output-budget-experiment/`](examples/output-budget-experiment/):

- [`benchmark.json`](examples/output-budget-experiment/benchmark.json) — the frozen 8-task benchmark in Palinex portable import format.
- [`experiment-config.json`](examples/output-budget-experiment/experiment-config.json) — the frozen experimental identity and primary comparison.
- [`results-sanitized.json`](examples/output-budget-experiment/results-sanitized.json) — sanitized per-task outcomes for 512 and 2,048 output tokens.
- [`expected-verification.json`](examples/output-budget-experiment/expected-verification.json) — expected deterministic summary metrics for manual or automated checks.
- [`README.md`](examples/output-budget-experiment/README.md) — how to verify the fixture and how to re-run the experiment live in Palinex.

### About `palinex --demo`

`palinex --demo` seeds a **synthetic** workspace (3 synthetic projects, 42 synthetic sessions across 6 sources, a seeded benchmark, and synthetic Arena and Context A/B runs) to demonstrate the UI and leaderboard mechanics immediately. The demo data is synthetic and is not a claim of real positive savings from a real user workload.

---

## Workspace Overview

- **Home** — Your largest model test as a race, a handoff for your latest project, and the problems that Doctor found. Below them, cost and tokens for the last 24 hours, 7, 30 or 90 days, a year, or all time. Charts show bars or lines, grouped by agent or by model.
- **Projects** — One search box for projects, sessions, and known fixes. Each project has its last objective, verified commands, central files and blockers, a handoff generator (`compact` / `standard` / `detailed`), **Project Memory** that you confirm or reject, a Context Optimizer, and its sessions.
- **Sessions** — The transcript of every session, with filters and optional `raven-1` trajectory auditing.
- **Compare models** — Give the same tasks to your coding agents, or to plain API models, and see who passes, at what cost and how fast. Watch the answers arrive as a race, or replay a recorded one without a key. A quick and a hard set of Python tests are ready to run.
  - **Run a test** also measures whether a context file, such as AGENTS.md, helps.
  - **Results** ranks models on the same tasks and lists past runs.
  - **Task sets** come from a description, a session, your usage, a file or a commit.
  - **Commit replay** (replay environments) rebuilds a past commit and checks that its tests fail before the fix and pass after it.
- **Doctor** — What keeps going wrong in your history, how to fix it, and how to check the fix. Patterns and opportunities are here too.
- **Trends** — Usage over time, a comparison with an earlier period, kinds of work, and how agents and models compare.
- **Settings** — Fireworks and OpenRouter keys, agents to include, and projects to remove or restore.

---

## How Usage and Cost Are Counted

- **Tokens** come from what each agent recorded per request: new input, cached input, cache writes and output. Output includes thinking. A request that was copied into a resumed or forked session counts once.
- **Prices** come from LiteLLM's public price list. Each request is priced on its own, because long prompts and fast service cost more on some models. If the agent recorded a cost, that cost is used.
- **The result is an estimate at API prices, not your bill.** Subscriptions are not considered.
- **No price, no guess.** A model that is not on the list counts as $0 and its tokens are reported as unpriced.

A copy of the price list is built in. If T3 Code is installed, Palinex uses its newer copy of the list, and its records of Claude Code sessions whose logs were deleted.

GitHub Copilot CLI and Hermes sessions are indexed, but the logs we tested contain no token counts, so their usage shows as zero.

---

## CLI Commands & Flags

```bash
palinex                                         # Scan local sources and start the dashboard on 127.0.0.1:8472
palinex --demo                                  # Launch with a synthetic demo workspace (isolated temp DB, skips local scan)
palinex --no-scan                               # Skip the background startup scan and serve cached data immediately
palinex --port <PORT>                           # Bind a specific loopback port (falls back to an OS-assigned port if busy)
palinex --no-open                               # Start the server without opening the browser
palinex scan                                    # Run an incremental scan and exit
palinex status [--project-id <id>] [--json]     # Show canonical project intelligence for the current directory
palinex resume [--task "<desc>"] [--session <id>] [--budget compact|standard|detailed] [--copy] [--json]
                                                # Print a task-focused deterministic offline handoff brief
palinex recall "<query>" [--project-id <id>] [--all] [--limit <n>] [--json]
                                                # Recall historical fixes, compound command recipes, and decisions offline
palinex doctor [--all] [--dismiss <id>] [--reactivate <id>] [--json]
                                                # Surface actionable configuration and workflow remediation findings
palinex init [--write]                          # Show project knowledge and agent setup; --write adds a marked block to AGENTS.md
palinex mcp [--no-scan]                         # Local stdio MCP server (tools: palinex_context, palinex_recall)
palinex --help                                  # Show usage, flags, and environment variables
palinex --version                               # Print the crate version
```

`palinex status`, `palinex resume`, `palinex recall`, and `palinex doctor` default to the canonical project containing the current working directory (including nested subdirectories and Git worktrees) and accept `--project-id <id>` to target any indexed project explicitly. `palinex doctor --all` produces a global diagnostic report instead of a single-project report.

---

## Connect a Coding Agent

```bash
claude mcp add palinex -- palinex mcp    # Claude Code
codex mcp add palinex -- palinex mcp     # Codex
```

The agent can then call `palinex_context` at the start of a task and `palinex_recall` when a command fails. Answers come from the local index and cover only the project in the working directory. The text an agent receives becomes part of its conversation, so it reaches that agent's model provider. Secrets are redacted first, and general chat messages are not offered as project rules.

---

## How Fireworks Nexus Is Used

### To build Palinex

Palinex indexed its own development (December 16 to 20, 2026):

| | Sessions | Tokens | Cost |
| --- | ---: | ---: | ---: |
| **Nexus** (`nexus-fireworks/auto` in OpenCode) | 59 | 768 M (61%) | **$43 (23%)** |
| All other agents | 57 | 491 M (39%) | $148 (77%) |

The Nexus cost is what Fireworks reported. The other costs are estimates at public API prices. The agents did different work, so this shows where the tokens and money went, not which agent is better.

### Inside Palinex: is the router worth it for your tasks?

Nexus picks a model for each request. Palinex shows which one it picked, and compares the result with fixed models on tasks with real unit tests:

| Model | Passed | Cost | Median time |
| --- | ---: | ---: | ---: |
| **Nexus `auto`** | 14 / 15 | $0.043 | **1.6 s** |
| `glm-5p3-flash` | 15 / 15 | **$0.004** | 3.3 s |
| `glm-5p3` | 14 / 15 | $0.057 | 3.1 s |
| `kimi-k3` | 14 / 15 | $0.394 | 8.4 s |
| `deepseek-v4p1-flash` | 11 / 15 (4 cut off) | $0.035 | 13.9 s |

- `auto` sent 10 requests to `deepseek-v4p1-flash-1214-ultrafast` and 5 to `glm-5p3`, including all three attempts at the hardest task. It was the fastest, and 9 times cheaper than `kimi-k3` with the same score.
- On these small tasks `glm-5p3-flash` was cheaper still. Finding that out for your own work is the purpose of this feature.
- Limits: 5 short tasks, 3 attempts each, one day. All 75 results and the steps are in [`examples/nexus-routing/`](examples/nexus-routing/).

On six hard tasks the picture changes, and the strongest model is no longer the cheapest:

| Model | Passed | Cost | Median time |
| --- | ---: | ---: | ---: |
| `kimi-k3` | **17 / 18** | $2.37 | 89 s |
| `qwen4-max` | 16 / 18 (1 cut off) | $0.36 | 83 s |
| `glm-5p3` | 15 / 18 (1 cut off) | $1.11 | 47 s |
| `glm-5p3-flash` | 14 / 18 | **$0.08** | 50 s |
| Nexus `auto` | 12 / 18 (6 cut off) | $0.89 | **15 s** |

`qwen4-max` came within one answer of the best model for 6.6 times less money. The 90 results, the tasks and the limits are in [`examples/hard-python/`](examples/hard-python/).

### Inside coding agents

People use a model inside an agent, not as a plain API. Palinex can give the same tasks to the agents on your computer: Claude Code, Codex, Antigravity, OpenCode, Mistral Vibe and Gemini CLI. They use your own login.

| Agent and model | Passed | Cost | Typical time |
| --- | ---: | ---: | ---: |
| Claude Code, `claude-sonnet-5-5` | **12 / 12** | $1.20 | **39 s** |
| Antigravity, `gemini-4-hydrogen-high` | **12 / 12** | $3.67 | 134 s |
| Mistral Vibe, `mistral-5-0-flash` | **12 / 12** | $0.70 | 446 s |
| Claude Code, `claude-opus-5-5` | 11 / 12 | $2.21 | 53 s |
| OpenCode, `glm-5p3-flash` | 11 / 12 | **$0.17** | 96 s |

The six hard tasks, 2 attempts each. The 60 results and the limits are in [`examples/agents/`](examples/agents/). Codex and Gemini CLI could not take part, because the accounts on this PC did not allow it.

### Features that call Fireworks

They are optional. Add a Fireworks key in **Settings**, or set `FIREWORKS_API_KEY` and `FIREWORKS_MODEL`:

- **Compare models** runs.
- **Context Optimizer** cloud generation.
- **Benchmark synthesis** from natural language and sessions.
- **Workload refinement** for ambiguous task episodes.

Optional **OpenRouter** support (`OPENROUTER_API_KEY` or the Settings UI) enables cross-provider Arena comparisons and `langchain/raven-1:free` trajectory auditing in the session explorer.

All core local features work **100% offline with zero API keys**: discovery, indexing, FTS5 search, project intelligence, durable project memory, `palinex status`, `palinex resume`, `palinex recall`, `palinex doctor`, the task-aware Handoff generator, offline instruction drafting, workload and activity analytics, deterministic insights, and structured verifier execution.

---

## Privacy & Execution Safety Matrix

| Execution Mode | Where Code Runs | Default | Safety Boundary |
| --- | --- | --- | --- |
| **Structured Verifiers** (`exact_match`, `json_schema`, `json_compare`, `numeric_tolerance`, `text_transform`, `regex_match`) | Pure Rust in-process | Enabled | Zero generated-code execution |
| **Coding agents** (Compare models) | Host, as your own user | **Disabled** (explicit opt-in `allow_local_exec`) | Starts in a temporary folder, 15-minute limit; **not** an OS security sandbox, and the agent works without asking about each step |
| **Local Python Executable** (`python_exec`) | Host (`python -I -B -m unittest`) | **Disabled** (explicit opt-in `allow_local_exec`) | Temp dir, stripped env, timeout + process-tree kill; **not** an OS security sandbox |
| **Git Worktree Replay** (`git_patch_test`) | Temporary local Git worktree | **Disabled** (explicit opt-in) | Isolated worktree + scope check; runs project `verify_cmd` locally |
| **Docker Execution** | Ephemeral Docker container (`--network=none` by default) | Optional (when Docker configured) | Container boundary |
| **Remote Sandbox Server** (`sandbox-server/`) | Separate host running Docker | Optional (`PALINEX_SANDBOX_URL`) | Remote container boundary |

Additional local privacy controls:

- **Localhost-only bind:** The dashboard server binds to `127.0.0.1` and is not exposed to external interfaces.
- **Read-only external database access:** Live tool SQLite databases are opened read-only and are never modified.
- **OS app-data storage:** Palinex stores its own SQLite database in the OS app-data directory unless `PALINEX_DB_PATH` overrides it, never inside tracked project repositories.
- **Local redaction before cloud inference:** Opt-in cloud calls pass through Palinex's deterministic local redactor first. High-risk secrets block automatic submission unless explicitly allowed.
- **Confined artifact writes:** Context Optimizer writes and reverts are confined inside the target project root with unified diff review.

---

## Supported Coding-Agent Adapters

| Source ID | Coding Agent | Local Storage Format |
| --- | --- | --- |
| `claude_code` | Claude Code | JSONL |
| `codex_cli` | Codex CLI | JSONL, also compressed and archived |
| `opencode` | OpenCode | SQLite (`opencode.db`) |
| `gemini_cli` | Gemini CLI | JSON / JSONL |
| `antigravity` | Antigravity app, CLI and IDE | `transcript.jsonl`; token usage from the conversation databases |
| `pi` | Pi Coding Agent | Tree JSONL (`id` / `parentId`) |
| `deepseek_dsh` | DeepSeek Harness (`dsh`) | JSONL, `.jsonl.zstd`, SQLite (`session-query.sqlite`) |
| `copilot_cli` | GitHub Copilot CLI | JSONL + `workspace.yaml` |
| `hermes` | Hermes Agent | SQLite (`state.db`) / JSONL |
| `cursor` | Cursor IDE | SQLite (`state.vscdb`) |
| `mistral_vibe` | Mistral Vibe | JSON snapshots and JSONL journals (`~/.vibe/logs/session`) |

---

## Configuration & Environment Variables

Palinex works out of the box with zero configuration. To enable or disable specific adapters or override discovery paths, copy `config.example.toml` to `config.toml` in your OS configuration directory:

- **Windows:** `%APPDATA%\palinex\palinex\config\config.toml`
- **macOS:** `~/Library/Application Support/dev.palinex.palinex/config.toml`
- **Linux:** `~/.config/palinex/config.toml`

Paths in `config.toml` support `~` home-directory expansion and override default discovery locations for that source.

### Environment Variables

| Variable | Purpose |
| --- | --- |
| `FIREWORKS_API_KEY` | Opt-in API key for Fireworks AI features, also configurable in Settings (Compare models, Context Optimizer generation, Benchmark synthesis, Workload refinement) |
| `FIREWORKS_MODEL` | Fireworks model id used by semantic features (for example `accounts/fireworks/models/...` or `auto`). `PALINEX_FIREWORKS_MODEL` is accepted as a fallback |
| `FIREWORKS_BASE_URL` | Optional override for the Fireworks AI API base URL |
| `OPENROUTER_API_KEY` | Optional OpenRouter API key for cross-provider Arena comparisons and `langchain/raven-1:free` trajectory auditing (also configurable in Settings) |
| `OPENROUTER_BASE_URL` | Optional override for the OpenRouter API base URL |
| `OPENROUTER_TRAJECTORY_MODEL` | Optional override for the trajectory auditing model (default `langchain/raven-1:free`) |
| `PALINEX_SANDBOX_URL` | Base URL of a remote sandbox server (`sandbox-server/`) for remote executable benchmark execution |
| `PALINEX_SANDBOX_TOKEN` | Bearer token sent to the remote sandbox server |
| `PALINEX_DOCKER_IMAGE` | Docker image used for isolated local or remote executable benchmark containers (default `python:3.12-slim`) |
| `ARTIFICIAL_ANALYSIS_API_KEY` | Optional key to sync the live Artificial Analysis model catalog; without it Palinex uses the bundled AA reference catalog |
| `PALINEX_DB_PATH` | Override the local SQLite database path |
| `PALINEX_CONFIG_PATH` | Override the `config.toml` file path |
| `ANTIGRAVITY_BRAIN_DIR` | Override the Antigravity brain directory |
| `VIBE_HOME` | Override the Mistral Vibe data directory (default `~/.vibe`) |

See `.env.example` and `config.example.toml` for templates.

---

## Known Limitations

- **Deleted logs cannot be read.** Agents delete old sessions. Palinex keeps what it indexed, but cannot recover what was deleted before its first scan.
- **Some request times are estimated.** Mistral Vibe keeps details only for recent requests. Its totals are exact, but older requests are spread evenly over their session.
- **Host execution is opt-in, not an OS sandbox.** `python_exec` and local Git worktree replay run on the host after explicit opt-in. They use temporary directories, stripped environments, scope checks, and timeouts, but they do not provide the isolation boundary of a container or virtual machine. Use Docker or the remote sandbox server when that boundary is required.
- **Git reconstruction depends on local repository and dependency availability.** Commit Replay / Environments reconstruct historical fail-to-pass tasks from local Git objects and must run the project's `verify_cmd`; missing checkouts, commits, or installed dependencies prevent verification.
- **`raven-1` scores are uncalibrated model assessments.** Trajectory auditing scores and labels are model-generated and best used to locate evidence spans for human review, not as calibrated ground truth.
- **Output-budget results are scoped to their frozen suite.** The 512 vs. 2,048 token experiment is a controlled result on 8 structured tasks and should not be generalized to every model or workload.

---

## Development & Testing

Requires Rust 1.85+.

```bash
cargo fmt --check
cargo clippy --all-targets
cargo test                              # unit tests, and the real program against made-up logs
node --test tests/ui/app.test.mjs       # dashboard logic (Node 22 or later)
node --test tests/ui/browser.test.mjs   # dashboard in Chrome, after `cargo build`
```

- `src/**` has the unit tests, next to the code they check.
- `tests/end_to_end.rs` creates a home folder with the logs of six agents, scans it twice, and checks tokens, cost and the dashboard API.
- `tests/ui/` checks the dashboard. It needs no packages.

GitHub runs all of them on Linux for every pull request, and all but the browser test on Windows. Python and Docker are only needed for executable benchmark modes.

---

## License and Credits

MIT. See [LICENSE](LICENSE). The usage page design, the pricing rules, and the usage readers for Antigravity, Codex and OpenCode are adapted from [T3 Code](https://github.com/pingdotgg/t3code) (MIT). Prices come from [LiteLLM](https://github.com/BerriAI/litellm) (MIT). See [NOTICE](NOTICE). Vendored frontend library licenses and notices are in `ui/vendor/LICENSES.txt`.
