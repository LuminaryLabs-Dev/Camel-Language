use std::process::Command;
fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .into()
}
#[test]
fn cli_and_alias_report_cargo_build_identity() {
    let directory = tempfile::tempdir().unwrap();
    for (exe, component) in [
        (env!("CARGO_BIN_EXE_camel"), "camel"),
        (
            env!("CARGO_BIN_EXE_camel-audio-runtime"),
            "camel-audio-runtime",
        ),
    ] {
        let path = directory.path().join(format!("{component}.json"));
        let output = Command::new(exe)
            .arg("--build-info")
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let identity: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(identity["schema"], "camel.build-info.v1");
        assert_eq!(identity["component"], component);
        assert_eq!(identity["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(identity["rustc"], env!("CAMEL_BUILD_RUSTC"));
        assert_eq!(identity["target"], env!("CAMEL_BUILD_TARGET"));
        assert_eq!(
            identity["sourceRevision"],
            serde_json::json!(option_env!("CAMEL_BUILD_SOURCE"))
        );
        let version = Command::new(exe).arg("--version").output().unwrap();
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8_lossy(&version.stdout).trim(),
            format!("Camel v.{}", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn cli_runs_general_program_and_emits_only_valid_json() {
    let r = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .args(["Camel/examples/programming_core.camel", "--json", "--", "6"])
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let json: serde_json::Value = serde_json::from_slice(&r.stdout).unwrap();
    assert_eq!(json["value"]["fibonacci"], 8);
    assert_eq!(json["value"]["sumOfSquares"], 91);
    assert_eq!(json["logs"].as_array().unwrap().len(), 1);
}
#[test]
fn check_validates_audio_source_without_model_setup() {
    let r = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .env("CAMEL_LM_ENDPOINT", "invalid-and-unreachable")
        .args(["check", "Camel/examples/audio_note_summarizer.camel"])
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}
#[test]
fn cli_type_failure_exits_with_source_diagnostic() {
    let r = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .args(["Camel/examples/programming_core.camel", "--", "-1"])
        .output()
        .unwrap();
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stderr).contains("Count must be 0..50"));
}

#[test]
fn library_lock_command_creates_a_reproducible_lock_that_verifies_offline() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = root().join("libraries/index.json");
    let first = dir.path().join("first.lock");
    let second = dir.path().join("second.lock");
    for (output, roots) in [
        (&first, ["standard", "audio", "caravan"]),
        (&second, ["caravan", "audio", "standard"]),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_camel"))
            .current_dir(root())
            .args(["library", "lock"])
            .args(roots)
            .arg("--catalog")
            .arg(&catalog)
            .arg("--output")
            .arg(output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let generated = std::fs::read(&first).unwrap();
    assert_eq!(generated, std::fs::read(&second).unwrap());
    assert_eq!(
        generated,
        std::fs::read(root().join("libraries/Camel.lock")).unwrap(),
        "generated library lock must match the checked-out bytes"
    );
    assert!(!generated.contains(&b'\r'));
    let verified = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .arg("library")
        .arg("verify-lock")
        .arg(&first)
        .output()
        .unwrap();
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
}

#[test]
fn advertised_examples_check_without_inference() {
    let home = tempfile::tempdir().unwrap();
    // Exercise the real offline workspace-package installer.
    let installed = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .env("CAMEL_HOME", home.path())
        .args(["library", "install", "caravan", "--catalog"])
        .arg(root().join("libraries/index.json"))
        .output()
        .unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );

    // Stage a bundled audio fixture, not a network install, to test import resolution.
    let audio = home.path().join("libraries/audio");
    std::fs::create_dir_all(&audio).unwrap();
    std::fs::copy(
        root().join("libraries/audio/note_summarizer.camel"),
        audio.join("note_summarizer.camel"),
    )
    .unwrap();

    for example in [
        "Camel/examples/agent_planner.camel",
        "Camel/examples/persistent_build.camel",
        "Camel/examples/agent_society.camel",
        "Camel/examples/audio_note_summarizer.camel",
        "Camel/examples/audio_note_summarizer_installed.camel",
        "Camel/examples/multi_model_review.camel",
        "Camel/examples/orchestration.camel",
        "Camel/examples/programming_core.camel",
        "Camel/examples/stress_five_models.camel",
        "examples/caravan_api.camel",
        "examples/caravan_grid2d.camel",
    ] {
        let checked = Command::new(env!("CARGO_BIN_EXE_camel"))
            .current_dir(root())
            .env("CAMEL_HOME", home.path())
            .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
            .args(["check", example])
            .output()
            .unwrap();
        assert!(
            checked.status.success(),
            "{example}: {}",
            String::from_utf8_lossy(&checked.stderr)
        );
    }
}

#[test]
fn cli_prints_each_independent_analysis_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("multiple-errors.camel");
    std::fs::write(
        &source,
        "workflow int First() { return \"bad\"; }\nworkflow bool Second() { return 1; }",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .arg(source)
        .output()
        .unwrap();

    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert_eq!(stderr.matches("CAMEL-TYPE-001").count(), 2, "{stderr}");
}

#[test]
fn cli_blocks_model_calls_without_explicit_run_approval() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("approval.camel");
    std::fs::write(
        &source,
        "agent A{model=\"local\";} workflow Main(){Agent a=A; await a.run(\"prompt\");}",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .env("CAMEL_LM_ENDPOINT", "http://127.0.0.1:1")
        .arg(source)
        .output()
        .unwrap();

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr)
        .contains("approval required for capability 'model'"));
}

#[test]
fn cli_pure_tools_need_no_approval_but_remain_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("pure.camel");
    std::fs::write(
        &source,
        r#"tool int Count(string text){handler="text.length";} workflow int Main(){return Count("abc")+Count("de");}"#,
    )
    .unwrap();

    let success = Command::new(env!("CARGO_BIN_EXE_camel"))
        .arg(&source)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&success.stdout).unwrap();
    assert_eq!(json["value"], 5);
    assert_eq!(json["usage"]["toolCalls"], 2);

    let limited = Command::new(env!("CARGO_BIN_EXE_camel"))
        .arg(&source)
        .args(["--tool-calls", "1"])
        .output()
        .unwrap();
    assert!(!limited.status.success());
    assert!(String::from_utf8_lossy(&limited.stderr).contains("tool-call budget exhausted"));
}

