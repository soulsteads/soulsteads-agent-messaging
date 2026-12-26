"""Disposable loopback Mattermost identity, socket auth and one requested delivery.

Only a synthetic token and one synthetic message are accepted. Audit rows contain
outcome labels, never raw credentials or provider payloads. No external networking.
"""
from base64 import b64encode
from hashlib import sha1
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import select
import struct
import sys
import threading

BOT = "gggggggggggggggggggggggggg"
CHANNEL = "bbbbbbbbbbbbbbbbbbbbbbbbbb"
USER = "cccccccccccccccccccccccccc"
POST = "hhhhhhhhhhhhhhhhhhhhhhhhhh"
REPLY = "kkkkkkkkkkkkkkkkkkkkkkkkkk"
TOKEN = "synthetic-mattermost-first-reply"
EXPECTED_MESSAGE = "Corrected model fixture reply"
AUDIT = Path(sys.argv[1])
SEND = Path(sys.argv[2])
LOCK = threading.Lock()
SENT = False

def record(outcome):
    with LOCK:
        with AUDIT.open("a") as log:
            log.write(outcome + "\n")

class Fixture(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def result(self, status, body):
        encoded = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    def do_GET(self):
        if self.path == "/api/v4/users/me":
            if self.headers.get("Authorization") != "Bearer " + TOKEN:
                record("identity_refused")
                return self.result(401, {})
            record("identity")
            return self.result(200, {"id": BOT, "username": "fixturebot"})
        if self.path != "/api/v4/websocket" or self.headers.get("Upgrade", "").lower() != "websocket":
            return self.result(404, {})
        key = self.headers.get("Sec-WebSocket-Key")
        if not key:
            return self.result(400, {})
        self.send_response(101, "Switching Protocols")
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", b64encode(sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode())
        self.end_headers()
        self.close_connection = True
        self.connection.settimeout(5)
        try:
            opcode, payload = self.frame()
            auth = json.loads(payload)
            if opcode != 1 or auth != {"seq": 1, "action": "authentication_challenge", "data": {"token": TOKEN}}:
                record("socket_refused")
                return
            self.send_frame(1, json.dumps({"seq_reply": 1, "status": "OK"}).encode())
            record("socket_authenticated")
            while True:
                global SENT
                with LOCK:
                    deliver = SEND.exists() and not SENT
                    if deliver:
                        SENT = True
                if deliver:
                    post = {"id": POST, "channel_id": CHANNEL, "root_id": "", "user_id": USER,
                            "message": "Controlled connector test"}
                    self.send_frame(1, json.dumps({"event": "posted", "data": {"channel_type": "D", "post": json.dumps(post)}}).encode())
                    record("test_message")
                if not select.select([self.connection], [], [], .1)[0]:
                    continue
                opcode, payload = self.frame()
                if opcode == 8:
                    self.send_frame(8, b"")
                    return
                if opcode == 9:
                    self.send_frame(10, payload)
        except (OSError, EOFError, ValueError, json.JSONDecodeError):
            return

    def frame(self):
        def read_exact(size):
            data = self.rfile.read(size)
            if len(data) != size:
                raise EOFError()
            return data
        first, second = read_exact(2)
        size = second & 127
        if size == 126:
            size = struct.unpack("!H", read_exact(2))[0]
        elif size == 127:
            size = struct.unpack("!Q", read_exact(8))[0]
        if not (second & 128) or size > 65536:
            raise ValueError("invalid fixture frame")
        mask = read_exact(4)
        raw = read_exact(size)
        return first & 15, bytes(byte ^ mask[i % 4] for i, byte in enumerate(raw))

    def send_frame(self, opcode, payload):
        if len(payload) < 126:
            head = bytes([0x80 | opcode, len(payload)])
        else:
            head = bytes([0x80 | opcode, 126]) + struct.pack("!H", len(payload))
        self.connection.sendall(head + payload)

    def do_POST(self):
        if self.path != "/api/v4/posts" or self.headers.get("Authorization") != "Bearer " + TOKEN:
            return self.result(404, {})
        try:
            size = int(self.headers["Content-Length"])
            if not 0 < size <= 65536:
                raise ValueError()
            body = json.loads(self.rfile.read(size))
            if body.get("channel_id") != CHANNEL or body.get("root_id") != POST or EXPECTED_MESSAGE not in body.get("message", ""):
                record("unexpected_post")
                return self.result(400, {})
        except (ValueError, KeyError, json.JSONDecodeError):
            return self.result(400, {})
        record("delivered")
        self.result(200, {"id": REPLY, "channel_id": CHANNEL, "root_id": POST,
                          "user_id": BOT, "message": body["message"]})

with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
    print(server.server_port, flush=True)
    server.serve_forever()
