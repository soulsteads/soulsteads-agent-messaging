"""Run the real engine enrollment CLI in a disposable test terminal, never logging its transcript."""
import errno
import os
import pty
import re
import select
import sys
import time

pid, fd = pty.fork()
if pid == 0:
    os.execvp(sys.argv[1], sys.argv[1:])
output = b""
reaped = False
try:
    end = time.monotonic() + 60
    while True:
        remaining = end - time.monotonic()
        assert remaining > 0 and select.select([fd], [], [], remaining)[0], "container enrollment timed out"
        try:
            part = os.read(fd, 4096)
        except OSError as exc:
            if exc.errno != errno.EIO:
                raise
            break
        if not part:
            break
        output += part
        assert len(output) <= 64 * 1024, "container enrollment transcript too large"
    status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    reaped = True
    if status != 0:
        sys.exit(1)
    code = re.search(rb"One-time enrollment code \(valid for 30 minutes\): (swe_[A-Za-z0-9_-]{43})", output)
    assert code, "container enrollment did not issue a code"
    print(code[1].decode("ascii"))
finally:
    os.close(fd)
    if not reaped:
        try:
            os.kill(pid, 9)
        except ProcessLookupError:
            pass
        os.waitpid(pid, 0)
