"""Real local web completion, without a browser-supplied command or path."""
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse


def run(binary):
    fixtures=Path(__file__).resolve().parent/"fixtures"
    with tempfile.TemporaryDirectory(prefix="messaging-web-complete-") as temporary:
        root=Path(temporary).resolve()
        bins=root/"bin"; bins.mkdir(mode=0o700)
        setup=root/"setup"; manifest=setup/"workspace.json"; workspace=setup/"workspace"
        marker=root/"launched"
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1",0)); port=reservation.getsockname()[1]
        origin=f"http://127.0.0.1:{port}"
        # A real empty service PATH. The fixture uses an absolute interpreter,
        # so installing a backend later does not require a broader search path.
        env={"PATH":str(bins),"HOME":str(root)}
        subprocess.run([binary,"workspace","setup","--prepare","--setup-only","--directory",setup,"--port",str(port)],
                       env=env,cwd=root,check=True,capture_output=True,timeout=12)
        original=manifest.read_bytes()
        code=subprocess.check_output([sys.executable,fixtures/"workspace-owner-enrollment-pty.py",binary,workspace],text=True).strip()
        key=(setup/"login-key").read_text().strip()
        password="disposable web completion password"
        cookie=None; child=None

        def request(method,path,data=None,form=False,signed=True):
            headers={"Origin":origin}
            if signed and cookie: headers["Cookie"]=cookie
            if data is not None:
                headers["Content-Type"]="application/x-www-form-urlencoded" if form else "application/json"
                data=urllib.parse.urlencode(data) if form else json.dumps(data)
            connection=http.client.HTTPConnection("127.0.0.1",port,timeout=5)
            try:
                connection.request(method,path,data,headers)
                response=connection.getresponse()
                return response.status,response.getheaders(),response.read()
            finally:
                connection.close()

        def start():
            nonlocal child,cookie
            cookie=None
            child=subprocess.Popen([binary,"--serve","--config",manifest],cwd=setup,env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
            for _ in range(100):
                assert child.poll() is None
                try:
                    if request("GET","/login")[0]==200:return
                except OSError:pass
                time.sleep(.06)
            raise AssertionError("Workspace never became ready")

        def stop():
            nonlocal child
            if child is not None and child.poll() is None:
                child.terminate()
                try:child.wait(timeout=8)
                except subprocess.TimeoutExpired:child.kill();child.wait(timeout=3)
            child=None

        def login():
            nonlocal cookie
            status,headers,_=request("POST","/owner/login",{"username":"fixture-owner","password":password},form=True)
            assert status==303
            cookie=next(value.split(";",1)[0] for name,value in headers if name.lower()=="set-cookie")

        def get(path="/api/configuration"):
            status,_,body=request("GET",path)
            assert status==200
            return json.loads(body)

        def complete(revision,selection,backend="codex",extra=None):
            body={"revision":revision,"backend":backend,"selection":selection}
            if extra:body.update(extra)
            status,_,data=request("POST","/api/configuration/complete-setup",body)
            return status,json.loads(data) if status==200 else None

        def candidate(config,id="codex"):
            return next(row for row in config["setupCandidates"] if row["id"]==id)

        try:
            start()
            assert request("POST","/api/configuration/complete-setup",{"backend":"codex","revision":"no","selection":"no"},signed=False)[0]==401
            assert request("POST","/login",{"access_key":key},form=True)[0]==401
            assert request("POST","/workspace/login/manager/redeem",{"ticket":"synthetic"})[0]!=303
            assert request("POST","/owner/enroll",{"code":code,"username":"fixture-owner","password":password},form=True)[0]==303
            time.sleep(.6);login()
            config=get()
            assert config["setupOnly"] and not config["setupCompletionStaged"]
            assert all(not row["available"] and row["selection"] is None for row in config["setupCandidates"])
            assert complete(config["revision"],"no")[0]==422
            assert manifest.read_bytes()==original
            unsafe=bins/"claude";unsafe.write_text("must not run");unsafe.chmod(0o777)
            assert not candidate(get(),"claude")["available"]
            unsafe.unlink()
            codex=bins/"codex"
            script=(fixtures/"workspace-quickstart-codex.py").read_text()
            script=script.replace("#!/usr/bin/env python3","#!"+sys.executable,1)
            script=script.replace("import sys\n","import sys\nfrom pathlib import Path\n"+f"Path({str(marker)!r}).write_text('launched')\n",1)
            script=script.replace('    elif method == "thread/start":\n',
                                  '    elif method == "thread/start":\n'+f"        assert params['cwd'] == {str(setup/'files')!r}\n",1)
            codex.write_text(script);codex.chmod(0o700)
            config=get()
            selected=candidate(config)
            assert selected["available"] and isinstance(selected["selection"],str)
            assert str(root) not in json.dumps(config["setupCandidates"])
            assert not marker.exists()
            assert complete(config["revision"],selected["selection"],extra={"command":"/bin/sh"})[0]==422
            assert complete("stale",selected["selection"])[0]==409
            codex.write_text(script+"\n# changed launcher\n");codex.chmod(0o700)
            assert complete(config["revision"],selected["selection"])[0]==422
            assert manifest.read_bytes()==original and not marker.exists()
            config=get();selected=candidate(config)
            status,saved=complete(config["revision"],selected["selection"])
            assert status==200 and saved["setupOnly"] and saved["setupCompletionStaged"]
            assert saved["setupCompletionBackend"]=="codex" and saved["agents"]==[] and saved["pendingRestart"]
            assert get()["setupCompletionStaged"] and get()["agents"]==[]
            assert get("/api/workspace")["agents"]==[] and not marker.exists()
            assert request("POST","/api/agents/local/chat/turns",{"text":"no agent yet","revision":1})[0]!=202
            assert complete(saved["revision"],selected["selection"])[0]==422
            persisted=json.loads(manifest.read_bytes())
            assert persisted["agents"][0]["config"]["acp"]["agentHome"]==str(setup/"files")
            assert persisted["agents"][0]["config"]["acp"]["backends"]["codex"]["env"]["CODEX_PATH"]==str(codex)
            assert persisted["privateWorkspace"].get("setupOnly") is None
            assert not marker.exists()
            # Even a semantically identical host rewrite is a different live
            # revision; the running setup-only process cannot admit it.
            staged_bytes=manifest.read_bytes()
            manifest.write_bytes(staged_bytes+b"\n")
            assert request("GET","/api/configuration")[0]==503
            assert get("/api/workspace")["agents"]==[] and not marker.exists()
            manifest.write_bytes(staged_bytes)
            assert get()["setupCompletionStaged"]
            stop();start();login()
            assert get("/api/workspace")["agents"]==["local"]
            path="/api/agents/local/chat"
            chat=get(path)
            assert request("POST",path+"/turns",{"text":"Quickstart test","revision":chat["revision"]})[0]==202
            for _ in range(100):
                chat=get(path)
                if chat["turns"] and chat["turns"][0]["state"]=="completed":break
                time.sleep(.1)
            assert chat["turns"][0]["state"]=="completed" and chat["turns"][0]["reply"]=="Quickstart test reply"
            assert marker.read_text()=="launched"
            print("Actual web completion: empty detection, denied access and unsafe/stale launchers, staged fixed backend with zero dispatch, explicit restart and first native fixture reply passed.")
        finally:
            stop()


if __name__=="__main__":
    run(Path(sys.argv[1]).resolve())
