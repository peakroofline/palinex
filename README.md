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
- **Read-only external adapters:** live tool databases are opened with `SQLITE_OPEN_READ_ONLY`; event payloads are capped at 32 KiB before insertion into SQLite/FTS5.
- **Overview analytics:** summary totals, usage chart with Total / By model display modes, Tokens / Est. cost metric toggle, 7D / 30D / 90D / All date ranges, model/project/tool breakdowns, and an accessible daily usage table.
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

## API Notes

- `GET /api/overview` accepts optional inclusive `from` and `to` query parameters (`YYYY-MM-DD`). When supplied, all overview metrics are scoped to that period.
- `GET /api/sessions` accepts `limit`, `offset`, `source`, and `project_id`, and returns an `X-Palinex-Has-More: true|false` header computed from one extra row.
- `GET /api/sessions/{id}` accepts `limit` and `offset` for event pagination (default 500, max 1000) and returns `event_total`, `event_offset`, `event_limit`, and `has_more_events`.
- `GET /api/overview` returns all indexed models in `top_models` with `model_family` and `turns`. Daily usage `tokens` equals input + output tokens; cache-read tokens are reported separately in model totals.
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
