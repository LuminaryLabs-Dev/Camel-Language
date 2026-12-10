//! R05 Pass 02: actual typed societies with a trusted offline verifier.
use camel_audio_runtime::{
    kernel::{
        project::{Claim, PassState, ProjectConfig, ProjectPass, ProjectStore},
        project_progress::{PassOutcome, ProjectPlan, ProjectRun},
        society::{Flow, Registry, SocietyRunner, SocietyStore, Verifier, Verifiers},
        KernelResult, ProjectId,
    },
    language::{CompiledProgram, Host},
};
use serde_json::{json, Value as Json};
use std::{path::Path, sync::Arc};

// This tests durable correctness rather than filesystem throughput. Hosted
// Windows workers can stall while flushing independent SQLite journals.
// Keep the test deadline finite and below the project lease; production
// timeout, lease and verification policies remain unchanged.
const FIXTURE_WALL_MS: u64 = 120_000;
const FIXTURE_LEASE_MS: u64 = 300_000;

struct Exact(i64);
impl Verifier for Exact {
    fn verify(&self, value: &Json) -> KernelResult<bool> {
        Ok(value.as_i64() == Some(self.0))
    }
}

fn template(increase: bool) -> (CompiledProgram, Registry) {
    let source = if increase {
        "workflow int Advance(int previous) { return previous + 1; }
         workflow int Review(int candidate) { return candidate; }"
    } else {
        "workflow int Advance(int previous) { return previous; }
         workflow int Review(int candidate) { return candidate; }"
    };
    let program = CompiledProgram::from_source("progress.camel", source).unwrap();
    let small = json!({"steps":500,"tasks":2,"tool_calls":4,"tokens":128});
    let flow: Flow = serde_json::from_value(json!({
        "version":1,"name":"increment","supervisor":"root",
        "members":[
            {"id":"root","role":"supervisor","parent":null,"agent":null,"capabilities":[],
             "budget":{"steps":1500,"tasks":6,"tool_calls":12,"tokens":384}},
            {"id":"worker","role":"worker","parent":"root","agent":null,"capabilities":[],
             "budget":small}
        ],
        "tasks":[
            {"id":"advance","member":"worker","entry":"Advance","depends_on":[],
             "inputs":[{"kind":"literal","value":0}],"budget":small,"checks":[],
             "repair_entry":null,"max_repairs":0},
            {"id":"review","member":"root","entry":"Review","depends_on":["advance"],
             "inputs":[{"kind":"from_task","task":"advance"}],"budget":small,"checks":[],
             "repair_entry":null,"max_repairs":0}
        ],
        "parallelism":1,"max_fan_out":2,"max_actions":6,"max_rejections":0,
        "wall_timeout_ms":FIXTURE_WALL_MS,
        "publication":{"source_task":"advance","supervisor_task":"review",
         "evidence_tasks":["review"],"checks":[
            {"task":"advance","check":{"id":"verified","predicate":{"kind":"external","verifier":"exact"}}}
         ]}
    }))
    .unwrap();
    let registry = Registry::compile(&program, flow).unwrap();
    (program, registry)
}

fn provision(path: &Path, registry: &Registry) -> ProjectId {
    let store = ProjectStore::open(path).unwrap();
    let project = store
        .create(&ProjectConfig {
            name: "compounding fixture".into(),
            schedule: None,
            max_passes: 3,
        })
        .unwrap();
    store
        .configure_progress(
            &project.id,
            &ProjectPlan {
                objective: "Increase verified integer".into(),
                template_registry_id: registry.id.clone(),
                metric_pointer: "".into(),
                baseline: 0,
                minimum_gain: 1,
                handoff_pointer: "".into(),
                handoff_task: "advance".into(),
                handoff_input: 0,
            },
        )
        .unwrap();
    project.id
}

fn claim(store: &ProjectStore, project: &ProjectId, key: &str) -> ProjectPass {
    store.enqueue(project, key).unwrap();
    let Claim::Claimed { pass } = store.claim(project, FIXTURE_LEASE_MS).unwrap() else {
        panic!("expected claim");
    };
    pass
}

fn runner(
    path: &Path,
    program: CompiledProgram,
    registry: Registry,
    expected: i64,
) -> SocietyRunner {
    let mut verifiers = Verifiers::default();
    verifiers
        .register("exact", Arc::new(Exact(expected)))
        .unwrap();
    SocietyRunner::new(
        program,
        registry,
        Host::default(),
        SocietyStore::open(path).unwrap(),
    )
    .with_verifiers(verifiers)
}

