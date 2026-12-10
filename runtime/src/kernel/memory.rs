//! R03: scoped agent identities, versioned state and provenance-bearing memory.
//! The OS account/database owner is trusted; grants isolate API callers, not
//! arbitrary code with direct filesystem access.
use super::{
    contract::*,
    durable::digest,
    store::{db, decode, json, now_ms, random_hex, Store},
};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    str::FromStr,
};

pub const MAX_SCOPE_RECORDS: u64 = 1000;
pub const MAX_SCOPE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BODY: usize = 4096;
const MAX_STATE: usize = 8192;
const MAX_CONTEXT: u32 = 16_384;
const MAX_TTL: u64 = 365 * 86_400_000;
const MAX_AGENTS: u64 = 64;

fn err(class: ErrorClass, message: &str) -> KernelError {
    KernelError::new(class, message)
}
fn invalid(message: &str) -> KernelError {
    err(ErrorClass::InvalidInput, message)
}
fn denied() -> KernelError {
    err(
        ErrorClass::Approval,
        "memory grant does not authorize this operation",
    )
}
fn bounded(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.len() <= limit && !text.contains('\0')
}
fn enum_text<T: Serialize>(value: &T) -> KernelResult<String> {
    serde_json::to_value(value)
        .map_err(|_| invalid("invalid enum"))?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("invalid enum"))
}
fn parse_enum<T: serde::de::DeserializeOwned>(value: &str) -> KernelResult<T> {
    decode(&json(&value)?)
}

