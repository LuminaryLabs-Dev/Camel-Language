import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("certify_release", Path(__file__).resolve().parents[1] / "certify-release.py")
cert = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cert)


class ReleaseGateTests(unittest.TestCase):
    def fixture(self):
        revision = "a" * 40
        run = {"head_sha": revision, "event": "push", "head_branch": "main", "path": ".github/workflows/runtime.yml",
               "status": "completed", "conclusion": "success", "id": 1, "run_attempt": 1, "html_url": "fixture"}
        jobs = [{"name": name, "status": "completed", "conclusion": "success", "html_url": "fixture",
                 "steps": [{"name": step, "status": "completed", "conclusion": "success"} for step in required]}
                for name, required in cert.GATES["runtime"].items()]
        return revision, run, jobs

    def test_complete_exact_candidate(self):
        revision, run, jobs = self.fixture()
        self.assertEqual(cert.validate_run(run, jobs, revision, "runtime")["runId"], 1)

    def test_rejects_wrong_revision_and_skipped_required_gate(self):
        revision, run, jobs = self.fixture()
        with self.assertRaises(ValueError):
            cert.validate_run(run, jobs, "b" * 40, "runtime")
        jobs[0]["steps"][0]["conclusion"] = "skipped"
        with self.assertRaises(ValueError):
            cert.validate_run(run, jobs, revision, "runtime")


if __name__ == "__main__":
    unittest.main()
