//! R01 acceptance: real interpreter runs, independent SQLite writers and CLI restart.
use camel_audio_runtime::{
    kernel::{
        ArtifactKind, ErrorClass, EventData, Observation, RunRecord, RunService, RunState, Store,
    },
    language::{CompiledProgram, Engine, Host, Limits, Value},
};
use std::{collections::BTreeSet, path::Path, process::Command, sync::Arc, thread, time::Duration};

fn program(source: &str) -> CompiledProgram {
    CompiledProgram::from_source("fixture.camel", source).unwrap()
}

fn all_events(
    store: &Store,
    record: &RunRecord,
) -> Vec<camel_audio_runtime::kernel::EventEnvelope> {
    let mut events = Vec::new();
    let mut cursor = 0;
    loop {
        let page = store.events(&record.id, cursor, 17).unwrap();
        assert_eq!(page.run.id, record.id);
        let previous = cursor;
        cursor = page.next_sequence;
        events.extend(page.events);
        if page.complete || cursor == previous {
            break;
        }
    }
    assert_eq!(cursor, record.last_sequence);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.sequence, index as u64 + 1);
        assert_eq!(event.run_id, record.id);
        assert_eq!(event.version, 1);
    }
    events
}

#[test]
fn one_hundred_actual_workflows_survive_reopen_and_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kernel.sqlite");
    let backup = dir.path().join("backup.sqlite");
    let restored = dir.path().join("restored.sqlite");
    let compiled =
        program("workflow int Main(int value) { log(\"redacted fixture\"); return value * 2; }");
    let ids = {
        let service = RunService::open(&db).unwrap();
        let mut ids = BTreeSet::new();
        for index in 0..100 {
            let mut host = Host::default();
            let run = service.start(&mut host).unwrap();
            let id = run.id().clone();
            assert!(ids.insert(id.clone()));
            let engine = Engine::new(compiled.clone(), host);
            let result = run
                .execute(&engine, "Main", vec![Value::Int(index)], true)
                .unwrap()
                .unwrap();
            assert!(matches!(result.value, Value::Int(value) if value == index * 2));
            let record = service.store().inspect(&id).unwrap();
            assert_eq!(record.state, RunState::Succeeded);
            let events = all_events(service.store(), &record);
            assert!(matches!(
                events.first().unwrap().data,
                EventData::State {
                    from: None,
                    to: RunState::Created,
                    ..
                }
            ));
            assert!(matches!(
                events.last().unwrap().data,
                EventData::State {
                    to: RunState::Succeeded,
                    ..
                }
            ));
            assert!(events
                .iter()
                .any(|event| matches!(event.data, EventData::LogRedacted)));
            let artifacts = service.store().artifacts(&id).unwrap();
            assert_eq!(artifacts.len(), 1);
            assert!(artifacts[0].content_captured);
            assert_eq!(
                service
                    .store()
                    .export_artifact(&id, &artifacts[0].id)
                    .unwrap(),
                Some(serde_json::json!(index * 2))
            );
            assert!(!serde_json::to_string(&events)
                .unwrap()
                .contains("redacted fixture"));
        }
        service.store().backup(&backup).unwrap();
        assert!(service.store().backup(&backup).is_err());
        ids
    };
    let reopened = Store::open(&db).unwrap();
    let records = reopened.list(1000).unwrap();
    assert_eq!(records.len(), 100);
    assert_eq!(
        records
            .iter()
            .map(|run| run.id.clone())
            .collect::<BTreeSet<_>>(),
        ids
    );
    Store::restore(&backup, &restored).unwrap();
    let copy = Store::open(&restored).unwrap();
    assert_eq!(copy.list(1000).unwrap(), records);
    for record in records {
        assert_eq!(all_events(&reopened, &record), all_events(&copy, &record));
        assert_eq!(
            reopened.artifacts(&record.id).unwrap(),
            copy.artifacts(&record.id).unwrap()
        );
    }
    assert!(Store::restore(&backup, &restored).is_err());
}

