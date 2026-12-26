"""Actual stopped-host setup-only → owner login → reviewed working directory → reply.

The native Codex process is a deterministic local fixture, not a live account.
No external model or connector network calls occur.
"""
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse


def run(binary: Path):
    fixtures = Path(__file__).resolve().parent / "fixtures"
    with tempfile.TemporaryDirectory(prefix="messaging-bootstrap-") as temporary:
        root = Path(temporary).resolve()
        binaries = root / "bin"
        binaries.mkdir(mode=0o700)
        directory = root / "setup"
        project = root / "project"
        project.mkdir(mode=0o700)
        alias = root / "alias"
        alias.symlink_to(project, target_is_directory=True)
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        origin = f"http://127.0.0.1:{port}"
        env = {"PATH": str(binaries) + ":/usr/bin:/bin", "HOME": str(root)}
        opts = ["--directory", str(directory), "--port", str(port)]
        setup = [str(binary), "workspace", "setup", "--prepare", *opts]
        manifest = directory / "workspace.json"
        workspace = directory / "workspace"

        def command(args, success=True):
            result = subprocess.run(args, env=env, cwd=root,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=12)
            assert (result.returncode == 0) == success, "Unexpected setup/config command result"
            return result

        command([*setup, "--setup-only"])
        prepared = manifest.read_bytes()
        assert json.loads(prepared)["agents"] == []
        assert json.loads(prepared)["privateWorkspace"]["setupOnly"] is True
        saved = command([str(binary), "workspace", "configure", "status", "--json", "--config", str(manifest)])
        summary = json.loads(saved.stdout)
        assert summary == {"source": "saved_manifest", "setupOnly": True, "connectionVerified": False, "agent": None}
        connectors = command([str(binary), "workspace", "connectors", "--json", "--config", str(manifest)])
        assert json.loads(connectors.stdout)["setupOnly"] is True
        assert json.loads(connectors.stdout)["agents"] == []
        denied = command([str(binary), "workspace", "configure", "backend", "codex", "--config", str(manifest)], success=False)
        assert b"setup-only" in denied.stderr and b"--complete" in denied.stderr
        assert manifest.read_bytes() == prepared
        command([*setup, "--setup-only"])
        assert manifest.read_bytes() == prepared
        # No owner code exists yet. A setup-only listener must not start with
        # an integration access key, nor a legacy-key browser sign-in page.
        command([str(binary), "--check-config", "--config", str(manifest)])
        command([str(binary), "--check-startup", "--config", str(manifest)], success=False)
        command([str(binary), "--serve", "--config", str(manifest)], success=False)
        for field, value in [("setupOnly", False), ("browserLogin", False),
                             ("configurationEditor", False), ("toolApprovals", True),
                             ("managerLoginOrigin", "http://127.0.0.1:9999"),
                             ("telegramLiveApply", True),
                             ("agents", ["local"])]:
            invalid = json.loads(prepared)
            invalid["privateWorkspace"][field] = value
            candidate = directory / "invalid.json"
            candidate.write_text(json.dumps(invalid))
            candidate.chmod(0o600)
            command([str(binary), "--check-config", "--config", str(candidate)], success=False)
            candidate.unlink()
        code = subprocess.check_output([sys.executable, str(fixtures / "workspace-owner-enrollment-pty.py"),
                                        str(binary), str(workspace)], text=True).strip()
        assert code.startswith("swe_")
        key = (directory / "login-key").read_text().strip()
        password = "disposable first owner password"
        cookie = None
        child = None

        def request(method, path, data=None, form=False, signed=True):
            headers = {"Origin": origin}
            if signed and cookie:
                headers["Cookie"] = cookie
            if data is not None:
                headers["Content-Type"] = "application/x-www-form-urlencoded" if form else "application/json"
                data = urllib.parse.urlencode(data) if form else json.dumps(data)
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                conn.request(method, path, data, headers)
                response = conn.getresponse()
                return response.status, response.getheaders(), response.read()
            finally:
                conn.close()

        def start(resume=False):
            nonlocal child, cookie
            cookie = None
            invocation = [binary, "workspace", "setup", "--foreground", "--directory", directory, "--no-browser"] if resume else [binary, "--serve", "--config", manifest]
            child = subprocess.Popen(invocation, cwd=directory,
                                     env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            for _ in range(100):
                assert child.poll() is None, "Workspace stopped before ready"
                try:
                    if request("GET", "/login")[0] == 200:
                        return
                except OSError:
                    pass
                time.sleep(0.06)
            raise AssertionError("Workspace never became ready")

        def stop():
            nonlocal child
            if child is not None and child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=3)
            child = None

        def login():
            nonlocal cookie
            status, headers, _ = request("POST", "/owner/login",
                                         {"username": "fixture-owner", "password": password}, form=True)
            assert status == 303
            cookie = next(v.split(";", 1)[0] for k, v in headers if k.lower() == "set-cookie")
            assert cookie.startswith("__Host-messaging-workspace=")

        def get(path):
            status, _, body = request("GET", path)
            assert status == 200
            return json.loads(body)

        def patch(body, success=True):
            status, _, response = request("PATCH", "/api/configuration", body)
            assert (status == 200) == success, "Unexpected configuration result"
            return json.loads(response) if success else None

        try:
            start()
            assert request("GET", "/api/configuration", signed=False)[0] == 401
            assert request("POST", "/login", {"access_key": key}, form=True)[0] == 401
            assert request("POST", "/owner/enroll", {"code": code, "username": "fixture-owner",
                                                     "password": password}, form=True)[0] == 303
            time.sleep(.6)
            login()
            assert get("/api/workspace")["setupOnly"] is True
            assert get("/api/workspace")["agents"] == []
            assert b"Continue setup" in request("GET", "/")[2]
            config = get("/api/configuration")
            assert config["setupOnly"] is True and config["agents"] == []
            patch({"kind":"agentNetwork","revision":config["revision"],
                   "network":{"enabled":False,"peers":[]}}, success=False)
            assert request("POST", "/api/agents/local/chat/turns",
                           {"text":"must not dispatch","revision":1})[0] != 202
            assert manifest.read_bytes() == prepared
            owner = (workspace / "workspace-owner.json").read_bytes()
            assert code.encode() not in owner and password.encode() not in owner
            # Only the host can install a backend. The fixture checks its real
            # thread/start working directory, not just the saved JSON.
            codex = binaries / "codex"
            script = (fixtures / "workspace-quickstart-codex.py").read_text()
            marker = '    elif method == "thread/start":\n'
            assert marker in script
            codex.write_text(script.replace(marker, marker + f"        assert params['cwd'] == {str(project)!r}\n"))
            codex.chmod(0o700)
            completion = [*setup, "--complete", "--backend", "codex"]
            command([*completion, "--agent-directory", str(project)], success=False)
            assert manifest.read_bytes() == prepared
            stop()
            command([*completion, "--agent-directory", str(alias)], success=False)
            assert manifest.read_bytes() == prepared
            command([*completion, "--agent-directory", str(project)])
            saved = command([str(binary), "workspace", "configure", "status", "--json", "--config", str(manifest)])
            summary = json.loads(saved.stdout)
            assert summary["setupOnly"] is False and summary["agent"]["defaultBackend"] == "codex"
            assert str(project).encode() not in saved.stdout
            completed = json.loads(manifest.read_bytes())
            assert completed["agents"][0]["id"] == "local"
            assert completed["privateWorkspace"].get("setupOnly") is None
            assert completed["agents"][0]["config"]["acp"]["agentHome"] == str(directory / "files")
            assert (workspace / "workspace-owner.json").read_bytes() == owner
            assert (directory / "login-key").read_text().strip() == key
            after = manifest.read_bytes()
            command([*completion, "--agent-directory", str(project)], success=False)
            assert manifest.read_bytes() == after
            command([str(binary), "workspace", "configure", "connector", "telegram", "--disable", "--allow-user", "123", "--config", str(manifest)])
            edited = manifest.read_bytes()
            saved_key = (directory / "login-key").read_bytes()
            command([*setup, "--backend", "codex", "--agent-directory", str(project)])
            command([str(binary), "workspace", "setup", "--prepare", "--directory", str(directory)])
            assert manifest.read_bytes() == edited and (directory / "login-key").read_bytes() == saved_key
            different_port = str(1024 if port != 1024 else 1025)
            for extra in [("--backend", "pi"), ("--port", different_port), ("--harness-config", str(project / "wrong.toml"))]:
                mismatch = command([str(binary), "workspace", "setup", "--prepare", "--directory", str(directory), *extra], success=False)
                assert b"Existing Workspace settings differ" in mismatch.stderr
                assert manifest.read_bytes() == edited and (directory / "login-key").read_bytes() == saved_key
            start()
            login()
            config = get("/api/configuration")
            assert config["setupOnly"] is False
            assert config["agents"][0]["directory"]["selected"] == "files"
            assert "project" in [row["id"] for row in config["agents"][0]["directory"]["choices"]]
            chosen = patch({"kind":"agentDirectory","agent":"local","revision":config["revision"],
                            "choice":"project","confirmed":False})
            assert chosen["agents"][0]["directory"]["selected"] == "project"
            assert chosen["pendingRestart"] is True
            stop()
            edited = manifest.read_bytes()
            start(resume=True)
            assert manifest.read_bytes() == edited and (directory / "login-key").read_bytes() == saved_key
            login()
            config = get("/api/configuration")
            assert config["pendingRestart"] is False
            assert config["agents"][0]["directory"]["selected"] == "project"
            path = "/api/agents/local/chat"
            chat = get(path)
            assert request("POST", path + "/turns", {"text":"Quickstart test","revision":chat["revision"]})[0] == 202
            for _ in range(100):
                chat = get(path)
                if chat["turns"] and chat["turns"][0]["state"] == "completed":
                    break
                time.sleep(.1)
            assert chat["turns"][0]["state"] == "completed"
            assert chat["turns"][0]["reply"] == "Quickstart test reply"
            print("Actual setup-only no-agent owner enrollment → blocked dispatch/live promotion → reviewed backend and directory → first native fixture reply passed.")
        finally:
            stop()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve())
