#!/usr/bin/env python3
"""Minimal user-manager control fixture; delegated child is the real release binary."""
import os
from pathlib import Path
import shlex
import subprocess
import sys

unit = Path(os.environ["XDG_CONFIG_HOME"]) / "systemd/user/soulsteads-messaging.service"
root = Path(os.environ["MOCK_USER_MANAGER"])
operation = sys.argv[2]
assert sys.argv[1] == "--user"
if operation == "show-environment":
    print("PATH=" + os.environ["PATH"])
elif operation == "show":
    if "--property=FragmentPath" in sys.argv and unit.is_file():
        print(unit)
elif operation == "daemon-reload":
    pass
elif operation == "is-active":
    if not (root / "child").exists():
        sys.exit(3)
    os.kill(int((root / "child").read_text()), 0)
elif operation == "start":
    assert sys.argv[3:] == ["soulsteads-messaging.service"]
    if not (root / "child").exists():
        values = dict(line.split("=", 1) for line in unit.read_text().splitlines()
                      if line.startswith(("ExecStart=", "WorkingDirectory=")))
        args = shlex.split(values["ExecStart"])
        assert args[1:3] == ["--serve", "--config"]
        with (root / "service.log").open("wb") as log:
            process = subprocess.Popen(args, cwd=values["WorkingDirectory"],
                                       stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                       start_new_session=True)
        (root / "child").write_text(str(process.pid))
else:
    sys.exit("unexpected fixture user-manager command")
