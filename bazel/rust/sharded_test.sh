#!/usr/bin/env bash
# Copyright (c) 2026 Cloudflare, Inc.
# Licensed under the Apache 2.0 license found in the LICENSE file or at:
# https://opensource.org/licenses/Apache-2.0

# Shard a Rust libtest binary across Bazel shards by round-robin index modulo TEST_TOTAL_SHARDS.
# rules_rust 0.74 ignores TEST_SHARD_INDEX, so this wrapper implements Bazel's sharding protocol.
set -euo pipefail
die() { echo "sharded_test.sh: $*" >&2; exit 2; }
[ "$#" -ge 1 ] || die "missing test binary path"
bin=$1; shift
[ -z "${TEST_SHARD_STATUS_FILE:-}" ] || : > "$TEST_SHARD_STATUS_FILE"
total_shards=${TEST_TOTAL_SHARDS:-1}
case "$total_shards" in *[!0-9]*) die "invalid TEST_TOTAL_SHARDS=$total_shards" ;; esac
[ "$total_shards" -gt 1 ] || exec "$bin" "$@"
shard_index=${TEST_SHARD_INDEX:-0}
case "$shard_index" in *[!0-9]*) die "invalid TEST_SHARD_INDEX=$shard_index" ;; esac
[ "$shard_index" -lt "$total_shards" ] || die "TEST_SHARD_INDEX=$shard_index out of range"

list_flags=(); list_filters=(); run_flags=()
has_filter=0; after_dashdash=0
while [ "$#" -gt 0 ]; do
  arg=$1; shift
  if [ "$after_dashdash" -eq 1 ]; then list_filters+=("$arg"); has_filter=1; continue; fi
  case "$arg" in
    --) after_dashdash=1 ;;
    --skip) list_flags+=("$arg"); has_filter=1
      [ "$#" -eq 0 ] || { list_flags+=("$1"); shift; } ;;
    --skip=*) list_flags+=("$arg"); has_filter=1 ;;
    --exact) list_flags+=("$arg") ;;
    --ignored) list_flags+=("$arg"); run_flags+=("$arg"); has_filter=1 ;;
    --include-ignored) list_flags+=("$arg"); run_flags+=("$arg") ;;
    --nocapture|--report-time) run_flags+=("$arg") ;;
    -Z) list_flags+=("$arg"); run_flags+=("$arg")
      [ "$#" -eq 0 ] || { list_flags+=("$1"); run_flags+=("$1"); shift; } ;;
    -Z*) list_flags+=("$arg"); run_flags+=("$arg") ;;
    --format=pretty|--test-threads=*) run_flags+=("$arg") ;;
    -*) die "unknown argument $arg; add it to bazel/rust/sharded_test.sh" ;;
    *) list_filters+=("$arg"); has_filter=1 ;;
  esac
done
list_cmd=("$bin" --list --format=terse)
[ "${#list_flags[@]}" -eq 0 ] || list_cmd+=("${list_flags[@]}")
[ "${#list_filters[@]}" -eq 0 ] || list_cmd+=(-- "${list_filters[@]}")
list_status=0
listed=$("${list_cmd[@]}") || list_status=$?
if [ "$list_status" -ne 0 ]; then
  [ -z "$listed" ] || printf '%s\n' "$listed" >&2
  exit "$list_status"
fi
selected=(); total_listed=0
while IFS= read -r line; do
  case "$line" in
    *": test") name=${line%": test"} ;;
    *": benchmark") name=${line%": benchmark"} ;;
    *) continue ;;
  esac
  if [ $((total_listed % total_shards)) -eq "$shard_index" ]; then selected+=("$name"); fi
  total_listed=$((total_listed + 1))
done <<< "$listed"
if [ "$total_listed" -eq 0 ]; then
  if [ "$has_filter" -eq 0 ]; then
    echo "sharded_test.sh: $bin listed 0 tests without a filter" >&2
    exit 1
  fi
  echo "running 0 tests"
  echo ""
  echo "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
  exit 0
fi
if [ "${#selected[@]}" -eq 0 ]; then
  echo "running 0 tests"
  echo ""
  echo "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; $total_listed filtered out"
  exit 0
fi
run_cmd=("$bin")
[ "${#run_flags[@]}" -eq 0 ] || run_cmd+=("${run_flags[@]}")
run_cmd+=(--exact -- "${selected[@]}")
exec "${run_cmd[@]}"
