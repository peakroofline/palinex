-- Keep the full text of every event. events.content stays the preview that
-- search and reports read. A row here exists only when the preview is cut.
CREATE TABLE IF NOT EXISTS event_bodies (
    event_id INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
    body BLOB NOT NULL                   -- zstd, UTF-8 text
);

-- Characters in the full text. NULL for rows that an older version wrote.
ALTER TABLE events ADD COLUMN full_len INTEGER;
-- The same id is on a tool call and on its result.
ALTER TABLE events ADD COLUMN tool_call_id TEXT;

ALTER TABLE sessions ADD COLUMN parent_session_id TEXT;
ALTER TABLE sessions ADD COLUMN parent_kind TEXT;      -- 'subagent' or 'fork'
ALTER TABLE sessions ADD COLUMN git_branch TEXT;
ALTER TABLE sessions ADD COLUMN git_commit TEXT;
ALTER TABLE sessions ADD COLUMN git_source TEXT;       -- 'logged' or 'observed'
ALTER TABLE sessions ADD COLUMN project_missing_reason TEXT;

CREATE INDEX IF NOT EXISTS idx_sessions_parent
    ON sessions(parent_session_id) WHERE parent_session_id IS NOT NULL;

-- The next scan replaces this for every log that still exists.
UPDATE sessions SET project_missing_reason = 'log_not_read_again'
WHERE project_id IS NULL;
