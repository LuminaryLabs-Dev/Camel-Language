//! R02 native fault injection: kill a real process at named transaction boundaries.
use camel_audio_runtime::{
    kernel::{
        durable::{
            digest, Charge, DurablePolicy, DurableSession, DurableSpec, DurableStore, Finish,
            JobStatus, Reconciliation, DURABLE_VERSION,
        },
        ErrorClass, JobId, KernelResult, RunState,
    },
    language::{
        Capability, CompiledProgram, Engine, Error, ExecutionEvent, Host, ModelProvider,
        ProviderCapabilities,
    },
};
use serde_json::{json, Value as Json};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

fn policy() -> DurablePolicy {
    DurablePolicy {
        lease_ms: 700,
        max_attempts: 5,
        retry_delay_ms: 0,
        wall_timeout_ms: 120_000,
    }
}

// Real process-kill tests perform synchronous filesystem/SQLite flushes.
// Give the live worker enough lease headroom on loaded Windows runners;
// recovery still waits for the actual persisted lease to expire after kill.
fn crash_policy() -> DurablePolicy {
    DurablePolicy {
        lease_ms: 8_000,
        ..policy()
    }
}

fn crash_spec() -> DurableSpec {
    DurableSpec {
        policy: crash_policy(),
        ..fixture_spec()
    }
}

fn fixture_spec() -> DurableSpec {
    DurableSpec {
        version: DURABLE_VERSION,
        source_digest: digest(b"four-segment-workflow"),
        invocation_digest: digest(b"fixture-input"),
        configuration_digest: digest(b"fixture-config"),
        steps: 100,
        tasks: 20,
        tool_calls: 20,
        tokens: 100,
        policy: policy(),
    }
}

fn append_effect(path: &Path, text: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{text}").unwrap();
    file.sync_all().unwrap();
}

fn hold(root: &Path) -> ! {
    fs::write(root.join("kill-ready"), b"ready").unwrap();
    loop {
        thread::sleep(Duration::from_secs(1));
    }
}

fn boundary(
    session: &DurableSession,
    root: &Path,
    target: Option<(u64, u8)>,
    segment: u64,
    phase: u8,
) {
    if target == Some((segment, phase)) {
        session.renew().unwrap();
        hold(root);
    }
}

// Keep the fixture's real lease alive while it executes, just as the
// interpreter's heartbeat does. Never renew from the parent after a kill.
struct FixtureHeartbeat {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<KernelResult<()>>>,
}

impl FixtureHeartbeat {
    fn start(session: &DurableSession) -> Self {
        session.renew().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let session = session.clone();
        let worker = thread::spawn(move || {
            while !signal.load(Ordering::Acquire) {
                session.renew()?;
                thread::park_timeout(Duration::from_millis(250));
            }
            Ok(())
        });
        Self {
            stop,
            worker: Some(worker),
        }
    }

    fn stop(&mut self) -> KernelResult<()> {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            worker.join().expect("fixture heartbeat panicked")?;
        }
        Ok(())
    }
}

