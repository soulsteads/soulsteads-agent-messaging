#!/usr/bin/env bash
set -euo pipefail
umask 077

qa=$1
plan=$2
output=$3
scratch=$4
artifact=$5
playwright=$6
node=$7
variant=$8

playwright_module=/tools/node_modules/playwright/index.mjs
fixture_env=()
case "${9:-}" in
  '') ;;
  partial-search|collapsed-search|transient-search|restored-search|late-omission-search|wrong-query|later-wrong-query|unavailable-search-readback|missing-denial|wrong-turn|\
  archive-selection-manual|archive-selection-manual-late|archive-selection-agent-match|archive-selection-blank|\
  archive-selection-inconsistent|archive-selection-mixed|archive-selection-unknown-omission|archive-selection-empty)
    playwright_module=/qa/visibility-browser.mjs
    fixture_env+=(--setenv QA_VISIBILITY_FAULT "$9")
    ;;
  *) exit 1 ;;
esac

mounts=()
case "$node" in
  /usr/*) ;;
  /home/linuxbrew/.linuxbrew/*) mounts+=(--ro-bind /home/linuxbrew/.linuxbrew /home/linuxbrew/.linuxbrew) ;;
  *) printf '%s\n' 'Use system Node or Linuxbrew Node for the sandboxed worker.' >&2; exit 1 ;;
esac
case "$QA_CHROMIUM" in
  '') [[ -n "$QA_BROWSER_CACHE" ]] || { printf '%s\n' 'Set QA_BROWSER_CACHE or QA_CHROMIUM.' >&2; exit 1; } ;;
  /usr/bin/chromium|/usr/bin/chromium-browser) ;;
  /opt/google/chrome/chrome) mounts+=(--ro-bind /opt/google/chrome /opt/google/chrome) ;;
  *) printf '%s\n' 'Use a supported system Chromium or a Playwright browser cache.' >&2; exit 1 ;;
esac
if [[ -n "$QA_BROWSER_CACHE" ]]; then
  mounts+=(--ro-bind "$QA_BROWSER_CACHE" /tools/browser-cache)
fi

exec /usr/bin/bwrap --unshare-user --unshare-net --unshare-pid --unshare-ipc \
  --die-with-parent --new-session --clearenv --dev /dev --proc /proc \
  --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
  --ro-bind /etc/fonts /etc/fonts "${mounts[@]}" \
  --ro-bind "$qa" /qa --ro-bind "$plan" /plan.md \
  --ro-bind "$artifact" /tools/messaging --ro-bind "$playwright" /tools/node_modules \
  --bind "$scratch" /tmp --bind "$output" /evidence --chdir /tmp \
  --setenv PATH /usr/bin:/bin --setenv HOME /tmp/home --setenv TMPDIR /tmp \
  --setenv XDG_CONFIG_HOME /tmp/config --setenv XDG_CACHE_HOME /tmp/cache --setenv XDG_DATA_HOME /tmp/data \
  --setenv XDG_STATE_HOME /tmp/state --setenv XDG_RUNTIME_DIR /tmp/runtime --setenv TOKIO_WORKER_THREADS 2 \
  "${fixture_env[@]}" --setenv QA_PLAYWRIGHT_MODULE "$playwright_module" \
  --setenv QA_CHROMIUM "$QA_CHROMIUM" --setenv PLAYWRIGHT_BROWSERS_PATH /tools/browser-cache \
  -- "$node" /qa/worker.mjs "$variant" /evidence
