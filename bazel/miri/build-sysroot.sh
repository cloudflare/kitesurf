#!/usr/bin/env bash
# Copyright (c) 2026 Cloudflare, Inc.
# Licensed under the Apache 2.0 license found in the LICENSE file or at:
# https://opensource.org/licenses/Apache-2.0

set -euo pipefail

cargo_bin=""
miri_bin=""
lib_cargo_toml=""
vendor_marker=""
target=""
out_dir=""

while (($# > 0)); do
  case "$1" in
    --cargo) cargo_bin=$2; shift 2 ;;
    --miri) miri_bin=$2; shift 2 ;;
    --lib-cargo-toml) lib_cargo_toml=$2; shift 2 ;;
    --vendor-marker) vendor_marker=$2; shift 2 ;;
    --target) target=$2; shift 2 ;;
    --out) out_dir=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

cargo_abs=$(readlink -f "$cargo_bin")
miri_abs=$(readlink -f "$miri_bin")
toolchain_bin=$(dirname "$cargo_abs")
lib_src_dir=$(dirname "$(readlink -f "$lib_cargo_toml")")
vendor_dir=$(dirname "$(readlink -f "$vendor_marker")")
mkdir -p "$out_dir"
out_abs=$(cd "$out_dir" && pwd)

work_dir=$(mktemp -d)
trap 'rm -rf "$work_dir"' EXIT
mkdir -p "$work_dir/cargo-home" "$work_dir/home" "$work_dir/cache" "$work_dir/tmp"

# Configure offline vendoring for stdlib crates because remote executors have no network access.
# Pointing CARGO_HOME here also isolates setup from any host configuration.
cat >"$work_dir/cargo-home/config.toml" <<EOF
[net]
offline = true

[source.crates-io]
replace-with = "vendored"

[source.vendored]
directory = "${vendor_dir}"
EOF

export PATH="$toolchain_bin:/usr/local/bin:/usr/bin:/bin"
export HOME="$work_dir/home"
export XDG_CACHE_HOME="$work_dir/cache"
export TMPDIR="$work_dir/tmp"
export CARGO_HOME="$work_dir/cargo-home"
export CARGO="$cargo_abs"
export MIRI="$miri_abs"
export MIRI_LIB_SRC="$lib_src_dir"
export MIRI_SYSROOT="$out_abs"
unset RUSTUP_TOOLCHAIN RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER RUSTC RUSTFLAGS MIRIFLAGS

"$cargo_abs" miri setup --target "$target"

# Verify libstd artifacts exist so a silent setup failure cannot publish an empty sysroot.
# Checking libcore covers both full-std and minimal target layouts produced by rustc-build-sysroot.
if ! compgen -G "$out_abs/lib/rustlib/$target/lib/libcore-*.rlib" >/dev/null; then
  echo "ERROR: Miri sysroot missing libcore for target ${target} in ${out_abs}" >&2
  exit 1
fi