#[test]
fn concurrent_connections_serialize_events_and_state_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("writers.sqlite");
    let store = Store::open(&path).unwrap();
    let id = store.create_run().unwrap().id;
    store.transition(&id, RunState::Running, None).unwrap();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let path = path.clone();
            let id = id.clone();
            thread::spawn(move || {
                let writer = Store::open(path).unwrap();
                for _ in 0..25 {
                    writer
                        .observe(&id, Observation::Data(EventData::LogRedacted))
                        .unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let races: Vec<_> = [RunState::Succeeded, RunState::Failed]
        .into_iter()
        .map(|state| {
            let path = path.clone();
            let id = id.clone();
            thread::spawn(move || {
                let writer = Store::open(path).unwrap();
                writer.transition(
                    &id,
                    state,
                    (state == RunState::Failed).then_some(ErrorClass::Execution),
                )
            })
        })
        .collect();
    let results: Vec<_> = races.into_iter().map(|race| race.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let record = store.inspect(&id).unwrap();
    assert!(record.state.terminal());
    assert_eq!(record.last_sequence, 203);
    assert_eq!(all_events(&store, &record).len(), 203);
    assert!(store
        .observe(&id, Observation::Data(EventData::LogRedacted))
        .is_err());
    assert!(store.transition(&id, RunState::Running, None).is_err());
}

#[test]
fn cancellation_is_a_persisted_cooperative_request_not_an_instant_terminal_claim() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancel.sqlite");
    let service = RunService::open(&path).unwrap();
    let mut host = Host::default();
    let signal = host.cancellation.clone();
    let run = service.start(&mut host).unwrap();
    let id = run.id().clone();
    let other_process = Store::open(&path).unwrap();
    assert_eq!(
        other_process.request_cancel(&id).unwrap().state,
        RunState::CancelRequested
    );
    assert_eq!(
        other_process.request_cancel(&id).unwrap().state,
        RunState::CancelRequested
    );
    for _ in 0..100 {
        if signal.is_cancelled() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(signal.is_cancelled());
    let engine = Engine::new(program("workflow void Main() { while (true) { } }"), host)
        .with_limits(Limits {
            steps: 100_000_000,
            deadline: Duration::from_secs(5),
            ..Limits::default()
        });
    assert!(run
        .execute(&engine, "Main", vec![], false)
        .unwrap()
        .is_err());
    assert_eq!(
        other_process.inspect(&id).unwrap().state,
        RunState::Cancelled
    );
}

#[test]
fn sensitive_messages_are_not_persisted_and_artifacts_are_run_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sensitive.sqlite");
    let service = RunService::open(&db).unwrap();
    let mut host = Host::default();
    let run = service.start(&mut host).unwrap();
    let id = run.id().clone();
    let secret = "FIXTURE-PRIVATE-PAYLOAD-93d8";
    let engine = Engine::new(
        program(&format!(
            "workflow string Main() {{ log(\"{secret}\"); return \"{secret}\"; }}"
        )),
        host,
    );
    run.execute(&engine, "Main", vec![], false)
        .unwrap()
        .unwrap();
    let store = service.store();
    let artifacts = store.artifacts(&id).unwrap();
    assert_eq!(artifacts[0].kind, ArtifactKind::Result);
    assert!(!artifacts[0].content_captured);
    assert_eq!(store.export_artifact(&id, &artifacts[0].id).unwrap(), None);
    let other = store.create_run().unwrap().id;
    assert_eq!(
        store
            .export_artifact(&other, &artifacts[0].id)
            .unwrap_err()
            .class,
        ErrorClass::NotFound
    );
    assert!(
        !serde_json::to_string(&all_events(store, &store.inspect(&id).unwrap()))
            .unwrap()
            .contains(secret)
    );
    drop(engine);
    drop(service);
    let data = std::fs::read(&db).unwrap();
    assert!(!data
        .windows(secret.len())
        .any(|window| window == secret.as_bytes()));
}

#[test]
fn checkpoint_and_task_operations_are_recorded_without_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let service = RunService::open(dir.path().join("task.sqlite")).unwrap();
    let mut host = Host::default();
    let run = service.start(&mut host).unwrap();
    let id = run.id().clone();
    // Checkpoints reject unsupported Task values in lexical scopes; scope the
    // task explicitly in a block, retaining only its serializable result.
    let compiled = program("int Twice(int n) { return n * 2; } workflow int Main() { int answer = 0; { Task<int> pending = spawn Twice(4); answer = await pending; } checkpoint(\"stable\"); return answer; }");
    let engine =
        Engine::new(compiled, host).with_checkpoint_file(dir.path().join("checkpoint.json"));
    let result = run
        .execute(&engine, "Main", vec![], false)
        .unwrap()
        .unwrap();
    assert!(matches!(result.value, Value::Int(8)));
    let record = service.store().inspect(&id).unwrap();
    let events = all_events(service.store(), &record);
    assert!(events.iter().any(|event| matches!(
        event.data,
        EventData::OperationStarted {
            kind: camel_audio_runtime::kernel::OperationKind::Task,
            ..
        }
    )));
    assert!(events
        .iter()
        .any(|event| matches!(event.data, EventData::Checkpoint { .. })));
    assert!(service
        .store()
        .artifacts(&id)
        .unwrap()
        .iter()
        .any(|artifact| artifact.kind == ArtifactKind::Checkpoint && !artifact.content_captured));
}

#[test]
fn observer_api_is_preserved_and_model_provider_not_required() {
    let dir = tempfile::tempdir().unwrap();
    let service = RunService::open(dir.path().join("observer.sqlite")).unwrap();
    let observed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = observed.clone();
    let mut host = Host {
        observer: Some(Arc::new(move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })),
        ..Host::default()
    };
    let run = service.start(&mut host).unwrap();
    let engine = Engine::new(program("workflow int Main() { return 7; }"), host);
    assert!(run.execute(&engine, "Main", vec![], false).unwrap().is_ok());
    assert!(observed.load(std::sync::atomic::Ordering::Relaxed) > 0);
}

