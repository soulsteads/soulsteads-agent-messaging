"""Actual published native Harness + private setup-only API + local providers."""
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import urllib.parse

sys.path.insert(0, str(Path(__file__).resolve().parent / "fixtures"))
from harness_setup_provider import MODEL, PROMPT, REPLY, provider


def run(binary, harness, kind, auth):
    with tempfile.TemporaryDirectory(prefix="messaging-web-native-harness-") as temp:
        root=Path(temp).resolve()
        bins=root/"bin";bins.mkdir(mode=0o700)
        executable=bins/"soulsteads-harness";shutil.copyfile(harness,executable);executable.chmod(0o700)
        setup=root/"setup";manifest=setup/"workspace.json";workspace=setup/"workspace"
        key="synthetic-web-model-credential" if auth=="provided" else "synthetic-host-model-credential" if auth=="host" else None
        host_key="synthetic-host-model-credential"
        env={"PATH":str(bins),"HOME":str(root),"HARNESS_API_KEY":host_key}
        with socket.socket() as sock:
            sock.bind(("127.0.0.1",0));port=sock.getsockname()[1]
        origin=f"http://127.0.0.1:{port}"
        with provider(kind,key) as model, provider(kind,None) as alternate:
            threads=[threading.Thread(target=s.serve_forever,daemon=True) for s in (model,alternate)]
            for thread in threads:thread.start()
            endpoint=f"http://127.0.0.1:{model.server_port}/v1"
            fixtures=Path(__file__).resolve().parent/"fixtures"
            subprocess.run([binary,"workspace","setup","--prepare","--setup-only","--directory",setup,"--port",str(port)],env=env,cwd=root,check=True,capture_output=True,timeout=12)
            initial=manifest.read_bytes()
            code=subprocess.check_output([sys.executable,fixtures/"workspace-owner-enrollment-pty.py",binary,workspace],text=True).strip()
            password="disposable native Harness web password";cookie=None;child=None
            def request(method,path,data=None,form=False,signed=True):
                headers={"Origin":origin}
                if signed and cookie:headers["Cookie"]=cookie
                if data is not None:
                    headers["Content-Type"]="application/x-www-form-urlencoded" if form else "application/json"
                    data=urllib.parse.urlencode(data) if form else json.dumps(data)
                conn=http.client.HTTPConnection("127.0.0.1",port,timeout=5)
                try:
                    conn.request(method,path,data,headers);response=conn.getresponse()
                    body=response.read()
                    assert b"synthetic-web-model-credential" not in body and b"synthetic-host-model-credential" not in body
                    return response.status,response.getheaders(),body
                finally:conn.close()
            def start():
                nonlocal child,cookie
                cookie=None
                child=subprocess.Popen([binary,"--serve","--config",manifest],cwd=setup,env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
                for _ in range(100):
                    assert child.poll() is None,"Messaging process exited before first-run readiness"
                    try:
                        if request("GET","/login")[0]==200:return
                    except OSError:pass
                    time.sleep(.06)
                raise AssertionError("Workspace never became ready")
            def stop():
                nonlocal child
                if child is not None and child.poll() is None:
                    child.terminate()
                    try:child.wait(timeout=10)
                    except subprocess.TimeoutExpired:child.kill();child.wait(timeout=3)
                child=None
            def login():
                nonlocal cookie
                status,headers,_=request("POST","/owner/login",{"username":"fixture-owner","password":password},form=True)
                assert status==303
                cookie=next(v.split(";",1)[0] for n,v in headers if n.lower()=="set-cookie")
            def get(path="/api/configuration"):
                status,_,body=request("GET",path);assert status==200
                return json.loads(body)
            def candidate(config):return next(row for row in config["setupCandidates"] if row["id"]=="soulsteads")
            def complete(config,selected,harness,**extra):
                payload={"backend":"soulsteads","selection":selected,"revision":config["revision"],"harness":harness,**extra}
                status,_,body=request("POST","/api/configuration/complete-setup",payload)
                return status,json.loads(body) if status==200 else None
            try:
                start()
                assert request("POST","/owner/enroll",{"username":"fixture-owner","password":password,"code":code},form=True)[0]==303
                time.sleep(.6);login()
                absent=get();h=candidate(absent)
                assert h["launcherAvailable"] and not h["available"] and h["providerEndpoint"] is None
                assert complete(absent,"no",{"kind":kind,"model":MODEL,"authentication":auth})[0]==422
                assert manifest.read_bytes()==initial and not list(setup.glob("harness-profile-*"))
                stop();env["HARNESS_BASE_URL"]=endpoint;start();login()
                cfg=get();choice=candidate(cfg)
                assert choice["available"] and choice["providerEndpoint"]==endpoint and choice["hostCredentialAvailable"]
                data={"kind":kind,"model":MODEL,"authentication":auth}
                if auth=="provided":data["apiKey"]=key
                assert complete(cfg,choice["selection"],{**data,"endpoint":endpoint})[0]==422
                assert complete(cfg,"wrong",data)[0]==422
                assert complete(cfg,choice["selection"],{**data,"model":"not a valid model"})[0]==422
                assert complete(cfg,choice["selection"],{"kind":"openai-responses","model":MODEL,"authentication":"none"})[0]==422
                assert complete(cfg,choice["selection"],{"kind":kind,"model":MODEL,"authentication":"provided","apiKey":"{env:HOST_SECRET}"})[0]==422
                assert manifest.read_bytes()==initial and not list(setup.glob("harness-profile-*")) and model.count==0
                status,saved=complete(cfg,choice["selection"],data)
                assert status==200 and saved["setupCompletionStaged"]
                assert request("POST","/api/configuration/discard-setup",{"revision":"stale"})[0]==409
                assert request("POST","/api/configuration/discard-setup",{"revision":saved["revision"]})[0]==200
                assert manifest.read_bytes()==initial and model.count==0
                assert complete(cfg,choice["selection"],data)[0]==422
                cfg=get();choice=candidate(cfg)
                status,saved=complete(cfg,choice["selection"],data)
                assert status==200 and saved["setupOnly"] and saved["setupCompletionStaged"] and saved["setupCompletionBackend"]=="soulsteads"
                expected={"endpoint":endpoint,"model":MODEL,"kind":kind,"credentialConfigured":key is not None}
                assert saved["setupCompletionProvider"]==expected
                assert get()["setupCompletionProvider"]==expected and get("/api/workspace")["agents"]==[] and model.count==0
                assert request("POST","/api/agents/local/chat/turns",{"text":PROMPT,"revision":1})[0]!=202
                raw=manifest.read_bytes();profile=json.loads(raw)["agents"][0]["config"]["acp"]["backends"]["soulsteads"]
                native_config=Path(profile["args"][1]);native_home=Path(profile["args"][3]);native_bytes=native_config.read_bytes()
                assert native_config.stat().st_mode & 0o777==0o600 and native_home.stat().st_mode & 0o777==0o700 and manifest.stat().st_mode & 0o777==0o600
                spec=tomllib.loads(native_bytes.decode())
                assert spec["grants"]=={"workspace":str(setup/"files"),"tools":[]} and set(spec)=={"agent","provider","grants"}
                assert spec["provider"]["base_url"]==endpoint and spec["provider"]["model"]==MODEL and spec["provider"]["kind"]==kind
                assert host_key.encode() not in native_bytes and b"synthetic-web-model-credential" not in native_bytes
                if auth=="provided":assert profile["env"]["HARNESS_API_KEY"]==key
                elif auth=="host":assert profile["env"]["HARNESS_API_KEY"]=="{env:HARNESS_API_KEY}" and host_key.encode() not in raw
                else:assert "HARNESS_API_KEY" not in profile["env"]
                # A host rewrite is not silently accepted as the generated profile.
                native_config.write_bytes(native_bytes+b"\n# changed profile\n")
                assert request("GET","/api/configuration")[0]==422 and model.count==0
                stop()
                result=subprocess.run([binary,"--check-config","--config",manifest],env=env,capture_output=True,timeout=8)
                assert result.returncode!=0 and b"synthetic-web-model-credential" not in (result.stdout+result.stderr)
                native_config.write_bytes(native_bytes)
                # A changed ambient endpoint on restart never redirects the saved credential.
                env["HARNESS_BASE_URL"]=f"http://127.0.0.1:{alternate.server_port}/v1"
                start();login()
                cfg=get();native=next(b for b in cfg["agents"][0]["backends"] if b["id"]=="soulsteads")
                assert native["harnessGenerated"]==expected and get("/api/workspace")["agents"]==["local"]
                assert request("PATCH","/api/configuration",{"kind":"backendProfile","revision":cfg["revision"],"agent":"local","backend":"soulsteads","values":{"model":"other"}})[0]==422
                path="/api/agents/local/chat";chat=get(path)
                assert request("POST",path+"/turns",{"text":PROMPT,"revision":chat["revision"]})[0]==202
                for _ in range(100):
                    chat=get(path)
                    if chat["turns"] and chat["turns"][0]["state"]!="running":break
                    time.sleep(.15)
                assert chat["turns"][0]["state"]=="completed" and chat["turns"][0]["reply"]==REPLY
                assert model.count==1 and not model.failed and alternate.count==0 and not alternate.failed
                assert manifest.read_bytes()==raw
                stop();start();login();assert get(path)["turns"][0]["reply"]==REPLY and model.count==1
                print(f"Actual released native Harness {kind}, {auth} credential: staged profile, pinned endpoint, first reply and restart/readback passed.")
            finally:
                stop()
                for server in (model,alternate):server.shutdown()
                for thread in threads:thread.join(timeout=5)


if __name__=="__main__":
    binary,harness=map(lambda p:Path(p).resolve(),sys.argv[1:3])
    assert subprocess.check_output([harness,"--version"],text=True).strip()=="soulsteads-harness 0.3.0"
    for kind,auth in [("openai-compat","provided"),("openai-responses","host"),("openai-compat","none")]:
        run(binary,harness,kind,auth)
