#!/bin/sh
# Notes each finished turn: the time and the session, one line each.
# Runs like any hook: on the host as you, in the workspace, with a cleared
# environment and the event as JSON on standard input (not needed here).
dir="$HOME/.local/state/oscar-word-tools"
mkdir -p "$dir"
printf '%s %s turn ended\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "${OSCAR_SESSION:-none}" >> "$dir/turns.log"
