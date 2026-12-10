//! R01-01: versioned local kernel contract; no database or model dependency.
use crate::language::ExecutionEvent;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

pub const CONTRACT_VERSION: u32 = 1;
pub type KernelResult<T> = std::result::Result<T, KernelError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    InvalidInput,
    NotFound,
    Conflict,
    InvalidTransition,
    Cancelled,
    Deadline,
    Budget,
    Approval,
    Execution,
    Persistence,
    IncompatibleSchema,
    SensitivePayload,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KernelError {
    pub class: ErrorClass,
    pub message: String,
}

impl KernelError {
    pub fn new(class: ErrorClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.class, self.message)
    }
}

impl std::error::Error for KernelError {}

macro_rules! identity {
    ($name:ident, $prefix:literal) => {
        #[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn from_hex(hex: &str) -> KernelResult<Self> {
                if hex.len() != 32
                    || !hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(KernelError::new(
                        ErrorClass::InvalidInput,
                        "invalid identity",
                    ));
                }
                Ok(Self(format!("{}{}", $prefix, hex)))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = KernelError;

            fn from_str(value: &str) -> KernelResult<Self> {
                let hex = value.strip_prefix($prefix).ok_or_else(|| {
                    KernelError::new(ErrorClass::InvalidInput, "incorrect identity namespace")
                })?;
                Self::from_hex(hex)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                String::deserialize(deserializer)?
                    .parse()
                    .map_err(serde::de::Error::custom)
            }
        }
    };
}

identity!(RunId, "run_v1_");
identity!(JobId, "job_v1_");
identity!(SocietyId, "society_v1_");
identity!(ProjectId, "project_v1_");
identity!(ProjectPassId, "pass_v1_");
identity!(TaskId, "task_v1_");
identity!(AgentId, "agent_v1_");
identity!(ScopeId, "scope_v1_");
identity!(MemoryId, "memory_v1_");
identity!(GrantId, "grant_v1_");
identity!(EffectId, "effect_v1_");
identity!(ArtifactId, "artifact_v1_");

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Created,
    Running,
    CancelRequested,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::CancelRequested => "cancel_requested",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }

    /// Cancellation is a request, not a claim that execution has stopped.
    /// Interrupted runs cannot be resumed in R01; durable recovery belongs to R02.
    pub fn allows(self, next: Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Created,
                Self::Running | Self::Cancelled | Self::Failed
            ) | (
                Self::Running,
                Self::CancelRequested
                    | Self::Succeeded
                    | Self::Failed
                    | Self::Cancelled
                    | Self::Interrupted
            ) | (
                Self::CancelRequested,
                Self::Succeeded | Self::Failed | Self::Cancelled | Self::Interrupted
            )
        )
    }
}

impl FromStr for RunState {
    type Err = KernelError;

