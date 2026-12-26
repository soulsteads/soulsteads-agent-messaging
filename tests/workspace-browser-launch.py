"""Actual native streamed setup with a controlled desktop-opener fixture.

No GUI is launched. Each fixture opener only accepts the one private URL and
checks its real HTTP login route before recording success. Linux user-manager
commands are simulated; foreground is the actual native service process.
"""
import errno
import fcntl
import http.client
import json
import os
from pathlib import Path
import pty
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import termios
import time
import urllib.request
import urllib.parse

ROOT = Path(__file__).resolve().parents[1]


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def ready(port):
    try:
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                f"http://127.0.0.1:{port}/login", timeout=0.4) as response:
            return response.status == 200 and b"Soulsteads" in response.read()
    except OSError:
        return False


def listener_closed(port):
    with socket.socket() as probe:
        probe.settimeout(0.4)
        return probe.connect_ex(("127.0.0.1", port)) == errno.ECONNREFUSED


def until(condition, child=None, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return
        if child is not None and child.poll() is not None:
            raise AssertionError("Workspace exited before readiness")
        time.sleep(0.05)
    raise AssertionError("Workspace or opener did not become ready")


def tty_process(command, env, *, stream=None):
    master, slave = pty.openpty()

    def acquire_terminal():
        os.setsid()
        # Streamed stdin is a pipe; the output PTY is the controlling
        # terminal, just as in a real interactive curl | bash install.
        fcntl.ioctl(1, termios.TIOCSCTTY, 0)

    try:
        child = subprocess.Popen(command, env=env,
                                 stdin=slave if stream is None else subprocess.PIPE,
                                 stdout=slave, stderr=slave, preexec_fn=acquire_terminal)
    except BaseException:
        os.close(master)
        raise
    finally:
        os.close(slave)
    os.set_blocking(master, False)
    if stream is not None:
        try:
            child.stdin.write(stream)
            child.stdin.close()
        except BaseException:
            child.kill()
            child.wait(timeout=5)
            os.close(master)
            raise
    return child, master


def tty_stream(opts, env):
    # Bash consumes the actual script from a pipe, then execs the native
    # foreground process. Its PID is ours to stop directly, without a nested
    # shell pipeline or process-group signal (which can fail on macOS).
    command = ["/bin/bash", "--noprofile", "--norc", "-s", "--", *opts]
    return tty_process(command, env, stream=(ROOT / "install.sh").read_bytes())


def read_terminal(master):
    output = bytearray()
    while True:
        try:
            data = os.read(master, 8192)
        except OSError as error:
            if error.errno in {errno.EIO, errno.EAGAIN}:
                break
            raise
        if not data:
            break
        output.extend(data)
    return bytes(output)


def stop(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=10)
        except subprocess.TimeoutExpired as error:
            child.kill()
            child.wait(timeout=5)
            raise AssertionError("Owned foreground process did not stop after SIGTERM") from error


def case(binary, *, service=False, graphical=True, ssh=False,
         no_browser=False, detached=False, prepare=False, occupied=False,
         repeat=False, missing_opener=False, direct=False):
    with tempfile.TemporaryDirectory(prefix="messaging-desktop-") as tmp:
        root = Path(tmp).resolve()
        home = root / "home"
        tools = root / "tools"
        home.mkdir(mode=0o700)
        tools.mkdir(mode=0o700)
        for name in ("bash", "cat", "uname", "mkdir", "stat"):
            (tools / name).symlink_to(Path(shutil.which(name)).resolve())
        # xdg-open/open is only ever the controlled fixture in this PATH.
        # It cannot accidentally open the host desktop when missing.
        (tools / "soulsteads-messaging").symlink_to(binary)
        fake = tools / "codex"
        original = ROOT / "tests/fixtures/workspace-quickstart-codex.py"
        fake.write_bytes(original.read_bytes())
        fake.chmod(0o700)
        # The backend fixture's /usr/bin/env python3 resolution uses this link.
        (tools / "python3").symlink_to(Path(sys.executable).resolve())
        if service:
            manager = tools / "systemctl"
            manager.write_bytes((ROOT / "tests/fixtures/workspace-quickstart-systemd.py").read_bytes())
            manager.chmod(0o700)
        held = socket.socket() if occupied else None
        if held:
            held.bind(("127.0.0.1", 0))
            held.listen()
            port = held.getsockname()[1]
        else:
            port = free_port()
        marker = root / "browser-calls.jsonl"
        opener = tools / ("open" if sys.platform == "darwin" else "xdg-open")
        if not missing_opener:
            opener.write_text(f"""#!{sys.executable}
import json,os,sys,urllib.request
from pathlib import Path
expected="http://127.0.0.1:{port}/"
record={{"arguments":sys.argv[1:],"ready":False,"secret_absent":'TELEGRAM_BOT_TOKEN' not in os.environ}}
try:
    assert sys.argv[1:]==[expected]
    with urllib.request.build_opener(urllib.request.ProxyHandler({{}})).open(expected+"login",timeout=3) as response:
        record["ready"]=response.status==200 and b"Soulsteads" in response.read()
finally:
    with Path({str(marker)!r}).open("a") as stream:
        stream.write(json.dumps(record)+"\\n")
""")
            opener.chmod(0o700)
        env = {
            "HOME": str(home), "USER": os.environ.get("USER", "fixture"),
            "PATH": str(tools),
            "XDG_CONFIG_HOME": str(root / "config"),
            "MOCK_USER_MANAGER": str(root),
            "TERM": "xterm", "TELEGRAM_BOT_TOKEN": "disposable-fixture-secret",
        }
        if graphical:
            env["TERM_PROGRAM" if sys.platform == "darwin" else "DISPLAY"] = (
                "Apple_Terminal" if sys.platform == "darwin" else ":987")
        if ssh:
            env["SSH_CONNECTION"] = "192.0.2.10 1234 192.0.2.20 22"
        opts = ["--backend", "codex", "--port", str(port)]
        if prepare:
            opts.append("--prepare")
        elif not service and (sys.platform != "darwin" or direct):
            opts.append("--foreground")
        if no_browser:
            opts.append("--no-browser")
        expect = graphical and not (ssh or no_browser or detached or prepare or occupied or missing_opener)
        child, master = None, None
        try:
            if detached:
                child = subprocess.Popen(["/bin/bash","-s","--",*opts], env=env,
                    stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                    start_new_session=True)
                child.stdin.write((ROOT / "install.sh").read_bytes())
                child.stdin.close()
            elif direct:
                child, master = tty_process([str(binary), "workspace", "setup", *opts], env)
            else:
                child, master = tty_stream(opts, env)
            if prepare or occupied:
                child.wait(timeout=15)
                assert (child.returncode != 0) == occupied
                time.sleep(0.6)
                assert not marker.exists()
                return
            until(lambda: ready(port), None if service else child)
            if expect:
                until(lambda: marker.exists() and marker.stat().st_size > 0)
                records = [json.loads(line) for line in marker.read_text().splitlines()]
                assert records == [{"arguments": [f"http://127.0.0.1:{port}/"],
                                    "ready": True, "secret_absent": True}], records
            else:
                time.sleep(0.6)
                assert not marker.exists(), "Browser ran in an excluded setup mode"
            if service:
                child.wait(timeout=15)
                assert child.returncode == 0
            if repeat:
                state = home / ".soulsteads/messaging/workspace"
                manifest = (state / "workspace.json").read_bytes()
                key = (state / "login-key").read_bytes()
                if not service:
                    stop(child)
                    until(lambda: listener_closed(port))
                if master is not None:
                    read_terminal(master)
                    os.close(master)
                    master = None
                again, master = tty_stream(opts, env)
                child = again
                if service:
                    child.wait(timeout=15)
                    assert child.returncode == 0
                else:
                    until(lambda: ready(port), child)
                time.sleep(0.6)
                assert manifest == (state / "workspace.json").read_bytes()
                assert key == (state / "login-key").read_bytes()
                assert len(marker.read_text().splitlines()) == 1
                if service:
                    # Native service readiness used to accept only the legacy
                    # key login page and incorrectly time out after enrollment.
                    # Exercise pending enrollment and enrolled owner pages.
                    def service_stopped():
                        file = root / "child"
                        pid = int(file.read_text())
                        os.kill(pid, signal.SIGTERM)
                        def exited():
                            try:
                                return Path(f"/proc/{pid}/stat").read_text().split(") ", 1)[1][0] == "Z"
                            except FileNotFoundError:
                                return True
                        until(lambda: not ready(port) and exited())
                        file.unlink()
                    service_stopped()
                    os.close(master)
                    master = None
                    issue, code_terminal = tty_process(
                        [str(binary), "workspace", "issue-enrollment", "--directory", str(state / "workspace")], env)
                    try:
                        issue.wait(timeout=20)
                        assert issue.returncode == 0
                        code = re.search(rb"One-time enrollment code .*: (swe_[A-Za-z0-9_-]{43})",
                                         read_terminal(code_terminal))
                        assert code is not None, "Enrollment code was not issued"
                    finally:
                        stop(issue)
                        os.close(code_terminal)
                    child, master = tty_stream(opts, env)
                    child.wait(timeout=20)
                    assert child.returncode == 0, "Pending enrollment not recognized as ready"
                    def login_html():
                        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                                f"http://127.0.0.1:{port}/login", timeout=2) as response:
                            return response.read()
                    assert b'action="/owner/enroll"' in login_html()
                    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                    try:
                        connection.request("POST", "/owner/enroll", urllib.parse.urlencode({
                            "code": code[1].decode("ascii"), "username": "fixture-owner",
                            "password": "discardable fixture password"
                        }), {"Content-Type": "application/x-www-form-urlencoded",
                             "Origin": f"http://127.0.0.1:{port}"})
                        response = connection.getresponse()
                        response.read()
                        assert response.status == 303
                    finally:
                        connection.close()
                    service_stopped()
                    os.close(master)
                    master = None
                    child, master = tty_stream(opts, env)
                    child.wait(timeout=20)
                    assert child.returncode == 0, "Enrolled owner login not recognized as ready"
                    assert b'action="/owner/login"' in login_html()
                    assert len(marker.read_text().splitlines()) == 1
        except Exception:
            if master is not None:
                observed = read_terminal(master)
                print("Fixture diagnostic:",
                      "exit", child.poll() if child is not None else None,
                      "opening", b"Opening the local Workspace" in observed,
                      "opener-error", b"Browser could not open" in observed,
                      "workspace-url", f"Workspace: http://127.0.0.1:{port}/".encode() in observed)
            raise
        finally:
            if child is not None:
                stop(child)
            if master is not None:
                read_terminal(master)  # May contain the private setup key; never log it.
                os.close(master)
            if held:
                held.close()
            pid = root / "child"
            if pid.exists():
                try:
                    os.kill(int(pid.read_text()), signal.SIGTERM)
                except ProcessLookupError:
                    pass
                until(lambda: not ready(port))
            # A successful teardown must not leave a fixture listener alive.
            until(lambda: listener_closed(port))


if __name__ == "__main__":
    binary = Path(shutil.which("soulsteads-messaging")).resolve()
    case(binary, repeat=True)
    case(binary, graphical=False)
    case(binary, ssh=True)
    case(binary, no_browser=True)
    case(binary, no_browser=True, direct=True)
    case(binary, detached=True)
    case(binary, prepare=True)
    case(binary, occupied=True)
    case(binary, missing_opener=True)
    if sys.platform.startswith("linux"):
        case(binary, service=True, repeat=True)
        case(binary, service=True, occupied=True)
    print("Streamed setup: actual local readiness, one browser invocation, no secret environment, fresh/repeat/headless/SSH/no-browser/prepare/occupied/missing-opener checks passed.")
