# Palinex

**Local-first AI Engineering Workbench** built around a continuous 5-stage loop:

**Observe → Understand → Optimize → Benchmark → Apply**

*From Greek **pálin** (again) + **ex** (extract / execute).*

Palinex turns your local coding-agent history into a fast, private, single-executable engineering workbench:

- **Zero-dependency single binary:** Rust backend (Axum + Tokio + bundled SQLite/FTS5) with an embedded HTML/CSS/JavaScript frontend (vendored Alpine.js and Apache ECharts). No Node.js, Electron, Python, Docker, or external database required.
- **Privacy-first by default:** All discovery, indexing, analytics, context optimization, and deterministic verification run locally on loopback (`127.0.0.1`).
- **10 coding-agent adapters:** One config-driven registry normalizes ten local coding-tool sources into a unified session, event, model-usage, and tool-call schema.
- **Workload fingerprint and active-time accounting:** Deterministic, zero-model-cost analysis that decomposes your history into task episodes, classifies them into six capabilities, and measures merged developer-active time and workflow efficiency.
- **Reproducible evaluation you can trust:** 8 parameterized deterministic templates with mutant checks, executable git-bundle benchmarks, a blind multi-turn agentic loop with anti-reward-hacking guards, and a matched-comparison leaderboard with an escalation policy simulator.
- **Closed-loop engineering workflow:** Move directly from historical telemetry and deterministic diagnostics to evidence-backed context artifacts, reproducible evaluation benchmarks, and live multi-model comparisons.

---

## The 5-Stage Loop

1. **Observe** — Incrementally index local sessions, events, token/cost telemetry, tool invocations, and project paths across 10 coding agents without modifying external tool databases.
2. **Understand** — Analyze usage trends, period comparisons, adoption evolution, deterministic insights with provenance/deduplication, and canonical project roll-ups.
3. **Optimize** — Surface high-leverage improvement opportunities and synthesize evidence-backed repository context (`AGENTS.md`, `REPO_MAP.md`, `TROUBLESHOOTING.md`, `HANDOFF.md`) under explicit token budgets with unified diffs and safe apply/revert.
4. **Benchmark** — Turn natural-language specs, historical sessions, or JSON/JSONL suites into reproducible tasks checked by 6 zero-Docker deterministic verifiers, inspect environment readiness, and run concurrent multi-model or Context A/B trials in the Live Model Arena.
5. **Apply** — Promote winning context artifacts and model/prompt configurations back into your local repositories with full diff review and one-click revert.

---

## Supported Coding-Agent Adapters

| Source ID | Coding Agent | Local Storage Format |
| --- | --- | --- |
| `claude_code` | Claude Code | JSONL |
| `codex_cli` | Codex CLI | JSONL |
| `opencode` | OpenCode | SQLite (`opencode.db`) |
| `gemini_cli` | Gemini CLI | JSON / JSONL |
| `antigravity` | Antigravity (Gemini) | `transcript.jsonl` |
| `pi` | Pi Coding Agent | Tree JSONL (`id` / `parentId`) |
| `deepseek_dsh` | DeepSeek Harness (`dsh`) | JSONL, `.jsonl.zstd`, SQLite (`session-query.sqlite`) |
| `copilot_cli` | GitHub Copilot CLI | JSONL + `workspace.yaml` |
| `hermes` | Hermes Agent | SQLite (`state.db`) / JSONL |
| `cursor` | Cursor IDE | SQLite (`state.vscdb`) |

---

## Workspaces

### Analyze
- **Overview:** Multi-range date filtering (`Today`, `Yesterday`, `7D`, `30D`, `90D`, `180D`, `1Y`, `This month`, `Previous month`, `This year`, `All time`, and custom inclusive UTC ranges), period-over-period comparisons, usage charts (`Total` / `By model`), `Tokens` / `Est. cost` toggles, model/project/tool breakdowns, and an accessible daily usage table.
- **Workload:** Bounded active-time accounting and workflow-efficiency analytics (`GET /api/analytics/activity`): developer-active time on a merged timeline (parallel agent activity is never double-counted), total agent activity, parallel activity, timestamp coverage, and a 60s / 120s / 300s gap-cap sensitivity warning. Efficiency rows cover median time to first edit, median recovery after error, median tools before first edit, and sessions resumed after interruption. The six-capability workload fingerprint (`GET /api/workload/fingerprint`) reports episodes, frequency, active time, cost share, and friction per capability (data transformation, business logic, debugging/repair, constraint adherence, repository navigation, context utilization), with four suite recommendations and an optional Fireworks-backed semantic refinement for ambiguous episodes (`POST /api/workload/refine`).
- **Evolution:** Interactive historical timeline with selectable metrics (`sessions`, `tokens`, `cost`, `tool_calls`, `active_projects`, `corrections`, `errors`), breakdowns by model, source, or project, total/stacked/percentage display modes, automatic or overridden hour/day/week/month granularity, agent adoption history, and returning-project lifecycle tracking.
- **Insights:** Deterministic detectors with evidence references, sample sizes, methodology notes, provenance/dedupe filtering (separating genuine human turns from system-injected text, continuation summaries, and duplicate ingestion), and Simpson's-paradox warnings when aggregate shifts reverse across subgroups.
- **Sessions:** Split-pane transcript explorer with source, project, and data-quality filters, paginated event loading, tool-call/result attribution, and local FTS5 search (`Ctrl/Cmd+K`).
- **Projects:** Canonical project identity roll-up across path-normalized aliases, git worktrees (such as `.claude/worktrees`), and moved checkouts sharing a git remote, while keeping unresolved sessions visible.