fn completed(path: &Path, result: ProjectRun) -> PassOutcome {
    match result {
        ProjectRun::Completed { outcome } => outcome,
        ProjectRun::RecoveryRequired { society_id } => {
            let store = SocietyStore::open_inspection(path).unwrap();
            let report = store.report(&society_id);
            let events = store.events(&society_id, 0, 1000);
            panic!(
                "expected completed project pass; society {society_id}; report: {report:#?}; events: {events:#?}"
            );
        }
    }
}

#[test]
fn two_verified_passes_carry_checkpoint_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.sqlite");
    let (program, registry) = template(true);
    let id = provision(&path, &registry);
    let first = {
        let store = ProjectStore::open(&path).unwrap();
        let pass = claim(&store, &id, "first");
        let result = runner(&path, program.clone(), registry.clone(), 1)
            .run_project(&id, &pass.id)
            .unwrap();
        let outcome = completed(&path, result);
        assert_eq!(outcome.checkpoint_revision, Some(1));
        assert_eq!(outcome.metric, Some(1));
        assert_eq!(
            store.pass(&id, &pass.id).unwrap().state,
            PassState::Released
        );
        assert!(runner(&path, program.clone(), registry.clone(), 1)
            .run_project(&id, &pass.id)
            .is_err());
        outcome
    };
    let reopened = ProjectStore::open(&path).unwrap();
    let pass = claim(&reopened, &id, "second");
    let second = completed(
        &path,
        runner(&path, program, registry, 2)
            .run_project(&id, &pass.id)
            .unwrap(),
    );
    assert_eq!(second.checkpoint_revision, Some(2));
    assert_eq!(second.metric, Some(2));
    assert_ne!(first.society_id, second.society_id);
    let (checkpoint, artifact) = reopened.checkpoint_artifact(&id).unwrap().unwrap();
    assert_eq!(checkpoint, second);
    assert_eq!(artifact.value, json!(2));
    assert_eq!(
        reopened.pass_outcome(&id, &first.pass_id).unwrap(),
        Some(first)
    );
}

#[test]
fn verified_but_nonimproving_artifact_does_not_advance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.sqlite");
    let (program, registry) = template(false);
    let id = provision(&path, &registry);
    let store = ProjectStore::open(&path).unwrap();
    let pass = claim(&store, &id, "nonimproving");
    let outcome = completed(
        &path,
        runner(&path, program, registry, 0)
            .run_project(&id, &pass.id)
            .unwrap(),
    );
    assert_eq!(outcome.reason, "no_progress");
    assert_eq!(outcome.checkpoint_revision, None);
    assert!(store.latest_checkpoint(&id).unwrap().is_none());
}

#[test]
fn blocked_society_keeps_link_and_prevents_redispatch_or_manual_release() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.sqlite");
    let (program, registry) = template(true);
    let id = provision(&path, &registry);
    let store = ProjectStore::open(&path).unwrap();
    let pass = claim(&store, &id, "blocked");
    let result = runner(&path, program.clone(), registry.clone(), 99)
        .run_project(&id, &pass.id)
        .unwrap();
    let ProjectRun::RecoveryRequired { society_id } = result else {
        panic!("expected blocked society");
    };
    let report = SocietyStore::open_inspection(&path)
        .unwrap()
        .report(&society_id)
        .unwrap();
    assert_eq!(
        report.reason.as_deref(),
        Some("publication_verifier_rejected"),
        "{report:#?}"
    );
    assert!(report.publication_checks.iter().any(|check| !check.passed));
    assert_eq!(
        store.linked_society(&id, &pass.id).unwrap(),
        Some(society_id)
    );
    assert!(store.release(&id, &pass.id).is_err());
    assert!(runner(&path, program, registry, 1)
        .run_project(&id, &pass.id)
        .is_err());
    assert!(matches!(
        store.claim(&id, FIXTURE_LEASE_MS).unwrap(),
        Claim::Busy { .. }
    ));
    assert!(store.latest_checkpoint(&id).unwrap().is_none());
    assert_eq!(
        SocietyStore::open(&path).unwrap().list(10).unwrap().len(),
        1
    );
}
