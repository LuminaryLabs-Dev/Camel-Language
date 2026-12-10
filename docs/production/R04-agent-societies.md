# R04 — Agent Societies (0.5.0-alpha.1 candidate)

Baseline: R03 merged at 3aeedc2937fcae36204a0e0c02ceb4076b28dddb after green candidate gates. Language edition remains 0.2.

## Work tickets

| Ticket | Implementation |
| --- | --- |
| R04-01 | Typed native action journal and sealed flow registry inspired by CamelPro-Harness. |
| R04-02 | Validate dependency DAGs, typed workflow handoffs, cycles, fan-out, and bounded parallel waves before dispatch. |
| R04-03 | Supervisor/worker role hierarchy, capability attenuation, worst-case per-member and aggregate budget reservations, explicit repair. |
| R04-04 | Operator-defined verifier checks, trusted independent verifier interface, immutable durable job links, gated artifact export. |
| R04-05 | Shared runtime/CLI/Studio, bundled typed Camel 0.2 contracts, offline fixture and migration example. |

## Offline demonstration

The example needs no live model. It intentionally produces a wrong initial artifact, repairs it using a named workflow, then runs a reviewer and supervisor. The model-backed acceptance fixture executes five distinct declared agents against a deterministic mock provider and proves planning concurrency. Neither fixture is a real inference quality benchmark.

```powershell
New-Item -ItemType Directory -Force .camel | Out-Null
camel society compile Camel/examples/agent_society.camel Camel/examples/agent_society.flow.json .camel/society-registry.json
$result = camel society run Camel/examples/agent_society.camel .camel/society-registry.json .camel/society.sqlite | ConvertFrom-Json
camel society report .camel/society.sqlite $result.id
camel society events .camel/society.sqlite $result.id
camel society artifact .camel/society.sqlite $result.id
```

The compiler checks the analyzed source and every imported declaration, validates the graph, and emits a runtime-version/source-digest-bound registry. Use the same source checkout/path at run time; recompile after changes. An existing registry output file is never overwritten. The registry is operator-controlled configuration, not a cryptographic publisher signature or an authorization token. Keep sensitive inputs outside Git.

Studio: open the same Camel source, Run, choose Run agent society, select the compiled registry and a private SQLite path. The registry owns workflow selection and arguments. Select explicit capability approvals. The Studio worker calls the same runner. Standalone durable-job and legacy checkpoint/cassette options cannot be combined. An optional R03 memory grant can bind to its matching declared member; CLI and Studio accept one agent-only grant, the Rust embedding API supports separate grants for multiple members.

## Typed graph and delegation contract

Flow version 1 includes a unique name, root supervisor, members, tasks, bounded parallelism/fan-out, action and repair reservations, wall deadline, publication source/supervisor/evidence/checks. Each task has an exact Camel workflow signature; literals are checked against the declared parameter type. A dependency handoff must reference a declared direct dependency whose return type exactly matches the parameter. Validate all tasks and delegation paths before execution. The supervisor task must transitively join all other tasks. At most 32 members/tasks and 8 concurrent workers; one running task per member per wave. Ready tasks are sorted and results joined in stable order. Actual journal arrival order records concurrency.

The host approves root capabilities. Child grants must be subsets of their parents, and each member's own reserved task attempts plus child reservations fit inside its budget. The whole root must fit the host's limits. Each attempt uses existing Engine limits and a fresh R02 job, with a shared cooperative cancellation token. Reserve for all declared repairs in advance; do not oversubscribe steps, task, tool or token budgets. Token accounting remains provider-reported; a provider may exceed its requested cap before the engine detects it. Blocking calls can outlive cancellation/deadline, but the society gate cannot accept after its deadline. Models can only call the member's designated declaration. Source/host code is trusted, and capability checks are not an OS sandbox.

