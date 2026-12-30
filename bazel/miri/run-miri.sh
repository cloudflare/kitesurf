#!/usr/bin/env bash
# Copyright (c) 2026 Cloudflare, Inc.
# Licensed under the Apache 2.0 license found in the LICENSE file or at:
# https://opensource.org/licenses/Apache-2.0

set -euo pipefail

cargo_bin=""
miri_bin=""
sysroot_dir=""
src=""
wind_cargo_toml=""
wind_lockfile=""
wind_vendor_marker=""
regress_cargo_toml=""
talc_cargo_toml=""
boa_cases=""
cargo_features=""
target="x86_64-unknown-linux-gnu"
edition="2024"
expect_fail="0"
expect_output=""
timeout_s="240"
miri_flags=()
test_args=()
extra_srcs=()
wind_stub=""

while (($# > 0)); do
  case "$1" in
    --cargo) cargo_bin=$2; shift 2 ;;
    --miri) miri_bin=$2; shift 2 ;;
    --sysroot) sysroot_dir=$2; shift 2 ;;
    --src) src=$2; shift 2 ;;
    --wind-cargo-toml) wind_cargo_toml=$2; shift 2 ;;
    --wind-lockfile) wind_lockfile=$2; shift 2 ;;
    --wind-vendor-marker) wind_vendor_marker=$2; shift 2 ;;
    --regress-cargo-toml) regress_cargo_toml=$2; shift 2 ;;
    --talc-cargo-toml) talc_cargo_toml=$2; shift 2 ;;
    --boa-cases) boa_cases=$2; shift 2 ;;
    --cargo-features) cargo_features=$2; shift 2 ;;
    --target) target=$2; shift 2 ;;
    --edition) edition=$2; shift 2 ;;
    --expect-fail) expect_fail=$2; shift 2 ;;
    --expect-output) expect_output=$2; shift 2 ;;
    --miri-flag) miri_flags+=("$2"); shift 2 ;;
    --test-arg) test_args+=("$2"); shift 2 ;;
    --timeout) timeout_s=$2; shift 2 ;;
    --extra-src) extra_srcs+=("$2"); shift 2 ;;
    --wind-stub) wind_stub=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

cargo_abs=$(readlink -f "$cargo_bin")
miri_abs=$(readlink -f "$miri_bin")
toolchain_bin=$(dirname "$cargo_abs")
sysroot_abs=$(readlink -f "$sysroot_dir")

work_dir="${TEST_TMPDIR:-$(mktemp -d)}/miri-work"
crate_dir="$work_dir/crate"
target_dir="$work_dir/target"
mkdir -p "$crate_dir/src" "$target_dir" "$work_dir/cargo-home" "$work_dir/home" "$work_dir/cache" "$work_dir/tmp"

if [ -n "$wind_cargo_toml" ]; then
  wind_src_dir=$(dirname "$(readlink -f "$wind_cargo_toml")")
  wind_lock_abs=$(readlink -f "$wind_lockfile")
  wind_vendor_dir=$(dirname "$(readlink -f "$wind_vendor_marker")")
  regress_dir=$(dirname "$(readlink -f "$regress_cargo_toml")")
  boa_abs=$(readlink -f "$boa_cases")
  ws_dir="$work_dir/ws"
  mkdir -p "$ws_dir/packages/wind" "$ws_dir/scripts/hotpath"
  cp -RL "$wind_src_dir/Cargo.toml" "$ws_dir/packages/wind/Cargo.toml"
  cp -RL "$wind_src_dir/src" "$ws_dir/packages/wind/src"
  cp -L "$boa_abs" "$ws_dir/scripts/hotpath/boa-cases.mjs"
  cp -L "$wind_lock_abs" "$ws_dir/Cargo.lock"
  chmod -R u+w "$ws_dir"
  cat >"$ws_dir/Cargo.toml" <<EOF
[workspace]
resolver = "2"
members = ["packages/wind"]

[workspace.lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ["cfg(hotpath_wasm)"] }

