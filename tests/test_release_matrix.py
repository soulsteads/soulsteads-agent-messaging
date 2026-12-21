"""Exercise four-lane package validation without compiling Messaging."""

import importlib.util
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

HELPER = Path(__file__).resolve().parents[1] / "scripts/release-matrix.py"
spec = importlib.util.spec_from_file_location("matrix", HELPER)
matrix = importlib.util.module_from_spec(spec)
spec.loader.exec_module(matrix)


class ReleaseMatrixTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.scratch = Path(scratch.name)
        self.base = self.scratch / "input"
        self.base.mkdir()
        self.output = self.scratch / "output"
        self.receipt = {
            "commit": "a" * 40, "tree": "b" * 40, "cargo_lock_sha256": "c" * 64,
            "tag": "v0.7.0", "event": "pull_request", "ref": "refs/pull/238/merge",
            "source": {"base_sha": "d" * 40, "head_sha": "e" * 40},
            "run_id": "20", "attempt": "1", "eligible_for_staging": False,
        }
        for lane, (_, architecture, cpu) in matrix.TARGETS.items():
            folder = self.directory(lane)
            folder.mkdir()
            names = matrix.package_names(self.receipt["tag"], lane)
            binary = bytearray(32)
            if architecture:
                binary[:7] = b"\x7fELF\x02\x01\x01"
                binary[18:20] = cpu
            else:
                binary[:4] = b"\xcf\xfa\xed\xfe"
                binary[4:8] = cpu
            with tarfile.open(folder / names[0], "w:gz") as bundle:
                for name in sorted(matrix.REQUIRED):
                    data = bytes(binary) if name == matrix.BINARY else name.encode()
                    item = tarfile.TarInfo(f"{matrix.PACKAGE}-{lane}/{name}")
                    item.mode = 0o755 if name == matrix.BINARY else 0o644
                    item.size = len(data)
                    bundle.addfile(item, io.BytesIO(data))
            if architecture:
                self.debian(folder / names[1], architecture, binary)
            matrix.record(folder, lane, self.receipt)

    def directory(self, lane):
        return self.base / ("messaging-native-1-" + lane)

    def debian(self, target, architecture, binary):
        with tempfile.TemporaryDirectory(dir=self.scratch) as directory:
            root = Path(directory)
            (root / "DEBIAN").mkdir(mode=0o755)
            (root / "DEBIAN").chmod(0o755)
            (root / "DEBIAN/control").write_text(
                f"Package: {matrix.PACKAGE}\nVersion: 0.7.0-1\nArchitecture: {architecture}\n"
                "Maintainer: Fixture <release@example.invalid>\nDescription: testing\nDepends: libc6 (>= 2.39)\n"
            )
            binary_path = root / "usr/bin" / matrix.BINARY
            binary_path.parent.mkdir(parents=True)
            binary_path.write_bytes(binary)
            binary_path.chmod(0o755)
            for item in matrix.REQUIRED - {matrix.BINARY}:
                name = "copyright" if item == "LICENSE" else item
                path = root / "usr/share/doc" / matrix.PACKAGE / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(item.encode())
            subprocess.run(["dpkg-deb", "--root-owner-group", "--build", root, target],
                           stdout=subprocess.DEVNULL, check=True)

    def rejects(self, message):
        with self.assertRaisesRegex(ValueError, message):
            matrix.collect(self.base, self.output, self.receipt)
        self.assertFalse(self.output.exists())

    def test_collect_all_and_keep_mac_checksum_contract(self):
        matrix.collect(self.base, self.output, self.receipt)
        self.assertEqual(len(list(self.output.iterdir())), 10)
        subprocess.run(["sha256sum", "--strict", "-c", "SHA256SUMS"], cwd=self.output,
                       stdout=subprocess.DEVNULL, check=True)
        for lane in ("macos-arm64", "macos-x86_64"):
            subprocess.run(["sha256sum", "--strict", "-c", f"SHA256SUMS-{lane}"], cwd=self.output,
                           stdout=subprocess.DEVNULL, check=True)
        provenance = json.loads((self.output / "provenance.json").read_bytes())
        self.assertFalse(provenance["eligible_for_staging"])
        self.assertEqual(provenance["platforms"]["linux-aarch64"]["glibc_floor"], "2.39")

    def test_missing_and_extra_inputs_are_rejected(self):
        folder = self.directory("macos-arm64")
        folder.rename(self.base / "wrong-attempt")
        self.rejects("missing.*unexpected")

    def test_candidate_without_correct_receipt_is_rejected(self):
        filename = self.directory("macos-arm64") / "provenance.json"
        payload = json.loads(filename.read_bytes())
        payload["tree"] = "f" * 40
        filename.write_bytes(matrix.json_bytes(payload))
        self.rejects("Unverified provenance")

    def test_modified_payload_is_rejected(self):
        archive = self.directory("macos-arm64") / matrix.package_names("v0.7.0", "macos-arm64")[0]
        with archive.open("ab") as stream:
            stream.write(b"changed")
        self.rejects("Unverified provenance")

    def test_published_event_cannot_qualify_assets(self):
        with patch.object(matrix, "checkout", return_value=("a" * 40, "b" * 40)), patch.dict(
            matrix.os.environ, {"GITHUB_EVENT_NAME": "release", "GITHUB_REF": "refs/tags/v0.7.0"}, clear=True,
        ):
            with self.assertRaisesRegex(ValueError, "requires pull_request or exact main dispatch"):
                matrix.qualification()
