-- Palinex telemetry integrity schema (004_telemetry_integrity.sql)

CREATE TABLE IF NOT EXISTS event_metadata (
    event_id INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    provenance TEXT NOT NULL DEFAULT 'unknown',
    provenance_reason TEXT,
    content_hash TEXT,
    is_duplicate INTEGER NOT NULL DEFAULT 0,
    duplicate_of_seq INTEGER,
    duplicate_kind TEXT,
    interaction_intent TEXT NOT NULL DEFAULT 'unknown_intent',
    intent_confidence REAL NOT NULL DEFAULT 0.0,
    intent_classification TEXT NOT NULL DEFAULT 'inferred',
    intent_version TEXT,
    error_source TEXT,
    classification_version TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_event_metadata_session ON event_metadata(session_id);
CREATE INDEX IF NOT EXISTS idx_event_metadata_provenance ON event_metadata(provenance);
CREATE INDEX IF NOT EXISTS idx_event_metadata_intent ON event_metadata(interaction_intent);
CREATE INDEX IF NOT EXISTS idx_event_metadata_duplicate ON event_metadata(duplicate_kind);

CREATE TABLE IF NOT EXISTS session_intervention_metrics (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    raw_user_messages INTEGER NOT NULL DEFAULT 0,
    human_authored_messages INTEGER NOT NULL DEFAULT 0,
    candidate_human_messages INTEGER NOT NULL DEFAULT 0,
    human_task_messages INTEGER NOT NULL DEFAULT 0,
    human_control_messages INTEGER NOT NULL DEFAULT 0,
    candidate_retries INTEGER NOT NULL DEFAULT 0,
    candidate_corrections INTEGER NOT NULL DEFAULT 0,
    candidate_requirement_changes INTEGER NOT NULL DEFAULT 0,
    candidate_rejections INTEGER NOT NULL DEFAULT 0,
    continuation_requests INTEGER NOT NULL DEFAULT 0,
    interruptions INTEGER NOT NULL DEFAULT 0,
    unknown_intent_messages INTEGER NOT NULL DEFAULT 0,
    empty_messages INTEGER NOT NULL DEFAULT 0,
    duplicate_ingestion INTEGER NOT NULL DEFAULT 0,
    repeated_content INTEGER NOT NULL DEFAULT 0,
    non_human_messages INTEGER NOT NULL DEFAULT 0,
    classification_version TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_intervention_version ON session_intervention_metrics(classification_version);

CREATE TABLE IF NOT EXISTS project_identity (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    canonical_project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    canonical_key TEXT NOT NULL,
    identity_reason TEXT NOT NULL,
    identity_confidence REAL NOT NULL DEFAULT 1.0,
    worktree_parent_id INTEGER REFERENCES projects(id),
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_project_identity_canonical ON project_identity(canonical_project_id);
CREATE INDEX IF NOT EXISTS idx_project_identity_key ON project_identity(canonical_key);

CREATE TABLE IF NOT EXISTS project_path_aliases (
    alias_path TEXT PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    canonical_project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    alias_reason TEXT NOT NULL,
    created_at TEXT NOT NULL
);
