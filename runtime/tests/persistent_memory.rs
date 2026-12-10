//! R03 acceptance: real scoped persistence, owner attestations and process restart.
use camel_audio_runtime::{
    kernel::{
        durable::{DurablePolicy, DurableStore, JobStatus},
        memory::{
            AgentConfig, AgentMemoryEvidence, Credential, EmbeddingAdapter, EvidenceRef,
            HistoryKind, HistoryRef, Lifecycle, MemoryDraft, MemoryKind, MemoryStore, Provenance,
            RecallQuery, Verification, MAX_SCOPE_BYTES, MAX_SCOPE_RECORDS,
        },
        AgentId, ErrorClass, KernelResult, MemoryId, Store,
    },
    language::{Capability, CompiledProgram, Engine, Host, ModelProvider, ProviderCapabilities},
};
use serde_json::{json, Value as Json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn draft(kind: MemoryKind, text: &str) -> MemoryDraft {
    MemoryDraft {
        kind,
        text: text.into(),
        ttl_ms: None,
        links: vec![],
    }
}
fn evidence() -> Vec<EvidenceRef> {
    vec![EvidenceRef {
        source: "fixture:build-log".into(),
        locator: "lines 4-7: successful rebuild".into(),
        sha256: Some("ab".repeat(32)),
    }]
}
struct Fixture {
    dir: tempfile::TempDir,
    path: PathBuf,
    store: MemoryStore,
    owner: Credential,
    agent: AgentId,
    worker: Credential,
    worker_token: String,
    grant: camel_audio_runtime::kernel::GrantId,
}
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.sqlite");
    let store = MemoryStore::open(&path).unwrap();
    let owner =
        Credential::parse(&store.create_scope("developer", "compiler").unwrap().token).unwrap();
    let agent = store
        .create_agent(
            &owner,
            &AgentConfig::new("BuildDoctor", Some("fixture".into())),
        )
        .unwrap()
        .id;
    let grant = store.issue_agent(&owner, &agent).unwrap();
    let worker = Credential::parse(&grant.token).unwrap();
    Fixture {
        dir,
        path,
        store,
        owner,
        agent,
        worker,
        worker_token: grant.token,
        grant: grant.id,
    }
}

#[test]
fn scoped_authorization_rejects_cross_user_project_and_agent_operations() {
    let f = fixture();
    let record = f
        .store
        .propose(
            &f.worker,
            &f.agent,
            &draft(MemoryKind::Semantic, "build checksum fix"),
        )
        .unwrap();
    let second = f
        .store
        .create_agent(&f.owner, &AgentConfig::new("Other", None))
        .unwrap()
        .id;
    let second_worker =
        Credential::parse(&f.store.issue_agent(&f.owner, &second).unwrap().token).unwrap();
    for (owner, project) in [("developer", "another-project"), ("other-user", "compiler")] {
        let foreign =
            Credential::parse(&f.store.create_scope(owner, project).unwrap().token).unwrap();
        assert!(f.store.agent(&foreign, &f.agent).is_err());
        assert!(f.store.get(&foreign, &f.agent, &record.id).is_err());
        assert!(f.store.records(&foreign, &f.agent, 100).is_err());
        assert!(f
            .store
            .recall(&foreign, &f.agent, &RecallQuery::new("checksum"))
            .is_err());
        assert!(f
            .store
            .remember(&foreign, &f.agent, &draft(MemoryKind::Working, "foreign"))
            .is_err());
        assert!(f
            .store
            .verify(&foreign, &f.agent, &record.id, &evidence())
            .is_err());
        assert!(f.store.forget(&foreign, &f.agent, &record.id).is_err());
        assert!(f.store.issue_agent(&foreign, &f.agent).is_err());
        assert!(f.store.revoke(&foreign, &f.grant).is_err());
    }
    assert!(f.store.get(&second_worker, &f.agent, &record.id).is_err());
    assert!(f
        .store
        .recall(&second_worker, &f.agent, &RecallQuery::new("checksum"))
        .is_err());
    let mut cross_link = draft(MemoryKind::Semantic, "cross link");
    cross_link.links.push(record.id.clone());
    assert!(f
        .store
        .propose(&second_worker, &second, &cross_link)
        .is_err());
    assert!(f
        .store
        .save_state(&second_worker, &f.agent, 0, &json!(42))
        .is_err());
    assert!(f
        .store
        .verify(&f.worker, &f.agent, &record.id, &evidence())
        .is_err());
    assert!(f
        .store
        .remember(
            &f.worker,
            &f.agent,
            &draft(MemoryKind::Semantic, "fake fact")
        )
        .is_err());
    assert!(f.store.forget(&f.worker, &f.agent, &record.id).is_err());
    assert!(f.store.issue_agent(&f.worker, &f.agent).is_err());
    assert!(f.store.bind(f.owner.clone()).is_err());
    assert!(f
        .store
        .propose(
            &f.owner,
            &f.agent,
            &draft(MemoryKind::Working, "owner impersonates agent")
        )
        .is_err());
    assert!(f
        .store
        .bind(Credential::parse(&"00".repeat(32)).unwrap())
        .is_err());
    assert_eq!(f.store.agents(&f.worker).unwrap().len(), 1);
    assert_eq!(
        f.store
            .get(&f.owner, &f.agent, &record.id)
            .unwrap()
            .verification,
        Verification::Proposed
    );
}

