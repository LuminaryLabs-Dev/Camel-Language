//! R04: validated local agent societies. Trusted flow definitions determine
//! delegation and publication; neither models nor their output grant authority.
use super::{
    contract::*,
    durable::{digest, DurablePolicy, DurableStore, JobStatus},
    memory::MemorySession,
    store::{db, decode, json, now_ms, random_hex, Store},
};
use crate::language::{
    ensure_type, Capability, CompiledProgram, Engine, Host, Limits, Type, Value,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const VERSION: u32 = 1;
const MAX_FLOW_BYTES: usize = 256 * 1024;
const MAX_VALUE_BYTES: usize = 256 * 1024;

fn error(class: ErrorClass, message: impl Into<String>) -> KernelError {
    KernelError::new(class, message)
}
fn invalid(message: impl Into<String>) -> KernelError {
    error(ErrorClass::InvalidInput, message)
}
fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes()[0].is_ascii_alphabetic()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn checksum(value: &impl Serialize) -> KernelResult<String> {
    Ok(digest(json(value)?.as_bytes()))
}
fn bounded_value(value: &Json) -> KernelResult<()> {
    if json(value)?.len() > MAX_VALUE_BYTES {
        return Err(error(ErrorClass::Budget, "society handoff exceeds 256 KiB"));
    }
    Ok(())
}
fn capabilities(names: &[String]) -> KernelResult<BTreeSet<Capability>> {
    let mut set = BTreeSet::new();
    for name in names {
        let capability =
            Capability::parse(name).ok_or_else(|| invalid("unknown delegate capability"))?;
        if !set.insert(capability) {
            return Err(invalid("duplicate delegate capability"));
        }
    }
    Ok(set)
}

/// Reservations, not estimates of actual use. Every attempt receives a
/// separate hard interpreter/R02 budget; worst-case reservations include repair.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub steps: u32,
    pub tasks: u32,
    pub tool_calls: u32,
    pub tokens: u32,
}
impl Budget {
    fn positive(self) -> bool {
        self.steps > 0 && self.tasks > 0 && self.tool_calls > 0 && self.tokens > 0
    }
    fn fits(self, limit: Self) -> bool {
        self.steps <= limit.steps
            && self.tasks <= limit.tasks
            && self.tool_calls <= limit.tool_calls
            && self.tokens <= limit.tokens
    }
    fn plus(self, other: Self) -> KernelResult<Self> {
        let add = |a: u32, b: u32| {
            a.checked_add(b)
                .ok_or_else(|| invalid("delegate budget overflow"))
        };
        Ok(Self {
            steps: add(self.steps, other.steps)?,
            tasks: add(self.tasks, other.tasks)?,
            tool_calls: add(self.tool_calls, other.tool_calls)?,
            tokens: add(self.tokens, other.tokens)?,
        })
    }
    fn times(self, count: u32) -> KernelResult<Self> {
        let mut total = Self::default();
        for _ in 0..count {
            total = total.plus(self)?;
        }
        Ok(total)
    }
    fn from_limits(limits: &Limits) -> Self {
        let cap = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            steps: cap(limits.steps),
            tasks: cap(limits.tasks),
            tool_calls: cap(limits.tool_calls),
            tokens: cap(limits.tokens),
        }
    }
    fn limits(self, remaining: Duration, call_depth: usize) -> Limits {
        Limits {
            steps: self.steps as usize,
            tasks: self.tasks as usize,
            tool_calls: self.tool_calls as usize,
            tokens: self.tokens as usize,
            deadline: remaining,
            call_depth,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Supervisor,
    Researcher,
    Planner,
    Builder,
    Reviewer,
    Worker,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub id: String,
    pub role: Role,
    pub parent: Option<String>,
    /// None permits ordinary Camel code, but no model-agent calls.
    pub agent: Option<String>,
    pub capabilities: Vec<String>,
    pub budget: Budget,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Literal { value: Json },
    FromTask { task: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Predicate {
    Equals {
        pointer: String,
        expected: Json,
    },
    Contains {
        pointer: String,
        text: String,
    },
    Nonempty {
        pointer: String,
    },
    /// Only a trusted embedding may register an independent verifier.
    External {
        verifier: String,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub id: String,
    pub predicate: Predicate,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub member: String,
    pub entry: String,
    pub depends_on: Vec<String>,
    pub inputs: Vec<Input>,
    pub budget: Budget,
    pub checks: Vec<Check>,
    /// Same input signature plus previous output and string[] failed check IDs.
    pub repair_entry: Option<String>,
    pub max_repairs: u32,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationCheck {
    pub task: String,
    pub check: Check,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub source_task: String,
    pub supervisor_task: String,
    pub evidence_tasks: Vec<String>,
    pub checks: Vec<PublicationCheck>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub version: u32,
    pub name: String,
    pub supervisor: String,
    pub members: Vec<Member>,
    pub tasks: Vec<Task>,
    pub parallelism: u32,
    pub max_fan_out: u32,
    pub max_actions: u32,
    /// Total permitted extra repair attempts. Final rejection always blocks.
    pub max_rejections: u32,
    pub wall_timeout_ms: u64,
    pub publication: Publication,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    pub version: u32,
    pub runtime: String,
    pub source_digest: String,
    pub flow: Flow,
    pub id: String,
}
fn source_digest(program: &CompiledProgram) -> String {
    digest(format!("{:?}", program.program).as_bytes())
}
fn serializable_type(ty: &Type) -> bool {
    match ty {
        Type::Task(_) => false,
        Type::Array(inner) => serializable_type(inner),
        Type::Named(name) => !matches!(
            name.as_str(),
            "Audio" | "Agent" | "Tool" | "Function" | "Task"
        ),
    }
}
fn check_definition(check: &Check) -> KernelResult<()> {
    if !valid_name(&check.id) {
        return Err(invalid("invalid check id"));
    }
    let pointer = match &check.predicate {
        Predicate::Equals { pointer, expected } => {
            bounded_value(expected)?;
            pointer
        }
        Predicate::Contains { pointer, text } => {
            if text.is_empty() || text.len() > 4096 {
                return Err(invalid("invalid verifier text"));
            }
            pointer
        }
        Predicate::Nonempty { pointer } => pointer,
        Predicate::External { verifier } => {
            return if valid_name(verifier) {
                Ok(())
            } else {
                Err(invalid("invalid verifier name"))
            };
        }
    };
    if pointer.len() > 1024 || (!pointer.is_empty() && !pointer.starts_with('/')) {
        return Err(invalid("invalid verifier JSON pointer"));
    }
    let mut chars = pointer.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return Err(invalid("invalid JSON pointer escape"));
        }
    }
    Ok(())
}
impl Registry {
    pub fn compile(program: &CompiledProgram, flow: Flow) -> KernelResult<Self> {
        validate_flow(program, &flow)?;
        let runtime = env!("CARGO_PKG_VERSION").to_string();
        let source_digest = source_digest(program);
        let id = checksum(&(VERSION, &runtime, &source_digest, &flow))?;
        Ok(Self {
            version: VERSION,
            runtime,
            source_digest,
            flow,
            id,
        })
    }
    pub fn assert_current(&self, program: &CompiledProgram) -> KernelResult<()> {
        let expected = Self::compile(program, self.flow.clone())?;
        if self != &expected {
            return Err(error(
                ErrorClass::Conflict,
                "stale or modified society registry",
            ));
        }
        Ok(())
    }
    pub fn read(path: impl AsRef<Path>) -> KernelResult<Self> {
        read_json(path)
    }
    pub fn read_flow(path: impl AsRef<Path>) -> KernelResult<Flow> {
        read_json(path)
    }
}
fn read_json<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> KernelResult<T> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| invalid("cannot open society definition"))?;
    let mut bytes = Vec::new();
    // A sealed registry includes a small envelope in addition to its flow.
    file.take((MAX_FLOW_BYTES + 4096) as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid("cannot read society definition"))?;
    if bytes.len() > MAX_FLOW_BYTES + 4096 {
        return Err(invalid("society definition exceeds bounded registry size"));
    }
    // Windows editors may save UTF-8 with a BOM. Accept only UTF-8 JSON,
    // retaining serde's exact line/column diagnostics for malformed content.
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    serde_json::from_slice(bytes).map_err(|e| {
        invalid(format!(
            "invalid society JSON: {e}. Expected a JSON flow or registry, not Camel source."
        ))
    })
}
fn validate_flow(program: &CompiledProgram, flow: &Flow) -> KernelResult<()> {
    if flow.version != VERSION
        || !valid_name(&flow.name)
        || flow.members.is_empty()
        || flow.members.len() > 32
        || flow.tasks.is_empty()
        || flow.tasks.len() > 32
        || !(1..=8).contains(&flow.parallelism)
        || !(1..=8).contains(&flow.max_fan_out)
        || !(1..=512).contains(&flow.max_actions)
        || flow.max_rejections > 96
        || !(1000..=600_000).contains(&flow.wall_timeout_ms)
        || json(flow)?.len() > MAX_FLOW_BYTES
    {
        return Err(invalid("invalid society version, size or execution limits"));
    }
    let mut members = BTreeMap::new();
    let mut agents = BTreeSet::new();
    for member in &flow.members {
        if !valid_name(&member.id)
            || members.insert(member.id.as_str(), member).is_some()
            || !member.budget.positive()
        {
            return Err(invalid("invalid or duplicate society member"));
        }
        let caps = capabilities(&member.capabilities)?;
        if let Some(agent) = &member.agent {
            if !program.program.agents.contains_key(agent)
                || !agents.insert(agent.as_str())
                || !caps.contains(&Capability::Model)
            {
                return Err(invalid(
                    "invalid, duplicate or unapproved member agent declaration",
                ));
            }
        }
    }
    let root = members
        .get(flow.supervisor.as_str())
        .ok_or_else(|| invalid("missing supervisor"))?;
    if root.role != Role::Supervisor || root.parent.is_some() {
        return Err(invalid("supervisor must be the sole root"));
    }
    let mut delegated: BTreeMap<&str, Budget> = BTreeMap::new();
    let mut fan_out: BTreeMap<&str, u32> = BTreeMap::new();
    for member in &flow.members {
        if member.id == flow.supervisor {
            continue;
        }
        let parent = member
            .parent
            .as_deref()
            .and_then(|id| members.get(id))
            .ok_or_else(|| invalid("member has no valid parent"))?;
        if !capabilities(&member.capabilities)?.is_subset(&capabilities(&parent.capabilities)?) {
            return Err(error(
                ErrorClass::Approval,
                "delegate capability exceeds parent grant",
            ));
        }
        if !member.budget.fits(parent.budget) {
            return Err(error(
                ErrorClass::Budget,
                "delegate budget exceeds parent grant",
            ));
        }
        let reserved = delegated.entry(parent.id.as_str()).or_default();
        *reserved = reserved.plus(member.budget)?;
        let count = fan_out.entry(parent.id.as_str()).or_default();
        *count += 1;
        if *count > flow.max_fan_out {
            return Err(invalid("member fan-out exceeds limit"));
        }
        let mut seen = BTreeSet::new();
        let mut cursor = member;
        while cursor.id != flow.supervisor {
            if !seen.insert(cursor.id.as_str()) {
                return Err(invalid("member delegation cycle"));
            }
            cursor = cursor
                .parent
                .as_deref()
                .and_then(|id| members.get(id).copied())
                .ok_or_else(|| invalid("member not descended from supervisor"))?;
        }
    }
    let mut tasks = BTreeMap::new();
    for task in &flow.tasks {
        if !valid_name(&task.id) || tasks.insert(task.id.as_str(), task).is_some() {
            return Err(invalid("invalid or duplicate task identity"));
        }
    }
    let mut graph_fan_out: BTreeMap<&str, u32> = BTreeMap::new();
    let mut own: BTreeMap<&str, Budget> = BTreeMap::new();
    let mut actions = 2u32; // started and terminal
    let mut repair_allowance = 0u32;
    for task in &flow.tasks {
        if !members.contains_key(task.member.as_str())
            || !task.budget.positive()
            || task.inputs.len() > 32
            || task.depends_on.len() > flow.max_fan_out as usize
            || task.max_repairs > 3
            || task.checks.len() > 16
            || (task.max_repairs > 0) != (task.repair_entry.is_some())
            || (task.max_repairs > 0 && task.checks.is_empty())
        {
            return Err(invalid("invalid task allocation or repair contract"));
        }
        let deps = task
            .depends_on
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if deps.len() != task.depends_on.len()
            || deps.contains(task.id.as_str())
            || deps.iter().any(|d| !tasks.contains_key(d))
        {
            return Err(invalid("unknown, duplicate or self task dependency"));
        }
        for dep in &deps {
            let count = graph_fan_out.entry(dep).or_default();
            *count += 1;
            if *count > flow.max_fan_out {
                return Err(invalid("task fan-out exceeds limit"));
            }
        }
        if task.max_repairs > 0
            && capabilities(&members[task.member.as_str()].capabilities)?
                .iter()
                .any(|cap| {
                    matches!(
                        cap,
                        Capability::FileWrite
                            | Capability::MemoryWrite
                            | Capability::Network
                            | Capability::Shell
                            | Capability::Microphone
                    )
                })
        {
            return Err(error(
                ErrorClass::Approval,
                "repair-enabled members cannot hold mutating external capabilities",
            ));
        }
        let function = program
            .program
            .functions
            .get(&task.entry)
            .filter(|f| f.workflow)
            .ok_or_else(|| invalid("task entry must name a workflow"))?;
        if function.params.len() != task.inputs.len() || !serializable_type(&function.returns) {
            return Err(invalid("task input arity or nonserializable output"));
        }
        for (param, input) in function.params.iter().zip(&task.inputs) {
            if !serializable_type(&param.ty) {
                return Err(invalid("nonserializable handoff parameter"));
            }
            match input {
                Input::Literal { value } => {
                    bounded_value(value)?;
                    ensure_type(
                        &program.program,
                        &param.ty,
                        &Value::from_json(value.clone()),
                        &param.site,
                    )
                    .map_err(|_| invalid("literal handoff type mismatch"))?;
                }
                Input::FromTask { task: source } => {
                    if !deps.contains(source.as_str()) {
                        return Err(invalid("handoff must name an explicit dependency"));
                    }
                    let upstream = program
                        .program
                        .functions
                        .get(&tasks[source.as_str()].entry)
                        .filter(|f| f.workflow)
                        .ok_or_else(|| invalid("handoff source workflow missing"))?;
                    if upstream.returns != param.ty {
                        return Err(invalid("typed handoff contract mismatch"));
                    }
                }
            }
        }
        if let Some(entry) = &task.repair_entry {
            let repair = program
                .program
                .functions
                .get(entry)
                .filter(|f| f.workflow)
                .ok_or_else(|| invalid("repair entry must name a workflow"))?;
            let mut signature = function
                .params
                .iter()
                .map(|p| p.ty.clone())
                .collect::<Vec<_>>();
            signature.push(function.returns.clone());
            signature.push(Type::Array(Box::new(Type::named("string"))));
            if repair.returns != function.returns
                || repair.params.iter().map(|p| &p.ty).ne(signature.iter())
            {
                return Err(invalid("repair workflow signature mismatch"));
            }
        }
        let mut checks = BTreeSet::new();
        for check in &task.checks {
            check_definition(check)?;
            if !checks.insert(check.id.as_str()) {
                return Err(invalid("duplicate task check"));
            }
        }
        let reserved = own.entry(task.member.as_str()).or_default();
        *reserved = reserved.plus(task.budget.times(task.max_repairs + 1)?)?;
        // dispatch + verify, then optional repair before each new attempt
        actions += 2 * (task.max_repairs + 1) + task.max_repairs;
        repair_allowance += task.max_repairs;
    }
    if actions > flow.max_actions || repair_allowance > flow.max_rejections {
        return Err(error(
            ErrorClass::Budget,
            "worst-case action/repair reservations exceed society budget",
        ));
    }
    for member in &flow.members {
        let sum = own
            .get(member.id.as_str())
            .copied()
            .unwrap_or_default()
            .plus(
                delegated
                    .get(member.id.as_str())
                    .copied()
                    .unwrap_or_default(),
            )?;
        if !sum.fits(member.budget) {
            return Err(error(
                ErrorClass::Budget,
                "aggregate child/task reservations exceed member budget",
            ));
        }
    }
    // Deterministic Kahn validation; no worker can run an invalid graph.
    let mut done = BTreeSet::new();
    while done.len() < tasks.len() {
        let ready = tasks
            .iter()
            .filter(|(id, t)| {
                !done.contains(**id) && t.depends_on.iter().all(|d| done.contains(d.as_str()))
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return Err(invalid("task dependency cycle"));
        }
        done.extend(ready);
    }
    let publication = &flow.publication;
    let source = tasks
        .get(publication.source_task.as_str())
        .ok_or_else(|| invalid("unknown publication source"))?;
    let supervisor = tasks
        .get(publication.supervisor_task.as_str())
        .ok_or_else(|| invalid("unknown publication supervisor task"))?;
    if supervisor.member != flow.supervisor
        || source.id == supervisor.id
        || publication.evidence_tasks.is_empty()
        || publication.evidence_tasks.len() > 32
        || publication.checks.is_empty()
        || publication.checks.len() > 16
        || program.program.functions[&source.entry].returns == Type::named("void")
    {
        return Err(invalid("invalid publication contract"));
    }
    let evidence = publication
        .evidence_tasks
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if evidence.len() != publication.evidence_tasks.len()
        || evidence.iter().any(|id| !tasks.contains_key(id))
    {
        return Err(invalid("unknown or duplicate publication evidence task"));
    }
    let mut ancestors = BTreeSet::new();
    let mut pending = supervisor
        .depends_on
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    while let Some(id) = pending.pop() {
        if ancestors.insert(id) {
            pending.extend(tasks[id].depends_on.iter().map(String::as_str));
        }
    }
    if ancestors.len() + 1 != tasks.len() || !ancestors.contains(source.id.as_str()) {
        return Err(invalid("publication supervisor must join every other task"));
    }
    let mut gate_ids = BTreeSet::new();
    for gate in &publication.checks {
        check_definition(&gate.check)?;
        if !tasks.contains_key(gate.task.as_str()) || !gate_ids.insert(gate.check.id.as_str()) {
            return Err(invalid("invalid publication check target or duplicate id"));
        }
    }
    // A model's reviewer opinion alone is not a deterministic artifact test.
    if !publication.checks.iter().any(|gate| gate.task == source.id) {
        return Err(invalid(
            "publication requires an explicit source-artifact verifier",
        ));
    }
    Ok(())
}

/// Trusted, named and independent host verifier; flow/model text cannot
/// register an implementation or alter its acceptance criteria.
pub trait Verifier: Send + Sync {
    fn verify(&self, value: &Json) -> KernelResult<bool>;
}
#[derive(Clone, Default)]
pub struct Verifiers(BTreeMap<String, Arc<dyn Verifier>>);
impl Verifiers {
    pub fn register(&mut self, name: &str, verifier: Arc<dyn Verifier>) -> KernelResult<()> {
        if !valid_name(name) || self.0.contains_key(name) {
            return Err(invalid("invalid or duplicate verifier"));
        }
        self.0.insert(name.into(), verifier);
        Ok(())
    }
    fn validate(&self, check: &Check) -> KernelResult<()> {
        if let Predicate::External { verifier } = &check.predicate {
            if !self.0.contains_key(verifier) {
                return Err(invalid("unregistered trusted verifier"));
            }
        }
        Ok(())
    }
    fn evaluate(&self, check: &Check, value: &Json) -> KernelResult<bool> {
        match &check.predicate {
            Predicate::Equals { pointer, expected } => Ok(value.pointer(pointer) == Some(expected)),
            Predicate::Contains { pointer, text } => Ok(value
                .pointer(pointer)
                .and_then(Json::as_str)
                .is_some_and(|s| s.contains(text))),
            Predicate::Nonempty { pointer } => Ok(match value.pointer(pointer) {
                Some(Json::String(s)) => !s.trim().is_empty(),
                Some(Json::Array(a)) => !a.is_empty(),
                Some(Json::Object(o)) => !o.is_empty(),
                _ => false,
            }),
            Predicate::External { verifier } => self
                .0
                .get(verifier)
                .ok_or_else(|| invalid("unregistered verifier"))?
                .verify(value),
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VerificationReceipt {
    pub id: String,
    pub check: String,
    pub task: String,
    pub job_id: JobId,
    pub value_digest: String,
    pub passed: bool,
    pub verifier: String,
}
fn verify(
    registry: &Registry,
    verifiers: &Verifiers,
    task: &str,
    job: &JobId,
    value: &Json,
    check: &Check,
) -> KernelResult<VerificationReceipt> {
    // An exception from a verifier fails the gate; its arbitrary diagnostics
    // do not become a permission or evidence statement.
    let passed = verifiers.evaluate(check, value).unwrap_or(false);
    let verifier = match &check.predicate {
        Predicate::Equals { .. } => "json_equals".into(),
        Predicate::Contains { .. } => "text_contains".into(),
        Predicate::Nonempty { .. } => "nonempty".into(),
        Predicate::External { verifier } => format!("external:{verifier}"),
    };
    let value_digest = checksum(value)?;
    let id = checksum(&(&registry.id, task, job, &value_digest, check, passed))?;
    Ok(VerificationReceipt {
        id,
        check: check.id.clone(),
        task: task.into(),
        job_id: job.clone(),
        value_digest,
        passed,
        verifier,
    })
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocietyStatus {
    Running,
    Accepted,
    Blocked,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub ordinal: u32,
    pub job_id: JobId,
    pub status: JobStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<ErrorClass>,
    pub value_digest: Option<String>,
    pub verification: Vec<VerificationReceipt>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskReport {
    pub task: String,
    pub member: String,
    pub role: Role,
    pub accepted: bool,
    pub attempts: Vec<Attempt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<ErrorClass>,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EvidenceLink {
    pub task: String,
    pub member: String,
    pub job_id: JobId,
    pub value_digest: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerifiedArtifact {
    pub source: EvidenceLink,
    pub value: Json,
    pub registry_id: String,
    pub source_digest: String,
    pub evidence: Vec<EvidenceLink>,
    pub verification: Vec<VerificationReceipt>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub id: SocietyId,
    pub registry_id: String,
    pub status: SocietyStatus,
    pub reason: Option<String>,
    /// Stable topological waves, lexicographic within each wave. Raw event
    /// timestamps remain actual concurrent execution order.
    pub tasks: Vec<TaskReport>,
    pub publication_checks: Vec<VerificationReceipt>,
    pub artifact: Option<VerifiedArtifact>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Start {
        registry_id: String,
    },
    Dispatch {
        task: String,
        member: String,
        ordinal: u32,
        job_id: JobId,
    },
    Verify {
        task: String,
        ordinal: u32,
        passed: bool,
        receipts: Vec<String>,
    },
    Repair {
        task: String,
        ordinal: u32,
        failed: Vec<String>,
    },
    Finalize {
        value_digest: String,
    },
    Block {
        reason: String,
    },
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub data: Action,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub id: SocietyId,
    pub registry_id: String,
    pub status: SocietyStatus,
    pub created_ms: u64,
    pub completed_ms: Option<u64>,
}
#[derive(Clone)]
pub struct SocietyStore {
    store: Store,
}
impl SocietyStore {
    pub fn open(path: impl AsRef<Path>) -> KernelResult<Self> {
        Ok(Self {
            store: Store::open(path)?,
        })
    }
    pub fn open_inspection(path: impl AsRef<Path>) -> KernelResult<Self> {
        Ok(Self {
            store: Store::open_inspection(path)?,
        })
    }

    pub fn from_store(store: Store) -> Self {
        Self { store }
    }
    fn enabled(conn: &Connection) -> KernelResult<()> {
        let enabled: bool = conn
            .query_row(
                "SELECT dispatch_enabled FROM society_meta WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(db)?;
        if enabled {
            Ok(())
        } else {
            Err(error(
                ErrorClass::Conflict,
                "society snapshot is inspection-only",
            ))
        }
    }
    fn start(&self, registry: &Registry) -> KernelResult<SocietyId> {
        self.store.write(|tx| Self::start_in(tx, registry))
    }
    fn start_in(tx: &Transaction<'_>, registry: &Registry) -> KernelResult<SocietyId> {
        Self::enabled(tx)?;
        let id = SocietyId::from_hex(&random_hex(tx)?)?;
        tx.execute(
            "INSERT INTO society_runs(id,registry_id,registry_json,status,created_ms)
             VALUES(?1,?2,?3,'running',?4)",
            params![id.as_str(), registry.id, json(registry)?, now_ms()],
        )
        .map_err(db)?;
        journal(
            tx,
            &id,
            &Action::Start {
                registry_id: registry.id.clone(),
            },
        )?;
        Ok(id)
    }
    fn dispatch(&self, id: &SocietyId, task: &Task, ordinal: u32, job: &JobId) -> KernelResult<()> {
        self.store.write(|tx| {
            Self::enabled(tx)?;
            super::project_progress::ensure_dispatch(tx, id)?;
            tx.execute(
                "INSERT INTO society_attempts VALUES(?1,?2,?3,?4)",
                params![id.as_str(), task.id, ordinal, job.as_str()],
            )
            .map_err(db)?;
            journal(
                tx,
                id,
                &Action::Dispatch {
                    task: task.id.clone(),
                    member: task.member.clone(),
                    ordinal,
                    job_id: job.clone(),
                },
            )
        })
    }
    fn action(&self, id: &SocietyId, action: &Action) -> KernelResult<()> {
        self.store.write(|tx| {
            Self::enabled(tx)?;
            journal(tx, id, action)
        })
    }
    fn finish(&self, report: &Report) -> KernelResult<()> {
        self.store.write(|tx|{
            Self::enabled(tx)?;
            let action=if let Some(artifact)=&report.artifact{
                Action::Finalize{value_digest:artifact.source.value_digest.clone()}
            }else{Action::Block{reason:report.reason.clone().unwrap_or_else(||"blocked".into())}};
            journal(tx,&report.id,&action)?;
            let encoded=json(report)?;
            let status=if report.status==SocietyStatus::Accepted{"accepted"}else{"blocked"};
            let changed=tx.execute("UPDATE society_runs SET status=?2,completed_ms=?3,report_json=?4,report_digest=?5 WHERE id=?1 AND status='running'",
                params![report.id.as_str(),status,now_ms(),encoded,digest(encoded.as_bytes())]).map_err(db)?;
            if changed!=1{return Err(error(ErrorClass::Conflict,"society not running"));}
            Ok(())
        })
    }
    pub fn list(&self, limit: u32) -> KernelResult<Vec<Summary>> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("invalid society page size"));
        }
        let conn = self.store.lock()?;
        let mut stmt = conn
            .prepare("SELECT id FROM society_runs ORDER BY created_ms DESC,id DESC LIMIT ?1")
            .map_err(db)?;
        let rows = stmt
            .query_map([limit], |r| r.get::<_, String>(0))
            .map_err(db)?;
        rows.map(|row| summary(&conn, &row.map_err(db)?.parse()?))
            .collect()
    }
    pub fn inspect(&self, id: &SocietyId) -> KernelResult<Summary> {
        let conn = self.store.lock()?;
        summary(&conn, id)
    }
    pub fn events(&self, id: &SocietyId, after: u64, limit: u32) -> KernelResult<Vec<Event>> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("invalid society page size"));
        }
        let conn = self.store.lock()?;
        summary(&conn, id)?;
        let mut stmt=conn.prepare("SELECT sequence,timestamp_ms,data_json FROM society_events WHERE society_id=?1 AND sequence>?2 ORDER BY sequence LIMIT ?3").map_err(db)?;
        let rows = stmt
            .query_map(params![id.as_str(), after, limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?))
            })
            .map_err(db)?;
        rows.map(|row| {
            let (sequence, timestamp_ms, data) = row.map_err(db)?;
            Ok(Event {
                sequence,
                timestamp_ms,
                data: decode(&data)?,
            })
        })
        .collect()
    }
    pub fn report(&self, id: &SocietyId) -> KernelResult<Report> {
        let conn = self.store.lock()?;
        let record = summary(&conn, id)?;
        if record.status == SocietyStatus::Running {
            return Err(error(
                ErrorClass::InvalidTransition,
                "society has no terminal report",
            ));
        }
        let (data, hash): (String, String) = conn
            .query_row(
                "SELECT report_json,report_digest FROM society_runs WHERE id=?1",
                [id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(db)?;
        if digest(data.as_bytes()) != hash {
            return Err(error(
                ErrorClass::Persistence,
                "society report digest mismatch",
            ));
        }
        let report: Report = decode(&data)?;
        if report.id != *id
            || report.registry_id != record.registry_id
            || report.status != record.status
        {
            return Err(error(
                ErrorClass::Persistence,
                "society report identity mismatch",
            ));
        }
        Ok(report)
    }
    /// Local export only. Blocked/interrupted runs have no exportable artifact.
    pub fn artifact(&self, id: &SocietyId) -> KernelResult<VerifiedArtifact> {
        let report = self.report(id)?;
        if report.status != SocietyStatus::Accepted {
            return Err(error(ErrorClass::Approval, "publication blocked"));
        }
        let artifact = report
            .artifact
            .ok_or_else(|| error(ErrorClass::Persistence, "accepted society missing artifact"))?;
        if artifact.verification.is_empty()
            || artifact.verification.iter().any(|receipt| !receipt.passed)
            || artifact.registry_id != report.registry_id
            || checksum(&artifact.value)? != artifact.source.value_digest
        {
            return Err(error(
                ErrorClass::Persistence,
                "artifact verification mismatch",
            ));
        }
        let jobs = DurableStore::from_store(self.store.clone());
        for receipt in &artifact.verification {
            if !std::iter::once(&artifact.source)
                .chain(&artifact.evidence)
                .any(|link| {
                    link.task == receipt.task
                        && link.job_id == receipt.job_id
                        && link.value_digest == receipt.value_digest
                })
            {
                return Err(error(
                    ErrorClass::Persistence,
                    "verification receipt does not bind artifact evidence",
                ));
            }
        }
        for link in std::iter::once(&artifact.source).chain(&artifact.evidence) {
            let linked: bool = {
                let conn = self.store.lock()?;
                conn.query_row("SELECT EXISTS(SELECT 1 FROM society_attempts WHERE society_id=?1 AND task_key=?2 AND job_id=?3)",params![id.as_str(),link.task,link.job_id.as_str()],|r|r.get(0)).map_err(db)?
            };
            if !linked || checksum(&jobs.result(&link.job_id)?["value"])? != link.value_digest {
                return Err(error(
                    ErrorClass::Persistence,
                    "artifact evidence no longer matches durable job",
                ));
            }
        }
        Ok(artifact)
    }
}
fn summary(conn: &Connection, id: &SocietyId) -> KernelResult<Summary> {
    let row: Option<(String, String, u64, Option<u64>)> = conn
        .query_row(
            "SELECT registry_id,status,created_ms,completed_ms FROM society_runs WHERE id=?1",
            [id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(db)?;
    let (registry_id, status, created_ms, completed_ms) =
        row.ok_or_else(|| error(ErrorClass::NotFound, "society not found"))?;
    Ok(Summary {
        id: id.clone(),
        registry_id,
        status: decode(&json(&status)?)?,
        created_ms,
        completed_ms,
    })
}
fn journal(tx: &Transaction<'_>, id: &SocietyId, action: &Action) -> KernelResult<()> {
    if summary(tx, id)?.status != SocietyStatus::Running {
        return Err(error(ErrorClass::Conflict, "society is terminal"));
    }
    let sequence: u64 = tx
        .query_row(
            "SELECT coalesce(max(sequence),0)+1 FROM society_events WHERE society_id=?1",
            [id.as_str()],
            |r| r.get(0),
        )
        .map_err(db)?;
    tx.execute(
        "INSERT INTO society_events VALUES(?1,?2,?3,?4)",
        params![id.as_str(), sequence, now_ms(), json(action)?],
    )
    .map_err(db)?;
    Ok(())
}
struct Completed {
    report: TaskReport,
    value: Option<Json>,
}
impl Completed {
    fn link(&self) -> KernelResult<EvidenceLink> {
        if !self.report.accepted {
            return Err(error(ErrorClass::Conflict, "unaccepted evidence task"));
        }
        let attempt = self
            .report
            .attempts
            .last()
            .ok_or_else(|| error(ErrorClass::Persistence, "missing task attempt"))?;
        Ok(EvidenceLink {
            task: self.report.task.clone(),
            member: self.report.member.clone(),
            job_id: attempt.job_id.clone(),
            value_digest: attempt
                .value_digest
                .clone()
                .ok_or_else(|| error(ErrorClass::Persistence, "missing task digest"))?,
        })
    }
}
pub struct SocietyRunner {
    program: CompiledProgram,
    registry: Registry,
    host: Host,
    store: SocietyStore,
    limits: Limits,
    verifiers: Verifiers,
    memory: BTreeMap<String, MemorySession>,
}
impl SocietyRunner {
    pub fn new(
        program: CompiledProgram,
        registry: Registry,
        host: Host,
        store: SocietyStore,
    ) -> Self {
        Self {
            program,
            registry,
            host,
            store,
            limits: Limits::default(),
            verifiers: Verifiers::default(),
            memory: BTreeMap::new(),
        }
    }
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
    pub fn with_verifiers(mut self, verifiers: Verifiers) -> Self {
        self.verifiers = verifiers;
        self
    }
    /// A grant is attached only to the member with the matching declaration.
    /// No sharing of a privileged owner token, or another member's handlers.
    pub fn bind_memory(&mut self, session: MemorySession) -> KernelResult<()> {
        let agent = session.agent()?;
        let member = self
            .registry
            .flow
            .members
            .iter()
            .find(|m| m.agent.as_deref() == Some(agent.config.declaration.as_str()))
            .ok_or_else(|| invalid("memory grant has no matching society declaration"))?;
        if self.memory.contains_key(&member.id)
            || self
                .memory
                .values()
                .any(|s| s.binding().agent_id == agent.id)
        {
            return Err(error(ErrorClass::Conflict, "duplicate memory binding"));
        }
        self.memory.insert(member.id.clone(), session);
        Ok(())
    }
    pub fn validate(&self) -> KernelResult<()> {
        self.registry.assert_current(&self.program)?;
        if self.host.memory.is_some() || self.host.cassette.is_some() {
            return Err(invalid(
                "society requires an unbound host and explicit member grants",
            ));
        }
        let flow = &self.registry.flow;
        let root = flow
            .members
            .iter()
            .find(|m| m.id == flow.supervisor)
            .ok_or_else(|| invalid("missing supervisor"))?;
        let approved = self.host.approved_capabilities.clone().unwrap_or_default();
        if !capabilities(&root.capabilities)?.is_subset(&approved) {
            return Err(error(
                ErrorClass::Approval,
                "society root exceeds operator capability approvals",
            ));
        }
        if !root.budget.fits(Budget::from_limits(&self.limits))
            || Duration::from_millis(flow.wall_timeout_ms) > self.limits.deadline
        {
            return Err(error(
                ErrorClass::Budget,
                "society root exceeds host budget",
            ));
        }
        for member in &flow.members {
            let caps = capabilities(&member.capabilities)?;
            if let Some(agent) = &member.agent {
                if self
                    .host
                    .allowed_agents
                    .as_ref()
                    .is_some_and(|set| !set.contains(agent))
                    || self.host.provider.is_none()
                {
                    return Err(error(
                        ErrorClass::Approval,
                        "member model is not allowed or configured",
                    ));
                }
            }
            // A parent may delegate memory authority without its own grant.
            // The child host registers memory handlers only for its bound session.
            if self.memory.contains_key(&member.id)
                && !caps.contains(&Capability::MemoryRead)
                && !caps.contains(&Capability::MemoryWrite)
            {
                return Err(error(
                    ErrorClass::Approval,
                    "memory binding lacks member memory permission",
                ));
            }
        }
        for session in self.memory.values() {
            session.ensure_current()?;
        }
        for check in flow
            .tasks
            .iter()
            .flat_map(|t| &t.checks)
            .chain(flow.publication.checks.iter().map(|g| &g.check))
        {
            self.verifiers.validate(check)?;
        }
        Ok(())
    }
    pub fn run(&self) -> KernelResult<Report> {
        self.validate()?;
        let id = self.store.start(&self.registry)?;
        self.run_started(id)
    }
    /// Run exactly one claimed project pass. A second invocation cannot reuse
    /// the same pass, even if the first execution has crashed.
    pub fn run_project(
        mut self,
        project: &ProjectId,
        pass: &ProjectPassId,
    ) -> KernelResult<super::project_progress::ProjectRun> {
        use super::{project::ProjectStore, project_progress};
        self.validate()?;
        let projects = ProjectStore::from_store(self.store.store.clone());
        let prepared = projects.prepare(project, pass, &self.program, &self.registry)?;
        self.registry = prepared.registry.clone();
        self.validate()?;
        let id = self.store.store.write(|tx| {
            let id = SocietyStore::start_in(tx, &self.registry)?;
            project_progress::bind(tx, project, pass, &id, &prepared)?;
            Ok(id)
        })?;
        let report = self.run_started(id)?;
        if report.status != SocietyStatus::Accepted {
            return Ok(project_progress::ProjectRun::RecoveryRequired {
                society_id: report.id,
            });
        }
        projects.finish_progress(project, pass, &report.id, &self.program, &prepared)
    }
    fn run_started(&self, id: SocietyId) -> KernelResult<Report> {
        let flow = &self.registry.flow;
        let deadline = Instant::now() + Duration::from_millis(flow.wall_timeout_ms);
        let mut completed: BTreeMap<String, Completed> = BTreeMap::new();
        let mut order = Vec::new();
        let mut reason = None;
        while completed.len() < flow.tasks.len() {
            if self.host.cancellation.is_cancelled() || Instant::now() >= deadline {
                reason = Some("cancelled_or_deadline".into());
                break;
            }
            let mut ready = flow
                .tasks
                .iter()
                .filter(|t| {
                    !completed.contains_key(&t.id)
                        && t.depends_on
                            .iter()
                            .all(|d| completed.get(d).is_some_and(|c| c.report.accepted))
                })
                .collect::<Vec<_>>();
            ready.sort_by(|a, b| a.id.cmp(&b.id));
            let mut admitted_members = BTreeSet::new();
            ready.retain(|task| admitted_members.insert(task.member.as_str()));
            ready.truncate(flow.parallelism as usize);
            if ready.is_empty() {
                reason = Some("dependency_blocked".into());
                break;
            }
            let work = ready
                .iter()
                .map(|task| {
                    let args = task
                        .inputs
                        .iter()
                        .map(|input| match input {
                            Input::Literal { value } => Ok(value.clone()),
                            Input::FromTask { task } => completed
                                .get(task)
                                .and_then(|c| c.value.clone())
                                .ok_or_else(|| {
                                    error(
                                        ErrorClass::Conflict,
                                        "dependency has no accepted handoff",
                                    )
                                }),
                        })
                        .collect::<KernelResult<Vec<_>>>()?;
                    Ok((*task, args))
                })
                .collect::<KernelResult<Vec<_>>>()?;
            // A batch is admitted before any launch. Join in task-key order,
            // never in provider arrival order; next wave sees accepted values only.
            let outcomes = thread::scope(|scope| {
                let handles = work
                    .into_iter()
                    .map(|(task, args)| {
                        let id = &id;
                        scope.spawn(move || self.execute_task(id, task, args, deadline))
                    })
                    .collect::<Vec<_>>();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .map_err(|_| error(ErrorClass::Execution, "society worker panicked"))
                            .and_then(|r| r)
                    })
                    .collect::<Vec<_>>()
            });
            for (task, outcome) in ready.into_iter().zip(outcomes) {
                let member = flow.members.iter().find(|m| m.id == task.member).unwrap();
                let outcome = outcome.unwrap_or_else(|error| Completed {
                    report: TaskReport {
                        task: task.id.clone(),
                        member: member.id.clone(),
                        role: member.role,
                        accepted: false,
                        attempts: vec![],
                        failure_class: Some(error.class),
                        reason: Some("worker_or_persistence_failure".into()),
                    },
                    value: None,
                });
                if !outcome.report.accepted {
                    reason = Some("task_blocked".into());
                }
                order.push(task.id.clone());
                completed.insert(task.id.clone(), outcome);
            }
            if reason.is_some() {
                break;
            }
        }
        let mut publication_checks = Vec::new();
        let mut artifact = None;
        if reason.is_none() {
            for gate in &flow.publication.checks {
                let done = &completed[&gate.task];
                let link = done.link()?;
                publication_checks.push(verify(
                    &self.registry,
                    &self.verifiers,
                    &gate.task,
                    &link.job_id,
                    done.value.as_ref().unwrap(),
                    &gate.check,
                )?);
            }
            if publication_checks.iter().any(|receipt| !receipt.passed) {
                reason = Some("publication_verifier_rejected".into());
            } else if self.host.cancellation.is_cancelled()
                || Instant::now() >= deadline
                || self
                    .memory
                    .values()
                    .any(|session| session.ensure_current().is_err())
            {
                reason = Some("publication_authority_or_deadline_changed".into());
            } else {
                let source = &completed[&flow.publication.source_task];
                // All accepted contributing tasks, including every verifier
                // target, are linked, not just the minimum requested evidence.
                let mut evidence_tasks = completed.keys().cloned().collect::<BTreeSet<_>>();
                evidence_tasks.remove(&flow.publication.source_task);
                let evidence = evidence_tasks
                    .iter()
                    .map(|task| completed[task].link())
                    .collect::<KernelResult<Vec<_>>>()?;
                let mut verification = publication_checks.clone();
                for task in &order {
                    let done = &completed[task];
                    if let Some(attempt) = done.report.attempts.last() {
                        verification.extend(attempt.verification.clone());
                    }
                }
                artifact = Some(VerifiedArtifact {
                    source: source.link()?,
                    value: source.value.clone().unwrap(),
                    registry_id: self.registry.id.clone(),
                    source_digest: self.registry.source_digest.clone(),
                    evidence,
                    verification,
                });
            }
        }
        let status = if artifact.is_some() {
            SocietyStatus::Accepted
        } else {
            SocietyStatus::Blocked
        };
        let tasks = order
            .iter()
            .map(|task| completed.remove(task).unwrap().report)
            .collect();
        let report = Report {
            id,
            registry_id: self.registry.id.clone(),
            status,
            reason,
            tasks,
            publication_checks,
            artifact,
        };
        self.store.finish(&report)?;
        Ok(report)
    }
    fn execute_task(
        &self,
        id: &SocietyId,
        task: &Task,
        inputs: Vec<Json>,
        deadline: Instant,
    ) -> KernelResult<Completed> {
        let member = self
            .registry
            .flow
            .members
            .iter()
            .find(|m| m.id == task.member)
            .unwrap();
        let mut report = TaskReport {
            task: task.id.clone(),
            member: member.id.clone(),
            role: member.role,
            accepted: false,
            attempts: vec![],
            failure_class: None,
            reason: None,
        };
        let jobs = DurableStore::from_store(self.store.store.clone());
        let mut args = inputs.clone();
        let mut entry = task.entry.as_str();
        for ordinal in 1..=task.max_repairs + 1 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if self.host.cancellation.is_cancelled() || remaining < Duration::from_millis(100) {
                report.failure_class = Some(if self.host.cancellation.is_cancelled() {
                    ErrorClass::Cancelled
                } else {
                    ErrorClass::Deadline
                });
                report.reason = Some("cancelled_or_deadline".into());
                break;
            }
            let mut host = self.host.clone();
            host.approved_capabilities = Some(capabilities(&member.capabilities)?);
            host.allowed_agents = Some(member.agent.iter().cloned().collect());
            if let Some(session) = self.memory.get(&member.id) {
                host.bind_memory(session.clone())?;
            }
            let function = &self.program.program.functions[entry];
            let values = args
                .iter()
                .cloned()
                .map(Value::from_json)
                .collect::<Vec<_>>();
            for (param, value) in function.params.iter().zip(&values) {
                ensure_type(&self.program.program, &param.ty, value, &param.site)
                    .map_err(|_| invalid("runtime handoff type mismatch"))?;
            }
            let engine = Engine::new(self.program.clone(), host)
                .with_limits(task.budget.limits(remaining, self.limits.call_depth));
            let policy = DurablePolicy {
                max_attempts: 1,
                wall_timeout_ms: remaining.as_millis() as u64,
                ..DurablePolicy::default()
            };
            let spec = engine.durable_spec(entry, &values, policy.clone())?;
            let job = jobs.enqueue(&spec)?.id;
            self.store.dispatch(id, task, ordinal, &job)?;
            let execution = engine.run_durable(&jobs, &job, entry, values, policy, None);
            let state = jobs.inspect(&job)?.status;
            if execution.is_err() || state != JobStatus::Succeeded {
                let class = execution
                    .err()
                    .map_or(ErrorClass::Execution, |error| error.class);
                report.failure_class = Some(class);
                report.attempts.push(Attempt {
                    ordinal,
                    job_id: job,
                    status: state,
                    failure_class: Some(class),
                    value_digest: None,
                    verification: vec![],
                });
                // Never repair or redispatch a failed/uncertain R02 effect.
                report.reason = Some("durable_attempt_not_succeeded".into());
                break;
            }
            let value =
                jobs.result(&job)?.get("value").cloned().ok_or_else(|| {
                    error(ErrorClass::Persistence, "durable result missing value")
                })?;
            bounded_value(&value)?;
            let value_digest = checksum(&value)?;
            let verification = task
                .checks
                .iter()
                .map(|check| {
                    verify(
                        &self.registry,
                        &self.verifiers,
                        &task.id,
                        &job,
                        &value,
                        check,
                    )
                })
                .collect::<KernelResult<Vec<_>>>()?;
            let failed = verification
                .iter()
                .filter(|receipt| !receipt.passed)
                .map(|receipt| receipt.check.clone())
                .collect::<Vec<_>>();
            self.store.action(
                id,
                &Action::Verify {
                    task: task.id.clone(),
                    ordinal,
                    passed: failed.is_empty(),
                    receipts: verification.iter().map(|r| r.id.clone()).collect(),
                },
            )?;
            report.attempts.push(Attempt {
                ordinal,
                job_id: job,
                status: state,
                failure_class: None,
                value_digest: Some(value_digest),
                verification,
            });
            if failed.is_empty() {
                report.accepted = true;
                return Ok(Completed {
                    report,
                    value: Some(value),
                });
            }
            if ordinal > task.max_repairs {
                report.reason = Some("repair_budget_exhausted".into());
                break;
            }
            self.store.action(
                id,
                &Action::Repair {
                    task: task.id.clone(),
                    ordinal: ordinal + 1,
                    failed: failed.clone(),
                },
            )?;
            entry = task
                .repair_entry
                .as_deref()
                .expect("validated repair entry");
            args = inputs.clone();
            args.push(value);
            args.push(
                serde_json::to_value(failed).map_err(|_| invalid("invalid failed check ids"))?,
            );
        }
        Ok(Completed {
            report,
            value: None,
        })
    }
}

#[cfg(test)]
mod flow_json_tests {
    use super::*;

    #[test]
    fn utf8_bom_is_accepted_but_camel_template_is_not_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("society.flow.json");
        std::fs::write(&path, b"\xef\xbb\xbf{\"value\":42}").unwrap();
        let result: Json = read_json(&path).unwrap();
        assert_eq!(result["value"], 42);
        std::fs::write(&path, "// Camel workflow").unwrap();
        let error = read_json::<Json>(&path).unwrap_err().to_string();
        assert!(error.contains("line 1 column 1"));
        assert!(error.contains("not Camel source"));
    }
}
