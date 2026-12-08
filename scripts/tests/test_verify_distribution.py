import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import subprocess
import unittest
import zipfile

spec = importlib.util.spec_from_file_location("verify_distribution", Path(__file__).resolve().parents[1] / "verify-distribution.py")
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)
REVISION = "a" * 40


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fixture(path, *, corrupt=False, extra=False, wrong_source=False, duplicate=False, wrong_lock=False):
    files = {"bin/camel.exe": b"cli", "bin/camel-audio-runtime.exe": b"alias", "Camel-Setup.exe": b"setup", "runtime/Cargo.lock": b"lock", "libraries/standard/core.camel": b"source"}
    binaries = [{"path": name, "sha256": digest(files[name]), "identity": {"sourceRevision": REVISION, "version": "0.3.0", "target": "x86_64-pc-windows-msvc"}} for name in ("bin/camel.exe", "bin/camel-audio-runtime.exe", "Camel-Setup.exe")]
    receipt = {"schema": "camel.build-receipt.v1", "sourceRevision": "b" * 40 if wrong_source else REVISION, "version": "0.3.0", "target": "x86_64-pc-windows-msvc", "binaries": binaries, "locks": {"runtime/Cargo.lock": digest(b"wrong" if wrong_lock else b"lock")}, "pins": [{"path": "libraries/standard/core.camel", "sha256": digest(b"source")}]}
    files["BUILD_RECEIPT.json"] = json.dumps(receipt).encode()
    manifest = [{"path": name, "sha256": digest(value)} for name, value in files.items()]
    payload = [entry for entry in manifest if entry["path"] != "Camel-Setup.exe"]
    with zipfile.ZipFile(path, "w") as bundle:
        for name, value in files.items():
            bundle.writestr(name, b"tampered" if corrupt and name == "bin/camel.exe" else value)
        if extra:
            bundle.writestr("unlisted.txt", b"unexpected")
        if duplicate:
            bundle.writestr("BIN/camel.exe", b"duplicate case")
        bundle.writestr("BUNDLE_MANIFEST.json", json.dumps(manifest))
        bundle.writestr("INSTALLER_BUNDLE.json", json.dumps({"formatVersion": 1, "version": "v.0.3.0", "os": "windows", "files": payload}))


class CandidateTests(unittest.TestCase):
    def test_valid_candidate_seals_without_overwriting(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "Camel-v.0.3.0-windows-x86_64-aaaaaaaaaaaa-setup.zip"
            fixture(path)
            verify.seal(path, REVISION)
            report = json.loads(path.with_name(path.name + ".json").read_text())
            self.assertEqual(report["sha256"], digest(path.read_bytes()))
            self.assertEqual(report["sourceRevision"], REVISION)
            self.assertEqual(report["bundleFiles"], 6)
            with self.assertRaisesRegex(ValueError, "already exist"):
                verify.seal(path, REVISION)

    def test_rejects_bad_archives(self):
        for option, message in [("corrupt", "checksum mismatch"), ("extra", "exact ZIP contents"), ("wrong_source", "source mismatch"), ("duplicate", "Duplicate ZIP member"), ("wrong_lock", "Lock digest mismatch")]:
            with self.subTest(option=option), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "Camel-v.0.3.0-windows-x86_64-aaaaaaaaaaaa-setup.zip"
                fixture(path, **{option: True})
                with self.assertRaisesRegex(ValueError, message):
                    verify.seal(path, REVISION)
                self.assertFalse(path.with_name(path.name + ".json").exists())

    def test_rejects_unsafe_member(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "Camel-v.0.3.0-windows-x86_64-aaaaaaaaaaaa-setup.zip"
            fixture(path)
            with zipfile.ZipFile(path, "a") as bundle:
                bundle.writestr("../escape.txt", b"unsafe")
            with self.assertRaisesRegex(ValueError, "Unsafe ZIP member"):
                verify.inspect_candidate(path, REVISION)


class InventoryTests(unittest.TestCase):
    def test_historical_archive_and_guard(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root).decode().strip()
            git("init", "-q")
            git("config", "user.name", "Fixture")
            git("config", "user.email", "fixture@example.invalid")
            git("config", "core.autocrlf", "false")
            dist = root / "Camel/dist"
            old = dist / "preview"
            old.mkdir(parents=True)
            (old / "README.md").write_bytes(b"old docs")
            (old / "duplicate.txt").write_bytes(b"output")
            legacy = dist / "legacy"
            legacy.mkdir()
            (legacy / "example.camel").write_bytes(b"reference")
            git("add", ".")
            git("commit", "-qm", "historical")
            baseline = git("rev-parse", "HEAD")
            git("tag", "preview-release")
            snapshots = []
            for name, disposition in [("preview", "archived-to-history"), ("legacy", "retained-recovery-reference")]:
                prefix = "Camel/dist/" + name
                entries = verify.read_tree(root, baseline, prefix)
                snapshots.append({"name": name, "treeSha": git("rev-parse", f"{baseline}:{prefix}"), "files": len(entries), "bytes": sum(v[2] for v in entries.values()), "disposition": disposition, "url": f"{verify.REPOSITORY}/tree/{baseline}/{prefix}"})
            (old / "duplicate.txt").unlink()
            (old / "README.md").write_text(snapshots[0]["url"], encoding="utf-8")
            (dist / "README.md").write_text("Archive", encoding="utf-8")
            index = {"schema": "camel.distribution-archive.v1", "archiveRevision": baseline, "snapshots": snapshots, "releases": [{"tag": "preview-release", "commit": baseline, "url": verify.REPOSITORY + "/releases/tag/preview-release", "assets": [{"id": 1, "name": "setup.zip", "bytes": 10, "sha256": "a" * 64, "url": verify.REPOSITORY + "/releases/download/preview-release/setup.zip"}]}]}
            (root / verify.INDEX).write_text(json.dumps(index), encoding="utf-8")
            git("add", ".")
            git("commit", "-qm", "archive")
            verify.inventory(root)
            (old / "generated.txt").write_text("unwanted", encoding="utf-8")
            git("add", ".")
            git("commit", "-qm", "unexpected output")
            with self.assertRaisesRegex(ValueError, "Unexpected tracked distribution paths"):
                verify.inventory(root)


if __name__ == "__main__":
    unittest.main()
