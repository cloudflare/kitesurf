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
timeout_s="240"
extra_args=()
extern_crates=()
env_paths=()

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
    --extern-crate) extern_crates+=("$2"); shift 2 ;;
    --env-path) env_paths+=("$2"); shift 2 ;;
    --timeout) timeout_s=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

# Resolve symlinks so kani-driver finds bin/, lib/, library/, and toolchain/ next to current_exe.
# Prepending its bin directory puts goto-cc, goto-instrument, cbmc, and kissat on PATH.
driver_abs=$(readlink -f "$driver")
kani_bin=$(dirname "$driver_abs")
kani_root=$(dirname "$kani_bin")
export PATH="$kani_bin:$PATH"
export RUSTFLAGS="--edition=${edition}${RUSTFLAGS:+ $RUSTFLAGS}"

if [ "$concrete_playback" = "1" ]; then
  extra_args+=(-Z concrete-playback --concrete-playback=print)
fi

work_dir="${TEST_TMPDIR:-$(mktemp -d)}/kani-work"
target_dir="$work_dir/target"
mkdir -p "$target_dir"

for spec in "${env_paths[@]}"; do
  key=${spec%%=*}
  val=${spec#*=}
  export "$key=$(readlink -f "$val")"
done

# Compile single-file dependency stubs with kani-compiler against Kani's sysroot and std.
# Always-encode-mir ensures Kani can monomorphize generic items from these crates into CBMC.
for spec in "${extern_crates[@]}"; do
  crate_name=${spec%%=*}
  crate_src=$(readlink -f "${spec#*=}")
  crate_rlib="$target_dir/lib${crate_name}.rlib"
  RUSTC_BOOTSTRAP=1 "$kani_bin/kani-compiler" \
    --edition="${edition}" \
    --crate-type=rlib \
    --crate-name="$crate_name" \
    --sysroot="$kani_root" \
    -L "$kani_root/lib" \
    --extern force:kani \
    --extern "noprelude,nounused:std=$kani_root/lib/libstd.rlib" \
    -C overflow-checks=on \
    -Z unstable-options \
    -Z always-encode-mir \
    -Z next-solver=coherence \
    --cfg=kani \
    -Z crate-attr='feature(register_tool)' \
    -Z crate-attr='register_tool(kanitool)' \
    --force-warn unstable_features \
    -o "$crate_rlib" \
    "$crate_src"
  export RUSTFLAGS="$RUSTFLAGS --extern ${crate_name}=${crate_rlib}"
done

mem_kb=$(awk '/MemTotal/{print $2}' /proc/meminfo 2>/dev/null || echo unknown)
echo "KANI_ENV host=$(hostname) mem_kb=${mem_kb} gcc=$(command -v gcc || echo none) cc=$(command -v cc || echo none)"

# Remote executors omit /usr/bin/time while shipping cc for goto-cc; measure wait4 rusage here.
# Linux ru_maxrss records the largest single process in the child tree, not the sum across them.
cat >"$work_dir/rusage.c" <<'C'
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
int main(int argc, char **argv) {
  if (argc < 3) return 2;
  struct timespec t0, t1;
  clock_gettime(CLOCK_MONOTONIC, &t0);
  pid_t pid = fork();
  if (pid == 0) { execv(argv[2], &argv[2]); _exit(127); }
  int st = 0; struct rusage ru;
  if (wait4(pid, &st, 0, &ru) < 0) return 127;
  clock_gettime(CLOCK_MONOTONIC, &t1);
  FILE *f = fopen(argv[1], "w");
  if (f) {
    double w = (t1.tv_sec - t0.tv_sec) + (t1.tv_nsec - t0.tv_nsec) / 1e9;
    double u = ru.ru_utime.tv_sec + ru.ru_utime.tv_usec / 1e6;
    double s = ru.ru_stime.tv_sec + ru.ru_stime.tv_usec / 1e6;
    fprintf(f, "KANI_RESOURCE wall=%.3fs user=%.3fs sys=%.3fs maxrss_kb=%ld\n", w, u, s, ru.ru_maxrss);
    fclose(f);
  }
  return WIFEXITED(st) ? WEXITSTATUS(st) : 128;
}
C
cc -O2 "$work_dir/rusage.c" -o "$work_dir/rusage"

# Tee Kani output live and bound it with timeout so a hung symbolic loop still leaves a complete log.
# PIPESTATUS keeps Kani's own exit status separate from tee's success.
timeout_bin=$(command -v timeout)
set +e
"$work_dir/rusage" "$work_dir/time.log" \
  "$timeout_bin" "$timeout_s" \
  "$driver_abs" "$src" --target-dir "$target_dir" "${extra_args[@]}" \
  2>&1 | tee "$work_dir/kani.log"
status=${PIPESTATUS[0]}
set -e

if [ -f "$work_dir/time.log" ]; then
  cat "$work_dir/time.log"
fi
echo "KANI_SUMMARY exit=${status}"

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