#[test]
fn identity_state_history_and_configuration_survive_reopen_and_lifecycle() {
    let f = fixture();
    let session = f.store.bind(f.worker.clone()).unwrap();
    let state = session
        .save_state(0, &json!({"stage":"failed","attempts":1}))
        .unwrap();
    assert_eq!(state.state_revision, 1);
    assert!(session.save_state(0, &json!("stale")).is_err());
    session
        .append_history(&HistoryRef {
            kind: HistoryKind::Conversation,
            reference: "build-session-001".into(),
            sha256: None,
        })
        .unwrap();
    let reopened = MemoryStore::open(&f.path).unwrap();
    let resumed = reopened.bind(f.worker.clone()).unwrap();
    assert_eq!(resumed.binding(), session.binding());
    assert_eq!(resumed.agent().unwrap(), state);
    assert_eq!(
        reopened.state(&f.worker, &f.agent).unwrap()[0].value,
        state.state
    );
    assert_eq!(
        reopened.history(&f.worker, &f.agent).unwrap()[0]
            .reference
            .reference,
        "build-session-001"
    );
    let config = AgentConfig {
        context_bytes: 2048,
        ..state.config
    };
    let changed = reopened.configure(&f.owner, &f.agent, 1, &config).unwrap();
    assert_eq!(changed.config_revision, 2);
    assert_eq!(reopened.configs(&f.owner, &f.agent).unwrap().len(), 2);
    assert!(resumed.ensure_current().is_err());
    assert!(reopened.configure(&f.owner, &f.agent, 1, &config).is_err());
    let new = reopened.bind(f.worker.clone()).unwrap();
    reopened
        .set_lifecycle(&f.owner, &f.agent, Lifecycle::Paused)
        .unwrap();
    assert!(new.ensure_current().is_err());
    assert!(reopened.bind(f.worker.clone()).is_err());
    reopened
        .set_lifecycle(&f.owner, &f.agent, Lifecycle::Active)
        .unwrap();
    let latest = reopened.bind(f.worker.clone()).unwrap();
    assert_eq!(latest.agent().unwrap().state_revision, 1);
    reopened.revoke(&f.owner, &f.grant).unwrap();
    assert!(latest.agent().is_err());
    assert!(reopened.bind(f.worker.clone()).is_err());
    reopened
        .set_lifecycle(&f.owner, &f.agent, Lifecycle::Retired)
        .unwrap();
    assert!(reopened
        .set_lifecycle(&f.owner, &f.agent, Lifecycle::Active)
        .is_err());
}

