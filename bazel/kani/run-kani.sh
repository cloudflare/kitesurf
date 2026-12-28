#!/usr/bin/env bash
# Copyright (c) 2026 Cloudflare, Inc.
# Licensed under the Apache 2.0 license found in the LICENSE file or at:
# https://opensource.org/licenses/Apache-2.0

set -euo pipefail

driver=""
src=""
edition="2024"
expect_fail="0"
expect_output=""
concrete_playback="0"
extra_args=()

while (($# > 0)); do
  case "$1" in
    --driver) driver=$2; shift 2 ;;
    --src) src=$2; shift 2 ;;
    --edition) edition=$2; shift 2 ;;
    --expect-fail) expect_fail=$2; shift 2 ;;
    --expect-output) expect_output=$2; shift 2 ;;
    --harness) extra_args+=(--harness "$2"); shift 2 ;;
    --concrete-playback) concrete_playback="1"; shift ;;
    --kani-arg) extra_args+=("$2"); shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

# Resolve symlinks so kani-driver finds bin/, lib/, library/, and toolchain/ next to current_exe.
# Prepending its bin directory puts goto-cc, goto-instrument, cbmc, and kissat on PATH.
driver_abs=$(readlink -f "$driver")
kani_bin=$(dirname "$driver_abs")
export PATH="$kani_bin:$PATH"
export RUSTFLAGS="--edition=${edition}${RUSTFLAGS:+ $RUSTFLAGS}"

if [ "$concrete_playback" = "1" ]; then
  extra_args+=(-Z concrete-playback --concrete-playback=print)
fi

work_dir="${TEST_TMPDIR:-$(mktemp -d)}/kani-work"
target_dir="$work_dir/target"
mkdir -p "$target_dir"

mem_kb=$(awk '/MemTotal/{print $2}' /proc/meminfo 2>/dev/null || echo unknown)
echo "KANI_ENV host=$(hostname) mem_kb=${mem_kb} gcc=$(command -v gcc || echo none) cc=$(command -v cc || echo none) time=$(command -v /usr/bin/time || echo none)"

start_ms=$(date +%s%3N 2>/dev/null || echo 0)
set +e
if [ -x /usr/bin/time ]; then
  /usr/bin/time -f 'KANI_RESOURCE wall=%es user=%Us sys=%Ss maxrss_kb=%M' \
    -o "$work_dir/time.log" \
    "$driver_abs" "$src" --target-dir "$target_dir" "${extra_args[@]}" \
    >"$work_dir/kani.log" 2>&1
  status=$?
else
  "$driver_abs" "$src" --target-dir "$target_dir" "${extra_args[@]}" \
    >"$work_dir/kani.log" 2>&1
  status=$?
fi
set -e
end_ms=$(date +%s%3N 2>/dev/null || echo 0)

cat "$work_dir/kani.log"
if [ -f "$work_dir/time.log" ]; then
  cat "$work_dir/time.log"
fi
echo "KANI_SUMMARY exit=${status} wall_ms=$((end_ms - start_ms))"

# Kani exits 1 for both a failed proof and a compiler or tool error, so require explicit markers.
# This ensures an expected-failure test only passes when CBMC actually rejects the harness.
if [ "$expect_fail" = "1" ]; then
  if [ "$status" -eq 0 ]; then
    echo "ERROR: expected Kani failure, but Kani exited 0" >&2
    exit 1
  fi
  if ! grep -Fq "VERIFICATION:- FAILED" "$work_dir/kani.log"; then
    echo "ERROR: Kani exited ${status} without 'VERIFICATION:- FAILED'" >&2
    exit 1
  fi
else
  if [ "$status" -ne 0 ]; then
    echo "ERROR: expected Kani success, but Kani exited ${status}" >&2
    exit 1
  fi
  if ! grep -Fq "VERIFICATION:- SUCCESSFUL" "$work_dir/kani.log"; then
    echo "ERROR: Kani exited 0 without 'VERIFICATION:- SUCCESSFUL'" >&2
    exit 1
  fi
fi

if [ -n "$expect_output" ] && ! grep -Fq "$expect_output" "$work_dir/kani.log"; then
  echo "ERROR: Kani output missing expected substring: ${expect_output}" >&2
  exit 1
fi
