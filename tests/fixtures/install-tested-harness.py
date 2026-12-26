"""Install only the pinned public v0.3.0 fixture binary into a fresh private directory."""
import hashlib
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import urllib.request

ASSETS={
    ("Linux","x86_64"):("linux-amd64","aea0deb4513416cb966df64493e5c967e255cf2659fbc7a93290f01877214e6c"),
    ("Linux","aarch64"):("linux-arm64","74cc87d0d18832a43b57e123b857b0f5ba45bcece649e8817ca03ab1a6958f62"),
    ("Darwin","arm64"):("macos-arm64","0b2bbaa5d4d6625783e0fcacada211ec3bf39cbb0b617aef3c122f9d2a4cac07"),
    ("Darwin","x86_64"):("macos-x86_64","c8cd5172040772afcdcad9fcd0c32efaf777194e7f24682732fe2ef6cc042161"),
}
REQUIRED={"soulsteads-harness","LICENSE","NOTICE","THIRD-PARTY-NOTICES","THIRD-PARTY-NOTICES.sha256"}
root=Path(sys.argv[1]).resolve();root.mkdir(mode=0o700)
asset,digest=ASSETS[(platform.system(),platform.machine())]
archive=root/"release.tar.gz"
url=f"https://github.com/soulsteads/soulsteads-agent-harness/releases/download/v0.3.0/soulsteads-harness-0.3.0-{asset}.tar.gz"
with urllib.request.urlopen(url,timeout=60) as response,archive.open("xb") as output:
    while chunk:=response.read(1024*1024):
        if output.tell()+len(chunk)>24*1024*1024:raise ValueError("Release archive exceeds limit")
        output.write(chunk)
assert hashlib.sha256(archive.read_bytes()).hexdigest()==digest,"Published Harness release checksum mismatch"
binary=root/"soulsteads-harness"
with tarfile.open(archive,"r:gz") as tar:
    members=tar.getmembers()
    assert len(members)==len(REQUIRED) and {m.name for m in members}==REQUIRED and all(m.isfile() for m in members)
    with tar.extractfile("soulsteads-harness") as source,binary.open("xb") as target:shutil.copyfileobj(source,target)
binary.chmod(0o700)
assert subprocess.check_output([binary,"--version"],text=True).strip()=="soulsteads-harness 0.3.0"
print("Verified native Harness v0.3.0 fixture binary.")
