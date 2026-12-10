use camel_audio_runtime::{
    kernel::{
        durable::{DurablePolicy, DurableStore, Reconciliation},
        JobId, RunId, RunService, Store, TrackedRun,
    },
    language::{analyze_file, Capability, Engine, Host, Limits, ReplayCassette, Value},
    libraries, LmStudioClient,
};
use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

mod memory_cli {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/memory_cli.rs"));
}

mod society_cli {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/society_cli.rs"));
}

mod build_identity {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../build-support/identity.rs"
    ));
}

fn main() {
    if let Err(e) = run() {
        eprintln!("Camel error: {e}");
        std::process::exit(1);
    }
}
struct Options {
    source: PathBuf,
    entry: String,
    check: bool,
    json: bool,
    trace: bool,
    args: Vec<String>,
    seconds: Option<Option<u64>>,
    save: Option<PathBuf>,
    steps: usize,
    tool_calls: usize,
    tokens: usize,
    timeout_seconds: u64,
    approvals: BTreeSet<Capability>,
    checkpoint: Option<PathBuf>,
    resume: Option<PathBuf>,
    record_cassette: Option<PathBuf>,
    replay_cassette: Option<PathBuf>,
    evaluation_report: Option<PathBuf>,
    kernel_db: Option<PathBuf>,
    memory_db: Option<PathBuf>,
    capture_result: bool,
    durable: bool,
    resume_job: Option<JobId>,
    enqueue: bool,
    suspend_ms: Option<u64>,
    durable_policy: DurablePolicy,
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    build_identity::handle_build_info(&args);
    if args.first().is_some_and(|s| s == "society") {
        return society_cli::command(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "memory") {
        return memory_cli::command(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "jobs") {
        return durable_command(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "runs") {
        return kernel_command(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "library" || s == "lib") {
        return library_command(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "--gui") {
        return launch_studio(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "--update") {
        return launch_local_update(&args[1..]);
    }
    if args.is_empty() || args.first().is_some_and(|s| s == "--help" || s == "-h") {
        help();
        return Ok(());
    }
    if args == ["--version"] {
        println!("Camel v.{}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let options = options(args).map_err(std::io::Error::other)?;
    let analysis = analyze_file(&options.source);
    if !analysis.is_valid() {
        for diagnostic in analysis.diagnostics() {
            eprintln!("{diagnostic}");
        }
        return Err(format!(
            "analysis failed with {} diagnostic(s)",
            analysis.diagnostics().len()
        )
        .into());
    }
    for diagnostic in analysis.diagnostics() {
        eprintln!("{diagnostic}");
    }
    let program = analysis.into_program()?;
    if options.check {
        println!(
            "ok: {} (Camel {}; parsed, checked, linted; no program execution)",
            options.source.display(),
            program.language_version()
        );
        return Ok(());
    }
    let args = program.parse_arguments(&options.entry, &options.args)?;
    if (options.durable || options.memory_db.is_some())
        && (options.checkpoint.is_some()
            || options.resume.is_some()
            || options.record_cassette.is_some()
            || options.replay_cassette.is_some()
            || options.evaluation_report.is_some())
    {
        return Err(
            "durable execution or scoped memory cannot be combined with legacy checkpoint/cassette/report options"
                .into(),
        );
    }
    if options.record_cassette.is_some() && options.replay_cassette.is_some() {
        return Err("--record-cassette and --replay-cassette are mutually exclusive".into());
    }
    if options.evaluation_report.is_some() && options.replay_cassette.is_none() {
        return Err(
            "--evaluation-report requires --replay-cassette for deterministic output".into(),
        );
    }
    let cassette = if let Some(path) = &options.record_cassette {
        let cassette = if options.resume.is_some() {
            ReplayCassette::continue_recording(path)
        } else {
            ReplayCassette::record_to(path)
        };
        Some(cassette.map_err(std::io::Error::other)?)
    } else if let Some(path) = &options.replay_cassette {
        Some(ReplayCassette::replay_from(path).map_err(std::io::Error::other)?)
    } else {
        None
    };
    let mut host = Host {
        provider: if options.replay_cassette.is_some() {
            None
        } else {
            Some(Arc::new(LmStudioClient::from_environment()?))
        },
        recording_seconds: options.seconds,
        save_recording: options.save,
        approved_capabilities: Some(options.approvals.clone()),
        cassette,
        ..Host::default()
    };
    if let Some(path) = &options.memory_db {
        host.bind_memory(memory_cli::bind(path)?)?;
    }
    if options.trace {
        eprintln!(
            "executing workflow {} from {} (step {}, tool-call {}, token {}, time {}s budgets)",
            options.entry,
            options.source.display(),
            options.steps,
            options.tool_calls,
            options.tokens,
            options.timeout_seconds
        );
    }
    let limits = Limits {
        steps: options.steps,
        tool_calls: options.tool_calls,
        tokens: options.tokens,
        deadline: std::time::Duration::from_secs(options.timeout_seconds),
        ..Limits::default()
    };
    if options.durable {
        let database = options
            .kernel_db
            .as_ref()
            .ok_or("--durable requires an explicit --kernel-db path")?;
        let store = DurableStore::open(database)?;
        let engine = Engine::new(program, host).with_limits(limits);
        let spec = engine.durable_spec(&options.entry, &args, options.durable_policy.clone())?;
        let id = match options.resume_job {
            Some(id) => id,
            None => store.enqueue(&spec)?.id,
        };
        eprintln!("Camel durable job ID: {id}");
        if options.enqueue {
            println!("{}", serde_json::to_string_pretty(&store.inspect(&id)?)?);
            return Ok(());
        }
        let outcome = engine.run_durable(
            &store,
            &id,
            &options.entry,
            args,
            options.durable_policy,
            options.suspend_ms,
        )?;
        if outcome.execution.is_none() {
            println!("{}", serde_json::to_string_pretty(&outcome.job)?);
        } else if options.json {
            println!("{}", serde_json::to_string_pretty(&store.result(&id)?)?);
        } else if let Some(execution) = outcome.execution {
            for log in execution.logs {
                println!("{log}");
            }
            if !matches!(execution.value, Value::Null) {
                println!("{}", execution.value.display());
            }
        }
        return Ok(());
    }
    let tracked = match &options.kernel_db {
        Some(path) => Some(RunService::open(path)?.start(&mut host)?),
        None => TrackedRun::from_environment(&mut host)?,
    };
    let capture_result = options.capture_result;
    if capture_result && tracked.is_none() {
        return Err("--capture-result requires --kernel-db or CAMEL_KERNEL_DB".into());
    }
    if let Some(run) = &tracked {
        eprintln!("Camel run ID: {}", run.id());
    }
    let mut engine = Engine::new(program, host).with_limits(limits);
    if let Some(path) = &options.checkpoint {
        engine = engine.with_checkpoint_file(path);
    }
    if let Some(path) = &options.resume {
        engine = engine.resume_from(path);
    }
    let result = match tracked {
        Some(run) => run.execute(&engine, &options.entry, args, capture_result)??,
        None => engine.run(&options.entry, args)?,
    };
    let site = camel_audio_runtime::language::Site {
        file: options.source.display().to_string(),
        line: 1,
        column: 1,
        offset: 0,
        end_line: 1,
        end_column: 1,
        end_offset: 0,
    };
    if let Some(path) = &options.evaluation_report {
        let report = serde_json::json!({
            "format": "camel-evaluation-v1",
            "sourceFingerprint": result.source_fingerprint,
            "cassetteFingerprint": result.cassette_fingerprint,
            "workflow": options.entry,
            "result": result.value.to_json(&site)?,
            "logs": result.logs,
            "usage": {"tokens": result.tokens_used, "toolCalls": result.tool_calls_used}
        });
        write_json_atomic(path, &report)?;
    }
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"value":result.value.to_json(&site)?,"logs":result.logs,"usage":{"tokens":result.tokens_used,"toolCalls":result.tool_calls_used},"sourceFingerprint":result.source_fingerprint,"cassetteFingerprint":result.cassette_fingerprint})
            )?
        );
    } else {
        for log in result.logs {
            println!("{log}");
        }
        if !matches!(result.value, Value::Null) {
            println!("{}", result.value.display());
        }
    }
    Ok(())
}
fn kernel_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let usage = "Usage: camel runs <database> list [limit] | inspect <run-id> | events <run-id> [after] | follow <run-id> [after] | cancel <run-id> | artifacts <run-id> | export <run-id> <artifact-id> | backup <new-database> | restore <new-database>";
    let [database, command, rest @ ..] = args else {
        return Err(usage.into());
    };
    if !Path::new(database).is_file() {
        return Err(
            "kernel database does not exist; create it by running a tracked workflow".into(),
        );
    }
    if command == "restore" {
        let [destination] = rest else {
            return Err(usage.into());
        };
        Store::restore(database, destination)?;
        println!("Restored a verified SQLite snapshot.");
        return Ok(());
    }
    let service = RunService::open(database)?;
    let store = service.store();
    let json = match (command.as_str(), rest) {
        ("list", []) => serde_json::to_value(store.list(100)?)?,
        ("list", [limit]) => serde_json::to_value(store.list(limit.parse()?)?)?,
        ("inspect", [id]) => {
            let id: RunId = id.parse()?;
            serde_json::json!({"run": store.inspect(&id)?, "budget": store.budget(&id)?})
        }
        ("events", [id]) => serde_json::to_value(store.events(&id.parse()?, 0, 1000)?)?,
        ("events", [id, after]) => {
            serde_json::to_value(store.events(&id.parse()?, after.parse()?, 1000)?)?
        }
        ("follow", [id]) | ("follow", [id, _]) => {
            let mut subscription = service.subscribe(
                id.parse()?,
                rest.get(1)
                    .map(|after| after.parse())
                    .transpose()?
                    .unwrap_or(0),
            )?;
            loop {
                let page = subscription.poll(1000)?;
                for event in page.events {
                    println!("{}", serde_json::to_string(&event)?);
                }
                if page.complete {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        ("cancel", [id]) => serde_json::to_value(store.request_cancel(&id.parse()?)?)?,
        ("artifacts", [id]) => serde_json::to_value(store.artifacts(&id.parse()?)?)?,
        ("export", [id, artifact]) => store
            .export_artifact(&id.parse()?, &artifact.parse()?)?
            .ok_or("artifact payload was not captured")?,
        ("backup", [destination]) => {
            store.backup(destination)?;
            serde_json::json!({"backup": "verified"})
        }
        _ => return Err(usage.into()),
    };
    println!("{}", serde_json::to_string_pretty(&json)?);
    Ok(())
}

fn durable_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let usage = "Usage: camel jobs <database> list [limit] | inspect <job-id> | events <job-id> [after] | effects <job-id> | recover <job-id> | cancel <job-id> | result <job-id> | reconcile <job-id> <effect-key> --not-executed --old-worker-stopped | reconcile <job-id> <effect-key> --completed <json-file> --old-worker-stopped";
    let [database, command, rest @ ..] = args else {
        return Err(usage.into());
    };
    if !Path::new(database).is_file() {
        return Err("durable database does not exist".into());
    }
    let store = DurableStore::open(database)?;
    let value = match (command.as_str(), rest) {
        ("list", []) => serde_json::to_value(store.list(100)?)?,
        ("list", [limit]) => serde_json::to_value(store.list(limit.parse()?)?)?,
        ("inspect", [id]) => serde_json::to_value(store.inspect(&id.parse()?)?)?,
        ("events", [id]) => serde_json::to_value(store.events(&id.parse()?, 0, 1000)?)?,
        ("events", [id, after]) => {
            serde_json::to_value(store.events(&id.parse()?, after.parse()?, 1000)?)?
        }
        ("effects", [id]) => serde_json::to_value(store.effects(&id.parse()?)?)?,
        ("recover", [id]) => serde_json::to_value(store.recover(&id.parse()?)?)?,
        ("cancel", [id]) => serde_json::to_value(store.request_cancel(&id.parse()?)?)?,
        ("result", [id]) => store.result(&id.parse()?)?,
        ("reconcile", [id, key, decision, confirmation])
            if decision == "--not-executed" && confirmation == "--old-worker-stopped" =>
        {
            serde_json::to_value(store.reconcile(
                &id.parse()?,
                key,
                Reconciliation::NotExecuted,
                true,
            )?)?
        }
        ("reconcile", [id, key, decision, path, confirmation])
            if decision == "--completed" && confirmation == "--old-worker-stopped" =>
        {
            let file = std::fs::File::open(path)?;
            if file.metadata()?.len() > 16 * 1024 * 1024 {
                return Err("reconciliation input exceeds 16 MiB".into());
            }
            let result = serde_json::from_reader(file)?;
            serde_json::to_value(store.reconcile(
                &id.parse()?,
                key,
                Reconciliation::Completed(result),
                true,
            )?)?
        }
        _ => return Err(usage.into()),
    };
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

fn launch_studio(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let studio_name = format!("camel-studio{}", env::consts::EXE_SUFFIX);
    let executable = if let Some(path) = env::var_os("CAMEL_STUDIO_PATH").map(PathBuf::from) {
        if !path.is_file() {
            return Err(format!(
                "CAMEL_STUDIO_PATH does not point to a file: {}",
                path.display()
            )
            .into());
        }
        path
    } else {
        let current_exe = env::current_exe()?;
        let sibling = current_exe.with_file_name(&studio_name);
        if sibling.is_file() {
            sibling
        } else {
            let preferred_profile = current_exe
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str());
            let profiles = if preferred_profile == Some("release") {
                ["release", "debug"]
            } else {
                ["debug", "release"]
            };
            let repo_candidate = current_exe.ancestors().find_map(|ancestor| {
                if !ancestor.join("studio/Cargo.toml").is_file() {
                    return None;
                }
                profiles
                    .into_iter()
                    .map(|profile| {
                        ancestor
                            .join("studio/target")
                            .join(profile)
                            .join(&studio_name)
                    })
                    .find(|candidate| candidate.is_file())
            });
            match repo_candidate {
                Some(path) => path,
                None => {
                    if let Some(path) = studio_on_path() {
                        path
                    } else {
                        return Err(format!(
                            "Camel Studio was not found; build/install {studio_name} beside camel, add it to PATH, or set CAMEL_STUDIO_PATH"
                        )
                        .into());
                    }
                }
            }
        }
    };
    Command::new(executable).args(args).spawn()?;
    Ok(())
}

fn launch_local_update(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() > 1 {
        return Err("Usage: camel --update [extracted-distribution-folder]".into());
    }
    let bundle = match args.first() {
        Some(path) => PathBuf::from(path).canonicalize()?,
        None => env::current_dir()?.canonicalize()?,
    };
    let setup_name = if cfg!(windows) {
        "Camel-Setup.exe"
    } else {
        "camel-setup"
    };
    let setup = bundle.join(setup_name);
    if !bundle.join("INSTALLER_BUNDLE.json").is_file() || !setup.is_file() {
        return Err("The folder must contain an extracted Camel distribution, including INSTALLER_BUNDLE.json and the setup program.".into());
    }

    let executable = env::current_exe()?.canonicalize()?;
    let working_directory = env::current_dir().ok();
    let installation = find_installation(&executable, working_directory.as_deref()).ok_or(
        "Could not locate an installed Camel folder. Run this from an installed Camel command or keep its bin folder on PATH.",
    )?;

    Command::new(&setup)
        .current_dir(&bundle)
        .args([
            "--bundle",
            bundle
                .to_str()
                .ok_or("Invalid distribution path encoding.")?,
        ])
        .args([
            "--destination",
            installation
                .to_str()
                .ok_or("Invalid installation path encoding.")?,
        ])
        .args(["--wait-for-pid", &std::process::id().to_string()])
        .spawn()
        .map_err(|error| format!("Could not start setup at {}: {error}", setup.display()))?;
    println!(
        "Setup opened from the local update bundle. Review the destination and install when ready."
    );
    Ok(())
}

fn find_installation(executable: &Path, working_directory: Option<&Path>) -> Option<PathBuf> {
    let installation_at = |root: &Path| {
        let root = root.canonicalize().ok()?;
        let marker = serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(root.join("INSTALLATION.json")).ok()?,
        )
        .ok()?;
        let recorded = Path::new(marker.get("destination")?.as_str()?)
            .canonicalize()
            .ok()?;
        (marker.get("product")?.as_str()? == "Camel" && recorded == root).then_some(root)
    };
    let installation_for = |candidate: &Path| {
        let candidate = candidate.canonicalize().ok()?;
        installation_at(candidate.parent()?.parent()?)
    };

    if let Some(installation) = installation_for(executable) {
        return Some(installation);
    }
    let camel_name = format!("camel{}", env::consts::EXE_SUFFIX);
    if let Some(paths) = env::var_os("PATH") {
        for directory in env::split_paths(&paths) {
            let candidate = directory.join(&camel_name);
            if candidate.canonicalize().ok().as_deref() != Some(executable) {
                if let Some(installation) = installation_for(&candidate) {
                    return Some(installation);
                }
            }
        }
    }
    if let Some(working_directory) = working_directory {
        if let Some(installation) = installation_at(working_directory) {
            return Some(installation);
        }
    }
    None
}

fn studio_on_path() -> Option<PathBuf> {
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .map(|directory| directory.join(format!("camel-studio{}", env::consts::EXE_SUFFIX)))
            .find(|candidate| candidate.is_file())
    })
}
fn write_json_atomic(
    path: &Path,
    value: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut pending = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut pending, value)?;
    pending.as_file().sync_all()?;
    pending.persist(path).map_err(|error| error.error)?;
    Ok(())
}
fn library_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut positional = Vec::new();
    let mut source = None;
    let mut output = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--catalog" => {
                if source.is_some() {
                    return Err("--catalog may only appear once".into());
                }
                source = Some(
                    args.next()
                        .ok_or("--catalog requires a file path or URL")?
                        .as_str(),
                );
            }
            "--output" => {
                if output.is_some() {
                    return Err("--output may only appear once".into());
                }
                output = Some(PathBuf::from(
                    args.next().ok_or("--output requires a path")?,
                ));
            }
            _ => positional.push(arg.as_str()),
        }
    }
    let command = positional.first().copied().unwrap_or("list");
    let argument = positional.get(1).copied();
    if positional.len() > 2 && positional.first().copied() != Some("lock") {
        return Err("too many library arguments".into());
    }
    match command {
        "help" | "--help" | "-h" => println!("camel library [list|search <query>|install <name>|update <name>|remove <name>|lock <name>|verify-lock [path]|install-locked [path]] [--catalog <path-or-url>] [--output <path>]"),
        "lock" => {
            if positional.len() < 2 { return Err("usage: camel library lock <name>... [--output camel.lock]".into()); }
            let names = positional[1..].iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
            let lock = libraries::create_lock(&libraries::catalog(source)?, &names)?;
            let path = output.unwrap_or_else(|| PathBuf::from("camel.lock"));
            libraries::write_lock(&path, &lock)?;
            println!("locked {} package(s) to {}", lock.libraries.len(), path.display());
        }
        "verify-lock" => {
            if output.is_some() || source.is_some() { return Err("usage: camel library verify-lock [path]".into()); }
            let path = argument.unwrap_or("camel.lock");
            let lock = libraries::read_lock(path)?;
            println!("lock is valid: {} package(s)", lock.libraries.len());
        }
        "install-locked" => {
            if output.is_some() { return Err("--output is only valid with `lock`".into()); }
            let path = argument.unwrap_or("camel.lock");
            let lock = libraries::read_lock(path)?;
            for installed in libraries::install_locked(&lock)? {
                println!("installed {}", installed.display());
            }
        }
        "remove" | "uninstall" => {
            let name = argument.ok_or("usage: camel library remove <name>")?;
            println!("{} {name}", if libraries::remove(name)? { "removed" } else { "already absent:" });
        }
        "list" | "search" => {
            if command == "list" && argument.is_some() { return Err("usage: camel library list".into()); }
            let query = if command == "search" { argument.ok_or("usage: camel library search <query>")? } else { "" }.to_lowercase();
            for item in libraries::catalog(source)?.libraries.iter().filter(|item| item.name.to_lowercase().contains(&query) || item.description.to_lowercase().contains(&query)) {
                let state = if libraries::installed_library(&item.name).is_some() { "installed" } else { "available" };
                println!("{}\t{}\t{}\t{}", item.name, item.version, state, item.description);
            }
        }
        "install" | "update" => {
            let name = argument.ok_or("usage: camel library install <name>")?;
            let catalog = if command == "update" && source.is_none() {
                libraries::catalog(Some(libraries::CATALOG_URL))?
            } else {
                libraries::catalog(source)?
            };
            let item = catalog.libraries.iter().find(|item| item.name == name).ok_or_else(|| format!("library '{name}' is not in the catalog"))?;
            if output.is_some() { return Err("--output is only valid with `lock`".into()); }
            println!("installed {} {} at {}", item.name, item.version, libraries::install(item)?.display());
        }
        _ => return Err(format!("unknown library command '{command}'; use camel library help").into()),
    }
    Ok(())
}
fn options(args: Vec<String>) -> Result<Options, String> {
    let command = args.first().map(String::as_str).unwrap_or("");
    let start = if ["run", "check", "record"].contains(&command) {
        1
    } else {
        0
    };
    let source = args.get(start).ok_or("missing .camel source path")?;
    let mut o = Options {
        source: source.into(),
        entry: "Main".into(),
        check: command == "check",
        json: false,
        trace: false,
        args: Vec::new(),
        seconds: if command == "record" {
            Some(None)
        } else {
            None
        },
        save: None,
        steps: 100_000,
        tool_calls: 256,
        tokens: 32_768,
        timeout_seconds: 600,
        approvals: BTreeSet::new(),
        checkpoint: None,
        resume: None,
        record_cassette: None,
        replay_cassette: None,
        evaluation_report: None,
        kernel_db: None,
        memory_db: None,
        capture_result: false,
        durable: false,
        resume_job: None,
        enqueue: false,
        suspend_ms: None,
        durable_policy: DurablePolicy::default(),
    };
    let mut i = start + 1;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                o.args = args[i + 1..].to_vec();
                break;
            }
            "--json" => o.json = true,
            "--trace" => o.trace = true,
            "--capture-result" => o.capture_result = true,
            "--durable" => o.durable = true,
            "--enqueue" => {
                o.durable = true;
                o.enqueue = true;
            }
            "--lm" => {}
            "--until-enter" => o.seconds = Some(None),
            "--workflow"
            | "--steps"
            | "--tool-calls"
            | "--tokens"
            | "--timeout-seconds"
            | "--seconds"
            | "--save-recording"
            | "--checkpoint"
            | "--resume"
            | "--record-cassette"
            | "--replay-cassette"
            | "--evaluation-report"
            | "--resume-job"
            | "--suspend-ms"
            | "--lease-ms"
            | "--max-attempts"
            | "--retry-delay-ms"
            | "--memory-db"
            | "--kernel-db" => {
                let flag = &args[i];
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| format!("{flag} requires a value"))?;
                match flag.as_str() {
                    "--workflow" => o.entry = value.clone(),
                    "--steps" => {
                        o.steps = value
                            .parse()
                            .map_err(|_| "--steps must be a positive integer")?;
                        if o.steps == 0 {
                            return Err("--steps must be positive".into());
                        }
                    }
                    "--tool-calls" => {
                        o.tool_calls = value
                            .parse()
                            .map_err(|_| "--tool-calls must be a positive integer")?;
                        if o.tool_calls == 0 {
                            return Err("--tool-calls must be positive".into());
                        }
                    }
                    "--tokens" => {
                        o.tokens = value
                            .parse()
                            .map_err(|_| "--tokens must be a positive integer")?;
                        if o.tokens == 0 {
                            return Err("--tokens must be positive".into());
                        }
                    }
                    "--timeout-seconds" => {
                        o.timeout_seconds = value
                            .parse()
                            .map_err(|_| "--timeout-seconds must be 1..86400")?;
                        if !(1..=86_400).contains(&o.timeout_seconds) {
                            return Err("--timeout-seconds must be 1..86400".into());
                        }
                    }
                    "--seconds" => {
                        let seconds: u64 =
                            value.parse().map_err(|_| "--seconds must be an integer")?;
                        if !(1..=3600).contains(&seconds) {
                            return Err("--seconds must be 1..3600".into());
                        }
                        o.seconds = Some(Some(seconds));
                    }
                    "--save-recording" => o.save = Some(PathBuf::from(value)),
                    "--checkpoint" => o.checkpoint = Some(PathBuf::from(value)),
                    "--resume" => o.resume = Some(PathBuf::from(value)),
                    "--record-cassette" => o.record_cassette = Some(PathBuf::from(value)),
                    "--replay-cassette" => o.replay_cassette = Some(PathBuf::from(value)),
                    "--evaluation-report" => o.evaluation_report = Some(PathBuf::from(value)),
                    "--kernel-db" => o.kernel_db = Some(PathBuf::from(value)),
                    "--memory-db" => o.memory_db = Some(PathBuf::from(value)),
                    "--resume-job" => {
                        o.durable = true;
                        o.resume_job = Some(value.parse().map_err(|_| "invalid durable job ID")?);
                    }
                    "--suspend-ms" => {
                        o.durable = true;
                        o.suspend_ms = Some(
                            value
                                .parse()
                                .map_err(|_| "--suspend-ms requires milliseconds")?,
                        );
                    }
                    "--lease-ms" => {
                        o.durable = true;
                        o.durable_policy.lease_ms = value
                            .parse()
                            .map_err(|_| "--lease-ms requires milliseconds")?;
                    }
                    "--max-attempts" => {
                        o.durable = true;
                        o.durable_policy.max_attempts = value
                            .parse()
                            .map_err(|_| "--max-attempts requires a positive integer")?;
                    }
                    "--retry-delay-ms" => {
                        o.durable = true;
                        o.durable_policy.retry_delay_ms = value
                            .parse()
                            .map_err(|_| "--retry-delay-ms requires milliseconds")?;
                    }
                    _ => unreachable!(),
                }
            }
            "--approve" => {
                i += 1;
                let value = args.get(i).ok_or("--approve requires a capability")?;
                let capability = Capability::parse(value)
                    .ok_or_else(|| format!("unknown capability '{value}' for --approve"))?;
                o.approvals.insert(capability);
            }
            other => {
                return Err(format!(
                    "unknown option '{other}'; workflow arguments belong after --"
                ))
            }
        }
        i += 1;
    }
    if o.enqueue && o.resume_job.is_some() {
        return Err("--enqueue cannot be combined with --resume-job".into());
    }
    if o.durable && o.check {
        return Err("durable execution requires run, not check".into());
    }
    o.durable_policy.wall_timeout_ms = o.timeout_seconds * 1000;
    Ok(o)
}
fn help() {
    println!(
        "Camel v.{} — source-backed agent programming language",
        env!("CARGO_PKG_VERSION")
    );
    println!(
        r#"

  camel --build-info <output.json>
  camel check <file.camel>
  camel [run] <file.camel> [--workflow Main] [--json] [--trace] [--steps N] [--tool-calls N] [--tokens N] [--timeout-seconds N] [--approve capability]... -- [arguments]
  camel record <file.camel> [--seconds N|--until-enter] [--save-recording path] [--approve microphone] -- [arguments]
  camel run <file.camel> --kernel-db <database> [--capture-result] -- [arguments]
  camel runs <database> <list|inspect|events|follow|cancel|artifacts|export|backup|restore> ...
  camel run <file.camel> --durable --kernel-db <database> [--enqueue|--resume-job <job-id>] [--suspend-ms N] -- [arguments]
  camel jobs <database> <list|inspect|events|effects|recover|cancel|result|reconcile> ...
  camel memory <database> <init|agents|agent-create|grant|remember|verify|recall|forget|...> ...
  camel run <file.camel> --memory-db <database> --approve memory-read [--approve memory-write]
  camel society compile <source.camel> <flow.json> [new-registry.json]
  camel society run <source.camel> <registry.json> <database> [--approve capability]...
  camel society <list|inspect|events|report|artifact> <database> ...
  camel --gui [file.camel]
  camel --update [extracted-distribution-folder]
  camel library [list|search <query>|install <name>|update <name>|remove <name>] [--catalog <path-or-url>]

record is a compatibility command that overrides record(seconds) host input.
Without it, the program controls when and how long to record. Nothing records during check.
--json emits one object containing the workflow value and captured logs.
Model calls use CAMEL_LM_ENDPOINT (default http://localhost:1234), CAMEL_LM_TOKEN,
and CAMEL_LM_TIMEOUT_SECONDS (default 300). Models come from agent declarations.
Effectful CLI runs require explicit per-run approvals: model, microphone, file-read,
file-write, network, and shell. Repeat --approve for each capability the run may use.
Use --checkpoint <path> with checkpoint("label"); statements to save workflow state;
--resume <path> continues after the saved boundary and rejects changed source.
--record-cassette <path> records model, tool, environment and audio boundaries;
--replay-cassette <path> replays without repeating those effects. --evaluation-report
<path> writes a deterministic report and requires replay mode. With --resume, recording
continues from the cassette position saved in the checkpoint.
--kernel-db <path> opts into the local SQLite journal; CAMEL_KERNEL_DB enables the same journal for Studio.
--capture-result explicitly retains sensitive JSON result bytes (up to one MiB); otherwise only metadata is stored.
Use camel runs <database> for run inspection, ordered event pages, cancellation and backup/restore.
--durable explicitly opts into sensitive checkpoint, effect receipt and final result retention.
Use the same source, arguments, approvals, model configuration and limits with --resume-job.
--suspend-ms waits at the next explicit checkpoint; 0 suspends without a timed delay.
--lease-ms, --max-attempts, --retry-delay-ms and --timeout-seconds define persistent recovery policy.
Uncertain external effects block recovery until an operator reconciles the outcome.
Use camel jobs <database> for logical job status and effect receipt inspection.
--memory-db binds an agent-only grant supplied in CAMEL_MEMORY_TOKEN (never a workflow argument).
Memory read/write have separate approvals; agent policies must allowMemoryRead/allowMemoryWrite.
Use camel memory <database> help for lifecycle, retention, verification and scoped recall.
--gui launches Camel Studio; set CAMEL_STUDIO_PATH to select its executable.
--update opens setup from a local extracted distribution (defaults to the current folder); it does not use the internet.
The camel-audio-runtime executable is an alias for this same interpreter."#
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn check_does_not_require_audio_arguments() {
        let o = options(vec!["check".into(), "notes.camel".into()]).unwrap();
        assert!(o.check);
        assert!(o.args.is_empty());
    }
    #[test]
    fn arguments_after_separator_remain_literal() {
        let o = options(vec!["a.camel".into(), "--".into(), "--help".into()]).unwrap();
        assert_eq!(o.args, vec!["--help"]);
    }
    #[test]
    fn stray_arguments_are_rejected() {
        assert!(options(vec!["a.camel".into(), "topic".into()]).is_err());
    }
    #[test]
    fn run_budgets_are_configurable() {
        let parsed = options(vec![
            "a.camel".into(),
            "--tool-calls".into(),
            "12".into(),
            "--tokens".into(),
            "2048".into(),
            "--timeout-seconds".into(),
            "30".into(),
        ])
        .unwrap();
        assert_eq!(parsed.tool_calls, 12);
        assert_eq!(parsed.tokens, 2048);
        assert_eq!(parsed.timeout_seconds, 30);
        assert!(options(vec![
            "a.camel".into(),
            "--timeout-seconds".into(),
            "0".into()
        ])
        .is_err());
    }

    #[test]
    fn per_run_approvals_are_explicit_and_repeatable() {
        let parsed = options(vec![
            "a.camel".into(),
            "--approve".into(),
            "model".into(),
            "--approve".into(),
            "network".into(),
        ])
        .unwrap();
        assert!(parsed.approvals.contains(&Capability::Model));
        assert!(parsed.approvals.contains(&Capability::Network));
        assert!(options(vec![
            "a.camel".into(),
            "--approve".into(),
            "everything".into(),
        ])
        .is_err());
    }
}
