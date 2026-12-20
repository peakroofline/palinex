-- Palinex actionable workflow diagnostics / remediation schema (013_remediation.sql)
-- Incremental and idempotent. Stores normalized, evidence-backed recommendations
-- with reviewable configuration suggestions and follow-up measurement state.

CREATE TABLE IF NOT EXISTS remediation_recommendations (
    recommendation_id TEXT PRIMARY KEY,
    category TEXT NOT NULL,
    project_id INTEGER,
    harness_scope TEXT,
    model_provider_scope TEXT,
    problem_description TEXT NOT NULL,
    evidence_refs_json TEXT NOT NULL DEFAULT '[]',
    eligible_population INTEGER NOT NULL DEFAULT 0,
    observation_period TEXT,
    observed_impact TEXT NOT NULL,
    proposed_intervention TEXT NOT NULL,
    config_suggestion_json TEXT,
    expected_tradeoffs TEXT NOT NULL,
    verification_method TEXT NOT NULL,
    confidence TEXT NOT NULL,
    state TEXT NOT NULL,
    baseline_metric_json TEXT,
    followup_status TEXT,
    followup_summary TEXT,
    recurrence_count INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_remediation_category
    ON remediation_recommendations(category);
CREATE INDEX IF NOT EXISTS idx_remediation_project
    ON remediation_recommendations(project_id);
CREATE INDEX IF NOT EXISTS idx_remediation_state
    ON remediation_recommendations(state);
CREATE INDEX IF NOT EXISTS idx_remediation_updated
    ON remediation_recommendations(updated_at);
