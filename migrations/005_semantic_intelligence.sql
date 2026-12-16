-- Palinex semantic intelligence schema (005_semantic_intelligence.sql)
-- Task-level inventory, semantic analysis cache/jobs/usage, bounded relationships,
-- and cross-task findings. Never stores raw outbound payloads or provider responses
-- beyond validated structured task results.

ALTER TABLE tasks ADD COLUMN task_key TEXT;
ALTER TABLE tasks ADD COLUMN session_id TEXT;
ALTER TABLE tasks ADD COLUMN event_start_seq INTEGER;
ALTER TABLE tasks ADD COLUMN event_end_seq INTEGER;
ALTER TABLE tasks ADD COLUMN source_name TEXT;
ALTER TABLE tasks ADD COLUMN model_configs_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN requirements_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN technologies_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN components_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN attempt_count INTEGER NOT NULL DEFAULT 1;
ALTER TABLE tasks ADD COLUMN human_interventions_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN failure_categories_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE tasks ADD COLUMN resolution_evidence_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE tasks ADD COLUMN outcome_classification TEXT NOT NULL DEFAULT 'inconclusive';
ALTER TABLE tasks ADD COLUMN reusability TEXT NOT NULL DEFAULT 'unknown';
ALTER TABLE tasks ADD COLUMN verification_readiness_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE tasks ADD COLUMN confidence REAL NOT NULL DEFAULT 0.0;
ALTER TABLE tasks ADD COLUMN confidence_rationale TEXT;
ALTER TABLE tasks ADD COLUMN provenance_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE tasks ADD COLUMN semantic_status TEXT NOT NULL DEFAULT 'unanalyzed';
ALTER TABLE tasks ADD COLUMN semantic_result_json TEXT;
ALTER TABLE tasks ADD COLUMN analysis_cache_key TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_task_key
    ON tasks(task_key) WHERE task_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tasks_session ON tasks(session_id);
CREATE INDEX IF NOT EXISTS idx_tasks_project ON tasks(project_id);
CREATE INDEX IF NOT EXISTS idx_tasks_semantic_status ON tasks(semantic_status);

CREATE TABLE IF NOT EXISTS task_events (
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    event_id INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    evidence_role TEXT NOT NULL,
    PRIMARY KEY (task_id, event_id)
);

CREATE INDEX IF NOT EXISTS idx_task_events_event ON task_events(event_id);

CREATE TABLE IF NOT EXISTS task_relationships (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    to_task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    relation_type TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 0.0,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'candidate',
    created_at TEXT NOT NULL,
    UNIQUE(from_task_id, to_task_id, relation_type)
);

CREATE INDEX IF NOT EXISTS idx_task_relationships_from ON task_relationships(from_task_id);
CREATE INDEX IF NOT EXISTS idx_task_relationships_to ON task_relationships(to_task_id);

CREATE TABLE IF NOT EXISTS semantic_jobs (
    id TEXT PRIMARY KEY,
    mode TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    config_json TEXT NOT NULL,
    budget_usd REAL,
    spent_usd REAL NOT NULL DEFAULT 0.0,
    estimated_cost_usd REAL,
    pricing_configured INTEGER NOT NULL DEFAULT 0,
    tasks_total INTEGER NOT NULL DEFAULT 0,
    tasks_completed INTEGER NOT NULL DEFAULT 0,
    tasks_failed INTEGER NOT NULL DEFAULT 0,
    tasks_skipped INTEGER NOT NULL DEFAULT 0,
    tasks_blocked INTEGER NOT NULL DEFAULT 0,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    error TEXT
);

CREATE INDEX IF NOT EXISTS idx_semantic_jobs_created ON semantic_jobs(created_at);

CREATE TABLE IF NOT EXISTS semantic_task_runs (
    job_id TEXT NOT NULL REFERENCES semantic_jobs(id) ON DELETE CASCADE,
    task_key TEXT NOT NULL,
    cache_key TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    result_json TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (job_id, task_key)
);

CREATE INDEX IF NOT EXISTS idx_semantic_task_runs_status ON semantic_task_runs(job_id, status);
CREATE INDEX IF NOT EXISTS idx_semantic_task_runs_task ON semantic_task_runs(task_key);

CREATE TABLE IF NOT EXISTS semantic_usage (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT,
    task_key TEXT,
    model TEXT,
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd REAL,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    cache_hit INTEGER NOT NULL DEFAULT 0,
    usage_estimated INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_semantic_usage_job ON semantic_usage(job_id);
CREATE INDEX IF NOT EXISTS idx_semantic_usage_created ON semantic_usage(created_at);

CREATE TABLE IF NOT EXISTS semantic_findings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    finding_type TEXT NOT NULL,
    category TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    classification TEXT NOT NULL,
    evidence_task_ids_json TEXT NOT NULL DEFAULT '[]',
    evidence_event_ids_json TEXT NOT NULL DEFAULT '[]',
    support_count INTEGER NOT NULL DEFAULT 0,
    confidence REAL NOT NULL DEFAULT 0.0,
    payload_json TEXT NOT NULL DEFAULT '{}',
    config_hash TEXT NOT NULL DEFAULT 'default',
    generated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_semantic_findings_type ON semantic_findings(finding_type);
CREATE INDEX IF NOT EXISTS idx_semantic_findings_config ON semantic_findings(config_hash);

CREATE INDEX IF NOT EXISTS idx_analysis_cache_prompt_model
    ON analysis_cache(prompt_version, model);
