-- Projects the user removed from the index. Scans skip their sessions and
-- remember the log files, so a restored project can be indexed again.
CREATE TABLE IF NOT EXISTS removed_projects (
    root_key TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    root_path TEXT NOT NULL,
    removed_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS removed_project_files (
    root_key TEXT NOT NULL REFERENCES removed_projects(root_key) ON DELETE CASCADE,
    file_path TEXT NOT NULL,
    PRIMARY KEY (root_key, file_path)
);