#[test]
fn cli_pure_tool_execution_does_not_authorize_file_writes() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("effects.camel");
    std::fs::write(
        &source,
        r#"tool int Count(string text){handler="text.length";} tool string Write(string path,string text){handler="files.write";} workflow Main(){assert(Count("a")==1);Write("blocked.txt","not authorized");}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_camel"))
        .arg(&source)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("approval required for capability 'file-write'"));
    assert!(!dir.path().join("blocked.txt").exists());
}

#[test]
fn replay_evaluation_reports_are_byte_stable() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("evaluate.camel");
    let cassette = dir.path().join("evaluate.cassette.json");
    let report = dir.path().join("evaluate.report.json");
    std::fs::write(&source, "workflow int Main() { return 7; }").unwrap();

    let recorded = Command::new(env!("CARGO_BIN_EXE_camel"))
        .current_dir(root())
        .arg(&source)
        .arg("--record-cassette")
        .arg(&cassette)
        .output()
        .unwrap();
    assert!(
        recorded.status.success(),
        "{}",
        String::from_utf8_lossy(&recorded.stderr)
    );

    let run_report = || {
        let output = Command::new(env!("CARGO_BIN_EXE_camel"))
            .current_dir(root())
            .arg(&source)
            .arg("--replay-cassette")
            .arg(&cassette)
            .arg("--evaluation-report")
            .arg(&report)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read(&report).unwrap()
    };
    let first = run_report();
    let second = run_report();
    assert_eq!(first, second);
    let report: serde_json::Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(report["format"], "camel-evaluation-v1");
    assert_eq!(report["result"], 7);
    assert!(report.get("elapsedMs").is_none());
}
