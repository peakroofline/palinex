# Palinex

**Local-first AI programming history explorer and usage analytics for coding agents.**

*From Greek **pálin** (again) + **ex** (extract / execute).*

Palinex turns your local coding-agent history into a fast, private, single-executable workspace:

- **Zero-dependency single binary:** Rust backend + bundled SQLite (FTS5) + embedded HTML/CSS/JavaScript UI using vendored Alpine.js and Apache ECharts. No Node.js, Electron, Python, or external database required.
- **Privacy-first by default:** All discovery, parsing, indexing, and analytics run locally on loopback (`127.0.0.1`).
- **Multi-tool adapters:** One config-driven registry indexes ten local coding-tool sources into a shared session/event model.
- **Local investigation workspace:** Overview analytics with date ranges, project browser, split-pane session transcripts, full-text search, source status, and rescanning.

## Supported Tools

| Source ID | Tool | Storage |
| --- | --- | --- |
| `claude_code` | Claude Code | JSONL |
| `codex_cli` | Codex CLI | JSONL |
| `opencode` | OpenCode | SQLite (`opencode.db`) |
| `gemini_cli` | Gemini CLI | JSON / JSONL |
| `antigravity` | Antigravity (Gemini) | `transcript.jsonl` |
| `pi` | Pi Coding Agent | Tree JSONL (`id` / `parentId`) |
| `deepseek_dsh` | DeepSeek Harness (dsh) | JSONL, `.jsonl.zstd`, SQLite |
| `copilot_cli` | GitHub Copilot CLI | JSONL + `workspace.yaml` |
| `hermes` | Hermes Agent | SQLite (`state.db`) / JSONL |
| `cursor` | Cursor IDE | SQLite (`state.vscdb`) |

## Implemented Features

- **Incremental local indexing:** mtime/size tracking for JSONL files and SQLite databases (including WAL sidecars); repeated scans replace each session's rows transactionally without duplication.
- **Project attribution:** explicit working directories are preferred. Missing associations can be inferred deterministically from structured absolute tool paths (never from conversation prose), with provenance and confidence stored separately. Path normalization handles separators, case-insensitive Windows paths, git worktrees, and moved checkouts with a matching git remote. Unresolved sessions remain unassociated.
- **Incremental database migrations:** `schema_migrations` records applied migrations; `002_analytics.sql` adds insight findings, scan issues, and session attribution columns, `003_analytics_indexes.sql` adds expression indexes for date-range analytics, and `004_telemetry_integrity.sql` adds provenance metadata, intervention metrics, and canonical project identity tables safely for existing databases.
- **Telemetry integrity:** every indexed event receives provenance metadata in `event_metadata` (human, assistant, tool invocation/result, system-injected, continuation summary, environment/agent context, subagent prompt, diff dump, empty, duplicate ingestion, control message, unknown), content hashes, duplicate flags, and separate inferred interaction intents. Raw `user_turns` and `correction_signals` remain intact; filtered metrics live in `session_intervention_metrics`. Intentionally repeated human instructions are preserved as `repeated_content`, distinct from `ingestion` duplicates.
- **Pricing integrity:** estimated list-price cost uses a versioned static pricing table (`palinex_static_list_price`, `2026-12-16.1`). Unknown models receive no arbitrary price (`unknown_model`, coverage 0) and raw token counts remain unchanged. Reconciliation reports compare existing and corrected accounting.
- **Canonical project identity:** `project_identity` and `project_path_aliases` preserve raw project rows while rolling up path-normalized aliases, `.claude/worktrees` children, and moved checkouts with an existing git remote. Project analytics use canonical IDs; unresolved associations remain visible.
- **Read-only external adapters:** live tool databases are opened with `SQLITE_OPEN_READ_ONLY`; event payloads are capped at 32 KiB before insertion into SQLite/FTS5.
- **Historical date ranges:** persisted range selection with URL representation, 7D / 30D / 90D / 1Y / All shortcuts, and a popover with Today, Yesterday, Last 7/30/90/180/365 days, This month, Previous month, This year, All time, and Custom ranges. Optional period comparisons show absolute values and relative changes without treating zero baselines as percentages.
- **Overview analytics:** summary totals, usage chart with Total / By model display modes, Tokens / Est. cost metric toggle, model/project/tool breakdowns, and an accessible daily usage table.
- **Evolution workspace:** interactive historical activity chart with selectable metrics, breakdowns by model/agent source/project, total/stacked/percentage display modes, automatic or overridden hour/day/week/month granularity, agent adoption history, model evolution with monthly usage and transitions, and project lifecycle with returning-project classification (≥60-day inactivity gap).
- **Insights workspace:** deterministic, evidence-linked observations with categories, project/source/category filters, expandable methodology details, evidence references, and drill-down actions. Findings are stored in an incremental `insight_findings` table and invalidated after scans.
- **Data quality reporting:** Sources view shows associated/unassociated sessions, missing timestamps, unknown models, zero-token and missing model-usage telemetry, missing tool telemetry, parsing issues, activity bounds, and per-source coverage with session drill-down links. Project links can be re-evaluated without resetting the database.
- **Model accounting:** model-level tokens and estimated costs are aggregated from `model_usage` with distinct session counts per model, including zero-token sessions with a known model. All indexed models are returned without a top-N cap. Missing model data is stored under `unknown` (or an adapter placeholder such as `codex-unknown`) and remains visible rather than being dropped; `<synthetic>` entries are excluded. Raw JSON model identifiers and `<synthetic>` labels are normalized before storage. Token totals in the UI and daily chart mean input + output tokens; cache-read tokens are tracked separately in model breakdowns.
- **Tool accounting:** tool calls and error signals are tracked; failed tool results are attributed to the matching tool call when an identifier is available. Unmatched results are not guessed.
- **Session explorer:** split-pane list/detail workspace with source and project filters, limit/offset pagination, transcript pagination for long sessions, and a Jump to end action.
- **Search:** local FTS5 search over indexed events via a Ctrl/Cmd+K command palette and a search page.
- **Sources & themes:** source detection status, expandable local paths, last scan time, rescan action, and persisted light/dark themes with OS preference on first launch.
- **CLI:** `scan`, `--port`, `--no-open`, `--help`, and `--version`.

