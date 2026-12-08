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

- R00-01: candidate repair implemented; close only after strict hosted lock regeneration and regression tests pass.
- R00-02: offline example coverage added; run all required hosted crate checks and resolve any newly exposed failures; live provider examples remain explicitly conditional.
- R00-03: all three pins inspected; cross-platform candidate checks, exact toolchain/version policy and source/binary identity still require acceptance.
- R00-04: inventory historic snapshots and release links before cleanup; do not remove published artifacts in this pass.
- R00-05: verify the new installer/upgrade gates, add uninstall and release-manifest evidence, then update release status and version only when the full landmark passes.

Next action: inspect the hosted checks on the feature branch/PR, repair actual failures, and collect evidence. Do not start R01 or StitchLM S00 until R00 is accepted.
