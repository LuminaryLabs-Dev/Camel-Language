# R02 — Durable execution (0.4.0-alpha.2 candidate)

Baseline: R01 accepted at 3274862fa489fed12cfabcfae07369b17247db9f. Language edition remains 0.2. R02 does not publish a release or integrate StitchLM.

## Production tickets

| Ticket | Deliverable |
|---|---|
| R02-01 | Durable job v1, SHA-256 source/invocation/configuration fingerprints, schema migration 003, stable job IDs and linked R01 attempt IDs. |
| R02-02 | Transactional effect intent, immutable confirmed outcome/receipt digest, conservative uncertainty and explicit reconciliation. |
| R02-03 | Durable queue, fenced generation/token lease, heartbeat, persisted cancellation, retry cap/delay, wall deadline and cumulative execution budgets. |
| R02-04 | Durable checkpoint snapshots, task lineage, quiescent entry-workflow checkpoint, suspend and timed availability. |
| R02-05 | Identity-based replay independent of parallel arrival order; unchanged legacy v1 checkpoint/cassette execution. Explicitly refuse mixing formats. |

## Run and resume (PowerShell)

Create a private directory and use the release executable or `cargo run --manifest-path runtime/Cargo.toml --locked --`. This example assumes a workflow containing a direct entry checkpoint.

```powershell
New-Item -ItemType Directory -Force .camel | Out-Null
camel run Camel/examples/durable_wait.camel --durable --kernel-db .camel/jobs.sqlite --suspend-ms 0 --json
$jobs = camel jobs .camel/jobs.sqlite list | ConvertFrom-Json
$id = $jobs[0].id
camel jobs .camel/jobs.sqlite inspect $id
camel run Camel/examples/durable_wait.camel --kernel-db .camel/jobs.sqlite --resume-job $id --json
camel jobs .camel/jobs.sqlite result $id
```

`--enqueue` persists the job without starting execution. Workers are explicit foreground invocations, not a background scheduler; use the same source path, workflow arguments, approvals, model configuration and limits to claim it. Default lease 30 seconds; max 5 attempts; retry delay 0; wall deadline 600 seconds including queue time, waits and process downtime. Adjust at creation using `--lease-ms`, `--max-attempts`, `--retry-delay-ms`, `--timeout-seconds`; supply the same policy when resuming. Step and task budgets charge actual recomputation; tool dispatches and confirmed model usage persist and receipt replay does not re-charge dispatch/usage. The original interpreter also enforces per-attempt/logical limits.

Studio: open the Camel file, press Run, check Durable job in the capability approval dialog, specify a private SQLite path, and optionally set suspend-at-checkpoint and wait milliseconds. Copy the logical job ID from Console or the suspended result. Paste that ID and repeat the same workflow, args, approvals and model configuration on the next run. Studio defaults match CLI defaults. For manual reconciliation or detailed persisted history, use the CLI; no separate Studio recovery engine exists.

## Recovery rules

A process kill leaves the last committed state and effect ledger in SQLite. A live lease cannot be stolen. After expiry, `camel jobs <db> recover <id>` marks the old linked R01 attempt interrupted and returns queued, suspended, blocked, failed or cancelled status as appropriate. A subsequent explicit resume claims the next fenced generation. A checkpoint is an atomic JSON-safe snapshot at a direct entry statement; it cannot capture live task handles, audio or callable values. On restart, re-execute from the last safe checkpoint (or entry if none) and replay confirmed receipts by segment and task lineage. An explicit timed suspension becomes claimable at the persisted availability time; it does not run automatically. Hard interruption is distinct from a normal workflow error (terminal). Never reset a job by deleting its DB.

```powershell
camel jobs .camel/jobs.sqlite recover $id
camel jobs .camel/jobs.sqlite effects $id
camel jobs .camel/jobs.sqlite events $id
camel jobs .camel/jobs.sqlite cancel $id
```

A confirmed effect is immutable and never re-dispatched in the same job. Trusted pure tools, clock reads and audio-load reads may safely repeat an unconfirmed intent. Model, microphone and non-pure registered tools are conservative external effects: if intent committed but result did not, the system cannot know whether the effect happened. It blocks; do not infer that an expired lease proves the external action did not occur. Automatic provider retries are disabled on uncertain durable effects. Only after independently verifying the former worker is stopped and the remote outcome, an operator may explicitly reconcile:

```powershell
# Independently confirmed the action did not happen:
camel jobs .camel/jobs.sqlite reconcile $id "0/1" --not-executed --old-worker-stopped
# Independently confirmed completion, with actual result JSON in receipt.json:
camel jobs .camel/jobs.sqlite reconcile $id "0/1" --completed receipt.json --old-worker-stopped
```

