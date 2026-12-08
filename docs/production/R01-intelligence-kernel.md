# R01 — Intelligence kernel (0.4.0-alpha.1 candidate)

**Baseline:** certified Camel 0.3.1 at 35de514a61b17aba94f66e63df529a375043d75e; [certification evidence](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48130801077). The language edition remains 0.2. No release or automatic R02 unlock until the R01 acceptance gate is green.

## Five production tickets

| Ticket | Implementation |
| --- | --- |
| R01-01 | [ADR 0001](../architecture/0001-intelligence-kernel.md), typed versioned identities, transition rules, error classes, event envelopes and compatibility adapter. |
| R01-02 | Bundled SQLite via pinned rusqlite 0.37.0, versioned migrations 001/002, application identity, foreign keys, transactional state/event allocation, scoped queries, WAL where supported and FULL synchronous commits. |
| R01-03 | Paired workflow/task/agent/model/tool/checkpoint operations, redacted diagnostics and logs, monotonic numeric budget snapshots, checkpoint/result artifact inventory. |
| R01-04 | Rust local RunService and opt-in CLI/Studio tracking, run listing/inspection, cursor pages/follow subscription, cooperative cancellation. |
| R01-05 | Validated secret-name references, allowlisted metadata, explicit bounded result capture, SQLite snapshot backup/restore, migration and concurrency regression tests. |

## Offline demonstration

Use a fresh private directory for your database. No model endpoint is necessary for the programming example.

```powershell
New-Item -ItemType Directory -Force .camel | Out-Null
cargo run --manifest-path runtime/Cargo.toml --locked -- run Camel/examples/programming_core.camel --kernel-db ./.camel/runs.sqlite --capture-result --json -- 6
cargo run --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite list
```

The run ID is printed to stderr, and the original JSON result remains on stdout. Close the process, then reopen by ID:

```powershell
$run = (cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite list | ConvertFrom-Json)[0].id
cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite inspect $run
cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite events $run
$artifact = (cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite artifacts $run | ConvertFrom-Json)[0].id
cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite export $run $artifact
cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs.sqlite backup ./.camel/runs-backup.sqlite
cargo run --quiet --manifest-path runtime/Cargo.toml --locked -- runs ./.camel/runs-backup.sqlite restore ./.camel/runs-restored.sqlite
```

Without `--capture-result`, only a result artifact's metadata is retained. Studio uses metadata-only mode when launched with `CAMEL_KERNEL_DB` set to the same absolute database path; its existing worker protocol and normal output remain intact. Unset the variable to restore legacy non-persistent behavior.

## Run service contract

A tracked call creates the run and first event, enters running state, then wraps the ordinary Engine. Each observed event allocates its next sequence inside an immediate transaction. Concurrent processes open independent SQLite connections to the same file; the journal is authoritative and consumers page after their last sequence. `events <id> [after]` reads up to 1000 rows and returns next_sequence and complete. `follow <id> [after]` polls, writes JSON lines, and exits when the terminal event is consumed. Use Ctrl+C for unfinished runs.

`cancel <id>` requests cancellation; an attached worker polls every 50ms and signals its existing cooperative token. Completion can win a race with cancellation. Running blocking external model/tool calls are not forcibly killed; no cancellation is falsely reported before the interpreter stops. A hard-killed process leaves nonterminal evidence. R02 owns durable leases, recovery, reconciliation and retry, not this milestone.

## Safety and privacy

The local DB and its WAL/SHM and backups can contain sensitive explicitly captured result JSON. Use a private OS-controlled directory; no at-rest encryption, authentication service, or automatic secret scrubbing is claimed. User-defined text, source/paths, arguments, prompt/tool payloads, credentials and log/diagnostic text never enter the metadata journal. The legacy observer and existing checkpoint/cassette files still retain their original behavior and may contain sensitive content. `SecretRef` validates an environment-variable name only; secrets are not resolved or persisted by the kernel. Result JSON capture is explicit and limited to one MiB; unsupported or oversized captures fail closed. Only checkpoint metadata is indexed (not checkpoint bytes); existing cassette/evaluation files are not yet imported as payloads. IDs are not authorization tokens. Access is limited by the OS account/file ACLs, not a multi-tenant service.

Backup/restore use SQLite snapshotting and integrity/FK checks; never copy a live SQLite DB without its WAL. Existing output paths are refused. Restored historical nonterminal runs are evidence, not automatically restarted. Use the application API rather than hand-editing the database.

## Acceptance and evidence

Required: 100 real fixture workflow runs with unique IDs and ordered terminal journals; reopen and backup/restore retain them; prior schema migrates; independent concurrent writers preserve sequences and state legality; cancellation and sensitive-payload cases; real CLI restart/export; Studio worker compatibility; existing locked Windows/Linux runtime and package checks. The native installer lifecycle remains version-independent but the 0.3.1 release certification workflow is intentionally limited to the certified baseline.

Hosted dependency-resolution evidence: [R01 lock resolution run](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48135098096). Only new SQLite-related packages were introduced; the resolved runtime and Studio locks were applied. The helper branch is not part of the product. All native compile/test checks on the final candidate remain required.
