use camel_studio::{
    runner::{Runner, Update},
    worker::Message,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn real_worker_executes_offline_and_reports_source_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.camel");
    std::fs::write(
        &path,
        "workflow int Main(int count = 6) { log(\"working\"); return count * 2; }",
    )
    .unwrap();
    let mut runner = Runner::start(
        Path::new(env!("CARGO_BIN_EXE_camel-studio")),
        &path,
        "Main",
        &["7".into()],
        "http://localhost:1234",
        &Default::default(),
        &[],
    )
    .unwrap();
    let (messages, success) = drain(&mut runner);
    assert!(success);
    assert!(messages
        .iter()
        .any(|u| matches!(u,Update::Message(Message::Result{value}) if value==14)));
    assert!(messages
        .iter()
        .any(|u| matches!(u, Update::Message(Message::Event { .. }))));
    std::fs::write(
        &path,
        "workflow void Main() { throw \"expected failure\"; }",
    )
    .unwrap();
    let mut runner = Runner::start(
        Path::new(env!("CARGO_BIN_EXE_camel-studio")),
        &path,
        "Main",
        &[],
        "http://localhost:1234",
        &Default::default(),
        &[],
    )
    .unwrap();
    let (messages, success) = drain(&mut runner);
    assert!(!success);
    assert!(messages.iter().any(|u|matches!(u,Update::Message(Message::Diagnostic{error}) if error.message.contains("expected failure")&&error.site.line==1)));
}

#[test]
fn worker_rejects_model_calls_without_this_runs_approval() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approval.camel");
    std::fs::write(
        &path,
        "agent A{model=\"local\";} workflow Main(){Agent a=A; await a.run(\"prompt\");}",
    )
    .unwrap();
    let mut runner = Runner::start(
        Path::new(env!("CARGO_BIN_EXE_camel-studio")),
        &path,
        "Main",
        &[],
        "http://127.0.0.1:1",
        &Default::default(),
        &[],
    )
    .unwrap();
    let (messages, success) = drain(&mut runner);
    assert!(!success);
    assert!(messages.iter().any(|update| matches!(
        update,
        Update::Message(Message::Diagnostic { error })
            if error.message.contains("approval required for capability 'model'")
    )));
}
#[test]
fn stop_is_repeat_safe_and_reaps_only_the_owned_worker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.camel");
    std::fs::write(
        &path,
        "workflow void Main() { while (true) { log(\"busy\"); } }",
    )
    .unwrap();
    let mut runner = Runner::start(
        Path::new(env!("CARGO_BIN_EXE_camel-studio")),
        &path,
        "Main",
        &[],
        "http://localhost:1234",
        &Default::default(),
        &[],
    )
    .unwrap();
    runner.stop().unwrap();
    runner.stop().unwrap();
    assert!(runner.stopped);
    assert!(!drain(&mut runner).1);
}

