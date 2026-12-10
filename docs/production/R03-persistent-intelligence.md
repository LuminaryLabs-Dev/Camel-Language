# R03 — Persistent Intelligence (0.4.0 candidate)

## Scope and tickets

Baseline: R02 merged after all exact-candidate acceptance checks. Keep the Camel 0.2 edition and R01/R02 behavior for unbound programs. No public release or StitchLM change.

| Ticket | Implementation |
|---|---|
| R03-01 | Persistent agent identity, owner/project-scoped grants, versioned configuration, active/paused/retired lifecycle, compare-and-swap state revisions, bounded state/config/history references. |
| R03-02 | Typed working, episodic, semantic and procedural memory, immutable origin, proposed/recorded/verified status, owner-attested evidence, timestamps, TTL, forget and state clearing. |
| R03-03 | SQLite indexed lexical retrieval, deterministic ranking and verified/kind filters, bounded context assembly, citation envelopes, optional caller-supplied local embedding adapter. |
| R03-04 | Rust memory service, owner and agent CLI, typed recall/propose/state/history tools, distinct runtime approvals, shared Studio and durable binding. |
| R03-05 | Stabilize the bundled typed source API and 0.2 conformance. A native declaration prototype is documented below, not a new parser feature. |

## Local provisioning and example (PowerShell)

Build the 0.4.0 candidate and use its executable. Keep all sensitive data outside any published or shared repository. Scope creation is a trusted local OS-account operation; the owner token and agent token are returned only at issuance. The example holds credentials in process variables, not source or command-line arguments.

```powershell
New-Item -ItemType Directory -Force .camel | Out-Null
$db = Join-Path $PWD ".camel\memory.sqlite"
$owner = camel memory $db init developer compiler | ConvertFrom-Json
$env:CAMEL_MEMORY_TOKEN = $owner.token
$agent = camel memory $db agent-create BuildDoctor | ConvertFrom-Json
$worker = camel memory $db grant $agent.id | ConvertFrom-Json

$env:CAMEL_MEMORY_TOKEN = $worker.token
$proposal = camel run Camel/examples/persistent_build.camel --workflow ProposeFix --memory-db $db --approve memory-write --json -- "checksum repair normalize line endings" | ConvertFrom-Json
$memoryId = $proposal.value.id

# Only after independently confirming a successful build, attest its evidence.
$env:CAMEL_MEMORY_TOKEN = $owner.token
'[{"source":"local:verified-build-log","locator":"successful rebuild result","sha256":null}]' | Set-Content -Encoding ascii .camel\evidence.json
camel memory $db verify $agent.id $memoryId .camel\evidence.json

# A new process recalls the verified fix, including the actual evidence.
$env:CAMEL_MEMORY_TOKEN = $worker.token
camel run Camel/examples/persistent_build.camel --workflow RecallFix --memory-db $db --approve memory-read --json -- "checksum repair"
# For actual model reasoning, use the configured provider and explicit approvals:
camel run Camel/examples/persistent_build.camel --memory-db $db --approve model --approve memory-read --approve memory-write --json -- "checksum repair"
Remove-Item Env:CAMEL_MEMORY_TOKEN
```

Never treat the sample attestation as proof that a real build passed. Substitute the actual evidence. The automated acceptance uses deterministic mock providers, not a real LLM benchmark.

## Authorization and semantics

A scope has an opaque ScopeId and human labels. Each AgentId is persistent, not the transient R01 operation AgentId. Credentials are random 256-bit bearer secrets; the DB stores their SHA-256 digests. Owner grants cover one scope; worker grants are restricted to one agent. Every API transaction checks the grant and the exact scope/agent. Owner grants are explicitly refused by the runtime binding. Agents cannot create or change grants, configure another identity, verify, remember owner observations, or forget. Cross-project/user and cross-agent operations fail without disclosing foreign records. The owner account is trusted: SQLite/file access is not a multi-user sandbox, and arbitrary host callbacks or OS permissions can bypass API authorization. Use private OS-protected directories.

Agent configuration is revisioned and optionally model-bound. Workers use compare-and-swap state revisions; conflicting writes are rejected. State/history references are explicit, not automatically inferred from model output. History references are opaque and never authorize dereferencing arbitrary run or job IDs. Configuration and state snapshots retain the last 16 revisions, history the last 128 references, per agent. Retirement is terminal. Pausing, configuring, deleting or clearing state invalidates old session bindings; revocation denies the specific grant.