### Improve
- **Opportunities:** Prioritized improvement candidates linking recurring errors, high-cost sessions, and workflow friction directly to actionable next steps.
- **Context Optimizer:** Generates evidence-backed repository guidance artifacts—`AGENTS.md`, `REPO_MAP.md`, `TROUBLESHOOTING.md`, and `HANDOFF.md` (as well as `CLAUDE.md` and `SKILL.md` drafts)—within explicit token budgets (`compact`: 500, `standard`: 1,500, `detailed`: 4,000 tokens), previewed as unified diffs with safe, root-confined apply and revert.

### Evaluate
- **Benchmark Studio:** Create and manage evaluation suites via natural-language generation, session-derived task extraction, or JSON/JSONL import and export. Tasks are validated by **7 deterministic verifiers** with zero host code execution by default:
  - `exact_match`
  - `json_schema`
  - `json_compare`
  - `numeric_tolerance`
  - `text_transform`
  - `regex_match`
  - `git_patch_test` (executable benchmark; see below)
- **Personalized Benchmark Builder:** One click from the Workload view builds a verified suite from **8 parameterized deterministic templates** (`csv_schema_normalize`, `nested_json_rollup`, `utc_range_window`, `rank_filter_tiebreak`, `buggy_config_fallback`, `buggy_state_machine`, `mini_repo_localization`, `constraint_preserving_edit`). Every template derives its inputs, exact expected-output oracle, and at least two realistic mutant outputs from `(template, seed, difficulty)`; the self-verification gate refuses to publish a task unless the reference solution passes and every mutant is rejected. Suite profiles (`Daily Driver`, `Pain Points`, `Expensive Work`, `Context Efficiency`) weight the mix from your workload fingerprint, and a seed makes every suite byte-identical and reproducible.
- **Executable Git Benchmarks (`git_patch_test`):** Turn a git commit into a task: Palinex reconstructs the repository state as a git bundle, applies the candidate's patch, and runs your real `verify_cmd` (for example `cargo test` or `pytest`) inside an isolated environment. Patches that fail to apply or modify out-of-scope files are rejected before any command runs.
- **Blind Multi-Turn Agentic Loop + Anti-Reward-Hacking:** In agentic mode the model never sees verifier outputs or test results, only redacted tool observations. Guards reject reward hacking: forged success markers, attempts to modify or delete the verifier, out-of-scope file edits, and non-idempotent state tricks all fail the task. The run enforces hard budget reservations per provider call so the spend cap can never be overshot by in-flight requests.
- **Live Model Arena:** Concurrent multi-model runner (bounded semaphore concurrency with immediate per-result persistence and cancellation), **Context A/B** comparison (evaluating baseline vs. optimized context artifacts), configurable **spend caps** (`spend_limit_usd`), validated-only task gating with an explicit opt-in for draft/experimental tasks, and explicit terminal run statuses (`completed`, `budget_exhausted`, `provider_failure`, `partially_completed`, `cancelled`).
- **Personal Leaderboard:** Aggregates verified Arena outcomes across models, tasks, and context variants using your own tasks rather than public static leaderboards. **Matched comparison mode** (default) restricts comparative recommendations to the shared task intersection across compared models so easy-vs-hard workload skews cannot produce misleading rankings; **All runs (exploratory)** keeps the historical every-attempt view. Provider errors are reported as a separate `provider_error_rate` and never counted as test failures. The **Escalation Policy Simulator** computes the savings of "run the cheaper daily driver first, escalate only its failures to the strongest model" strictly from matched per-task outcomes.
- **Environment Lab:** Discovers historical task candidates from sessions and repositories, evaluates transparent **readiness checklists** (developer objective, repository availability, language, test evidence, starting commit, dependency specification), and performs **read-only git commit recovery** and pre-flight checks without altering working trees.

### Remote Sandbox Server (`sandbox-server/`)

Optional helper for executable benchmarks on a separate machine. `sandbox-server/server.py` is a standard-library-only HTTP service that creates ephemeral Docker containers from git bundles, applies patches, and runs verify commands with a 64 MB body limit, output truncation, and container cleanup on exit. Full and single-commit bundles are supported (single-commit bundles are unpacked via `git init` + `git fetch <bundle> '+refs/*:refs/*'`). Point Palinex at it with `PALINEX_SANDBOX_URL` / `PALINEX_SANDBOX_TOKEN` and pick an image with `PALINEX_DOCKER_IMAGE` (default `python:3.12-slim`); the container network is disabled unless `SANDBOX_ALLOW_NETWORK=1` is set on the server.