## Planned / Not Yet Implemented

The following capabilities are planned and are **not active features in v0.1.0**:

- Fireworks AI semantic extraction, task inference, recurring-failure analysis, and capability reassessment.
- Evidence-linked insights and automated recommendations.
- Verifiable environment reconstruction, task snapshots, verifier generation, and model evaluation runs.

The database schema and an opt-in Fireworks client scaffold exist for future milestones, but the current UI and API do not expose those features.

## Quick Start

Requires Rust 1.85+.

```bash
cargo build --release
```

Run the workspace (scans local data, binds `127.0.0.1:8472`, opens your browser):

```bash
./target/release/palinex
```

Useful commands and flags:

```bash
./target/release/palinex scan          # run an incremental scan and exit
./target/release/palinex --port 8473   # bind a specific loopback port
./target/release/palinex --no-open     # start the server without opening a browser
./target/release/palinex --help        # show usage, flags, and environment variables
./target/release/palinex --version     # print version
```

If the requested port is busy, Palinex falls back to an OS-assigned loopback port.

## Configuration

Palinex works with zero configuration. To enable/disable sources or supply custom paths, copy `config.example.toml` to your OS config directory as `config.toml`:

- Windows: `%APPDATA%\palinex\palinex\config\config.toml`
- macOS: `~/Library/Application Support/dev.palinex.palinex/config.toml`
- Linux: `~/.config/palinex/config.toml`

Or set `PALINEX_CONFIG_PATH` to any `config.toml` path. User paths support `~` expansion and override default discovery locations for that source.

Environment variables:

- `PALINEX_DB_PATH` — override the local SQLite database path
- `PALINEX_CONFIG_PATH` — override the config file path
- `ANTIGRAVITY_BRAIN_DIR` — override the Antigravity brain directory
- `FIREWORKS_API_KEY` — reserved for planned opt-in Fireworks AI features
- `FIREWORKS_BASE_URL` — override the Fireworks AI API base URL

See `.env.example` for placeholder entries.

## Time-Zone and Date Semantics

- All date ranges are inclusive **UTC calendar days** (`YYYY-MM-DD`). Stored ISO-8601 timestamps are compared by their UTC date prefix, and model consumption uses `model_usage.day`.
- **Sessions** counts and tool/correction/error signals are scoped to sessions started during the selected period. **Tokens and estimated cost** use recorded `model_usage` during the period so a session spanning midnight attributes usage to the correct day. **Active projects** are projects with sessions started during the period.
- Records without timestamps are excluded from dated range filters and reported under Data quality (`Missing timestamps`). Daily usage excludes the `1970-01-01` placeholder day; all-time model totals exclude `<synthetic>` labels.
- Automatic chart granularity uses hourly buckets for single-day ranges, daily for ranges up to 45 days, weekly up to 180 days, and monthly for longer or all-time ranges. Users can override granularity in Evolution.
- Estimated cost is deterministic from recorded token counts and a static pricing table. It is not actual billing.

