// Local society registry and evidence commands, shared by the camel aliases.
use camel_audio_runtime::{
    kernel::{
        memory::{Credential, MemoryStore},
        society::{Registry, SocietyRunner, SocietyStatus, SocietyStore},
    },
    language::{Capability, CompiledProgram, Host},
    LmStudioClient,
};
use std::{collections::BTreeSet, path::Path, sync::Arc};
const HELP: &str = r#"camel society compile <source.camel> <flow.json> [new-registry.json]
camel society run <source.camel> <registry.json> <database> [--approve capability]... [--memory-db provisioned.sqlite]
camel society list <database> [limit]
camel society inspect <database> <society-id>
camel society events <database> <society-id> [after]
camel society report <database> <society-id>
camel society artifact <database> <society-id>
A blocked run has no exportable artifact. Compile never runs agents.
Registry inputs and durable database may contain sensitive data."#;
pub fn command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let Some((command, rest)) = args.split_first() else {
        println!("{HELP}");
        return Ok(());
    };
    match (command.as_str(), rest) {
        ("help" | "--help", []) => {
            println!("{HELP}");
            Ok(())
        }
        ("compile", [source, flow]) | ("compile", [source, flow, _]) => {
            let program = CompiledProgram::load(source)?;
            let registry = Registry::compile(&program, Registry::read_flow(flow)?)?;
            if let Some(destination) = rest.get(2) {
                let path = Path::new(destination);
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                let mut temp = tempfile::NamedTempFile::new_in(parent)?;
                serde_json::to_writer_pretty(&mut temp, &registry)?;
                temp.as_file().sync_all()?;
                temp.persist_noclobber(path).map_err(|e| e.error)?;
            }
            println!("{}", serde_json::to_string_pretty(&registry)?);
            Ok(())
        }
        ("run", [source, registry, database, flags @ ..]) => {
            let program = CompiledProgram::load(source)?;
            let registry = Registry::read(registry)?;
            registry.assert_current(&program)?;
            let mut approvals = BTreeSet::new();
            let mut memory = None;
            let mut flags = flags.iter();
            while let Some(flag) = flags.next() {
                match flag.as_str() {
                    "--approve" => {
                        let name = flags.next().ok_or("--approve requires capability")?;
                        approvals.insert(Capability::parse(name).ok_or("unknown approval")?);
                    }
                    "--memory-db" => {
                        if memory.is_some() {
                            return Err("one CLI agent memory grant is supported".into());
                        }
                        memory = Some(flags.next().ok_or("--memory-db requires path")?);
                    }
                    _ => return Err("unknown society run option".into()),
                }
            }
            let provider = if registry.flow.members.iter().any(|m| m.agent.is_some()) {
                Some(Arc::new(LmStudioClient::from_environment()?)
                    as Arc<dyn camel_audio_runtime::language::ModelProvider>)
            } else {
                None
            };
            let host = Host {
                provider,
                approved_capabilities: Some(approvals),
                ..Host::default()
            };
            let mut runner =
                SocietyRunner::new(program, registry, host, SocietyStore::open(database)?);
            if let Some(path) = memory {
                if !Path::new(path).is_file() {
                    return Err("memory database must already be provisioned".into());
                }
                runner
                    .bind_memory(MemoryStore::open(path)?.bind(Credential::from_environment()?)?)?;
            }
            let report = runner.run()?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.status != SocietyStatus::Accepted {
                return Err("society blocked; inspect report and durable jobs".into());
            }
            Ok(())
        }
        ("list" | "inspect" | "events" | "report" | "artifact", [database, rest @ ..]) => {
            if !Path::new(database).is_file() {
                return Err("society database does not exist".into());
            }
            let store = SocietyStore::open(database)?;
            let value = match (command.as_str(), rest) {
                ("list", []) => serde_json::to_value(store.list(100)?)?,
                ("list", [limit]) => serde_json::to_value(store.list(limit.parse()?)?)?,
                ("inspect", [id]) => serde_json::to_value(store.inspect(&id.parse()?)?)?,
                ("events", [id]) => serde_json::to_value(store.events(&id.parse()?, 0, 1000)?)?,
                ("events", [id, after]) => {
                    serde_json::to_value(store.events(&id.parse()?, after.parse()?, 1000)?)?
                }
                ("report", [id]) => serde_json::to_value(store.report(&id.parse()?)?)?,
                ("artifact", [id]) => serde_json::to_value(store.artifact(&id.parse()?)?)?,
                _ => return Err(HELP.into()),
            };
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }
        _ => Err(HELP.into()),
    }
}
