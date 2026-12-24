#!/usr/bin/env bash
# Download an official Messaging package, then hand off to native Workspace setup.
set -euo pipefail
umask 077

fail() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

# A truncated download must not run setup.
main() {
  (( EUID != 0 )) || fail 'Run as your normal user, not sudo.'
  if binary=$(type -P soulsteads-messaging); then
    "$binary" workspace setup --help >/dev/null 2>&1 ||
      fail 'The installed binary does not support workspace setup. Upgrade Messaging first.'
    printf 'Messaging CLI: %q\n' "$binary"
    exec "$binary" workspace setup "$@"
  fi
  [[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] ||
    fail 'Automatic install supports Linux x86-64. Put a compatible Messaging release on PATH.'
  glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null || :)
  [[ $glibc =~ ^glibc[[:space:]]+([0-9]+)\.([0-9]+)$ ]] &&
    (( BASH_REMATCH[1] > 2 || (BASH_REMATCH[1] == 2 && BASH_REMATCH[2] >= 39) )) ||
    fail 'The Linux release requires glibc 2.39 or newer.'
  for command in curl tar sha256sum; do
    type -P "$command" >/dev/null || fail "Install $command first."
  done

  repo=https://github.com/soulsteads/soulsteads-agent-messaging
  fetch=(curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --max-time 180)
  latest=$("${fetch[@]}" -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
  tag=${latest#"$repo/releases/tag/"}
  [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'Could not identify the latest stable release.'
  [[ $tag != v0.6.0 ]] ||
    fail 'Release v0.6.0 does not include workspace setup. No software or service was installed.'
  asset="soulsteads-agent-messaging-$tag-linux-x86_64.tar.gz"
  member=soulsteads-agent-messaging-linux-x86_64/soulsteads-messaging
  tmp=$(mktemp -d)
  staged=
  trap '[[ -z $staged ]] || rm -f -- "$staged"; rm -rf -- "$tmp"' EXIT
  "${fetch[@]}" -o "$tmp/SHA256SUMS" "$repo/releases/download/$tag/SHA256SUMS"
  checksum=$(awk -v file="$asset" '$2==file && length($1)==64 && $1 !~ /[^0-9a-f]/ { print $1 }' "$tmp/SHA256SUMS")
  [[ $checksum =~ ^[0-9a-f]{64}$ ]] || fail "Release $tag has no unambiguous checksum for the Linux package."
  "${fetch[@]}" -o "$tmp/$asset" "$repo/releases/download/$tag/$asset"
  printf '%s  %s\n' "$checksum" "$tmp/$asset" | sha256sum --check --status ||
    fail 'The downloaded archive failed checksum verification.'
  tar -xOzf "$tmp/$asset" "$member" > "$tmp/soulsteads-messaging"
  chmod 0700 "$tmp/soulsteads-messaging"
  "$tmp/soulsteads-messaging" workspace setup --help >/dev/null 2>&1 ||
    fail "Release $tag does not support workspace setup yet. No software or service was installed."

  directory="${XDG_DATA_HOME:-$HOME/.local/share}/soulsteads-agent-messaging/$tag"
  [[ $directory == /* ]] || fail 'XDG_DATA_HOME must be absolute.'
  mkdir -p -m 700 -- "$directory"
  [[ ! -L $directory && -O $directory && $(cd -- "$directory" && pwd -P) == "$directory" ]] ||
    fail 'Choose a private absolute install directory without symlinks.'
  binary="$directory/soulsteads-messaging"
  if [[ ! -e $binary && ! -L $binary ]]; then
    staged=$(mktemp "$directory/.messaging.XXXXXXXX")
    cat "$tmp/soulsteads-messaging" > "$staged"
    chmod 0700 "$staged"
    ln -- "$staged" "$binary" || fail 'The install path changed. No existing file was replaced.'
  fi
  [[ -f $binary && ! -L $binary && -O $binary && -x $binary ]] &&
    cmp -s -- "$binary" "$tmp/soulsteads-messaging" ||
    fail 'The existing binary differs from the verified release. It was not replaced.'
  [[ -z $staged ]] || rm -f -- "$staged"
  rm -rf -- "$tmp"
  trap - EXIT
  # The verified executable stays at its versioned path. Never edit shell
  # startup files or replace a different launcher just to change PATH.
  printf 'Messaging CLI: %q\n' "$binary"
  case ":$PATH:" in
    *":$directory:"*) ;;
    *) printf 'To use Messaging by name in this shell: export PATH=%q:$PATH\n' "$directory" ;;
  esac
  exec "$binary" workspace setup "$@"
}

# Parse the complete final invocation block before starting setup.
{
  main "$@"
}
