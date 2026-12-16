-- Palinex Environment Lab schema (008_environments_lab.sql)
-- Extends the initial environments table with provenance and readiness fields.
-- Applied once by the schema_migrations runner; indexes and companion objects
-- use IF NOT EXISTS so re-running the migration body is safe after columns exist.

ALTER TABLE environments ADD COLUMN origin TEXT NOT NULL DEFAULT 'reconstructed';
ALTER TABLE environments ADD COLUMN source_session_id TEXT;
ALTER TABLE environments ADD COLUMN repo_path TEXT;
ALTER TABLE environments ADD COLUMN language TEXT;
ALTER TABLE environments ADD COLUMN verify_cmd TEXT;
ALTER TABLE environments ADD COLUMN checklist_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE environments ADD COLUMN docker_available INTEGER NOT NULL DEFAULT 0;
ALTER TABLE environments ADD COLUMN updated_at TEXT;

CREATE INDEX IF NOT EXISTS idx_environments_status ON environments(status);
CREATE INDEX IF NOT EXISTS idx_environments_project ON environments(project_id);
CREATE INDEX IF NOT EXISTS idx_environments_source_session ON environments(source_session_id);
CREATE INDEX IF NOT EXISTS idx_environments_origin ON environments(origin);