/// A secret is held only as a SHA-256 digest after parsing. Neither this
/// type nor a session implements Debug or Serialize.
#[derive(Clone)]
pub struct Credential(String);
impl Credential {
    pub fn parse(token: &str) -> KernelResult<Self> {
        if token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(denied());
        }
        Ok(Self(digest(token.as_bytes())))
    }
    pub fn from_environment() -> KernelResult<Self> {
        let token = std::env::var("CAMEL_MEMORY_TOKEN").map_err(|_| denied())?;
        Self::parse(&token)
    }
}
#[derive(Serialize)]
pub struct GrantIssue {
    pub id: GrantId,
    pub scope_id: ScopeId,
    pub agent_id: Option<AgentId>,
    /// Returned once; callers must keep this out of logs and repositories.
    pub token: String,
}
#[derive(Clone)]
struct Grant {
    id: GrantId,
    scope: ScopeId,
    agent: Option<AgentId>,
}
impl Grant {
    fn owner(&self) -> KernelResult<()> {
        if self.agent.is_some() {
            Err(denied())
        } else {
            Ok(())
        }
    }
    fn permits(&self, agent: &AgentId) -> KernelResult<()> {
        if self.agent.as_ref().is_some_and(|bound| bound != agent) {
            Err(denied())
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    pub declaration: String,
    pub model: Option<String>,
    pub context_items: u32,
    pub context_bytes: u32,
}
impl AgentConfig {
    pub fn new(declaration: impl Into<String>, model: Option<String>) -> Self {
        Self {
            declaration: declaration.into(),
            model,
            context_items: 8,
            context_bytes: 4096,
        }
    }
    fn validate(&self) -> KernelResult<()> {
        let name = &self.declaration;
        if !bounded(name, 128)
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || name.as_bytes()[0].is_ascii_digit()
            || self.model.as_ref().is_some_and(|m| !bounded(m, 256))
            || !(1..=32).contains(&self.context_items)
            || !(256..=MAX_CONTEXT).contains(&self.context_bytes)
        {
            return Err(invalid(
                "invalid agent declaration, model or context limits",
            ));
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Active,
    Paused,
    Retired,
}
impl FromStr for Lifecycle {
    type Err = KernelError;
    fn from_str(value: &str) -> KernelResult<Self> {
        parse_enum(value)
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: AgentId,
    pub scope_id: ScopeId,
    pub config: AgentConfig,
    pub config_revision: u64,
    pub lifecycle: Lifecycle,
    pub state_revision: u64,
    pub state: Json,
    pub created_ms: u64,
    pub updated_ms: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub revision: u64,
    pub value: Json,
    pub created_ms: u64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub revision: u64,
    pub config: AgentConfig,
    pub created_ms: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKind {
    Conversation,
    Run,
    Job,
    Artifact,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRef {
    pub kind: HistoryKind,
    pub reference: String,
    pub sha256: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub sequence: u64,
    pub reference: HistoryRef,
    pub created_ms: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Working,
    Episodic,
    Semantic,
    Procedural,
}
impl FromStr for MemoryKind {
    type Err = KernelError;
    fn from_str(value: &str) -> KernelResult<Self> {
        parse_enum(value)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    Proposed,
    Recorded,
    Verified,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum Provenance {
    AgentProposal {
        agent_id: AgentId,
        grant_id: GrantId,
        links: Vec<MemoryId>,
    },
    OwnerRecord {
        grant_id: GrantId,
        links: Vec<MemoryId>,
    },
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRef {
    pub source: String,
    pub locator: String,
    pub sha256: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attestation {
    pub verifier: GrantId,
    pub at_ms: u64,
    pub evidence: Vec<EvidenceRef>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryDraft {
    pub kind: MemoryKind,
    pub text: String,
    pub ttl_ms: Option<u64>,
    #[serde(default)]
    pub links: Vec<MemoryId>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: MemoryId,
    pub scope_id: ScopeId,
    pub agent_id: AgentId,
    pub kind: MemoryKind,
    pub text: String,
    pub provenance: Provenance,
    pub verification: Verification,
    pub attestation: Option<Attestation>,
    pub created_ms: u64,
    pub expires_ms: Option<u64>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecallQuery {
    pub query: String,
    #[serde(default)]
    pub kinds: Vec<MemoryKind>,
    pub verified_only: bool,
    pub limit: u32,
    /// Conservative UTF-8 serialized byte allowance, not provider token counts.
    pub context_budget: u32,
}
impl RecallQuery {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            kinds: vec![],
            verified_only: false,
            limit: 8,
            context_budget: 4096,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MemoryHit {
    #[serde(rename = "memory")]
    pub record: MemoryRecord,
    pub matched_terms: u32,
}
/// All provenance and evidence travels with the result. No authority is
/// conferred by a model returning this structure.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MemoryCitation {
    pub memory_id: MemoryId,
    pub agent_id: AgentId,
    pub scope_id: ScopeId,
    pub verification: Verification,
    pub provenance: Provenance,
    pub attestation: Option<Attestation>,
}
impl From<&MemoryRecord> for MemoryCitation {
    fn from(r: &MemoryRecord) -> Self {
        Self {
            memory_id: r.id.clone(),
            agent_id: r.agent_id.clone(),
            scope_id: r.scope_id.clone(),
            verification: r.verification,
            provenance: r.provenance.clone(),
            attestation: r.attestation.clone(),
        }
    }
}
/// Identity (not credential) participates in durable invocation fingerprints.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BindingIdentity {
    pub scope_id: ScopeId,
    pub agent_id: AgentId,
    pub grant_id: GrantId,
    pub config_revision: u64,
    pub privacy_epoch: u64,
}
#[derive(Clone)]
pub struct MemoryStore {
    store: Store,
}
impl MemoryStore {
    pub fn open(path: impl AsRef<Path>) -> KernelResult<Self> {
        Ok(Self {
            store: Store::open(path)?,
        })
    }
    pub fn from_store(store: Store) -> Self {
        Self { store }
    }
    /// Scope provisioning is a trusted local OS-account operation. There is
    /// no global API allowing a credential to enumerate other scopes.
    pub fn create_scope(&self, owner: &str, project: &str) -> KernelResult<GrantIssue> {
        if !bounded(owner, 128) || !bounded(project, 128) {
            return Err(invalid("invalid scope labels"));
        }
        self.store.write(|tx|{
            enabled(tx)?;
            let count:u64=tx.query_row("SELECT count(*) FROM memory_scopes",[],|r|r.get(0)).map_err(db)?;
            if count>=128 {return Err(err(ErrorClass::Budget,"scope quota exceeded"));}
            let scope=ScopeId::from_hex(&random_hex(tx)?)?;
            tx.execute("INSERT INTO memory_scopes(id,owner_label,project_label,created_ms) VALUES(?1,?2,?3,?4)",params![scope.as_str(),owner,project,now_ms()]).map_err(db)?;
            issue(tx,&scope,None)
        })
    }
    fn access<T>(
        &self,
        credential: &Credential,
        op: impl FnOnce(&Transaction<'_>, &Grant) -> KernelResult<T>,
    ) -> KernelResult<T> {
        // Commit authorized retention cleanup before evaluating the operation;
        // a stale binding must not roll back deletion of expired records.
        self.store.write(|tx| {
            let grant = authorize(tx, credential)?;
            sweep(tx, &grant.scope)?;
            Ok(())
        })?;
        self.store.write(|tx| {
            let grant = authorize(tx, credential)?;
            op(tx, &grant)
        })
    }
    pub fn create_agent(
        &self,
        credential: &Credential,
        config: &AgentConfig,
    ) -> KernelResult<AgentRecord> {
        config.validate()?;
        self.access(credential,|tx,g|{
            g.owner()?;
            let count:u64=tx.query_row("SELECT count(*) FROM memory_agents WHERE scope_id=?1",[g.scope.as_str()],|r|r.get(0)).map_err(db)?;
            if count>=MAX_AGENTS{return Err(err(ErrorClass::Budget,"agent quota exceeded"));}
            let id=AgentId::from_hex(&random_hex(tx)?)?;
            let now=now_ms();let config_json=json(config)?;
            tx.execute("INSERT INTO memory_agents(id,scope_id,config_json,config_revision,lifecycle,created_ms,updated_ms) VALUES(?1,?2,?3,1,'active',?4,?4)",params![id.as_str(),g.scope.as_str(),config_json,now]).map_err(db)?;
            tx.execute("INSERT INTO memory_configs VALUES(?1,?2,1,?3,?4)",params![g.scope.as_str(),id.as_str(),config_json,now]).map_err(db)?;
            read_agent(tx,g,&id)
        })
    }
    pub fn agent(&self, c: &Credential, id: &AgentId) -> KernelResult<AgentRecord> {
        self.access(c, |tx, g| read_agent(tx, g, id))
    }
    pub fn agents(&self, c: &Credential) -> KernelResult<Vec<AgentRecord>> {
        self.access(c, |tx, g| {
            if let Some(agent) = &g.agent {
                return Ok(vec![read_agent(tx, g, agent)?]);
            }
            let mut query = tx
                .prepare("SELECT id FROM memory_agents WHERE scope_id=?1 ORDER BY created_ms,id")
                .map_err(db)?;
            let ids = query
                .query_map([g.scope.as_str()], |r| r.get::<_, String>(0))
                .map_err(db)?;
            ids.map(|row| read_agent(tx, g, &row.map_err(db)?.parse()?))
                .collect()
        })
    }
    pub fn configure(
        &self,
        c: &Credential,
        id: &AgentId,
        expected: u64,
        config: &AgentConfig,
    ) -> KernelResult<AgentRecord> {
        config.validate()?;
        self.access(c,|tx,g|{
            g.owner()?;
            let current=read_agent(tx,g,id)?;
            if current.lifecycle==Lifecycle::Retired||current.config_revision!=expected{return Err(err(ErrorClass::Conflict,"stale or retired agent configuration"));}
            let revision=expected+1;let now=now_ms();let config_json=json(config)?;
            tx.execute("UPDATE memory_agents SET config_json=?3,config_revision=?4,updated_ms=?5 WHERE scope_id=?1 AND id=?2",params![g.scope.as_str(),id.as_str(),config_json,revision,now]).map_err(db)?;
            tx.execute("INSERT INTO memory_configs VALUES(?1,?2,?3,?4,?5)",params![g.scope.as_str(),id.as_str(),revision,config_json,now]).map_err(db)?;
            tx.execute("DELETE FROM memory_configs WHERE scope_id=?1 AND agent_id=?2 AND revision<=?3",params![g.scope.as_str(),id.as_str(),revision.saturating_sub(16)]).map_err(db)?;
            bump(tx,&g.scope)?;
            read_agent(tx,g,id)
        })
    }
    pub fn set_lifecycle(
        &self,
        c: &Credential,
        id: &AgentId,
        next: Lifecycle,
    ) -> KernelResult<AgentRecord> {
        self.access(c,|tx,g|{
            g.owner()?;
            let current=read_agent(tx,g,id)?;
            if current.lifecycle==Lifecycle::Retired&&next!=Lifecycle::Retired {return Err(err(ErrorClass::InvalidTransition,"retired agents cannot restart"));}
            if current.lifecycle!=next{
                tx.execute("UPDATE memory_agents SET lifecycle=?3,updated_ms=?4 WHERE scope_id=?1 AND id=?2",params![g.scope.as_str(),id.as_str(),enum_text(&next)?,now_ms()]).map_err(db)?;
                bump(tx,&g.scope)?;
            }
            read_agent(tx,g,id)
        })
    }
    pub fn issue_agent(&self, c: &Credential, id: &AgentId) -> KernelResult<GrantIssue> {
        self.access(c, |tx, g| {
            g.owner()?;
            active(&read_agent(tx, g, id)?)?;
            issue(tx, &g.scope, Some(id))
        })
    }
    pub fn revoke(&self, c: &Credential, id: &GrantId) -> KernelResult<()> {
        self.access(c,|tx,g|{
            g.owner()?;
            let changed=tx.execute("UPDATE memory_grants SET revoked=1 WHERE scope_id=?1 AND id=?2 AND role='agent' AND revoked=0",params![g.scope.as_str(),id.as_str()]).map_err(db)?;
            if changed!=1{return Err(denied());}
            Ok(())
        })
    }
    pub fn state(&self, c: &Credential, id: &AgentId) -> KernelResult<Vec<StateSnapshot>> {
        self.access(c, |tx, g| {
            read_agent(tx, g, id)?;
            state_history(tx, g, id)
        })
    }
    pub fn configs(&self, c: &Credential, id: &AgentId) -> KernelResult<Vec<ConfigSnapshot>> {
        self.access(c,|tx,g|{
            read_agent(tx,g,id)?;
            let mut q=tx.prepare("SELECT revision,config_json,created_ms FROM memory_configs WHERE scope_id=?1 AND agent_id=?2 ORDER BY revision DESC").map_err(db)?;
            let rows=q.query_map(params![g.scope.as_str(),id.as_str()],|r|Ok((r.get(0)?,r.get::<_,String>(1)?,r.get(2)?))).map_err(db)?;
            rows.map(|r|{let (revision,config,created_ms)=r.map_err(db)?;Ok(ConfigSnapshot{revision,config:decode(&config)?,created_ms})}).collect()
        })
    }
    pub fn save_state(
        &self,
        c: &Credential,
        id: &AgentId,
        expected: u64,
        state: &Json,
    ) -> KernelResult<AgentRecord> {
        self.access(c, |tx, g| save_state(tx, g, id, expected, state))
    }
    pub fn history(&self, c: &Credential, id: &AgentId) -> KernelResult<Vec<HistoryRecord>> {
        self.access(c,|tx,g|{
            read_agent(tx,g,id)?;
            let mut q=tx.prepare("SELECT sequence,reference_json,created_ms FROM memory_history WHERE scope_id=?1 AND agent_id=?2 ORDER BY sequence DESC").map_err(db)?;
            let rows=q.query_map(params![g.scope.as_str(),id.as_str()],|r|Ok((r.get(0)?,r.get::<_,String>(1)?,r.get(2)?))).map_err(db)?;
            rows.map(|r|{let (sequence,reference,created_ms)=r.map_err(db)?;Ok(HistoryRecord{sequence,reference:decode(&reference)?,created_ms})}).collect()
        })
    }
    pub fn append_history(
        &self,
        c: &Credential,
        id: &AgentId,
        reference: &HistoryRef,
    ) -> KernelResult<HistoryRecord> {
        self.access(c, |tx, g| append_history(tx, g, id, reference))
    }
    pub fn propose(
        &self,
        c: &Credential,
        id: &AgentId,
        draft: &MemoryDraft,
    ) -> KernelResult<MemoryRecord> {
        self.access(c, |tx, g| {
            if g.agent.is_none() {
                return Err(denied());
            }
            insert(tx, g, id, draft, false)
        })
    }
    pub fn remember(
        &self,
        c: &Credential,
        id: &AgentId,
        draft: &MemoryDraft,
    ) -> KernelResult<MemoryRecord> {
        self.access(c, |tx, g| {
            g.owner()?;
            insert(tx, g, id, draft, true)
        })
    }
    pub fn get(
        &self,
        c: &Credential,
        id: &AgentId,
        memory: &MemoryId,
    ) -> KernelResult<MemoryRecord> {
        self.access(c, |tx, g| read_memory(tx, g, id, memory))
    }
    pub fn verify(
        &self,
        c: &Credential,
        id: &AgentId,
        memory: &MemoryId,
        evidence: &[EvidenceRef],
    ) -> KernelResult<MemoryRecord> {
        validate_evidence(evidence)?;
        self.access(c,|tx,g|{
            g.owner()?;
            let record=read_memory(tx,g,id,memory)?;
            if record.verification==Verification::Verified{return Err(err(ErrorClass::Conflict,"memory is already verified"));}
            let attestation=Attestation{verifier:g.id.clone(),at_ms:now_ms(),evidence:evidence.to_vec()};
            let encoded=json(&attestation)?;
            quota(tx,&g.scope,0,encoded.len() as u64)?;
            tx.execute("UPDATE memory_records SET verification='verified',verification_json=?4,byte_count=byte_count+?5 WHERE scope_id=?1 AND agent_id=?2 AND id=?3",params![g.scope.as_str(),id.as_str(),memory.as_str(),encoded,encoded.len()]).map_err(db)?;
            read_memory(tx,g,id,memory)
        })
    }
    pub fn forget(&self, c: &Credential, id: &AgentId, memory: &MemoryId) -> KernelResult<()> {
        self.access(c, |tx, g| {
            g.owner()?;
            read_memory(tx, g, id, memory)?;
            tx.execute(
                "DELETE FROM memory_records WHERE scope_id=?1 AND agent_id=?2 AND id=?3",
                params![g.scope.as_str(), id.as_str(), memory.as_str()],
            )
            .map_err(db)?;
            bump(tx, &g.scope)
        })
    }
    /// Clearing state/history invalidates older bound sessions, but cannot
    /// retract material that has already been exported or sent to providers.
    pub fn clear_state(&self, c: &Credential, id: &AgentId) -> KernelResult<()> {
        self.access(c,|tx,g|{
            g.owner()?;read_agent(tx,g,id)?;
            tx.execute("DELETE FROM memory_states WHERE scope_id=?1 AND agent_id=?2",params![g.scope.as_str(),id.as_str()]).map_err(db)?;
            tx.execute("DELETE FROM memory_history WHERE scope_id=?1 AND agent_id=?2",params![g.scope.as_str(),id.as_str()]).map_err(db)?;
            tx.execute("UPDATE memory_agents SET state_json='null',state_revision=state_revision+1,updated_ms=?3 WHERE scope_id=?1 AND id=?2",params![g.scope.as_str(),id.as_str(),now_ms()]).map_err(db)?;
            bump(tx,&g.scope)
        })
    }
    pub fn recall(
        &self,
        c: &Credential,
        id: &AgentId,
        query: &RecallQuery,
    ) -> KernelResult<Vec<MemoryHit>> {
        self.access(c, |tx, g| recall(tx, g, id, query))
    }
    pub fn records(
        &self,
        c: &Credential,
        id: &AgentId,
        limit: u32,
    ) -> KernelResult<Vec<MemoryRecord>> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("record limit must be 1..1000"));
        }
        self.access(c,|tx,g|{
            read_agent(tx,g,id)?;
            let mut q=tx.prepare("SELECT id FROM memory_records WHERE scope_id=?1 AND agent_id=?2 AND (expires_ms IS NULL OR expires_ms>?3) ORDER BY created_ms DESC,id DESC LIMIT ?4").map_err(db)?;
            let ids=q.query_map(params![g.scope.as_str(),id.as_str(),now_ms(),limit],|r|r.get::<_,String>(0)).map_err(db)?;
            ids.map(|row|read_memory(tx,g,id,&row.map_err(db)?.parse()?)).collect()
        })
    }
    /// Bind runtime access to an agent-only grant; an owner credential is
    /// intentionally rejected so models cannot inherit verification rights.
    pub fn bind(&self, c: Credential) -> KernelResult<MemorySession> {
        let identity = self.access(&c, |tx, g| identity(tx, g))?;
        Ok(MemorySession {
            store: self.clone(),
            credential: c,
            identity,
        })
    }
}

fn enabled(conn: &Connection) -> KernelResult<()> {
    let on: bool = conn
        .query_row(
            "SELECT access_enabled FROM memory_meta WHERE id=1",
            [],
            |r| r.get(0),
        )
        .map_err(db)?;
    if on {
        Ok(())
    } else {
        Err(err(
            ErrorClass::Approval,
            "memory access disabled in database snapshot",
        ))
    }
}
fn authorize(conn: &Connection, c: &Credential) -> KernelResult<Grant> {
    enabled(conn)?;
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT id,scope_id,agent_id FROM memory_grants WHERE token_hash=?1 AND revoked=0",
            [&c.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(db)?;
    let (id, scope, agent) = row.ok_or_else(denied)?;
    Ok(Grant {
        id: id.parse()?,
        scope: scope.parse()?,
        agent: agent.as_deref().map(str::parse).transpose()?,
    })
}
fn issue(
    tx: &Transaction<'_>,
    scope: &ScopeId,
    agent: Option<&AgentId>,
) -> KernelResult<GrantIssue> {
    let count: u64 = tx
        .query_row(
            "SELECT count(*) FROM memory_grants WHERE scope_id=?1",
            [scope.as_str()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if count >= 256 {
        return Err(err(ErrorClass::Budget, "grant quota exceeded"));
    }
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| err(ErrorClass::Persistence, "credential entropy unavailable"))?;
    let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let id = GrantId::from_hex(&random_hex(tx)?)?;
    tx.execute("INSERT INTO memory_grants(id,token_hash,scope_id,agent_id,role,created_ms) VALUES(?1,?2,?3,?4,?5,?6)",params![id.as_str(),digest(token.as_bytes()),scope.as_str(),agent.map(AgentId::as_str),if agent.is_some(){"agent"}else{"owner"},now_ms()]).map_err(db)?;
    Ok(GrantIssue {
        id,
        scope_id: scope.clone(),
        agent_id: agent.cloned(),
        token,
    })
}
fn bump(tx: &Transaction<'_>, scope: &ScopeId) -> KernelResult<()> {
    tx.execute(
        "UPDATE memory_scopes SET privacy_epoch=privacy_epoch+1 WHERE id=?1",
        [scope.as_str()],
    )
    .map_err(db)?;
    Ok(())
}
fn sweep(tx: &Transaction<'_>, scope: &ScopeId) -> KernelResult<()> {
    let removed = tx
        .execute(
            "DELETE FROM memory_records WHERE scope_id=?1 AND expires_ms<=?2",
            params![scope.as_str(), now_ms()],
        )
        .map_err(db)?;
    if removed > 0 {
        bump(tx, scope)?;
    }
    Ok(())
}
fn active(agent: &AgentRecord) -> KernelResult<()> {
    if agent.lifecycle != Lifecycle::Active {
        Err(err(ErrorClass::InvalidTransition, "agent is not active"))
    } else {
        Ok(())
    }
}
type AgentRow = (String, u64, String, u64, String, u64, u64);
fn read_agent(conn: &Connection, g: &Grant, id: &AgentId) -> KernelResult<AgentRecord> {
    g.permits(id)?;
    let row:AgentRow=conn.query_row("SELECT config_json,config_revision,lifecycle,state_revision,state_json,created_ms,updated_ms FROM memory_agents WHERE scope_id=?1 AND id=?2",params![g.scope.as_str(),id.as_str()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional().map_err(db)?.ok_or_else(denied)?;
    let agent = AgentRecord {
        id: id.clone(),
        scope_id: g.scope.clone(),
        config: decode(&row.0)?,
        config_revision: row.1,
        lifecycle: parse_enum(&row.2)?,
        state_revision: row.3,
        state: decode(&row.4)?,
        created_ms: row.5,
        updated_ms: row.6,
    };
    if g.agent.is_some() {
        active(&agent)?;
    }
    Ok(agent)
}
fn identity(conn: &Connection, g: &Grant) -> KernelResult<BindingIdentity> {
    let id = g.agent.as_ref().ok_or_else(denied)?;
    let agent = read_agent(conn, g, id)?;
    let epoch = conn
        .query_row(
            "SELECT privacy_epoch FROM memory_scopes WHERE id=?1",
            [g.scope.as_str()],
            |r| r.get(0),
        )
        .map_err(db)?;
    Ok(BindingIdentity {
        scope_id: g.scope.clone(),
        agent_id: id.clone(),
        grant_id: g.id.clone(),
        config_revision: agent.config_revision,
        privacy_epoch: epoch,
    })
}
fn save_state(
    tx: &Transaction<'_>,
    g: &Grant,
    id: &AgentId,
    expected: u64,
    value: &Json,
) -> KernelResult<AgentRecord> {
    let agent = read_agent(tx, g, id)?;
    active(&agent)?;
    if agent.state_revision != expected {
        return Err(err(ErrorClass::Conflict, "stale agent state revision"));
    }
    let data = json(value)?;
    if data.len() > MAX_STATE {
        return Err(err(ErrorClass::Budget, "agent state exceeds 8192 bytes"));
    }
    let revision = expected + 1;
    let now = now_ms();
    tx.execute("UPDATE memory_agents SET state_revision=?3,state_json=?4,updated_ms=?5 WHERE scope_id=?1 AND id=?2",params![g.scope.as_str(),id.as_str(),revision,data,now]).map_err(db)?;
    tx.execute(
        "INSERT INTO memory_states VALUES(?1,?2,?3,?4,?5)",
        params![g.scope.as_str(), id.as_str(), revision, data, now],
    )
    .map_err(db)?;
    tx.execute(
        "DELETE FROM memory_states WHERE scope_id=?1 AND agent_id=?2 AND revision<=?3",
        params![g.scope.as_str(), id.as_str(), revision.saturating_sub(16)],
    )
    .map_err(db)?;
    read_agent(tx, g, id)
}
fn state_history(conn: &Connection, g: &Grant, id: &AgentId) -> KernelResult<Vec<StateSnapshot>> {
    let mut q=conn.prepare("SELECT revision,state_json,created_ms FROM memory_states WHERE scope_id=?1 AND agent_id=?2 ORDER BY revision DESC").map_err(db)?;
    let rows = q
        .query_map(params![g.scope.as_str(), id.as_str()], |r| {
            Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?))
        })
        .map_err(db)?;
    rows.map(|r| {
        let (revision, state, created_ms) = r.map_err(db)?;
        Ok(StateSnapshot {
            revision,
            value: decode(&state)?,
            created_ms,
        })
    })
    .collect()
}
fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn append_history(
    tx: &Transaction<'_>,
    g: &Grant,
    id: &AgentId,
    reference: &HistoryRef,
) -> KernelResult<HistoryRecord> {
    active(&read_agent(tx, g, id)?)?;
    if !bounded(&reference.reference, 256)
        || reference
            .sha256
            .as_ref()
            .is_some_and(|hash| !valid_hash(hash))
    {
        return Err(invalid("invalid history reference"));
    }
    // References are opaque pointers, not permissions to dereference runs or jobs.
    let sequence:u64=tx.query_row("SELECT coalesce(max(sequence),0)+1 FROM memory_history WHERE scope_id=?1 AND agent_id=?2",params![g.scope.as_str(),id.as_str()],|r|r.get(0)).map_err(db)?;
    let created_ms = now_ms();
    tx.execute(
        "INSERT INTO memory_history VALUES(?1,?2,?3,?4,?5)",
        params![
            g.scope.as_str(),
            id.as_str(),
            sequence,
            json(reference)?,
            created_ms
        ],
    )
    .map_err(db)?;
    tx.execute(
        "DELETE FROM memory_history WHERE scope_id=?1 AND agent_id=?2 AND sequence<=?3",
        params![g.scope.as_str(), id.as_str(), sequence.saturating_sub(128)],
    )
    .map_err(db)?;
    Ok(HistoryRecord {
        sequence,
        reference: reference.clone(),
        created_ms,
    })
}
fn validate_evidence(evidence: &[EvidenceRef]) -> KernelResult<()> {
    if evidence.is_empty()
        || evidence.len() > 4
        || evidence.iter().any(|e| {
            !bounded(&e.source, 512)
                || !bounded(&e.locator, 256)
                || e.sha256.as_ref().is_some_and(|hash| !valid_hash(hash))
        })
    {
        return Err(invalid(
            "verification requires 1..4 bounded evidence references",
        ));
    }
    Ok(())
}
fn terms(text: &str, limit: usize) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && word.len() <= 64)
        .map(str::to_lowercase)
        .take(limit)
        .collect()
}
fn quota(conn: &Connection, scope: &ScopeId, count: u64, bytes: u64) -> KernelResult<()> {
    let (current, size): (u64, u64) = conn
        .query_row(
            "SELECT count(*),coalesce(sum(byte_count),0) FROM memory_records WHERE scope_id=?1",
            [scope.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db)?;
    if current.saturating_add(count) > MAX_SCOPE_RECORDS
        || size.saturating_add(bytes) > MAX_SCOPE_BYTES
    {
        return Err(err(ErrorClass::Budget, "scope memory quota exceeded"));
    }
    Ok(())
}
fn insert(
    tx: &Transaction<'_>,
    g: &Grant,
    id: &AgentId,
    draft: &MemoryDraft,
    owner: bool,
) -> KernelResult<MemoryRecord> {
    active(&read_agent(tx, g, id)?)?;
    if !bounded(&draft.text, MAX_BODY)
        || draft
            .ttl_ms
            .is_some_and(|ttl| !(1..=MAX_TTL).contains(&ttl))
        || draft.links.len() > 8
    {
        return Err(invalid("invalid memory body, TTL or provenance links"));
    }
    for link in &draft.links {
        read_memory(tx, g, id, link)?;
    }
    let provenance = if owner {
        Provenance::OwnerRecord {
            grant_id: g.id.clone(),
            links: draft.links.clone(),
        }
    } else {
        Provenance::AgentProposal {
            agent_id: id.clone(),
            grant_id: g.id.clone(),
            links: draft.links.clone(),
        }
    };
    let encoded = json(&provenance)?;
    let size = draft.text.len() + encoded.len();
    quota(tx, &g.scope, 1, size as u64)?;
    let memory = MemoryId::from_hex(&random_hex(tx)?)?;
    let now = now_ms();
    tx.execute("INSERT INTO memory_records(id,scope_id,agent_id,kind,body,provenance_json,verification,created_ms,expires_ms,byte_count) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![memory.as_str(),g.scope.as_str(),id.as_str(),enum_text(&draft.kind)?,draft.text,encoded,if owner{"recorded"}else{"proposed"},now,draft.ttl_ms.map(|ttl|now+ttl),size]).map_err(db)?;
    for term in terms(&draft.text, 256) {
        tx.execute(
            "INSERT INTO memory_terms VALUES(?1,?2,?3,?4)",
            params![g.scope.as_str(), id.as_str(), term, memory.as_str()],
        )
        .map_err(db)?;
    }
    read_memory(tx, g, id, &memory)
}
type MemoryRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    u64,
    Option<u64>,
);
fn read_memory(
    conn: &Connection,
    g: &Grant,
    id: &AgentId,
    memory: &MemoryId,
) -> KernelResult<MemoryRecord> {
    read_agent(conn, g, id)?;
    let row:MemoryRow=conn.query_row("SELECT kind,body,provenance_json,verification,verification_json,created_ms,expires_ms FROM memory_records WHERE scope_id=?1 AND agent_id=?2 AND id=?3 AND (expires_ms IS NULL OR expires_ms>?4)",params![g.scope.as_str(),id.as_str(),memory.as_str(),now_ms()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional().map_err(db)?.ok_or_else(||err(ErrorClass::NotFound,"memory not found in authorized agent scope"))?;
    Ok(MemoryRecord {
        id: memory.clone(),
        scope_id: g.scope.clone(),
        agent_id: id.clone(),
        kind: parse_enum(&row.0)?,
        text: row.1,
        provenance: decode(&row.2)?,
        verification: parse_enum(&row.3)?,
        attestation: row.4.as_deref().map(decode).transpose()?,
        created_ms: row.5,
        expires_ms: row.6,
    })
}
fn recall(
    conn: &Connection,
    g: &Grant,
    id: &AgentId,
    query: &RecallQuery,
) -> KernelResult<Vec<MemoryHit>> {
    let agent = read_agent(conn, g, id)?;
    if query.query.len() > 2048
        || query.kinds.len() > 4
        || !(1..=32).contains(&query.limit)
        || !(128..=MAX_CONTEXT).contains(&query.context_budget)
    {
        return Err(invalid("invalid recall query or limits"));
    }
    let mut scores: BTreeMap<String, u32> = BTreeMap::new();
    for term in terms(&query.query, 32) {
        let mut stmt=conn.prepare("SELECT t.record_id FROM memory_terms t JOIN memory_records m ON m.id=t.record_id AND m.scope_id=t.scope_id AND m.agent_id=t.agent_id WHERE t.scope_id=?1 AND t.agent_id=?2 AND t.term=?3 AND (m.expires_ms IS NULL OR m.expires_ms>?4)").map_err(db)?;
        let rows = stmt
            .query_map(
                params![g.scope.as_str(), id.as_str(), term, now_ms()],
                |r| r.get::<_, String>(0),
            )
            .map_err(db)?;
        for row in rows {
            *scores.entry(row.map_err(db)?).or_default() += 1;
        }
    }
    let mut candidates = Vec::new();
    for (id_str, matched_terms) in scores {
        let record = match read_memory(conn, g, id, &id_str.parse()?) {
            Ok(record) => record,
            Err(error) if error.class == ErrorClass::NotFound => continue,
            Err(error) => return Err(error),
        };
        if (query.verified_only && record.verification != Verification::Verified)
            || (!query.kinds.is_empty() && !query.kinds.contains(&record.kind))
        {
            continue;
        }
        candidates.push(MemoryHit {
            record,
            matched_terms,
        });
    }
    candidates.sort_by(|a, b| {
        b.matched_terms
            .cmp(&a.matched_terms)
            .then_with(|| {
                (b.record.verification == Verification::Verified)
                    .cmp(&(a.record.verification == Verification::Verified))
            })
            .then_with(|| a.record.id.cmp(&b.record.id))
    });
    fit(
        candidates,
        query.limit.min(agent.config.context_items),
        query.context_budget.min(agent.config.context_bytes),
    )
}
fn fit(candidates: Vec<MemoryHit>, limit: u32, budget: u32) -> KernelResult<Vec<MemoryHit>> {
    let mut hits = Vec::new();
    let mut bytes = 2usize;
    for hit in candidates {
        if hits.len() >= limit as usize {
            break;
        }
        let added = json(&hit)?.len() + usize::from(!hits.is_empty());
        if bytes + added <= budget as usize {
            bytes += added;
            hits.push(hit);
        }
    }
    Ok(hits)
}

/// Optional explicitly supplied local vector adapter. The engine never sends
/// memory to a remote embedding service automatically. Only already scoped,
/// bounded lexical candidates are exposed to this trusted host extension.
pub trait EmbeddingAdapter {
    fn embed(&self, text: &str) -> KernelResult<Vec<f32>>;
}
/// The exact scope/configuration and retrieved citations accompanying an
/// agent response. These are retrieval evidence, not proof of model claims.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentMemoryEvidence {
    pub agent_id: AgentId,
    pub scope_id: ScopeId,
    pub config_revision: u64,
    pub state_revision: u64,
    pub citations: Vec<MemoryCitation>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentContext {
    pub agent_id: AgentId,
    pub scope_id: ScopeId,
    pub config_revision: u64,
    pub state_revision: u64,
    pub state: Option<Json>,
    pub memories: Vec<MemoryHit>,
}
impl AgentContext {
    pub fn evidence(&self) -> AgentMemoryEvidence {
        AgentMemoryEvidence {
            agent_id: self.agent_id.clone(),
            scope_id: self.scope_id.clone(),
            config_revision: self.config_revision,
            state_revision: self.state_revision,
            citations: self
                .memories
                .iter()
                .map(|hit| MemoryCitation::from(&hit.record))
                .collect(),
        }
    }
}
#[derive(Clone)]
pub struct MemorySession {
    store: MemoryStore,
    credential: Credential,
    identity: BindingIdentity,
}
impl MemorySession {
    pub fn binding(&self) -> &BindingIdentity {
        &self.identity
    }
    fn access<T>(
        &self,
        op: impl FnOnce(&Transaction<'_>, &Grant, &AgentId) -> KernelResult<T>,
    ) -> KernelResult<T> {
        self.store.access(&self.credential, |tx, g| {
            if identity(tx, g)? != self.identity {
                return Err(err(
                    ErrorClass::Conflict,
                    "memory binding changed; start a new authorized session",
                ));
            }
            op(tx, g, &self.identity.agent_id)
        })
    }
    pub fn ensure_current(&self) -> KernelResult<()> {
        self.access(|_, _, _| Ok(()))
    }
    pub fn agent(&self) -> KernelResult<AgentRecord> {
        self.access(|tx, g, id| read_agent(tx, g, id))
    }
    pub fn recall(&self, query: &RecallQuery) -> KernelResult<Vec<MemoryHit>> {
        self.access(|tx, g, id| recall(tx, g, id, query))
    }
    pub fn propose(&self, draft: &MemoryDraft) -> KernelResult<MemoryRecord> {
        self.access(|tx, g, id| insert(tx, g, id, draft, false))
    }
    pub fn save_state(&self, expected: u64, value: &Json) -> KernelResult<AgentRecord> {
        self.access(|tx, g, id| save_state(tx, g, id, expected, value))
    }
    pub fn append_history(&self, reference: &HistoryRef) -> KernelResult<HistoryRecord> {
        self.access(|tx, g, id| append_history(tx, g, id, reference))
    }
    pub fn assemble(&self, query: &str) -> KernelResult<AgentContext> {
        self.access(|tx, g, id| {
            let agent = read_agent(tx, g, id)?;
            let mut end = query.len().min(2048);
            while !query.is_char_boundary(end) {
                end -= 1;
            }
            let request = RecallQuery {
                query: query[..end].into(),
                kinds: vec![],
                verified_only: true,
                limit: agent.config.context_items,
                context_budget: agent.config.context_bytes,
            };
            let mut context = AgentContext {
                agent_id: agent.id.clone(),
                scope_id: agent.scope_id.clone(),
                config_revision: agent.config_revision,
                state_revision: agent.state_revision,
                state: None,
                memories: vec![],
            };
            let budget = agent.config.context_bytes as usize;
            if json(&context)?.len() > budget {
                return Err(err(
                    ErrorClass::Budget,
                    "context envelope exceeds configured budget",
                ));
            }
            // Prioritize evidence. Oversized records are skipped, not truncated,
            // because truncation can change their meaning.
            for hit in recall(tx, g, id, &request)? {
                context.memories.push(hit);
                if json(&context)?.len() > budget {
                    context.memories.pop();
                }
            }
            if !agent.state.is_null() {
                context.state = Some(agent.state);
                if json(&context)?.len() > budget {
                    context.state = None;
                }
            }
            Ok(context)
        })
    }
    pub fn recall_ranked(
        &self,
        query: &RecallQuery,
        adapter: &dyn EmbeddingAdapter,
    ) -> KernelResult<Vec<MemoryHit>> {
        let mut candidates = self.recall(query)?;
        let vector = adapter.embed(&query.query)?;
        if vector.is_empty() || vector.len() > 4096 || vector.iter().any(|v| !v.is_finite()) {
            return Err(invalid("invalid embedding"));
        }
        let mut ranked = Vec::new();
        for hit in candidates.drain(..) {
            let other = adapter.embed(&hit.record.text)?;
            if other.len() != vector.len() || other.iter().any(|v| !v.is_finite()) {
                return Err(invalid("invalid embedding dimension or value"));
            }
            let dot = vector
                .iter()
                .zip(&other)
                .map(|(a, b)| f64::from(*a) * f64::from(*b))
                .sum::<f64>();
            let left = vector
                .iter()
                .map(|v| f64::from(*v).powi(2))
                .sum::<f64>()
                .sqrt();
            let right = other
                .iter()
                .map(|v| f64::from(*v).powi(2))
                .sum::<f64>()
                .sqrt();
            let score = if left > 0.0 && right > 0.0 {
                dot / (left * right)
            } else {
                0.0
            };
            ranked.push((score, hit));
        }
        ranked.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.matched_terms.cmp(&a.1.matched_terms))
                .then_with(|| a.1.record.id.cmp(&b.1.record.id))
        });
        self.ensure_current()?;
        Ok(ranked.into_iter().map(|(_, hit)| hit).collect())
    }
}
