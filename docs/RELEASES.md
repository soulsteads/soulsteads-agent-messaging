# Release downloads

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

See [GitHub Releases](https://github.com/soulsteads/soulsteads-agent-messaging/releases/latest)
for the files available for the latest release. Older releases may not have
all the downloads described below.

## Linux release downloads

New GitHub releases build and attach the amd64 `.deb` alongside the Linux
x86_64 tarball. Tarball filenames include the release version, for example
`soulsteads-agent-messaging-v0.6.1-linux-x86_64.tar.gz`. Check both against the
release's `SHA256SUMS` file. Pull-request and manual Linux builds keep the test
package in the Actions run instead.

To build a package from source, see
[Debian packaging](../CONTRIBUTING.md#debian-package).

## macOS release downloads

New GitHub releases automatically build the Apple Silicon (`macos-arm64`)
tarball. Intel (`macos-x86_64`) is available only through a manual run. Each
tarball includes the release version in its filename, has its own
`SHA256SUMS-macos-*` file, and includes licenses and dependency notices.
These binaries are not Developer ID signed or notarized.

For an already-published release, run **Actions → GitHub Release macOS assets →
Run workflow** from the default branch, enter the existing release tag, and
choose the architecture. Leave the default `arm64` for Apple Silicon or
select `x86_64` for Intel. Select **Attach to the published release** to
publish the download, or leave it off for build-only artifacts. The workflow
builds the exact tagged source and does not replace existing assets.
