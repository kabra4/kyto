#!/usr/bin/env bash
# Local CI: same steps as .github/workflows/ci.yml.
#   linux  -> Docker container (ubuntu-latest job)
#   macos  -> this Mac, natively (macos-latest job)
#   windows has no local equivalent; GitHub CI still covers it after push.
# Usage: ci/local.sh [linux|macos|all]   (default: all, run in parallel)
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
WHICH=${1:-all}
LOGS=$ROOT/target/local-ci
mkdir -p "$LOGS"

steps='cargo test --locked && echo "--- KYTO_IPC=tcp" && KYTO_IPC=tcp cargo test --locked --test integration'

linux() {
  docker build -q -t kyto-ci -f ci/Dockerfile ci >/dev/null
  docker run --rm \
    -v "$ROOT":/src \
    -v kyto-ci-target:/cache/target \
    -v kyto-ci-cargo:/root/.cargo/registry \
    kyto-ci bash -c "$steps"
}

macos() {
  local venv=$ROOT/target/local-ci/venv
  [ -x "$venv/bin/pytest" ] || { uv venv -q -p 3.13 "$venv" && uv pip install -q -p "$venv" pytest; }
  CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$ROOT/target/local-ci/macos-target \
    PATH="$venv/bin:$PATH" bash -c "$steps"
}

run() { # name -> log file, prints PASS/FAIL
  if "$1" >"$LOGS/$1.log" 2>&1; then echo "PASS $1"; else echo "FAIL $1 (log: $LOGS/$1.log)"; tail -40 "$LOGS/$1.log"; return 1; fi
}

case $WHICH in
  linux|macos) run "$WHICH" ;;
  all)
    run linux & l=$!
    run macos & m=$!
    rc=0; wait $l || rc=1; wait $m || rc=1
    [ $rc = 0 ] && echo "LOCAL CI GREEN" || echo "LOCAL CI RED"
    exit $rc ;;
  *) echo "usage: $0 [linux|macos|all]"; exit 2 ;;
esac
