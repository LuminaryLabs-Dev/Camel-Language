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

    def test_auto_selection_requires_latest_exact_main_success(self):
        revision, run, _ = self.fixture()
        run["head_repository"] = {"full_name": cert.REPO}
        self.assertEqual(cert.latest_green_run([run], revision, "runtime"), "1")
        newer = {**run, "id": 2, "status": "in_progress", "conclusion": None}
        self.assertIsNone(cert.latest_green_run([run, newer], revision, "runtime"))
        self.assertIsNone(cert.latest_green_run([run, {**newer, "status": "completed", "conclusion": "failure"}], revision, "runtime"))
        other = {**newer, "head_sha": "b" * 40}
        self.assertEqual(cert.latest_green_run([run, other], revision, "runtime"), "1")
        pull = {**run, "event": "pull_request"}
        self.assertIsNone(cert.latest_green_run([pull], revision, "runtime"))

    def test_rejects_wrong_revision_and_skipped_required_gate(self):
        revision, run, jobs = self.fixture()
        with self.assertRaises(ValueError):
            cert.validate_run(run, jobs, "b" * 40, "runtime")
        jobs[0]["steps"][0]["conclusion"] = "skipped"
        with self.assertRaises(ValueError):
            cert.validate_run(run, jobs, revision, "runtime")


if __name__ == "__main__":
    unittest.main()
