"""Controlled local provider for real native Harness setup qualification.
Only accepts the expected harmless fixture request; no live provider is used.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sys

MODEL = "qa-web-native-model"
PROMPT = "Quickstart model setup"
REPLY = "Native Harness model setup reply"


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.failed = True
        self.respond(404, {"error": "unexpected fixture request"})

    def do_POST(self):
        state = self.server
        try:
            size = int(self.headers["Content-Length"])
            assert 0 < size < 65536
            body = json.loads(self.rfile.read(size))
            assert body["model"] == MODEL
            expected = None if state.key is None else "Bearer " + state.key
            assert self.headers.get("Authorization") == expected
            assert not body.get("tools"), "Generated ordinary-chat profile granted tools"
            assert not body.get("stream", False)
            if state.kind == "openai-compat":
                assert self.path == "/v1/chat/completions"
                assert body["messages"][-1]["content"] == PROMPT
                response = {"model": MODEL, "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": REPLY}}]}
            else:
                assert self.path == "/v1/responses" and body["store"] is False
                assert body["input"][-1]["content"] == PROMPT
                response = {"object": "response", "id": "resp_fixture", "model": MODEL, "status": "completed", "error": None,
                            "incomplete_details": None, "output": [{"type": "message", "id": "msg_fixture", "role": "assistant", "status": "completed",
                            "content": [{"type": "output_text", "text": REPLY, "annotations": []}]}], "usage": None}
            state.count += 1
            if state.audit is not None:
                state.audit.write_text(str(state.count))
            self.respond(200, response)
        except Exception:
            state.failed = True
            self.respond(500, {"error": "fixture request refused"})

    def respond(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def provider(kind, key, audit=None):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    server.kind, server.key, server.audit = kind, key, audit
    server.count, server.failed = 0, False
    return server


if __name__ == "__main__":
    with provider(os.environ["FIXTURE_KIND"], os.environ.get("FIXTURE_KEY"), Path(sys.argv[1])) as server:
        print(server.server_port, flush=True)
        server.serve_forever()
