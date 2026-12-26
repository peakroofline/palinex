-- Palinex covering and timestamp performance indexes (011_perf_indexes.sql)
-- Eliminates full-table scans over wide events.content blobs for attribution,
-- evolution, insights, and environment discovery.

CREATE INDEX IF NOT EXISTS idx_events_session_type_error
    ON events(session_id, event_type, is_error);

CREATE INDEX IF NOT EXISTS idx_events_timestamp
    ON events(timestamp);

CREATE INDEX IF NOT EXISTS idx_tool_calls_timestamp
    ON tool_calls(timestamp);

CREATE INDEX IF NOT EXISTS idx_tool_calls_session_tool_error
    ON tool_calls(session_id, tool_name, is_error);
