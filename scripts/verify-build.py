#!/usr/bin/env python3
"""Verify Camel source pins and native candidate identities (Python 3.11+)."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CRATES = {
    "runtime": "camel-audio-runtime",
    "studio": "camel-studio",
    "installer": "camel-setup",
    "packages/camel-library-manager": "camel-library-manager",
}
REPOSITORY = "https://github.com/LuminaryLabs-Dev/Camel-Language"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def command(args, cwd):
    return subprocess.check_output([str(a) for a in args], cwd=cwd, timeout=180)


def git(root, *args):
    return command(["git", *args], root)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def toml(path):
    with path.open("rb") as stream:
        return tomllib.load(stream)


def version(root):
    versions = {toml(root / crate / "Cargo.toml")["package"]["version"] for crate in CRATES}
    require(len(versions) == 1, "First-party Cargo package versions disagree")
    value = versions.pop()
    for crate, name in CRATES.items():
        packages = toml(root / crate / "Cargo.lock")["package"]
        own = [p for p in packages if p["name"] == name and "source" not in p]
        require(len(own) == 1, f"Missing unique first-party lock entry: {name}")
        for package in packages:
            if package["name"] in CRATES.values() and "source" not in package:
                require(package["version"] == value, f"Stale version in {crate}/Cargo.lock: {package['name']}")
    return value


def lock_digests(root):
    result = {f"{crate}/Cargo.lock": digest((root / crate / "Cargo.lock").read_bytes()) for crate in CRATES}
    result["libraries/Camel.lock"] = digest((root / "libraries/Camel.lock").read_bytes())
    return result


def context(root):
    revision = git(root, "rev-parse", "--verify", "HEAD").decode().strip()
    require(not git(root, "status", "--porcelain", "--untracked-files=normal").strip(), "Candidate checkout must be clean")
    channel = toml(root / "rust-toolchain.toml")["toolchain"]["channel"]
    require(re.fullmatch(r"\d+\.\d+\.\d+", channel), "Rust toolchain must be an exact release")
    compiler = command(["rustc", "--version"], root).decode().strip()
    require(compiler.startswith(f"rustc {channel} "), f"Unexpected compiler: {compiler}")
    return {"sourceRevision": revision, "version": version(root), "rustc": compiler}


def verify_identity(identity, expected, component, target):
    for field, value in {"schema": "camel.build-info.v1", "component": component, "target": target, **expected}.items():
        require(identity.get(field) == value, f"{component}: mismatched {field}: {identity.get(field)!r} != {value!r}")


def read_identity(binary, root):
    with tempfile.TemporaryDirectory(prefix="camel-info-") as directory:
        output = Path(directory) / "identity.json"
        subprocess.run([str(binary.resolve()), "--build-info", str(output)], cwd=root, check=True, timeout=30)
        return json.loads(output.read_bytes())


def verify_pins(root):
    catalog = json.loads((root / "libraries/index.json").read_bytes())
    require(catalog["schemaVersion"] == 3, "Unsupported catalog schema")
    evidence = []
    for library in catalog["libraries"]:
        require(library["repository"] == REPOSITORY, "External source libraries require an explicit verifier")
        require(set(library["files"]) == set(library["fileChecksums"]), "Incomplete file pins")
        for name in library["files"]:
            relative = f"{library['path']}/{name}"
            path = root / relative
            require(path.resolve().is_relative_to(root.resolve()), f"Source escapes checkout: {relative}")
            expected = library["fileChecksums"][name].lower()
            actual = digest(path.read_bytes())
            require(actual == expected, f"Bundled source digest mismatch: {relative}")
            if library.get("localPath") is not None:
                require(library["localPath"] == library["path"], f"Unsupported local path: {relative}")
                origin = "workspace"
            else:
                revision = library["revision"]
                require(re.fullmatch(r"[0-9a-f]{40}", revision), f"Expected immutable Git revision: {relative}")
                require(digest(git(root, "show", f"{revision}:{relative}")) == expected, f"Pinned Git digest mismatch: {relative}")
                origin = revision
            evidence.append({"path": relative, "origin": origin, "sha256": actual})
    return sorted(evidence, key=lambda item: item["path"])


def write_report(output, value):
    output.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def verify_source(root, camel, output):
    expected = context(root)
    host = next(line.split(": ", 1)[1] for line in command(["rustc", "-vV"], root).decode().splitlines() if line.startswith("host: "))
    identity = read_identity(camel, root)
    verify_identity(identity, expected, "camel", host)
    pins = verify_pins(root)
    canonical = (root / "libraries/Camel.lock").read_bytes()
    locks = lock_digests(root)
    catalog = json.loads((root / "libraries/index.json").read_bytes())
    roots = sorted(library["name"] for library in catalog["libraries"])
    results = []
    with tempfile.TemporaryDirectory(prefix="camel-checkout-") as directory:
        temp = Path(directory)
        for autocrlf in ("true", "false"):
            checkout = temp / autocrlf
            git(root, "clone", "--quiet", "--local", "--no-hardlinks", "--no-checkout", str(root), str(checkout))
            git(checkout, "config", "core.longpaths", "true")
            git(checkout, "config", "core.autocrlf", autocrlf)
            git(checkout, "checkout", "--quiet", "--detach", expected["sourceRevision"])
            require(not git(checkout, "status", "--porcelain").strip(), "Fresh checkout is dirty")
            require(verify_pins(checkout) == pins, "Fresh checkout source pins differ")
            require(lock_digests(checkout) == locks, "Fresh checkout Cargo/source lock digests differ")
            lock = checkout / "libraries/Camel.lock"
            require(lock.read_bytes() == canonical, f"Checkout lock differs with autocrlf={autocrlf}")
            generated = temp / f"{autocrlf}.lock"
            command([camel.resolve(), "library", "verify-lock", lock], checkout)
            command([camel.resolve(), "library", "lock", *roots, "--catalog", checkout / "libraries/index.json", "--output", generated], checkout)
            require(generated.read_bytes() == canonical, f"Generated lock differs with autocrlf={autocrlf}")
            results.append({"autocrlf": autocrlf, "sha256": digest(generated.read_bytes())})
    write_report(output, {"schema": "camel.source-verification.v1", **expected, "platform": platform.system(), "target": host, "lockSha256": digest(canonical), "locks": locks, "pins": pins, "checkouts": results})
    print(f"PASS: {len(pins)} source pins, two fresh checkouts and canonical lock {digest(canonical)}")


def build_receipt(root, target, binaries, output):
    expected = context(root)
    pins = verify_pins(root)
    host = next(line.split(": ", 1)[1] for line in command(["rustc", "-vV"], root).decode().splitlines() if line.startswith("host: "))
    require(target == host, "Verified candidate packaging requires a native target")
    entries = []
    suffix = ".exe" if "windows" in target else ""
    required = {f"bin/camel{suffix}": "camel", f"bin/camel-audio-runtime{suffix}": "camel-audio-runtime", "Camel-Setup.exe" if suffix else "camel-setup": "camel-setup"}
    optional = {f"bin/camel-studio{suffix}": "camel-studio"}
    seen = set()
    for binary, entry, component in binaries:
        require(entry not in seen and (required | optional).get(entry) == component, f"Unexpected or duplicate binary: {entry}")
        seen.add(entry)
        path = Path(binary).resolve(strict=True)
        before = digest(path.read_bytes())
        identity = read_identity(path, root)
        verify_identity(identity, expected, component, target)
        require(digest(path.read_bytes()) == before, f"Binary changed while checking: {entry}")
        entries.append({"path": entry, "sha256": before, "identity": identity})
    require(set(required).issubset(seen), "Required binary missing")
    write_report(output, {"schema": "camel.build-receipt.v1", **expected, "target": target, "locks": lock_digests(root), "pins": pins, "binaries": sorted(entries, key=lambda item: item["path"])})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("version")
    source = sub.add_parser("source")
    source.add_argument("--camel", type=Path, required=True)
    source.add_argument("--output", type=Path, required=True)
    receipt = sub.add_parser("receipt")
    receipt.add_argument("--target", required=True)
    receipt.add_argument("--binary", nargs=3, action="append", required=True)
    receipt.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.action == "version":
        print(version(ROOT))
    elif args.action == "source":
        verify_source(ROOT, args.camel, args.output)
    else:
        build_receipt(ROOT, args.target, args.binary, args.output)


if __name__ == "__main__":
    main()
