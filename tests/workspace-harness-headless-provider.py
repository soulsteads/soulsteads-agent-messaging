"""Actual stopped native-profile CLI and released Harness first reply; synthetic loopback only."""
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import urllib.parse

sys.path.insert(0, str(Path(__file__).resolve().parent / "fixtures"))
from harness_setup_provider import MODEL, PROMPT, REPLY, provider


def run(binary, harness, kind, use_key):
    with tempfile.TemporaryDirectory(prefix="messaging-headless-native-") as temp:
        root = Path(temp).resolve()
        bins = root / "bin"
        bins.mkdir(mode=0o700)
        launcher = bins / "soulsteads-harness"
        shutil.copyfile(harness, launcher)
        launcher.chmod(0o700)
        setup = root / "setup"
        manifest = setup / "workspace.json"
        workspace = setup / "workspace"
        key = "synthetic-headless-model-key"
        env = {"PATH": str(bins), "HOME": str(root), "HARNESS_API_KEY": key}
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        origin = f"http://127.0.0.1:{port}"
        with provider(kind, key if use_key else None) as model, provider(kind, None) as alternate:
            threads = [threading.Thread(target=s.serve_forever, daemon=True) for s in (model, alternate)]
            for thread in threads:
                thread.start()
            endpoint = f"http://127.0.0.1:{model.server_port}/v1"
            env["HARNESS_BASE_URL"] = endpoint
            fixtures = Path(__file__).resolve().parent / "fixtures"
            subprocess.run([binary, "workspace", "setup", "--prepare", "--setup-only", "--directory",
                            setup, "--port", str(port)], env=env, cwd=root, check=True, capture_output=True, timeout=12)
            initial = manifest.read_bytes()
            code = subprocess.check_output([sys.executable, fixtures / "workspace-owner-enrollment-pty.py",
                                           binary, workspace], text=True).strip()
            password = "Disposable native headless owner password"
            cookie = None
            child = None

            def request(method, path, data=None, form=False):
                headers = {"Origin": origin}
                if cookie:
                    headers["Cookie"] = cookie
                if data is not None:
                    headers["Content-Type"] = "application/x-www-form-urlencoded" if form else "application/json"
                    data = urllib.parse.urlencode(data) if form else json.dumps(data)
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                try:
                    conn.request(method, path, data, headers)
                    response = conn.getresponse()
                    body = response.read()
                    assert key.encode() not in body
                    return response.status, response.getheaders(), body
                finally:
                    conn.close()

            def start():
                nonlocal child, cookie
                cookie = None
                child = subprocess.Popen([binary, "--serve", "--config", manifest],
                                         cwd=setup, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                for _ in range(100):
                    assert child.poll() is None, "Messaging exited before readiness"
                    try:
                        if request("GET", "/login")[0] == 200:
                            return
                    except OSError:
                        pass
                    time.sleep(.06)
                raise AssertionError("Workspace never became ready")

            def stop():
                nonlocal child
                if child is not None and child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait(timeout=3)
                child = None

            def login():
                nonlocal cookie
                status, headers, _ = request("POST", "/owner/login", {
                    "username": "fixture-owner", "password": password}, form=True)
                assert status == 303
                cookie = next(value.split(";", 1)[0] for name, value in headers if name.lower() == "set-cookie")

            def get(path):
                status, _, body = request("GET", path)
                assert status == 200
                return json.loads(body)

            args = [binary, "--config", manifest, "workspace", "configure", "native-harness",
                    "--protocol", kind, "--model", MODEL] + (["--use-host-key"] if use_key else [])

            def configure():
                result = subprocess.run(args, env=env, cwd=root, capture_output=True, timeout=10)
                assert key.encode() not in result.stdout + result.stderr
                assert endpoint.encode() not in result.stdout + result.stderr
                return result

            try:
                start()
                assert request("POST", "/owner/enroll", {
                    "username": "fixture-owner", "password": password, "code": code}, form=True)[0] == 303
                time.sleep(.6)
                login()
                assert get("/api/workspace")["agents"] == []
                owner = (workspace / "workspace-owner.json").read_bytes()
                assert configure().returncode != 0, "Running setup-only listener must exclude host edits"
                assert manifest.read_bytes() == initial and model.count == 0
                stop()

                saved = configure()
                assert saved.returncode == 0, "Stopped native-profile CLI save failed"
                assert (workspace / "workspace-owner.json").read_bytes() == owner
                raw = manifest.read_bytes()
                assert key.encode() not in raw and model.count == 0
                saved_profile = json.loads(raw)["agents"][0]["config"]["acp"]["backends"]["soulsteads"]
                conf = Path(saved_profile["args"][1])
                home = Path(saved_profile["args"][3])
                native = tomllib.loads(conf.read_text())
                assert key.encode() not in conf.read_bytes()
                assert conf.stat().st_mode & 0o777 == 0o600 and home.stat().st_mode & 0o777 == 0o700
                assert native["provider"]["base_url"] == endpoint and native["provider"]["model"] == MODEL
                assert native["grants"] == {"workspace": str(setup / "files"), "tools": []}
                if use_key:
                    assert saved_profile["env"]["HARNESS_API_KEY"] == "{env:HARNESS_API_KEY}"
                else:
                    assert "HARNESS_API_KEY" not in saved_profile["env"]
                assert configure().returncode != 0 and manifest.read_bytes() == raw

                # An ambient edit after explicit save must not redirect the credential.
                env["HARNESS_BASE_URL"] = f"http://127.0.0.1:{alternate.server_port}/v1"
                start()
                login()
                path = "/api/agents/local/chat"
                chat = get(path)
                assert request("POST", path + "/turns", {"text": PROMPT, "revision": chat["revision"]})[0] == 202
                for _ in range(100):
                    chat = get(path)
                    if chat["turns"] and chat["turns"][0]["state"] != "running":
                        break
                    time.sleep(.15)
                assert chat["turns"][0]["state"] == "completed" and chat["turns"][0]["reply"] == REPLY
                assert model.count == 1 and not model.failed and alternate.count == 0 and not alternate.failed
                assert manifest.read_bytes() == raw
                stop()
                start()
                login()
                assert get(path)["turns"][0]["reply"] == REPLY and model.count == 1
                print(f"Actual stopped native CLI {kind}, {'host key reference' if use_key else 'no key'}: owner retained, pinned endpoint, first released Harness reply and restart passed.")
            finally:
                stop()
                for server in (model, alternate):
                    server.shutdown()
                for thread in threads:
                    thread.join(timeout=5)


if __name__ == "__main__":
    binary, harness = map(lambda p: Path(p).resolve(), sys.argv[1:3])
    assert subprocess.check_output([harness, "--version"], text=True).strip() == "soulsteads-harness 0.3.0"
    run(binary, harness, "openai-compat", False)
    run(binary, harness, "openai-responses", True)