Use the actual effect key from `effects`, not the example key. Model reconciliation requires the actual provider message and usage.total_tokens. A reconciled completion is a recorded operator assertion, not proof supplied by the provider. If the outcome cannot be established, leave the job blocked. Cancellation is cooperative, persists across restart, and does not erase an uncertain effect or undo confirmed work. Remote blocking calls can return after a wall deadline/cancellation; record a valid returned receipt before ending the job. Fencing governs local DB writes, not arbitrary remote transactions.

## Identity and compatibility

The durable spec hashes the compiled program shape, entry and argument JSON, working root, runtime version, provider identity, selected model overrides, approvals, recording settings and limits. A changed spec is rejected before acquiring a lease. Logical effect keys derive from checkpoint segment, spawn lineage and per-lane call ordinal; request digest rejects different semantic requests under the same identity. For model calls, the dynamic remaining-token cap is excluded from request identity because the scheduling-dependent cap is enforced on dispatch. No claiming cross-version recovery. Existing positional v1 cassettes and file checkpoints continue unchanged in legacy mode; they are not silently converted into durable evidence. There is no safe migration of a v1 positional receipt into an arbitrary parallel job.

## Sensitive storage

Opt-in durable execution persists checkpoint scopes/logs, actual effect results, provider messages and final results (up to 16 MiB per serialized payload), unlike R01 metadata-only mode. Keep the database, WAL and snapshots private; no encryption, scrubbed output guarantee or remote sandbox is claimed. Requests are hashed, not stored raw; input hashes are not a secret vault. `env()` permits only CAMEL_LM_MODEL in durable mode; other environment reads fail closed; provider credentials stay host-side. Do not pass secrets as workflow data, logs or tool output. An unsupported value or oversized outcome is not silently discarded. The existing `runs backup`/restore mechanism preserves inspectable history but disables durable execution in copies to prevent forked effect ledgers. Never clone an active database by file copy. Custom embedded providers must opt in via stable `ModelProvider::durable_identity`; trust the registered handler's Pure capability only if it has no external side effects.

## Acceptance

Native process-kill suite exercises 33 distinct boundaries (8 phases across four segments plus final-result commit) and a separate actual multi-agent interpreter kill after both model receipts. The suite verifies external dispatch count, immutable receipts, ordered events, checkpoint retention, blocked reconciliation, lease fencing, reordering of receipt arrival, persistent cancellation/deadlines/retry/step budgets, backup-copy refusal, and CLI and real Studio worker suspend/resume. Full acceptance requires the exact candidate's Windows/Linux runtime and Studio checks, library manager, distribution and fresh main evidence. No test is a live external inference benchmark; provider fixture responses are deterministic. Hosted results must be attached before claiming acceptance.

### Windows acceptance follow-up

Initial candidate `8cfa5810a2466e7c8831549efad5c5a714a703ec` passed the [Linux runtime and Studio jobs](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48150879153), [library manager](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48150879004), and [native Windows distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48150879216). The independent [Windows runtime job](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48150879153/job/147777360125) failed the 33-boundary test with `durable execution lease lost` at effect/checkpoint boundaries, while the other seven durable integration tests passed. The low-level fixture previously used a 700 ms lease with only per-segment renewals; that is insufficient headroom for Windows synchronous filesystem/SQLite operations under concurrent runner load. The process-kill fixtures now use an 8-second lease and an independent 250 ms heartbeat while the worker is live, and the timeout for observing actual expiry is derived from the persisted lease. The heartbeat stops before terminal commit or dies with the child process. Short-lease tests for budget, cancellation and stale-owner fencing retain the original 700 ms lease. All 33 kill points, explicit reconciliation, exact effect counts, receipt immutability, and expiry checks remain unchanged. No production lease/fencing changes or skipped tests. Fresh exact-candidate Windows and Linux acceptance is required.

### R02 candidate accepted and merged

PR #14's exact head `ea29fdb3fcaff2cc2df9997abb0498e83536ebf5` passed [runtime/Studio](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48423449262), [library manager](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48423449394), and [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48423449230). Both native runtime logs contain all 33 distinct successful process-kill boundaries plus successful multi-agent recovery. Merged as [17f7350](https://github.com/LuminaryLabs-Dev/Camel-Language/commit/17f7350dc589db6eafa267ee4fac86fe6007aba0). Exact-main [runtime](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48436211973), [library](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48436212057), [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48436212135) are the final baseline checks. Finish or explicitly reconcile existing alpha.2 jobs before upgrading: the durable specification binds runtime version, so a new release must not silently resume an incompatible old job.
