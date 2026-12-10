-- R05 Pass 02: immutable operator plan, atomic society binding and progress ledger.
CREATE TABLE project_plans (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    plan_json TEXT NOT NULL CHECK(json_valid(plan_json))
);
CREATE UNIQUE INDEX project_pass_scope ON project_passes(project_id,id);
CREATE TABLE project_society_links (
    project_id TEXT NOT NULL REFERENCES project_plans(project_id),
    pass_id TEXT PRIMARY KEY,
    society_id TEXT NOT NULL UNIQUE REFERENCES society_runs(id),
    prior_revision INTEGER NOT NULL CHECK(prior_revision>=0),
    bound_ms INTEGER NOT NULL CHECK(bound_ms>=0),
    UNIQUE(project_id,pass_id,society_id),
    FOREIGN KEY(project_id,pass_id) REFERENCES project_passes(project_id,id)
);
CREATE TABLE project_outcomes (
    project_id TEXT NOT NULL,
    pass_id TEXT PRIMARY KEY,
    society_id TEXT NOT NULL UNIQUE,
    checkpoint_revision INTEGER CHECK(checkpoint_revision>0),
    metric INTEGER,
    artifact_digest TEXT NOT NULL CHECK(length(artifact_digest)=64),
    reason TEXT NOT NULL CHECK(reason IN ('advanced','metric_missing','no_progress','handoff_invalid')),
    completed_ms INTEGER NOT NULL CHECK(completed_ms>=0),
    CHECK((reason='advanced')=(checkpoint_revision IS NOT NULL)),
    CHECK(reason<>'advanced' OR metric IS NOT NULL),
    UNIQUE(project_id,checkpoint_revision),
    FOREIGN KEY(project_id,pass_id,society_id)
        REFERENCES project_society_links(project_id,pass_id,society_id)
);
CREATE TRIGGER project_plan_no_update BEFORE UPDATE ON project_plans
BEGIN SELECT RAISE(ABORT,'project plan is immutable'); END;
CREATE TRIGGER project_plan_no_delete BEFORE DELETE ON project_plans
BEGIN SELECT RAISE(ABORT,'project plan is immutable'); END;
CREATE TRIGGER project_link_no_update BEFORE UPDATE ON project_society_links
BEGIN SELECT RAISE(ABORT,'project society link is immutable'); END;
CREATE TRIGGER project_link_no_delete BEFORE DELETE ON project_society_links
BEGIN SELECT RAISE(ABORT,'project society link is immutable'); END;
CREATE TRIGGER project_outcome_no_update BEFORE UPDATE ON project_outcomes
BEGIN SELECT RAISE(ABORT,'project outcome is immutable'); END;
CREATE TRIGGER project_outcome_no_delete BEFORE DELETE ON project_outcomes
BEGIN SELECT RAISE(ABORT,'project outcome is immutable'); END;
CREATE TRIGGER project_outcome_order BEFORE INSERT ON project_outcomes
WHEN NEW.checkpoint_revision IS NOT NULL AND NEW.checkpoint_revision <>
    (SELECT coalesce(max(checkpoint_revision),0)+1 FROM project_outcomes
     WHERE project_id=NEW.project_id)
BEGIN SELECT RAISE(ABORT,'checkpoint revision is not sequential'); END;