Memory proposals are always proposed, even if the text claims to be verified. Owner remember creates a recorded observation, not a verified fact. Only owner verify with one to four evidence references creates an attestation, preserving origin and links. Verification means the owner attested the evidence, not external validation by the software. Verified records are immutable; use explicit forget and a corrected observation instead of changing the original. References can become unavailable after deletion.

Retrieval indexes normalized Unicode alphanumeric words. Scores count distinct matching query terms, with a verified tie preference and stable ID tie-break. Query terms and index terms are bounded. Filters restrict kind/verification. Scope limit 1,000 memory records and 4 MiB accounted text/provenance/attestation, 64 agents, 256 issued grants. Each body <=4 KiB and state snapshot <=8 KiB. Context budget is a conservative serialized UTF-8 byte allowance, not a claim about exact provider tokenization. Automatic context is verified-only and bounded including its envelope, with state included only if it fits. Explicit recall can include proposed/recorded records, clearly labeled. No automatic external embedding service: an optional trusted Rust adapter reranks the already authorized lexical candidates. Memory is untrusted data in the model message, never an authority to execute actions.

## Studio and durability

Start Studio with an agent-only CAMEL_MEMORY_TOKEN in its environment, open the example, and choose Persistent agent memory and the provisioned database in the run approval dialog. Select scoped memory reads/writes separately from other capabilities. The same Rust Host binding, interpreter, records and durable execution service are used. Owner administration and historical browsing are available through the CLI, not a dedicated Studio memory browser yet.

For durable runs, add --durable --kernel-db .camel/jobs.sqlite. The job fingerprint binds the memory scope, agent, grant, configuration revision and privacy epoch (not the secret). Memory context and explicit reads use the R02 effect ledger; confirmed receipts are replayed and mutations follow the conservative nonrepeatable effect path. Resume requires the same invocation and current grant/epoch; deletion, expiry or configuration changes reject stale jobs. Legacy file checkpoints/cassettes are refused with memory binding. Reconcile uncertain writes rather than blindly redispatching them. Existing alpha.2 jobs are version-bound and not silently upgraded.

## Deletion, retention and backup

Owner forget deletes the live record and its lexical index entries; TTL cleanup happens when an authorized scope is accessed. Reads also filter expired records. Owner clear-state removes current saved state, retained state snapshots and history references and advances state revision. Use lifecycle/retention deliberately. A memory record already sent to a provider, copied into another record/state, logged, exported or captured in durable receipts/checkpoints may remain there. The memory API does not erase independent copies, old SQLite WAL/pages, user-created filesystem copies, or remote provider logs. Kernel backups/restore copies containing schema 4 disable memory access and durable dispatch, preserving raw evidence only. They are not encrypted or secure-erased. Securely handle all copies; do not use this feature for secrets. Forget/expiry invalidates old durable bindings but cannot retroactively retract externally dispatched requests.

## Native syntax prototype (not implemented grammar)

Possible future declaration: memory BuildDoctorMemory { scope = host; recall = verified; ... }. This is design discussion only. Current programs use typed ordinary tools from the local source library; no new edition or published package lock is claimed. Native syntax should be evaluated after the scoped API and fixture semantics are stable.

## Acceptance gate

- Restarted agent recovers identity and state; independent processes propose a build repair, owner attests it, restarted agent uses and cites it, handoff retains evidence.
- Cross-user/project/agent read/write/search/verification/links are denied; owner token cannot bind; revoke/pause/retire and compare-and-swap state/config tested.
- Four memory categories, deterministic lexical and optional local vector ranking, evidence, filtering, serialized context budget, record and byte quotas.
- Forget and expiry remove live records and index terms; snapshot refuses memory access; stale durable resumption is denied.
- CLI and real Studio worker share binding and approvals. Existing R01 and 33-boundary R02 tests and distribution lifecycle remain mandatory.

Hosted evidence must be attached before acceptance, merge or publication. No live inference quality claims.

### R03 candidate accepted and merged

PR #15's head `423d96af40b202508f03373b492d0b007591a19b` passed [runtime and Studio](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48438800875), [library manager](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48438800874), and [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48438801286). Merged as [3aeedc2](https://github.com/LuminaryLabs-Dev/Camel-Language/commit/3aeedc2937fcae36204a0e0c02ceb4076b28dddb). Exact-main [runtime](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48441519795), [library](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48441519800), [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48441519816) remain the required baseline evidence. Complete or explicitly reconcile version-bound 0.4.0 durable jobs before changing runtime versions.