#[test]
fn parallel_agent_workflow_round_trips_through_worker_and_http_adapter() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let start = Instant::now();
        let mut requests = Vec::new();
        while requests.len() < 2 {
            let (mut socket, _) = match listener.accept() {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        start.elapsed() < Duration::from_secs(10),
                        "missing agent request"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            // Windows may inherit nonblocking mode from the listener.
            socket.set_nonblocking(false).unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            let body = loop {
                let n = socket.read(&mut chunk).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&chunk[..n]);
                assert!(bytes.len() < 65536);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..end]);
                    assert!(header.starts_with("POST /v1/chat/completions HTTP/1.1"));
                    let length = header
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|n| n.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    if bytes.len() >= end + 4 + length {
                        break serde_json::from_slice::<serde_json::Value>(
                            &bytes[end + 4..end + 4 + length],
                        )
                        .unwrap();
                    }
                }
            };
            requests.push(body);
            let response=serde_json::json!({"choices":[{"message":{"role":"assistant","content":"{\"observations\":[\"Security approval pending\"],\"uncertainties\":[\"Release date unconfirmed\"]}"}}],"usage":{"total_tokens":8}}).to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).unwrap();
        }
        requests
    });
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("Camel/examples/orchestration.camel");
    let mut runner = Runner::start(
        Path::new(env!("CARGO_BIN_EXE_camel-studio")),
        &source,
        "Main",
        &[],
        &endpoint,
        &Default::default(),
        &["model".into()],
    )
    .unwrap();
    let (messages, success) = drain(&mut runner);
    assert!(success);
    let agents=messages.iter().filter(|u|matches!(u,Update::Message(Message::Event{data:camel_audio_runtime::language::ExecutionEvent::Started{kind,..}}) if kind=="agent")).count();
    assert_eq!(agents, 2);
    assert!(messages.iter().any(|u|matches!(u,Update::Message(Message::Result{value}) if value["decisions"]["observations"][0]=="Security approval pending"&&value["risks"]["uncertainties"][0]=="Release date unconfirmed")));
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("launch readiness")));
}
fn drain(runner: &mut Runner) -> (Vec<Update>, bool) {
    let start = Instant::now();
    let mut messages = Vec::new();
    loop {
        let (batch, done) = runner.poll().unwrap();
        messages.extend(batch);
        if let Some(success) = done {
            return (messages, success);
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "worker did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn real_worker_and_cli_share_persistent_kernel_events() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tracked.camel");
    let database = dir.path().join("runs.sqlite");
    let cancel = dir.path().join("cancel.flag");
    std::fs::write(&source, "workflow int Main() { return 123; }").unwrap();
    std::fs::write(&cancel, "0").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_camel-studio"))
        .arg("--worker")
        .arg(&source)
        .args(["Main", "[]"])
        .arg(&cancel)
        .args(["{}", "[]", "{}"])
        .env("CAMEL_KERNEL_DB", &database)
        .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let messages: Vec<Message> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(messages
        .iter()
        .any(|message| matches!(message, Message::Result { value } if value == 123)));
    let store = camel_audio_runtime::kernel::Store::open(&database).unwrap();
    let records = store.list(10).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].state,
        camel_audio_runtime::kernel::RunState::Succeeded
    );
    let events = store.events(&records[0].id, 0, 100).unwrap();
    assert!(events.complete);
    assert!(messages.iter().any(|message| matches!(message, Message::Event { data: camel_audio_runtime::language::ExecutionEvent::Log { text } } if text.contains(records[0].id.as_str()))));
    assert!(!store.artifacts(&records[0].id).unwrap()[0].content_captured);
}

#[test]
fn studio_worker_suspends_and_resumes_the_shared_durable_job() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("durable.camel");
    let db = dir.path().join("jobs.sqlite");
    let cancel = dir.path().join("cancel.flag");
    std::fs::write(
        &source,
        "workflow int Main() { int n=21; checkpoint(\"saved\"); return n*2; }",
    )
    .unwrap();
    std::fs::write(&cancel, "0").unwrap();
    let worker = |options: serde_json::Value| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_camel-studio"))
            .arg("--worker")
            .arg(&source)
            .args(["Main", "[]"])
            .arg(&cancel)
            .args(["{}", "[]"])
            .arg(options.to_string())
            .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Message>(line).unwrap())
            .collect::<Vec<_>>()
    };
    let first =
        worker(serde_json::json!({"durable":{"database":db,"resume_job":null,"suspend_ms":0}}));
    let id = first
        .iter()
        .find_map(|message| match message {
            Message::Result { value } if value["status"] == "suspended" => {
                value["durable_job"].as_str()
            }
            _ => None,
        })
        .expect("suspended result must contain stable job ID")
        .to_owned();
    let second =
        worker(serde_json::json!({"durable":{"database":db,"resume_job":id,"suspend_ms":null}}));
    assert!(second
        .iter()
        .any(|message| matches!(message,Message::Result{value} if value==42)));
    let store = camel_audio_runtime::kernel::durable::DurableStore::open(&db).unwrap();
    let record = store.inspect(&id.parse().unwrap()).unwrap();
    assert_eq!(record.generation, 2);
    assert_eq!(
        record.status,
        camel_audio_runtime::kernel::durable::JobStatus::Succeeded
    );
    assert_eq!(store.result(&record.id).unwrap()["value"], 42);
}

