-- Palinex historical analytics expression indexes (003_analytics_indexes.sql)

CREATE INDEX IF NOT EXISTS idx_sessions_started_day ON sessions(substr(started_at, 1, 10));
CREATE INDEX IF NOT EXISTS idx_events_timestamp_day ON events(substr(timestamp, 1, 10));
CREATE INDEX IF NOT EXISTS idx_tool_calls_timestamp_day ON tool_calls(substr(timestamp, 1, 10));
CREATE INDEX IF NOT EXISTS idx_tool_calls_session_error ON tool_calls(session_id, is_error);
CREATE INDEX IF NOT EXISTS idx_sessions_source_project_day ON sessions(source_name, project_id, substr(started_at, 1, 10));
