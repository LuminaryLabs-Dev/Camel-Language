-- R04: society execution journal and linked R02 job attempts.
CREATE TABLE society_meta (
    id INTEGER PRIMARY KEY CHECK(id=1),
    dispatch_enabled INTEGER NOT NULL CHECK(dispatch_enabled IN (0,1))
);
INSERT INTO society_meta VALUES(1,1);
CREATE TABLE society_runs (
    id TEXT PRIMARY KEY,
    registry_id TEXT NOT NULL CHECK(length(registry_id)=64),
    registry_json TEXT NOT NULL CHECK(json_valid(registry_json)),
    status TEXT NOT NULL CHECK(status IN ('running','accepted','blocked')),
    created_ms INTEGER NOT NULL,
    completed_ms INTEGER,
    report_json TEXT CHECK(report_json IS NULL OR json_valid(report_json)),
    report_digest TEXT,
    CHECK((status='running')=(report_json IS NULL)),
    CHECK((report_json IS NULL)=(report_digest IS NULL)),
    CHECK((completed_ms IS NULL)=(report_json IS NULL))
);
CREATE INDEX society_runs_order ON society_runs(created_ms DESC,id DESC);
CREATE TABLE society_attempts (
    society_id TEXT NOT NULL REFERENCES society_runs(id),
    task_key TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 1 AND 4),
    job_id TEXT NOT NULL UNIQUE REFERENCES durable_jobs(id),
    PRIMARY KEY(society_id,task_key,ordinal)
);
CREATE TABLE society_events (
    society_id TEXT NOT NULL REFERENCES society_runs(id),
    sequence INTEGER NOT NULL CHECK(sequence>0),
    timestamp_ms INTEGER NOT NULL,
    data_json TEXT NOT NULL CHECK(json_valid(data_json)),
    PRIMARY KEY(society_id,sequence)
);
CREATE TRIGGER society_terminal_immutable BEFORE UPDATE ON society_runs
WHEN OLD.status<>'running'
BEGIN SELECT RAISE(ABORT,'society terminal result is immutable'); END;
CREATE TRIGGER society_attempts_immutable_update BEFORE UPDATE ON society_attempts
BEGIN SELECT RAISE(ABORT,'society attempt links are immutable'); END;
CREATE TRIGGER society_attempts_immutable_delete BEFORE DELETE ON society_attempts
BEGIN SELECT RAISE(ABORT,'society attempt links are immutable'); END;
CREATE TRIGGER society_events_immutable_update BEFORE UPDATE ON society_events
BEGIN SELECT RAISE(ABORT,'society events are immutable'); END;
CREATE TRIGGER society_events_immutable_delete BEFORE DELETE ON society_events
BEGIN SELECT RAISE(ABORT,'society events are immutable'); END;