fn cli(args: &[&str], cwd: &Path) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_camel"))
        .args(args)
        .current_dir(cwd)
        .env_remove("CAMEL_KERNEL_DB")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn actual_cli_reopens_run_and_exports_artifact() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("offline.camel"),
        "workflow int Main() { return 91; }",
    )
    .unwrap();
    let output = cli(
        &[
            "run",
            "offline.camel",
            "--kernel-db",
            "runs.sqlite",
            "--capture-result",
            "--json",
        ],
        dir.path(),
    );
    assert_eq!(output["value"], 91);
    let runs = cli(&["runs", "runs.sqlite", "list"], dir.path());
    let id = runs[0]["id"].as_str().unwrap();
    let report = cli(&["runs", "runs.sqlite", "inspect", id], dir.path());
    assert_eq!(report["run"]["state"], "succeeded");
    let events = cli(&["runs", "runs.sqlite", "events", id], dir.path());
    assert_eq!(events["complete"], true);
    let artifacts = cli(&["runs", "runs.sqlite", "artifacts", id], dir.path());
    let artifact = artifacts[0]["id"].as_str().unwrap();
    assert_eq!(
        cli(&["runs", "runs.sqlite", "export", id, artifact], dir.path()),
        91
    );
}

#[test]
fn mock_agent_and_tool_effects_have_scoped_durable_identities() {
    use camel_audio_runtime::language::{Capability, ModelProvider, ProviderCapabilities};
    struct Fixture;
    impl ModelProvider for Fixture {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                tool_calls: true,
                structured_output: true,
                token_usage: true,
            }
        }
        fn complete(&self, _request: serde_json::Value) -> Result<serde_json::Value, String> {
            Ok(
                serde_json::json!({"role":"assistant","content":"fixture-secret-answer","usage":{"total_tokens":7}}),
            )
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let service = RunService::open(dir.path().join("effects.sqlite")).unwrap();
    let mut host = Host {
        provider: Some(Arc::new(Fixture)),
        approved_capabilities: Some([Capability::Model].into_iter().collect()),
        ..Host::default()
    };
    let run = service.start(&mut host).unwrap();
    let id = run.id().clone();
    let engine = Engine::new(
        program(
            r#"agent A { model = "fixture-secret-model"; } tool int Count(string text) { handler = "text.length"; } workflow string Main() { int count = Count("fixture-secret-input"); return A.run($"count {count}").text; }"#,
        ),
        host,
    );
    let result = run
        .execute(&engine, "Main", vec![], false)
        .unwrap()
        .unwrap();
    assert!(matches!(result.value, Value::String(value) if value == "fixture-secret-answer"));
    let store = service.store();
    let events = all_events(store, &store.inspect(&id).unwrap());
    for kind in [
        camel_audio_runtime::kernel::OperationKind::Agent,
        camel_audio_runtime::kernel::OperationKind::Model,
        camel_audio_runtime::kernel::OperationKind::Tool,
    ] {
        assert!(events.iter().any(|event| matches!(event.data, EventData::OperationStarted { kind: actual, .. } if actual == kind)));
    }
    let budget = store.budget(&id).unwrap().unwrap();
    assert_eq!(budget.tokens_used, 7);
    assert_eq!(budget.tool_calls_used, 1);
    assert!(!serde_json::to_string(&events)
        .unwrap()
        .contains("fixture-secret"));
}