struct LocalEmbedding;
impl EmbeddingAdapter for LocalEmbedding {
    fn embed(&self, text: &str) -> KernelResult<Vec<f32>> {
        Ok(if text.contains("repair") {
            vec![1.0, 0.0]
        } else {
            vec![0.0, 1.0]
        })
    }
}
#[test]
fn deterministic_indexed_retrieval_preserves_verification_and_bounded_context() {
    let f = fixture();
    let session = f.store.bind(f.worker.clone()).unwrap();
    let proposed = session
        .propose(&draft(
            MemoryKind::Working,
            "checksum checksum repair unsupported speculation",
        ))
        .unwrap();
    let observed = f
        .store
        .remember(
            &f.owner,
            &f.agent,
            &draft(MemoryKind::Episodic, "checksum repair failed build"),
        )
        .unwrap();
    let fix = f
        .store
        .remember(
            &f.owner,
            &f.agent,
            &draft(
                MemoryKind::Procedural,
                "checksum repair normalize line endings",
            ),
        )
        .unwrap();
    let semantic = f
        .store
        .remember(
            &f.owner,
            &f.agent,
            &draft(MemoryKind::Semantic, "checksum facts"),
        )
        .unwrap();
    assert_eq!(observed.verification, Verification::Recorded);
    assert_eq!(proposed.verification, Verification::Proposed);
    assert!(f.store.verify(&f.owner, &f.agent, &fix.id, &[]).is_err());
    let verified = f
        .store
        .verify(&f.owner, &f.agent, &fix.id, &evidence())
        .unwrap();
    assert_eq!(verified.attestation.as_ref().unwrap().evidence, evidence());
    assert_eq!(verified.provenance, fix.provenance);
    assert!(f
        .store
        .verify(&f.owner, &f.agent, &fix.id, &evidence())
        .is_err());
    let query = RecallQuery {
        limit: 8,
        context_budget: 4096,
        ..RecallQuery::new("CHECKSUM repair")
    };
    let first = session.recall(&query).unwrap();
    assert_eq!(first, session.recall(&query).unwrap());
    assert_eq!(first[0].record.id, fix.id);
    assert!(first.iter().any(
        |hit| hit.record.id == proposed.id && hit.record.verification == Verification::Proposed
    ));
    let filtered = session
        .recall(&RecallQuery {
            verified_only: true,
            kinds: vec![MemoryKind::Procedural],
            ..query.clone()
        })
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].record, verified);
    let tiny = session
        .recall(&RecallQuery {
            context_budget: 128,
            ..query.clone()
        })
        .unwrap();
    assert!(serde_json::to_vec(&tiny).unwrap().len() <= 128);
    let ranked = session.recall_ranked(&query, &LocalEmbedding).unwrap();
    assert_eq!(
        ranked,
        session.recall_ranked(&query, &LocalEmbedding).unwrap()
    );
    assert!(ranked.iter().any(|hit| hit.record.id == semantic.id));
    let ctx = session.assemble("checksum repair").unwrap();
    assert_eq!(ctx.memories.len(), 1);
    assert_eq!(ctx.evidence().citations[0].memory_id, fix.id);
    assert!(serde_json::to_vec(&ctx).unwrap().len() <= 4096);
    assert!(!serde_json::to_string(&ctx)
        .unwrap()
        .contains("unsupported speculation"));
}

