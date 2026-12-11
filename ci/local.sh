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

# GitHub Actions sets CI=true; Hypothesis (and others) change behavior on it.
export CI=true
steps='cargo test --locked && echo "--- KYTO_IPC=tcp" && KYTO_IPC=tcp cargo test --locked --test integration'

linux() {
  docker build -q -t kyto-ci -f ci/Dockerfile ci >/dev/null
  docker run --rm -e CI \
    -v "$ROOT":/src \
    -v kyto-ci-target:/cache/target \
    -v kyto-ci-cargo:/root/.cargo/registry \
    kyto-ci bash -c "$steps"
}

macos() {
  local venv=$ROOT/target/local-ci/venv dj=$ROOT/target/local-ci/pytest-django
  local vp=$ROOT/target/local-ci/vcr-plugins mp=$ROOT/target/local-ci/mock-plugins p
  local hy=$ROOT/target/local-ci/hypothesis
  local sp=$ROOT/target/local-ci/pytest-split
  [ -x "$venv/bin/pytest" ] || { uv venv -q -p 3.13 "$venv" && uv pip install -q -p "$venv" pytest; }
  "$venv/bin/python" -c "import django" 2>/dev/null || uv pip install -q -p "$venv" django
  "$venv/bin/python" -c "import vcr" 2>/dev/null || uv pip install -q -p "$venv" vcrpy
  [ -d "$dj/pytest_django" ] || uv pip install -q --no-deps --target "$dj" pytest-django
  [ -d "$vp/pytest-recording/pytest_recording" ] \
    || uv pip install -q --no-deps --target "$vp/pytest-recording" pytest-recording
  [ -f "$vp/pytest-vcr/pytest_vcr.py" ] || uv pip install -q --no-deps --target "$vp/pytest-vcr" pytest-vcr
  [ -d "$mp/libs/time_machine" ] || uv pip install -q -p "$venv" --target "$mp/libs" responses requests-mock respx httpx time-machine freezegun
  for p in pytest-responses pytest-freezer pytest-freezegun pytest-socket; do
    [ -d "$mp/$p" ] || uv pip install -q --no-deps --target "$mp/$p" "$p"
  done
  [ -d "$hy/hypothesis" ] || uv pip install -q -p "$venv" --target "$hy" hypothesis
  [ -d "$sp/pytest_split" ] || uv pip install -q --no-deps --target "$sp" pytest-split
  CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=$ROOT/target/local-ci/macos-target \
    KYTO_TEST_PYTEST_DJANGO_DIR="$dj" KYTO_TEST_VCR_PLUGINS_DIR="$vp" \
    KYTO_TEST_MOCK_PLUGINS_DIR="$mp" KYTO_TEST_HYPOTHESIS_DIR="$hy" PATH="$venv/bin:$PATH" \
    KYTO_TEST_PYTEST_SPLIT_DIR="$sp" \
    bash -c "$steps"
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
