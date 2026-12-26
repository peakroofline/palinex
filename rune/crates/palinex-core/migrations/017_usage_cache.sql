-- Decoded token usage per source database, so unchanged files are not read again.
CREATE TABLE IF NOT EXISTS usage_cache (
    file_path TEXT PRIMARY KEY,
    stamp TEXT NOT NULL,
    data BLOB NOT NULL
);
