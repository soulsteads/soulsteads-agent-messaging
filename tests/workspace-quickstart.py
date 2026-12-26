"""Test the installer with the newly built Messaging binary on PATH."""
import errno
import hashlib
import fcntl
import http.cookiejar
import json
import os
from pathlib import Path
import pty
import re
import signal
import shutil
import sys
import tarfile
import socket
import subprocess
import tempfile
import termios
import time
import urllib.error
import urllib.parse
import urllib.request

SCRIPT = Path(__file__).resolve().parents[1] / "install.sh"
FIXTURE = Path(__file__).resolve().parent / "fixtures/workspace-quickstart-codex.py"


def run_interactive(args, env, timeout):
    master, slave = pty.openpty()

    def acquire_terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    try:
        with subprocess.Popen(args, env=env, stdin=slave, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, preexec_fn=acquire_terminal) as child:
            os.close(slave)
            slave = None
            try:
                stdout, stderr = child.communicate(timeout=timeout)
            except subprocess.TimeoutExpired:
                child.kill()
                child.communicate()
                raise
            os.set_blocking(master, False)
            terminal = bytearray()
            while True:
                try:
                    data = os.read(master, 4096)
                except OSError as error:
                    if error.errno not in {errno.EIO, errno.EAGAIN}:
                        raise
                    break
                if not data:
                    break
                terminal.extend(data)
            return child.returncode, stdout, stderr, bytes(terminal)
    finally:
        if slave is not None:
            os.close(slave)
        os.close(master)


def bootstrap_contract():
    """Exercise the actual documented commands without network or a service."""
    root = SCRIPT.parent
    readme = (root / "README.md").read_text()
    guide = (root / "docs" / "PRIVATE-WORKSPACE.md").read_text()
    deploy = (root / "docs" / "install-and-deploy.md").read_text()
    url = "https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh"
    raw = f"curl -fsSL {url} | bash"
    foreground = raw + " -s -- --foreground"
    def installer_blocks(markdown):
        return [block.strip() for block in re.findall(r"^```bash\n(.*?)^```$", markdown, re.M | re.S)
                if url in block]

    assert installer_blocks(readme) == [raw]
    guide_raw, guide_foreground, strict, strict_foreground = installer_blocks(guide)
    assert (guide_raw, guide_foreground) == (raw, foreground)
    assert installer_blocks(deploy) == [strict]

    with tempfile.TemporaryDirectory(prefix="messaging-bootstrap-") as tmp:
        scratch = Path(tmp)
        downloads = scratch / "downloads"
        downloads.mkdir()
        curl = scratch / "curl"
        curl.write_text("""#!/bin/sh
out=
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift 2 ;;
        *) shift ;;
    esac
done
if [ -n "${BOOTSTRAP_PAYLOAD:-}" ]; then
    if [ -n "$out" ]; then cat "$BOOTSTRAP_PAYLOAD" > "$out"; else cat "$BOOTSTRAP_PAYLOAD"; fi
fi
if [ "$BOOTSTRAP_STATUS" -ne 0 ]; then printf 'download failed\\n' >&2; fi
exit "$BOOTSTRAP_STATUS"
""")
        curl.chmod(0o700)
        marker = scratch / "setup-started"
        binary = scratch / "soulsteads-messaging"
        binary.write_text("#!/bin/sh\n[ \"$3\" = --help ] && exit 0\n"
                          "printf '%s\\n' \"$@\" > \"$BOOTSTRAP_MARKER\"\n"
                          "exit \"$BOOTSTRAP_SETUP_STATUS\"\n")
        binary.chmod(0o700)
        env = {**os.environ, "HOME": str(scratch),
               "XDG_DATA_HOME": str(scratch / "data"),
               "XDG_CONFIG_HOME": str(scratch / "config"),
               "TMPDIR": str(downloads),
               "PATH": str(scratch) + os.pathsep + os.environ["PATH"],
               "BOOTSTRAP_MARKER": str(marker)}
        for name in ("BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS"):
            env.pop(name, None)
        def run(command, status, payload="", setup_status=0):
            return subprocess.run(
                ["bash", "--noprofile", "--norc", "-c", command],
                env={**env, "BOOTSTRAP_STATUS": str(status), "BOOTSTRAP_PAYLOAD": str(payload),
                     "BOOTSTRAP_SETUP_STATUS": str(setup_status)},
                capture_output=True, timeout=5
            )

        for command, expected in ((raw, 0), (foreground, 0),
                                  (strict, 22), (strict_foreground, 22)):
            result = run(command, 22)
            assert result.returncode == expected, (command, result)
            assert b"download failed" in result.stderr
            assert not marker.exists() and not (scratch / "data").exists()
            assert not (scratch / ".soulsteads-messaging-local").exists()
            assert not (scratch / ".soulsteads").exists()
            assert not list(downloads.iterdir())

        for command in (strict, strict_foreground):
            result = run(command, 18, SCRIPT)
            assert result.returncode == 18, (command, result)
            assert b"download failed" in result.stderr
            assert not marker.exists(), "Automation ran setup before curl confirmed success"
            assert not (scratch / ".soulsteads").exists()
            assert not list(downloads.iterdir())

        for command, flags in ((raw, []), (foreground, ["--foreground"]),
                               (strict, []), (strict_foreground, ["--foreground"])):
            result = run(command, 0, SCRIPT)
            assert result.returncode == 0, (command, result)
            default_dir = scratch / ".soulsteads/messaging/workspace"
            assert marker.read_text().splitlines() == ["workspace", "setup", "--directory", str(default_dir), *flags]
            for parent in (default_dir.parent, default_dir.parent.parent):
                assert parent.stat().st_mode & 0o777 == 0o700
            marker.unlink()
            assert not list(downloads.iterdir())
        custom = scratch / "explicit-root"
        result = run(f"{raw} -s -- --prepare --directory {custom}", 0, SCRIPT)
        assert result.returncode == 0, result.stderr
        assert marker.read_text().splitlines() == ["workspace", "setup", "--prepare", "--directory", str(custom)]
        marker.unlink()
        result = run(strict, 0, SCRIPT, setup_status=7)
        assert result.returncode == 7 and marker.exists(), result
        assert not list(downloads.iterdir())
        print("Documented installer: failed downloads never start automated setup; both modes forward arguments and preserve setup status.")


