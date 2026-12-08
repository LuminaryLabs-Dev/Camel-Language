# R00 — Stabilization: first execution checkpoint

Status: candidate changes implemented; hosted acceptance pending. Product and language versions remain unchanged (0.3.0 / edition 0.2). No release tag or production acceptance is implied.

## Baseline

- Camel source: [0ff99000b957e8d0576e2f19108f4591c19ab38c](https://github.com/LuminaryLabs-Dev/Camel-Language/commit/0ff99000b957e8d0576e2f19108f4591c19ab38c).
- Runtime and distribution CI failed at byte-for-byte regeneration of the valid three-package source lock: [runtime](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/40055086104), [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/40055086114). Earlier Rust test and lint stages passed.
- The Git lock blob is a12981d687cf732d37a32bd34fbf4469f219bda0. The checked-in catalog's sorted three independent entries serialize to exactly the same bytes, without a final newline.

## Reproduction and fix

A sandbox Git fixture reconstructed the exact lock blob (verified with git hash-object), then cloned it using core.autocrlf=true. The baseline attributes converted 64 LF line breaks to CRLF. A new checkout using explicit LF attributes for the lock and source-library .camel files retained the canonical bytes:

| Fixture | Bytes | SHA-256 | Match |
| --- | ---: | --- | --- |
| Canonical Git blob | 1856 | 31ff9b03f326a01357f8a5b3b0f7c5f73730422b05279baadd12499a2f3fce2e | yes |
| Original autocrlf=true checkout | 1920 | ae830d21c83aecd53dcdbe1f41a7bdb11482d2836407756891779c5cd095d2a6 | no |
| Fixed autocrlf=true checkout | 1856 | 31ff9b03f326a01357f8a5b3b0f7c5f73730422b05279baadd12499a2f3fce2e | yes |

This reproduces the observed CI symptom and its plausible checkout cause; the historical hosted generated file was not retained, so its exact bytes cannot be inspected. The unchanged strict hash gate and new tests on actual hosted checkouts are required to close the diagnosis. Do not normalize or ignore a mismatch at verification time. The committed lock and package pins are unchanged.

The three catalog-pinned source digests were also verified against GitHub-fetched immutable audio/standard revisions and current local Caravan source. All matched; the corresponding current source files also matched.

## Changes and evidence boundaries

- Explicit LF attributes preserve byte-addressed checkout files; runtime and package tests compare real generator output with the committed lock. Package CI exercises Windows and Ubuntu, including forced checkout under a CRLF policy.
- Replace the malformed experimental email stub in agent_planner.camel with a typed, bounded, read-only planner; add offline checks for all nine entry examples. Installed audio import uses a staged bundled fixture; Caravan uses the actual local installer. These checks are not evidence of live model capability.
- Distribution CI packages into a dedicated runner-temporary archive, never selects an older archive by wildcard, includes Studio by default, verifies each bundle and installed payload checksum on both installation passes, and exercises the installed offline program. Existing historical distributions and release assets are not removed.
- Local Git fixture and source/digest inspection completed. Rust/Cargo are absent and direct GitHub networking is unavailable in this executor. All new Rust/PowerShell changes require hosted execution; no current-candidate compilation, physical Windows install, or cross-platform release is claimed.

## Remaining R00 work

- R00-01: strict hosted lock regeneration and byte-preserving checkout regression tests passed on the first candidate; see the R00-02 receipt below.
- R00-02: the first candidate passed runtime, Studio and library-manager checks; installer tests were still in progress at the recorded inspection. The follow-up fixes stale example commands and adds the offline stress-script gate. Acceptance requires the final checks on this follow-up; live provider examples remain explicitly conditional.
- R00-03: all three pins inspected; cross-platform candidate checks, exact toolchain/version policy and source/binary identity still require acceptance.
- R00-04: inventory historic snapshots and release links before cleanup; do not remove published artifacts in this pass.
- R00-05: verify the new installer/upgrade gates, add uninstall and release-manifest evidence, then update release status and version only when the full landmark passes.

Next action: inspect the hosted checks on the feature branch/PR, repair actual failures, and collect evidence. Do not start R01 or StitchLM S00 until R00 is accepted.

## R00-02 — Test and example audit receipt (2026-12-08)

Tested source: [ed8400889a6296bb2cf9e8d83513b8e3f73c476b](https://github.com/LuminaryLabs-Dev/Camel-Language/commit/ed8400889a6296bb2cf9e8d83513b8e3f73c476b). Hosted Windows runtime [conformance](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48088075610/job/147553948853): formatting, strict Clippy, 77 locked tests, strict source lock regeneration and offline sample output all passed. The new `advertised_examples_check_without_inference` test passed all nine checked-in entry examples; the integer-math module is loaded by the programming-core example. Both package [jobs](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48088075567) passed formatting, strict Clippy, 10 locked tests per OS and forced autocrlf checkout. Windows Studio formatting, strict Clippy and locked tests passed; its release build remained in progress at inspection. In the [distribution run](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48088075616/job/147553949506), all four crates' formatting and Clippy passed; installer tests remained in progress. These are exact-candidate observations, not evidence of the follow-up's CI outcome.

Follow-up audit: correct missing explicit approvals in model/microphone/file examples; make the stress runner execute the actual maintained source rather than a copied template, scope the model ID environment changes, and exercise its offline validation mode in Windows CI. Mark recovered alpha LM Studio and recovery documentation historical; update the stale reference to the invalid planner. No historical distributions are deleted. The previous live stress path omitted model approval; it is repaired but not validated with five real models. This executor lacks Rust and PowerShell, so final execution evidence comes from hosted checks. No new release is claimed.

### R00-02 final stress-gate repair

The [stress-script CI](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48089618286/job/147559357768) on 41cadd99a7e6fa7ce3d254b7afc26c2f61d50150 passed formatting, Clippy, runtime tests, the nine examples, and source lock reproducibility, but correctly rejected the second probe: `text.length` was gated on the ungrantable `pure` capability. This also affected the repaired planner when run with model approval. The follow-up exempts trusted non-effectful registered handlers from effect approval (not from tool budgets or agent policy), retains approval checks for external effects, and adds CLI success/budget/file-denial regressions. The existing mock-provider tool-round-trip now uses explicit model-only approval. New CI results must be checked before claiming final acceptance. No live inference or production release is implied.

## R00-03 — Reproducible builds and source identity (candidate)

Base: [c096239e](https://github.com/LuminaryLabs-Dev/Camel-Language/commit/c096239ed09fa5a6f2e8e36ef27c6b5c6d0a5f27), the merged R00-01/02 baseline. Main's Windows runtime [run](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48090603556/job/147562882579) passed the pure-tool regressions, nine entry examples, strict lock regeneration and offline stress gate; its Studio job and both [library-manager jobs](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48090603624) passed. The earlier R00-01 [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48088075616/job/147553949506) passed packaging and both installation passes; it is not proof of the latest candidate. Final main distribution packaging was still in progress at inspection.

- Pin Rust 1.100.1 (observed in the successful December 8 hosted Windows and Ubuntu checks); preserve existing Cargo versions and language edition. Use the same pin for runtime, Studio, installer and library manager. Bind CI builds to the clean checked-out Git revision, including the actual PR test checkout if different from branch head.
- Preserve all first-party dependency-lock bytes on Windows and Linux. New runtime matrix checks actual pinned source digests against bundled files and historical Git blobs, then generates the canonical source lock with the real CLI in two fresh checkouts per OS (autocrlf=true/false). Retain source-verification JSON receipts. All four first-party Cargo versions/lock entries must agree.
- Embed compiler version, Cargo version, target and source revision in the CLI, alias, Studio and installer. GUI executables write build info to a requested file without opening a window. Packaging reads every selected executable, rejects missing/stale/mismatched metadata and includes a hashed build receipt with source pins, lock digests and executable hashes. It enumerates tracked source files rather than sweeping ignored output. Packaging verifies native targets only; Windows remains the release target. Old installed artifacts remain untouched.
- Local validation: three Python fixture tests passed, including stale identity, CRLF digest drift, and historical pinned-blob rejection. Exact tested Git blob identities: verifier b6bc6022fd76f6757d460909b6aa0af332c3ebbb; tests 15fbcb109a793a8f6399946176129e578254fb10. Rust and PowerShell unavailable locally; the new candidate must pass hosted compilation, source verification and native packaging. The receipt is not a cryptographic publisher signature or a claim of byte-identical native binaries across rebuilds/platforms.

R00-03 implementation is ready for hosted gates. Close only after the Windows and Linux source receipts agree on all five lock digests and all three source pins, the exact candidate's crate checks pass, and the native build receipt and package installation checks pass. R00-04 remains the next ticket; no historical distributions or releases are removed by this pass, and no 0.3.1 tag is created.

Follow-up: the first R00-03 candidate f6d1cb1a7098bb2c18f318be9142c984bb86a8e4 successfully installed and selected pinned Rust, then failed rustfmt before compilation ([runtime](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48093504457), [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48093578806)). Apply the exact macro and tuple formatting requested by rustfmt, and require a final automated Windows/Linux receipt comparison; no acceptance gates are skipped. Main's merged R00-02 [distribution](https://github.com/LuminaryLabs-Dev/Camel-Language/actions/runs/48090603513) has since completed successfully. The revised R00-03 candidate still requires fresh hosted evidence.
