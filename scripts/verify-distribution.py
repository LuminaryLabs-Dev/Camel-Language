#!/usr/bin/env python3
"""Audit archived Camel distributions and seal verified candidate ZIPs."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BASE = "Camel/dist/"
INDEX = BASE + "ARCHIVE_INDEX.json"
README = BASE + "README.md"
REPOSITORY = "https://github.com/LuminaryLabs-Dev/Camel-Language"
SHA256 = re.compile(r"[0-9a-f]{64}")
COMMIT = re.compile(r"[0-9a-f]{40}")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root, timeout=180)


def read_tree(root, revision, path):
    result = {}
    raw = git(root, "ls-tree", "-rlz", revision, "--", path)
    for record in raw.split(b"\0"):
        if not record:
            continue
        metadata, name = record.split(b"\t", 1)
        mode, kind, sha, size = metadata.decode("ascii").split()
        require(kind == "blob", f"Unexpected object under {path}: {kind}")
        result[name.decode("utf-8")] = (mode, sha, int(size))
    return result


def inventory(root):
    index = json.loads((root / INDEX).read_bytes())
    require(index["schema"] == "camel.distribution-archive.v1", "Unknown archive index schema")
    baseline = index["archiveRevision"]
    require(COMMIT.fullmatch(baseline), "Archive must use an immutable commit")
    git(root, "merge-base", "--is-ancestor", baseline, "HEAD")
    old = read_tree(root, baseline, BASE)
    current = read_tree(root, "HEAD", BASE)
    allowed = {README, INDEX}
    old_roots = {p[len(BASE):].split("/", 1)[0] for p in old}
    require(old_roots == {s["name"] for s in index["snapshots"]}, "Incomplete historical inventory")
    require(len(old_roots) == len(index["snapshots"]), "Duplicate historical snapshot")
    for item in index["snapshots"]:
        name = item["name"]
        prefix = BASE + name
        files = {p: value for p, value in old.items() if p.startswith(prefix + "/")}
        require(files, f"Missing historical files: {name}")
        actual_tree = git(root, "rev-parse", f"{baseline}:{prefix}").decode().strip()
        require(actual_tree == item["treeSha"], f"Historical tree changed: {name}")
        require(len(files) == item["files"] and sum(v[2] for v in files.values()) == item["bytes"], f"Historical counts differ: {name}")
        require(item["url"] == f"{REPOSITORY}/tree/{baseline}/{prefix}", f"Invalid historical link: {name}")
        if item["disposition"] == "retained-recovery-reference":
            allowed.update(files)
            require(all(current.get(p) == v for p, v in files.items()), f"Recovery source changed: {name}")
        else:
            require(item["disposition"] == "archived-to-history", f"Unknown disposition: {name}")
            stub = prefix + "/README.md"
            allowed.add(stub)
            require(item["url"] in (root / stub).read_text(encoding="utf-8"), f"Missing archive pointer: {name}")
    require(set(current) == allowed, f"Unexpected tracked distribution paths: {sorted(set(current) ^ allowed)}")
    tags = set()
    asset_ids = set()
    for release in index["releases"]:
        tag = release["tag"]
        require(tag not in tags and COMMIT.fullmatch(release["commit"]), "Invalid historical release tag")
        tags.add(tag)
        actual = git(root, "rev-parse", f"refs/tags/{tag}^{{commit}}").decode().strip()
        require(actual == release["commit"], f"Historical release tag moved: {tag}")
        require(release["url"] == f"{REPOSITORY}/releases/tag/{tag}", "Invalid release URL")
        for asset in release["assets"]:
            require(asset["id"] not in asset_ids, "Duplicate release asset")
            asset_ids.add(asset["id"])
            require(asset["bytes"] > 0 and SHA256.fullmatch(asset["sha256"]), "Invalid asset metadata")
            require(asset["url"] == f"{REPOSITORY}/releases/download/{tag}/{asset['name']}", "Invalid release download URL")
    require(tags and asset_ids, "No preserved releases recorded")
    print(f"PASS: {len(old)} historical files, {len(current)} active distribution references, {len(tags)} preserved tags, {len(asset_ids)} cataloged release assets")


def sha_stream(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def safe_name(name):
    path = PurePosixPath(name)
    return (bool(name) and not path.is_absolute() and not any(x in name for x in ("\\", ":", "\0"))
            and all(part not in ("", ".", "..") for part in name.split("/")))


def manifest_map(entries):
    result = {}
    for entry in entries:
        name, digest = entry["path"], entry["sha256"]
        require(safe_name(name) and SHA256.fullmatch(digest), f"Invalid manifest entry: {name}")
        require(name.casefold() not in {p.casefold() for p in result}, f"Duplicate manifest entry: {name}")
        result[name] = digest
    require(result, "Empty manifest")
    return result


def inspect_candidate(path, revision):
    require(COMMIT.fullmatch(revision), "Expected a full source revision")
    with zipfile.ZipFile(path) as bundle:
        names = bundle.namelist()
        require(all(safe_name(name) for name in names), "Unsafe ZIP member")
        require(len(names) == len({name.casefold() for name in names}), "Duplicate ZIP member")
        files = manifest_map(json.loads(bundle.read("BUNDLE_MANIFEST.json")))
        reserved = {"BUNDLE_MANIFEST.json", "INSTALLER_BUNDLE.json"}
        require(set(files) == set(names) - reserved, "Bundle manifest does not cover exact ZIP contents")
        for name, expected in files.items():
            with bundle.open(name) as stream:
                require(sha_stream(stream) == expected, f"Bundle checksum mismatch: {name}")
        installer = json.loads(bundle.read("INSTALLER_BUNDLE.json"))
        payload = manifest_map(installer["files"])
        require(all(files.get(name) == digest for name, digest in payload.items()), "Installer manifest does not match bundle")
        receipt_name = "BUILD_RECEIPT.json"
        require(receipt_name in payload, "Build receipt is missing from installer payload")
        receipt = json.loads(bundle.read(receipt_name))
        require(receipt["schema"] == "camel.build-receipt.v1" and receipt["sourceRevision"] == revision, "Build receipt source mismatch")
        require(installer["formatVersion"] == 1 and installer["version"] == "v." + receipt["version"], "Installer version mismatch")
        suffix = ".exe" if installer["os"] == "windows" else ""
        expected_binaries = {f"bin/camel{suffix}", f"bin/camel-audio-runtime{suffix}", "Camel-Setup.exe" if suffix else "camel-setup"}
        studio = f"bin/camel-studio{suffix}"
        if studio in files:
            expected_binaries.add(studio)
        binaries = {item["path"]: item for item in receipt["binaries"]}
        require(len(binaries) == len(receipt["binaries"]) and set(binaries) == expected_binaries, "Incomplete executable identities")
        for name, entry in binaries.items():
            identity = entry["identity"]
            require(files.get(name) == entry["sha256"], f"Binary checksum mismatch: {name}")
            require(identity["sourceRevision"] == revision and identity["version"] == receipt["version"] and identity["target"] == receipt["target"], f"Binary identity mismatch: {name}")
        require(all(payload.get(name) == files[name] for name in expected_binaries if name.startswith("bin/")), "Executable missing from installer payload")
        for name, expected in receipt["locks"].items():
            require(files.get(name) == expected, f"Lock digest mismatch: {name}")
        for pin in receipt["pins"]:
            require(files.get(pin["path"]) == pin["sha256"], f"Source digest mismatch: {pin['path']}")
        require(revision[:12] in path.name and receipt["version"] in path.name and path.name.endswith("-setup.zip"), "Candidate filename must identify version and source")
        result = {"schema": "camel.candidate-artifact.v1", "archive": path.name, "sourceRevision": revision,
                  "version": receipt["version"], "target": receipt["target"], "studioIncluded": studio in binaries,
                  "buildReceiptSha256": files[receipt_name], "bundleFiles": len(files), "installerFiles": len(payload)}
    with path.open("rb") as stream:
        result["sha256"] = sha_stream(stream)
    result["bytes"] = path.stat().st_size
    return result


def seal(path, revision):
    result = inspect_candidate(path, revision)
    checksum = path.with_name(path.name + ".sha256")
    manifest = path.with_name(path.name + ".json")
    require(not checksum.exists() and not manifest.exists(), "Candidate sidecars already exist")
    with checksum.open("x", encoding="ascii", newline="\n") as stream:
        stream.write(f"{result['sha256']}  {path.name}\n")
    with manifest.open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(json.dumps(result, indent=2, sort_keys=True) + "\n")
    print(f"PASS: {result['archive']} {result['sha256']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("inventory")
    candidate = sub.add_parser("candidate")
    candidate.add_argument("--file", type=Path, required=True)
    candidate.add_argument("--source-revision", required=True)
    args = parser.parse_args()
    if args.action == "inventory":
        inventory(ROOT)
    else:
        seal(args.file, args.source_revision)


if __name__ == "__main__":
    main()
