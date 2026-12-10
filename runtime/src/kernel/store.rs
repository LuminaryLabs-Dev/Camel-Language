//! SQLite journal. Every mutation uses BEGIN IMMEDIATE and a scoped transaction.
use super::contract::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const SCHEMA_VERSION: i64 = 7;
const APPLICATION_ID: i64 = 0x43414d4c;
const V1: &str = include_str!("schema/001.sql");
const V2: &str = include_str!("schema/002.sql");
const V3: &str = include_str!("schema/003.sql");
const V4: &str = include_str!("schema/004.sql");
const V5: &str = include_str!("schema/005.sql");
const V6: &str = include_str!("schema/006.sql");
const V7: &str = include_str!("schema/007.sql");
pub const MAX_PAGE: u32 = 1000;
pub const MAX_ARTIFACT_BYTES: usize = 1024 * 1024;

pub(super) fn db(error: rusqlite::Error) -> KernelError {
    KernelError::new(ErrorClass::Persistence, error.to_string())
}

fn io(error: std::io::Error) -> KernelError {
    KernelError::new(ErrorClass::Persistence, error.to_string())
}

pub(super) fn json<T: Serialize>(value: &T) -> KernelResult<String> {
    serde_json::to_string(value)
        .map_err(|error| KernelError::new(ErrorClass::Persistence, error.to_string()))
}

pub(super) fn decode<T: DeserializeOwned>(value: &str) -> KernelResult<T> {
    serde_json::from_str(value)
        .map_err(|error| KernelError::new(ErrorClass::Persistence, error.to_string()))
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as u64
}