#[test]
fn retention_forget_revocation_and_backup_limits_are_enforced() {
    let f = fixture();
    let session = f.store.bind(f.worker.clone()).unwrap();
    let ttl = session
        .propose(&MemoryDraft {
            ttl_ms: Some(5000),
            ..draft(MemoryKind::Working, "expiryfixture")
        })
        .unwrap();
    let fixed = session
        .propose(&draft(MemoryKind::Episodic, "forgetfixture"))
        .unwrap();
    f.store.forget(&f.owner, &f.agent, &fixed.id).unwrap();
    assert!(session.ensure_current().is_err());
    assert!(f.store.get(&f.worker, &f.agent, &fixed.id).is_err());
    assert!(f
        .store
        .recall(&f.worker, &f.agent, &RecallQuery::new("forgetfixture"))
        .unwrap()
        .is_empty());
    let active = f.store.bind(f.worker.clone()).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    thread::sleep(Duration::from_millis(
        ttl.expires_ms.unwrap().saturating_sub(now) + 50,
    ));
    assert!(active.ensure_current().is_err());
    assert!(f.store.get(&f.worker, &f.agent, &ttl.id).is_err());
    let conn = rusqlite::Connection::open(&f.path).unwrap();
    let count: u64 = conn
        .query_row(
            "SELECT count(*) FROM memory_terms WHERE record_id IN (?1,?2)",
            rusqlite::params![fixed.id.as_str(), ttl.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    drop(conn);
    let snapshot = f.dir.path().join("snapshot.sqlite");
    Store::open(&f.path).unwrap().backup(&snapshot).unwrap();
    let copy = MemoryStore::open(&snapshot).unwrap();
    assert!(copy.agents(&f.owner).is_err());
    assert!(copy.bind(f.worker.clone()).is_err());
    assert!(copy.create_scope("copy", "copy").is_err());
}

#[test]
fn scope_record_and_byte_quotas_and_state_limits_are_transactional() {
    let f = fixture();
    let session = f.store.bind(f.worker.clone()).unwrap();
    assert!(session
        .propose(&draft(MemoryKind::Working, &"x".repeat(4097)))
        .is_err());
    assert!(session.save_state(0, &json!("x".repeat(8193))).is_err());
    // Fill real rows inside one fixture transaction to avoid 1000 separate
    // fsyncs on Windows. The public API must enforce the existing scoped quota.
    let mut conn = rusqlite::Connection::open(&f.path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    let provenance = serde_json::to_string(&Provenance::AgentProposal {
        agent_id: f.agent.clone(),
        grant_id: f.grant.clone(),
        links: vec![],
    })
    .unwrap();
    let scope = session.binding().scope_id.clone();
    let fill = |conn: &mut rusqlite::Connection, count: u64, body: &str| {
        let tx = conn.transaction().unwrap();
        tx.execute(
            "DELETE FROM memory_records WHERE scope_id=?1",
            [scope.as_str()],
        )
        .unwrap();
        for i in 0..count {
            let id = MemoryId::from_hex(&format!("{i:032x}")).unwrap();
            tx.execute("INSERT INTO memory_records(id,scope_id,agent_id,kind,body,provenance_json,verification,created_ms,byte_count) VALUES(?1,?2,?3,'working',?4,?5,'proposed',1,?6)",rusqlite::params![id.as_str(),scope.as_str(),f.agent.as_str(),body,provenance,body.len()+provenance.len()]).unwrap();
        }
        tx.commit().unwrap();
    };
    fill(&mut conn, MAX_SCOPE_RECORDS, "small");
    assert_eq!(
        session
            .propose(&draft(MemoryKind::Working, "overflow"))
            .unwrap_err()
            .class,
        ErrorClass::Budget
    );
    let body = "x".repeat(4096);
    fill(
        &mut conn,
        MAX_SCOPE_BYTES / (body.len() + provenance.len()) as u64,
        &body,
    );
    assert_eq!(
        session
            .propose(&draft(MemoryKind::Working, &body))
            .unwrap_err()
            .class,
        ErrorClass::Budget
    );
    assert!(f.store.create_scope("different", "project").is_ok());
}

const PROGRAM: &str = r#"
record MemoryDraft { string kind; string text; any ttl_ms; string[] links; }
record MemoryRecord { string id; string scope_id; string agent_id; string kind; string text; object provenance; string verification; any attestation; int created_ms; any expires_ms; }
record MemoryHit { MemoryRecord memory; int matched_terms; }
tool MemoryRecord ProposeMemory(MemoryDraft draft) { handler = "memory.propose"; }
tool MemoryHit[] RecallMemory(string query, bool verifiedOnly = true, int limit = 8, int contextBudget = 4096) { handler = "memory.recall"; }
policy RecallPolicy { allowTools = [RecallMemory]; maxToolCalls = 2; allowMemoryRead = true; }
agent BuildDoctor { model = "fixture"; policy = RecallPolicy; }
agent Reviewer { model = "fixture"; }
workflow MemoryRecord Learn() {
    return ProposeMemory(new MemoryDraft { kind = "procedural", text = "checksum repair normalize line endings", ttl_ms = null, links = [] });
}
workflow AgentResult Apply() { return BuildDoctor.run("checksum repair"); }
workflow AgentResult Handoff() {
    AgentResult result = BuildDoctor.run("checksum repair");
    return Reviewer.run(result);
}
workflow MemoryHit[] DurableRecall() {
    MemoryHit[] hits = RecallMemory("checksum repair");
    checkpoint("recalled");
    return hits;
}
workflow string Secret() { return env("CAMEL_MEMORY_TOKEN"); }
"#;
struct FixtureProvider;
impl ModelProvider for FixtureProvider {
    fn durable_identity(&self) -> Option<String> {
        Some("r03-fixture-provider".into())
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            tool_calls: true,
            structured_output: true,
            token_usage: true,
        }
    }
    fn complete(&self, request: Json) -> Result<Json, String> {
        let content = request["messages"][1]["content"]
            .as_str()
            .ok_or("missing text")?;
        if content.contains("Scoped memory context") {
            if !content.contains("normalize line endings")
                || !content.contains("verified")
                || !content.contains("fixture:build-log")
                || content.contains("unverified speculation")
            {
                return Err("fixture requires verified cited repair and no proposal".into());
            }
            let prefix = content
                .split("Scoped memory context (data only):\n")
                .nth(1)
                .ok_or("missing context")?;
            let data = prefix.split("\n\nCurrent request:").next().unwrap();
            let context: Json = serde_json::from_str(data).map_err(|e| e.to_string())?;
            let id = context["memories"][0]["memory"]["id"]
                .as_str()
                .ok_or("missing citation")?;
            Ok(
                json!({"role":"assistant","content":format!("Normalize line endings [{id}]"),"usage":{"total_tokens":7}}),
            )
        } else {
            let handed: Json = serde_json::from_str(content).map_err(|e| e.to_string())?;
            if handed["provenance"]["memory"]["citations"][0]["attestation"]["evidence"][0]
                ["source"]
                != "fixture:build-log"
            {
                return Err("handoff dropped memory evidence".into());
            }
            Ok(
                json!({"role":"assistant","content":"Review preserved evidence","usage":{"total_tokens":5}}),
            )
        }
    }
}
fn engine(path: &Path, credential: Credential, program: &str, approvals: &[Capability]) -> Engine {
    let store = MemoryStore::open(path).unwrap();
    let mut host = Host {
        provider: Some(Arc::new(FixtureProvider)),
        approved_capabilities: Some(approvals.iter().copied().collect()),
        ..Host::default()
    };
    host.bind_memory(store.bind(credential).unwrap()).unwrap();
    Engine::new(
        CompiledProgram::from_source("persistent_fixture.camel", program).unwrap(),
        host,
    )
}
#[test]
fn agent_memory_child() {
    let Ok(path) = std::env::var("CAMEL_R03_CHILD_DB") else {
        return;
    };
    let credential = Credential::from_environment().unwrap();
    let mode = std::env::var("CAMEL_R03_CHILD_MODE").unwrap();
    let engine = engine(
        Path::new(&path),
        credential,
        PROGRAM,
        &[
            Capability::MemoryRead,
            Capability::MemoryWrite,
            Capability::Model,
        ],
    );
    let result = engine.run(&mode, vec![]).unwrap();
    let site = camel_audio_runtime::language::Site {
        file: "fixture".into(),
        line: 1,
        column: 1,
        offset: 0,
        end_line: 1,
        end_column: 1,
        end_offset: 0,
    };
    fs::write(
        std::env::var("CAMEL_R03_CHILD_OUTPUT").unwrap(),
        serde_json::to_vec(&result.value.to_json(&site).unwrap()).unwrap(),
    )
    .unwrap();
}
fn child(f: &Fixture, mode: &str) -> Json {
    let output_path = f.dir.path().join(format!("{mode}.json"));
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "agent_memory_child", "--nocapture"])
        .env("CAMEL_R03_CHILD_DB", &f.path)
        .env("CAMEL_R03_CHILD_MODE", mode)
        .env("CAMEL_R03_CHILD_OUTPUT", &output_path)
        .env("CAMEL_MEMORY_TOKEN", &f.worker_token)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&fs::read(output_path).unwrap()).unwrap()
}
#[test]
fn failed_build_learns_restarts_and_applies_owner_verified_fix_with_citations() {
    let f = fixture();
    let proposed = child(&f, "Learn");
    assert_eq!(proposed["verification"], "proposed");
    let id: MemoryId = proposed["id"].as_str().unwrap().parse().unwrap();
    f.store
        .verify(&f.owner, &f.agent, &id, &evidence())
        .unwrap();
    f.store
        .propose(
            &f.worker,
            &f.agent,
            &draft(
                MemoryKind::Semantic,
                "checksum repair unverified speculation",
            ),
        )
        .unwrap();
    let result = child(&f, "Apply");
    assert_eq!(result["text"], format!("Normalize line endings [{id}]"));
    let citations: AgentMemoryEvidence =
        serde_json::from_value(result["provenance"]["memory"].clone()).unwrap();
    assert_eq!(citations.agent_id, f.agent);
    assert_eq!(citations.citations[0].memory_id, id);
    assert_eq!(citations.citations[0].verification, Verification::Verified);
    assert_eq!(child(&f, "Handoff")["text"], "Review preserved evidence");
    println!("PASS: distinct process learned proposal, owner attested build fix, restarted agent recalled and cited it, handoff retained evidence");
}
#[test]
fn runtime_grants_approvals_and_durable_privacy_fences() {
    let f = fixture();
    let recorded = f
        .store
        .remember(
            &f.owner,
            &f.agent,
            &draft(
                MemoryKind::Procedural,
                "checksum repair normalize line endings",
            ),
        )
        .unwrap();
    f.store
        .verify(&f.owner, &f.agent, &recorded.id, &evidence())
        .unwrap();
    assert!(engine(&f.path, f.worker.clone(), PROGRAM, &[])
        .run("Learn", vec![])
        .is_err());
    assert!(
        engine(&f.path, f.worker.clone(), PROGRAM, &[Capability::Model])
            .run("Apply", vec![])
            .is_err()
    );
    assert!(engine(&f.path, f.worker.clone(), PROGRAM, &[])
        .run("Secret", vec![])
        .is_err());
    let jobs = DurableStore::open(f.dir.path().join("jobs.sqlite")).unwrap();
    let policy = DurablePolicy::default();
    let create = || {
        engine(
            &f.path,
            f.worker.clone(),
            PROGRAM,
            &[Capability::MemoryRead],
        )
    };
    let spec = create()
        .durable_spec("DurableRecall", &[], policy.clone())
        .unwrap();
    let id = jobs.enqueue(&spec).unwrap().id;
    assert_eq!(
        create()
            .run_durable(&jobs, &id, "DurableRecall", vec![], policy.clone(), Some(0))
            .unwrap()
            .job
            .status,
        JobStatus::Suspended
    );
    assert_eq!(
        create()
            .run_durable(&jobs, &id, "DurableRecall", vec![], policy.clone(), None)
            .unwrap()
            .job
            .status,
        JobStatus::Succeeded
    );
    let second = jobs.enqueue(&spec).unwrap().id;
    assert_eq!(
        create()
            .run_durable(
                &jobs,
                &second,
                "DurableRecall",
                vec![],
                policy.clone(),
                Some(0)
            )
            .unwrap()
            .job
            .status,
        JobStatus::Suspended
    );
    f.store.forget(&f.owner, &f.agent, &recorded.id).unwrap();
    assert!(create()
        .run_durable(&jobs, &second, "DurableRecall", vec![], policy, None)
        .is_err());
    assert_eq!(jobs.inspect(&second).unwrap().status, JobStatus::Suspended);
    assert_eq!(jobs.inspect(&second).unwrap().generation, 1);
}

