"""Actual fresh streamed setup-only onboarding with no installed backend.

Only private disposable root, real loopback HTTP and controlled service/desktop
fixtures. No real browser launch, user credentials, provider or host service.
"""
import fcntl
import http.client
import json
import os
from pathlib import Path
import pty
import re
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import termios
import time
import urllib.parse

ROOT = Path(__file__).resolve().parents[1]
HELP = runpy.run_path(str(ROOT / "tests/workspace-browser-launch.py"))
CODE = re.compile(rb"One-time enrollment code \(valid for 30 minutes\): (swe_[A-Za-z0-9_-]{43})")


def case(binary, *, service=False, graphical=True, ssh=False, no_browser=False,
         headless=False, prepare=False, explicit_missing=False, direct_split=False,
         bare_harness=False, other_backend=False, explicit_harness=False):
    with tempfile.TemporaryDirectory(prefix="messaging-auto-empty-") as tmp:
        root = Path(tmp).resolve()
        home, tools = root / "home", root / "tools"
        home.mkdir(mode=0o700)
        tools.mkdir(mode=0o700)
        for name in ("bash", "cat", "uname", "mkdir", "stat"):
            (tools / name).symlink_to(Path(shutil.which(name)).resolve())
        (tools / "soulsteads-messaging").symlink_to(binary)
        (tools / "python3").symlink_to(Path(sys.executable).resolve())
        for name, enabled in [("soulsteads-harness", bare_harness), ("codex", other_backend)]:
            if enabled:
                executable = tools / name
                executable.write_text("#!/bin/sh\nprintf reached > " + str(root / (name + "-launched")) + "\nexit 87\n")
                executable.chmod(0o700)
        if sys.platform.startswith("linux"):
            manager = tools / "systemctl"
            manager.write_bytes((ROOT / "tests/fixtures/workspace-quickstart-systemd.py").read_bytes())
            manager.chmod(0o700)
        port = HELP["free_port"]()
        origin = f"http://127.0.0.1:{port}"
        marker = root / "browser-calls.jsonl"
        opener = tools / ("open" if sys.platform == "darwin" else "xdg-open")
        opener.write_text(f"""#!{sys.executable}
import json,os,sys,urllib.request
from pathlib import Path
expected={origin!r}+"/"
record={{"arguments":sys.argv[1:],"enrollment_ready":False,
"secret_absent":all("swe_" not in value for value in os.environ.values())}}
try:
    assert sys.argv[1:]==[expected]
    with urllib.request.build_opener(urllib.request.ProxyHandler({{}})).open(expected+"login",timeout=3) as response:
        record["enrollment_ready"]=response.status==200 and b'action="/owner/enroll"' in response.read()
finally:
    with Path({str(marker)!r}).open("a") as out:
        out.write(json.dumps(record)+"\\n")
""")
        opener.chmod(0o700)
        env = {
            "HOME": str(home), "PATH": str(tools),
            "XDG_CONFIG_HOME": str(root / "config"),
            "MOCK_USER_MANAGER": str(root), "TERM": "xterm",
        }
        if graphical:
            env["TERM_PROGRAM" if sys.platform == "darwin" else "DISPLAY"] = (
                "Apple_Terminal" if sys.platform == "darwin" else ":987")
        if ssh:
            env["SSH_CONNECTION"] = "192.0.2.10 1234 192.0.2.20 22"
        opts = ["--port", str(port)]
        if prepare:
            opts.append("--prepare")
        elif not service and (sys.platform != "darwin" or direct_split):
            opts.append("--foreground")
        if no_browser:
            opts.append("--no-browser")
        if explicit_missing:
            opts += ["--backend","codex"]
        if explicit_harness:
            opts += ["--backend","soulsteads"]
        state = home / ".soulsteads/messaging/workspace"
        manifest = state / "workspace.json"
        owner = state / "workspace/workspace-owner.json"
        key = state / "login-key"
        child = master = None
        captured = bytearray()
        cookie = None

        def request(method, path, body=None, signed=False):
            headers = {"Origin":origin}
            if signed and cookie:
                headers["Cookie"] = cookie
            if body is not None:
                headers["Content-Type"] = "application/x-www-form-urlencoded"
                body = urllib.parse.urlencode(body)
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
            try:
                conn.request(method,path,body,headers)
                result=conn.getresponse()
                return result.status,result.getheaders(),result.read()
            finally:
                conn.close()

        def drain():
            if master is not None:
                captured.extend(HELP["read_terminal"](master))
            return CODE.search(captured)

        try:
            if headless:
                result=subprocess.run(["/bin/bash","-s","--",*opts], input=(ROOT / "install.sh").read_bytes(),
                    env=env, capture_output=True, start_new_session=True, timeout=15)
                assert result.returncode==0, "Headless setup should stage only"
                assert b"Prepared setup-only Workspace" in result.stdout and not CODE.search(result.stdout+result.stderr)
                assert not owner.exists() and not marker.exists() and not HELP["ready"](port)
                assert json.loads(manifest.read_bytes())["agents"]==[]
                assert not (root/"child").exists()
                return
            if direct_split:
                # Direct CLI with stdin on a private TTY; stdout and stderr
                # captured separately to prove the owner code is tty-only.
                master,slave=pty.openpty()
                def acquire():
                    os.setsid()
                    fcntl.ioctl(0,termios.TIOCSCTTY,0)
                try:
                    child=subprocess.Popen([str(binary),"workspace","setup",*opts],env=env,
                        stdin=slave,stdout=subprocess.PIPE,stderr=subprocess.PIPE,preexec_fn=acquire)
                finally:
                    os.close(slave)
                os.set_blocking(master,False)
            else:
                child,master=HELP["tty_stream"](opts,env)
            if explicit_missing or explicit_harness or prepare:
                child.wait(timeout=15)
                output=HELP["read_terminal"](master)
                assert (child.returncode!=0)==(explicit_missing or explicit_harness) and not CODE.search(output)
                if explicit_harness:
                    assert b"--harness-config" in output
                assert not owner.exists() and not marker.exists() and not HELP["ready"](port)
                assert not (root/"child").exists()
                assert manifest.exists()==prepare
                if prepare:
                    document=json.loads(manifest.read_bytes())
                    if other_backend:
                        assert document["agents"][0]["config"]["acp"]["defaultBackend"]=="codex"
                        assert not document["privateWorkspace"].get("setupOnly",False)
                    else:
                        assert document["agents"]==[] and document["privateWorkspace"]["setupOnly"] is True
                return
            HELP["until"](drain,None if service else child)
            code=bytes(CODE.search(captured)[1])
            HELP["until"](lambda: HELP["ready"](port),None if service else child)
            if service:
                child.wait(timeout=15)
                assert child.returncode==0
            old=manifest.read_bytes()
            doc=json.loads(old)
            assert doc["agents"]==[] and doc["privateWorkspace"]["setupOnly"] is True
            assert doc["privateWorkspace"]["agents"]==[]
            assert owner.stat().st_mode&0o777==0o600
            assert code not in owner.read_bytes() and code not in old
            expect=graphical and not (ssh or no_browser)
            if expect:
                HELP["until"](lambda: marker.exists() and marker.stat().st_size>0)
                records=[json.loads(line) for line in marker.read_text().splitlines()]
                assert records==[{"arguments":[origin+"/"],"enrollment_ready":True,"secret_absent":True}]
            else:
                time.sleep(.5)
                assert not marker.exists()
            # The actual setup-only listener accepts first-owner enrollment,
            # not the retained integration key, and exposes no chat agents.
            status,_,page=request("GET","/login")
            assert status==200 and b'action="/owner/enroll"' in page
            assert request("GET","/api/configuration")[0]==401
            assert request("POST","/login",{"access_key":key.read_text().strip()})[0]==401
            password="disposable automatic setup password"
            status,_,_=request("POST","/owner/enroll",{"code":code.decode(),"username":"fixture-owner","password":password})
            assert status==303
            status,headers,_=request("POST","/owner/login",{"username":"fixture-owner","password":password})
            assert status==303
            cookie=next(value.split(";",1)[0] for name,value in headers if name.lower()=="set-cookie")
            status,_,body=request("GET","/api/workspace",signed=True)
            assert status==200 and json.loads(body)["setupOnly"] and json.loads(body)["agents"]==[]
            status,_,body=request("GET","/",signed=True)
            assert status==200 and b"Continue setup" in body
            assert request("GET","/api/agents/local/chat",signed=True)[0]==404
            enrolled=owner.read_bytes()
            assert code not in enrolled and password.encode() not in enrolled
            assert request("POST","/owner/enroll",{"code":code.decode(),"username":"another","password":password})[0]!=303
            # A second default installer run never reissues or changes the owner.
            again,again_master=HELP["tty_stream"](opts,env)
            try:
                again.wait(timeout=15)
                again_output=HELP["read_terminal"](again_master)
                assert again.returncode!=0 and b"--prepare --complete --backend" in again_output
                assert not CODE.search(again_output)
            finally:
                HELP["stop"](again)
                os.close(again_master)
            assert manifest.read_bytes()==old and owner.read_bytes()==enrolled
            if expect:assert len(marker.read_text().splitlines())==1
            else:assert not marker.exists()
            if direct_split:
                HELP["stop"](child)
                stdout,stderr=child.communicate(timeout=5)
                assert code not in stdout and code not in stderr and not CODE.search(stdout+stderr)
        finally:
            assert not (root/"soulsteads-harness-launched").exists()
            assert not (root/"codex-launched").exists()
            if child is not None:
                HELP["stop"](child)
            if master is not None:
                HELP["read_terminal"](master)  # Never log the code.
                os.close(master)
            pid=root/"child"
            if pid.exists():
                try:os.kill(int(pid.read_text()),signal.SIGTERM)
                except ProcessLookupError:pass
                HELP["until"](lambda:not HELP["ready"](port))


if __name__ == "__main__":
    binary=Path(shutil.which("soulsteads-messaging")).resolve()
    case(binary,service=sys.platform.startswith("linux"))
    case(binary,ssh=True)
    case(binary,graphical=False)
    case(binary,no_browser=True)
    case(binary,headless=True,service=sys.platform.startswith("linux"))
    case(binary,prepare=True)
    case(binary,explicit_missing=True)
    case(binary,bare_harness=True)
    case(binary,bare_harness=True,other_backend=True,prepare=True)
    case(binary,bare_harness=True,explicit_harness=True)
    case(binary,direct_split=True)
    print("Actual backend-less first run: private one-time code, enrollment-only readiness, exact desktop URL, existing-state preservation, headless/SSH/no-browser and missing explicit backend passed.")
