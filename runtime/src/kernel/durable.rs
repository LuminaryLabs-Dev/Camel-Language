//! R02: durable local job queue, leases, checkpoints and effect receipts.
//! This is not an exactly-once protocol for arbitrary remote services. An
//! unresolved external intent is a hard reconciliation boundary.
use super::{
    contract::*,
    store::{db, decode, json, now_ms, random_hex, read_run, transition, Store},
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json as j, Value as Json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

type StoredEffect = (String, String, bool, String, Option<String>, Option<String>);

const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
pub const DURABLE_VERSION: u32 = 1;

fn err(class: ErrorClass, message: &str) -> KernelError {
    KernelError::new(class, message)
}

pub fn digest(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn payload(value: &impl Serialize) -> KernelResult<(String, String)> {
    let encoded = json(value)?;
    if encoded.len() > MAX_PAYLOAD {
        return Err(err(
            ErrorClass::SensitivePayload,
            "durable payload exceeds 16 MiB",
        ));
    }
    let hash = digest(encoded.as_bytes());
    Ok((encoded, hash))
}

fn verified<T: serde::de::DeserializeOwned>(encoded: &str, hash: &str) -> KernelResult<T> {
    if digest(encoded.as_bytes()) != hash {
        return Err(err(
            ErrorClass::Persistence,
            "durable payload digest mismatch",
        ));
    }
    decode(encoded)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DurablePolicy {
    pub max_attempts: u32,
    pub lease_ms: u64,
    pub retry_delay_ms: u64,
    pub wall_timeout_ms: u64,
}

impl Default for DurablePolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            lease_ms: 30_000,
            retry_delay_ms: 0,
            wall_timeout_ms: 600_000,
        }
    }
}