## API Notes

- `GET /api/overview` accepts `range` (`today`, `yesterday`, `7d`, `30d`, `90d`, `180d`, `365d`/`1y`, `this_month`, `previous_month`, `this_year`, `all`, `custom`), optional inclusive `from`/`to` (`YYYY-MM-DD`), and `compare` (`none`, `previous`, `previous_month`, `previous_year`). It returns all indexed models in `top_models` with `model_family` and `turns`, plus optional period comparison data.
- `GET /api/sessions` accepts `limit`, `offset`, `source`, `project_id`, and `quality` (`unassociated`, `missing_timestamps`, `unknown_model`, `zero_tokens`, `missing_tool_telemetry`, `no_model_usage`, `inferred_project`, `explicit_project`), and returns an `X-Palinex-Has-More: true|false` header computed from one extra row.
- `GET /api/sessions/{id}` accepts `limit` and `offset` for event pagination (default 500, max 1000) and returns `event_total`, `event_offset`, `event_limit`, and `has_more_events`.
- `GET /api/evolution` accepts date range parameters, `metric` (`sessions`, `tokens`, `cost`, `tool_calls`, `active_projects`, `corrections`, `errors`), `breakdown` (`none`, `model`, `source`, `project`), and `granularity` (`auto`, `hour`, `day`, `week`, `month`).
- `GET /api/insights` accepts date range parameters and optional `category`, `project_id`, and `source` filters. It returns deterministic findings with evidence references, sample sizes, limitations, and verification methods.
- `GET /api/data-quality` returns overall and per-source data-quality metrics, recent parsing issues, and last scan information.
- `POST /api/projects/recompute` re-evaluates project associations for existing sessions without deleting data. Inferred links store `project_provenance = inferred_tool_paths` and a separate confidence value; unresolved associations remain null.
- `POST /api/projects/identity/recompute` backfills canonical project identities and path aliases. `POST /api/provenance/recompute` recomputes event provenance and filtered intervention metrics. `POST /api/pricing/recompute` recomputes estimated list-price costs and session cost rollups. `POST /api/telemetry/recompute` runs all three safely.
- `GET /api/telemetry/integrity` returns provenance totals by origin and source, filtered intervention metrics, pricing reconciliation (including unknown-model tokens and coverage), canonical project identity summary, and data-quality metrics.
- Event metadata API fields available for future UI/agents: `provenance`, `provenance_reason`, `content_hash`, `is_duplicate`, `duplicate_of_seq`, `duplicate_kind`, `interaction_intent`, `intent_confidence`, `intent_classification`, `intent_version`, `error_source`, `classification_version`. Session metrics: `raw_user_messages`, `human_authored_messages`, `candidate_human_messages`, `human_task_messages`, `human_control_messages`, `candidate_retries`, `candidate_corrections`, `candidate_requirement_changes`, `candidate_rejections`, `continuation_requests`, `interruptions`, `unknown_intent_messages`, `empty_messages`, `duplicate_ingestion`, `repeated_content`, `non_human_messages`.
- `GET /api/projects` is capped at 100 projects; `GET /api/search` defaults to 40 results (max 100).

## Architecture

```text
palinex.exe
├── Rust Backend (Axum + Tokio + bundled SQLite/FTS5)
│   ├── Source Adapters   (10 local coding-tool sources via shared persistence contract)
│   ├── Incremental Index (mtime/size tracking for JSONL files and SQLite DBs)
│   ├── Analytics Engine  (deterministic usage, cost, tool & project rollups)
│   └── Optional Cloud Client Scaffold (planned Fireworks AI features)
└── Embedded Frontend (HTML + CSS + Vanilla JS + Alpine.js + Apache ECharts)
```

## Privacy & Read-Only Safety

- Binds strictly to `127.0.0.1` on a configured or OS-assigned loopback port.
- The Palinex database lives in the OS app-data directory, outside the repository.
- External tool databases (`opencode.db`, `state.db`, `state.vscdb`, `session-query.sqlite`) are opened strictly with `SQLITE_OPEN_READ_ONLY` and never modified or locked for writes.
- Personal session files, local databases, transcripts, exports, and local config are ignored by git and never committed to this repository.
- Cloud inference is not active in v0.1.0; any future Fireworks AI integration will remain opt-in and require an explicit API key.

## License

MIT. See `LICENSE`. Vendored library licenses and notices are in `ui/vendor/LICENSES.txt`.
