//! R04 acceptance exercises real Camel workflows and R02 durable jobs.
use camel_audio_runtime::{
    kernel::{
        durable::{DurableStore, JobStatus},
        society::{
            Action, Flow, Input, Predicate, Registry, SocietyRunner, SocietyStatus, SocietyStore,
            Verifier, Verifiers,
        },
        ErrorClass, KernelResult, Store,
    },
    language::{
        Capability, CompiledProgram, Engine, Host, ModelProvider, ProviderCapabilities, Site,
    },
};
use serde_json::{json, Value as Json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

const SOURCE: &str = "workflow int Main() { return 42; }";
const PROGRAM: &str = r#"
record SocietyResearch { string observation; int target; }
record SocietyPlan { string strategy; string language; }
record SocietyArtifact { string name; string source; int answer; }
record SocietyReview { bool accepted; string detail; }
record SocietyDecision { bool accepted; string detail; }
agent Researcher { model = "research"; response = SocietyResearch; }
agent Planner { model = "plan"; response = SocietyPlan; }
agent Builder { model = "build"; response = SocietyArtifact; }
agent Reviewer { model = "review"; response = SocietyReview; }
agent Supervisor { model = "supervise"; response = SocietyDecision; }
workflow SocietyResearch Research(string goal) {
    return Researcher.run(goal).data;
}
workflow SocietyPlan Plan(string goal) {
    return Planner.run(goal).data;
}
workflow SocietyArtifact Build(SocietyResearch evidence, SocietyPlan plan) {
    return Builder.run(new { evidence = evidence, plan = plan }).data;
}
workflow SocietyArtifact RepairBuild(SocietyResearch evidence, SocietyPlan plan, SocietyArtifact previous, string[] failures) {
    return Builder.run(new { evidence = evidence, plan = plan, previous = previous, failures = failures }).data;
}
workflow SocietyReview Review(SocietyArtifact artifact) { return Reviewer.run(artifact).data; }
workflow SocietyDecision Supervise(SocietyArtifact artifact, SocietyReview review) {
    return Supervisor.run(new { artifact = artifact, review = review }).data;
}
workflow SocietyResearch WrongAgent(string goal) {
    AgentResult wrong = Planner.run(goal);
    return new SocietyResearch { observation = wrong.text, target = 42 };
}
tool string WriteFile(string name, string content) { handler = "files.write"; }
workflow SocietyResearch UnauthorizedWrite(string goal) {
    WriteFile("forbidden.txt", goal);
    return new SocietyResearch { observation = goal, target = 42 };
}
"#;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}
fn flow() -> Flow {
    Registry::read_flow(repo().join("Camel/examples/agent_society.flow.json")).unwrap()
}
fn model_flow() -> Flow {
    let mut flow = flow();
    for member in &mut flow.members {
        member.agent = Some(
            match member.id.as_str() {
                "researcher" => "Researcher",
                "planner" => "Planner",
                "builder" => "Builder",
                "reviewer" => "Reviewer",
                "supervisor" => "Supervisor",
                _ => unreachable!(),
            }
            .into(),
        );
        member.capabilities = vec!["model".into()];
    }
    flow
}
#[derive(Default)]
struct MockState {
    calls: Vec<String>,
    initial_arrivals: BTreeSet<String>,
}
struct MockProvider {
    state: Mutex<MockState>,
    entered: Condvar,
    repair_passes: bool,
    reviewer_accepts: bool,
}
impl MockProvider {
    fn new(repair_passes: bool, reviewer_accepts: bool) -> Self {
        Self {
            state: Mutex::new(MockState::default()),
            entered: Condvar::new(),
            repair_passes,
            reviewer_accepts,
        }
    }
}
impl ModelProvider for MockProvider {
    fn durable_identity(&self) -> Option<String> {
        Some("r04-offline-provider-v1".into())
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            tool_calls: true,
            structured_output: true,
            token_usage: true,
        }
    }
    fn complete(&self, request: Json) -> Result<Json, String> {
        let model = request["model"].as_str().ok_or("missing model")?;
        let content = request["messages"][1]["content"]
            .as_str()
            .ok_or("missing input")?;
        {
            let mut state = self.state.lock().unwrap();
            state.calls.push(model.into());
            if matches!(model, "research" | "plan") {
                state.initial_arrivals.insert(model.into());
                self.entered.notify_all();
                let (guard, wait) = self
                    .entered
                    .wait_timeout_while(state, Duration::from_secs(60), |s| {
                        s.initial_arrivals.len() < 2
                    })
                    .unwrap();
                if wait.timed_out() && guard.initial_arrivals.len() < 2 {
                    return Err("planning tasks were not concurrent".into());
                }
            }
        }
        let value = match model {
            "research" => json!({"observation":"Target is 42","target":42}),
            "plan" => json!({"strategy":"Return the integer","language":"Camel"}),
            "build" => {
                let input: Json = serde_json::from_str(content).map_err(|e| e.to_string())?;
                if input["evidence"]["target"] != 42 || input["plan"]["language"] != "Camel" {
                    return Err("typed handoff missing".into());
                }
                let repair = input.get("previous").is_some();
                if repair && input["failures"].as_array().is_none_or(|v| v.is_empty()) {
                    return Err("repair omitted failed checks".into());
                }
                let n = if repair && self.repair_passes { 42 } else { 41 };
                json!({"name":"answer.camel","source":format!("workflow int Main() {{ return {n}; }}"),"answer":n})
            }
            "review" => json!({"accepted":self.reviewer_accepts,"detail":"Independent opinion"}),
            "supervise" => json!({"accepted":self.reviewer_accepts,"detail":"Review observed"}),
            _ => return Err("unexpected agent".into()),
        };
        Ok(
            json!({"role":"assistant","content":serde_json::to_string(&value).unwrap(),"usage":{"total_tokens":7}}),
        )
    }
}
fn host(provider: Arc<MockProvider>) -> Host {
    Host {
        provider: Some(provider),
        approved_capabilities: Some([Capability::Model].into_iter().collect()),
        ..Host::default()
    }
}
struct CompileExact;
impl Verifier for CompileExact {
    fn verify(&self, value: &Json) -> KernelResult<bool> {
        // The verifier executes only this exact operator-allowlisted fixture,
        // not arbitrary model-authored code.
        let Some(source) = value["source"].as_str() else {
            return Ok(false);
        };
        if source != SOURCE {
            return Ok(false);
        }
        let program = CompiledProgram::from_source("artifact.camel", source).map_err(|_| {
            camel_audio_runtime::kernel::KernelError::new(
                ErrorClass::Execution,
                "artifact failed source check",
            )
        })?;
        let execution = Engine::new(
            program,
            Host {
                approved_capabilities: Some(BTreeSet::new()),
                ..Host::default()
            },
        )
        .run("Main", vec![])
        .map_err(|_| {
            camel_audio_runtime::kernel::KernelError::new(ErrorClass::Execution, "fixture failed")
        })?;
        let site = Site {
            file: "artifact.camel".into(),
            line: 1,
            column: 1,
            offset: 0,
            end_line: 1,
            end_column: 1,
            end_offset: 0,
        };
        Ok(execution.value.to_json(&site).ok() == Some(json!(42)))
    }
}
fn external_flow() -> Flow {
    let mut flow = model_flow();
    flow.publication.checks[0].check.predicate = Predicate::External {
        verifier: "compile-exact".into(),
    };
    flow
}
fn verifiers() -> Verifiers {
    let mut v = Verifiers::default();
    v.register("compile-exact", Arc::new(CompileExact)).unwrap();
    v
}
#[test]
fn five_agents_plan_in_parallel_repair_and_export_verified_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("societies.sqlite");
    let store = SocietyStore::open(&path).unwrap();
    let program = CompiledProgram::from_source("society.camel", PROGRAM).unwrap();
    let registry = Registry::compile(&program, external_flow()).unwrap();
    let mock = Arc::new(MockProvider::new(true, true));
    let report = SocietyRunner::new(program, registry.clone(), host(mock.clone()), store.clone())
        .with_verifiers(verifiers())
        .run()
        .unwrap();
    assert_eq!(report.status, SocietyStatus::Accepted, "{report:#?}");
    assert_eq!(
        report
            .tasks
            .iter()
            .map(|r| r.task.as_str())
            .collect::<Vec<_>>(),
        vec!["plan", "research", "build", "review", "supervise"]
    );
    let build = report.tasks.iter().find(|t| t.task == "build").unwrap();
    assert_eq!(build.attempts.len(), 2);
    assert!(build.attempts[0].verification.iter().all(|r| !r.passed));
    assert!(build.attempts[1].verification.iter().all(|r| r.passed));
    let artifact = store.artifact(&report.id).unwrap();
    assert_eq!(artifact.value["source"], SOURCE);
    assert_eq!(artifact.evidence.len(), 4);
    assert_eq!(artifact.source.job_id, build.attempts[1].job_id);
    assert_eq!(artifact.registry_id, registry.id);
    assert!(artifact.verification.iter().all(|r| r.passed));
    let calls = mock.state.lock().unwrap().calls.clone();
    assert_eq!(calls.len(), 6);
    assert_eq!(calls.iter().filter(|c| c.as_str() == "build").count(), 2);
    assert_eq!(&calls[2..], ["build", "build", "review", "supervise"]);
    let jobs = DurableStore::open(&path).unwrap();
    for task in &report.tasks {
        for attempt in &task.attempts {
            let record = jobs.inspect(&attempt.job_id).unwrap();
            assert_eq!(record.status, JobStatus::Succeeded);
            assert_eq!(record.generation, 1);
            assert_eq!(record.tokens_used, 7);
        }
    }
    let events = store.events(&report.id, 0, 1000).unwrap();
    assert!(events
        .iter()
        .enumerate()
        .all(|(i, e)| e.sequence == i as u64 + 1));
    assert!(events
        .iter()
        .any(|e| matches!(&e.data,Action::Repair{task,..} if task=="build")));
    assert!(matches!(
        events.last().unwrap().data,
        Action::Finalize { .. }
    ));
    assert_eq!(
        SocietyStore::open(&path)
            .unwrap()
            .artifact(&report.id)
            .unwrap(),
        artifact
    );
    let backup = dir.path().join("backup.sqlite");
    Store::open(&path).unwrap().backup(&backup).unwrap();
    let copy = SocietyStore::open(&backup).unwrap();
    assert_eq!(copy.artifact(&report.id).unwrap(), artifact);
    let program = CompiledProgram::from_source("society.camel", PROGRAM).unwrap();
    assert!(SocietyRunner::new(program, registry, host(mock), copy)
        .with_verifiers(verifiers())
        .run()
        .is_err());
}
#[test]
fn failed_verifier_exhausts_repair_and_publication_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("societies.sqlite");
    let program = CompiledProgram::from_source("society.camel", PROGRAM).unwrap();
    let registry = Registry::compile(&program, model_flow()).unwrap();
    let store = SocietyStore::open(path).unwrap();
    let provider = Arc::new(MockProvider::new(false, true));
    let report = SocietyRunner::new(program, registry, host(provider.clone()), store.clone())
        .run()
        .unwrap();
    assert_eq!(report.status, SocietyStatus::Blocked);
    assert!(report.artifact.is_none());
    assert_eq!(report.tasks.len(), 3, "{report:#?}");
    let build = report.tasks.iter().find(|t| t.task == "build").unwrap();
    assert_eq!(build.reason.as_deref(), Some("repair_budget_exhausted"));
    assert_eq!(build.attempts.len(), 2);
    assert!(store.artifact(&report.id).is_err());
    assert_eq!(provider.state.lock().unwrap().calls.len(), 4);
}
#[test]
fn reviewer_contract_is_explicit_not_an_automatic_truth_gate() {
    for mandatory in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = SocietyStore::open(dir.path().join("societies.sqlite")).unwrap();
        let program = CompiledProgram::from_source("society.camel", PROGRAM).unwrap();
        let mut flow = model_flow();
        if !mandatory {
            flow.publication.checks.retain(|c| c.task == "build");
        }
        let registry = Registry::compile(&program, flow).unwrap();
        let report = SocietyRunner::new(
            program,
            registry,
            host(Arc::new(MockProvider::new(true, false))),
            store.clone(),
        )
        .run()
        .unwrap();
        assert_eq!(
            report.status,
            if mandatory {
                SocietyStatus::Blocked
            } else {
                SocietyStatus::Accepted
            }
        );
        assert_eq!(store.artifact(&report.id).is_ok(), !mandatory);
    }
}
#[test]
fn graph_cycles_fanout_types_and_delegated_budgets_reject_before_execution() {
    let program = CompiledProgram::from_source("society.camel", PROGRAM).unwrap();
    let mut invalid = model_flow();
    invalid.tasks[0].depends_on.push("supervise".into());
    assert!(Registry::compile(&program, invalid).is_err());
    let mut invalid = model_flow();
    invalid.members[1].parent = Some("planner".into());
    invalid.members[2].parent = Some("researcher".into());
    assert!(Registry::compile(&program, invalid).is_err());
    let mut invalid = model_flow();
    invalid.max_fan_out = 2;
    assert!(Registry::compile(&program, invalid).is_err());
    let mut invalid = model_flow();
    invalid.tasks[2].inputs.swap(0, 1);
    assert!(Registry::compile(&program, invalid).is_err());
    let mut invalid = model_flow();
    invalid.tasks[0].inputs = vec![Input::Literal { value: json!(42) }];
    assert!(Registry::compile(&program, invalid).is_err());
    let mut invalid = model_flow();
    invalid.members[1].capabilities.push("network".into());
    assert_eq!(
        Registry::compile(&program, invalid).unwrap_err().class,
        ErrorClass::Approval
    );
    let mut invalid = model_flow();
    invalid.members[1].budget.steps += 1;
    assert_eq!(
        Registry::compile(&program, invalid).unwrap_err().class,
        ErrorClass::Budget
    );
    let mut invalid = model_flow();
    invalid.max_rejections = 0;
    assert_eq!(
        Registry::compile(&program, invalid).unwrap_err().class,
        ErrorClass::Budget
    );
    let mut invalid = model_flow();
    invalid.max_actions = 1;
    assert!(Registry::compile(&program, invalid).is_err());
    let mut invalid = model_flow();
    invalid.tasks[2].repair_entry = Some("Review".into());
    assert!(Registry::compile(&program, invalid).is_err());
    let dir = tempfile::tempdir().unwrap();
    let store = SocietyStore::open(dir.path().join("societies.sqlite")).unwrap();
    let registry = Registry::compile(&program, model_flow()).unwrap();
    let mut tampered = registry.clone();
    tampered.id = "0".repeat(64);
    assert!(tampered.assert_current(&program).is_err());
    let changed = CompiledProgram::from_source(
        "society.camel",
        &PROGRAM
            .replace("Target", "Different")
            .replace("model = \"research\"", "model = \"other\""),
    )
    .unwrap();
    assert!(registry.assert_current(&changed).is_err());
    let mock = Arc::new(MockProvider::new(true, true));
    let runner = SocietyRunner::new(
        program,
        registry,
        Host {
            provider: Some(mock.clone()),
            approved_capabilities: Some(BTreeSet::new()),
            ..Host::default()
        },
        store.clone(),
    );
    assert!(runner.run().is_err());
    assert!(store.list(10).unwrap().is_empty());
    assert!(mock.state.lock().unwrap().calls.is_empty());
}
#[test]
fn a_delegate_cannot_call_another_agent_or_unapproved_effect() {
    // Only one ready task is admitted, to make the denial fixture independent
    // of model planning barriers. All source remains trusted Camel code.
    for entry in ["WrongAgent", "UnauthorizedWrite"] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("society.camel");
        std::fs::write(&source, PROGRAM).unwrap();
        let program = CompiledProgram::load(&source).unwrap();
        let mut flow = model_flow();
        flow.parallelism = 1;
        flow.tasks[0].id = "a-research".into();
        flow.tasks[0].entry = entry.into();
        for task in &mut flow.tasks {
            for dep in &mut task.depends_on {
                if dep == "research" {
                    *dep = "a-research".into();
                }
            }
            for input in &mut task.inputs {
                if let Input::FromTask { task } = input {
                    if task == "research" {
                        *task = "a-research".into();
                    }
                }
            }
        }
        flow.publication.evidence_tasks[0] = "a-research".into();
        let registry = Registry::compile(&program, flow).unwrap();
        let mock = Arc::new(MockProvider::new(true, true));
        let store = SocietyStore::open(dir.path().join("jobs.sqlite")).unwrap();
        let report = SocietyRunner::new(program, registry, host(mock.clone()), store.clone())
            .run()
            .unwrap();
        assert_eq!(report.status, SocietyStatus::Blocked);
        assert!(mock.state.lock().unwrap().calls.is_empty());
        assert!(!dir.path().join("forbidden.txt").exists());
        assert!(store.artifact(&report.id).is_err());
    }
}
fn cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_camel"))
        .args(args)
        .output()
        .unwrap()
}
#[test]
fn actual_cli_compiles_runs_reopens_and_exports_offline_society() {
    let dir = tempfile::tempdir().unwrap();
    let source = repo().join("Camel/examples/agent_society.camel");
    let flow = repo().join("Camel/examples/agent_society.flow.json");
    let registry = dir.path().join("registry.json");
    let db = dir.path().join("jobs.sqlite");
    let output = cli(&[
        "society",
        "compile",
        source.to_str().unwrap(),
        flow.to_str().unwrap(),
        registry.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = cli(&[
        "society",
        "run",
        source.to_str().unwrap(),
        registry.to_str().unwrap(),
        db.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "stderr: {}\nreport: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let report: Json = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "accepted");
    let id = report["id"].as_str().unwrap();
    let output = cli(&["society", "artifact", db.to_str().unwrap(), id]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let artifact: Json = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(artifact["value"]["answer"], 42);
    assert_eq!(artifact["evidence"].as_array().unwrap().len(), 4);
}
