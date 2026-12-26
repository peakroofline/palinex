-- Derived project facts, reused until the evidence fingerprint changes.
CREATE TABLE IF NOT EXISTS prepared_facts (
    key TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    payload TEXT NOT NULL
);