def smoke():
    with tempfile.TemporaryDirectory(prefix="messaging-quickstart-") as scratch:
        scratch = Path(scratch)
        trial = scratch / "local"
        # Named fixture satisfies runtime discovery without doing account login.
        fake = scratch / "codex"
        fake.write_bytes(FIXTURE.read_bytes())
        fake.chmod(0o700)
        env = {**os.environ, "PATH": str(scratch) + os.pathsep + os.environ["PATH"]}
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        args = ["bash", str(SCRIPT)]
        opts = ["--directory", str(trial), "--port", str(port)]
        script = SCRIPT.read_bytes()
        guarded_call = b'{\n  main "$@"\n}\n'
        assert script.endswith(guarded_call), "Installer invocation must be guarded through EOF"
        for truncated in (script[:-len(guarded_call)], script[:-2]):
            incomplete = subprocess.run(
                ["bash", "-s", "--", "--prepare", *opts], input=truncated,
                env=env, capture_output=True, timeout=5
            )
            assert not trial.exists() and not incomplete.stdout
        assert incomplete.returncode != 0, "Bash accepted an unclosed installer guard"
        # A user-created private root is not a previously prepared Workspace.
        # Refuse it before writing a manifest, child directories or a key.
        for populated in (False, True):
            existing = scratch / ("existing-populated" if populated else "existing-empty")
            existing.mkdir(mode=0o700)
            if populated:
                (existing / "keep.txt").write_text("Existing project data")
            before = {entry.name: entry.read_bytes() for entry in existing.iterdir()}
            refused = subprocess.run(
                [*args, "--prepare", "--directory", str(existing), "--port", str(port), "--backend", "codex"],
                env=env, capture_output=True, timeout=30
            )
            assert refused.returncode != 0
            assert b"Existing Workspace setup is incomplete or unsafe" in refused.stderr
            assert b"nonexistent --directory" in refused.stderr
            assert before == {entry.name: entry.read_bytes() for entry in existing.iterdir()}
        started = time.monotonic()
        completed = subprocess.run(
            ["bash", "-s", "--", "--prepare", *opts], input=SCRIPT.read_bytes(),
            env=env, check=True, capture_output=True, timeout=200
        )
        secret_path = trial / "login-key"
        key = secret_path.read_text().strip()
        assert key and key.encode() not in completed.stdout + completed.stderr
        assert secret_path.stat().st_mode & 0o777 == 0o600
        manifest = trial / "workspace.json"
        frozen = manifest.read_bytes()
        assert [agent["id"] for agent in json.loads(frozen)["agents"]] == ["local"]
        secret_path.unlink()
        again = subprocess.run([*args, "--prepare", *opts], env=env, check=True, capture_output=True, timeout=30)
        assert frozen == manifest.read_bytes()
        assert not secret_path.exists() and key.encode() not in again.stdout + again.stderr
        alternate = scratch / "opencode"
        alternate.symlink_to(fake)
        changed = subprocess.run([*args, "--prepare", *opts, "--backend", "opencode"], env=env, capture_output=True, timeout=30)
        assert changed.returncode != 0 and b"Existing Workspace settings differ" in changed.stderr
        assert frozen == manifest.read_bytes()
        ambiguous = scratch / "ambiguous"
        refused = subprocess.run([*args, "--prepare", "--directory", str(ambiguous)],
                                 env=env, capture_output=True, timeout=30, start_new_session=True)
        assert refused.returncode != 0 and b"choose --backend" in refused.stderr and not ambiguous.exists()
        alternate.unlink()
        # Like Chromium for a potentially trustworthy loopback origin, accept
        # the Secure cookie on this test's own exact HTTP origin only.
        class LoopbackPolicy(http.cookiejar.DefaultCookiePolicy):
            def __init__(self, allowed_port):
                super().__init__()
                self.allowed_host = f"127.0.0.1:{allowed_port}"

            def return_ok_secure(self, cookie, request):
                return request.host == self.allowed_host or super().return_ok_secure(cookie, request)

        def workspace_opener(allowed_port):
            return urllib.request.build_opener(
                urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar(LoopbackPolicy(allowed_port)))
            )

        opener = workspace_opener(port)
        with (scratch / "server.log").open("wb") as log:
            process = subprocess.Popen([*args, "--foreground", *opts], env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and process.poll() is None:
                try:
                    with opener.open(base + "/login", timeout=1) as response:
                        page = response.read()
                        assert b"Workspace access key" in page
                        assert b"<summary>Where do I find my key?</summary>" in page
                        assert b"~/.soulsteads/messaging/workspace/login-key" in page
                        assert b"PRIVATE-WORKSPACE.md#browser-sign-in" in page
                        assert key.encode() not in page
                    break
                except urllib.error.URLError:
                    time.sleep(0.1)
            else:
                print((scratch / "server.log").read_text().replace(key, "[credential]"))
                raise AssertionError("local Workspace did not start")
            login = urllib.request.Request(
                base + "/login", data=urllib.parse.urlencode({"access_key": key}).encode(), headers={"Origin": base}
            )
            with opener.open(login, timeout=5) as response:
                assert response.status == 200
            with opener.open(base + "/api/workspace", timeout=5) as response:
                assert response.status == 200
            endpoint = base + "/api/agents/local/chat"
            with opener.open(endpoint, timeout=5) as response:
                revision = json.load(response)["revision"]
            reply = urllib.request.Request(
                endpoint + "/turns",
                data=json.dumps({"revision": revision, "text": "Quickstart test", "images": []}).encode(),
                headers={"Origin": base, "Content-Type": "application/json"},
            )
            with opener.open(reply, timeout=5) as response:
                assert response.status == 202
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                with opener.open(endpoint, timeout=5) as response:
                    if b"Quickstart test reply" in response.read():
                        break
                time.sleep(0.1)
            else:
                print((scratch / "server.log").read_text().replace(key, "[credential]"))
                raise AssertionError("local Workspace did not deliver the fixture reply")
            elapsed = time.monotonic() - started
            assert elapsed < 300
            print(f"Quickstart to authenticated Workspace fixture reply: {elapsed:.2f}s (no real harness credentials).")
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        assert key not in (scratch / "server.log").read_text()

        manager = scratch / "systemctl"
        manager.write_bytes((FIXTURE.parent / "workspace-quickstart-systemd.py").read_bytes())
        manager.chmod(0o700)
        managed = scratch / "managed"
        env.update(XDG_CONFIG_HOME=str(scratch / "config"), MOCK_USER_MANAGER=str(scratch))
        unit = scratch / "config/systemd/user/soulsteads-messaging.service"
        with socket.socket() as held:
            held.bind(("127.0.0.1", 0))
            held.listen()
            occupied_port = held.getsockname()[1]
            for mode in ([], ["--foreground"]):
                conflict = subprocess.run(
                    [*args, *mode, "--directory", str(managed), "--port", str(occupied_port)],
                    env=env, capture_output=True, timeout=15
                )
                assert conflict.returncode != 0 and b"Local Workspace port is unavailable" in conflict.stderr
                assert not managed.exists() and not unit.exists() and not (scratch / "child").exists()
            with socket.socket() as free:
                free.bind(("127.0.0.1", 0))
                service_port = free.getsockname()[1]
            assert service_port != occupied_port
        try:
            service = [*args, "--directory", str(managed), "--port", str(service_port)]
            status, stdout, stderr, tty = run_interactive(service, env, timeout=40)
            assert status == 0, ("Fresh interactive managed setup failed while the live editor held its journal lock",
                                 b"Journal directory is already in use" in stderr)
            assert f"Workspace: http://127.0.0.1:{service_port}/".encode() in stdout
            assert unit.is_file()
            service_key = (managed / "login-key").read_text().strip()
            assert service_key and service_key.encode() not in stdout + stderr
            assert tty.splitlines().count(b"One-time Workspace key: " + service_key.encode()) == 1
            (managed / "login-key").unlink()
            child = (scratch / "child").read_text()
            service_plan = unit.read_bytes()
            manifest_path = managed / "workspace.json"
            service_manifest = manifest_path.read_bytes()
            boot_again = subprocess.run(service, env=env, capture_output=True, timeout=40)
            assert service_key.encode() not in boot_again.stdout + boot_again.stderr
            assert boot_again.returncode == 0, "Managed Workspace replay did not succeed"
            assert b"Workspace:" in boot_again.stdout
            assert not (managed / "login-key").exists()
            assert child == (scratch / "child").read_text() and service_plan == unit.read_bytes()
            assert service_manifest == manifest_path.read_bytes()
            service_base = f"http://127.0.0.1:{service_port}"
            service_browser = workspace_opener(service_port)
            login_again = urllib.request.Request(
                service_base + "/login",
                data=urllib.parse.urlencode({"access_key": service_key}).encode(),
                headers={"Origin": service_base},
            )
            with service_browser.open(login_again, timeout=5) as response:
                assert response.status == 200
            with service_browser.open(service_base + "/api/workspace", timeout=5) as response:
                assert response.status == 200
            with service_browser.open(service_base + "/api/configuration", timeout=5) as response:
                configuration = json.load(response)
                assert [agent["id"] for agent in configuration["agents"]] == ["local"]
                assert configuration["pendingRestart"] is False
            unit.write_bytes(service_plan + b"# external unit change\\n")
            refused = subprocess.run(service, env=env, capture_output=True, timeout=40)
            assert refused.returncode != 0 and b"Existing Messaging user unit differs" in refused.stderr
            assert child == (scratch / "child").read_text()
            print("Real localhost release via simulated user-manager commands passed (not native systemd).")
        finally:
            pid = scratch / "child"
            if pid.is_file():
                os.kill(int(pid.read_text()), signal.SIGTERM)


# Exercise the clean-account download path without contacting GitHub.
# The archive contains the real built candidate; the curl shim accepts only
# the three official installer requests and returns disposable release bytes.
def download_path():
    binary = Path(shutil.which("soulsteads-messaging")).resolve()
    with tempfile.TemporaryDirectory(prefix="messaging-download-") as scratch:
        scratch = Path(scratch)
        tools = scratch / "tools"
        tools.mkdir()
        for name in ("bash", "uname", "getconf", "tar", "gzip", "sha256sum", "awk",
                     "mktemp", "mkdir", "chmod", "cat", "ln", "rm", "cmp", "stat"):
            (tools / name).symlink_to(Path(shutil.which(name)).resolve())
        fake = tools / "codex"
        fake.write_bytes(FIXTURE.read_bytes())
        fake.chmod(0o700)
        asset = "soulsteads-agent-messaging-v99.0.0-linux-x86_64.tar.gz"
        archive = scratch / asset
        with tarfile.open(archive, "w:gz") as bundle:
            bundle.add(binary,
                       arcname="soulsteads-agent-messaging-linux-x86_64/soulsteads-messaging")
        (scratch / "SHA256SUMS").write_text(
            hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + asset + "\n")
        base = "https://github.com/soulsteads/soulsteads-agent-messaging"
        curl = tools / "curl"
        curl.write_text(
            f"#!{sys.executable}\n"
            "from pathlib import Path\nimport shutil,sys\n"
            f"base={base!r}\nroot=Path({str(scratch)!r})\nasset={asset!r}\n"
            "args=sys.argv[1:]\n"
            "# The installer places the URL before -o for package downloads.\n"
            "urls=[arg for arg in args if arg.startswith('https://')]\n"
            "assert len(urls)==1\nurl=urls[0]\n"
            "if url==base+'/releases/latest': print(base+'/releases/tag/v99.0.0',end='')\n"
            "elif url in [base+'/releases/download/v99.0.0/'+name for name in ('SHA256SUMS',asset)]:\n"
            "    shutil.copyfile(root/url.rsplit('/',1)[1],args[args.index('-o')+1])\n"
            "else: raise SystemExit('Unexpected download')\n")
        curl.chmod(0o700)
        home = scratch / "home with spaces"
        home.mkdir(mode=0o700)
        env = {**os.environ, "PATH": str(tools), "HOME": str(home)}
        trial = home / ".soulsteads/messaging/workspace"
        args = ["bash", str(SCRIPT), "--prepare", "--backend", "codex"]
        first = subprocess.run(args, env=env, check=True, capture_output=True,
                               text=True, timeout=60)
        installed = home / ".soulsteads/bin/soulsteads-messaging"
        assert installed.read_bytes() == binary.read_bytes()
        assert installed.parent.stat().st_mode & 0o777 == 0o700
        assert trial.stat().st_mode & 0o777 == 0o700
        assert (trial / "login-key").stat().st_mode & 0o777 == 0o600
        assert not (home / ".soulsteads-messaging-local").exists()
        key = (trial / "login-key").read_bytes()
        manifest = (trial / "workspace.json").read_bytes()
        prefix = "To use Messaging by name in this shell: "
        followup, = [line.removeprefix(prefix) for line in first.stdout.splitlines()
                     if line.startswith(prefix)]
        assert followup.startswith("export PATH=")
        replay = subprocess.run(
            ["bash", "-c", followup + '; exec soulsteads-messaging "$@"',
             "path-check", "workspace", "setup", "--prepare",
             "--backend", "codex"],
            env=env, check=True, capture_output=True, text=True, timeout=30)
        assert "Prepared " in replay.stdout
        assert key == (trial / "login-key").read_bytes()
        assert manifest == (trial / "workspace.json").read_bytes()
        assert key.strip() not in first.stdout.encode() + replay.stdout.encode()
        print("Downloaded candidate CLI is usable from a new shell; Workspace state is unchanged.")


def default_setup_coexistence():
    """Exercise both first-use orders with a built candidate and no service start."""
    binary = Path(shutil.which("soulsteads-messaging")).resolve()
    helper = SCRIPT.parent / "scripts/setup_gateway.py"

    def snapshot(root):
        return {str(path.relative_to(root)): (path.stat().st_mode & 0o777,
                    path.read_bytes() if path.is_file() else None)
                for path in root.rglob("*")}

    for telegram_first in (True, False):
        with tempfile.TemporaryDirectory(prefix="messaging-coexistence-") as temp:
            scratch = Path(temp).resolve()
            home = scratch / "home"
            home.mkdir(mode=0o700)
            backend = scratch / "codex"
            backend.write_bytes(FIXTURE.read_bytes())
            backend.chmod(0o700)
            token = scratch / "fixture.env"
            token.write_text("TELEGRAM_BOT_TOKEN=fixture-secret-token\n")
            token.chmod(0o600)
            env = {**os.environ, "HOME": str(home),
                   "PATH": str(scratch) + os.pathsep + os.environ["PATH"]}
            product = home / ".soulsteads/messaging"
            workspace = product / "workspace"
            gateway = product / "telegram-gateway"
            commands = {
                "workspace": ([str(binary), "workspace", "setup", "--prepare",
                               "--backend", "codex"], workspace),
                "telegram": ([sys.executable, str(helper), "prepare", "--backend", "codex",
                              "--telegram-user", "12345", "--env-file", str(token),
                              "--binary", str(binary), "--harness-binary", str(backend)], gateway),
            }
            first, second = ("telegram", "workspace") if telegram_first else ("workspace", "telegram")
            for name in (first, second):
                command, root = commands[name]
                result = subprocess.run(command, env=env, capture_output=True,
                                        check=True, timeout=60)
                assert b"fixture-secret-token" not in result.stdout + result.stderr
                assert root.is_dir()
                if name == first:
                    original = snapshot(root)
            assert snapshot(commands[first][1]) == original
            for directory in (product.parent, product, workspace, gateway):
                assert directory.stat().st_mode & 0o777 == 0o700
            assert (workspace / "workspace.json").is_file()
            assert (workspace / "login-key").stat().st_mode & 0o777 == 0o600
            assert (gateway / "config/soulsteads-messaging.json").is_file()
            assert (gateway / "runtime/.env").stat().st_mode & 0o777 == 0o600
            assert not (home / ".soulsteads-messaging-local").exists()
    print("Both default first-use orders preserve separate private setup roots.")


if __name__ == "__main__":
    if sys.argv[1:] == ["--bootstrap-only"]:
        bootstrap_contract()
    elif len(sys.argv) == 1:
        bootstrap_contract()
        default_setup_coexistence()
        download_path()
        smoke()
    else:
        raise SystemExit("Usage: workspace-quickstart.py [--bootstrap-only]")
