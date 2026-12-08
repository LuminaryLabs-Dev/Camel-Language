# ADR 0001 — Local intelligence kernel contract v1

Status: proposed R01 candidate; contract boundary committed before persistence.

Baseline: certified 0.3.1, 35de514a61b17aba94f66e63df529a375043d75e; [release certification](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48130801077). Target 0.4.0-alpha.1; language edition remains 0.2.

## Decision

Use a local SQLite database as the source of truth for opt-in tracked runs, with one writer transaction per event and state change. No network daemon, no inference dependency, no change to the normal interpreter/observer API. Typed opaque versioned IDs contain a 128-bit random value and distinct namespaces. Database uniqueness constraints reject collisions; IDs are not secrets or authentication tokens.

Run states: created -> running or cancelled/failed; running -> cancel_requested/succeeded/failed/cancelled/interrupted; cancel_requested -> terminal (a completed operation may win a cancellation race). Terminal states cannot transition. A crashed process leaves nonterminal evidence; R01 must not infer success, silently restart an effect, or pretend that a cancel request killed a process. Explicit recovery and effect reconciliation belong to R02.

Event envelope v1 contains run ID, sequence (starts at one), UTC epoch milliseconds and typed data. Sequence is authoritative, not wall-clock time or thread completion order. Operations are paired by their legacy observer ID only within a run; the store allocates durable TaskId/AgentId/EffectId. Workflow and task operations map to task identities, agent invocations to agent identities, model/tool invocations to effect identities. Checkpoint and output artifacts get ArtifactId. The adapter strips all arbitrary text and paths. Event IDs are not replay idempotency keys. Budgets contain numeric usage/limits, not prompts.

Legacy ExecutionEvent, Host, Engine, cassette and checkpoint formats remain unchanged. Kernel errors have a closed ErrorClass vocabulary; interpreter errors are adapted conservatively (no message text persisted). SecretRef is only a validated environment-variable name, not a secret manager. By default no logs, arguments, prompts, tool data, diagnostics text, credentials or unreviewed results are persisted. Explicit artifact content export is sensitive and opt-in; never claim DB encryption or secure deletion.

## Acceptance

R01-01 strict identity validation and transition tests, serde compatibility; R01-02 SQLite schema/migrations and transactional allocation; R01-03 shared redacted event adapter; R01-04 local run service/CLI; R01-05 backup/restore and redaction. Final R01 requires 100 retained runs, ordered per-run events, concurrent-writer invariants, migration and backup/restore, existing conformance and CLI. No live inference required for pure code. R02 durable execution is out of scope.