impl DurablePolicy {
    fn validate(&self) -> KernelResult<()> {
        if !(1..=100).contains(&self.max_attempts)
            || !(100..=300_000).contains(&self.lease_ms)
            || self.retry_delay_ms > 86_400_000
            || !(100..=604_800_000).contains(&self.wall_timeout_ms)
        {
            return Err(err(
                ErrorClass::InvalidInput,
                "invalid durable retry/lease/deadline policy",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DurableSpec {
    pub version: u32,
    pub source_digest: String,
    pub invocation_digest: String,
    pub configuration_digest: String,
    pub steps: u64,
    pub tasks: u64,
    pub tool_calls: u64,
    pub tokens: u64,
    pub policy: DurablePolicy,
}

impl DurableSpec {
    fn validate(&self) -> KernelResult<()> {
        self.policy.validate()?;
        for hash in [
            &self.source_digest,
            &self.invocation_digest,
            &self.configuration_digest,
        ] {
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(err(ErrorClass::InvalidInput, "invalid durable fingerprint"));
            }
        }
        if self.version != DURABLE_VERSION
            || [self.steps, self.tasks, self.tool_calls, self.tokens]
                .into_iter()
                .any(|limit| limit == 0 || limit > i64::MAX as u64)
        {
            return Err(err(
                ErrorClass::InvalidInput,
                "invalid durable version or budgets",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Suspended,
    Blocked,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Suspended => "suspended",
            Self::Blocked => "blocked",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(s: &str) -> KernelResult<Self> {
        decode(&json(&s)?)
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: JobId,
    pub status: JobStatus,
    pub spec: DurableSpec,
    pub created_ms: u64,
    pub deadline_ms: u64,
    pub available_ms: u64,
    pub cancel_requested: bool,
    pub generation: u64,
    pub lease_until_ms: Option<u64>,
    pub attempt_run_id: Option<RunId>,
    pub steps_used: u64,
    pub tasks_used: u64,
    pub tools_used: u64,
    pub tokens_used: u64,
    pub segment: u64,
    pub checkpoint_digest: Option<String>,
    pub result_digest: Option<String>,
    pub last_sequence: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EffectRecord {
    pub key: String,
    pub segment: u64,
    pub kind: String,
    pub request_digest: String,
    pub repeatable: bool,
    pub state: String,
    pub owner_generation: u64,
    pub receipt_digest: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobEvent {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub data: Json,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "value", rename_all = "snake_case")]
enum Receipt {
    Ok(Json),
    Error(String),
}

#[derive(Clone, Copy, Debug)]
pub enum Charge {
    Step,
    Task,
}

#[derive(Clone, Debug)]
pub enum Finish {
    Success(Json),
    Failed(ErrorClass),
    Suspended,
}

#[derive(Clone, Debug)]
pub enum Reconciliation {
    Completed(Json),
    NotExecuted,
}

#[derive(Clone)]
pub struct DurableStore {
    store: Store,
}

impl DurableStore {
    pub fn open(path: impl AsRef<Path>) -> KernelResult<Self> {
        Ok(Self {
            store: Store::open(path)?,
        })
    }

    pub fn from_store(store: Store) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn enqueue(&self, spec: &DurableSpec) -> KernelResult<JobRecord> {
        spec.validate()?;
        self.store.write(|tx| {
            enabled(tx)?;
            let id = JobId::from_hex(&random_hex(tx)?)?;
            let now = now_ms();
            let deadline = now.saturating_add(spec.policy.wall_timeout_ms);
            tx.execute(
                "INSERT INTO durable_jobs(id,spec_json,status,created_ms,deadline_ms,available_ms) VALUES(?1,?2,'queued',?3,?4,?3)",
                params![id.as_str(), json(spec)?, now, deadline],
            ).map_err(db)?;
            journal(tx, &id, j!({"event":"queued","version":DURABLE_VERSION}))?;
            read_job(tx, &id)
        })
    }

    pub fn inspect(&self, id: &JobId) -> KernelResult<JobRecord> {
        let conn = self.store.lock()?;
        read_job(&conn, id)
    }

    pub fn list(&self, limit: u32) -> KernelResult<Vec<JobRecord>> {
        page_size(limit)?;
        let conn = self.store.lock()?;
        let mut stmt = conn
            .prepare("SELECT id FROM durable_jobs ORDER BY created_ms DESC,id DESC LIMIT ?1")
            .map_err(db)?;
        let ids = stmt
            .query_map([limit], |row| row.get::<_, String>(0))
            .map_err(db)?;
        ids.map(|id| read_job(&conn, &id.map_err(db)?.parse()?))
            .collect()
    }

    pub fn events(&self, id: &JobId, after: u64, limit: u32) -> KernelResult<Vec<JobEvent>> {
        page_size(limit)?;
        let conn = self.store.lock()?;
        read_job(&conn, id)?;
        let mut stmt = conn.prepare("SELECT sequence,timestamp_ms,event_json FROM durable_events WHERE job_id=?1 AND sequence>?2 ORDER BY sequence LIMIT ?3").map_err(db)?;
        let rows = stmt
            .query_map(params![id.as_str(), after, limit], |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(db)?;
        rows.map(|row| {
            let (sequence, timestamp_ms, data) = row.map_err(db)?;
            Ok(JobEvent {
                sequence,
                timestamp_ms,
                data: decode(&data)?,
            })
        })
        .collect()
    }

    pub fn effects(&self, id: &JobId) -> KernelResult<Vec<EffectRecord>> {
        let conn = self.store.lock()?;
        read_job(&conn, id)?;
        let mut stmt = conn.prepare("SELECT effect_key,segment,kind,request_digest,repeatable,state,owner_generation,receipt_digest FROM durable_effects WHERE job_id=?1 ORDER BY segment,effect_key").map_err(db)?;
        let rows = stmt
            .query_map([id.as_str()], |row| {
                Ok(EffectRecord {
                    key: row.get(0)?,
                    segment: row.get(1)?,
                    kind: row.get(2)?,
                    request_digest: row.get(3)?,
                    repeatable: row.get(4)?,
                    state: row.get(5)?,
                    owner_generation: row.get(6)?,
                    receipt_digest: row.get(7)?,
                })
            })
            .map_err(db)?;
        rows.map(|row| row.map_err(db)).collect()
    }

    pub fn result(&self, id: &JobId) -> KernelResult<Json> {
        let conn = self.store.lock()?;
        let job = read_job(&conn, id)?;
        if job.status != JobStatus::Succeeded {
            return Err(err(
                ErrorClass::InvalidTransition,
                "job has no committed result",
            ));
        }
        let (data, hash): (String, String) = conn
            .query_row(
                "SELECT result_json,result_digest FROM durable_jobs WHERE id=?1",
                [id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(db)?;
        verified(&data, &hash)
    }

    /// Recover an expired lease without dispatching effects. A live lease is
    /// never stolen, and no automatically recovered job runs until claimed.
    pub fn recover(&self, id: &JobId) -> KernelResult<JobRecord> {
        self.store.write(|tx| {
            enabled(tx)?;
            let job = read_job(tx, id)?;
            recover_job(tx, job)
        })
    }

    pub fn claim(&self, id: &JobId, spec: &DurableSpec) -> KernelResult<DurableSession> {
        spec.validate()?;
        // Reject source/configuration/argument drift before changing job state.
        if &self.inspect(id)?.spec != spec {
            return Err(err(
                ErrorClass::Conflict,
                "durable source, invocation, configuration or policy changed",
            ));
        }
        self.recover(id)?;
        let (job, token) = self.store.write(|tx| {
            enabled(tx)?;
            let job = read_job(tx, id)?;
            if &job.spec != spec {
                return Err(err(ErrorClass::Conflict, "durable spec changed"));
            }
            let now = now_ms();
            if !matches!(job.status, JobStatus::Queued | JobStatus::Suspended)
                || job.available_ms > now
                || job.cancel_requested
                || now >= job.deadline_ms
                || job.generation >= u64::from(job.spec.policy.max_attempts)
                || uncertain(tx, id)?
            {
                return Err(err(ErrorClass::InvalidTransition, "job is not claimable (live lease, wait, cancellation, deadline, attempts or reconciliation)"));
            }
            let token = random_hex(tx)?;
            let generation = job.generation + 1;
            tx.execute(
                "UPDATE durable_jobs SET status='running',generation=?2,lease_token=?3,lease_until_ms=?4,attempt_run_id=NULL WHERE id=?1",
                params![id.as_str(), generation, token, now.saturating_add(spec.policy.lease_ms)],
            ).map_err(db)?;
            journal(tx, id, j!({"event":"claimed","generation":generation}))?;
            Ok((read_job(tx, id)?, token))
        })?;
        Ok(DurableSession {
            store: self.clone(),
            id: id.clone(),
            generation: job.generation,
            token,
            spec: spec.clone(),
            model_gate: Arc::new(Mutex::new(())),
        })
    }

    pub fn request_cancel(&self, id: &JobId) -> KernelResult<JobRecord> {
        self.store.write(|tx| {
            enabled(tx)?;
            let job = read_job(tx, id)?;
            let job = recover_job(tx, job)?;
            if job.status.terminal() {
                return Ok(job);
            }
            if !job.cancel_requested {
                tx.execute(
                    "UPDATE durable_jobs SET cancel_requested=1 WHERE id=?1",
                    [id.as_str()],
                )
                .map_err(db)?;
                journal(tx, id, j!({"event":"cancel_requested"}))?;
            }
            if matches!(job.status, JobStatus::Queued | JobStatus::Suspended) {
                set_status(
                    tx,
                    id,
                    JobStatus::Cancelled,
                    now_ms(),
                    Some(ErrorClass::Cancelled),
                )?;
            }
            read_job(tx, id)
        })
    }

    /// Explicit operator reconciliation, never an inferred retry. The operator
    /// must establish that the former worker is stopped and the stated remote
    /// outcome is correct. No live lease can be reconciled.
    pub fn reconcile(
        &self,
        id: &JobId,
        key: &str,
        resolution: Reconciliation,
        old_worker_stopped: bool,
    ) -> KernelResult<JobRecord> {
        if !old_worker_stopped {
            return Err(err(
                ErrorClass::InvalidInput,
                "confirm the former worker is stopped before reconciliation",
            ));
        }
        self.store.write(|tx| {
            enabled(tx)?;
            let job = read_job(tx, id)?;
            if job.status != JobStatus::Blocked {
                return Err(err(ErrorClass::InvalidTransition, "only blocked jobs can be reconciled"));
            }
            let kind: String = tx.query_row(
                "SELECT kind FROM durable_effects WHERE job_id=?1 AND effect_key=?2 AND state='intent' AND repeatable=0",
                params![id.as_str(), key], |row| row.get(0),
            ).optional().map_err(db)?.ok_or_else(|| err(ErrorClass::NotFound, "unresolved external intent not found"))?;
            let decision = match resolution {
                Reconciliation::Completed(value) => {
                    confirm(tx, id, key, &kind, &Receipt::Ok(value), job.generation)?;
                    "completed"
                }
                Reconciliation::NotExecuted => {
                    tx.execute("UPDATE durable_effects SET state='retry_authorized' WHERE job_id=?1 AND effect_key=?2", params![id.as_str(), key]).map_err(db)?;
                    "not_executed"
                }
            };
            journal(tx, id, j!({"event":"reconciled","key":key,"decision":decision}))?;
            if !uncertain(tx, id)? {
                let current = read_job(tx, id)?;
                let status = if current.cancel_requested {
                    JobStatus::Cancelled
                } else if exhausted(&current) {
                    JobStatus::Failed
                } else {
                    JobStatus::Queued
                };
                set_status(tx, id, status, now_ms(), None)?;
            }
            read_job(tx, id)
        })
    }
}

fn page_size(limit: u32) -> KernelResult<()> {
    if !(1..=1000).contains(&limit) {
        return Err(err(ErrorClass::InvalidInput, "page size must be 1..1000"));
    }
    Ok(())
}

fn enabled(conn: &Connection) -> KernelResult<()> {
    let enabled: bool = conn
        .query_row(
            "SELECT execution_enabled FROM durable_meta WHERE id=1",
            [],
            |row| row.get(0),
        )
        .map_err(db)?;
    if !enabled {
        return Err(err(
            ErrorClass::Conflict,
            "snapshot is inspection-only for durable jobs; do not run a copied effect ledger",
        ));
    }
    Ok(())
}

fn read_job(conn: &Connection, id: &JobId) -> KernelResult<JobRecord> {
    let record = conn.query_row(
        "SELECT status,spec_json,created_ms,deadline_ms,available_ms,cancel_requested,generation,lease_until_ms,attempt_run_id,steps_used,tasks_used,tools_used,tokens_used,segment,checkpoint_digest,result_digest,last_sequence FROM durable_jobs WHERE id=?1",
        [id.as_str()],
        |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?,
            row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?,
            row.get::<_, Option<String>>(8)?, row.get(9)?, row.get(10)?, row.get(11)?, row.get(12)?, row.get(13)?,
            row.get(14)?, row.get(15)?, row.get(16)?,
        )),
    ).optional().map_err(db)?.ok_or_else(|| err(ErrorClass::NotFound, "durable job not found"))?;
    Ok(JobRecord {
        id: id.clone(),
        status: JobStatus::parse(&record.0)?,
        spec: decode(&record.1)?,
        created_ms: record.2,
        deadline_ms: record.3,
        available_ms: record.4,
        cancel_requested: record.5,
        generation: record.6,
        lease_until_ms: record.7,
        attempt_run_id: record.8.as_deref().map(str::parse).transpose()?,
        steps_used: record.9,
        tasks_used: record.10,
        tools_used: record.11,
        tokens_used: record.12,
        segment: record.13,
        checkpoint_digest: record.14,
        result_digest: record.15,
        last_sequence: record.16,
    })
}

fn journal(tx: &Transaction<'_>, id: &JobId, data: Json) -> KernelResult<()> {
    let next: u64 = tx
        .query_row(
            "SELECT last_sequence+1 FROM durable_jobs WHERE id=?1",
            [id.as_str()],
            |row| row.get(0),
        )
        .map_err(db)?;
    tx.execute(
        "INSERT INTO durable_events VALUES(?1,?2,?3,?4)",
        params![id.as_str(), next, now_ms(), json(&data)?],
    )
    .map_err(db)?;
    tx.execute(
        "UPDATE durable_jobs SET last_sequence=?2 WHERE id=?1",
        params![id.as_str(), next],
    )
    .map_err(db)?;
    Ok(())
}

fn uncertain(conn: &Connection, id: &JobId) -> KernelResult<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM durable_effects WHERE job_id=?1 AND state='intent' AND repeatable=0)", [id.as_str()], |row| row.get(0)).map_err(db)
}

fn exhausted(job: &JobRecord) -> bool {
    now_ms() >= job.deadline_ms
        || job.generation >= u64::from(job.spec.policy.max_attempts)
        || job.steps_used >= job.spec.steps
        || job.tokens_used > job.spec.tokens
}

fn set_status(
    tx: &Transaction<'_>,
    id: &JobId,
    status: JobStatus,
    available: u64,
    class: Option<ErrorClass>,
) -> KernelResult<()> {
    tx.execute(
        "UPDATE durable_jobs SET status=?2,available_ms=?3,lease_token=NULL,lease_until_ms=NULL WHERE id=?1",
        params![id.as_str(), status.as_str(), available],
    ).map_err(db)?;
    journal(tx, id, j!({"event":"state","status":status,"error":class}))
}

fn recover_job(tx: &Transaction<'_>, job: JobRecord) -> KernelResult<JobRecord> {
    let now = now_ms();
    if job.status == JobStatus::Running {
        if job.lease_until_ms.is_some_and(|until| now < until) {
            return Ok(job);
        }
        if let Some(attempt) = &job.attempt_run_id {
            let run = read_run(tx, attempt)?;
            if matches!(run.state, RunState::Running | RunState::CancelRequested) {
                transition(
                    tx,
                    attempt,
                    RunState::Interrupted,
                    Some(ErrorClass::Execution),
                )?;
            }
        }
        journal(
            tx,
            &job.id,
            j!({"event":"lease_expired","generation":job.generation}),
        )?;
        let status = if uncertain(tx, &job.id)? {
            JobStatus::Blocked
        } else if job.cancel_requested {
            JobStatus::Cancelled
        } else if exhausted(&job) {
            JobStatus::Failed
        } else if job.available_ms > now {
            JobStatus::Suspended
        } else {
            JobStatus::Queued
        };
        let available = job
            .available_ms
            .max(now.saturating_add(job.spec.policy.retry_delay_ms));
        set_status(tx, &job.id, status, available, None)?;
    } else if matches!(job.status, JobStatus::Queued | JobStatus::Suspended) && exhausted(&job) {
        set_status(
            tx,
            &job.id,
            JobStatus::Failed,
            now,
            Some(ErrorClass::Deadline),
        )?;
    }
    read_job(tx, &job.id)
}

/// Private lease token + monotonically increasing generation fence every
/// durable write. Expiry is a wall-clock recovery decision, not evidence
/// that an external effect has not executed.
#[derive(Clone)]
pub struct DurableSession {
    store: DurableStore,
    id: JobId,
    generation: u64,
    token: String,
    spec: DurableSpec,
    model_gate: Arc<Mutex<()>>,
}

enum Admission {
    Dispatch(u64),
    Replay(Receipt),
}

impl DurableSession {
    pub fn id(&self) -> &JobId {
        &self.id
    }
    pub fn spec(&self) -> &DurableSpec {
        &self.spec
    }
    pub fn record(&self) -> KernelResult<JobRecord> {
        self.store.inspect(&self.id)
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn fence(&self, conn: &Connection) -> KernelResult<JobRecord> {
        enabled(conn)?;
        let job = read_job(conn, &self.id)?;
        let token: Option<String> = conn
            .query_row(
                "SELECT lease_token FROM durable_jobs WHERE id=?1",
                [self.id.as_str()],
                |row| row.get(0),
            )
            .map_err(db)?;
        if job.status != JobStatus::Running
            || job.generation != self.generation
            || token.as_deref() != Some(self.token.as_str())
            || job.lease_until_ms.is_none_or(|until| now_ms() >= until)
        {
            return Err(err(ErrorClass::Conflict, "durable execution lease lost"));
        }
        Ok(job)
    }

    fn active(&self, conn: &Connection) -> KernelResult<JobRecord> {
        let job = self.fence(conn)?;
        if job.cancel_requested {
            return Err(err(ErrorClass::Cancelled, "durable execution cancelled"));
        }
        if now_ms() >= job.deadline_ms {
            return Err(err(ErrorClass::Deadline, "durable wall deadline exceeded"));
        }
        if job.tokens_used > job.spec.tokens {
            return Err(err(ErrorClass::Budget, "durable token budget exhausted"));
        }
        Ok(job)
    }

    /// Keep a valid lease alive even while cancellation/deadline is pending:
    /// a blocking call must retain the right to commit its actual outcome.
    pub fn renew(&self) -> KernelResult<bool> {
        self.store.store.write(|tx| {
            let job = self.fence(tx)?;
            tx.execute(
                "UPDATE durable_jobs SET lease_until_ms=?2 WHERE id=?1",
                params![
                    self.id.as_str(),
                    now_ms().saturating_add(self.spec.policy.lease_ms)
                ],
            )
            .map_err(db)?;
            Ok(job.cancel_requested)
        })
    }

    pub fn attach_attempt(&self, run: &RunId) -> KernelResult<()> {
        self.store.store.write(|tx| {
            let job = self.active(tx)?;
            if job.attempt_run_id.is_some() || read_run(tx, run)?.state != RunState::Running {
                return Err(err(ErrorClass::Conflict, "invalid durable attempt link"));
            }
            tx.execute(
                "UPDATE durable_jobs SET attempt_run_id=?2 WHERE id=?1",
                params![self.id.as_str(), run.as_str()],
            )
            .map_err(db)?;
            journal(
                tx,
                &self.id,
                j!({"event":"attempt","run_id":run,"generation":self.generation}),
            )
        })
    }

    pub fn charge(&self, charge: Charge) -> KernelResult<()> {
        self.store.store.write(|tx| {
            let job = self.active(tx)?;
            let (used, limit, sql) = match charge {
                Charge::Step => (
                    job.steps_used,
                    job.spec.steps,
                    "UPDATE durable_jobs SET steps_used=steps_used+1 WHERE id=?1",
                ),
                Charge::Task => (
                    job.tasks_used,
                    job.spec.tasks,
                    "UPDATE durable_jobs SET tasks_used=tasks_used+1 WHERE id=?1",
                ),
            };
            if used >= limit {
                return Err(err(
                    ErrorClass::Budget,
                    "durable execution budget exhausted",
                ));
            }
            tx.execute(sql, [self.id.as_str()]).map_err(db)?;
            Ok(())
        })
    }

    pub fn checkpoint(&self) -> KernelResult<Option<Json>> {
        let conn = self.store.store.lock()?;
        self.fence(&conn)?;
        let (data, hash): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT checkpoint_json,checkpoint_digest FROM durable_jobs WHERE id=?1",
                [self.id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(db)?;
        match (data, hash) {
            (Some(data), Some(hash)) => Ok(Some(verified(&data, &hash)?)),
            (None, None) => Ok(None),
            _ => Err(err(ErrorClass::Persistence, "incomplete checkpoint")),
        }
    }

    pub fn commit_checkpoint(
        &self,
        next_segment: u64,
        value: &Json,
        suspend_ms: Option<u64>,
    ) -> KernelResult<()> {
        let (data, hash) = payload(value)?;
        self.store.store.write(|tx| {
            let job = self.active(tx)?;
            if next_segment <= job.segment {
                return Err(err(ErrorClass::Conflict, "checkpoint did not advance"));
            }
            self.verify_consumed(tx, job.segment)?;
            let available = now_ms().saturating_add(suspend_ms.unwrap_or(0));
            tx.execute("UPDATE durable_jobs SET segment=?2,checkpoint_json=?3,checkpoint_digest=?4,available_ms=?5 WHERE id=?1",
                params![self.id.as_str(), next_segment, data, hash, available]).map_err(db)?;
            journal(tx, &self.id, j!({"event":"checkpoint","segment":next_segment,"digest":hash,"suspend_ms":suspend_ms}))
        })
    }

    fn verify_consumed(&self, conn: &Connection, from_segment: u64) -> KernelResult<()> {
        let unconsumed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM durable_effects WHERE job_id=?1 AND segment>=?2 AND (state<>'confirmed' OR seen_generation<>?3))",
            params![self.id.as_str(), from_segment, self.generation], |row| row.get(0),
        ).map_err(db)?;
        if unconsumed {
            return Err(err(
                ErrorClass::Conflict,
                "durable replay diverged or has unconsumed receipts",
            ));
        }
        Ok(())
    }

    /// Intent commits before dispatch. Only pure/read-only explicitly
    /// repeatable operations may be automatically retried after uncertainty.
    /// Confirmed receipts are immutable and replayed by logical identity.
    pub fn exchange(
        &self,
        segment: u64,
        key: &str,
        kind: &str,
        request: &Json,
        repeatable: bool,
        action: impl FnOnce(u64) -> std::result::Result<Json, String>,
    ) -> KernelResult<std::result::Result<Json, String>> {
        if !matches!(
            kind,
            "tool" | "model" | "clock" | "audio_load" | "microphone" | "environment"
        ) || key.len() > 1024
            || !key.bytes().all(|b| b.is_ascii_digit() || b == b'/')
            || key.is_empty()
        {
            return Err(err(
                ErrorClass::InvalidInput,
                "invalid effect identity or kind",
            ));
        }
        // Model admissions serialize across parallel tasks to reserve actual
        // remaining tokens; logical request identity excludes the dynamic cap.
        let _model_guard = if kind == "model" {
            Some(
                self.model_gate
                    .lock()
                    .map_err(|_| err(ErrorClass::Persistence, "model admission lock poisoned"))?,
            )
        } else {
            None
        };
        let mut semantic = request.clone();
        if kind == "model" {
            if let Some(obj) = semantic.as_object_mut() {
                obj.remove("max_tokens");
            }
        }
        let (_, request_digest) = payload(&semantic)?;
        let full_key = format!("{segment}/{key}");
        let admission = self.store.store.write(|tx| {
            let job = self.active(tx)?;
            if segment != job.segment {
                return Err(err(ErrorClass::Conflict, "effect belongs to a different checkpoint segment"));
            }
            let previous: Option<StoredEffect> = tx.query_row(
                "SELECT kind,request_digest,repeatable,state,output_json,receipt_digest FROM durable_effects WHERE job_id=?1 AND effect_key=?2",
                params![self.id.as_str(), full_key],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
            ).optional().map_err(db)?;
            if let Some((old_kind, hash, old_repeatable, state, output, receipt)) = &previous {
                if old_kind != kind || hash != &request_digest || *old_repeatable != repeatable {
                    return Err(err(ErrorClass::Conflict, "durable effect identity or request changed"));
                }
                if state == "confirmed" {
                    let output: Receipt = verified(
                        output.as_deref().ok_or_else(|| err(ErrorClass::Persistence, "missing effect result"))?,
                        receipt.as_deref().ok_or_else(|| err(ErrorClass::Persistence, "missing receipt digest"))?,
                    )?;
                    tx.execute("UPDATE durable_effects SET seen_generation=?3 WHERE job_id=?1 AND effect_key=?2", params![self.id.as_str(), full_key, self.generation]).map_err(db)?;
                    journal(tx, &self.id, j!({"event":"effect_replayed","key":full_key,"generation":self.generation}))?;
                    return Ok(Admission::Replay(output));
                }
                if state == "intent" && !repeatable {
                    return Err(err(ErrorClass::Conflict, "unresolved external effect requires reconciliation"));
                }
            }
            if kind == "tool" {
                if job.tools_used >= job.spec.tool_calls {
                    return Err(err(ErrorClass::Budget, "durable tool budget exhausted"));
                }
                tx.execute("UPDATE durable_jobs SET tools_used=tools_used+1 WHERE id=?1", [self.id.as_str()]).map_err(db)?;
            }
            let remaining = job.spec.tokens.saturating_sub(job.tokens_used);
            if kind == "model" && remaining == 0 {
                return Err(err(ErrorClass::Budget, "durable token budget exhausted"));
            }
            tx.execute(
                "INSERT INTO durable_effects(job_id,effect_key,segment,kind,request_digest,repeatable,state,owner_generation,seen_generation) VALUES(?1,?2,?3,?4,?5,?6,'intent',?7,?7)
                 ON CONFLICT(job_id,effect_key) DO UPDATE SET state='intent',owner_generation=excluded.owner_generation,seen_generation=excluded.seen_generation",
                params![self.id.as_str(), full_key, segment, kind, request_digest, repeatable, self.generation],
            ).map_err(db)?;
            journal(tx, &self.id, j!({"event":"effect_intent","key":full_key,"kind":kind,"repeatable":repeatable,"generation":self.generation}))?;
            Ok(Admission::Dispatch(remaining))
        })?;
        let result = match admission {
            Admission::Replay(receipt) => receipt,
            Admission::Dispatch(remaining) => {
                // Recheck the lease/cancellation immediately before calling the
                // host. If it was lost, retain the conservative intent.
                {
                    let conn = self.store.store.lock()?;
                    self.active(&conn)?;
                }
                let receipt = match action(remaining) {
                    Ok(value) => Receipt::Ok(value),
                    Err(_) if repeatable => {
                        Receipt::Error("repeatable durable effect failed".into())
                    }
                    Err(_) => {
                        return Err(err(
                            ErrorClass::Execution,
                            "external effect outcome is uncertain; reconcile before retry",
                        ));
                    }
                };
                self.store.store.write(|tx| {
                    self.fence(tx)?;
                    confirm(tx, &self.id, &full_key, kind, &receipt, self.generation)
                })?;
                receipt
            }
        };
        let job = self.record()?;
        if job.tokens_used > job.spec.tokens {
            return Err(err(
                ErrorClass::Budget,
                "confirmed provider usage exceeded durable token budget",
            ));
        }
        Ok(match result {
            Receipt::Ok(value) => Ok(value),
            Receipt::Error(error) => Err(error),
        })
    }

    pub fn finish(&self, finish: Finish) -> KernelResult<JobRecord> {
        self.store.store.write(|tx| {
            let job = self.fence(tx)?;
            let (status, class, available) = if uncertain(tx, &self.id)? {
                (JobStatus::Blocked, Some(ErrorClass::Conflict), now_ms())
            } else if job.cancel_requested {
                (JobStatus::Cancelled, Some(ErrorClass::Cancelled), now_ms())
            } else if now_ms() >= job.deadline_ms {
                (JobStatus::Failed, Some(ErrorClass::Deadline), now_ms())
            } else {
                match finish {
                    Finish::Success(value) => {
                        if self.verify_consumed(tx, job.segment).is_err() {
                            set_status(
                                tx,
                                &self.id,
                                JobStatus::Failed,
                                now_ms(),
                                Some(ErrorClass::Conflict),
                            )?;
                            return read_job(tx, &self.id);
                        }
                        let (result, hash) = match payload(&value) {
                            Ok(value) => value,
                            Err(error) => {
                                set_status(
                                    tx,
                                    &self.id,
                                    JobStatus::Failed,
                                    now_ms(),
                                    Some(error.class),
                                )?;
                                return read_job(tx, &self.id);
                            }
                        };
                        tx.execute(
                            "UPDATE durable_jobs SET result_json=?2,result_digest=?3 WHERE id=?1",
                            params![self.id.as_str(), result, hash],
                        )
                        .map_err(db)?;
                        (JobStatus::Succeeded, None, now_ms())
                    }
                    Finish::Failed(ErrorClass::Cancelled) => {
                        (JobStatus::Cancelled, Some(ErrorClass::Cancelled), now_ms())
                    }
                    Finish::Failed(class) => (JobStatus::Failed, Some(class), now_ms()),
                    Finish::Suspended => {
                        if job.checkpoint_digest.is_none() {
                            return Err(err(
                                ErrorClass::InvalidTransition,
                                "cannot suspend without a committed checkpoint",
                            ));
                        }
                        (JobStatus::Suspended, None, job.available_ms)
                    }
                }
            };
            set_status(tx, &self.id, status, available, class)?;
            read_job(tx, &self.id)
        })
    }
}

fn confirm(
    tx: &Transaction<'_>,
    id: &JobId,
    key: &str,
    kind: &str,
    receipt: &Receipt,
    generation: u64,
) -> KernelResult<()> {
    let (encoded, hash) = payload(receipt)?;
    let changed = tx.execute(
        "UPDATE durable_effects SET state='confirmed',output_json=?3,receipt_digest=?4,seen_generation=?5 WHERE job_id=?1 AND effect_key=?2 AND state='intent'",
        params![id.as_str(), key, encoded, hash, generation],
    ).map_err(db)?;
    if changed != 1 {
        return Err(err(ErrorClass::Conflict, "effect intent is not current"));
    }
    if kind == "model" {
        let count = match receipt {
            Receipt::Ok(value) => value.pointer("/usage/total_tokens").and_then(Json::as_u64),
            Receipt::Error(_) => None,
        }
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| {
            err(
                ErrorClass::InvalidInput,
                "model receipt requires actual token usage",
            )
        })?;
        let job = read_job(tx, id)?;
        let total = job
            .tokens_used
            .checked_add(count)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| err(ErrorClass::Budget, "model usage counter overflow"))?;
        tx.execute(
            "UPDATE durable_jobs SET tokens_used=?2 WHERE id=?1",
            params![id.as_str(), total],
        )
        .map_err(db)?;
    }
    journal(
        tx,
        id,
        j!({"event":"effect_confirmed","key":key,"receipt_digest":hash,"generation":generation}),
    )
}
