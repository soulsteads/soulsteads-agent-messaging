#!/usr/bin/env bash
set -euo pipefail
case "${1:-}" in
  linux-x86_64)
    archive=soulsteads-agent-messaging-linux-x86_64.tar.gz
    manifest=SHA256SUMS
    label='Licensed default Linux binary (x86_64)'
    shopt -s nullglob
    packages=(soulsteads-agent-messaging_*_amd64.deb)
    [[ ${#packages[@]} -eq 1 ]]
    [[ "${packages[0]}" =~ ^soulsteads-agent-messaging_[0-9][a-zA-Z0-9.+~_-]*_amd64\.deb$ ]]
    files=("$archive" "${packages[0]}" "$manifest")
    ;;
  macos-arm64|macos-x86_64)
    archive="soulsteads-agent-messaging-$1.tar.gz"
    manifest="SHA256SUMS-$1"
    label="Licensed default macOS binary (${1#macos-})"
    files=("$archive" "$manifest")
    ;;
  *) echo 'Unsupported release asset set' >&2; exit 2 ;;
esac
shopt -s dotglob nullglob
entries=(*)
if [[ ${#entries[@]} -ne ${#files[@]} ]]; then
  echo 'Unexpected files in release asset bundle.' >&2
  exit 1
fi
for file in "${files[@]}"; do
  if [[ ! -f "$file" || -L "$file" ]]; then
    printf 'Expected a regular, non-symlink release asset: %s\n' "$file" >&2
    exit 1
  fi
done
# Compare the complete manifest without opening paths named by it.
if ! sha256sum -- "${files[@]:0:${#files[@]}-1}" | cmp -s -- "$manifest" -; then
  echo 'The manifest must contain exactly the matching checksums for the release payloads.' >&2
  exit 1
fi
[[ "$RELEASE_ID" =~ ^[0-9]+$ ]]
release=$(gh api "repos/$GITHUB_REPOSITORY/releases/$RELEASE_ID")
jq -e --arg tag "$RELEASE_TAG" '.tag_name == $tag and .draft == false' <<< "$release" > /dev/null
if jq -e '.immutable == true' <<< "$release" > /dev/null; then
  echo 'This release is immutable; GitHub requires assets to be attached before publication.' >&2
  exit 1
fi

# Confirm the tag has not moved since the event. Annotated tags have a peeled ref.
ref="refs/tags/$RELEASE_TAG"
refs=$(git ls-remote "https://github.com/$GITHUB_REPOSITORY.git" "$ref" "$ref^{}")
object=$(awk -v ref="$ref" '$2 == ref { print $1 }' <<< "$refs")
peeled=$(awk -v ref="$ref^{}" '$2 == ref { print $1 }' <<< "$refs")
[[ "${peeled:-$object}" == "${SOURCE_SHA:-$GITHUB_SHA}" ]]

# Read from the immutable artifact handoff, and upload to the exact event release ID.
# Resume interrupted uploads only when already-present bytes are identical.
existing=$(gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/releases/$RELEASE_ID/assets?per_page=100")
for file in "${files[@]}"; do
  expected="sha256:$(sha256sum -- "$file" | cut -d ' ' -f 1)"
  prior=$(jq -c --arg name "$file" 'flatten | map(select(.name == $name))' <<< "$existing")
  if [[ "$prior" == '[]' ]]; then
    continue
  fi
  if ! jq -e --arg digest "$expected" 'length == 1 and .[0].digest == $digest and .[0].state == "uploaded"' <<< "$prior" > /dev/null; then
    printf 'Asset already exists with different or unverified bytes: %s\n' "$file" >&2
    exit 1
  fi
done
for file in "${files[@]}"; do
  if jq -e --arg name "$file" 'flatten | any(.name == $name)' <<< "$existing" > /dev/null; then
    continue
  fi
  asset_name=$(jq -rn --arg name "$file" '$name | @uri')
  asset_query="name=$asset_name"
  if [[ "$file" == "$archive" ]]; then
    asset_label=$(jq -rn --arg label "$label" '$label | @uri')
    asset_query+="&label=$asset_label"
  fi
  expected="sha256:$(sha256sum -- "$file" | cut -d ' ' -f 1)"
  curl --silent --show-error --fail-with-body --max-time 180 \
    -H "Authorization: Bearer $GH_TOKEN" -H 'Content-Type: application/octet-stream' \
    --data-binary "@$file" \
    "https://uploads.github.com/repos/$GITHUB_REPOSITORY/releases/$RELEASE_ID/assets?$asset_query" \
    | jq -e --arg name "$file" --arg digest "$expected" \
        '.name == $name and .digest == $digest and .state == "uploaded"' > /dev/null
done