[workspace.lints.clippy]
mod_module_files = "warn"

[patch.crates-io]
regress = { path = "${regress_dir}" }
EOF
  cat >"$work_dir/cargo-home/config.toml" <<EOF
[net]
offline = true

[source.crates-io]
replace-with = "vendored"

[source.vendored]
directory = "${wind_vendor_dir}"
EOF
  # Cargo normalizes single-member lockfile version qualifiers offline, so skip --locked.
  # The SHA-256-pinned vendored tree still constrains every crate to its exact version.
  manifest_path="$ws_dir/packages/wind/Cargo.toml"
  extra_cargo_args=(--no-default-features)
  if [ -n "$cargo_features" ]; then
    extra_cargo_args+=(--features "$cargo_features")
  fi
elif [ -n "$talc_cargo_toml" ]; then
  talc_src_dir=$(dirname "$(readlink -f "$talc_cargo_toml")")
  talc_dir="$work_dir/talc"
  cp -RL "$talc_src_dir" "$talc_dir"
  chmod -R u+w "$talc_dir"
  # Strip optional lock_api/allocator-api2 deps and doc-test-only spin for offline Miri.
  # Core depends on talc with default-features = false, and none of those modules have tests.
  awk '
    /^\[/ {
      skip = ($0 ~ /^\[(dev-)?dependencies(\.|$)/) || ($0 ~ /^\[features\]/)
    }
    !skip { print }
  ' "$talc_src_dir/Cargo.toml" >"$talc_dir/Cargo.toml"
  cat >>"$talc_dir/Cargo.toml" <<'EOF'

[features]
counters = []
fuzzing = []
nightly_api = []
EOF
  cat >"$work_dir/cargo-home/config.toml" <<'EOF'
[net]
offline = true
EOF
  if [ -n "$src" ]; then
    src_abs=$(readlink -f "$src")
    cp "$src_abs" "$crate_dir/src/lib.rs"
    for extra in "${extra_srcs[@]}"; do
      extra_abs=$(readlink -f "$extra")
      cp "$extra_abs" "$crate_dir/src/$(basename "$extra_abs")"
    done
    if [ -n "$wind_stub" ]; then
      wind_stub_dir="$work_dir/wind_stub"
      mkdir -p "$wind_stub_dir/src"
      cp "$(readlink -f "$wind_stub")" "$wind_stub_dir/src/lib.rs"
      cat >"$wind_stub_dir/Cargo.toml" <<'EOF'
[package]
name = "wind"
version = "0.0.0"
edition = "2021"

[lib]
path = "src/lib.rs"
EOF
    fi
    feat_list=""
    if [ -n "$cargo_features" ]; then
      feat_list=$(printf '%s' "$cargo_features" | awk -F, '{
        for (i = 1; i <= NF; i++) printf "%s\"%s\"", (i > 1 ? ", " : ""), $i
      }')
    fi
    cat >"$crate_dir/Cargo.toml" <<EOF
[package]
name = "miri_talc_test_crate"
version = "0.0.0"
edition = "${edition}"

[lib]
path = "src/lib.rs"

[dependencies]
talc = { path = "${talc_dir}", default-features = false, features = [${feat_list}] }
EOF
    if [ -n "$wind_stub" ]; then
      printf 'wind = { path = "%s" }\n' "$wind_stub_dir" >>"$crate_dir/Cargo.toml"
    fi
    manifest_path="$crate_dir/Cargo.toml"
    extra_cargo_args=()
  else
    manifest_path="$talc_dir/Cargo.toml"
    extra_cargo_args=(--no-default-features)
    if [ -n "$cargo_features" ]; then
      extra_cargo_args+=(--features "$cargo_features")
    fi
  fi
else
  src_abs=$(readlink -f "$src")
  cp "$src_abs" "$crate_dir/src/lib.rs"
  cat >"$crate_dir/Cargo.toml" <<EOF
[package]
name = "miri_test_crate"
version = "0.0.0"
edition = "${edition}"

[lib]
path = "src/lib.rs"
EOF
  cat >"$work_dir/cargo-home/config.toml" <<EOF
[net]
offline = true
EOF
  manifest_path="$crate_dir/Cargo.toml"
  extra_cargo_args=()
fi

export PATH="$toolchain_bin:/usr/local/bin:/usr/bin:/bin"
export HOME="$work_dir/home"
export XDG_CACHE_HOME="$work_dir/cache"
export TMPDIR="$work_dir/tmp"
export CARGO_HOME="$work_dir/cargo-home"
export CARGO="$cargo_abs"
export MIRI="$miri_abs"
export MIRI_SYSROOT="$sysroot_abs"
unset RUSTUP_TOOLCHAIN RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER RUSTC RUSTFLAGS MIRIFLAGS

if ((${#miri_flags[@]} > 0)); then
  export MIRIFLAGS="${miri_flags[*]}"
fi

mem_kb=$(awk '/MemTotal/{print $2}' /proc/meminfo 2>/dev/null || echo unknown)
echo "MIRI_ENV host=$(hostname) target=${target} mem_kb=${mem_kb} miriflags=${MIRIFLAGS:-<default>}"

# Remote executors omit /usr/bin/time while shipping cc; measure wall time and maxrss via wait4.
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
    fprintf(f, "MIRI_RESOURCE wall=%.3fs user=%.3fs sys=%.3fs maxrss_kb=%ld\n", w, u, s, ru.ru_maxrss);
    fclose(f);
  }
  return WIFEXITED(st) ? WEXITSTATUS(st) : 128;
}
C
cc -O2 "$work_dir/rusage.c" -o "$work_dir/rusage"

cmd=(
  "$cargo_abs" miri test
  --manifest-path "$manifest_path"
  --target-dir "$target_dir"
  --offline
  --target "$target"
  --lib
  "${extra_cargo_args[@]}"
)
if ((${#test_args[@]} > 0)); then
  cmd+=(-- "${test_args[@]}")
fi

# Tee Miri output live and bound it with timeout so a hung test still leaves a complete log.
# PIPESTATUS keeps Miri's own exit status separate from tee's success.
timeout_bin=$(command -v timeout)
set +e
"$work_dir/rusage" "$work_dir/time.log" \
  "$timeout_bin" "$timeout_s" \
  "${cmd[@]}" \
  2>&1 | tee "$work_dir/miri.log"
status=${PIPESTATUS[0]}
set -e

if [ -f "$work_dir/time.log" ]; then
  cat "$work_dir/time.log"
fi
echo "MIRI_SUMMARY exit=${status}"

# Miri exits non-zero for both UB and compile errors, so require explicit UB or test markers.
# Rejecting "0 passed;" also prevents a mistyped test filter from passing without running tests.
if [ "$expect_fail" = "1" ]; then
  if [ "$status" -eq 0 ]; then
    echo "ERROR: expected Miri failure, but Miri exited 0" >&2
    exit 1
  fi
  if ! grep -Fq "Undefined Behavior:" "$work_dir/miri.log"; then
    echo "ERROR: Miri exited ${status} without 'Undefined Behavior:'" >&2
    exit 1
  fi
else
  if [ "$status" -ne 0 ]; then
    echo "ERROR: expected Miri success, but Miri exited ${status}" >&2
    exit 1
  fi
  if ! grep -Fq "test result: ok." "$work_dir/miri.log"; then
    echo "ERROR: Miri exited 0 without 'test result: ok.'" >&2
    exit 1
  fi
  if grep -Fq "test result: ok. 0 passed;" "$work_dir/miri.log"; then
    echo "ERROR: Miri ran 0 tests; check test_args filter" >&2
    exit 1
  fi
fi

if [ -n "$expect_output" ] && ! grep -Fq "$expect_output" "$work_dir/miri.log"; then
  echo "ERROR: Miri output missing expected substring: ${expect_output}" >&2
  exit 1
fi
