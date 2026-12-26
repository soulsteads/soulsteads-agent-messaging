#!/usr/bin/env bash
# Download an official Messaging package, then hand off to native Workspace setup.
set -euo pipefail
umask 077

fail() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

# Create shared directories privately without following symlinks.
private_directory() {
  local path=$1 mode
  [[ ! -L $path ]] || fail "Unsafe private directory: $path"
  if [[ ! -e $path ]]; then
    mkdir -m 700 -- "$path" || fail "Could not create $path"
  fi
  [[ -d $path && -O $path && $(cd -- "$path" && pwd -P) == "$path" ]] ||
    fail "Unsafe private directory: $path"
  mode=$(stat -c '%a' "$path" 2>/dev/null || stat -f '%Lp' "$path")
  [[ $mode == 700 ]] || fail "$path must have mode 0700."
}

suite_directory() {
  [[ ${HOME:-} == /* && -O $HOME && $(cd -- "$HOME" && pwd -P) == "$HOME" ]] ||
    fail 'HOME must be an owned physical directory.'
  local parent="$HOME" metadata owner mode
  while :; do
    metadata=$(stat -c '%u %a' "$parent" 2>/dev/null || stat -f '%u %Lp' "$parent")
    read -r owner mode <<< "$metadata"
    [[ $mode =~ ^[0-7]+$ && ( $owner == "$EUID" || $owner == 0 ) ]] ||
      fail "Untrusted install ancestor: $parent"
    if (( (8#$mode & 0022) != 0 )); then
      (( owner == 0 && (8#$mode & 01000) != 0 )) ||
        fail "Untrusted writable install ancestor: $parent"
    fi
    [[ $parent != / ]] || break
    parent=${parent%/*}
    [[ -n $parent ]] || parent=/
  done
  private_directory "$HOME/.soulsteads"
}

# Select the new location explicitly even when running a published binary.
workspace_setup() {
  local binary=$1 arg mode_explicit=0
  local -a setup_args=()
  shift
  # The wrapper also accepts the opt-out with older published binaries,
  # which have no browser-launch option and already require manual opening.
  for arg in "$@"; do
    case "$arg" in
      --no-browser) export SOULSTEADS_NO_BROWSER=1 ;;
      --foreground|--prepare|--help|-h) mode_explicit=1; setup_args+=("$arg") ;;
      *) setup_args+=("$arg") ;;
    esac
  done
  if [[ $(uname -s) == Darwin && $mode_explicit == 0 ]]; then
    # Native macOS setup supports foreground/prepare, not systemd or launchd.
    setup_args+=(--foreground)
  fi
  set -- "${setup_args[@]}"
  for arg in "$@"; do
    case "$arg" in
      --directory|--directory=*|--help|-h) exec "$binary" workspace setup "$@" ;;
    esac
  done
  suite_directory
  private_directory "$HOME/.soulsteads/messaging"
  exec "$binary" workspace setup --directory "$HOME/.soulsteads/messaging/workspace" "$@"
}

# A truncated download must not run setup.
main() {
  (( EUID != 0 )) || fail 'Run as your normal user, not sudo.'
  if binary=$(type -P soulsteads-messaging); then
    "$binary" workspace setup --help >/dev/null 2>&1 ||
      fail 'The installed binary does not support workspace setup. Upgrade Messaging first.'
    printf 'Messaging CLI: %q\n' "$binary"
    workspace_setup "$binary" "$@"
  fi
  local platform glibc digest
  local -a hash
  case "$(uname -s):$(uname -m)" in
    Linux:x86_64) platform=linux-x86_64 ;;
    Linux:aarch64) platform=linux-aarch64 ;;
    Darwin:arm64) platform=macos-arm64 ;;
    Darwin:x86_64) platform=macos-x86_64 ;;
    *) fail 'Automatic install supports Linux x86-64/ARM64 and macOS Intel/Apple Silicon. Put a compatible Messaging release on PATH.' ;;
  esac
  if [[ $platform == linux-* ]]; then
    glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null || :)
    [[ $glibc =~ ^glibc[[:space:]]+([0-9]+)\.([0-9]+)$ ]] &&
      (( BASH_REMATCH[1] > 2 || (BASH_REMATCH[1] == 2 && BASH_REMATCH[2] >= 39) )) ||
      fail 'The Linux release requires glibc 2.39 or newer.'
    hash=(sha256sum)
  else
    # macOS ships shasum, not the GNU sha256sum utility.
    hash=(shasum -a 256)
  fi
  for command in curl tar "${hash[0]}"; do
    type -P "$command" >/dev/null || fail "Install $command first."
  done

  repo=https://github.com/soulsteads/soulsteads-agent-messaging
  fetch=(curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --max-time 180)
  latest=$("${fetch[@]}" -o /dev/null -w '%{url_effective}' "$repo/releases/latest")
  tag=${latest#"$repo/releases/tag/"}
  [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'Could not identify the latest stable release.'
  [[ $tag != v0.6.0 ]] ||
    fail 'Release v0.6.0 does not include workspace setup. No software or service was installed.'
  asset="soulsteads-agent-messaging-$tag-$platform.tar.gz"
  member="soulsteads-agent-messaging-$platform/soulsteads-messaging"
  tmp=$(mktemp -d)
  staged=
  trap '[[ -z $staged ]] || rm -f -- "$staged"; rm -rf -- "$tmp"' EXIT
  "${fetch[@]}" -o "$tmp/SHA256SUMS" "$repo/releases/download/$tag/SHA256SUMS"
  checksum=$(awk -v file="$asset" '$2==file && length($1)==64 && $1 !~ /[^0-9a-f]/ { print $1 }' "$tmp/SHA256SUMS")
  [[ $checksum =~ ^[0-9a-f]{64}$ ]] || fail "Release $tag has no unambiguous checksum for the $platform package."
  "${fetch[@]}" -o "$tmp/$asset" "$repo/releases/download/$tag/$asset"
  digest=$("${hash[@]}" "$tmp/$asset")
  [[ ${digest%%[[:space:]]*} == "$checksum" ]] ||
    fail 'The downloaded archive failed checksum verification.'
  tar -xOzf "$tmp/$asset" "$member" > "$tmp/soulsteads-messaging"
  chmod 0700 "$tmp/soulsteads-messaging"
  "$tmp/soulsteads-messaging" workspace setup --help >/dev/null 2>&1 ||
    fail "Release $tag does not support workspace setup yet. No software or service was installed."

  suite_directory
  directory="$HOME/.soulsteads/bin"
  private_directory "$directory"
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
  # The verified executable stays in the shared private bin. Never edit shell
  # startup files or replace a different launcher just to change PATH.
  printf 'Messaging CLI: %q\n' "$binary"
  case ":$PATH:" in
    *":$directory:"*) ;;
    *) printf 'To use Messaging by name in this shell: export PATH=%q:$PATH\n' "$directory" ;;
  esac
  workspace_setup "$binary" "$@"
}

# Parse the complete final invocation block before starting setup.
{
  main "$@"
}
