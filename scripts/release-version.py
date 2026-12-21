#!/usr/bin/env python3
"""Return the filename-safe v-prefixed version of the exact packaged Cargo source."""

import re
import sys
import tomllib
from pathlib import Path


def main():
    if len(sys.argv) not in (2, 3):
        raise SystemExit("usage: release-version.py CARGO_TOML [EXPECTED_TAG]")
    cargo_file = Path(sys.argv[1])
    with cargo_file.open("rb") as manifest:
        version = tomllib.load(manifest)["package"]["version"]
    semver = (
        r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
        r"(?:-(?:[A-Za-z0-9-]+\.)*[A-Za-z0-9-]+)?"
        r"(?:\+(?:[A-Za-z0-9-]+\.)*[A-Za-z0-9-]+)?"
    )
    if not isinstance(version, str) or not re.fullmatch(semver, version):
        raise SystemExit("packaged Cargo version is not a filename-safe SemVer")
    tag = f"v{version}"
    if len(sys.argv) == 3 and sys.argv[2] and sys.argv[2] != tag:
        raise SystemExit("release tag does not match the version in the packaged Cargo.toml")
    print(tag)


if __name__ == "__main__":
    main()
