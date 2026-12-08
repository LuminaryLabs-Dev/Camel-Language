-- SQLite schema version 1. Do not edit after acceptance; use a migration.
CREATE TABLE runs (
    id TEXT PRIMARY KEY,
    state TEXT NOT NULL CHECK(state IN ('created','running','cancel_requested','succeeded','failed','cancelled','interrupted')),
    created_ms INTEGER NOT NULL CHECK(created_ms >= 0),
    updated_ms INTEGER NOT NULL CHECK(updated_ms >= created_ms),
    last_sequence INTEGER NOT NULL DEFAULT 0 CHECK(last_sequence >= 0),
    error_json TEXT
);
CREATE TABLE events (
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE RESTRICT,
    sequence INTEGER NOT NULL CHECK(sequence > 0),
    timestamp_ms INTEGER NOT NULL CHECK(timestamp_ms >= 0),
    version INTEGER NOT NULL CHECK(version = 1),
    data_json TEXT NOT NULL CHECK(json_valid(data_json)),
    PRIMARY KEY(run_id, sequence)
);
CREATE TABLE operations (
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE RESTRICT,
    legacy_id INTEGER NOT NULL CHECK(legacy_id >= 0),
    entity_json TEXT NOT NULL CHECK(json_valid(entity_json)),
    kind_json TEXT NOT NULL CHECK(json_valid(kind_json)),
    finished INTEGER NOT NULL DEFAULT 0 CHECK(finished IN (0,1)),
    PRIMARY KEY(run_id, legacy_id),
    UNIQUE(entity_json)
);
CREATE INDEX runs_order ON runs(created_ms DESC, id DESC);
CREATE TRIGGER legal_run_state BEFORE UPDATE OF state ON runs
WHEN OLD.state <> NEW.state AND NOT (
    (OLD.state = 'created' AND NEW.state IN ('running','cancelled','failed'))
    OR (OLD.state = 'running' AND NEW.state IN ('cancel_requested','succeeded','failed','cancelled','interrupted'))
    OR (OLD.state = 'cancel_requested' AND NEW.state IN ('succeeded','failed','cancelled','interrupted'))
)
BEGIN SELECT RAISE(ABORT, 'illegal run transition'); END;
CREATE TRIGGER ordered_events BEFORE INSERT ON events
WHEN NEW.sequence <> (SELECT last_sequence + 1 FROM runs WHERE id = NEW.run_id)
BEGIN SELECT RAISE(ABORT, 'invalid event sequence'); END;
CREATE TRIGGER immutable_events_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are immutable'); END;
CREATE TRIGGER immutable_events_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are immutable'); END;
