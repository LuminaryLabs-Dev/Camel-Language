//! R05 control plane: transactional trigger claims and fail-closed project leases.
//! The local host is trusted. A lease is a fence, not an authentication token.
use super::{
    contract::{ErrorClass, KernelError, KernelResult, ProjectId, ProjectPassId},
    store::{db, now_ms, random_hex, Store},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

const MAX_MS: u64 = i64::MAX as u64;
const MAX_PENDING_EVENTS: u32 = 1000;

fn error(class: ErrorClass, message: &str) -> KernelError {
    KernelError::new(class, message)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectState {
    Active,
    Paused,
    Retired,
}

impl ProjectState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Retired => "retired",
        }
    }

    fn parse(value: &str) -> KernelResult<Self> {
        match value {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "retired" => Ok(Self::Retired),
            _ => Err(error(ErrorClass::Persistence, "invalid project state")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassState {
    Running,
    Released,
    Abandoned,
}

impl PassState {
    fn parse(value: &str) -> KernelResult<Self> {
        match value {
            "running" => Ok(Self::Running),
            "released" => Ok(Self::Released),
            "abandoned" => Ok(Self::Abandoned),
            _ => Err(error(ErrorClass::Persistence, "invalid project pass state")),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    pub interval_ms: u64,
    pub first_due_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    pub schedule: Option<Schedule>,
    pub max_passes: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub state: ProjectState,
    pub interval_ms: Option<u64>,
    pub next_due_ms: Option<u64>,
    pub max_passes: u32,
    pub passes_started: u32,
    pub created_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    Event { key: String },
    Scheduled { due_ms: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectPass {
    pub id: ProjectPassId,
    pub project_id: ProjectId,
    pub ordinal: u32,
    pub trigger: Trigger,
    pub state: PassState,
    pub started_ms: u64,
    pub lease_until_ms: u64,
    pub finished_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Claim {
    Claimed { pass: ProjectPass },
    Busy { pass: ProjectPass },
    RecoveryRequired { pass: ProjectPass },
    Inactive,
    BudgetExhausted,
    NotDue,
}

#[derive(Clone)]
pub struct ProjectStore {
    pub(super) store: Store,
}

impl ProjectStore {
    pub fn open(path: impl AsRef<Path>) -> KernelResult<Self> {
        Ok(Self::from_store(Store::open(path)?))
    }

    pub fn from_store(store: Store) -> Self {
        Self { store }
    }

    pub fn create(&self, config: &ProjectConfig) -> KernelResult<Project> {
        if config.name.trim().is_empty()
            || config.name.len() > 128
            || config.name.chars().any(char::is_control)
            || !(1..=100000).contains(&config.max_passes)
            || config.schedule.as_ref().is_some_and(|s| {
                !(1000..=31_536_000_000).contains(&s.interval_ms)
                    || s.first_due_ms > MAX_MS - s.interval_ms
            })
        {
            return Err(error(ErrorClass::InvalidInput, "invalid project config"));
        }
        self.store.write(|tx| {
            require_enabled(tx)?;
            let id = ProjectId::from_hex(&random_hex(tx)?)?;
            tx.execute(
                "INSERT INTO projects(id,name,state,interval_ms,next_due_ms,max_passes,created_ms)
                 VALUES(?1,?2,'active',?3,?4,?5,?6)",
                params![
                    id.as_str(),
                    &config.name,
                    config.schedule.as_ref().map(|s| s.interval_ms),
                    config.schedule.as_ref().map(|s| s.first_due_ms),
                    config.max_passes,
                    now_ms()
                ],
            )
            .map_err(db)?;
            read_project(tx, &id)
        })
    }

    pub fn inspect(&self, id: &ProjectId) -> KernelResult<Project> {
        let conn = self.store.lock()?;
        read_project(&conn, id)
    }

    pub fn pass(&self, project: &ProjectId, pass: &ProjectPassId) -> KernelResult<ProjectPass> {
        let conn = self.store.lock()?;
        read_pass(&conn, project, pass)
    }

    /// Pause stops new claims, not the active worker. Retirement is terminal and
    /// requires all active or uncertain work to have been closed explicitly.
    pub fn set_state(&self, id: &ProjectId, state: ProjectState) -> KernelResult<Project> {
        self.store.write(|tx| {
            require_enabled(tx)?;
            let project = read_project(tx, id)?;
            if state == project.state {
                return Ok(project);
            }
            if project.state == ProjectState::Retired
                || (state == ProjectState::Retired && open_pass(tx, id)?.is_some())
            {
                return Err(error(
                    ErrorClass::InvalidTransition,
                    "cannot change project state",
                ));
            }
            tx.execute(
                "UPDATE projects SET state=?2 WHERE id=?1",
                params![id.as_str(), state.as_str()],
            )
            .map_err(db)?;
            read_project(tx, id)
        })
    }

    /// Only an operator-supplied idempotency key, never a credential or payload.
    /// Duplicate delivery is harmless even after the event has been claimed.
    pub fn enqueue(&self, id: &ProjectId, key: &str) -> KernelResult<bool> {
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
        {
            return Err(error(ErrorClass::InvalidInput, "invalid event key"));
        }
        self.store.write(|tx| {
            require_enabled(tx)?;
            let project = read_project(tx, id)?;
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_events WHERE project_id=?1 AND event_key=?2)",
                    params![id.as_str(), key],
                    |row| row.get(0),
                )
                .map_err(db)?;
            if exists {
                return Ok(false);
            }
            if project.state == ProjectState::Retired {
                return Err(error(ErrorClass::InvalidTransition, "project retired"));
            }
            let pending: u32 = tx
                .query_row(
                    "SELECT count(*) FROM project_events e WHERE e.project_id=?1
                     AND NOT EXISTS(SELECT 1 FROM project_passes p
                         WHERE p.project_id=e.project_id AND p.event_key=e.event_key)",
                    [id.as_str()],
                    |row| row.get(0),
                )
                .map_err(db)?;
            if pending >= MAX_PENDING_EVENTS || pending >= project.max_passes - project.passes_started
            {
                return Err(error(
                    ErrorClass::Budget,
                    "project event queue is full or budget exhausted",
                ));
            }
            tx.execute(
                "INSERT INTO project_events VALUES(?1,?2,?3)",
                params![id.as_str(), key, now_ms()],
            )
            .map_err(db)?;
            Ok(true)
        })
    }

    /// Claim one oldest eligible trigger. An expired pass blocks new dispatch;
    /// it cannot be automatically replaced, even when the next trigger is due.
    pub fn claim(&self, id: &ProjectId, lease_ms: u64) -> KernelResult<Claim> {
        validate_lease(lease_ms)?;
        self.store.write(|tx| claim_in(tx, id, lease_ms, now_ms()))
    }

    pub fn renew(
        &self,
        id: &ProjectId,
        pass: &ProjectPassId,
        lease_ms: u64,
    ) -> KernelResult<ProjectPass> {
        validate_lease(lease_ms)?;
        self.store.write(|tx| {
            require_enabled(tx)?;
            let now = now_ms();
            let old = live_pass(tx, id, pass, now)?;
            let until = deadline(now, lease_ms)?.max(old.lease_until_ms);
            tx.execute(
                "UPDATE project_passes SET lease_until_ms=?2 WHERE id=?1",
                params![pass.as_str(), until],
            )
            .map_err(db)?;
            read_pass(tx, id, pass)
        })
    }

    /// Close an acknowledged, quiescent pass. This does NOT attest success,
    /// verification, checkpoint progress or external effect reconciliation.
    pub fn release(&self, id: &ProjectId, pass: &ProjectPassId) -> KernelResult<ProjectPass> {
        self.store.write(|tx| {
            require_enabled(tx)?;
            let now = now_ms();
            let old = live_pass(tx, id, pass, now)?;
            if super::project_progress::has_link(tx, pass)? {
                return Err(error(
                    ErrorClass::Conflict,
                    "linked society must be resolved",
                ));
            }
            close_pass(tx, &old, "released", now)
        })
    }

    /// Explicit operator reconciliation only. The host must first stop the old
    /// worker and independently reconcile its effects. No automatic redispatch.
    pub fn abandon_expired(
        &self,
        id: &ProjectId,
        pass: &ProjectPassId,
        confirmed_stopped_and_reconciled: bool,
    ) -> KernelResult<ProjectPass> {
        if !confirmed_stopped_and_reconciled {
            return Err(error(
                ErrorClass::Approval,
                "operator reconciliation required",
            ));
        }
        self.store.write(|tx| abandon_in(tx, id, pass, now_ms()))
    }

    pub fn passes(&self, id: &ProjectId, after: u32, limit: u32) -> KernelResult<Vec<ProjectPass>> {
        if !(1..=1000).contains(&limit) {
            return Err(error(ErrorClass::InvalidInput, "page size must be 1..1000"));
        }
        let conn = self.store.lock()?;
        read_project(&conn, id)?;
        let mut statement = conn
            .prepare(
                "SELECT id FROM project_passes WHERE project_id=?1 AND ordinal>?2
                 ORDER BY ordinal LIMIT ?3",
            )
            .map_err(db)?;
        let ids = statement
            .query_map(params![id.as_str(), after, limit], |row| {
                row.get::<_, String>(0)
            })
            .map_err(db)?;
        ids.map(|value| read_pass(&conn, id, &value.map_err(db)?.parse()?))
            .collect()
    }
}

fn validate_lease(ms: u64) -> KernelResult<()> {
    if !(1000..=3_600_000).contains(&ms) {
        return Err(error(ErrorClass::InvalidInput, "lease must be 1s..1h"));
    }
    Ok(())
}

fn deadline(now: u64, ms: u64) -> KernelResult<u64> {
    now.checked_add(ms)
        .filter(|end| *end <= MAX_MS)
        .ok_or_else(|| error(ErrorClass::InvalidInput, "project timestamp overflow"))
}

pub(super) fn require_enabled(conn: &Connection) -> KernelResult<()> {
    let enabled: bool = conn
        .query_row(
            "SELECT dispatch_enabled FROM project_meta WHERE id=1",
            [],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !enabled {
        return Err(error(
            ErrorClass::Approval,
            "project dispatch disabled on snapshot",
        ));
    }
    Ok(())
}

pub(super) fn read_project(conn: &Connection, id: &ProjectId) -> KernelResult<Project> {
    let (name, state, interval_ms, next_due_ms, max_passes, passes_started, created_ms) = conn
        .query_row(
            "SELECT name,state,interval_ms,next_due_ms,max_passes,passes_started,created_ms
             FROM projects WHERE id=?1",
            [id.as_str()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, String>(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or_else(|| error(ErrorClass::NotFound, "project not found"))?;
    Ok(Project {
        id: id.clone(),
        name,
        state: ProjectState::parse(&state)?,
        interval_ms,
        next_due_ms,
        max_passes,
        passes_started,
        created_ms,
    })
}

fn read_pass(conn: &Connection, id: &ProjectId, pass: &ProjectPassId) -> KernelResult<ProjectPass> {
    let (ordinal, key, due, state, started_ms, lease_until_ms, finished_ms) = conn
        .query_row(
            "SELECT ordinal,event_key,scheduled_for_ms,state,started_ms,lease_until_ms,finished_ms
             FROM project_passes WHERE project_id=?1 AND id=?2",
            params![id.as_str(), pass.as_str()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<u64>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or_else(|| error(ErrorClass::NotFound, "project pass not found"))?;
    let trigger = match (key, due) {
        (Some(key), None) => Trigger::Event { key },
        (None, Some(due_ms)) => Trigger::Scheduled { due_ms },
        _ => return Err(error(ErrorClass::Persistence, "invalid project trigger")),
    };
    Ok(ProjectPass {
        id: pass.clone(),
        project_id: id.clone(),
        ordinal,
        trigger,
        state: PassState::parse(&state)?,
        started_ms,
        lease_until_ms,
        finished_ms,
    })
}

fn open_pass(conn: &Connection, id: &ProjectId) -> KernelResult<Option<ProjectPass>> {
    let pass: Option<String> = conn
        .query_row(
            "SELECT id FROM project_passes WHERE project_id=?1 AND state='running'",
            [id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    pass.map(|value| read_pass(conn, id, &value.parse()?))
        .transpose()
}

pub(super) fn live_pass(
    conn: &Connection,
    id: &ProjectId,
    pass: &ProjectPassId,
    now: u64,
) -> KernelResult<ProjectPass> {
    let record = read_pass(conn, id, pass)?;
    if record.state != PassState::Running || now < record.started_ms || now >= record.lease_until_ms
    {
        return Err(error(ErrorClass::Conflict, "project lease lost"));
    }
    Ok(record)
}

pub(super) fn close_pass(
    conn: &Connection,
    pass: &ProjectPass,
    state: &str,
    now: u64,
) -> KernelResult<ProjectPass> {
    conn.execute(
        "UPDATE project_passes SET state=?2,finished_ms=?3 WHERE id=?1",
        params![pass.id.as_str(), state, now],
    )
    .map_err(db)?;
    read_pass(conn, &pass.project_id, &pass.id)
}

fn abandon_in(
    conn: &Connection,
    id: &ProjectId,
    pass: &ProjectPassId,
    now: u64,
) -> KernelResult<ProjectPass> {
    require_enabled(conn)?;
    let record = read_pass(conn, id, pass)?;
    if record.state != PassState::Running || now < record.lease_until_ms {
        return Err(error(ErrorClass::Conflict, "project pass is not expired"));
    }
    close_pass(conn, &record, "abandoned", now)
}

fn claim_in(conn: &Connection, id: &ProjectId, lease_ms: u64, now: u64) -> KernelResult<Claim> {
    require_enabled(conn)?;
    let project = read_project(conn, id)?;
    if let Some(pass) = open_pass(conn, id)? {
        return Ok(if now >= pass.lease_until_ms {
            Claim::RecoveryRequired { pass }
        } else {
            Claim::Busy { pass }
        });
    }
    if project.state != ProjectState::Active {
        return Ok(Claim::Inactive);
    }
    if project.passes_started >= project.max_passes {
        return Ok(Claim::BudgetExhausted);
    }
    let event: Option<(String, u64)> = conn
        .query_row(
            "SELECT e.event_key,e.queued_ms FROM project_events e WHERE e.project_id=?1
             AND NOT EXISTS(SELECT 1 FROM project_passes p
                 WHERE p.project_id=e.project_id AND p.event_key=e.event_key)
             ORDER BY e.queued_ms,e.event_key LIMIT 1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db)?;
    let scheduled = project.next_due_ms.filter(|due| *due <= now);
    let (key, due, next_due) = match (event, scheduled) {
        (Some((key, queued)), due) if due.is_none_or(|value| queued < value) => {
            (Some(key), None, project.next_due_ms)
        }
        (_, Some(due)) => {
            let interval = project
                .interval_ms
                .ok_or_else(|| error(ErrorClass::Persistence, "missing project interval"))?;
            // Coalesce missed intervals into a single claim; keep the original
            // cadence rather than building an unbounded catch-up queue.
            let next_due = deadline(now, interval - (now - due) % interval)?;
            (None, Some(due), Some(next_due))
        }
        _ => return Ok(Claim::NotDue),
    };
    let pass = ProjectPassId::from_hex(&random_hex(conn)?)?;
    let ordinal = project.passes_started + 1;
    conn.execute(
        "INSERT INTO project_passes(id,project_id,ordinal,event_key,scheduled_for_ms,state,
            started_ms,lease_until_ms) VALUES(?1,?2,?3,?4,?5,'running',?6,?7)",
        params![
            pass.as_str(),
            id.as_str(),
            ordinal,
            key,
            due,
            now,
            deadline(now, lease_ms)?
        ],
    )
    .map_err(db)?;
    conn.execute(
        "UPDATE projects SET passes_started=?2,next_due_ms=?3 WHERE id=?1",
        params![id.as_str(), ordinal, next_due],
    )
    .map_err(db)?;
    Ok(Claim::Claimed {
        pass: read_pass(conn, id, &pass)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_pass_requires_explicit_recovery_and_fences_old_owner() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("project.sqlite")).unwrap();
        let projects = ProjectStore::from_store(store.clone());
        let project = projects
            .create(&ProjectConfig {
                name: "recovery".into(),
                schedule: Some(Schedule {
                    interval_ms: 1000,
                    first_due_ms: 0,
                }),
                max_passes: 2,
            })
            .unwrap();
        let start = now_ms();
        let Claim::Claimed { pass } = store
            .write(|tx| claim_in(tx, &project.id, 1000, start))
            .unwrap()
        else {
            panic!("expected initial claim");
        };
        let expired = start + 1000;
        assert!(matches!(
            store
                .write(|tx| claim_in(tx, &project.id, 1000, expired))
                .unwrap(),
            Claim::RecoveryRequired { .. }
        ));
        assert!(store
            .write(|tx| live_pass(tx, &project.id, &pass.id, expired))
            .is_err());
        assert!(projects
            .abandon_expired(&project.id, &pass.id, false)
            .is_err());
        assert!(store
            .write(|tx| abandon_in(tx, &project.id, &pass.id, start))
            .is_err());
        assert_eq!(
            store
                .write(|tx| abandon_in(tx, &project.id, &pass.id, expired))
                .unwrap()
                .state,
            PassState::Abandoned
        );
        assert!(matches!(
            store
                .write(|tx| claim_in(tx, &project.id, 1000, expired))
                .unwrap(),
            Claim::Claimed { .. }
        ));
        assert!(store
            .write(|tx| live_pass(tx, &project.id, &pass.id, expired))
            .is_err());
        assert_eq!(projects.inspect(&project.id).unwrap().passes_started, 2);
    }
}
