-- Threads of apps that run other agents, such as T3 Code. The app has the
-- title, branch and order. The sessions of the agents have the tokens.
CREATE TABLE IF NOT EXISTS app_threads (
    id TEXT PRIMARY KEY,
    app TEXT NOT NULL,                   -- 't3_code'
    title TEXT,
    branch TEXT,
    parent_thread_id TEXT,
    parent_run_id TEXT,
    parent_kind TEXT,                    -- 'subagent' or 'fork'
    pull_requests_json TEXT,
    created_at TEXT,
    updated_at TEXT
);

-- Position 0 is the first agent session of the thread.
CREATE TABLE IF NOT EXISTS app_thread_sessions (
    session_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES app_threads(id) ON DELETE CASCADE,
    position INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_app_thread_sessions_thread
    ON app_thread_sessions(thread_id, position);

-- One request of the user and the work that followed.
CREATE TABLE IF NOT EXISTS app_thread_runs (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES app_threads(id) ON DELETE CASCADE,
    session_id TEXT,
    ordinal INTEGER,
    status TEXT,                         -- 'completed', 'rolled_back', ...
    model TEXT,
    started_at TEXT,
    ended_at TEXT,
    checkpoint_ref TEXT,
    checkpoint_files_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_app_thread_runs_thread
    ON app_thread_runs(thread_id, ordinal);

-- A removed project takes its threads with it.
CREATE TRIGGER IF NOT EXISTS app_threads_follow_sessions AFTER DELETE ON sessions
BEGIN
    DELETE FROM app_thread_runs WHERE session_id = OLD.id;
    DELETE FROM app_thread_sessions WHERE session_id = OLD.id;
    DELETE FROM app_threads WHERE id NOT IN (SELECT thread_id FROM app_thread_sessions);
END;
