-- Palinex Context A/B Arena schema (009_context_ab.sql)
-- Incremental and idempotent. Links a baseline arena run and an optimized
-- arena run (with injected artifact or custom system context) without
-- altering arena_results uniqueness constraints.

CREATE TABLE IF NOT EXISTS arena_ab_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    benchmark_id INTEGER NOT NULL REFERENCES benchmarks(id) ON DELETE CASCADE,
    baseline_run_id INTEGER NOT NULL REFERENCES arena_runs(id) ON DELETE CASCADE,
    optimized_run_id INTEGER NOT NULL REFERENCES arena_runs(id) ON DELETE CASCADE,
    artifact_id INTEGER,
    artifact_title TEXT,
    context_preview TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_arena_ab_runs_benchmark
    ON arena_ab_runs(benchmark_id);
CREATE INDEX IF NOT EXISTS idx_arena_ab_runs_created
    ON arena_ab_runs(created_at);
