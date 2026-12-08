-- R02 durable execution; independent logical jobs with fenced attempts.
CREATE TABLE durable_meta (
    id INTEGER PRIMARY KEY CHECK(id=1),
    execution_enabled INTEGER NOT NULL CHECK(execution_enabled IN (0,1))
);
INSERT INTO durable_meta VALUES(1,1);
CREATE TABLE durable_jobs (
    id TEXT PRIMARY KEY,
    spec_json TEXT NOT NULL CHECK(json_valid(spec_json)),
    status TEXT NOT NULL CHECK(status IN ('queued','running','suspended','blocked','succeeded','failed','cancelled')),
    created_ms INTEGER NOT NULL,
    deadline_ms INTEGER NOT NULL CHECK(deadline_ms > created_ms),
    available_ms INTEGER NOT NULL,
    cancel_requested INTEGER NOT NULL DEFAULT 0 CHECK(cancel_requested IN (0,1)),
    generation INTEGER NOT NULL DEFAULT 0 CHECK(generation >= 0),
    lease_token TEXT,
    lease_until_ms INTEGER,
    attempt_run_id TEXT REFERENCES runs(id),
    steps_used INTEGER NOT NULL DEFAULT 0 CHECK(steps_used >= 0),
    tasks_used INTEGER NOT NULL DEFAULT 0 CHECK(tasks_used >= 0),
    tools_used INTEGER NOT NULL DEFAULT 0 CHECK(tools_used >= 0),
    tokens_used INTEGER NOT NULL DEFAULT 0 CHECK(tokens_used >= 0),
    segment INTEGER NOT NULL DEFAULT 0 CHECK(segment >= 0),
    checkpoint_json TEXT CHECK(checkpoint_json IS NULL OR json_valid(checkpoint_json)),
    checkpoint_digest TEXT,
    result_json TEXT CHECK(result_json IS NULL OR json_valid(result_json)),
    result_digest TEXT,
    last_sequence INTEGER NOT NULL DEFAULT 0,
    CHECK((lease_token IS NULL) = (lease_until_ms IS NULL)),
    CHECK((status='running') = (lease_token IS NOT NULL)),
    CHECK((checkpoint_json IS NULL) = (checkpoint_digest IS NULL)),
    CHECK((result_json IS NULL) = (result_digest IS NULL))
);
CREATE INDEX durable_due ON durable_jobs(status,available_ms,id);
CREATE TABLE durable_effects (
    job_id TEXT NOT NULL REFERENCES durable_jobs(id) ON DELETE RESTRICT,
    effect_key TEXT NOT NULL,
    segment INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('tool','model','clock','audio_load','microphone','environment')),
    request_digest TEXT NOT NULL,
    repeatable INTEGER NOT NULL CHECK(repeatable IN (0,1)),
    state TEXT NOT NULL CHECK(state IN ('intent','confirmed','retry_authorized')),
    owner_generation INTEGER NOT NULL,
    seen_generation INTEGER NOT NULL,
    output_json TEXT CHECK(output_json IS NULL OR json_valid(output_json)),
    receipt_digest TEXT,
    PRIMARY KEY(job_id,effect_key),
    CHECK((state='confirmed') = (output_json IS NOT NULL)),
    CHECK((output_json IS NULL) = (receipt_digest IS NULL))
);
CREATE INDEX durable_effect_segment ON durable_effects(job_id,segment,state,seen_generation);
CREATE TABLE durable_events (
    job_id TEXT NOT NULL REFERENCES durable_jobs(id) ON DELETE RESTRICT,
    sequence INTEGER NOT NULL,
    timestamp_ms INTEGER NOT NULL,
    event_json TEXT NOT NULL CHECK(json_valid(event_json)),
    PRIMARY KEY(job_id,sequence)
);
CREATE TRIGGER durable_events_immutable_update BEFORE UPDATE ON durable_events
BEGIN SELECT RAISE(ABORT,'durable events are immutable'); END;
CREATE TRIGGER durable_events_immutable_delete BEFORE DELETE ON durable_events
BEGIN SELECT RAISE(ABORT,'durable events are immutable'); END;
CREATE TRIGGER durable_confirmed_immutable BEFORE UPDATE ON durable_effects
WHEN OLD.state='confirmed' AND (
    NEW.state<>OLD.state OR NEW.output_json<>OLD.output_json
    OR NEW.receipt_digest<>OLD.receipt_digest OR NEW.request_digest<>OLD.request_digest
    OR NEW.kind<>OLD.kind OR NEW.repeatable<>OLD.repeatable OR NEW.segment<>OLD.segment
    OR NEW.owner_generation<>OLD.owner_generation
)
BEGIN SELECT RAISE(ABORT,'confirmed receipt is immutable'); END;
CREATE TRIGGER durable_effects_immutable_delete BEFORE DELETE ON durable_effects
BEGIN SELECT RAISE(ABORT,'durable effects are immutable'); END;
