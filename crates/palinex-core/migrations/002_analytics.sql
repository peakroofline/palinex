-- Palinex incremental analytics and intelligence schema (002_analytics.sql)

CREATE TABLE IF NOT EXISTS insight_findings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    scope_key TEXT NOT NULL DEFAULT 'default',
    insight_type TEXT NOT NULL,
    category TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    classification TEXT NOT NULL DEFAULT 'observation',
    project_id INTEGER REFERENCES projects(id),
    source TEXT,
    model TEXT,
    period_start TEXT,
    period_end TEXT,
    metric_value REAL,
    baseline_value REAL,
    sample_size INTEGER NOT NULL DEFAULT 0,
    eligible_population INTEGER NOT NULL DEFAULT 0,
    coverage REAL,
    evidence_json TEXT NOT NULL DEFAULT '[]',
    confidence_rationale TEXT,
    suggested_action TEXT,
    verification_method TEXT,
    generated_at TEXT NOT NULL,
    analysis_version TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_insight_findings_scope ON insight_findings(scope_key, category);
CREATE INDEX IF NOT EXISTS idx_insight_findings_generated ON insight_findings(generated_at);

CREATE TABLE IF NOT EXISTS scan_issues (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    source_name TEXT,
    file_path TEXT,
    message TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_scan_issues_created ON scan_issues(created_at);

CREATE INDEX IF NOT EXISTS idx_model_usage_day_model ON model_usage(day, model);
CREATE INDEX IF NOT EXISTS idx_sessions_project_started ON sessions(project_id, started_at);
CREATE INDEX IF NOT EXISTS idx_sessions_source_started ON sessions(source_name, started_at);
CREATE INDEX IF NOT EXISTS idx_tool_calls_session ON tool_calls(session_id);
CREATE INDEX IF NOT EXISTS idx_tool_calls_timestamp ON tool_calls(timestamp);
CREATE INDEX IF NOT EXISTS idx_events_timestamp ON events(timestamp);
