//! Evidence-gated compounding over R04 societies. No implicit redispatch.
use super::{
    contract::{ErrorClass, KernelError, KernelResult, ProjectId, ProjectPassId, SocietyId},
    project::{close_pass, live_pass, read_project, require_enabled, ProjectState, ProjectStore},
    society::{Input, Predicate, Registry, SocietyStore, VerifiedArtifact},
    store::{db, decode, json, now_ms},
};
use crate::language::CompiledProgram;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

fn error(class: ErrorClass, message: &str) -> KernelError {
    KernelError::new(class, message)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPlan {
    pub objective: String,
    pub template_registry_id: String,
    pub metric_pointer: String,
    pub baseline: i64,
    pub minimum_gain: i64,
    pub handoff_pointer: String,
    pub handoff_task: String,
    pub handoff_input: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PassOutcome {
    pub project_id: ProjectId,
    pub pass_id: ProjectPassId,
    pub society_id: SocietyId,
    pub checkpoint_revision: Option<u32>,
    pub metric: Option<i64>,
    pub artifact_digest: String,
    pub reason: String,
    pub completed_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProjectRun {
    Completed { outcome: PassOutcome },
    RecoveryRequired { society_id: SocietyId },
}

pub(super) struct Prepared {
    pub(super) registry: Registry,
    plan: ProjectPlan,
    revision: u32,
    previous_metric: i64,
}

fn valid_pointer(pointer: &str) -> bool {
    if pointer.len() > 1024 || (!pointer.is_empty() && !pointer.starts_with('/')) {
        return false;
    }
    let mut chars = pointer.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return false;
        }
    }
    true
}

impl ProjectPlan {
    fn validate(&self) -> KernelResult<()> {
        if self.objective.trim().is_empty()
            || self.objective.len() > 512
            || self.objective.chars().any(char::is_control)
            || self.template_registry_id.len() != 64
            || !self
                .template_registry_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !valid_pointer(&self.metric_pointer)
            || !valid_pointer(&self.handoff_pointer)
            || self.minimum_gain <= 0
            || self.baseline.checked_add(self.minimum_gain).is_none()
            || self.handoff_task.is_empty()
            || self.handoff_task.len() > 64
            || self.handoff_input >= 32
        {
            return Err(error(ErrorClass::InvalidInput, "invalid project plan"));
        }
        Ok(())
    }

    fn validate_template(&self, template: &Registry) -> KernelResult<()> {
        if template.id != self.template_registry_id {
            return Err(error(
                ErrorClass::Conflict,
                "project registry template changed",
            ));
        }
        let flow = &template.flow;
        let independent = flow.publication.checks.iter().any(|gate| {
            gate.task == flow.publication.source_task
                && matches!(&gate.check.predicate, Predicate::External { .. })
        });
        if !independent {
            return Err(error(
                ErrorClass::Approval,
                "project artifact requires an independent external verifier",
            ));
        }
        let slot = flow
            .tasks
            .iter()
            .find(|task| task.id == self.handoff_task)
            .and_then(|task| task.inputs.get(self.handoff_input));
        if !matches!(slot, Some(Input::Literal { .. })) {
            return Err(error(
                ErrorClass::InvalidInput,
                "invalid project handoff slot",
            ));
        }
        Ok(())
    }

    fn next_registry(
        &self,
        program: &CompiledProgram,
        template: &Registry,
        artifact: &VerifiedArtifact,
    ) -> KernelResult<Registry> {
        let value = artifact
            .value
            .pointer(&self.handoff_pointer)
            .ok_or_else(|| error(ErrorClass::InvalidInput, "missing checkpoint handoff"))?;
        let mut flow = template.flow.clone();
        let slot = flow
            .tasks
            .iter_mut()
            .find(|task| task.id == self.handoff_task)
            .and_then(|task| task.inputs.get_mut(self.handoff_input))
            .ok_or_else(|| error(ErrorClass::InvalidInput, "missing handoff slot"))?;
        *slot = Input::Literal {
            value: value.clone(),
        };
        Registry::compile(program, flow)
    }
}

impl ProjectStore {
    /// Set the operator-owned plan once, before any pass is claimed.
    pub fn configure_progress(&self, id: &ProjectId, plan: &ProjectPlan) -> KernelResult<()> {
        plan.validate()?;
        self.store.write(|tx| {
            require_enabled(tx)?;
            let project = read_project(tx, id)?;
            if project.passes_started != 0 || project.state == ProjectState::Retired {
                return Err(error(
                    ErrorClass::InvalidTransition,
                    "project already started or retired",
                ));
            }
            tx.execute(
                "INSERT INTO project_plans VALUES(?1,?2)",
                params![id.as_str(), json(plan)?],
            )
            .map_err(db)?;
            Ok(())
        })
    }

    pub fn progress_plan(&self, id: &ProjectId) -> KernelResult<ProjectPlan> {
        let conn = self.store.lock()?;
        read_plan(&conn, id)
    }

    pub fn linked_society(
        &self,
        id: &ProjectId,
        pass: &ProjectPassId,
    ) -> KernelResult<Option<SocietyId>> {
        let conn = self.store.lock()?;
        let value: Option<String> = conn
            .query_row(
                "SELECT society_id FROM project_society_links WHERE project_id=?1 AND pass_id=?2",
                params![id.as_str(), pass.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?;
        value.map(|value| value.parse()).transpose()
    }

    pub fn pass_outcome(
        &self,
        id: &ProjectId,
        pass: &ProjectPassId,
    ) -> KernelResult<Option<PassOutcome>> {
        let conn = self.store.lock()?;
        read_outcome(&conn, id, pass)
    }

    pub fn latest_checkpoint(&self, id: &ProjectId) -> KernelResult<Option<PassOutcome>> {
        let conn = self.store.lock()?;
        read_project(&conn, id)?;
        latest(&conn, id)
    }

    /// Revalidate the linked R04 artifact and its R02 receipts on every read.
    pub fn checkpoint_artifact(
        &self,
        id: &ProjectId,
    ) -> KernelResult<Option<(PassOutcome, VerifiedArtifact)>> {
        self.latest_checkpoint(id)?
            .map(|checkpoint| {
                let artifact = SocietyStore::from_store(self.store.clone())
                    .artifact(&checkpoint.society_id)?;
                if artifact.source.value_digest != checkpoint.artifact_digest {
                    return Err(error(
                        ErrorClass::Persistence,
                        "checkpoint artifact mismatch",
                    ));
                }
                let plan = self.progress_plan(id)?;
                if artifact
                    .value
                    .pointer(&plan.metric_pointer)
                    .and_then(Json::as_i64)
                    != checkpoint.metric
                {
                    return Err(error(
                        ErrorClass::Persistence,
                        "checkpoint metric mismatch",
                    ));
                }
                Ok((checkpoint, artifact))
            })
            .transpose()
    }

    pub(super) fn prepare(
        &self,
        id: &ProjectId,
        pass: &ProjectPassId,
        program: &CompiledProgram,
        template: &Registry,
    ) -> KernelResult<Prepared> {
        {
            let conn = self.store.lock()?;
            require_enabled(&conn)?;
            live_pass(&conn, id, pass, now_ms())?;
            if has_link(&conn, pass)? {
                return Err(error(ErrorClass::Conflict, "project pass already linked"));
            }
        }
        let plan = self.progress_plan(id)?;
        plan.validate_template(template)?;
        let (registry, revision, previous_metric) = match self.checkpoint_artifact(id)? {
            Some((checkpoint, artifact)) => (
                plan.next_registry(program, template, &artifact)?,
                checkpoint.checkpoint_revision.ok_or_else(|| {
                    error(ErrorClass::Persistence, "checkpoint revision missing")
                })?,
                checkpoint
                    .metric
                    .ok_or_else(|| error(ErrorClass::Persistence, "checkpoint metric missing"))?,
            ),
            None => (template.clone(), 0, plan.baseline),
        };
        Ok(Prepared {
            registry,
            plan,
            revision,
            previous_metric,
        })
    }

    pub(super) fn finish_progress(
        &self,
        id: &ProjectId,
        pass: &ProjectPassId,
        society: &SocietyId,
        program: &CompiledProgram,
        prepared: &Prepared,
    ) -> KernelResult<ProjectRun> {
        let artifact = SocietyStore::from_store(self.store.clone()).artifact(society)?;
        if artifact.registry_id != prepared.registry.id {
            return Err(error(
                ErrorClass::Conflict,
                "project artifact registry mismatch",
            ));
        }
        let independent = artifact.verification.iter().any(|receipt| {
            receipt.passed
                && receipt.task == artifact.source.task
                && receipt.job_id == artifact.source.job_id
                && receipt.value_digest == artifact.source.value_digest
                && receipt.verifier.starts_with("external:")
        });
        if !independent {
            return Err(error(
                ErrorClass::Approval,
                "independent artifact evidence missing",
            ));
        }
        let metric = artifact
            .value
            .pointer(&prepared.plan.metric_pointer)
            .and_then(Json::as_i64);
        let reason = match metric {
            None => "metric_missing",
            Some(value)
                if prepared
                    .previous_metric
                    .checked_add(prepared.plan.minimum_gain)
                    .is_none_or(|required| value < required) =>
            {
                "no_progress"
            }
            Some(_)
                if prepared
                    .plan
                    .next_registry(program, &prepared.registry, &artifact)
                    .is_err() =>
            {
                "handoff_invalid"
            }
            Some(_) => "advanced",
        };
        self.store.write(|tx| {
            require_enabled(tx)?;
            let now = now_ms();
            let current = live_pass(tx, id, pass, now)?;
            let (linked, revision): (String, u32) = tx
                .query_row(
                    "SELECT society_id,prior_revision FROM project_society_links
                     WHERE project_id=?1 AND pass_id=?2",
                    params![id.as_str(), pass.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(db)?;
            if linked != society.as_str()
                || revision != prepared.revision
                || current_revision(tx, id)? != revision
            {
                return Err(error(ErrorClass::Conflict, "project checkpoint fence lost"));
            }
            let next = if reason == "advanced" {
                Some(revision + 1)
            } else {
                None
            };
            tx.execute(
                "INSERT INTO project_outcomes VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    id.as_str(),
                    pass.as_str(),
                    society.as_str(),
                    next,
                    metric,
                    artifact.source.value_digest,
                    reason,
                    now
                ],
            )
            .map_err(db)?;
            close_pass(tx, &current, "released", now)?;
            let outcome = read_outcome(tx, id, pass)?
                .ok_or_else(|| error(ErrorClass::Persistence, "project outcome missing"))?;
            Ok(ProjectRun::Completed { outcome })
        })
    }
}

fn read_plan(conn: &Connection, id: &ProjectId) -> KernelResult<ProjectPlan> {
    let data: Option<String> = conn
        .query_row(
            "SELECT plan_json FROM project_plans WHERE project_id=?1",
            [id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    let plan: ProjectPlan =
        decode(&data.ok_or_else(|| error(ErrorClass::NotFound, "project plan missing"))?)?;
    plan.validate()?;
    Ok(plan)
}

fn current_revision(conn: &Connection, id: &ProjectId) -> KernelResult<u32> {
    conn.query_row(
        "SELECT coalesce(max(checkpoint_revision),0) FROM project_outcomes WHERE project_id=?1",
        [id.as_str()],
        |row| row.get(0),
    )
    .map_err(db)
}

fn latest(conn: &Connection, id: &ProjectId) -> KernelResult<Option<PassOutcome>> {
    let pass: Option<String> = conn
        .query_row(
            "SELECT pass_id FROM project_outcomes WHERE project_id=?1
             AND checkpoint_revision IS NOT NULL ORDER BY checkpoint_revision DESC LIMIT 1",
            [id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    match pass {
        Some(pass) => read_outcome(conn, id, &pass.parse()?),
        None => Ok(None),
    }
}

fn read_outcome(
    conn: &Connection,
    id: &ProjectId,
    pass: &ProjectPassId,
) -> KernelResult<Option<PassOutcome>> {
    let row = conn
        .query_row(
            "SELECT society_id,checkpoint_revision,metric,artifact_digest,reason,completed_ms
             FROM project_outcomes WHERE project_id=?1 AND pass_id=?2",
            params![id.as_str(), pass.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    row.map(
        |(society, checkpoint_revision, metric, artifact_digest, reason, completed_ms)| {
            Ok(PassOutcome {
                project_id: id.clone(),
                pass_id: pass.clone(),
                society_id: society.parse()?,
                checkpoint_revision,
                metric,
                artifact_digest,
                reason,
                completed_ms,
            })
        },
    )
    .transpose()
}

pub(super) fn has_link(conn: &Connection, pass: &ProjectPassId) -> KernelResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_society_links WHERE pass_id=?1)",
        [pass.as_str()],
        |row| row.get(0),
    )
    .map_err(db)
}

/// Called in the same transaction as creation of the running society.
pub(super) fn bind(
    conn: &Connection,
    id: &ProjectId,
    pass: &ProjectPassId,
    society: &SocietyId,
    prepared: &Prepared,
) -> KernelResult<()> {
    require_enabled(conn)?;
    let now = now_ms();
    let current = live_pass(conn, id, pass, now)?;
    if has_link(conn, pass)?
        || read_plan(conn, id)? != prepared.plan
        || current_revision(conn, id)? != prepared.revision
    {
        return Err(error(
            ErrorClass::Conflict,
            "project pass or checkpoint changed",
        ));
    }
    if current.lease_until_ms.saturating_sub(now) < prepared.registry.flow.wall_timeout_ms {
        return Err(error(
            ErrorClass::Deadline,
            "project lease shorter than society deadline",
        ));
    }
    conn.execute(
        "INSERT INTO project_society_links VALUES(?1,?2,?3,?4,?5)",
        params![
            id.as_str(),
            pass.as_str(),
            society.as_str(),
            prepared.revision,
            now
        ],
    )
    .map_err(db)?;
    Ok(())
}

/// Standalone R04 runs are unchanged. A linked run cannot dispatch a new
/// durable job after its project lease is lost or explicitly abandoned.
pub(super) fn ensure_dispatch(conn: &Connection, society: &SocietyId) -> KernelResult<()> {
    let link: Option<(String, String)> = conn
        .query_row(
            "SELECT project_id,pass_id FROM project_society_links WHERE society_id=?1",
            [society.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db)?;
    if let Some((id, pass)) = link {
        require_enabled(conn)?;
        live_pass(conn, &id.parse()?, &pass.parse()?, now_ms())?;
    }
    Ok(())
}
