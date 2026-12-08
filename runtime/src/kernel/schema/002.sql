-- Schema version 2: artifact inventory and current budget snapshot.
CREATE TABLE artifacts (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE RESTRICT,
    kind_json TEXT NOT NULL CHECK(json_valid(kind_json)),
    byte_count INTEGER NOT NULL CHECK(byte_count >= 0),
    content_json TEXT CHECK(content_json IS NULL OR json_valid(content_json)),
    CHECK(content_json IS NULL OR byte_count = length(CAST(content_json AS BLOB)))
);
CREATE INDEX artifacts_run ON artifacts(run_id, id);
CREATE TABLE budgets (
    run_id TEXT PRIMARY KEY REFERENCES runs(id) ON DELETE RESTRICT,
    tokens_used INTEGER NOT NULL CHECK(tokens_used >= 0),
    tokens_limit INTEGER NOT NULL CHECK(tokens_limit >= 0),
    tool_calls_used INTEGER NOT NULL CHECK(tool_calls_used >= 0),
    tool_calls_limit INTEGER NOT NULL CHECK(tool_calls_limit >= 0),
    elapsed_ms INTEGER NOT NULL CHECK(elapsed_ms >= 0),
    deadline_ms INTEGER NOT NULL CHECK(deadline_ms >= 0)
);
