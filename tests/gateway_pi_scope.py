"""Drive the installed Pi directly and through the real Messaging CLI.

The provider and credentials are fixtures. No external service is contacted.
"""
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

KEY = "MESSAGING_PI_FIXTURE_KEY"
OTHER = "MESSAGING_PI_FIXTURE_UNRELATED"
VALUE = "synthetic-local-provider-value"
REPLY = "PI_GATEWAY_SCOPE_OK"


def main():
    bridge, pi = map(lambda name: Path(name).resolve(strict=True), sys.argv[1:])
    requests = []

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            accepted = self.headers.get("Authorization") == "Bearer " + VALUE
            requests.append((self.path, accepted, request.get("model")))
            if not accepted:
                body = b'{"error":{"message":"invalid fixture credential"}}'
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
            else:
                def chunk(delta, reason):
                    return "data: " + json.dumps({
                        "id": "gateway-scope-fixture", "object": "chat.completion.chunk",
                        "created": 1, "model": "fixture",
                        "choices": [{"index": 0, "delta": delta, "finish_reason": reason}],
                    }) + "\n\n"

                body = (chunk({"role": "assistant", "content": REPLY}, None)
                        + chunk({}, "stop") + "data: [DONE]\n\n").encode()
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        root = Path(directory)
        profile = root / "profile"
        profile.mkdir()
        (profile / "models.json").write_text(json.dumps({"providers": {"owned-local": {
            "baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
            "api": "openai-completions", "apiKey": "$" + KEY,
            "models": [{"id": "fixture", "name": "Fixture", "reasoning": False,
                        "input": ["text"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                        "contextWindow": 10000, "maxTokens": 1024}],
        }}}))
        (profile / "settings.json").write_text(json.dumps({
            "defaultProvider": "owned-local", "defaultModel": "fixture",
            "defaultThinkingLevel": "off", "packages": [], "autoUpdate": "off",
        }))
        audit = root / "adapter-launch.txt"
        wrapper = root / "pi-wrapper"
        wrapper.write_text(
            "#!/bin/sh\n"
            + f'test -z "${{{OTHER}+set}}" || exit 91\n'
            + f'printf "%s\\n" "${{{KEY}+mapped}}" >> {shlex.quote(str(audit))}\n'
            + f'exec {shlex.quote(str(pi))} "$@"\n'
        )
        wrapper.chmod(0o700)
        server_thread = Thread(target=server.serve_forever, daemon=True)
        server_thread.start()
        try:
            expected = ("/v1/chat/completions", True, "fixture")
            common = {"PI_CODING_AGENT_DIR": str(profile), "PI_OFFLINE": "1"}
            env = {"PATH": os.environ["PATH"], "HOME": str(root), KEY: VALUE, OTHER: "not-forwarded"}

            def invoke(argv, variables):
                return subprocess.run(argv, cwd=root, env=variables, text=True,
                                      capture_output=True, timeout=60)

            direct = invoke([pi, "--no-session", "--no-mcp", "--provider", "owned-local", "--model", "fixture", "-p", "Reply with fixture text"], {**env, **common})
            assert direct.returncode == 0 and REPLY in direct.stdout, direct.stderr
            assert requests == [expected], requests

            for scoped in (False, True):
                pi_env = {**common, "PI_PATH": str(wrapper)}
                if scoped:
                    pi_env[KEY] = "{env:" + KEY + "}"
                config = root / f"bridge-{scoped}.json"
                config.write_text(json.dumps({
                    "sessionStorePath": str(root / f"session-{scoped}.json"),
                    "acp": {"defaultBackend": "pi", "backends": {"pi": {"env": pi_env}}},
                }))
                result = invoke([bridge, "--config", config, "--no-images", "Reply with fixture text"], env)
                if scoped:
                    assert result.returncode == 0 and REPLY in result.stdout, result.stderr
                    assert requests == [expected, expected], requests
                else:
                    assert REPLY not in result.stdout and requests == [expected], (result.returncode, requests)
                assert audit.read_text().splitlines() == (["", "mapped"] if scoped else [""])

            print("Pi direct and scoped gateway prompts passed; unmapped key and unrelated variable stayed out.")
        finally:
            server.shutdown()
            server_thread.join(timeout=3)


if __name__ == "__main__":
    main()
