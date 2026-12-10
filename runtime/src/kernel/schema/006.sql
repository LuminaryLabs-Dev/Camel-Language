-- R05: project control plane. No implicit execution or replay.
CREATE TABLE project_meta (
    id INTEGER PRIMARY KEY CHECK(id=1),
    dispatch_enabled INTEGER NOT NULL CHECK(dispatch_enabled IN (0,1))
);
-- Preserve the disabled dispatch state when an earlier kernel snapshot is migrated.
INSERT INTO project_meta
SELECT 1, CASE WHEN
    (SELECT execution_enabled FROM durable_meta WHERE id=1)=1
    AND (SELECT access_enabled FROM memory_meta WHERE id=1)=1
    AND (SELECT dispatch_enabled FROM society_meta WHERE id=1)=1
    THEN 1 ELSE 0 END;
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 128),
    state TEXT NOT NULL CHECK(state IN ('active','paused','retired')),
    interval_ms INTEGER CHECK(interval_ms BETWEEN 1000 AND 31536000000),
    next_due_ms INTEGER CHECK(next_due_ms>=0),
    max_passes INTEGER NOT NULL CHECK(max_passes BETWEEN 1 AND 100000),
    passes_started INTEGER NOT NULL DEFAULT 0 CHECK(passes_started BETWEEN 0 AND max_passes),
    created_ms INTEGER NOT NULL CHECK(created_ms>=0),
    CHECK((interval_ms IS NULL)=(next_due_ms IS NULL))
);
CREATE TABLE project_events (
    project_id TEXT NOT NULL REFERENCES projects(id),
    event_key TEXT NOT NULL CHECK(length(event_key) BETWEEN 1 AND 128),
    queued_ms INTEGER NOT NULL CHECK(queued_ms>=0),
    PRIMARY KEY(project_id,event_key)
);
CREATE TABLE project_passes (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    ordinal INTEGER NOT NULL CHECK(ordinal>0),
    event_key TEXT,
    scheduled_for_ms INTEGER CHECK(scheduled_for_ms>=0),
    state TEXT NOT NULL CHECK(state IN ('running','released','abandoned')),
    started_ms INTEGER NOT NULL CHECK(started_ms>=0),
    lease_until_ms INTEGER NOT NULL CHECK(lease_until_ms>started_ms),
    finished_ms INTEGER CHECK(finished_ms>=started_ms),
    CHECK((event_key IS NULL)<>(scheduled_for_ms IS NULL)),
    CHECK((state='running')=(finished_ms IS NULL)),
    UNIQUE(project_id,ordinal),
    UNIQUE(project_id,event_key),
    UNIQUE(project_id,scheduled_for_ms),
    FOREIGN KEY(project_id,event_key) REFERENCES project_events(project_id,event_key)
);
CREATE UNIQUE INDEX project_one_open_pass ON project_passes(project_id) WHERE state='running';
CREATE INDEX project_events_order ON project_events(project_id,queued_ms,event_key);
CREATE TRIGGER project_events_immutable_update BEFORE UPDATE ON project_events
BEGIN SELECT RAISE(ABORT,'project events are immutable'); END;
CREATE TRIGGER project_events_immutable_delete BEFORE DELETE ON project_events
BEGIN SELECT RAISE(ABORT,'project events are immutable'); END;
CREATE TRIGGER project_pass_identity_immutable BEFORE UPDATE ON project_passes
WHEN NEW.id<>OLD.id OR NEW.project_id<>OLD.project_id OR NEW.ordinal<>OLD.ordinal
 OR NEW.event_key IS NOT OLD.event_key OR NEW.scheduled_for_ms IS NOT OLD.scheduled_for_ms
 OR NEW.started_ms<>OLD.started_ms OR NEW.lease_until_ms<OLD.lease_until_ms
 OR OLD.state<>'running'
BEGIN SELECT RAISE(ABORT,'project pass identity or terminal state is immutable'); END;
CREATE TRIGGER project_pass_immutable_delete BEFORE DELETE ON project_passes
BEGIN SELECT RAISE(ABORT,'project passes are immutable'); END;
CREATE TRIGGER project_retired_immutable BEFORE UPDATE ON projects
WHEN OLD.state='retired'
BEGIN SELECT RAISE(ABORT,'retired project is immutable'); END;
