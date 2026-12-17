"""Exercise the release workflow's publisher without contacting GitHub."""

import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest


TAG = "v0.6.0"
ARCHIVE = f"soulsteads-agent-messaging-{TAG}-linux-x86_64.tar.gz"
MANIFEST = "SHA256SUMS"
PACKAGE = "soulsteads-agent-messaging_0.6.0-1_amd64.deb"
WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/release.yml"
PUBLISHER = WORKFLOW.parents[2] / "scripts/publish-release-assets.sh"
MACOS_WORKFLOW = WORKFLOW.with_name("release-macos.yml")


@unittest.skipUnless(WORKFLOW.is_file(), "requires the source checkout's release workflow")
class ReleaseTriggerTests(unittest.TestCase):
    def pull_request_paths(self, workflow):
        paths = re.search(r"^  pull_request:\n    paths:\n((?:      - [^\n]+\n)+)",
                          workflow, re.MULTILINE)
        self.assertIsNotNone(paths, "missing release packaging pull request path filters")
        return [line.removeprefix("      - ").strip("'\"") for line in paths[1].splitlines()]

    def test_pull_request_paths_cover_release_inputs(self):
        self.assertCountEqual(self.pull_request_paths(WORKFLOW.read_text(encoding="utf-8")), (
            ".github/workflows/release.yml", ".cargo/**", "Cargo.lock", "Cargo.toml", "build.rs",
            "src/**", "assets/**", "docs/PRIVATE-WORKSPACE.md", "LICENSE", "NOTICE",
            "scripts/release-notices/**",
            "tests/test_release_assets.py", "scripts/build-deb.sh", "scripts/build-linux-bundle.sh",
            "scripts/package-deb.py", "tests/test_debian_package.py",
            "scripts/build-release-bundle.sh", "scripts/publish-release-assets.sh",
            "scripts/release-version.py",
        ))

    def test_macos_prs_cover_all_shared_release_inputs_and_only_build(self):
        linux = WORKFLOW.read_text(encoding="utf-8")
        macos = MACOS_WORKFLOW.read_text(encoding="utf-8")
        linux_only = {
            ".github/workflows/release.yml", "scripts/build-linux-bundle.sh",
            "scripts/build-deb.sh", "scripts/package-deb.py", "tests/test_debian_package.py",
        }
        expected = (set(self.pull_request_paths(linux)) - linux_only) | {
            ".github/workflows/release-macos.yml",
        }
        self.assertCountEqual(self.pull_request_paths(macos), expected)
        build = macos.split("\n  build:\n", 1)[1].split("\n  publish:\n", 1)[0]
        self.assertIn("    needs: source\n", build)
        self.assertNotIn("\n    if:", build)
        self.assertNotIn("matrix:", build)
        self.assertIn("runs-on: ${{ needs.source.outputs.runner }}", build)
        self.assertIn("ARCH: ${{ needs.source.outputs.arch }}", build)
        publish = macos.split("\n  publish:\n", 1)[1]
        self.assertNotIn("matrix:", publish)
        self.assertIn("ARCH: ${{ needs.source.outputs.arch }}", publish)
        guard = publish.split("    if: >-\n", 1)[1].split("\n    needs:", 1)[0]
        self.assertEqual(" ".join(guard.split()), (
            "(github.event_name == 'release' && github.event.action == 'published') || "
            "(github.event_name == 'workflow_dispatch' && inputs.attach && "
            "github.ref_type == 'branch' && github.ref_name == github.event.repository.default_branch)"
        ))

    def test_build_names_are_derived_from_the_source_cargo_manifest(self):
        helper = WORKFLOW.parents[2] / "scripts/release-version.py"
        with tempfile.TemporaryDirectory() as tmp:
            cargo = Path(tmp) / "Cargo.toml"
            cargo.write_text('[package]\nversion = "1.2.3-rc.1+build.7"\n', encoding="utf-8")
            cmd = [sys.executable, str(helper), str(cargo)]
            expected = "v1.2.3-rc.1+build.7"
            self.assertEqual(subprocess.check_output(cmd + [expected], text=True).strip(), expected)
            failed = subprocess.run(cmd + ["v1.2.2"], text=True, capture_output=True)
            self.assertNotEqual(failed.returncode, 0)
            self.assertIn("does not match", failed.stderr)

    def test_linux_arm64_has_native_build_only_qualification(self):
        workflow = WORKFLOW.read_text(encoding="utf-8")
        build = workflow.split("\n  build-linux-arm64:\n", 1)[1].split("\n  publish:\n", 1)[0]
        self.assertIn("if: github.event_name != 'release'", build)
        self.assertIn("runs-on: ubuntu-24.04-arm", build)
        self.assertIn("aarch64-unknown-linux-gnu", build)
        builder = (WORKFLOW.parents[2] / "scripts/build-release-bundle.sh").read_text(encoding="utf-8")
        self.assertIn("aarch64-unknown-linux-gnu) platform=linux-aarch64", builder)
        self.assertIn("scripts/build-release-bundle.sh", build)
        self.assertIn("dependency-notices/INDEX.tsv", build)
        self.assertIn('test -s "$RUNNER_TEMP/$bundle/LICENSE"', build)
        self.assertIn('test -s "$RUNNER_TEMP/$bundle/NOTICE"', build)
        self.assertIn('"$executable" --help > /dev/null', build)
        self.assertIn("sha256sum --strict --check", build)
        self.assertNotIn("upload-artifact", build)
        self.assertNotIn("contents: write", build)

    def test_macos_architecture_selection(self):
        workflow = MACOS_WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("release:\n    types: [published]", workflow)
        self.assertRegex(workflow, r"(?m)^      architecture:\n"
                         r"        description: [^\n]+\n        type: choice\n"
                         r"        default: arm64\n        options:\n"
                         r"          - arm64\n          - x86_64$")
        source_job = workflow.split("\n  source:\n", 1)[1].split("\n  build:\n", 1)[0]
        self.assertIn("MANUAL_ARCH: ${{ inputs.architecture }}", source_job)
        block = re.search(r"^        run: \|\n((?: {10}[^\n]*\n)+)", source_job, re.MULTILINE)
        self.assertIsNotNone(block, "missing source resolution shell step")
        tagged_sha = "b" * 40
        workflow_sha = "a" * 40
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            git = root / "git"
            git.write_text(
                f"#!/bin/sh\nprintf '%s\\t%s\\n' {'c' * 40} 'refs/tags/{TAG}' "
                f"{tagged_sha} 'refs/tags/{TAG}^{{}}'\n", encoding="utf-8",
            )
            git.chmod(0o755)
            output = root / "output"
            for event, requested, arch in (
                ("release", "x86_64", "arm64"),
                ("pull_request", "x86_64", "arm64"),
                ("workflow_dispatch", "", "arm64"),
                ("workflow_dispatch", "arm64", "arm64"),
                ("workflow_dispatch", "x86_64", "x86_64"),
                ("workflow_dispatch", "unsupported", None),
            ):
                with self.subTest(event=event, requested=requested):
                    output.write_text("", encoding="utf-8")
                    result = subprocess.run(
                        ["bash", "-e", "-o", "pipefail"],
                        input=textwrap.dedent(block[1]), text=True, capture_output=True,
                        env={
                            "PATH": f"{tmp}{os.pathsep}{os.defpath}",
                            "GITHUB_EVENT_NAME": event,
                            "GITHUB_SHA": workflow_sha,
                            "GITHUB_SERVER_URL": "https://github.com",
                            "GITHUB_REPOSITORY": "example/messaging",
                            "GITHUB_OUTPUT": str(output),
                            "EVENT_TAG": TAG,
                            "EVENT_RELEASE_ID": "9",
                            "MANUAL_TAG": TAG,
                            "MANUAL_ARCH": requested,
                            "ATTACH": "false",
                        },
                    )
                    if arch is None:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn("Unsupported macOS architecture", result.stderr)
                        self.assertEqual(output.read_text(encoding="utf-8"), "")
                        continue
                    self.assertEqual(result.returncode, 0, result.stderr)
                    values = dict(line.split("=", 1) for line in
                                  output.read_text(encoding="utf-8").splitlines())
                    runner, target = {
                        "arm64": ("macos-15", "aarch64-apple-darwin"),
                        "x86_64": ("macos-15-intel", "x86_64-apple-darwin"),
                    }[arch]
                    self.assertEqual(values["arch"], arch)
                    self.assertEqual(values["runner"], runner)
                    self.assertEqual(values["target"], target)
                    self.assertEqual(values["tag"], TAG)
                    self.assertEqual(values["sha"], tagged_sha if event == "workflow_dispatch"
                                     else workflow_sha)