---

## Quick Start

### Zero-Setup Demo Mode

Launch Palinex with a self-contained synthetic demo workspace for immediate evaluation (no local agent history required):

```bash
palinex --demo
```

The demo seeds 3 projects, 42 sessions across 6 sources, a personalized parametric benchmark with 6 validated template tasks, and completed 3-model Arena runs with complementary pass/fail patterns, so the Matched Leaderboard and the Escalation Policy Simulator show real positive savings immediately.

### Build from Source

Requires Rust 1.85+.

```bash
cargo build --release
```

### Run Against Local Coding-Agent History

Scan local agent sources, bind `127.0.0.1:8472`, and open the dashboard in your browser:

```bash
palinex
```

If port `8472` (or a requested `--port`) is busy, Palinex automatically falls back to an OS-assigned loopback port.

### CLI Commands & Flags

```bash
palinex --demo          # launch with a synthetic demo workspace for immediate evaluation
palinex                 # scan local sources and start the dashboard on 127.0.0.1:8472
palinex scan            # run an incremental scan and exit
palinex --port 8473     # bind a specific loopback port
palinex --no-open       # start the server without opening a browser
palinex --help          # show usage, flags, and environment variables
palinex --version       # print version
```

---

## Configuration & Environment Variables

Palinex works out of the box with zero configuration. To enable/disable specific adapters or override discovery paths, copy `config.example.toml` to `config.toml` in your OS configuration directory:

- **Windows:** `%APPDATA%\palinex\palinex\config\config.toml`
- **macOS:** `~/Library/Application Support/dev.palinex.palinex/config.toml`
- **Linux:** `~/.config/palinex/config.toml`

Paths in `config.toml` support `~` home-directory expansion and override default discovery locations for that source.

### Environment Variables

| Variable | Purpose |
| --- | --- |
| `FIREWORKS_API_KEY` | Opt-in API key for Fireworks AI features (Context Optimizer generation, Benchmark NL/session synthesis, Workload semantic refinement, Live Model Arena) |
| `FIREWORKS_MODEL` | Fireworks model id used by semantic features (for example `accounts/fireworks/models/...` or `auto`). `PALINEX_FIREWORKS_MODEL` is accepted as a fallback |
| `FIREWORKS_BASE_URL` | Optional override for the Fireworks AI API base URL |
| `PALINEX_SANDBOX_URL` | Base URL of a remote sandbox server (`sandbox-server/`) for remote executable benchmark execution |
| `PALINEX_SANDBOX_TOKEN` | Bearer token sent to the remote sandbox server |
| `PALINEX_DOCKER_IMAGE` | Docker image used for isolated local or remote executable benchmark containers (default `python:3.12-slim`) |
| `ARTIFICIAL_ANALYSIS_API_KEY` | Optional key to sync the live Artificial Analysis model catalog; without it Palinex uses the bundled AA reference catalog |
| `PALINEX_DB_PATH` | Override the local SQLite database path |
| `PALINEX_CONFIG_PATH` | Override the `config.toml` file path |
| `ANTIGRAVITY_BRAIN_DIR` | Override the Antigravity brain directory |

See `.env.example` and `config.example.toml` for templates.

---

## Privacy & Safety Guarantees

- **Localhost-only bind:** The HTTP server binds strictly to `127.0.0.1` and is never exposed to external network interfaces.
- **Read-only external database access:** Live tool SQLite databases (`opencode.db`, `state.db`, `state.vscdb`, `session-query.sqlite`) are opened strictly with `SQLITE_OPEN_READ_ONLY` and are never modified or write-locked.
- **OS app-data storage outside repositories:** Palinex stores its own SQLite database in your OS app-data directory (unless overridden via `PALINEX_DB_PATH`), never inside tracked project repositories.
- **Local PII & secret redaction before cloud inference:** Any opt-in Fireworks AI call first passes through Palinex's deterministic local redactor (`src/redaction.rs`), replacing private keys, API keys, access tokens, credentials, sensitive environment values, emails, personal identifiers, URLs, absolute paths, and repository identifiers with stable placeholders—and blocking automatic submission when high-risk secrets are detected unless explicitly allowed.
- **Zero-Docker deterministic verifiers:** Benchmark Studio verifiers evaluate candidate outputs purely as strings and JSON values; Palinex never executes untrusted generated code on the host.
- **Confined artifact writes:** Context Optimizer writes and reverts are strictly confined inside the target canonical project root with unified diff review.

---

## License

MIT. See [LICENSE](LICENSE). Vendored frontend library licenses and notices are in `ui/vendor/LICENSES.txt`.