impl Drop for FixtureHeartbeat {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn execute_segments(session: &DurableSession, root: &Path, target: Option<(u64, u8)>) {
    let mut heartbeat = FixtureHeartbeat::start(session);
    let start = session.record().unwrap().segment;
    if start != 0 {
        assert_eq!(
            session.checkpoint().unwrap().unwrap(),
            json!({"next":start})
        );
    }
    for segment in start..4 {
        session.renew().unwrap();
        session.charge(Charge::Step).unwrap();
        boundary(session, root, target, segment, 0);
        let pure = session
            .exchange(
                segment,
                "0",
                "clock",
                &json!({"segment":segment}),
                true,
                |_| {
                    boundary(session, root, target, segment, 1);
                    let value = json!(segment * 10 + 1);
                    boundary(session, root, target, segment, 2);
                    Ok(value)
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(pure, json!(segment * 10 + 1));
        boundary(session, root, target, segment, 3);
        let external = session
            .exchange(
                segment,
                "1",
                "tool",
                &json!({"segment":segment}),
                false,
                |_| {
                    boundary(session, root, target, segment, 4);
                    append_effect(&root.join("external.txt"), &segment.to_string());
                    boundary(session, root, target, segment, 5);
                    Ok(json!(segment * 10 + 2))
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(external, json!(segment * 10 + 2));
        boundary(session, root, target, segment, 6);
        session
            .commit_checkpoint(segment + 1, &json!({"next":segment+1}), None)
            .unwrap();
        boundary(session, root, target, segment, 7);
    }
    // Stop before the terminal transaction: no heartbeat should renew a
    // completed job, and a heartbeat failure must fail the fixture.
    heartbeat.stop().unwrap();
    assert_eq!(
        session
            .finish(Finish::Success(json!({"answer": 42})))
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    if target == Some((4, 0)) {
        hold(root);
    }
}

// These child tests normally no-op. The parent selects one explicit fixture
// and kills the executable, not a simulated exception or dropped connection.
#[test]
fn crash_fixture_child() {
    let Some(root) = std::env::var_os("CAMEL_R02_FIXTURE_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let id: JobId = std::env::var("CAMEL_R02_FIXTURE_JOB")
        .unwrap()
        .parse()
        .unwrap();
    let segment = std::env::var("CAMEL_R02_FIXTURE_SEGMENT")
        .unwrap()
        .parse()
        .unwrap();
    let phase = std::env::var("CAMEL_R02_FIXTURE_PHASE")
        .unwrap()
        .parse()
        .unwrap();
    let store = DurableStore::open(root.join("jobs.sqlite")).unwrap();
    let session = store.claim(&id, &crash_spec()).unwrap();
    execute_segments(&session, &root, Some((segment, phase)));
    panic!("fault boundary was not reached");
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn kill_at_marker(root: &Path, id: &JobId, child_test: &str, target: Option<(u64, u8)>) {
    let log = fs::File::create(root.join("child.log")).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", child_test, "--nocapture"])
        .env("CAMEL_R02_FIXTURE_ROOT", root)
        .env("CAMEL_R02_FIXTURE_JOB", id.as_str())
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log));
    if let Some((segment, phase)) = target {
        command
            .env("CAMEL_R02_FIXTURE_SEGMENT", segment.to_string())
            .env("CAMEL_R02_FIXTURE_PHASE", phase.to_string());
    }
    let mut child = OwnedChild(command.spawn().unwrap());
    let start = Instant::now();
    while !root.join("kill-ready").exists() {
        if let Some(status) = child.0.try_wait().unwrap() {
            panic!(
                "fixture exited before boundary ({status}): {}",
                fs::read_to_string(root.join("child.log")).unwrap_or_default()
            );
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "fixture never reached boundary: {}",
            fs::read_to_string(root.join("child.log")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(10));
    }
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
}

fn recover_expired(store: &DurableStore, id: &JobId) -> JobStatus {
    let start = Instant::now();
    let timeout = Duration::from_millis(store.inspect(id).unwrap().spec.policy.lease_ms)
        + Duration::from_secs(15);
    loop {
        let job = store.recover(id).unwrap();
        if job.status != JobStatus::Running {
            return job.status;
        }
        assert!(
            start.elapsed() < timeout,
            "lease failed to expire"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn run_crash_case(segment: u64, phase: u8) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let store = DurableStore::open(path.join("jobs.sqlite")).unwrap();
    let spec = crash_spec();
    let id = store.enqueue(&spec).unwrap().id;
    kill_at_marker(path, &id, "crash_fixture_child", Some((segment, phase)));
    let committed = store
        .effects(&id)
        .unwrap()
        .into_iter()
        .filter(|effect| effect.state == "confirmed")
        .collect::<Vec<_>>();
    let status = recover_expired(&store, &id);
    if segment == 4 {
        assert_eq!(status, JobStatus::Succeeded);
        assert!(store.claim(&id, &spec).is_err());
    } else {
        if phase == 4 || phase == 5 {
            assert_eq!(status, JobStatus::Blocked);
            assert!(store.claim(&id, &spec).is_err());
            let key = format!("{segment}/1");
            assert!(store
                .reconcile(&id, &key, Reconciliation::NotExecuted, false)
                .is_err());
            let lines = fs::read_to_string(path.join("external.txt")).unwrap_or_default();
            let executed = lines.lines().any(|line| line == segment.to_string());
            assert_eq!(executed, phase == 5);
            let resolution = if executed {
                Reconciliation::Completed(json!(segment * 10 + 2))
            } else {
                Reconciliation::NotExecuted
            };
            assert_eq!(
                store.reconcile(&id, &key, resolution, true).unwrap().status,
                JobStatus::Queued
            );
        } else {
            assert_eq!(status, JobStatus::Queued);
        }
        let session = store.claim(&id, &spec).unwrap();
        execute_segments(&session, path, None);
    }
    assert_eq!(store.result(&id).unwrap(), json!({"answer":42}));
    let final_record = store.inspect(&id).unwrap();
    assert_eq!(final_record.segment, 4);
    let final_effects = store.effects(&id).unwrap();
    assert_eq!(final_effects.len(), 8);
    assert!(final_effects
        .iter()
        .all(|effect| effect.state == "confirmed"));
    for prior in committed {
        let final_effect = final_effects
            .iter()
            .find(|effect| effect.key == prior.key)
            .unwrap();
        assert_eq!(final_effect.receipt_digest, prior.receipt_digest);
        assert_eq!(final_effect.owner_generation, prior.owner_generation);
    }
    let ledger = fs::read_to_string(path.join("external.txt")).unwrap();
    assert_eq!(ledger.lines().collect::<Vec<_>>(), vec!["0", "1", "2", "3"]);
    let events = store.events(&id, 0, 1000).unwrap();
    assert_eq!(events.len() as u64, final_record.last_sequence);
    assert!(events
        .iter()
        .enumerate()
        .all(|(i, event)| event.sequence == i as u64 + 1));
    println!("PASS real kill/restart boundary segment={segment} phase={phase}");
}

// 33 separate executable kills across four committed segments and the final
// result commit. Four independent groups keep test duration manageable.
#[test]
fn crash_recovery_33_native_process_boundaries() {
    thread::scope(|scope| {
        for segment in 0..4 {
            scope.spawn(move || {
                for phase in 0..8 {
                    run_crash_case(segment, phase);
                }
            });
        }
    });
    run_crash_case(4, 0);
}

const MULTI_AGENT: &str = r#"
tool int Once(string label) { handler = "fixture.once"; }
agent Alpha { model = "mock"; }
agent Beta { model = "mock"; }
workflow int Main() {
    int first = Once("before");
    checkpoint("before_agents");
    Task<AgentResult> a = spawn Alpha.run("alpha");
    Task<AgentResult> b = spawn Beta.run("beta");
    AgentResult x = await a;
    AgentResult y = await b;
    return first + len(x.text) + len(y.text);
}
"#;

struct Provider {
    root: PathBuf,
    forbid: bool,
}
impl ModelProvider for Provider {
    fn durable_identity(&self) -> Option<String> {
        Some("fixture-provider-v1".into())
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            tool_calls: true,
            structured_output: true,
            token_usage: true,
        }
    }
    fn complete(&self, request: Json) -> Result<Json, String> {
        if self.forbid {
            return Err("confirmed model must not dispatch again".into());
        }
        let text = request["messages"][1]["content"]
            .as_str()
            .unwrap_or_default();
        let answer = if text.contains("alpha") {
            "alpha"
        } else {
            "beta"
        };
        append_effect(&self.root.join("models.txt"), answer);
        Ok(json!({"role":"assistant","content":answer,"usage":{"total_tokens":7}}))
    }
}
fn multi_engine(root: &Path, crashing: bool, forbid: bool) -> Engine {
    let mut host = Host {
        provider: Some(Arc::new(Provider {
            root: root.to_path_buf(),
            forbid,
        })),
        approved_capabilities: Some(
            [Capability::Model, Capability::FileWrite]
                .into_iter()
                .collect(),
        ),
        ..Host::default()
    };
    let output = root.join("once.txt");
    host.tools
        .register("fixture.once", Capability::FileWrite, move |_, _, site| {
            if forbid {
                return Err(Error::at(site, "confirmed tool must not dispatch again"));
            }
            append_effect(&output, "once");
            Ok(camel_audio_runtime::language::Value::Int(7))
        })
        .unwrap();
    if crashing {
        let root = root.to_path_buf();
        let operations = Mutex::new(HashSet::new());
        let count = AtomicUsize::new(0);
        host.observer = Some(Arc::new(move |event| match event {
            ExecutionEvent::Started { id, kind, .. } if kind == "model" => {
                operations.lock().unwrap().insert(id);
            }
            ExecutionEvent::Finished {
                id, success: true, ..
            } => {
                let model = operations.lock().unwrap().remove(&id);
                if model && count.fetch_add(1, Ordering::AcqRel) == 1 {
                    hold(&root);
                }
            }
            _ => {}
        }));
    }
    Engine::new(
        CompiledProgram::load(root.join("multi.camel")).unwrap(),
        host,
    )
}

#[test]
fn multi_agent_child() {
    let Some(root) = std::env::var_os("CAMEL_R02_FIXTURE_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let id: JobId = std::env::var("CAMEL_R02_FIXTURE_JOB")
        .unwrap()
        .parse()
        .unwrap();
    let store = DurableStore::open(root.join("jobs.sqlite")).unwrap();
    let outcome = multi_engine(&root, true, false).run_durable(
        &store,
        &id,
        "Main",
        vec![],
        crash_policy(),
        None,
    );
    panic!(
        "multi-agent fixture finished before requested kill: {}",
        outcome.err().map(|e| e.to_string()).unwrap_or_default()
    );
}

#[test]
fn real_multi_agent_process_restart_reuses_confirmed_model_and_tool_effects() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("multi.camel"), MULTI_AGENT).unwrap();
    let store = DurableStore::open(root.join("jobs.sqlite")).unwrap();
    let spec = multi_engine(root, false, false)
        .durable_spec("Main", &[], crash_policy())
        .unwrap();
    let id = store.enqueue(&spec).unwrap().id;
    kill_at_marker(root, &id, "multi_agent_child", None);
    let before = store.inspect(&id).unwrap();
    let attempt = before.attempt_run_id.unwrap();
    assert_eq!(before.tokens_used, 14);
    assert!(before.checkpoint_digest.is_some());
    assert_eq!(recover_expired(&store, &id), JobStatus::Queued);
    assert_eq!(
        store.store().inspect(&attempt).unwrap().state,
        RunState::Interrupted
    );
    let confirmed = store.effects(&id).unwrap();
    assert_eq!(confirmed.len(), 3);
    let outcome = multi_engine(root, false, true)
        .run_durable(&store, &id, "Main", vec![], crash_policy(), None)
        .unwrap();
    assert_eq!(outcome.job.status, JobStatus::Succeeded);
    assert_eq!(store.result(&id).unwrap()["value"], 16);
    assert_eq!(outcome.job.tokens_used, 14);
    assert_eq!(outcome.job.tools_used, 1);
    assert_eq!(
        fs::read_to_string(root.join("once.txt"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["once"]
    );
    let raw = fs::read_to_string(root.join("models.txt")).unwrap();
    let mut models = raw.lines().collect::<Vec<_>>();
    models.sort_unstable();
    assert_eq!(models, vec!["alpha", "beta"]);
    assert_eq!(store.effects(&id).unwrap(), confirmed);
}

#[test]
fn reordered_parallel_receipts_are_identity_based_and_source_drift_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = DurableStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let spec = fixture_spec();
    let id = store.enqueue(&spec).unwrap().id;
    let first = store.claim(&id, &spec).unwrap();
    for (key, value) in [("0/0", 1), ("1/0", 2)] {
        assert_eq!(
            first
                .exchange(0, key, "tool", &json!(value), false, |_| Ok(json!(value)))
                .unwrap()
                .unwrap(),
            json!(value)
        );
    }
    let old = store.effects(&id).unwrap();
    assert_eq!(recover_expired(&store, &id), JobStatus::Queued);
    let mut drift = spec.clone();
    drift.source_digest = digest(b"changed-source");
    assert_eq!(
        store.claim(&id, &drift).err().unwrap().class,
        ErrorClass::Conflict
    );
    let resumed = store.claim(&id, &spec).unwrap();
    assert!(first.charge(Charge::Step).is_err());
    assert!(first.renew().is_err());
    for (key, value) in [("1/0", 2), ("0/0", 1)] {
        assert_eq!(
            resumed
                .exchange(0, key, "tool", &json!(value), false, |_| panic!(
                    "receipt must replay"
                ))
                .unwrap()
                .unwrap(),
            json!(value)
        );
    }
    assert!(resumed
        .exchange(0, "0/0", "tool", &json!(99), false, |_| panic!(
            "drift must not dispatch"
        ))
        .is_err());
    assert_eq!(
        resumed.finish(Finish::Success(json!(3))).unwrap().status,
        JobStatus::Succeeded
    );
    assert_eq!(store.effects(&id).unwrap(), old);
}

#[test]
fn cancellation_deadline_retry_and_physical_budgets_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = DurableStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let mut spec = fixture_spec();
    spec.policy.max_attempts = 2;
    spec.steps = 2;
    let id = store.enqueue(&spec).unwrap().id;
    let first = store.claim(&id, &spec).unwrap();
    first.charge(Charge::Step).unwrap();
    assert_eq!(recover_expired(&store, &id), JobStatus::Queued);
    let second = store.claim(&id, &spec).unwrap();
    second.charge(Charge::Step).unwrap();
    assert_eq!(
        second.charge(Charge::Step).unwrap_err().class,
        ErrorClass::Budget
    );
    assert_eq!(recover_expired(&store, &id), JobStatus::Failed);
    assert!(store.claim(&id, &spec).is_err());
    let id = store.enqueue(&fixture_spec()).unwrap().id;
    let active = store.claim(&id, &fixture_spec()).unwrap();
    assert!(store.request_cancel(&id).unwrap().cancel_requested);
    assert_eq!(
        active.charge(Charge::Task).unwrap_err().class,
        ErrorClass::Cancelled
    );
    assert_eq!(recover_expired(&store, &id), JobStatus::Cancelled);
    let mut deadline = fixture_spec();
    deadline.policy.wall_timeout_ms = 200;
    deadline.policy.lease_ms = 3000;
    let id = store.enqueue(&deadline).unwrap().id;
    let active = store.claim(&id, &deadline).unwrap();
    thread::sleep(Duration::from_millis(250));
    assert_eq!(
        active.charge(Charge::Step).unwrap_err().class,
        ErrorClass::Deadline
    );
    assert_eq!(
        active.finish(Finish::Success(json!(42))).unwrap().status,
        JobStatus::Failed
    );
}

#[test]
fn snapshot_is_inspectable_but_cannot_create_a_second_dispatch_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let store = DurableStore::open(dir.path().join("jobs.sqlite")).unwrap();
    let spec = fixture_spec();
    let id = store.enqueue(&spec).unwrap().id;
    let backup = dir.path().join("backup.sqlite");
    store.store().backup(&backup).unwrap();
    let copy = DurableStore::open(&backup).unwrap();
    assert_eq!(copy.inspect(&id).unwrap().status, JobStatus::Queued);
    assert!(copy.claim(&id, &spec).is_err());
    assert!(copy.enqueue(&spec).is_err());
    assert!(store.claim(&id, &spec).is_ok());
}

fn cli(root: &Path, args: &[&str]) -> Json {
    let output = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root)
        .args(args)
        .env_remove("CAMEL_KERNEL_DB")
        .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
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
fn cli_suspend_resume_and_result_inspection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("wait.camel"),
        "workflow int Main() { int n=7; checkpoint(\"wait\"); return n*6; }",
    )
    .unwrap();
    let suspended = cli(
        root,
        &[
            "run",
            "wait.camel",
            "--durable",
            "--kernel-db",
            "jobs.sqlite",
            "--suspend-ms",
            "0",
            "--json",
        ],
    );
    assert_eq!(suspended["status"], "suspended");
    let id = suspended["id"].as_str().unwrap();
    let result = cli(
        root,
        &[
            "run",
            "wait.camel",
            "--kernel-db",
            "jobs.sqlite",
            "--resume-job",
            id,
            "--json",
        ],
    );
    assert_eq!(result["value"], 42);
    assert_eq!(
        cli(root, &["jobs", "jobs.sqlite", "result", id])["value"],
        42
    );
    assert_eq!(
        cli(root, &["jobs", "jobs.sqlite", "inspect", id])["generation"],
        2
    );
}
