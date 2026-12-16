-- Palinex optimizer artifacts schema (006_optimizer_artifacts.sql)
-- Incremental and idempotent. Stores generated drafts, diffs, and evidence links
-- without duplicating raw transcripts.

CREATE TABLE IF NOT EXISTS generated_artifacts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER REFERENCES projects(id) ON DELETE SET NULL,
    artifact_type TEXT NOT NULL,
    target_path TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    previous_content TEXT,
    diff_text TEXT NOT NULL DEFAULT '',
    token_estimate INTEGER NOT NULL DEFAULT 0,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'draft',
    created_at TEXT NOT NULL,
    applied_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_generated_artifacts_project
    ON generated_artifacts(project_id);
CREATE INDEX IF NOT EXISTS idx_generated_artifacts_type
    ON generated_artifacts(artifact_type);
CREATE INDEX IF NOT EXISTS idx_generated_artifacts_status
    ON generated_artifacts(status);
CREATE INDEX IF NOT EXISTS idx_generated_artifacts_created
    ON generated_artifacts(created_at);

CREATE TABLE IF NOT EXISTS artifact_evidence_links (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    artifact_id INTEGER NOT NULL REFERENCES generated_artifacts(id) ON DELETE CASCADE,
    project_id INTEGER,
    session_id TEXT,
    event_id INTEGER,
    evidence_kind TEXT NOT NULL DEFAULT 'evidence',
    evidence_id TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_artifact_evidence_links_artifact
    ON artifact_evidence_links(artifact_id);
CREATE INDEX IF NOT EXISTS idx_artifact_evidence_links_project
    ON artifact_evidence_links(project_id);
CREATE INDEX IF NOT EXISTS idx_artifact_evidence_links_session
    ON artifact_evidence_links(session_id);
CREATE INDEX IF NOT EXISTS idx_artifact_evidence_links_event
    ON artifact_evidence_links(event_id);