    fn from_str(value: &str) -> KernelResult<Self> {
        match value {
            "created" => Ok(Self::Created),
            "running" => Ok(Self::Running),
            "cancel_requested" => Ok(Self::CancelRequested),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "interrupted" => Ok(Self::Interrupted),
            _ => Err(KernelError::new(
                ErrorClass::InvalidInput,
                "unknown run state",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Workflow,
    Task,
    Agent,
    Model,
    Tool,
    Checkpoint,
    Other,
}

impl OperationKind {
    pub fn legacy(kind: &str) -> Self {
        match kind {
            "workflow" => Self::Workflow,
            "task" => Self::Task,
            "agent" => Self::Agent,
            "model" => Self::Model,
            "tool" => Self::Tool,
            "checkpoint" => Self::Checkpoint,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EntityId {
    Task { id: TaskId },
    Agent { id: AgentId },
    Effect { id: EffectId },
}

/// Allowlisted event data only. Never serialize source text, model/tool payloads,
/// log text, arguments, credentials, file paths, or arbitrary diagnostics.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventData {
    State {
        from: Option<RunState>,
        to: RunState,
        error: Option<ErrorClass>,
    },
    OperationStarted {
        operation: u64,
        kind: OperationKind,
        entity: EntityId,
    },
    OperationFinished {
        operation: u64,
        entity: EntityId,
        success: bool,
        elapsed_ms: u64,
    },
    Budget {
        tokens_used: u64,
        tokens_limit: u64,
        tool_calls_used: u64,
        tool_calls_limit: u64,
        elapsed_ms: u64,
        deadline_ms: u64,
    },
    LogRedacted,
    Checkpoint {
        artifact: ArtifactId,
    },
    Artifact {
        artifact: ArtifactId,
        kind: ArtifactKind,
        bytes: u64,
    },
    Diagnostic {
        class: ErrorClass,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Result,
    Checkpoint,
    Evaluation,
    Cassette,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub version: u32,
    pub run_id: RunId,
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub data: EventData,
}

/// Internal adapter preserves the public ExecutionEvent / observer API. Operation
/// identities are allocated transactionally by the store, scoped to one run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Observation {
    Started {
        operation: u64,
        kind: OperationKind,
    },
    Finished {
        operation: u64,
        success: bool,
        elapsed_ms: u64,
    },
    Data(EventData),
}

impl From<ExecutionEvent> for Observation {
    fn from(event: ExecutionEvent) -> Self {
        match event {
            ExecutionEvent::Started { id, kind, .. } => Self::Started {
                operation: id,
                kind: OperationKind::legacy(&kind),
            },
            ExecutionEvent::Finished {
                id,
                success,
                elapsed_ms,
            } => Self::Finished {
                operation: id,
                success,
                elapsed_ms,
            },
            ExecutionEvent::Budget {
                tokens_used,
                tokens_limit,
                tool_calls_used,
                tool_calls_limit,
                elapsed_ms,
                deadline_ms,
            } => Self::Data(EventData::Budget {
                tokens_used: tokens_used as u64,
                tokens_limit: tokens_limit as u64,
                tool_calls_used: tool_calls_used as u64,
                tool_calls_limit: tool_calls_limit as u64,
                elapsed_ms,
                deadline_ms,
            }),
            ExecutionEvent::Log { .. } => Self::Data(EventData::LogRedacted),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub version: u32,
    pub id: RunId,
    pub state: RunState,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub last_sequence: u64,
    pub error: Option<ErrorClass>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SecretRef {
    /// Name only; the kernel never resolves or persists secret values.
    name: String,
}

impl<'de> Deserialize<'de> for SecretRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            name: String,
        }
        Self::new(&Wire::deserialize(deserializer)?.name).map_err(serde::de::Error::custom)
    }
}

impl SecretRef {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn new(name: &str) -> KernelResult<Self> {
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || !name.as_bytes()[0].is_ascii_uppercase()
        {
            return Err(KernelError::new(
                ErrorClass::InvalidInput,
                "invalid secret reference",
            ));
        }
        Ok(Self { name: name.into() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_namespaces_and_json_are_strict() {
        let hex = "1234567890abcdef1234567890abcdef";
        let run = RunId::from_hex(hex).unwrap();
        assert_eq!(run.to_string().parse::<RunId>().unwrap(), run);
        assert!(run.to_string().parse::<TaskId>().is_err());
        assert!(RunId::from_hex("invalid").is_err());
        assert!(serde_json::from_str::<RunId>("\"run_v1_BAD\"").is_err());
        assert_eq!(
            serde_json::from_str::<RunId>(&serde_json::to_string(&run).unwrap()).unwrap(),
            run
        );
    }

    #[test]
    fn terminal_states_are_immutable_and_cancel_is_cooperative() {
        assert!(RunState::Created.allows(RunState::Running));
        assert!(!RunState::Created.allows(RunState::Succeeded));
        assert!(RunState::Running.allows(RunState::CancelRequested));
        assert!(RunState::CancelRequested.allows(RunState::Succeeded));
        for terminal in [
            RunState::Succeeded,
            RunState::Failed,
            RunState::Cancelled,
            RunState::Interrupted,
        ] {
            assert!(terminal.terminal());
            assert!(!terminal.allows(RunState::Running));
        }
    }

    #[test]
    fn observer_drops_sensitive_log_and_unknown_operation_names() {
        assert_eq!(
            Observation::from(ExecutionEvent::Log {
                text: "secret".into()
            }),
            Observation::Data(EventData::LogRedacted)
        );
        assert_eq!(OperationKind::legacy("secret"), OperationKind::Other);
        assert!(SecretRef::new("CAMEL_LM_TOKEN").is_ok());
        assert!(SecretRef::new("a secret value").is_err());
    }
}
