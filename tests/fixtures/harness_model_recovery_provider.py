"""Controlled model recovery peer: auditable 401/404 and successful requests.
No application credential or live endpoint is used; audit contains only codes.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys

class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            size = int(self.headers['Content-Length'])
            assert 0 < size < 65536
            data = json.loads(self.rfile.read(size))
            assert self.path == '/v1/chat/completions' and not data.get('tools')
            if self.headers.get('Authorization') != 'Bearer synthetic-correct-model-key':
                status, code = 401, 'credential_refused'
            elif data['model'] != 'qa-correct-model':
                status, code = 404, 'model_not_found'
            else:
                status, code = 200, 'ok'
            if status == 200:
                body = {'model': 'qa-correct-model', 'choices': [{'finish_reason': 'stop', 'message': {'role': 'assistant', 'content': 'Corrected model fixture reply'}}]}
            else:
                body = {'error': {'message': 'Fixture provider refused request', 'code': code}}
        except Exception:
            status, code, body = 500, 'fixture_error', {'error': {'message': 'Fixture request invalid'}}
        with self.server.audit.open('a') as output:
            output.write(code+'\n')
        raw = json.dumps(body).encode()
        self.send_response(status); self.send_header('Content-Type','application/json'); self.send_header('Content-Length',str(len(raw))); self.end_headers(); self.wfile.write(raw)

with ThreadingHTTPServer(('127.0.0.1',0),Provider) as server:
    server.audit = Path(sys.argv[1]); print(server.server_port,flush=True); server.serve_forever()
