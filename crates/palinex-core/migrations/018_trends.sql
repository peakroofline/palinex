-- Facts for the Trends page, derived from events and git. One row per session
-- or repository, rebuilt only when its stamp changes.
CREATE TABLE IF NOT EXISTS trend_sessions (
    session_id TEXT PRIMARY KEY,
    stamp TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS trend_repos (
    repo TEXT PRIMARY KEY,
    stamp TEXT NOT NULL,
    payload TEXT NOT NULL
);
