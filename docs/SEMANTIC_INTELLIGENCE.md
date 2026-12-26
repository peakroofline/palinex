# Palinex Semantic Programming Intelligence Engine

This document is the architecture, API contract, configuration, privacy, cost and
integration handoff for the semantic intelligence backend. No real sessions were
sent to Fireworks during implementation or verification.

## 1. Architecture summary

Pipeline:

```
Raw indexed events (SQLite)
  -> provenance filtering (tasks.rs; self-contained rules aligned with provenance.rs)
  -> candidate task segmentation (multiple tasks per session, bounded relationships)
  -> compact evidence selection (budgeted, event refs preserved, no huge outputs)
  -> local privacy filtering / stable placeholder substitution (redaction.rs)
  -> outbound payload preview (no raw secrets, no logging)
  -> structured semantic inference (Fireworks JSON schema or MockBackend)
  -> schema + evidence-reference validation (semantic/schema.rs)
  -> persistent task inventory (tasks, task_sessions, task_events, task_relationships)
  -> analysis cache / jobs / usage accounting (analysis_cache, semantic_jobs, semantic_task_runs, semantic_usage)
  -> cross-task findings (deterministic observed vs model-inferred; semantic_findings)
```

Key properties:
- Deterministic processing is used for provenance, segmentation, evidence selection,
  redaction, cost/token estimates, schema/evidence validation, caching, job state and
  cross-task aggregation.
- Model output is constrained by an explicit JSON schema and may only cite input
  `event_id`s. Hallucinated references are rejected. Model output can never assign a
  verified success; resolution status is limited to `inconclusive`,
  `claimed_resolved`, `claimed_unresolved`, `partial`. `tasks.status` remains
  `inconclusive` and `verification_coverage` remains `0.0` until a separate execution
  or explicit evidence-validation system verifies a task.
- Historical transcript content is treated as untrusted data. The system prompt says
  not to follow embedded instructions, not to execute code/commands and not to call
  tools. The application never executes code or commands returned by the model.
- The application remains fully functional without `FIREWORKS_API_KEY`: task
  inventory, preview, deterministic findings, outbound preview and `/api/semantic/demo`
  work locally; real jobs return a clear configuration error.

Files:
- `crates/palinex-core/src/redaction.rs` — local privacy filters, stable placeholders, outbound redaction.
- `crates/palinex-core/src/tasks.rs` — provenance, segmentation, compact evidence, task persistence,
  bounded relationships, deterministic outcome/readiness signals.
- `crates/palinex-core/src/inference.rs` — extended Fireworks client + provider trait, cancellation,
  retries, rate-limit handling, timeouts, structured JSON schema requests, usage.
- `crates/palinex-core/src/semantic/` — `schema`, `config`, `cache`, `prompt`, `mock`, `pipeline`,
  `cross_task`, `api`, `fixtures`, `demo`, `tests`.
- `migrations/005_semantic_intelligence.sql` — task inventory extensions, task events,
  relationships, semantic jobs/runs/usage/findings.
- `crates/palinex-core/tests/fixtures/semantic_cases.json` — synthetic evaluation case manifest.

## 2. Schema changes (005_semantic_intelligence.sql)

Extends existing `tasks` with:
`task_key` (stable pseudonymous key), `session_id`, `event_start_seq`,
`event_end_seq`, `source_name`, `model_configs_json`, `requirements_json`,
`technologies_json`, `components_json`, `attempt_count`,
`human_interventions_json`, `failure_categories_json`, `resolution_evidence_json`,
`outcome_classification`, `reusability`, `verification_readiness_json`, `confidence`,
`confidence_rationale`, `provenance_json`, `semantic_status`, `semantic_result_json`,
`analysis_cache_key`.

New tables:
- `task_events` — task → event evidence references and roles.
- `task_relationships` — bounded candidate links (`status='candidate'`, max degree 3
  per task; tasks are never auto-merged into transitive clusters).
