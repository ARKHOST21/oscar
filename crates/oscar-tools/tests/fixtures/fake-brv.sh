#!/bin/sh
# A stand-in for ByteRover's `brv`: logs its arguments and working directory
# to $BRV_FAKE_LOG and answers with canned text. Used by the tests only.
log="${BRV_FAKE_LOG:-/dev/null}"
printf '%s|%s\n' "$(pwd)" "$*" >> "$log"
case "$1" in
  query) echo "Deploys go to web-1 through the release pipeline (decided 2026-10)." ;;
  curate) echo "Curated 1 item." ;;
  status) echo "brv 1.4.0, 12 nodes, cloud sync off" ;;
  fail) echo "something broke" >&2; exit 3 ;;
  *) echo "unknown command" >&2; exit 2 ;;
esac