@unittest.skipUnless(WORKFLOW.is_file(), "requires the source checkout's release workflow")
class ReleaseAssetTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.dist = root / "dist"
        self.dist.mkdir()
        self.archive = self.dist / ARCHIVE
        self.manifest = self.dist / MANIFEST
        self.archive.write_bytes(b"synthetic archive contents")
        self.package = self.dist / PACKAGE
        self.package.write_bytes(b"synthetic Debian package contents")
        self.entry = self.checksum_entry(self.archive) + self.checksum_entry(self.package)
        self.manifest.write_bytes(self.entry)

        self.uploads = root / "uploads"
        self.uploads.touch()
        stubs = root / "bin"
        stubs.mkdir()
        self.env = {
            "PATH": f"{stubs}{os.pathsep}{os.defpath}",
            "HOME": str(root),
            "LC_ALL": "C",
            "GH_TOKEN": "fixture-token",
            "RELEASE_ID": "1",
            "RELEASE_TAG": TAG,
            "GITHUB_REPOSITORY": "example/messaging",
            "GITHUB_SHA": "a" * 40,
            "UPLOAD_LOG": str(self.uploads),
        }
        self.stub(stubs / "gh", """
            case "$*" in
              'api repos/example/messaging/releases/1')
                printf '%s\\n' '{"tag_name":"v0.6.0","draft":false}' ;;
              'api --paginate --slurp repos/example/messaging/releases/1/assets?per_page=100')
                printf '%s\\n' '[[]]' ;;
              *) exit 2 ;;
            esac
        """)
        self.stub(stubs / "git", """
            [[ "$1" == ls-remote ]]
            printf '%s\\trefs/tags/%s\\n' "${TAG_SHA:-$GITHUB_SHA}" "$RELEASE_TAG"
        """)
        self.stub(stubs / "curl", """
            name=${!#}
            [[ "$name" != *"&label="* ]]
            name=${name##*?name=}
            name=${name%%&*}
            printf '%s\\n' "$name" >> "$UPLOAD_LOG"
            digest=$(sha256sum -- "$name" | cut -d ' ' -f 1)
            jq -n --arg name "$name" --arg digest "sha256:$digest" \\
                '{name:$name,digest:$digest,state:"uploaded"}'
        """)

    @staticmethod
    def checksum_entry(path):
        return f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n".encode()

    @staticmethod
    def stub(path, script):
        path.write_text("#!/bin/bash\nset -euo pipefail\n" + textwrap.dedent(script))
        path.chmod(0o700)

    def publish(self, platform="linux-x86_64"):
        result = subprocess.run(
            ["bash", "--noprofile", "--norc", str(PUBLISHER), platform],
            cwd=self.dist,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
        )
        return result, self.uploads.read_text().splitlines()

    def assert_no_uploads(self):
        result, uploads = self.publish()
        self.assertEqual(uploads, [], result.stderr)
        self.assertNotEqual(result.returncode, 0)

    def test_uploads_only_the_archive_and_checksum_manifest(self):
        result, uploads = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(uploads, [ARCHIVE, PACKAGE, MANIFEST])

    def test_macos_upload_uses_its_own_manifest_and_archive(self):
        for platform in ("macos-arm64", "macos-x86_64"):
            with self.subTest(platform=platform):
                for path in self.dist.iterdir():
                    path.unlink()
                archive = self.dist / f"soulsteads-agent-messaging-{TAG}-{platform}.tar.gz"
                manifest = self.dist / f"SHA256SUMS-{platform}"
                archive.write_bytes(b"synthetic Mach-O release archive")
                manifest.write_bytes(self.checksum_entry(archive))
                self.uploads.write_text("")
                result, uploads = self.publish(platform)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(uploads, [archive.name, manifest.name])

    def test_missing_debian_package_prevents_every_upload(self):
        self.package.unlink()
        self.assert_no_uploads()

    def test_two_debian_packages_prevent_every_upload(self):
        (self.dist / "soulsteads-agent-messaging_0.6.0-2_amd64.deb").write_bytes(b"duplicate")
        self.assert_no_uploads()

    def test_backfill_uses_tagged_source_not_workflow_revision(self):
        self.env.update(SOURCE_SHA="b" * 40, TAG_SHA="b" * 40)
        result, uploads = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(uploads, [ARCHIVE, PACKAGE, MANIFEST])

    def test_moved_tag_prevents_backfill(self):
        self.env["SOURCE_SHA"] = "b" * 40
        self.assert_no_uploads()

    def test_unlisted_file_prevents_every_upload(self):
        (self.dist / "unexpected.txt").write_bytes(b"not a release asset")
        self.assert_no_uploads()

    def test_hidden_file_prevents_every_upload(self):
        (self.dist / ".unexpected").touch()
        self.assert_no_uploads()

    def test_legacy_unversioned_archive_is_rejected(self):
        legacy = self.archive.rename(self.dist / "soulsteads-agent-messaging-linux-x86_64.tar.gz")
        self.manifest.write_bytes(self.checksum_entry(legacy) + self.checksum_entry(self.package))
        self.assert_no_uploads()

    def test_missing_archive_prevents_every_upload(self):
        self.archive.unlink()
        self.assert_no_uploads()

    def test_symlink_manifest_prevents_every_upload(self):
        original = self.manifest.rename(self.dist.parent / MANIFEST)
        self.manifest.symlink_to(original)
        self.assert_no_uploads()

    def test_duplicate_manifest_entry_prevents_every_upload(self):
        self.manifest.write_bytes(self.entry * 2)
        self.assert_no_uploads()

    def test_manifest_must_name_the_archive(self):
        self.manifest.write_bytes(self.entry.replace(ARCHIVE.encode(), b"./" + ARCHIVE.encode()))
        self.assert_no_uploads()

    def test_checksum_mismatch_prevents_every_upload(self):
        self.archive.write_bytes(b"different contents")
        self.assert_no_uploads()


if __name__ == "__main__":
    unittest.main()