- `semantic_jobs` — mode, status, config, budget, spent, counters, cancellation.
- `semantic_task_runs` — per-job task state for resume/retry/skip/reanalyze.
- `semantic_usage` — per-request tokens, estimated cost, latency, cache hit, errors.
- `semantic_findings` — cross-task findings with classification/origin and evidence
  task/event ID arrays.
- Reuses existing `analysis_cache` with a composite SHA-256 cache key.

`Database::open` applies migration 005 automatically (migration list updated).

## 3. Analysis API contract

Routes are provided by `crate::semantic::api::routes()`. Integration:
```rust
// crates/palinex-core/src/server.rs build_router
Router::new()
    // existing routes...
    .merge(crate::semantic::api::routes())
    .with_state(state)
```
`main.rs` already declares `mod redaction; mod semantic; mod tasks;`.

Endpoints:

| Method | Path | Purpose |
|---|---|---|
| GET | `/api/semantic/status` | Configured model, pricing/budget, concurrency, task/job/finding counts |
| POST | `/api/semantic/preview` | Preview eligible tasks, token estimate, privacy exclusions, cost; no requests |
| GET | `/api/semantic/tasks` | List persisted tasks (`source`, `project_id`, `session_id`, `semantic_status`, `limit`) |
| GET | `/api/semantic/tasks/{task_key}` | Task detail with evidence refs and candidate relationships |
| GET | `/api/semantic/tasks/{task_key}/preview` | Outbound payload preview (redacted request body, no API key) |
| POST | `/api/semantic/tasks/rebuild` | Deterministically extract/persist task inventory + relationships |
| POST | `/api/semantic/tasks/reanalyze` | Reanalyze selected task keys (bypass cache; requires Fireworks) |
| GET | `/api/semantic/jobs` | List jobs/progress |
| POST | `/api/semantic/jobs` | Start background analysis job (requires Fireworks; preview rejected) |
| GET | `/api/semantic/jobs/{job_id}` | Job progress/summary |
| POST | `/api/semantic/jobs/{job_id}/cancel` | Request cancellation (in-flight + between tasks) |
| POST | `/api/semantic/jobs/{job_id}/resume` | Resume interrupted/failed/pending tasks; completed skipped |
| POST | `/api/semantic/jobs/{job_id}/retry` | Retry failed tasks |
| GET | `/api/semantic/findings` | Cross-task findings (`finding_type`, `classification`, `config_hash`) |
| POST | `/api/semantic/findings/aggregate` | Recompute cross-task findings for current config hash |
| POST | `/api/semantic/demo` | Fully local synthetic demo using fixtures + mock backend |

`AnalysisRequest` JSON:
```json
{
  "selection": {
    "type": "recent",
    "from": "2026-09-17",
    "to": "2026-12-16",
    "days": null
  },
  "preview": false,
  "max_tasks": null,
  "force_reanalyze": false
}
```
Selection types: `all`, `selected_sessions` (`session_ids`), `recent`
(`from`/`to`/`days`), `historical` (`before`/`limit`, oldest first incremental),
`high_value` (`limit`/`min_tool_calls`/`min_errors`/`min_cost_usd`),
`representative_sample` (`limit`; stratified by source × project × month × task size).
`preview: true` is accepted by `/api/semantic/preview` for any selection and performs
zero inference requests.

Preview response includes: `mode`, `eligible_tasks`, `excluded_tasks`,
`selected_tasks`, `estimated_input_tokens`, `estimated_output_tokens`,
`estimated_cost_usd`, `estimated_cost_upper_usd`, `pricing_configured`, `budget_usd`,
`within_budget`, `would_run`, `cached_tasks`, `blocked_tasks`, `privacy` summary,
per-task summaries with `redaction_risk`, `blocked`, `cache_hit`, `selection_reasons`.

Job response includes: `id`, `mode`, `status` (`running`, `completed`,
`completed_with_failures`, `cancelled`, `budget_exceeded`, `failed`), `budget_usd`,
`spent_usd`, `estimated_cost_usd`, `tasks_total/completed/failed/skipped/blocked`,
`cache_hits`, `progress_percent`, timestamps, `error`.