A member with an attached memory grant uses the R03 agent-only session bound by declaration; no owner grant enters the runtime. Member scope/identity is not inferred from model output. Handoffs explicitly carry data between authorized members. Model overrides are operator-supplied. Never use graph inputs or output to store credentials. Repair-enabled members cannot hold write, network, shell or microphone capabilities. A repair is a new, expressly configured job following a successful execution whose deterministic verifier rejected its output; it is not a retry of an uncertain external intent. The repair signature is the original arguments followed by the prior output and string[] failed-check IDs. If the durable job fails or is blocked, stop the graph; do not repeat it automatically.

## Acceptance and publication

Predicates: JSON-pointer equality, contains, nonempty, or an explicitly registered independent Rust verifier. The embedding application supplies verifier code; CLI/Studio provide built-ins only. Missing or failing verifier blocks acceptance. Reviewer/supervisor values are advisory unless a trusted contract explicitly checks them. Publication requires at least one source-artifact check. A final accepted report includes the source task and successful job, registry/source digests, all contributing task evidence digests and passing verification receipts. Export rechecks the report digest and linked durable results. A failed or interrupted society has no exportable verified artifact. This is a local evidence gate, not proof of product quality, remote deployment or an external permission to publish.

Schema 005 persists graph identity, registry, dispatch links and typed ordered events. Every attempt has its own R02 job ID and receipt ledger. Abrupt process interruption leaves the society running with inspectable child jobs. R04 does not autonomously restart a graph, take over its leases or redispatch completed effects. Inspect the journal, reconcile child jobs through R02; automated project scheduling/recovery is a later milestone. Do not blindly start a new society to recover a crashed one. SQLite backup copies cannot dispatch, but authorized local operators can inspect sealed artifact evidence. Durable results may contain sensitive data; memory deletion does not erase historical receipts. No at-rest encryption or secure deletion claim.

## CamelPro migration reference

Reviewed CamelPro-Harness at `1a4260f11408d7700d8e8defb678dbf6b9b78856`: static flow registry, typed plan/read/validate/finalize action loop, explicit rejection budgets and owner-set evidence criteria. The R04 flow replaces a single sequential replay with typed graph nodes. PLAN_GOAL maps to planning workflows, READ_FILES to explicitly granted research workflows, VALIDATE to operator-defined verifier predicates, FINALIZE to the sealed local artifact gate. Rejection allowance maps to explicit repair entries; model-selected criteria cannot rewrite the gate. The synthetic offline example is a fresh fixture; no harness code, private inputs, credentials or run artifacts are imported. No downstream repository mutation.

## Acceptance

Required: five actual agent declarations using a deterministic mock provider, two concurrent initial planners, a rejected build and repaired result, independently checked artifact, mandatory-versus-advisory reviewer behavior, blocked exhausted repair and denied export, preflight cycle/fan-out/type/grant/aggregate-budget rejection, runtime denial of cross-agent calls and unapproved writes, CLI and Studio worker parity and reopen/export. Existing R01/R02/R03 regression tests and final native distribution remain mandatory. Attach exact candidate evidence before acceptance and merging. No new language grammar or public release.

### Windows acceptance follow-up

Candidate `b5dfe8717527ceac144d025b6ee30dd03e75be2e` passed Linux, Studio and library manager checks, but Windows runtime/distribution runs intermittently blocked the society CLI or parallel planning fixtures. See [distribution failure](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48443552552/job/148801209427) and [Windows runtime failure](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48443552583/job/148801209845). Original logs omit the underlying task error class, so they do not establish a unique root cause. Code inspection identified a real R02 completion/heartbeat race: a renewal could run after terminal commit released its lease and cancel the shared society token. Join the heartbeat before the final fenced renewal and commit; retain genuine stale-owner rejection. Add a deterministic in-flight renewal regression test, retain all society assertions and increase only the mock planning rendezvous timeout from 10 to 60 seconds under the existing 120-second society wall deadline. Reports now expose redacted failure classes; test failures print the synthetic report. No verifier, delegation or fencing gate is disabled. Exact-candidate validation remains required.
