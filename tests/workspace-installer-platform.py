"""Offline installer platform selection, integrity and argument forwarding.

This runs the actual streamed script with real tar/checksum tools but synthetic
release packages and a platform-selection shim. Native execution belongs to
the separate published-release jobs.
"""
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

SCRIPT = Path(__file__).resolve().parents[1] / "install.sh"


def fixture(system, machine, *, bad_checksum=False, duplicate=False, glibc="2.39",
            flags=()):
    with tempfile.TemporaryDirectory(prefix="messaging-platform-") as tmp:
        scratch = Path(tmp).resolve()
        tools = scratch / "tools"
        home = scratch / "home"
        tools.mkdir()
        home.mkdir(mode=0o700)
        marker, requests = scratch / "setup.json", scratch / "downloads"
        for name in ("bash", "tar", "gzip", "awk", "mktemp", "mkdir", "chmod",
                     "cat", "ln", "rm", "cmp", "stat"):
            (tools / name).symlink_to(Path(shutil.which(name)).resolve())
        # Provide only the expected checksum utility, to exercise the standard
        # macOS path without GNU sha256sum and Linux without shasum.
        hasher = "shasum" if system == "Darwin" else "sha256sum"
        (tools / hasher).symlink_to(Path(shutil.which(hasher)).resolve())
        def programmable(name, source):
            path = tools / name
            path.write_text(f"#!{sys.executable}\n" + source)
            path.chmod(0o700)
        programmable("uname", f"import sys\nprint({system!r} if sys.argv[1]=='-s' else {machine!r})\n")
        programmable("getconf", f"print('glibc {glibc}')\n")
        prefix = {"Linux": "linux", "Darwin": "macos"}.get(system, "unsupported")
        platform = prefix + "-" + machine
        asset = f"soulsteads-agent-messaging-v99.0.0-{platform}.tar.gz"
        archive = scratch / asset
        # Fresh package layout matches the native release builder.
        cli = (f"#!{sys.executable}\nimport json,os,sys\n"
               "if sys.argv[1:]==['workspace','setup','--help']:sys.exit(0)\n"
               f"open({str(marker)!r},'w').write(json.dumps([sys.argv[1:],os.getenv('SOULSTEADS_NO_BROWSER')]))\n").encode()
        with tarfile.open(archive, "w:gz") as bundle:
            member = tarfile.TarInfo(f"soulsteads-agent-messaging-{platform}/soulsteads-messaging")
            member.size = len(cli)
            member.mode = 0o755
            bundle.addfile(member, io.BytesIO(cli))
        checksum = "0" * 64 if bad_checksum else hashlib.sha256(archive.read_bytes()).hexdigest()
        row = f"{checksum}  {asset}\n"
        (scratch / "SHA256SUMS").write_text(row * (2 if duplicate else 1))
        base = "https://github.com/soulsteads/soulsteads-agent-messaging"
        programmable("curl", "import shutil,sys\nfrom pathlib import Path\n"
                     f"base={base!r};root=Path({str(scratch)!r});asset={asset!r};requests=Path({str(requests)!r})\n"
                     "urls=[a for a in sys.argv if a.startswith('https://')]\n"
                     "assert len(urls)==1\nurl=urls[0]\n"
                     "with requests.open('a') as f:f.write(url+'\\n')\n"
                     "if url==base+'/releases/latest':print(base+'/releases/tag/v99.0.0',end='')\n"
                     "elif url in [base+'/releases/download/v99.0.0/'+x for x in ('SHA256SUMS',asset)]:"
                     "shutil.copyfile(root/url.rsplit('/',1)[1],sys.argv[sys.argv.index('-o')+1])\n"
                     "else:raise SystemExit('unexpected release URL')\n")
        env = {**os.environ, "PATH": str(tools), "HOME": str(home), "TMPDIR": str(scratch)}
        env.pop("SOULSTEADS_NO_BROWSER", None)
        for name in ("BASH_ENV", "ENV", "SHELLOPTS", "BASHOPTS"):
            env.pop(name, None)
        result = subprocess.run(["/bin/bash", "-s", "--", *flags],
                                input=SCRIPT.read_bytes(), env=env, capture_output=True, timeout=15)
        if bad_checksum or duplicate or prefix == "unsupported" or machine not in ("x86_64", "aarch64", "arm64") or (
                system == "Linux" and glibc != "2.39"):
            assert result.returncode != 0, result
            assert not marker.exists() and not (home / ".soulsteads").exists()
            if bad_checksum:
                assert b"failed checksum verification" in result.stderr
            if duplicate:
                assert b"no unambiguous checksum" in result.stderr
            if not bad_checksum and not duplicate:
                assert not requests.exists()
            return
        assert result.returncode == 0, result
        binary = home / ".soulsteads/bin/soulsteads-messaging"
        assert binary.read_bytes() == cli and binary.stat().st_mode & 0o777 == 0o700
        assert not binary.is_symlink()
        assert requests.read_text().splitlines() == [base + "/releases/latest",
                base + "/releases/download/v99.0.0/SHA256SUMS",
                base + "/releases/download/v99.0.0/" + asset]
        root = home / ".soulsteads/messaging/workspace"
        expected_flags = [flag for flag in flags if flag != "--no-browser"]
        if system == "Darwin" and not {"--prepare", "--foreground"}.intersection(flags):
            expected_flags.append("--foreground")
        assert json.loads(marker.read_text()) == [
            ["workspace", "setup", "--directory", str(root), *expected_flags],
            "1" if "--no-browser" in flags else None]
        # A different existing executable must never be replaced by the installer.
        binary.write_text("keep existing binary")
        previous = binary.read_bytes()
        marker.unlink()
        result = subprocess.run(["/bin/bash", "-s", "--", *flags],
                                input=SCRIPT.read_bytes(), env=env, capture_output=True, timeout=15)
        assert result.returncode != 0 and b"existing binary differs" in result.stderr
        assert binary.read_bytes() == previous and not marker.exists()


if __name__ == "__main__":
    for system, machine in (("Linux", "x86_64"), ("Linux", "aarch64"),
                            ("Darwin", "arm64"), ("Darwin", "x86_64")):
        fixture(system, machine)
        fixture(system, machine, flags=("--prepare", "--no-browser"))
        fixture(system, machine, bad_checksum=True)
        fixture(system, machine, duplicate=True)
    fixture("Linux", "x86_64", glibc="2.38")
    fixture("FreeBSD", "x86_64")
    print("All four platform-selection fixtures passed; checksum/refusal and headless forwarding verified.")