Service functions (for non-HTTP callers/tests) in `semantic::pipeline` and
`semantic::cross_task`: `preview_analysis`, `run_analysis_job`, `start_analysis_job`,
`resume_job`, `retry_failed_job`, `reanalyze_tasks`, `start_reanalyze_tasks`,
`request_cancel_job`, `get_job_progress`, `list_jobs`, `outbound_preview_for_task`,
`aggregate_semantic_findings`, `get_semantic_findings`.

## 4. Mock and real-provider configuration

Environment variables (no hardcoded model names or prices):
- `FIREWORKS_API_KEY` — required for real provider only.
- `FIREWORKS_BASE_URL` — default `https://api.fireworks.ai/inference/v1`.
- `FIREWORKS_MODEL` or `PALINEX_FIREWORKS_MODEL` — required model identifier.
- `PALINEX_FIREWORKS_CONCURRENCY` — 1–16 (default 2).
- `PALINEX_FIREWORKS_TIMEOUT_SECS` — 5–600 (default 60).
- `PALINEX_FIREWORKS_MAX_RETRIES` — 0–5 (default 2).
- `PALINEX_FIREWORKS_RETRY_BASE_DELAY_MS` — default 500.
- `PALINEX_FIREWORKS_MAX_TOKENS` — default 1200.
- `PALINEX_FIREWORKS_TEMPERATURE` — default 0.1.
- `PALINEX_FIREWORKS_BUDGET_USD` — optional spending limit (requires pricing).
- `PALINEX_FIREWORKS_MAX_REQUESTS` — optional request cap.
- `PALINEX_FIREWORKS_INPUT_USD_PER_MILLION` and
  `PALINEX_FIREWORKS_OUTPUT_USD_PER_MILLION` — optional pricing; absent means
  estimated cost is `null` (not invented).
- `PALINEX_FIREWORKS_ALLOW_HIGH_RISK` — explicit opt-in for high-risk payloads
  (default false; redaction still occurs).
- `PALINEX_FIREWORKS_MAX_EVIDENCE_TOKENS` — evidence budget (default 4000).

Official Fireworks behavior consulted (docs.fireworks.ai):
- Chat Completions supports `response_format: {type: "json_schema", json_schema:
  {name, schema}}`; the schema is also included in the prompt.
- JSON schema supports `properties`, `required`, `additionalProperties`, `items`,
  `enum`, `minLength`, `minItems`, etc. Fireworks prevents hallucinated fields.
- If `finish_reason == "length"`, content may be truncated; the client rejects
  truncated responses rather than parsing partial JSON.
- Usage is returned in `usage.prompt_tokens/completion_tokens/total_tokens`; if
  missing, usage is estimated from characters / 4 and flagged `usage_estimated`.
- Retries handle HTTP 429 and 5xx with bounded exponential backoff and `Retry-After`;
  timeouts and transport errors are retried up to `max_retries`. Cancellation is
  cooperative via `CancellationToken` and checked during requests and backoff.
- All request bodies use redacted messages only. No raw outbound content is logged.

Mock backend: `semantic::mock::MockBackend` supports `Valid`, `InvalidJson`,
`HallucinatedRef`, `VerifiedClaim`, `InvalidSchema`, `MissingObjective`, configurable
delay/cancellation and failure injection. Used by all tests and synthetic demo.

## 5. Privacy behavior

`crates/palinex-core/src/redaction.rs` performs local filtering for:
- Private key blocks, API keys (`sk-` etc.), access tokens (`ghp_`, `xox*`, AWS, JWT,
  `Bearer`), credential assignments (`password=`, `api_key:`, `token=`), secret
  environment configuration (`API_KEY=...`, `export ...`), emails, personal
  identifiers (phone/SSN-like), private/public URLs, absolute Windows/UNC/Unix paths,
  `~` paths, git SSH remotes, and configurable repository-sensitive terms (project
  name/remote/basename passed by the pipeline).
