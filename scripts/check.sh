#!/usr/bin/env bash
# Format, lint and test the workspace the way this repository expects on a
# shared machine: two build jobs, no incremental cache, niced, two test
# threads, and the tests' temp folders in a folder of their own (not /tmp,
# which may be a small tmpfs). For development only; nothing ships it.
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/check.sh [options] [step...]

Steps (run in the order given; default: fmt notices clippy test):
  fmt      cargo fmt --all -- --check
  notices  scripts/notices-check.sh: every crate in the release binary is in
           THIRD_PARTY_NOTICES.md with a reviewed license
  clippy   cargo clippy --all-targets -- -D warnings
  test     cargo test --no-fail-fast

Options:
  -t, --tmp DIR      make the tests' TMPDIR under DIR (default: $OSCAR_CHECK_TMP,
                     else the system temp folder); it is removed at the end
  -p, --package P    only this crate for clippy and test (repeatable;
                     default: the whole workspace)
  -j, --jobs N       build jobs (default: $CARGO_BUILD_JOBS, else 2)
      --threads N    test threads (default: $RUST_TEST_THREADS, else 2)
      --keep         keep the TMPDIR (and the test folders left in it)
  -h, --help         this text

Anything after `--` goes to `cargo test` (e.g. `-- some_test_name`).
Test folders still in TMPDIR after the run are listed: a test that leaves
one behind should use oscar_testkit::TempDir.
EOF
}

tmp_base=${OSCAR_CHECK_TMP:-${TMPDIR:-/tmp}}
jobs=${CARGO_BUILD_JOBS:-2}
threads=${RUST_TEST_THREADS:-2}
keep=0
packages=()
steps=()
test_args=()

while [ $# -gt 0 ]; do
    case "$1" in
        -t|--tmp) tmp_base=${2:?--tmp needs a folder}; shift 2 ;;
        -p|--package) packages+=("-p" "${2:?--package needs a crate}"); shift 2 ;;
        -j|--jobs) jobs=${2:?--jobs needs a number}; shift 2 ;;
        --threads) threads=${2:?--threads needs a number}; shift 2 ;;
        --keep) keep=1; shift ;;
        -h|--help) usage; exit 0 ;;
        fmt|notices|clippy|test) steps+=("$1"); shift ;;
        --) shift; test_args=("$@"); break ;;
        *) echo "check.sh: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done
[ ${#steps[@]} -eq 0 ] && steps=(fmt notices clippy test)

cd "$(dirname "$0")/.."
command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"

scope=(--workspace)
[ ${#packages[@]} -gt 0 ] && scope=("${packages[@]}")

export CARGO_BUILD_JOBS=$jobs CARGO_INCREMENTAL=0 RUST_TEST_THREADS=$threads

mkdir -p "$tmp_base"
run_tmp=$(mktemp -d "$tmp_base/oscar-check.XXXXXX")
cleanup() {
    if [ "$keep" = 1 ]; then
        echo "check.sh: kept $run_tmp"
    else
        rm -rf "$run_tmp"
    fi
}
trap cleanup EXIT

step() {
    echo "==> $*"
    nice -n 10 "$@"
}

for s in "${steps[@]}"; do
    case "$s" in
        fmt) step cargo fmt --all -- --check ;;
        notices) step sh scripts/notices-check.sh ;;
        clippy) step cargo clippy "${scope[@]}" --all-targets -- -D warnings ;;
        test)
            args=(cargo test "${scope[@]}" --no-fail-fast)
            [ ${#test_args[@]} -gt 0 ] && args+=(-- "${test_args[@]}")
            echo "==> TMPDIR=$run_tmp ${args[*]}"
            TMPDIR=$run_tmp nice -n 10 "${args[@]}"
            left=$(find "$run_tmp" -mindepth 1 -maxdepth 1 -name 'oscar-*' | sort)
            if [ -n "$left" ]; then
                echo "check.sh: folders the tests left in TMPDIR:"
                echo "$left" | sed 's/^/  /'
            fi
            ;;
    esac
done
echo "==> all green: ${steps[*]}"