#[test]
fn studio_worker_uses_scoped_memory_without_owner_authority() {
    use camel_audio_runtime::kernel::memory::{
        AgentConfig, Credential, MemoryDraft, MemoryKind, MemoryStore,
    };
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("memory.sqlite");
    let memory = MemoryStore::open(&database).unwrap();
    let owner = memory.create_scope("fixture", "studio").unwrap();
    let credential = Credential::parse(&owner.token).unwrap();
    let agent = memory
        .create_agent(&credential, &AgentConfig::new("BuildDoctor", None))
        .unwrap()
        .id;
    let worker = memory.issue_agent(&credential, &agent).unwrap();
    let record = memory
        .remember(
            &credential,
            &agent,
            &MemoryDraft {
                kind: MemoryKind::Procedural,
                text: "checksum repair".into(),
                ttl_ms: None,
                links: vec![],
            },
        )
        .unwrap();
    let source = dir.path().join("scoped.camel");
    let cancel = dir.path().join("cancel.flag");
    std::fs::write(&source,r#"tool object[] Recall(string query, bool verifiedOnly, int limit, int contextBudget) { handler = "memory.recall"; } workflow object[] Main() { return Recall("checksum",false,8,4096); }"#).unwrap();
    std::fs::write(&cancel, "0").unwrap();
    let invoke = |token: &str, approvals: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_camel-studio"))
            .arg("--worker")
            .arg(&source)
            .args(["Main", "[]"])
            .arg(&cancel)
            .args(["{}", approvals])
            .arg(serde_json::json!({"memory_database":database}).to_string())
            .env("CAMEL_MEMORY_TOKEN", token)
            .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
            .output()
            .unwrap()
    };
    let output = invoke(&worker.token, r#"["memory-read"]"#);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let messages: Vec<Message> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(messages.iter().any(
        |m| matches!(m,Message::Result{value} if value[0]["memory"]["id"]==record.id.as_str())
    ));
    assert!(!invoke(&owner.token, r#"["memory-read"]"#).status.success());
    assert!(!invoke(&worker.token, "[]").status.success());
}

#[test]
fn studio_worker_executes_the_same_sealed_society_registry() {
    use camel_audio_runtime::kernel::society::{Registry, SocietyStatus, SocietyStore};
    use camel_audio_runtime::language::CompiledProgram;
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let source = root.join("Camel/examples/agent_society.camel");
    let flow = Registry::read_flow(root.join("Camel/examples/agent_society.flow.json")).unwrap();
    let registry = Registry::compile(&CompiledProgram::load(&source).unwrap(), flow).unwrap();
    let registry_path = dir.path().join("registry.json");
    std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
    let database = dir.path().join("society.sqlite");
    let cancel = dir.path().join("cancel.flag");
    std::fs::write(&cancel, "0").unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_camel-studio"))
        .arg("--worker")
        .arg(&source)
        .args(["Main", "[]"])
        .arg(&cancel)
        .args(["{}", "[]"])
        .arg(
            serde_json::json!({"society":{"registry":registry_path,"database":database}})
                .to_string(),
        )
        .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let messages: Vec<Message> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let report = messages
        .iter()
        .find_map(|message| match message {
            Message::Result { value } => Some(value),
            _ => None,
        })
        .unwrap();
    assert_eq!(report["status"], "accepted");
    let store = SocietyStore::open(&database).unwrap();
    let id = report["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(store.inspect(&id).unwrap().status, SocietyStatus::Accepted);
    assert_eq!(store.artifact(&id).unwrap().value["answer"], 42);
}