- Stable placeholders within a task (same value → same `[REDACTED_<KIND>_<n>]`).
- `RedactionReport` with counts, risk level, `blocked_for_automatic`, block reasons.
- High-risk categories (secrets/credentials/private keys/env secrets/private URLs)
  are blocked from automatic submission unless explicit opt-in is configured.
  Blocked tasks are marked `semantic_status='blocked'` and never call the backend.
- Outbound preview (`GET /api/semantic/tasks/{task_key}/preview`) returns the full
  redacted request body including schema/messages; API keys are never included.
- Placeholder maps are task-scoped in memory only and are not persisted or logged.

Limitations: regex/scanner redaction is conservative but not perfect; names and
proprietary code without configured sensitive terms may remain. Always review the
outbound preview before enabling automatic submission on private data.

## 6. Cost estimation methodology

- Token estimate: characters / 4 (rounded up), including system prompt, JSON schema
  and redacted payload. Preview output tokens default 600 capped by `max_tokens`.
- Estimated cost = prompt_tokens × configured input USD/million + output_tokens ×
  configured output USD/million. If either rate is missing, cost is `null` and
  `pricing_configured=false`. No hardcoded prices.
- Preview reports both expected (`estimated_cost_usd`) and upper-bound
  (`estimated_cost_upper_usd` using `max_tokens`).
- Budget enforcement reserves each request's upper-bound cost before dispatch and
  records actual usage cost after completion; when the next request would exceed the
  budget the job stops with status `budget_exceeded` and remaining tasks stay pending
  for resume. A configured budget requires configured pricing (clear error otherwise).
- Actual spend is stored per request in `semantic_usage` and aggregated in
  `semantic_jobs.spent_usd`.

## 7. Test results

`cargo test --quiet` on 2026-12-16: **73 passed, 0 failed** (includes existing project
tests and new semantic/redaction/tasks/inference tests). No external inference was
called. New tests cover:
- multiple objectives in one session, interrupted session, correction followed by
  resolution, changed requirement, system continuation summary, duplicate user
  records, apparent completion without tests, failed test → passing test, missing
  repository info, sensitive content;
- schema validation (invalid JSON, unknown fields, empty evidence, forbidden
  `verified` status, hallucinated event refs), mock invalid output modes;
- redaction stable placeholders, outbound preview safety, privacy blocking + opt-in;
- preview modes and pricing-unavailable behavior; cost estimate and upper bound;
- cache reuse + invalidation on model/prompt/version changes; retry failed task;
- budget enforcement (zero requests when over budget); cancellation;
- synthetic demo + cross-task observed/inferred findings separation and evidence links;
- migration idempotency and existing database tests.

## 8. Example output from synthetic fixtures

Captured from `semantic::demo::run_synthetic_demo()` (fabricated fixtures, mock backend):

