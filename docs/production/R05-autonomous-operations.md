# R05 — Autonomous Operations (development checkpoint)

Baseline: R04 candidate c01a3303bc967abd8db6034bd6688cc656ad9acf. The R04 Windows distribution check passed but the independent Windows runtime R02 lease test failed. R05 is stacked on R04; do not merge to main until R04 and R05 both pass their exact native acceptance gates. No language edition, package-version or public release change in this checkpoint.

## R05-01/02/03: persistent project control plane

Schema 006 extends the existing kernel database; the shared Rust ProjectStore uses BEGIN IMMEDIATE transactions. The operator creates an opaque ProjectId with an optional fixed UTC millisecond interval and first due timestamp, a display name, and a lifetime maximum number of passes. An event is an explicit operator-supplied idempotency key (no payload or credentials). Duplicate events cannot create another pass, even after restart. At insertion, pending events are bounded to 1000 and the remaining pass allowance. Enqueue is not a pass reservation; a scheduled claim may consume remaining allowance before a queued event is claimed. The oldest due scheduled slot or event wins; schedule wins ties. A late poll coalesces missed intervals into one claim, preserving cadence. This is a caller-driven tick API, not a background scheduler or external event listener.

Claims reserve one pass from the lifetime allowance atomically, including later abandoned passes. The partial unique index permits only one unresolved pass per project across independent connections/processes. Every renewal and release checks the specific project/pass identity and unexpired lease. A pause prevents new claims, not work already running. Retirement is terminal and requires no unresolved pass. Expiry never transfers execution authority: it returns RecoveryRequired until an operator independently confirms the former worker is stopped and external effects reconciled, then explicitly abandons that pass. Abandonment does not refund budget or replay its trigger. No worker may treat a lease as an OS sandbox or authentication credential. Clock changes can affect lease timing; hosts must maintain a reliable clock. Store snapshots preserve inspectable records but disable project mutations along with the existing durable/memory/society guards. Schema 006 also inherits the disabled state when migrating a database already marked non-dispatchable by R02–R04.

A released pass is only an acknowledged quiescent control-plane pass, NOT a successful or verified society run. No API in this checkpoint marks an artifact verified or advances a checkpoint.

## Remaining work

- R05-04/05: bind a project pass to a society identity before any dispatch, verify linked R02 receipts/R04 artifact, persist monotonic checkpoint revisions and structured operator-owned objectives; ambiguous crash state must block work.
- R05-06/07: cumulative worst-case reservations for tokens/tools/steps/wall budgets, independent evidence gate and immutable verified handoff, safe artifact export.
- R05-08: shared CLI and Studio project operations, operator tick loop and cancellation/heartbeat lifecycle, external event adapter with authorization.
- R05-09: actual native process-kill and restart fixtures spanning project claim, child dispatch, verification, commit and export; no double effect or overlapping pass; cross-platform acceptance and native distribution.

## Acceptance for this checkpoint

Run cargo fmt and clippy on runtime, then cargo test --manifest-path runtime/Cargo.toml --locked --test project_operations -- --nocapture. The ordinary runtime suite also exercises the private deterministic expiry/fencing regression, and earlier-schema migration. Test duplicate event delivery, simultaneous independent connections, paused/retired projects, overdue schedule coalescing, stale lease, pass-budget exhaustion, namespace isolation, reopen/pagination and non-dispatchable backups. Native Windows/Linux/Studio/distribution checks remain outstanding until actual logs pass.
