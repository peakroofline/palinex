-- Resumed and forked Claude Code sessions copy earlier responses into a new
-- log file. Each response is billed once, so one session owns its usage.
CREATE TABLE IF NOT EXISTS claude_usage_owners (
    response_key TEXT PRIMARY KEY,
    session_id TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_claude_usage_owners_session
    ON claude_usage_owners(session_id);
