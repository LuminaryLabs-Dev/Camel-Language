// Trusted local operator commands; tokens are supplied through the host environment.
use camel_audio_runtime::kernel::{
    memory::{AgentConfig, Credential, EvidenceRef, MemorySession, MemoryStore, RecallQuery},
    ErrorClass, KernelError, KernelResult,
};
use serde::de::DeserializeOwned;
use serde_json::to_value;
use std::path::Path;

pub fn bind(path: &Path) -> KernelResult<MemorySession> {
    if !path.is_file() {
        return Err(KernelError::new(
            ErrorClass::NotFound,
            "memory database must already be provisioned",
        ));
    }
    MemoryStore::open(path)?.bind(Credential::from_environment()?)
}
fn json_file<T: DeserializeOwned>(path: &str) -> Result<T, Box<dyn std::error::Error>> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > 65536 {
        return Err("memory input exceeds 64 KiB".into());
    }
    Ok(serde_json::from_reader(file)?)
}
const HELP: &str = r#"Usage: camel memory <database> <command>
  init <owner-label> <project-label>                create isolated scope; returns owner token once
  agents                                           list agents permitted by the current token
  agent-create <declaration> [model]               owner only; create persistent identity
  agent <agent-id>                                 inspect current configuration and state
  configure <agent-id> <expected-revision> <config.json>
  lifecycle <agent-id> <active|paused|retired>
  configs <agent-id>                               retained configuration versions
  grant <agent-id>                                 owner only; issue agent token once
  revoke <grant-id>                                owner only
  state <agent-id>                                 retained state snapshots
  save-state <agent-id> <expected-revision> <state.json>
  clear-state <agent-id>                           owner only; remove state/history
  history <agent-id>                               opaque history references
  append-history <agent-id> <reference.json>
  list <agent-id> [limit]                          scoped memory records
  get <agent-id> <memory-id>
  propose <agent-id> <draft.json>                   agent grant only; always unverified
  remember <agent-id> <draft.json>                  owner observation; not automatically verified
  verify <agent-id> <memory-id> <evidence.json>     owner attestation; 1..4 evidence references
  forget <agent-id> <memory-id>                     owner only
  recall <agent-id> <query>
  recall-json <agent-id> <query.json>
All commands except init/help require CAMEL_MEMORY_TOKEN in the process environment.
Keep the database and tokens private. The owner token is never accepted by runtime agents."#;
pub fn command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [database, command, rest @ ..] = args else {
        println!("{HELP}");
        return if args.is_empty() {
            Ok(())
        } else {
            Err("missing memory command".into())
        };
    };
    if command == "help" || command == "--help" {
        println!("{HELP}");
        return Ok(());
    }
    if command == "init" {
        let [owner, project] = rest else {
            return Err(HELP.into());
        };
        let grant = MemoryStore::open(database)?.create_scope(owner, project)?;
        println!("{}", serde_json::to_string_pretty(&grant)?);
        return Ok(());
    }
    if !Path::new(database).is_file() {
        return Err("memory database does not exist; provision it with init".into());
    }
    let credential = Credential::from_environment()?;
    let store = MemoryStore::open(database)?;
    let value = match (command.as_str(), rest) {
        ("agents", []) => to_value(store.agents(&credential)?)?,
        ("agent-create", [name]) => {
            to_value(store.create_agent(&credential, &AgentConfig::new(name, None))?)?
        }
        ("agent-create", [name, model]) => to_value(
            store.create_agent(&credential, &AgentConfig::new(name, Some(model.clone())))?,
        )?,
        ("agent", [id]) => to_value(store.agent(&credential, &id.parse()?)?)?,
        ("configure", [id, revision, path]) => to_value(store.configure(
            &credential,
            &id.parse()?,
            revision.parse()?,
            &json_file(path)?,
        )?)?,
        ("lifecycle", [id, state]) => {
            to_value(store.set_lifecycle(&credential, &id.parse()?, state.parse()?)?)?
        }
        ("configs", [id]) => to_value(store.configs(&credential, &id.parse()?)?)?,
        ("grant", [id]) => to_value(store.issue_agent(&credential, &id.parse()?)?)?,
        ("revoke", [id]) => {
            store.revoke(&credential, &id.parse()?)?;
            serde_json::json!({"revoked":true})
        }
        ("state", [id]) => to_value(store.state(&credential, &id.parse()?)?)?,
        ("save-state", [id, revision, path]) => to_value(store.save_state(
            &credential,
            &id.parse()?,
            revision.parse()?,
            &json_file(path)?,
        )?)?,
        ("clear-state", [id]) => {
            store.clear_state(&credential, &id.parse()?)?;
            serde_json::json!({"cleared":true})
        }
        ("history", [id]) => to_value(store.history(&credential, &id.parse()?)?)?,
        ("append-history", [id, path]) => {
            to_value(store.append_history(&credential, &id.parse()?, &json_file(path)?)?)?
        }
        ("list", [id]) => to_value(store.records(&credential, &id.parse()?, 100)?)?,
        ("list", [id, limit]) => {
            to_value(store.records(&credential, &id.parse()?, limit.parse()?)?)?
        }
        ("get", [id, record]) => {
            to_value(store.get(&credential, &id.parse()?, &record.parse()?)?)?
        }
        ("propose", [id, path]) => {
            to_value(store.propose(&credential, &id.parse()?, &json_file(path)?)?)?
        }
        ("remember", [id, path]) => {
            to_value(store.remember(&credential, &id.parse()?, &json_file(path)?)?)?
        }
        ("verify", [id, record, path]) => to_value(store.verify(
            &credential,
            &id.parse()?,
            &record.parse()?,
            &json_file::<Vec<EvidenceRef>>(path)?,
        )?)?,
        ("forget", [id, record]) => {
            store.forget(&credential, &id.parse()?, &record.parse()?)?;
            serde_json::json!({"forgotten":true})
        }
        ("recall", [id, query]) => {
            to_value(store.recall(&credential, &id.parse()?, &RecallQuery::new(query))?)?
        }
        ("recall-json", [id, path]) => {
            to_value(store.recall(&credential, &id.parse()?, &json_file(path)?)?)?
        }
        _ => return Err(HELP.into()),
    };
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}
