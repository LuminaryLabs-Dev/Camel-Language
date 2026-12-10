-- R03: separately authorized local memory scopes. No raw grant credentials.
CREATE TABLE memory_meta (
    id INTEGER PRIMARY KEY CHECK(id=1),
    access_enabled INTEGER NOT NULL CHECK(access_enabled IN (0,1))
);
INSERT INTO memory_meta VALUES(1,1);
CREATE TABLE memory_scopes (
    id TEXT PRIMARY KEY,
    owner_label TEXT NOT NULL,
    project_label TEXT NOT NULL,
    privacy_epoch INTEGER NOT NULL DEFAULT 0 CHECK(privacy_epoch>=0),
    created_ms INTEGER NOT NULL
);
CREATE TABLE memory_agents (
    id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL REFERENCES memory_scopes(id),
    config_json TEXT NOT NULL CHECK(json_valid(config_json)),
    config_revision INTEGER NOT NULL CHECK(config_revision>0),
    lifecycle TEXT NOT NULL CHECK(lifecycle IN ('active','paused','retired')),
    state_revision INTEGER NOT NULL DEFAULT 0,
    state_json TEXT NOT NULL DEFAULT 'null' CHECK(json_valid(state_json)),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    UNIQUE(scope_id,id)
);
CREATE INDEX memory_agents_scope ON memory_agents(scope_id,id);
CREATE TABLE memory_configs (
    scope_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    config_json TEXT NOT NULL CHECK(json_valid(config_json)),
    created_ms INTEGER NOT NULL,
    PRIMARY KEY(scope_id,agent_id,revision),
    FOREIGN KEY(scope_id,agent_id) REFERENCES memory_agents(scope_id,id) ON DELETE CASCADE
);
CREATE TABLE memory_states (
    scope_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    state_json TEXT NOT NULL CHECK(json_valid(state_json)),
    created_ms INTEGER NOT NULL,
    PRIMARY KEY(scope_id,agent_id,revision),
    FOREIGN KEY(scope_id,agent_id) REFERENCES memory_agents(scope_id,id) ON DELETE CASCADE
);
CREATE TABLE memory_grants (
    id TEXT PRIMARY KEY,
    token_hash TEXT UNIQUE NOT NULL CHECK(length(token_hash)=64),
    scope_id TEXT NOT NULL REFERENCES memory_scopes(id),
    agent_id TEXT,
    role TEXT NOT NULL CHECK(role IN ('owner','agent')),
    revoked INTEGER NOT NULL DEFAULT 0 CHECK(revoked IN (0,1)),
    created_ms INTEGER NOT NULL,
    CHECK((role='owner')=(agent_id IS NULL)),
    FOREIGN KEY(scope_id,agent_id) REFERENCES memory_agents(scope_id,id)
);
CREATE INDEX memory_grants_scope ON memory_grants(scope_id,agent_id);
CREATE TABLE memory_records (
    id TEXT PRIMARY KEY,
    scope_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('working','episodic','semantic','procedural')),
    body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) BETWEEN 1 AND 4096),
    provenance_json TEXT NOT NULL CHECK(json_valid(provenance_json)),
    verification TEXT NOT NULL CHECK(verification IN ('proposed','recorded','verified')),
    verification_json TEXT CHECK(verification_json IS NULL OR json_valid(verification_json)),
    created_ms INTEGER NOT NULL,
    expires_ms INTEGER CHECK(expires_ms IS NULL OR expires_ms>created_ms),
    byte_count INTEGER NOT NULL CHECK(byte_count>0),
    UNIQUE(scope_id,agent_id,id),
    CHECK((verification='verified')=(verification_json IS NOT NULL)),
    FOREIGN KEY(scope_id,agent_id) REFERENCES memory_agents(scope_id,id) ON DELETE CASCADE
);
CREATE INDEX memory_records_scope ON memory_records(scope_id,agent_id,created_ms,id);
CREATE INDEX memory_expiry ON memory_records(scope_id,expires_ms);
CREATE TABLE memory_terms (
    scope_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    term TEXT NOT NULL,
    record_id TEXT NOT NULL,
    PRIMARY KEY(scope_id,agent_id,term,record_id),
    FOREIGN KEY(scope_id,agent_id,record_id) REFERENCES memory_records(scope_id,agent_id,id) ON DELETE CASCADE
);
CREATE TABLE memory_history (
    scope_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    reference_json TEXT NOT NULL CHECK(json_valid(reference_json)),
    created_ms INTEGER NOT NULL,
    PRIMARY KEY(scope_id,agent_id,sequence),
    FOREIGN KEY(scope_id,agent_id) REFERENCES memory_agents(scope_id,id) ON DELETE CASCADE
);
CREATE TRIGGER memory_record_identity_immutable BEFORE UPDATE OF id,scope_id,agent_id,kind,body,provenance_json,created_ms,expires_ms ON memory_records
BEGIN SELECT RAISE(ABORT,'memory identity and origin are immutable'); END;
CREATE TRIGGER memory_verified_immutable BEFORE UPDATE ON memory_records WHEN OLD.verification='verified'
BEGIN SELECT RAISE(ABORT,'verified memory attestation is immutable; forget and record a correction'); END;