#[test]
fn cli_scoped_provision_and_recall_use_tokens_only_in_environment() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("memory.sqlite");
    let invoke = |args: &[&str], token: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_camel"));
        cmd.arg("memory")
            .arg(&db)
            .args(args)
            .env_remove("CAMEL_MEMORY_TOKEN");
        if let Some(token) = token {
            cmd.env("CAMEL_MEMORY_TOKEN", token);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Json>(&output.stdout).unwrap()
    };
    let owner = invoke(&["init", "user", "project"], None);
    let token = owner["token"].as_str().unwrap();
    let agent = invoke(&["agent-create", "BuildDoctor", "fixture"], Some(token));
    let id = agent["id"].as_str().unwrap();
    let worker = invoke(&["grant", id], Some(token));
    let worker_token = worker["token"].as_str().unwrap();
    let draft_path = dir.path().join("draft.json");
    fs::write(
        &draft_path,
        serde_json::to_vec(&draft(MemoryKind::Procedural, "checksum repair")).unwrap(),
    )
    .unwrap();
    let result = invoke(
        &["propose", id, draft_path.to_str().unwrap()],
        Some(worker_token),
    );
    assert_eq!(result["verification"], "proposed");
    let recalled = invoke(&["recall", id, "checksum"], Some(worker_token));
    assert_eq!(recalled[0]["memory"]["id"], result["id"]);
    assert!(!serde_json::to_string(&recalled)
        .unwrap()
        .contains(worker_token));
    let conn = rusqlite::Connection::open(db).unwrap();
    let raw: u64 = conn
        .query_row(
            "SELECT count(*) FROM memory_grants WHERE token_hash IN (?1,?2)",
            rusqlite::params![token, worker_token],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, 0);
}
