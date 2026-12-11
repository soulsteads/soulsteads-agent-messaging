#!/usr/bin/env python3
"""Provision the private Messaging workspace verifier while the gateway is stopped."""

import argparse
import base64
import getpass
import hashlib
import json
import os
from pathlib import Path
import stat
import sys
import tempfile
import warnings


def provision(directory, password):
    if not directory.is_absolute() or directory.resolve(strict=True) != directory:
        raise ValueError("Use the absolute, canonical privateWorkspace.directory")
    meta = directory.stat()
    if not stat.S_ISDIR(meta.st_mode) or meta.st_uid != os.geteuid() or stat.S_IMODE(meta.st_mode) != 0o700:
        raise ValueError("Use the service account and its mode-0700 workspace directory")
    secret = password.encode("utf-8")
    if len(password) < 16 or len(secret) > 1024:
        raise ValueError("Use at least 16 characters and at most 1024 UTF-8 bytes")
    salt = os.urandom(16)
    digest = hashlib.pbkdf2_hmac("sha256", secret, salt, 600_000, dklen=32)
    def encode(value):
        return base64.urlsafe_b64encode(value).rstrip(b"=").decode("ascii")

    path = directory / "workspace-password.json"
    with tempfile.NamedTemporaryFile(mode="w", encoding="ascii", dir=directory) as staged:
        json.dump({"salt": encode(salt), "verifier": encode(digest)}, staged)
        staged.flush()
        os.fsync(staged.fileno())
        os.link(staged.name, path)  # no replacement of an existing verifier
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    if not sys.stdin.isatty():
        parser.exit(1, "Run this command interactively from a terminal.\n")
    try:
        with warnings.catch_warnings():
            warnings.simplefilter("error", getpass.GetPassWarning)
            password = getpass.getpass("New workspace password: ")
            if password != getpass.getpass("Confirm workspace password: "):
                raise ValueError("Passwords did not match")
        provision(args.directory, password)
    except FileExistsError:
        parser.exit(1, "A verifier already exists; see the documented rotation procedure.\n")
    except (OSError, ValueError, EOFError, getpass.GetPassWarning) as exc:
        parser.exit(1, f"Could not finish provisioning: {exc}\n")
    print("Workspace password verifier created.")


if __name__ == "__main__":
    main()