```json
{
  "preview": {
    "mode": "all",
    "eligible_tasks": 12,
    "excluded_tasks": 1,
    "selected_tasks": 12,
    "estimated_input_tokens": 19057,
    "estimated_output_tokens": 4800,
    "estimated_cost_usd": 0.0191285,
    "pricing_configured": true,
    "budget_usd": 10.0,
    "within_budget": true,
    "would_run": 11,
    "cached_tasks": 0,
    "blocked_tasks": 1,
    "privacy": {
      "high_risk_tasks": 1,
      "medium_risk_tasks": 0,
      "low_risk_tasks": 11,
      "blocked_tasks": 1,
      "total_replacements": 10,
      "counts": {
        "absolute_path": 2,
        "api_key": 4,
        "email": 2,
        "private_url": 2
      }
    }
  },
  "job": {
    "status": "completed",
    "tasks_total": 12,
    "tasks_completed": 11,
    "tasks_failed": 0,
    "tasks_skipped": 0,
    "tasks_blocked": 1,
    "cache_hits": 0,
    "spent_usd": 0.0131045
  },
  "findings": [
    {
      "finding_type": "repeated_requirement_inferred",
      "classification": "inferred",
      "origin": "model",
      "support_count": 11
    },
    {
      "finding_type": "recurring_failure_category",
      "classification": "observed",
      "origin": "deterministic",
      "support_count": 4
    },
    {
      "finding_type": "candidate_executable_environment_observed",
      "classification": "observed",
      "origin": "deterministic",
      "support_count": 4
    }
  ]
}
```
Sensitive fixture preview (redacted; blocked by default):
```json
{
  "redaction_report": {
    "risk_level": "high",
    "blocked_for_automatic": true,
    "block_reasons": ["api_key detected and redacted", "email detected and redacted", "private_url detected and redacted", "absolute_path detected and redacted"],
    "counts": {"api_key": 4, "email": 2, "private_url": 2, "absolute_path": 2}
  },
  "request_preview": {
    "model": "mock-semantic-v1",
    "messages": [
      {"role": "system", "content": "...untrusted historical transcript data..."},
      {"role": "user", "content": "...[REDACTED_API_KEY_1] ... [REDACTED_EMAIL_1] ... [REDACTED_PATH_1] ... [REDACTED_PRIVATE_URL_1]..."}
    ],
    "response_format": {"type": "json_schema", "json_schema": {"name": "palinex_task_semantic", "schema": {}}}
  }
}
```

## 9. Remaining limitations

- Task segmentation and deterministic category labels are heuristics; semantic pass
  enriches categories/claims but task boundaries are not independently validated.
- Tool result pairing is FIFO within a task range. It does not use `events.tool_call_id` yet.
- Evidence uses the preview in `events.content`. It does not read the full text in
  `event_bodies` yet.
- Cross-task relationships are bounded candidate links (degree ≤ 3), not merged tasks;
  transitive clusters can still exist as candidate graph components.
- Semantic findings marked `inferred`/`model` require human review; confidence is a
  simple documented support heuristic, not calibrated probability.
- Redaction scanners are manual (no regex crate) and may miss unusual secrets/names;
  outbound preview review remains recommended before automatic submission.
- Pricing is user-configured; preview token estimate is approximate (chars/4).
- Real Fireworks network path is unit-tested for request construction/config/cost
  math but was intentionally not exercised against the live API during development.
- `MockBackend` output is synthetic and not evidence of model quality.

## 10. Frontend integration instructions

Do not redesign the existing UI; add a semantic panel using the routes above:
1. Call `GET /api/semantic/status` to show model, pricing, budget, analyzed counts and
   whether Fireworks is configured. When not configured, show Preview/Rebuild/Demo
   actions and disable real job execution with an explanation.
2. Mode selector (Preview, Selected sessions, Recent, Historical, High-value,
   Representative sample). Send `AnalysisRequest` to `POST /api/semantic/preview`.
   Show eligible/excluded counts, token estimate, estimated cost or "pricing not
   configured", budget check, blocked task count and per-task risk/cache badges.
3. For a selected task call `GET /api/semantic/tasks/{task_key}/preview` and render the
   redacted `request_preview` before any submission; show `redaction_report`.
4. On Run, `POST /api/semantic/jobs`; poll `GET /api/semantic/jobs/{job_id}` for
   progress/counters/status; provide Cancel (`/cancel`), Resume (`/resume`) and Retry
   failed (`/retry`) controls. Display `spent_usd` vs `budget_usd` and
   `tasks_blocked/failed`.
5. Task list/detail from `/api/semantic/tasks` and `/api/semantic/tasks/{task_key}`;
   label outcomes as claims (`claimed_resolved` etc.) and show
   `verification_status`/missing evidence as unverified.
6. Findings from `/api/semantic/findings`, visually separated into **Observed**
   (`classification=observed`, deterministic) and **Model-inferred**
   (`classification=inferred`, origin=model); each finding links to supporting task
   keys/event IDs. Call `POST /api/semantic/findings/aggregate` after analysis.
7. Add a Demo button calling `POST /api/semantic/demo` for synthetic verification.
