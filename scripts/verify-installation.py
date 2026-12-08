#!/usr/bin/env python3
"""Exercise a real Windows candidate in an isolated hosted runner."""
import argparse
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_json(path):
    return json.loads(path.read_bytes())


def run(args, *, cwd, env=None, failure=False):
    result = subprocess.run([str(arg) for arg in args], cwd=cwd, env=env,
                            capture_output=True, timeout=120, text=True, encoding="utf-8", errors="replace")
    require((result.returncode != 0) == failure,
            f"Unexpected exit {result.returncode}: {args[0]}\n{result.stdout}\n{result.stderr}")
    return result.stdout


PLAN = {"topic": "release", "actions": ["verify"], "uncertainties": []}


@contextmanager
def fixture_provider():
    requests = []
    errors = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            try:
                require(self.path == "/v1/chat/completions", "Unexpected provider route")
                request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                require(request["model"] == "camel-release-fixture", "Unexpected model")
                require("Authorization" not in self.headers, "Fixture must not receive credentials")
                require(request["tools"][0]["function"]["name"] == "CharacterCount", "Missing pure tool")
                requests.append(request)
                if len(requests) == 1:
                    message = {"role": "assistant", "content": None, "tool_calls": [{"id": "fixture-count", "type": "function", "function": {"name": "CharacterCount", "arguments": '{"text":"hello"}'}}]}
                else:
                    require(len(requests) == 2, "Unexpected repeated provider request")
                    tool = request["messages"][-1]
                    require(tool["role"] == "tool" and tool["tool_call_id"] == "fixture-count" and tool["content"] == "5", "Wrong tool result")
                    message = {"role": "assistant", "content": json.dumps(PLAN)}
                data = json.dumps({"choices": [{"message": message}], "usage": {"total_tokens": 10}}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            except Exception as error:
                errors.append(str(error))
                self.send_error(400, "Fixture contract rejected")

        def log_message(self, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", requests, errors
        finally:
            server.shutdown()
            thread.join(timeout=5)


def agent_replay(camel, destination, work):
    source = destination / "Camel/examples/agent_planner.camel"
    cassette = work / "planner.cassette.json"
    report = work / "planner-evaluation.json"
    env = os.environ.copy()
    for key in ("CAMEL_LM_TOKEN", "LM_API_TOKEN"):
        env.pop(key, None)
    env.update(CAMEL_LM_MODEL="camel-release-fixture", CAMEL_LM_TIMEOUT_SECONDS="5", NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost")
    with fixture_provider() as (endpoint, requests, errors):
        env["CAMEL_LM_ENDPOINT"] = endpoint
        run([camel, "check", source], cwd=work, env=env)
        recorded = json.loads(run([camel, source, "--json", "--approve", "model", "--record-cassette", cassette, "--", "Verify candidate", "release"], cwd=work, env=env))
        require(len(requests) == 2 and not errors, f"Fixture request contract failed: {errors}")
    env["CAMEL_LM_ENDPOINT"] = "http://127.0.0.1:1"
    args = [camel, source, "--json", "--replay-cassette", cassette, "--evaluation-report", report, "--", "Verify candidate", "release"]
    replayed = json.loads(run(args, cwd=work, env=env))
    first_report = report.read_bytes()
    run(args, cwd=work, env=env)
    require(report.read_bytes() == first_report, "Replay evaluation report is not stable")
    require(recorded["value"] == replayed["value"] == PLAN, "Replay result changed")
    require(recorded["usage"] == replayed["usage"] == {"tokens": 20, "toolCalls": 1}, "Replay usage changed")
    return {"fixtureRequests": 2, "offlineReplay": True, "value": PLAN, "usage": replayed["usage"], "evaluationSha256": digest(report)}


def assert_installed(destination, manifest):
    receipt = read_json(destination / "INSTALLATION.json")
    require(receipt["version"] == manifest["version"], "Installation version mismatch")
    require(receipt["managedFiles"] == manifest["files"], "Installation ownership mismatch")
    for entry in manifest["files"]:
        require(digest(destination / entry["path"]) == entry["sha256"], f"Installed bytes changed: {entry['path']}")
    return receipt


def lifecycle(bundle, destination, candidate, output):
    require(os.name == "nt" and os.environ.get("GITHUB_ACTIONS") == "true", "PATH fixture is restricted to hosted Windows CI")
    import winreg
    manifest = read_json(bundle / "INSTALLER_BUNDLE.json")
    build = read_json(bundle / "BUILD_RECEIPT.json")
    sealed = read_json(candidate.with_name(candidate.name + ".json"))
    require(build["version"] == "0.3.1" and build["sourceRevision"] == sealed["sourceRevision"] and digest(candidate) == sealed["sha256"], "Wrong candidate")
    setup = bundle / "Camel-Setup.exe"
    destination = destination.resolve()
    assert_installed(destination, manifest)
    with tempfile.TemporaryDirectory(prefix="camel-lifecycle-") as tmp:
        work = Path(tmp)
        home = work / "user-data"
        home.mkdir()
        data = home / "personal.txt"
        data.write_bytes(b"keep user data")
        env = dict(os.environ, CAMEL_HOME=str(home))
        camel = destination / "bin/camel.exe"
        replay = agent_replay(camel, destination, work)
        run([setup, "--bundle", bundle, "--uninstall-from", destination, "--no-path"], cwd=work, env=env)
        require(not destination.exists(), "Clean uninstall left the installation folder")
        run([setup, "--bundle", bundle, "--uninstall-from", destination, "--no-path"], cwd=work, env=env)
        target = work / "path-enabled-install"
        bin_path = str(target / "bin")
        unrelated = str(work / "unrelated-bin")
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, "Environment", 0, winreg.KEY_QUERY_VALUE | winreg.KEY_SET_VALUE) as key:
            try:
                original = winreg.QueryValueEx(key, "Path")
            except FileNotFoundError:
                original = None

            def set_path(value):
                winreg.SetValueEx(key, "Path", 0, winreg.REG_SZ, value)

            def get_path():
                return winreg.QueryValueEx(key, "Path")[0]

            try:
                set_path(unrelated)
                run([setup, "--bundle", bundle, "--install-to", target], cwd=work, env=env)
                require(assert_installed(target, manifest)["windowsPathOwned"], "New PATH entry was not recorded as owned")
                require(get_path() == unrelated + ";" + bin_path, "PATH entry was not appended exactly once")
                run([setup, "--bundle", bundle, "--install-to", target, "--no-path"], cwd=work, env=env)
                require(assert_installed(target, manifest)["windowsPathOwned"], "Upgrade lost PATH ownership")
                require(get_path() == unrelated + ";" + bin_path, "Upgrade changed unrelated PATH")
                modified = target / "README.md"
                original_bytes = modified.read_bytes()
                modified.write_bytes(b"modified by user")
                run([setup, "--bundle", bundle, "--uninstall-from", target], cwd=work, env=env, failure=True)
                require(modified.read_bytes() == b"modified by user" and (target / "bin/camel.exe").is_file(), "Failed uninstall changed installation")
                require(get_path() == unrelated + ";" + bin_path, "Failed uninstall changed PATH")
                modified.write_bytes(original_bytes)
                user_file = target / "personal.txt"
                user_file.write_bytes(b"keep unowned file")
                run([setup, "--bundle", bundle, "--uninstall-from", target], cwd=work, env=env)
                require(user_file.read_bytes() == b"keep unowned file", "Uninstall removed personal data")
                require(not (target / "INSTALLATION.json").exists() and not (target / "bin/camel.exe").exists(), "Managed files remain")
                require(get_path() == unrelated, "Owned PATH entry was not removed cleanly")
                run([setup, "--bundle", bundle, "--uninstall-from", target], cwd=work, env=env, failure=True)
                require(user_file.read_bytes() == b"keep unowned file", "Repeated uninstall changed unrelated folder")
                user_file.unlink()
                # A PATH entry present before installation is not owned by Camel.
                set_path(unrelated + ";" + bin_path)
                run([setup, "--bundle", bundle, "--install-to", target], cwd=work, env=env)
                require(not assert_installed(target, manifest)["windowsPathOwned"], "Pre-existing PATH entry incorrectly claimed")
                run([setup, "--bundle", bundle, "--uninstall-from", target], cwd=work, env=env)
                require(get_path() == unrelated + ";" + bin_path, "Uninstall removed a pre-existing PATH entry")
                require(not target.exists(), "Clean uninstall left managed files")
            finally:
                if original is None:
                    try:
                        winreg.DeleteValue(key, "Path")
                    except FileNotFoundError:
                        pass
                else:
                    winreg.SetValueEx(key, "Path", 0, original[1], original[0])
        require(data.read_bytes() == b"keep user data", "External user data changed")
        require(not list(work.glob(".camel-uninstall-*")), "Unexpected uninstall recovery folder")
    result = {"schema": "camel.native-lifecycle.v1", "sourceRevision": sealed["sourceRevision"], "version": build["version"], "target": build["target"], "archiveSha256": sealed["sha256"], "buildReceiptSha256": digest(bundle / "BUILD_RECEIPT.json"), "checks": {"priorCleanInstallAndUpgradeHashes": True, "agentReplay": True, "cleanUninstall": True, "repeatUninstall": True, "ownedPathRemoval": True, "preexistingPathPreserved": True, "modifiedFileRefused": True, "unownedFilePreserved": True, "externalUserDataPreserved": True}, "replay": replay, "scope": "Windows hosted native lifecycle; deterministic mock provider, not live inference"}
    output.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print("PASS: native installation lifecycle, scoped PATH removal, and offline agent replay")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("bundle", "destination", "candidate", "output"):
        parser.add_argument("--" + arg, type=Path, required=True)
    args = parser.parse_args()
    lifecycle(args.bundle.resolve(), args.destination, args.candidate.resolve(), args.output)


if __name__ == "__main__":
    main()