pub(super) fn random_hex(conn: &Connection) -> KernelResult<String> {
    conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))
        .map_err(db)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BudgetRecord {
    pub tokens_used: u64,
    pub tokens_limit: u64,
    pub tool_calls_used: u64,
    pub tool_calls_limit: u64,
    pub elapsed_ms: u64,
    pub deadline_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub id: ArtifactId,
    pub run_id: RunId,
    pub kind: ArtifactKind,
    pub bytes: u64,
    pub content_captured: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EventPage {
    pub run: RunRecord,
    pub events: Vec<EventEnvelope>,
    pub next_sequence: u64,
    pub complete: bool,
}

#[derive(Clone)]
pub struct Store {
    connection: Arc<Mutex<Connection>>,
}

impl Store {
    /// Explicit path only. Refuse unrelated SQLite databases and future schema versions.
    pub fn open(path: impl AsRef<Path>) -> KernelResult<Self> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(KernelError::new(
                ErrorClass::InvalidInput,
                "a persistent database path is required",
            ));
        }
        // Reserve new database files with private OS-default tempfile permissions.
        // Never replace an existing file or silently redirect to a temporary database.
        if !path.exists() {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let file = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
            match file.persist_noclobber(path) {
                Ok(_) => {}
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(io(error.error)),
            }
        }
        let mut connection = Connection::open(path).map_err(db)?;
        // FULL-sync writes on Windows can queue behind many independent writers.
        // Bound the SQLite lock wait without retrying a transaction or weakening fences.
        connection
            .busy_timeout(Duration::from_secs(30))
            .map_err(db)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(db)?;
        migrate(&mut connection)?;
        let mode: String = connection
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .map_err(db)?;
        if !matches!(mode.as_str(), "wal" | "delete" | "truncate" | "persist") {
            return Err(KernelError::new(
                ErrorClass::Persistence,
                "unsafe journal mode",
            ));
        }
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(db)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    /// Inspect an existing current-schema journal without creating files,
    /// migrating schemas or acquiring write transactions. The connection
    /// cannot execute mutations, even if a caller uses a write API.
    pub fn open_inspection(path: impl AsRef<Path>) -> KernelResult<Self> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(KernelError::new(
                ErrorClass::NotFound,
                "existing Camel database is required for inspection",
            ));
        }
        let connection =
            Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(db)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(db)?;
        let (id, version) = schema_identity(&connection)?;
        if id != APPLICATION_ID || version != SCHEMA_VERSION {
            return Err(KernelError::new(
                ErrorClass::IncompatibleSchema,
                "inspection requires an existing current-schema Camel database",
            ));
        }
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    pub(super) fn lock(&self) -> KernelResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| KernelError::new(ErrorClass::Persistence, "kernel store lock poisoned"))
    }

    pub(super) fn write<T>(
        &self,
        apply: impl FnOnce(&Transaction<'_>) -> KernelResult<T>,
    ) -> KernelResult<T> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let value = apply(&tx)?;
        tx.commit().map_err(db)?;
        Ok(value)
    }

    pub fn create_run(&self) -> KernelResult<RunRecord> {
        self.write(|tx| {
            let id = RunId::from_hex(&random_hex(tx)?)?;
            let now = now_ms();
            tx.execute(
                "INSERT INTO runs(id,state,created_ms,updated_ms) VALUES(?1,'created',?2,?2)",
                params![id.as_str(), now],
            )
            .map_err(db)?;
            append(
                tx,
                &id,
                EventData::State {
                    from: None,
                    to: RunState::Created,
                    error: None,
                },
            )?;
            read_run(tx, &id)
        })
    }

    pub fn inspect(&self, id: &RunId) -> KernelResult<RunRecord> {
        let conn = self.lock()?;
        read_run(&conn, id)
    }

    pub fn list(&self, limit: u32) -> KernelResult<Vec<RunRecord>> {
        check_limit(limit)?;
        let conn = self.lock()?;
        let mut query = conn
            .prepare("SELECT id FROM runs ORDER BY created_ms DESC,id DESC LIMIT ?1")
            .map_err(db)?;
        let rows = query
            .query_map([limit], |row| row.get::<_, String>(0))
            .map_err(db)?;
        rows.map(|row| read_run(&conn, &row.map_err(db)?.parse()?))
            .collect()
    }

    pub fn transition(
        &self,
        id: &RunId,
        next: RunState,
        error: Option<ErrorClass>,
    ) -> KernelResult<RunRecord> {
        self.write(|tx| transition(tx, id, next, error))
    }

    pub fn request_cancel(&self, id: &RunId) -> KernelResult<RunRecord> {
        self.write(|tx| {
            let record = read_run(tx, id)?;
            match record.state {
                RunState::Created => {
                    transition(tx, id, RunState::Cancelled, Some(ErrorClass::Cancelled))
                }
                RunState::Running => transition(tx, id, RunState::CancelRequested, None),
                RunState::CancelRequested | RunState::Cancelled => Ok(record),
                _ => Err(KernelError::new(
                    ErrorClass::InvalidTransition,
                    "run is terminal",
                )),
            }
        })
    }

    /// Called by the legacy observer adapter. Pair IDs only within the same run.
    pub fn observe(&self, id: &RunId, observation: Observation) -> KernelResult<EventEnvelope> {
        self.write(|tx| {
            require_active(tx, id)?;
            let data = match observation {
                Observation::Started { operation, kind } => {
                    let hex = random_hex(tx)?;
                    let entity = match kind {
                        OperationKind::Workflow | OperationKind::Task => EntityId::Task { id: TaskId::from_hex(&hex)? },
                        OperationKind::Agent => EntityId::Agent { id: AgentId::from_hex(&hex)? },
                        _ => EntityId::Effect { id: EffectId::from_hex(&hex)? },
                    };
                    tx.execute(
                        "INSERT INTO operations(run_id,legacy_id,entity_json,kind_json) VALUES(?1,?2,?3,?4)",
                        params![id.as_str(), operation, json(&entity)?, json(&kind)?],
                    ).map_err(db)?;
                    EventData::OperationStarted { operation, kind, entity }
                }
                Observation::Finished { operation, success, elapsed_ms } => {
                    let (entity, kind): (String, String) = tx.query_row(
                        "SELECT entity_json,kind_json FROM operations WHERE run_id=?1 AND legacy_id=?2 AND finished=0",
                        params![id.as_str(), operation],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    ).optional().map_err(db)?.ok_or_else(|| KernelError::new(ErrorClass::Conflict, "operation is missing or already finished"))?;
                    tx.execute(
                        "UPDATE operations SET finished=1 WHERE run_id=?1 AND legacy_id=?2",
                        params![id.as_str(), operation],
                    ).map_err(db)?;
                    let entity = decode(&entity)?;
                    let event = append(tx, id, EventData::OperationFinished { operation, entity, success, elapsed_ms })?;
                    if success && decode::<OperationKind>(&kind)? == OperationKind::Checkpoint {
                        let artifact = insert_artifact(tx, id, ArtifactKind::Checkpoint, None)?;
                        append(tx, id, EventData::Checkpoint { artifact: artifact.id })?;
                    }
                    return Ok(event);
                }
                Observation::Data(data) => {
                    match &data {
                        EventData::Budget { tokens_used, tokens_limit, tool_calls_used, tool_calls_limit, elapsed_ms, deadline_ms } => {
                            tx.execute(
                                "INSERT INTO budgets VALUES(?1,?2,?3,?4,?5,?6,?7)
                                 ON CONFLICT(run_id) DO UPDATE SET
                                 tokens_used=max(tokens_used,excluded.tokens_used),
                                 tokens_limit=excluded.tokens_limit,
                                 tool_calls_used=max(tool_calls_used,excluded.tool_calls_used),
                                 tool_calls_limit=excluded.tool_calls_limit,
                                 elapsed_ms=max(elapsed_ms,excluded.elapsed_ms),
                                 deadline_ms=excluded.deadline_ms",
                                params![id.as_str(), tokens_used, tokens_limit, tool_calls_used, tool_calls_limit, elapsed_ms, deadline_ms],
                            ).map_err(db)?;
                        }
                        EventData::LogRedacted | EventData::Diagnostic { .. } => {}
                        _ => return Err(KernelError::new(ErrorClass::InvalidInput, "reserved kernel event")),
                    }
                    data
                }
            };
            append(tx, id, data)
        })
    }

    pub fn budget(&self, id: &RunId) -> KernelResult<Option<BudgetRecord>> {
        let conn = self.lock()?;
        read_run(&conn, id)?;
        conn.query_row(
            "SELECT tokens_used,tokens_limit,tool_calls_used,tool_calls_limit,elapsed_ms,deadline_ms FROM budgets WHERE run_id=?1",
            [id.as_str()],
            |row| Ok(BudgetRecord { tokens_used: row.get(0)?, tokens_limit: row.get(1)?, tool_calls_used: row.get(2)?, tool_calls_limit: row.get(3)?, elapsed_ms: row.get(4)?, deadline_ms: row.get(5)? }),
        ).optional().map_err(db)
    }

    /// Metadata by default; result payloads are opt-in, bounded and explicitly sensitive.
    pub fn artifact(
        &self,
        id: &RunId,
        kind: ArtifactKind,
        content: Option<&serde_json::Value>,
    ) -> KernelResult<ArtifactRecord> {
        if content.is_some() && kind != ArtifactKind::Result {
            return Err(KernelError::new(
                ErrorClass::SensitivePayload,
                "only explicitly captured result JSON is supported",
            ));
        }
        let encoded = content.map(json).transpose()?;
        if encoded
            .as_ref()
            .is_some_and(|value| value.len() > MAX_ARTIFACT_BYTES)
        {
            return Err(KernelError::new(
                ErrorClass::SensitivePayload,
                "artifact exceeds one MiB",
            ));
        }
        self.write(|tx| {
            require_active(tx, id)?;
            let record = insert_artifact(tx, id, kind, encoded.as_deref())?;
            append(
                tx,
                id,
                EventData::Artifact {
                    artifact: record.id.clone(),
                    kind,
                    bytes: record.bytes,
                },
            )?;
            Ok(record)
        })
    }

    pub fn artifacts(&self, id: &RunId) -> KernelResult<Vec<ArtifactRecord>> {
        let conn = self.lock()?;
        read_run(&conn, id)?;
        let mut query = conn.prepare("SELECT id,kind_json,byte_count,content_json IS NOT NULL FROM artifacts WHERE run_id=?1 ORDER BY id").map_err(db)?;
        let rows = query
            .query_map([id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            })
            .map_err(db)?;
        rows.map(|row| {
            let (artifact, kind, bytes, content_captured) = row.map_err(db)?;
            Ok(ArtifactRecord {
                id: artifact.parse()?,
                run_id: id.clone(),
                kind: decode(&kind)?,
                bytes,
                content_captured,
            })
        })
        .collect()
    }

    pub fn export_artifact(
        &self,
        id: &RunId,
        artifact: &ArtifactId,
    ) -> KernelResult<Option<serde_json::Value>> {
        let conn = self.lock()?;
        let content: Option<String> = conn
            .query_row(
                "SELECT content_json FROM artifacts WHERE run_id=?1 AND id=?2",
                params![id.as_str(), artifact.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?
            .ok_or_else(|| KernelError::new(ErrorClass::NotFound, "artifact not found in run"))?;
        content.as_deref().map(decode).transpose()
    }

    /// Snapshot of one run and its ordered event page, suitable for polling subscriptions.
    pub fn events(&self, id: &RunId, after: u64, limit: u32) -> KernelResult<EventPage> {
        check_limit(limit)?;
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db)?;
        let run = read_run(&tx, id)?;
        if after > run.last_sequence {
            return Err(KernelError::new(
                ErrorClass::InvalidInput,
                "cursor exceeds last sequence",
            ));
        }
        let events = {
            let mut statement = tx.prepare("SELECT sequence,timestamp_ms,version,data_json FROM events WHERE run_id=?1 AND sequence>?2 ORDER BY sequence LIMIT ?3").map_err(db)?;
            let rows = statement
                .query_map(params![id.as_str(), after, limit], |row| {
                    Ok((
                        row.get::<_, u64>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, u32>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(db)?;
            rows.map(|row| {
                let (sequence, timestamp_ms, version, data) = row.map_err(db)?;
                Ok(EventEnvelope {
                    version,
                    run_id: id.clone(),
                    sequence,
                    timestamp_ms,
                    data: decode(&data)?,
                })
            })
            .collect::<KernelResult<Vec<_>>>()?
        };
        tx.commit().map_err(db)?;
        let next_sequence = events.last().map_or(after, |event| event.sequence);
        let complete = run.state.terminal() && next_sequence == run.last_sequence;
        Ok(EventPage {
            run,
            events,
            next_sequence,
            complete,
        })
    }

    /// Online SQLite snapshot; never copy a live WAL database as a raw file.
    /// Destination must not exist. The original DB is never replaced.
    pub fn backup(&self, destination: impl AsRef<Path>) -> KernelResult<()> {
        let conn = self.lock()?;
        snapshot(&conn, destination.as_ref())
    }

    pub fn restore(backup: impl AsRef<Path>, destination: impl AsRef<Path>) -> KernelResult<()> {
        let source =
            Connection::open_with_flags(backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(db)?;
        source.busy_timeout(Duration::from_secs(5)).map_err(db)?;
        integrity(&source)?;
        snapshot(&source, destination.as_ref())
    }
}

fn check_limit(limit: u32) -> KernelResult<()> {
    if limit == 0 || limit > MAX_PAGE {
        return Err(KernelError::new(
            ErrorClass::InvalidInput,
            "page size must be 1..1000",
        ));
    }
    Ok(())
}

fn schema_identity(conn: &Connection) -> KernelResult<(i64, i64)> {
    let id = conn
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(db)?;
    let version = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db)?;
    Ok((id, version))
}

fn migrate(conn: &mut Connection) -> KernelResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)?;
    let (id, version) = schema_identity(&tx)?;
    if version == 0 && id == 0 {
        let tables: i64 = tx
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .map_err(db)?;
        if tables != 0 {
            return Err(KernelError::new(
                ErrorClass::IncompatibleSchema,
                "not an empty or Camel kernel database",
            ));
        }
        tx.execute_batch(V1).map_err(db)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(db)?;
        tx.pragma_update(None, "user_version", 1).map_err(db)?;
    } else if id != APPLICATION_ID || !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(KernelError::new(
            ErrorClass::IncompatibleSchema,
            "unsupported Camel database identity or version",
        ));
    }
    if version < 2 {
        tx.execute_batch(V2).map_err(db)?;
        tx.pragma_update(None, "user_version", 2).map_err(db)?;
    }
    if version < 3 {
        tx.execute_batch(V3).map_err(db)?;
        tx.pragma_update(None, "user_version", 3).map_err(db)?;
    }
    if version < 4 {
        tx.execute_batch(V4).map_err(db)?;
        tx.pragma_update(None, "user_version", 4).map_err(db)?;
    }
    if version < 5 {
        tx.execute_batch(V5).map_err(db)?;
        tx.pragma_update(None, "user_version", 5).map_err(db)?;
    }
    if version < 6 {
        tx.execute_batch(V6).map_err(db)?;
        tx.pragma_update(None, "user_version", 6).map_err(db)?;
    }
    if version < 7 {
        tx.execute_batch(V7).map_err(db)?;
        tx.pragma_update(None, "user_version", 7).map_err(db)?;
    }
    tx.commit().map_err(db)
}

pub(super) fn read_run(conn: &Connection, id: &RunId) -> KernelResult<RunRecord> {
    let (state, created_ms, updated_ms, last_sequence, error): (
        String,
        u64,
        u64,
        u64,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT state,created_ms,updated_ms,last_sequence,error_json FROM runs WHERE id=?1",
            [id.as_str()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or_else(|| KernelError::new(ErrorClass::NotFound, "run not found"))?;
    Ok(RunRecord {
        version: CONTRACT_VERSION,
        id: id.clone(),
        state: state.parse()?,
        created_ms,
        updated_ms,
        last_sequence,
        error: error.as_deref().map(decode).transpose()?,
    })
}

fn require_active(conn: &Connection, id: &RunId) -> KernelResult<RunRecord> {
    let run = read_run(conn, id)?;
    if !matches!(run.state, RunState::Running | RunState::CancelRequested) {
        return Err(KernelError::new(
            ErrorClass::InvalidTransition,
            "run is not active",
        ));
    }
    Ok(run)
}

fn append(tx: &Transaction<'_>, id: &RunId, data: EventData) -> KernelResult<EventEnvelope> {
    let run = read_run(tx, id)?;
    let sequence = run
        .last_sequence
        .checked_add(1)
        .ok_or_else(|| KernelError::new(ErrorClass::Persistence, "event sequence exhausted"))?;
    let timestamp_ms = now_ms().max(run.updated_ms);
    tx.execute(
        "INSERT INTO events(run_id,sequence,timestamp_ms,version,data_json) VALUES(?1,?2,?3,?4,?5)",
        params![
            id.as_str(),
            sequence,
            timestamp_ms,
            CONTRACT_VERSION,
            json(&data)?
        ],
    )
    .map_err(db)?;
    tx.execute(
        "UPDATE runs SET last_sequence=?2,updated_ms=?3 WHERE id=?1",
        params![id.as_str(), sequence, timestamp_ms],
    )
    .map_err(db)?;
    Ok(EventEnvelope {
        version: CONTRACT_VERSION,
        run_id: id.clone(),
        sequence,
        timestamp_ms,
        data,
    })
}

pub(super) fn transition(
    tx: &Transaction<'_>,
    id: &RunId,
    next: RunState,
    error: Option<ErrorClass>,
) -> KernelResult<RunRecord> {
    let run = read_run(tx, id)?;
    if !run.state.allows(next)
        || (matches!(
            next,
            RunState::Failed | RunState::Cancelled | RunState::Interrupted
        ) != error.is_some())
    {
        return Err(KernelError::new(
            ErrorClass::InvalidTransition,
            "illegal run state or error class",
        ));
    }
    if next == RunState::Succeeded {
        let open: i64 = tx
            .query_row(
                "SELECT count(*) FROM operations WHERE run_id=?1 AND finished=0",
                [id.as_str()],
                |row| row.get(0),
            )
            .map_err(db)?;
        if open != 0 {
            return Err(KernelError::new(
                ErrorClass::Conflict,
                "run has unfinished operations",
            ));
        }
    }
    tx.execute(
        "UPDATE runs SET state=?2,error_json=?3 WHERE id=?1",
        params![
            id.as_str(),
            next.as_str(),
            error.as_ref().map(json).transpose()?
        ],
    )
    .map_err(db)?;
    append(
        tx,
        id,
        EventData::State {
            from: Some(run.state),
            to: next,
            error,
        },
    )?;
    read_run(tx, id)
}

fn insert_artifact(
    tx: &Transaction<'_>,
    id: &RunId,
    kind: ArtifactKind,
    content: Option<&str>,
) -> KernelResult<ArtifactRecord> {
    let artifact = ArtifactId::from_hex(&random_hex(tx)?)?;
    let bytes = content.map_or(0, |value| value.len() as u64);
    tx.execute(
        "INSERT INTO artifacts(id,run_id,kind_json,byte_count,content_json) VALUES(?1,?2,?3,?4,?5)",
        params![artifact.as_str(), id.as_str(), json(&kind)?, bytes, content],
    )
    .map_err(db)?;
    Ok(ArtifactRecord {
        id: artifact,
        run_id: id.clone(),
        kind,
        bytes,
        content_captured: content.is_some(),
    })
}

fn integrity(conn: &Connection) -> KernelResult<()> {
    let (id, version) = schema_identity(conn)?;
    if id != APPLICATION_ID || !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(KernelError::new(
            ErrorClass::IncompatibleSchema,
            "not a supported Camel backup",
        ));
    }
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(db)?;
    let violations = conn
        .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
        .optional()
        .map_err(db)?;
    if result != "ok" || violations.is_some() {
        return Err(KernelError::new(
            ErrorClass::Persistence,
            "backup integrity check failed",
        ));
    }
    Ok(())
}

fn snapshot(conn: &Connection, destination: &Path) -> KernelResult<()> {
    if destination.exists() {
        return Err(KernelError::new(
            ErrorClass::Conflict,
            "backup/restore destination already exists",
        ));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(io)?
        .into_temp_path();
    let path = temp
        .to_str()
        .ok_or_else(|| KernelError::new(ErrorClass::InvalidInput, "non-UTF8 snapshot path"))?;
    conn.execute("VACUUM INTO ?1", [path]).map_err(db)?;
    {
        let copy = Connection::open(path).map_err(db)?;
        integrity(&copy)?;
        // Durable effects cannot safely be replayed from a forked backup.
        // Preserve evidence and all R01 data; disable durable job mutations.
        if schema_identity(&copy)?.1 >= 3 {
            copy.execute("UPDATE durable_meta SET execution_enabled=0 WHERE id=1", [])
                .map_err(db)?;
        }
        if schema_identity(&copy)?.1 >= 4 {
            copy.execute("UPDATE memory_meta SET access_enabled=0 WHERE id=1", [])
                .map_err(db)?;
        }
        if schema_identity(&copy)?.1 >= 5 {
            copy.execute("UPDATE society_meta SET dispatch_enabled=0 WHERE id=1", [])
                .map_err(db)?;
        }
        if schema_identity(&copy)?.1 >= 6 {
            copy.execute("UPDATE project_meta SET dispatch_enabled=0 WHERE id=1", [])
                .map_err(db)?;
        }
        integrity(&copy)?;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(io)?
        .sync_all()
        .map_err(io)?;
    temp.persist_noclobber(destination)
        .map_err(|error| io(error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_waits_past_previous_busy_timeout_without_replaying_event() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("contended.sqlite");
        let writer = Store::open(&path).unwrap();
        let id = writer.create_run().unwrap().id;
        writer.transition(&id, RunState::Running, None).unwrap();
        let mut blocker = Connection::open(&path).unwrap();
        let transaction = blocker
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let (started, ready) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            writer.observe(&id, Observation::Data(EventData::LogRedacted))
        });
        ready.recv().unwrap();
        std::thread::sleep(Duration::from_secs(6));
        transaction.commit().unwrap();
        let event = worker.join().unwrap().unwrap();
        assert_eq!(event.sequence, 3);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.inspect(&event.run_id).unwrap().last_sequence, 3);
    }

    #[test]
    fn earlier_schema_migrates_without_losing_records() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("v1.sqlite");
        let id = RunId::from_hex("1234567890abcdef1234567890abcdef").unwrap();
        {
            let mut conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", true).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch(V1).unwrap();
            tx.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            tx.pragma_update(None, "user_version", 1).unwrap();
            tx.execute(
                "INSERT INTO runs(id,state,created_ms,updated_ms) VALUES(?1,'created',1,1)",
                [id.as_str()],
            )
            .unwrap();
            append(
                &tx,
                &id,
                EventData::State {
                    from: None,
                    to: RunState::Created,
                    error: None,
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let store = Store::open(path).unwrap();
        assert_eq!(store.inspect(&id).unwrap().last_sequence, 1);
        assert!(store.artifacts(&id).unwrap().is_empty());
        assert_eq!(
            schema_identity(&store.lock().unwrap()).unwrap().1,
            SCHEMA_VERSION
        );
    }
}

#[cfg(test)]
mod inspection_tests {
    use super::*;

    #[test]
    fn inspection_never_creates_or_mutates_a_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.sqlite");
        assert!(Store::open_inspection(&path).is_err());
        assert!(!path.exists());
        let writer = Store::open(&path).unwrap();
        let run = writer.create_run().unwrap();
        let reader = Store::open_inspection(&path).unwrap();
        assert_eq!(reader.inspect(&run.id).unwrap().id, run.id);
        assert!(reader.create_run().is_err());
        assert_eq!(writer.list(100).unwrap().len(), 1);
    }
}
