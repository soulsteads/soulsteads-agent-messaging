"""Synthetic test-only host terminal wrapper. Never log fixture proof."""
import errno
import os
import pty
import re
import select
import sys
import time

binary, directory = sys.argv[1:]
pid, fd = pty.fork()
if pid == 0:
    os.execv(binary, [binary, "workspace", "issue-enrollment", "--directory", directory])
output = b""
reaped = False
try:
    end = time.monotonic() + 10
    while True:
        remaining = end - time.monotonic()
        assert remaining > 0 and select.select([fd], [], [], remaining)[0], "enrollment CLI timed out"
        try:
            part = os.read(fd, 4096)
        except OSError as exc:
            if exc.errno != errno.EIO:
                raise
            break
        if not part:
            break
        output += part
    status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    reaped = True
    if status != 0:
        sys.exit(1)
    code = re.search(rb"One-time enrollment code \(valid for 30 minutes\): (swe_[A-Za-z0-9_-]{43})", output)
    assert code, "enrollment CLI did not issue a code"
    print(code[1].decode("ascii"))
finally:
    os.close(fd)
    if not reaped:
        try:
            os.kill(pid, 9)
        except ProcessLookupError:
            pass
        os.waitpid(pid, 0)
