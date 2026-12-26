# Release downloads

[Agent Messaging](../README.md) / [All guides](guide.md)

Choose files from the [published release](https://github.com/soulsteads/soulsteads-agent-messaging/releases/latest)
for your target. The examples below describe the 0.7.0 release contract; exact
downloads for 0.6.1 and earlier releases remain on their original release pages.

1. Choose your host in the table, then [install and verify](#install-and-verify)
   the matching package and checksum from the same release.
2. If replacing an existing installation, follow [upgrade steps](#upgrade-an-existing-installation)
   first to preserve the configuration and state.
3. If preparing a release rather than installing it, use the separate
   [maintainer handoff](#maintainer-release-handoff).

| Host | Archive suffix | Optional Debian package |
| --- | --- | --- |
| Linux x86-64 | `linux-x86_64.tar.gz` | `soulsteads-agent-messaging_0.7.0-1_amd64.deb` |
| Linux ARM64 | `linux-aarch64.tar.gz` | `soulsteads-agent-messaging_0.7.0-1_arm64.deb` |
| macOS Apple silicon | `macos-arm64.tar.gz` | |
| macOS Intel | `macos-x86_64.tar.gz` | |

Linux hosts should use glibc 2.39 or newer, the qualified Ubuntu 24.04 runtime.
Check with `getconf GNU_LIBC_VERSION`. The release's `provenance.json` records
architecture-specific ELF dependency floors. Debian enforces the package's
library dependencies during installation. The macOS archives are tested
on native macOS 15. They lack Developer ID signing and notarization.

## Install and verify

Download the matching versioned archive, `SHA256SUMS` and `provenance.json`
from the same release. The existing `SHA256SUMS-macos-arm64` and
`SHA256SUMS-macos-x86_64` files also verify their single matching archive.

For one file, extract only its checksum record. The command fails if there is
no unique corresponding record. Replace the example asset with the exact file
for your architecture.

```sh
asset=soulsteads-agent-messaging-v0.7.0-linux-x86_64.tar.gz
checksum=$(awk -v asset="$asset" '$2==asset{print;n++} END{exit n!=1}' SHA256SUMS) &&
  printf '%s\n' "$checksum" | shasum -a 256 -c - &&
  tar -xzf "$asset" &&
  ./soulsteads-agent-messaging-linux-x86_64/soulsteads-messaging --version
```

Use the same checksum step before installing a Debian package.

```sh
sudo apt-get install ./soulsteads-agent-messaging_0.7.0-1_amd64.deb
soulsteads-messaging --version
soulsteads-messaging --help
```

Keep the archive's `LICENSE`, `NOTICE`, `MPL-SOURCE.md` and
`dependency-notices/` with any redistributed copy. Debian installs them under
`/usr/share/doc/soulsteads-agent-messaging/`.

For the published v0.7.0 standalone Bash quickstart, automatic download is
supported on Linux x86-64. On other targets, put the verified binary on `PATH`
before following the [private Workspace guide](PRIVATE-WORKSPACE.md). The
current source installer may offer newer setup choices; match the instructions
to the actual binary you installed.

### Homebrew

The [Messaging tap](../Formula/soulsteads-agent-messaging.rb) verifies and
installs the published v0.7.0 archive on Linux x86-64 and ARM64, and on
macOS Intel and Apple silicon. Linux still requires system glibc 2.39 or
newer.

```sh
brew tap soulsteads/messaging https://github.com/soulsteads/soulsteads-agent-messaging.git
brew install soulsteads/messaging/soulsteads-agent-messaging
soulsteads-messaging --version
```

For an existing Homebrew installation, run `brew update` and
`brew upgrade soulsteads/messaging/soulsteads-agent-messaging` after
following the backup instructions below. The tap installs the executable
and packaged notices.

## Upgrade an existing installation

Stop Messaging and save a consistent private backup of its configuration,
Workspace state, and each agent's session file. Keep the previous executable
and the original service-user ownership and permissions. Verify the new
binary and validate the existing configuration.

```sh
soulsteads-messaging --version
soulsteads-messaging --check-config --config "$CONFIG"
```

Restart using the same configuration and state directories. Confirm the old
Workspace conversations or connector sessions are still visible. See
[Workspace data and recovery](PRIVATE-WORKSPACE.md#data-and-recovery) before
restoring or rolling back. Do not let two versions write to the same state.

## Maintainer release handoff

The `GitHub Release assets` workflow qualifies and collects the same four target sets of
packages on a pull request or exact main dispatch. PR artifacts are review
evidence. To prepare stage-eligible assets after merging, resolve main and
start one run on the exact revision.

```sh
repo=soulsteads/soulsteads-agent-messaging
sha=$(gh api "repos/$repo/branches/main" --jq .commit.sha)
gh workflow run release.yml --repo "$repo" --ref main -f expected_sha="$sha"
gh run list --repo "$repo" --workflow release.yml --branch main --commit "$sha"
```

Select the successful `workflow_dispatch` run for that exact revision, then
download its verified aggregate. This example uses attempt 1.

```sh
run=123456789
attempt=1
gh run download "$run" --repo "$repo" \
  --name "messaging-verified-main-$sha-attempt-$attempt" --dir messaging-assets
cd messaging-assets
shasum -a 256 -c SHA256SUMS
jq '{commit,tree,tag,run_id,attempt,eligible_for_staging}' provenance.json
```

Check all six packages, the two macOS checksum files, and the recorded source
and run identity. Require `eligible_for_staging: true`. If an attempt fails,
rerun the whole matrix so every receipt is from the same attempt.

Separately point the release tag at that qualified main SHA and create a draft
release for the same tag. Attach only the verified aggregate. Read back the
draft asset names and digests against the local files before publication.
Reuse an existing file only if its name and uploaded digest match exactly.
Stop if any asset conflicts or the draft, tag, or source identity changes.
The published event checks current assets and their qualification run with
read-only permissions. It cannot build, attach, replace, or publish anything.
The container workflow remains separate.
