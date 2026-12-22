"""Test first-run native Harness Workspace setup. No real model account is used.

Normal CI mode verifies preparation and refusal before state creation with a
non-running executable. Pass --live-fixture with an installed released
soulsteads-harness on PATH to drive a real ACP turn against a loopback model
fixture. This does not qualify systemd, macOS or live providers.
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
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def config_for(root, model_url):
    workspace = root / "project"
    home = root / "harness-state"
    for directory in (workspace, home):
        directory.mkdir(mode=0o700)
    (workspace / "notes.txt").write_text("Release notes belong in docs/.\n")
    config = root / "harness.toml"
    config.write_text(
        '[agent]\nid = "reader"\ninstructions = "Use read_file on notes.txt."\n'
        f'[provider]\nbase_url = "{model_url}"\nmodel = "qa-fixture"\n'
        f'[grants]\nworkspace = {json.dumps(str(workspace))}\ntools = ["read_file"]\n')
    config.chmod(0o600)
    return config, home, workspace


def setup(binary, env, directory, *extra, success=True):
    result = subprocess.run(
        [binary, "workspace", "setup", "--prepare", "--directory", str(directory),
         *map(str, extra)], env=env, capture_output=True, timeout=30)
    if success:
        assert result.returncode == 0, result.stderr.decode(errors="replace")
    else:
        assert result.returncode != 0
        assert not directory.exists()
    return result


def prepare_test(binary):
    with tempfile.TemporaryDirectory(prefix="harness-workspace-prepare-") as temporary:
        root = Path(temporary).resolve()
        config, home, workspace = config_for(root, "http://127.0.0.1:18002/v1")
        tools = root / "tools"
        tools.mkdir(mode=0o700)
        for name in ("soulsteads-harness", "codex"):
            stub = tools / name
            stub.write_text("#!/bin/sh\nexit 91\n")
            stub.chmod(0o700)
        env = {**os.environ, "PATH": str(tools) + os.pathsep + os.environ["PATH"]}
        target = root / "messaging"
        first = setup(binary, env, target, "--backend", "soulsteads", success=False)
        assert b"--harness-config" in first.stderr
        setup(binary, env, target, "--backend", "soulsteads",
              "--harness-config", config, success=False)
        opts = ["--backend", "soulsteads", "--harness-config", config, "--harness-home", home]
        malformed = root / "malformed.toml"
        malformed.write_text("bad = [")
        malformed.chmod(0o600)
        setup(binary, env, target, "--backend", "soulsteads",
              "--harness-config", malformed, "--harness-home", home, success=False)
        setup(binary, env, target, "--backend", "codex",
              "--harness-config", config, "--harness-home", home, success=False)
        initial_config = config.read_text()
        config.write_text(initial_config.replace(
            'model = "qa-fixture"', 'model = "qa-fixture"\napi_key_env = "QA_HARNESS_KEY"'))
        env.pop("QA_HARNESS_KEY", None)
        missing = setup(binary, env, target, *opts, success=False)
        assert b"QA_HARNESS_KEY" in missing.stderr
        env["QA_HARNESS_KEY"] = "disposable-key-not-for-any-provider"
        result = setup(binary, env, target, *opts)
        manifest = target / "workspace.json"
        original = manifest.read_bytes()
        secret = (target / "login-key").read_bytes()
        native = json.loads(original)["agents"][0]["config"]["acp"]
        assert native["defaultBackend"] == "soulsteads"
        assert native["backends"]["soulsteads"] == {
            "command": str(tools / "soulsteads-harness"),
            "args": ["--config", str(config), "--home", str(home), "acp"],
            "agentHome": str(workspace),
            "env": {"QA_HARNESS_KEY": "{env:QA_HARNESS_KEY}"},
        }
        assert env["QA_HARNESS_KEY"].encode() not in original + result.stdout + result.stderr
        setup(binary, env, target, *opts)
        assert manifest.read_bytes() == original
        assert (target / "login-key").read_bytes() == secret
        assert not any(home.iterdir()), "Workspace preparation must not start Harness"
        print("Guided Harness preparation and missing-input refusal verified.")


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            assert self.path == "/v1/chat/completions"
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert data["model"] == "qa-fixture"
            messages = data["messages"]
            tool_messages = [message for message in messages if message["role"] == "tool"]
            self.server.requests.append(data)
            if not tool_messages:
                names = [item["function"]["name"] for item in data.get("tools", [])]
                assert "read_file" in names
                message = {"role": "assistant", "tool_calls": [{
                    "id": "qa-read", "type": "function",
                    "function": {"name": "read_file", "arguments": '{"path":"notes.txt"}'},
                }]}
                finish = "tool_calls"
            else:
                assert "Release notes belong in docs/." in tool_messages[-1]["content"]
                message = {"role": "assistant", "content": "Release notes belong in docs/ (notes.txt)."}
                finish = "stop"
            body = {"model": "qa-fixture", "choices": [
                {"message": message, "finish_reason": finish}]}
            status = 200
        except Exception:
            self.server.failed = True
            body, status = {"error": "fixture rejected provider request"}, 500
        encoded = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


def live_fixture(binary):
    assert shutil.which("soulsteads-harness"), "Install native Harness on PATH first"
    with tempfile.TemporaryDirectory(prefix="harness-workspace-live-") as temporary:
        root = Path(temporary).resolve()
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as model:
            model.requests = []
            model.failed = False
            thread = threading.Thread(target=model.serve_forever, daemon=True)
            thread.start()
            try:
                config, home, _ = config_for(root, f"http://127.0.0.1:{model.server_port}/v1")
                with socket.socket() as reservation:
                    reservation.bind(("127.0.0.1", 0))
                    port = reservation.getsockname()[1]
                target = root / "messaging"
                env = os.environ.copy()
                opts = ["--backend", "soulsteads", "--harness-config", str(config),
                        "--harness-home", str(home), "--port", str(port)]
                setup(binary, env, target, *opts)
                original = (target / "workspace.json").read_bytes()
                key = (target / "login-key").read_text().strip()
                origin = f"http://127.0.0.1:{port}"
                path = "/api/agents/local/chat"
                # Use exact loopback host throughout; never follow arbitrary redirects.
                for replay in (False, True):
                    with (root / "server.log").open("ab") as log:
                        process = subprocess.Popen(
                            [binary, "workspace", "setup", "--foreground",
                             "--directory", str(target), *opts], env=env,
                            stdout=log, stderr=log)
                    conn = None
                    try:
                        for _ in range(100):
                            assert process.poll() is None, "Workspace process exited"
                            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
                            try:
                                conn.request("GET", "/login")
                                response = conn.getresponse()
                                response.read()
                                assert response.status == 200
                                break
                            except OSError:
                                conn.close()
                                time.sleep(0.1)
                        else:
                            raise AssertionError("Workspace did not start")
                        conn.request("POST", "/login", body=urllib.parse.urlencode(
                            {"access_key": key}), headers={
                                "Origin": origin, "Content-Type": "application/x-www-form-urlencoded"})
                        response = conn.getresponse()
                        response.read()
                        cookie = response.getheader("Set-Cookie")
                        assert response.status == 303 and cookie
                        assert "HttpOnly" in cookie and "Secure" in cookie
                        headers = {"Cookie": cookie.split(";", 1)[0], "Origin": origin,
                                   "Content-Type": "application/json"}

                        def get_chat():
                            conn.request("GET", path, headers=headers)
                            response = conn.getresponse()
                            assert response.status == 200
                            return json.loads(response.read())

                        chat = get_chat()
                        if not replay:
                            assert not model.requests, "Preparation/sign-in must not call the model"
                            conn.request("POST", path + "/turns", body=json.dumps({
                                "text": "Read notes.txt and report the location.",
                                "revision": chat["revision"],
                            }), headers=headers)
                            response = conn.getresponse()
                            response.read()
                            assert response.status == 202
                            for _ in range(100):
                                chat = get_chat()
                                if chat["turns"] and chat["turns"][0]["state"] != "running":
                                    break
                                time.sleep(0.2)
                            else:
                                raise AssertionError("Native Harness turn did not settle")
                        turn, = chat["turns"]
                        assert turn["state"] == "completed" and "Release notes belong in docs/" in turn["reply"]
                        assert len(model.requests) == 2 and not model.failed
                        assert (target / "workspace.json").read_bytes() == original
                        assert (target / "login-key").read_text().strip() == key
                    finally:
                        if conn is not None:
                            conn.close()
                        process.terminate()
                        try:
                            process.wait(timeout=10)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait()
                print("Real Messaging -> native Harness ACP -> scripted loopback model passed, including reopen.")
            finally:
                model.shutdown()
                thread.join(timeout=5)


if __name__ == "__main__":
    binary = shutil.which("soulsteads-messaging")
    assert binary, "Build or install Messaging first"
    prepare_test(binary)
    if sys.argv[1:] == ["--live-fixture"]:
        live_fixture(binary)
    elif sys.argv[1:]:
        raise SystemExit("usage: workspace-native-harness.py [--live-fixture]")
