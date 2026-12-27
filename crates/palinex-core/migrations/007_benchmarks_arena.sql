-- Palinex Benchmark Studio & Live Arena schema (007_benchmarks_arena.sql)
-- Incremental and idempotent. Benchmark tasks keep public prompts/starter code
-- separate from hidden verification specs and reference solutions in the API.

CREATE TABLE IF NOT EXISTS benchmarks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    description TEXT,
    version TEXT NOT NULL DEFAULT '1',
    origin TEXT NOT NULL DEFAULT 'synthetic',
    language TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS benchmark_tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    benchmark_id INTEGER NOT NULL REFERENCES benchmarks(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    category TEXT,
    difficulty TEXT,
    origin TEXT NOT NULL DEFAULT 'synthetic',
    source_session_id TEXT,
    prompt TEXT NOT NULL,
    starter_code TEXT,
    constraints_json TEXT NOT NULL DEFAULT '[]',
    verification_type TEXT NOT NULL,
    verification_spec_json TEXT NOT NULL DEFAULT '{}',
    reference_solution TEXT,
    validation_status TEXT NOT NULL DEFAULT 'draft',
    validation_report_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_benchmark_tasks_benchmark
    ON benchmark_tasks(benchmark_id);
CREATE INDEX IF NOT EXISTS idx_benchmark_tasks_category
    ON benchmark_tasks(category);
CREATE INDEX IF NOT EXISTS idx_benchmark_tasks_source_session
    ON benchmark_tasks(source_session_id);

CREATE TABLE IF NOT EXISTS arena_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    benchmark_id INTEGER REFERENCES benchmarks(id),
    status TEXT NOT NULL DEFAULT 'queued',
    models_json TEXT NOT NULL DEFAULT '[]',
    attempts_per_task INTEGER NOT NULL DEFAULT 1,
    concurrency INTEGER NOT NULL DEFAULT 1,
    max_output_tokens INTEGER NOT NULL DEFAULT 512,
    spend_limit_usd REAL,
    total_requests INTEGER NOT NULL DEFAULT 0,
    completed_requests INTEGER NOT NULL DEFAULT 0,
    estimated_cost_usd REAL NOT NULL DEFAULT 0.0,
    started_at TEXT,
    finished_at TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_arena_runs_benchmark
    ON arena_runs(benchmark_id);
CREATE INDEX IF NOT EXISTS idx_arena_runs_created
    ON arena_runs(created_at);

CREATE TABLE IF NOT EXISTS arena_results (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES arena_runs(id) ON DELETE CASCADE,
    task_id INTEGER NOT NULL REFERENCES benchmark_tasks(id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    attempt INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL,
    response_text TEXT,
    verifier_output_json TEXT NOT NULL DEFAULT '{}',
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0.0,
    error_message TEXT,
    created_at TEXT NOT NULL,
    -- Model that answered; a router such as `auto` picks one per request.
    served_model TEXT,
    UNIQUE(run_id, task_id, model, attempt)
);

CREATE INDEX IF NOT EXISTS idx_arena_results_run
    ON arena_results(run_id);
CREATE INDEX IF NOT EXISTS idx_arena_results_run_model
    ON arena_results(run_id, model);
CREATE INDEX IF NOT EXISTS idx_arena_results_task
    ON arena_results(task_id);
