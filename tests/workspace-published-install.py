"""Install the real published native package through the candidate streamed installer."""
import http.cookiejar
import os
from pathlib import Path
import shutil
import sys
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

fixture = Path("tests/fixtures/workspace-quickstart-codex.py")
with tempfile.TemporaryDirectory(prefix="messaging-published-") as tmp:
    root = Path(tmp).resolve()
    env = {**os.environ, "HOME": str(root), "XDG_DATA_HOME": str(root / "data"),
           "XDG_CONFIG_HOME": str(root / "config"),
             "PATH": os.pathsep.join((str(root), str(Path(sys.executable).parent), "/usr/bin", "/bin"))}
    env.pop("XDG_RUNTIME_DIR", None)
    env.pop("DBUS_SESSION_BUS_ADDRESS", None)
    fake = root / "codex"
    shutil.copyfile(fixture, fake)
    fake.chmod(0o700)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    trial = root / ".soulsteads/messaging/workspace"
    opts = ["--directory", str(trial), "--port", str(port)]
    installer = root / "install.sh"
    subprocess.run(["curl", "-fsSL", "--retry", "3", "--retry-delay", "2", "--retry-all-errors",
                    "-o", str(installer), os.environ["INSTALLER_URL"]],
                   env=env, check=True, timeout=150)
    subprocess.run(["/bin/bash", "-s", "--", "--prepare", "--no-browser", "--port", str(port)],
                   input=installer.read_bytes(), env=env, check=True, timeout=270)
    binary = root / ".soulsteads/bin/soulsteads-messaging"
    assert binary.is_file() and not binary.is_symlink() and os.access(binary, os.X_OK)
    assert binary.parent.stat().st_mode & 0o777 == 0o700
    assert trial.parent.stat().st_mode & 0o777 == 0o700
    assert trial.stat().st_mode & 0o777 == 0o700
    assert not (root / "data/soulsteads-agent-messaging").exists()
    assert not (root / ".soulsteads-messaging-local").exists()
    version = subprocess.check_output([binary, "--version"], env=env, text=True).strip()
    key_path = trial / "login-key"
    key = key_path.read_text().strip()
    assert key and key_path.stat().st_mode & 0o777 == 0o600
    manifest = trial / "workspace.json"
    frozen = manifest.read_bytes()

    class LoopbackPolicy(http.cookiejar.DefaultCookiePolicy):
        def return_ok_secure(self, cookie, request):
            return request.host == f"127.0.0.1:{port}" or super().return_ok_secure(cookie, request)

    for _ in range(2):
        if sys.platform == "darwin":
            # Verify the default installer mode actually runs the published
            # native macOS binary in the foreground; no launchd service.
            process = subprocess.Popen(["/bin/bash", "-s", "--", "--no-browser", *opts],
                env={**env, "PATH": str(binary.parent) + os.pathsep + env["PATH"]},
                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            process.stdin.write(installer.read_bytes())
            process.stdin.close()
        else:
            process = subprocess.Popen([binary, "workspace", "setup", "--foreground", *opts],
                                       env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            browser = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar(LoopbackPolicy())))
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and process.poll() is None:
                try:
                    with browser.open(base + "/login", timeout=1) as response:
                        assert response.status == 200
                    break
                except urllib.error.URLError:
                    time.sleep(0.1)
            else:
                raise AssertionError("Published Workspace did not start")
            login = urllib.request.Request(base + "/login",
                data=urllib.parse.urlencode({"access_key": key}).encode(), headers={"Origin": base})
            with browser.open(login, timeout=5) as response:
                assert response.status == 200
            with browser.open(base + "/api/workspace", timeout=5) as response:
                assert response.status == 200
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
    assert manifest.read_bytes() == frozen and key_path.read_text().strip() == key
    print(f"Published {version}: release install, foreground sign-in and restart passed.")
