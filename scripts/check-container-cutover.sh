#!/bin/sh
# Presence-only validation of standard connector environment bindings.
# Do not trace secret reads, even when invoked with sh -x.
set +x
set -eu

usage() {
    printf '%s\n' 'Usage: check-container-cutover.sh telegram|slack|discord|matrix|mattermost [...]' >&2
    exit 2
}

[ "$#" -gt 0 ] || usage
for provider in "$@"; do
    case "$provider" in
        telegram|slack|discord|matrix|mattermost) ;;
        *) usage ;;
    esac
done

failed=0
check() {
    case "$2" in
        *[![:space:]]*) ;;
        *) printf '%s: missing environment variable %s\n' "$1" "$3" >&2; failed=1 ;;
    esac
}

for provider in "$@"; do
    case "$provider" in
        telegram) check "$provider" "${TELEGRAM_BOT_TOKEN-}" TELEGRAM_BOT_TOKEN ;;
        slack)
            check "$provider" "${SLACK_BOT_TOKEN-}" SLACK_BOT_TOKEN
            check "$provider" "${SLACK_APP_TOKEN-}" SLACK_APP_TOKEN
            ;;
        discord) check "$provider" "${DISCORD_BOT_TOKEN-}" DISCORD_BOT_TOKEN ;;
        matrix) check "$provider" "${MATRIX_ACCESS_TOKEN-}" MATRIX_ACCESS_TOKEN ;;
        mattermost) check "$provider" "${MATTERMOST_TOKEN-}" MATTERMOST_TOKEN ;;
    esac
done
[ "$failed" -eq 0 ] || exit 1
printf '%s\n' 'Required environment variables are present; credentials were not authenticated.'
