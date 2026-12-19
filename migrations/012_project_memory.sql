-- Palinex durable project memory schema (012_project_memory.sql)
-- Incremental and idempotent. Stores compact, evidence-backed knowledge
-- records derived from local programming sessions plus separate evidence links
-- and incremental processing watermarks.

CREATE TABLE IF NOT EXISTS project_memory (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    canonical_project_id INTEGER NOT NULL,
    knowledge_key TEXT NOT NULL,
    kind TEXT NOT NULL,
    normalized_content TEXT NOT NULL,
    display_content TEXT NOT NULL,
    evidence_count INTEGER NOT NULL DEFAULT 1,
    distinct_session_count INTEGER NOT NULL DEFAULT 1,
    first_observed_at TEXT,
    last_observed_at TEXT,
    last_confirmed_at TEXT,
    confidence TEXT NOT NULL DEFAULT 'medium',
    freshness_state TEXT NOT NULL DEFAULT 'observed',
    user_confirmation_state TEXT NOT NULL DEFAULT 'none',
    superseded_by TEXT,
    extraction_version INTEGER NOT NULL DEFAULT 1,
    relevant_paths_json TEXT NOT NULL DEFAULT '[]',
    environment_scope TEXT NOT NULL DEFAULT 'project',
    evidence_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(canonical_project_id, knowledge_key)
);

CREATE INDEX IF NOT EXISTS idx_project_memory_project
    ON project_memory(canonical_project_id);
CREATE INDEX IF NOT EXISTS idx_project_memory_kind
    ON project_memory(kind);
CREATE INDEX IF NOT EXISTS idx_project_memory_freshness
    ON project_memory(freshness_state);
CREATE INDEX IF NOT EXISTS idx_project_memory_key
    ON project_memory(knowledge_key);

CREATE TABLE IF NOT EXISTS project_memory_evidence (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    memory_id INTEGER NOT NULL REFERENCES project_memory(id) ON DELETE CASCADE,
    session_id TEXT,
    event_id INTEGER,
    role TEXT,
    observed_at TEXT,
    snippet TEXT NOT NULL DEFAULT '',
    outcome TEXT NOT NULL DEFAULT 'outcome_unavailable',
    created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_project_memory_evidence_unique
    ON project_memory_evidence(memory_id, session_id, event_id);
CREATE INDEX IF NOT EXISTS idx_project_memory_evidence_memory
    ON project_memory_evidence(memory_id);
CREATE INDEX IF NOT EXISTS idx_project_memory_evidence_session
    ON project_memory_evidence(session_id);

CREATE TABLE IF NOT EXISTS project_memory_watermarks (
    canonical_project_id INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    event_count INTEGER NOT NULL DEFAULT 0,
    last_event_id INTEGER NOT NULL DEFAULT 0,
    extraction_version INTEGER NOT NULL DEFAULT 1,
    processed_at TEXT NOT NULL,
    PRIMARY KEY (canonical_project_id, session_id)
);

CREATE TABLE IF NOT EXISTS project_memory_meta (
    canonical_project_id INTEGER NOT NULL,
    meta_key TEXT NOT NULL,
    meta_value TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (canonical_project_id, meta_key)
);
