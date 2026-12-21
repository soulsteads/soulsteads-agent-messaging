#!/usr/bin/env python3
"""Validate Messaging native package receipts, handoff, and published bytes."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile

PACKAGE = "soulsteads-agent-messaging"
BINARY = "soulsteads-messaging"
TARGETS = {
    "linux-x86_64": ("x86_64-unknown-linux-gnu", "amd64", b"\x3e\x00"),
    "linux-aarch64": ("aarch64-unknown-linux-gnu", "arm64", b"\xb7\x00"),
    "macos-arm64": ("aarch64-apple-darwin", None, b"\x0c\x00\x00\x01"),
    "macos-x86_64": ("x86_64-apple-darwin", None, b"\x07\x00\x00\x01"),
}
REQUIRED = {BINARY, "LICENSE", "NOTICE", "MPL-SOURCE.md", "dependency-notices/INDEX.tsv"}
HEX_SHA = re.compile(r"[a-f0-9]{40}")
DIGEST = re.compile(r"[a-f0-9]{64}")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def digest(path):
    require(path.is_file() and not path.is_symlink(), f"Expected ordinary file: {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def json_bytes(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


def expected_names(directory, names):
    require(directory.is_dir() and not directory.is_symlink(), f"Invalid artifact directory: {directory}")
    actual = {path.name for path in directory.iterdir()}
    require(actual == names, f"{directory}: missing {sorted(names - actual)}, unexpected {sorted(actual - names)}")


def version_tag():
    return command("python3", "scripts/release-version.py", "Cargo.toml")


def checkout():
    sha = command("git", "rev-parse", "HEAD")
    require(HEX_SHA.fullmatch(sha) and sha == os.environ["GITHUB_SHA"], "Checkout must match workflow event SHA")
    return sha, command("git", "rev-parse", "HEAD^{tree}")


def qualification():
    sha, tree = checkout()
    event, ref = os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF"]
    if event == "workflow_dispatch":
        require(ref == "refs/heads/main" and os.environ.get("EXPECTED_MAIN_SHA") == sha,
                "Manual qualification requires exact expected main SHA")
        source = {"expected_main_sha": sha}
    elif event == "pull_request":
        pull = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())["pull_request"]
        headers = command("git", "cat-file", "commit", "HEAD").split("\n\n", 1)[0]
        parents = [line[7:] for line in headers.splitlines() if line.startswith("parent ")]
        require(ref == f"refs/pull/{pull['number']}/merge" and
                parents == [pull["base"]["sha"], pull["head"]["sha"]],
                "PR checkout must match the ordered event merge preview")
        source = {"base_sha": parents[0], "head_sha": parents[1]}
    else:
        raise ValueError("Native packaging requires pull_request or exact main dispatch")
    run, attempt = (os.environ[key] for key in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"))
    require(run.isdecimal() and attempt.isdecimal(), "Invalid run identity")
    return {
        "commit": sha, "tree": tree, "tag": version_tag(), "event": event, "ref": ref,
        "source": source, "run_id": run, "attempt": attempt,
        "cargo_lock_sha256": digest(Path("Cargo.lock")),
        "eligible_for_staging": event == "workflow_dispatch",
    }


def package_names(tag, platform):
    architecture = TARGETS[platform][1]
    items = [f"{PACKAGE}-{tag}-{platform}.tar.gz"]
    if architecture:
        upstream = tag[1:].replace("-", "~", 1) if "-" in tag.split("+", 1)[0] else tag[1:]
        items.append(f"{PACKAGE}_{upstream}-1_{architecture}.deb")
    return items


def verify_tar(path, platform):
    directory = f"{PACKAGE}-{platform}"
    machine = TARGETS[platform][2]
    values = {}
    seen = set()
    with tarfile.open(path, "r:gz") as bundle:
        for member in bundle:
            parts = member.name.split("/")
            require(parts[0] == directory and
                    all(part not in {"", ".", ".."} for part in parts) and
                    "\\" not in member.name and member.name not in seen,
                    f"Invalid archive member name: {member.name}")
            seen.add(member.name)
            if member.isdir():
                continue
            name = "/".join(parts[1:])
            require(member.isfile() and member.size > 0 and (
                name in REQUIRED or name == "README.md" or name.startswith("dependency-notices/")
            ), f"Invalid archive member: {member.name}")
            with bundle.extractfile(member) as stream:
                if name == BINARY:
                    require(member.mode & 0o111, "Archive executable lacks execute mode")
                    header = stream.read(32)
                    if platform.startswith("linux"):
                        require(header[:7] == b"\x7fELF\x02\x01\x01" and header[18:20] == machine,
                                "Archive ELF architecture mismatch")
                    else:
                        require(header[:4] == b"\xcf\xfa\xed\xfe" and header[4:8] == machine,
                                "Archive Mach-O architecture mismatch")
                    stream.seek(0)
                values[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    require(REQUIRED <= values.keys(), f"Release archive lacks required notices or executable: {path.name}")
    return values


def verify_deb(path, expected_payload, architecture):
    fields = {name: command("dpkg-deb", "-f", path, name)
              for name in ("Package", "Architecture", "Version", "Depends")}
    version = path.name.removeprefix(PACKAGE + "_").removesuffix("_" + architecture + ".deb")
    require(fields["Package"] == PACKAGE and fields["Architecture"] == architecture and fields["Version"] == version,
            "Debian package control identity mismatch")
    match = re.search(r"(?:^|, )libc6 \(>= ([0-9]+(?:\.[0-9]+)+)\)(?:,|$)", fields["Depends"])
    require(match is not None, "Debian package is missing its glibc dependency")
    docs = f"usr/share/doc/{PACKAGE}"
    expected = {f"usr/bin/{BINARY}": expected_payload[BINARY], f"{docs}/copyright": expected_payload["LICENSE"]}
    expected.update({f"{docs}/{key}": value for key, value in expected_payload.items()
                     if key not in {BINARY, "LICENSE", "README.md"}})
    seen = set()
    with subprocess.Popen(["dpkg-deb", "--fsys-tarfile", path], stdout=subprocess.PIPE) as process:
        try:
            with tarfile.open(fileobj=process.stdout, mode="r|") as contents:
                for member in contents:
                    if member.isdir():
                        continue
                    name = member.name.removeprefix("./")
                    require(member.isfile() and name in expected.keys() - seen, f"Unexpected Debian member: {name}")
                    with contents.extractfile(member) as body:
                        value = hashlib.file_digest(body, "sha256").hexdigest()
                    require(value == expected[name], f"Debian member differs from archive: {name}")
                    seen.add(name)
        except (ValueError, OSError, tarfile.TarError):
            process.terminate()
            raise
        require(process.wait() == 0 and seen == expected.keys(), "Debian payload is incomplete")
    return {"glibc_floor": match[1], "debian_depends": fields["Depends"]}


def verify_lane(directory, platform, common):
    names = package_names(common["tag"], platform)
    archive = verify_tar(directory / names[0], platform)
    files = {name: digest(directory / name) for name in names}
    record = common | {"platform": platform, "target": TARGETS[platform][0], "assets": files}
    if len(names) == 2:
        record |= verify_deb(directory / names[1], archive, TARGETS[platform][1])
    return record


def record(directory, platform, common):
    expected_names(directory, set(package_names(common["tag"], platform)))
    (directory / "provenance.json").write_bytes(json_bytes(verify_lane(directory, platform, common)))


def manifest(values):
    return "".join(f"{value}  {name}\n" for name, value in sorted(values.items())).encode("ascii")


def collect(matrix, output, common):
    prefix = f"messaging-native-{common['attempt']}-"
    expected_names(matrix, {prefix + lane for lane in TARGETS})
    require(not output.exists() and not output.is_symlink(), "Collection destination already exists")
    lanes = {}
    for lane in TARGETS:
        directory = matrix / (prefix + lane)
        expected_names(directory, set(package_names(common["tag"], lane)) | {"provenance.json"})
        provenance = directory / "provenance.json"
        digest(provenance)
        computed = verify_lane(directory, lane, common)
        require(provenance.read_bytes() == json_bytes(computed), f"Unverified provenance: {lane}")
        lanes[lane] = computed
    with tempfile.TemporaryDirectory(prefix=".messaging-release-", dir=output.parent) as temp:
        target = Path(temp) / "assets"
        target.mkdir()
        checksums = {}
        for lane, receipt in lanes.items():
            for name, value in receipt["assets"].items():
                shutil.copyfile(matrix / (prefix + lane) / name, target / name)
                require(digest(target / name) == value, f"Copied release asset differs: {name}")
                checksums[name] = value
            if lane.startswith("macos"):
                name = f"SHA256SUMS-{lane}"
                (target / name).write_bytes(manifest(receipt["assets"]))
                checksums[name] = digest(target / name)
        (target / "provenance.json").write_bytes(json_bytes(common | {"platforms": lanes}))
        checksums["provenance.json"] = digest(target / "provenance.json")
        (target / "SHA256SUMS").write_bytes(manifest(checksums))
        target.rename(output)
    print(f"Verified four native platforms at {common['commit']}; stage eligible: {common['eligible_for_staging']}")


def api(path, *options):
    return subprocess.check_output(["gh", "api", path, *options])


def verify_published():
    sha, tree = checkout()
    tag, repo = os.environ["RELEASE_TAG"], os.environ["GITHUB_REPOSITORY"]
    release_id = os.environ["RELEASE_ID"]
    require(release_id.isdecimal() and tag == version_tag(), "Published release tag must match the checkout")
    release = json.loads(api(f"repos/{repo}/releases/{release_id}"))
    require(str(release["id"]) == release_id and release["tag_name"] == tag and release["draft"] is False,
            "Published release identity mismatch")
    ref = f"refs/tags/{tag}"
    refs = dict(line.split("\t")[::-1] for line in command(
        "git", "ls-remote", "https://github.com/" + repo + ".git", ref, ref + "^{}",
    ).splitlines())
    require(refs.get(ref + "^{}", refs.get(ref)) == sha, "Release tag does not point to the exact checkout")
    items = [item for page in json.loads(api(f"repos/{repo}/releases/{release_id}/assets?per_page=100",
                                            "--paginate", "--slurp")) for item in page]
    assets = {item["name"]: item for item in items}
    packages = {name for lane in TARGETS for name in package_names(tag, lane)}
    expected = packages | {"SHA256SUMS", "SHA256SUMS-macos-arm64", "SHA256SUMS-macos-x86_64", "provenance.json"}
    require(len(assets) == len(items) and assets.keys() == expected, "Published asset set is not exact")
    server_hashes = {}
    for name, asset in assets.items():
        value = (asset["digest"] or "").removeprefix("sha256:")
        require(asset["state"] == "uploaded" and DIGEST.fullmatch(value) and asset["size"] > 0,
                f"Missing published digest or payload: {name}")
        server_hashes[name] = value

    def download_small(name):
        asset = assets[name]
        require(asset["size"] <= 1_000_000 and isinstance(asset["id"], int), f"Invalid metadata asset: {name}")
        data = api(f"repos/{repo}/releases/assets/{asset['id']}", "-H", "Accept: application/octet-stream")
        require(hashlib.sha256(data).hexdigest() == server_hashes[name], f"Published metadata digest differs: {name}")
        return data

    require(download_small("SHA256SUMS") == manifest({name: server_hashes[name] for name in expected - {"SHA256SUMS"}}),
            "Manifest entries do not match uploaded bytes")
    provenance = json.loads(download_small("provenance.json"))
    require(all(provenance.get(key) == value for key, value in {
        "commit": sha, "tree": tree, "tag": tag, "event": "workflow_dispatch", "ref": "refs/heads/main",
        "source": {"expected_main_sha": sha}, "eligible_for_staging": True,
        "cargo_lock_sha256": digest(Path("Cargo.lock")),
    }.items()), "Release provenance is not an exact trusted main qualification")
    require(set(provenance["platforms"]) == TARGETS.keys(), "Published provenance lacks native platforms")
    for lane, receipt in provenance["platforms"].items():
        expected_hashes = {name: server_hashes[name] for name in package_names(tag, lane)}
        require(receipt["assets"] == expected_hashes and receipt["commit"] == sha and receipt["target"] == TARGETS[lane][0],
                f"Published {lane} receipt differs from assets")
        if lane.startswith("macos"):
            require(download_small(f"SHA256SUMS-{lane}") == manifest(expected_hashes), f"Invalid {lane} checksum file")
    run_id, attempt = provenance["run_id"], provenance["attempt"]
    require(isinstance(run_id, str) and isinstance(attempt, str) and run_id.isdecimal() and attempt.isdecimal(),
            "Invalid main run identity")
    run = json.loads(api(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}"))
    require(run["event"] == "workflow_dispatch" and run["head_branch"] == "main" and run["head_sha"] == sha
            and run["conclusion"] == "success" and run["path"].split("@", 1)[0] == ".github/workflows/release.yml",
            "Recorded release qualification run did not succeed on exact main")
    print(f"Verified {len(assets)} existing release assets for {tag} at {sha}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    modes.add_parser("check")
    modes.add_parser("verify-published")
    capture = modes.add_parser("record")
    capture.add_argument("platform", choices=TARGETS)
    capture.add_argument("directory", type=Path)
    assemble = modes.add_parser("collect")
    assemble.add_argument("matrix", type=Path)
    assemble.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        if args.mode == "verify-published":
            verify_published()
        else:
            common = qualification()
            if args.mode == "record":
                record(args.directory, args.platform, common)
            elif args.mode == "collect":
                collect(args.matrix, args.output, common)
            else:
                print(f"{common['commit']} (tree {common['tree']})")
    except (ValueError, TypeError, KeyError, OSError, subprocess.CalledProcessError, tarfile.TarError) as error:
        parser.exit(1, f"Release verification failed: {error}\n")


if __name__ == "__main__":
    main()
