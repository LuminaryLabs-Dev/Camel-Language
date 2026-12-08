#!/usr/bin/env python3
"""Certify a 0.3.1 main-branch candidate using exact successful hosted runs."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
REPO = "LuminaryLabs-Dev/Camel-Language"
LIFECYCLE = {"priorCleanInstallAndUpgradeHashes", "agentReplay", "cleanUninstall", "repeatUninstall",
             "ownedPathRemoval", "preexistingPathPreserved", "modifiedFileRefused",
             "unownedFilePreserved", "externalUserDataPreserved", "rawPathTypePreserved",
             "repeatPathUpgrade", "noPathUninstallPreserved"}


def require(value, message):
    if not value:
        raise ValueError(message)


def read_json(path):
    return json.loads(path.read_bytes())


def gh(*args):
    return subprocess.check_output(["gh", *args], cwd=ROOT, timeout=180)


def api(path):
    return json.loads(gh("api", path))


def checks(crate):
    return {f"Run cargo fmt --manifest-path {crate}/Cargo.toml --check",
            f"Run cargo clippy --manifest-path {crate}/Cargo.toml --locked --all-targets -- -D warnings",
            f"Run cargo test --manifest-path {crate}/Cargo.toml --locked"}


RUNTIME = checks("runtime") | {"Verify source library lock reproducibility",
    "Verify source and identity checker regression fixtures",
    "Verify real lock generation and pinned source digests in fresh checkouts",
    "Run cargo run --manifest-path runtime/Cargo.toml --locked -- check Camel/examples/audio_note_summarizer.camel",
    "Run cargo run --manifest-path runtime/Cargo.toml --locked -- Camel/examples/programming_core.camel --json -- 6",
    "Run cargo run --manifest-path runtime/Cargo.toml --locked -- check Camel/examples/orchestration.camel"}
GATES = {
    "runtime": {"conformance (windows-latest)": RUNTIME | {"Validate shipped stress script without inference"},
                "conformance (ubuntu-latest)": RUNTIME,
                "studio (windows-latest)": checks("studio") | {"Run cargo build --release --manifest-path studio/Cargo.toml --locked"},
                "reproducibility": {"Require identical source receipts across Windows and Linux"}},
    "library-manager": {f"package ({system}-latest)": checks("packages/camel-library-manager") | {"Exercise CRLF checkout policy on byte-pinned sources"} for system in ("windows", "ubuntu")},
    "distribution": {"distribution (windows-latest)": checks("runtime") | checks("studio") |
        checks("packages/camel-library-manager") | checks("installer") |
        {"Parse all maintained PowerShell scripts", "Verify archive inventory, preserved tags and distribution guard",
         "Verify distribution archive regression fixtures", "Run cargo build --release --manifest-path runtime/Cargo.toml --locked",
         "Verify reproducible source library lock", "Run cargo build --release --manifest-path installer/Cargo.toml --locked",
         "Build Studio", "Package native distribution", "Seal the exact archive and write checksum and candidate manifest",
         "Verify native install and repeated upgrade", "Verify native uninstall, PATH ownership and installed agent replay"}}
}


def validate_run(run, jobs, revision, workflow):
    require(run["head_sha"] == revision and run["event"] == "push" and run["head_branch"] == "main",
            f"{workflow}: run must be a push of the exact main revision")
    require(run["path"].split("@", 1)[0] == f".github/workflows/{workflow}.yml", "Unexpected workflow")
    require(run["status"] == "completed" and run["conclusion"] == "success", f"{workflow}: run not green")
    by_name = {job["name"]: job for job in jobs}
    require(len(by_name) == len(jobs) and set(by_name) == set(GATES[workflow]), f"{workflow}: missing/unexpected jobs")
    for name, required in GATES[workflow].items():
        job = by_name[name]
        require(job["status"] == "completed" and job["conclusion"] == "success", f"Job did not pass: {name}")
        passed = {step["name"] for step in job["steps"] if step["status"] == "completed" and step["conclusion"] == "success"}
        require(required <= passed, f"Required steps not passed in {name}: {sorted(required - passed)}")
    return {"runId": run["id"], "attempt": run["run_attempt"], "url": run["html_url"],
            "jobs": {name: by_name[name]["html_url"] for name in sorted(by_name)}}


def fetch_run(run_id, revision, workflow):
    require(re.fullmatch(r"\d+", run_id), "Invalid run ID")
    base = f"repos/{REPO}/actions/runs/{run_id}"
    run = api(base)
    require(run["head_repository"]["full_name"] == REPO, "Unexpected source repository")
    jobs = api(base + "/jobs?filter=latest&per_page=100")
    require(jobs["total_count"] == len(jobs["jobs"]), "Incomplete job evidence")
    return validate_run(run, jobs["jobs"], revision, workflow)


def latest_green_run(runs, revision, workflow):
    matches = [run for run in runs if run["head_sha"] == revision
               and run["event"] == "push" and run["head_branch"] == "main"
               and run["path"].split("@", 1)[0] == f".github/workflows/{workflow}.yml"
               and run["head_repository"]["full_name"] == REPO]
    if not matches:
        return None
    # Never fall back to an older green run when a newer attempt failed.
    latest = max(matches, key=lambda run: (run["id"], run["run_attempt"]))
    if latest["status"] != "completed" or latest["conclusion"] != "success":
        return None
    return str(latest["id"])


def select_runs(revision):
    selected = {}
    for workflow in GATES:
        response = api(f"repos/{REPO}/actions/workflows/{workflow}.yml/runs"
                       f"?head_sha={revision}&branch=main&event=push&per_page=100")
        if response["total_count"] != len(response["workflow_runs"]):
            raise ValueError(f"Incomplete {workflow} run inventory")
        run_id = latest_green_run(response["workflow_runs"], revision, workflow)
        if run_id is None:
            print(f"Certification deferred: {workflow} has no latest successful run for {revision}.")
            return None
        selected[workflow] = run_id
    return selected


def download(run_id, name, directory):
    directory.mkdir(parents=True, exist_ok=False)
    gh("run", "download", run_id, "--repo", REPO, "--name", name, "--dir", str(directory))


def single(directory, pattern):
    matches = list(directory.rglob(pattern))
    require(len(matches) == 1, f"Expected one {pattern} under {directory}")
    return matches[0]


def load_distribution_verifier():
    spec = importlib.util.spec_from_file_location("distribution_verifier", ROOT / "scripts/verify-distribution.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def certify(args):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    require(os.environ.get("GITHUB_REF") == "refs/heads/main" and os.environ.get("GITHUB_SHA") == revision,
            "Certification requires the exact main checkout in GitHub Actions")
    require(api(f"repos/{REPO}/branches/main")["commit"]["sha"] == revision,
            "Main advanced; certify its new exact revision instead")
    if args.auto:
        import tomllib
        with (ROOT / "runtime/Cargo.toml").open("rb") as stream:
            if tomllib.load(stream)["package"]["version"] != "0.3.1":
                print("Certification deferred: this workflow is for the 0.3.1 candidate.")
                return
        selected = select_runs(revision)
        if selected is None:
            return
        args.runtime_run = selected["runtime"]
        args.library_run = selected["library-manager"]
        args.distribution_run = selected["distribution"]
    else:
        require(all((args.runtime_run, args.library_run, args.distribution_run)),
                "Supply all three exact main-push run IDs, or use --auto")
    runs = {name: fetch_run(run_id, revision, name) for name, run_id in
            [("runtime", args.runtime_run), ("library-manager", args.library_run), ("distribution", args.distribution_run)]}
    with tempfile.TemporaryDirectory(prefix="camel-release-") as tmp:
        root = Path(tmp)
        reports = []
        for os_name in ("Windows", "Linux"):
            location = root / os_name
            download(args.runtime_run, f"Camel-Source-Verification-{os_name}-X64", location)
            report = read_json(single(location, "source-verification.json"))
            require(report["schema"] == "camel.source-verification.v1" and report["platform"] == os_name and
                    report["sourceRevision"] == revision and report["version"] == "0.3.1", "Wrong source verification receipt")
            require(len(report["locks"]) == 5 and len(report["pins"]) == 3 and
                    {c["autocrlf"] for c in report["checkouts"]} == {"true", "false"} and
                    all(c["sha256"] == report["lockSha256"] for c in report["checkouts"]), "Incomplete source verification")
            reports.append(report)
        left, right = reports
        for field in ("sourceRevision", "version", "rustc", "lockSha256", "locks", "pins", "checkouts"):
            require(left[field] == right[field], f"Source verification mismatch: {field}")
        run = runs["distribution"]
        suffix = f"Windows-X64-{run['runId']}-{run['attempt']}"
        package_dir, evidence_dir = root / "candidate", root / "evidence"
        download(args.distribution_run, "Camel-Candidate-" + suffix, package_dir)
        download(args.distribution_run, "Camel-Build-Receipt-" + suffix, evidence_dir)
        archive = single(package_dir, "*-setup.zip")
        actual = load_distribution_verifier().inspect_candidate(archive, revision)
        sidecar = read_json(single(package_dir, "*-setup.zip.json"))
        require(actual == sidecar and sidecar["version"] == "0.3.1" and sidecar["studioIncluded"] is True and
                sidecar["target"] == "x86_64-pc-windows-msvc", "Wrong or inconsistent candidate archive")
        checksum = f"{actual['sha256']}  {archive.name}"
        require(single(package_dir, "*.sha256").read_text(encoding="ascii").strip() == checksum, "Archive checksum sidecar mismatch")
        require(read_json(single(evidence_dir, "*-setup.zip.json")) == sidecar and
                single(evidence_dir, "*.sha256").read_text(encoding="ascii").strip() == checksum, "Evidence sidecars mismatch")
        with zipfile.ZipFile(archive) as bundle:
            build_bytes = bundle.read("BUILD_RECEIPT.json")
        require(single(evidence_dir, "BUILD_RECEIPT.json").read_bytes() == build_bytes, "Build receipt mismatch")
        build = json.loads(build_bytes)
        for field in ("sourceRevision", "version", "rustc", "locks", "pins"):
            require(build[field] == left[field], f"Build/source receipt mismatch: {field}")
        lifecycle = read_json(single(evidence_dir, "native-lifecycle.json"))
        require(lifecycle["schema"] == "camel.native-lifecycle.v1" and lifecycle["sourceRevision"] == revision and
                lifecycle["version"] == "0.3.1" and lifecycle["target"] == actual["target"] and
                lifecycle["archiveSha256"] == actual["sha256"] and lifecycle["buildReceiptSha256"] == actual["buildReceiptSha256"],
                "Lifecycle receipt does not bind the candidate")
        require(set(lifecycle["checks"]) == LIFECYCLE and all(value is True for value in lifecycle["checks"].values()),
                "Native lifecycle incomplete")
        require(lifecycle["replay"]["offlineReplay"] is True and lifecycle["replay"]["usage"] == {"tokens": 20, "toolCalls": 1},
                "Installed agent replay not verified")
        manifest = {"schema": "camel.release-certification.v1", "status": "certified", "version": "0.3.1",
                    "languageEdition": "0.2", "sourceRevision": revision, "candidate": actual, "ci": runs,
                    "sourceReports": reports, "buildReceipt": build, "nativeLifecycle": lifecycle,
                    "publication": "not published by certification"}
        require(api(f"repos/{REPO}/branches/main")["commit"]["sha"] == revision,
                "Main advanced while certification was running")
        args.output.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print(f"PASS: R00 release certification for {revision} and archive {actual['sha256']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--auto", action="store_true")
    for name in ("runtime-run", "library-run", "distribution-run"):
        parser.add_argument("--" + name)
    parser.add_argument("--output", type=Path, required=True)
    certify(parser.parse_args())


if __name__ == "__main__":
    main()
