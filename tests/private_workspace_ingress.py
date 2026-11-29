#!/usr/bin/env python3
"""Exercise the example ingress with a disposable Nginx and upstream."""
import base64
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
import unittest


class PrivateIngressTest(unittest.TestCase):
    def test_password_required_and_assertion_replaced(self):
        observed = []

        class Upstream(BaseHTTPRequestHandler):
            def do_GET(self):
                observed.append((self.path, self.headers.get_all('X-Workspace-User'),
                                 self.headers.get('Authorization'), self.headers.get('Upgrade')))
                self.send_response(204)
                self.end_headers()

            def log_message(self, format, *args):
                pass

        example = Path(__file__).resolve().parents[1] / 'docs/examples/private-workspace-location.nginx'
        with tempfile.TemporaryDirectory(prefix='workspace-ingress-') as directory, ThreadingHTTPServer(('127.0.0.1', 0), Upstream) as upstream:
            root = Path(directory)
            credentials = root / 'auth'
            # Disposable fixture password, never used outside the test.
            subprocess.run(['htpasswd', '-Bci', str(credentials), 'owner'], input='fixture-password\n', text=True, check=True, capture_output=True)
            location = example.read_text().replace('/etc/nginx/private-messaging.htpasswd', str(credentials))
            with socket.socket() as listener:
                listener.bind(('127.0.0.1', 0))
                port = listener.getsockname()[1]
            config = root / 'nginx.conf'
            config.write_text(f'''
worker_processes 1;
error_log stderr;
pid {root}/nginx.pid;
daemon off;
events {{ worker_connections 32; }}
http {{
    access_log off;
    client_body_temp_path {root}/client;
    proxy_temp_path {root}/proxy;
    fastcgi_temp_path {root}/fastcgi;
    uwsgi_temp_path {root}/uwsgi;
    scgi_temp_path {root}/scgi;
    map $http_upgrade $workspace_connection {{ default upgrade; '' close; }}
    upstream workspace_backend {{ server 127.0.0.1:{upstream.server_port}; }}
    server {{ listen 127.0.0.1:{port}; {location} }}
}}
''')
            worker = threading.Thread(target=upstream.serve_forever)
            worker.start()
            try:
                command = ['nginx', '-p', str(root), '-c', str(config)]
                subprocess.run(command + ['-t'], check=True, capture_output=True)
                with subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proxy:
                    try:
                        for _ in range(30):
                            try:
                                with socket.create_connection(('127.0.0.1', port), timeout=0.2):
                                    break
                            except OSError:
                                if proxy.poll() is not None:
                                    self.fail('Disposable Nginx exited before listening')
                                time.sleep(0.1)
                        else:
                            self.fail('Disposable Nginx did not start')

                        def request(path, password=None, upgrade=False):
                            headers = {'X-Workspace-User': 'spoofed'}
                            if password is not None:
                                value = base64.b64encode(f'owner:{password}'.encode()).decode()
                                headers['Authorization'] = f'Basic {value}'
                            if upgrade:
                                headers.update({'Connection': 'Upgrade', 'Upgrade': 'websocket'})
                            conn = http.client.HTTPConnection('127.0.0.1', port, timeout=3)
                            try:
                                conn.request('GET', path, headers=headers)
                                with conn.getresponse() as response:
                                    response.read()
                                    return response.status
                            finally:
                                conn.close()

                        self.assertEqual(request('/sessions'), 401)
                        self.assertEqual(request('/ws', 'wrong-password', upgrade=True), 401)
                        self.assertEqual(observed, [])
                        self.assertEqual(request('/sessions', 'fixture-password'), 204)
                        self.assertEqual(request('/ws', 'fixture-password', upgrade=True), 204)
                        self.assertEqual(observed, [('/sessions', ['owner'], None, None),
                                                    ('/ws', ['owner'], None, 'websocket')])
                    finally:
                        proxy.terminate()
                        proxy.wait(timeout=5)
            finally:
                upstream.shutdown()
                worker.join(timeout=5)


if __name__ == '__main__':
    unittest.main()
