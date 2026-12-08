import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("verify_build", Path(__file__).resolve().parents[1] / "verify-build.py")
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)


class VerificationTests(unittest.TestCase):
    def test_identity_rejects_stale_source_version_compiler_and_target(self):
        expected = {"sourceRevision": "a" * 40, "version": "0.3.0", "rustc": "rustc pinned"}
        identity = {"schema": "camel.build-info.v1", "component": "camel", "target": "test-target", **expected}
        verify.verify_identity(identity, expected, "camel", "test-target")
        for field in identity:
            with self.subTest(field=field), self.assertRaises(ValueError):
                verify.verify_identity({**identity, field: "stale"}, expected, "camel", "test-target")

    def test_workspace_digest_rejects_byte_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "libraries/fixture/a.camel"
            source.parent.mkdir(parents=True)
            source.write_bytes(b"source\n")
            library = {"name": "fixture", "repository": verify.REPOSITORY, "path": "libraries/fixture", "localPath": "libraries/fixture", "files": ["a.camel"], "fileChecksums": {"a.camel": verify.digest(source.read_bytes())}}
            (root / "libraries/index.json").write_text(json.dumps({"schemaVersion": 3, "libraries": [library]}), encoding="utf-8")
            self.assertEqual(len(verify.verify_pins(root)), 1)
            source.write_bytes(b"source\r\n")
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                verify.verify_pins(root)

    def test_pinned_commit_digest_checks_historical_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root).decode().strip()
            git("init", "-q")
            git("config", "user.name", "Fixture")
            git("config", "user.email", "fixture@example.invalid")
            git("config", "core.autocrlf", "false")
            source = root / "libraries/fixture/a.camel"
            source.parent.mkdir(parents=True)
            source.write_bytes(b"original\n")
            git("add", ".")
            git("commit", "-qm", "fixture")
            revision = git("rev-parse", "HEAD")
            library = {"name": "fixture", "repository": verify.REPOSITORY, "path": "libraries/fixture", "revision": revision, "files": ["a.camel"], "fileChecksums": {"a.camel": verify.digest(source.read_bytes())}}
            catalog = root / "libraries/index.json"
            catalog.write_text(json.dumps({"schemaVersion": 3, "libraries": [library]}), encoding="utf-8")
            self.assertEqual(verify.verify_pins(root)[0]["origin"], revision)
            source.write_bytes(b"modified\n")
            library["fileChecksums"]["a.camel"] = verify.digest(source.read_bytes())
            catalog.write_text(json.dumps({"schemaVersion": 3, "libraries": [library]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Pinned Git digest mismatch"):
                verify.verify_pins(root)


if __name__ == "__main__":
    unittest.main()
