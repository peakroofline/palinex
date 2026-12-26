-- Palinex executable benchmarks schema (010_executable_benchmarks.sql)
-- Incremental and idempotent. Stores real fail-before/pass-after execution
-- proof and adversarial spec audit history.

CREATE TABLE IF NOT EXISTS environment_verifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    environment_id INTEGER NOT NULL REFERENCES environments(id) ON DELETE CASCADE,
    base_commit TEXT NOT NULL,
    end_commit TEXT,
    verify_cmd TEXT NOT NULL,
    execution_mode TEXT NOT NULL,
    test_patch TEXT,
    code_patch TEXT,
    fail_before_exit INTEGER,
    fail_before_output TEXT,
    pass_after_exit INTEGER,
    pass_after_output TEXT,
    verified_fail_to_pass INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    error_message TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_environment_verifications_env
    ON environment_verifications(environment_id, created_at);

CREATE TABLE IF NOT EXISTS benchmark_task_audits (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES benchmark_tasks(id) ON DELETE CASCADE,
    auditor_model TEXT NOT NULL,
    leakage_risk TEXT NOT NULL,
    underspecified_risk TEXT NOT NULL,
    verdict TEXT NOT NULL,
    issues_json TEXT NOT NULL DEFAULT '[]',
    notes TEXT,
    audited_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_benchmark_task_audits_task
    ON benchmark_task_audits(task_id, audited_at);
