#!/usr/bin/env bash
# Copyright (c) 2026 Cloudflare, Inc.
# Licensed under the Apache 2.0 license found in the LICENSE file or at:
# https://opensource.org/licenses/Apache-2.0

set -euo pipefail

wrapper=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
tmp=${TEST_TMPDIR:-$(mktemp -d)}
fake="$tmp/fake_libtest"
empty="$tmp/empty_libtest"

cat >"$fake" <<'EOF'
#!/usr/bin/env bash
set -uo pipefail
orig=("$@")
tests=(a::t0 a::t1 a::t2 a::t3 a::t4 a::t5 a::t6)
ignored_tests=()
if [ -n "${IGNORED_TESTS:-}" ]; then read -r -a ignored_tests <<<"$IGNORED_TESTS"; fi
list=0; bench=0; exact=0; run_ignored=0; include_ignored=0
filters=(); skips=()
while [ "$#" -gt 0 ]; do
  a=$1; shift
  case "$a" in
    --list) list=1 ;;
    --format=*) ;;
    --format) [ "$#" -gt 0 ] && shift ;;
    --exact) exact=1 ;;
    --ignored) run_ignored=1 ;;
    --include-ignored) include_ignored=1 ;;
    --nocapture|--report-time) ;;
    --test-threads=*) ;;
    --test-threads) [ "$#" -gt 0 ] && shift ;;
    -Z) [ "$#" -gt 0 ] && shift ;;
    -Z*) ;;
    --skip=*) skips+=("${a#--skip=}") ;;
    --skip) if [ "$#" -gt 0 ]; then skips+=("$1"); shift; fi ;;
    --bench) bench=1 ;;
    --) while [ "$#" -gt 0 ]; do filters+=("$1"); shift; done ;;
    -*) ;;
    *) filters+=("$a") ;;
  esac
done
if [ -n "${FAKE_LOG:-}" ]; then
  kind=run; [ "$list" -eq 1 ] && kind=list
  printf '%s\n' "${orig[*]}" >>"$FAKE_LOG.$kind"
fi
matches() {
  local name=$1 f ok=0
  if [ "${#filters[@]}" -gt 0 ]; then
    for f in "${filters[@]}"; do
      if [ "$exact" -eq 1 ]; then
        [ "$name" = "$f" ] && ok=1
      else
        case "$name" in *"$f"*) ok=1 ;; esac
      fi
    done
    [ "$ok" -eq 1 ] || return 1
  fi
  for f in "${skips[@]}"; do
    if [ "$exact" -eq 1 ]; then
      [ "$name" = "$f" ] && return 1
    else
      case "$name" in *"$f"*) return 1 ;; esac
    fi
  done
  return 0
}
is_ignored() {
  local name=$1 t
  for t in "${ignored_tests[@]}"; do [ "$name" = "$t" ] && return 0; done
  return 1
}
if [ "$list" -eq 1 ]; then
  for t in "${tests[@]}"; do
    matches "$t" || continue
    if [ "$run_ignored" -eq 1 ] && ! is_ignored "$t"; then continue; fi
    printf '%s: test\n' "$t"
  done
  [ "$bench" -eq 0 ] || printf 'a::bench: benchmark\n'
  exit 0
fi
ran=0; failed=0
for t in "${tests[@]}"; do
  matches "$t" || continue
  if is_ignored "$t" && [ "$run_ignored" -eq 0 ] && [ "$include_ignored" -eq 0 ]; then
    printf 'test %s ... ignored\n' "$t"; ran=$((ran + 1)); continue
  fi
  if [ "$run_ignored" -eq 1 ] && ! is_ignored "$t"; then continue; fi
  ran=$((ran + 1))
  case " ${FAIL_TESTS:-} " in
    *" $t "*)
      printf 'test %s ... FAILED\n' "$t"
      failed=1
      ;;
    *) printf 'test %s ... ok\n' "$t" ;;
  esac
done
printf 'running %d tests\n' "$ran"
[ "$failed" -eq 0 ] || exit 101
EOF
chmod +x "$fake"

cat >"$empty" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "--list" ]; then exit 0; fi
exit 0
EOF
chmod +x "$empty"

fail() { echo "FAIL: $*" >&2; exit 1; }
assert_eq() { [ "$1" = "$2" ] || fail "$3: expected '$2', got '$1'"; }

run_wrapper() {
  local name=$1; shift
  local env_args=(TEST_SHARD_INDEX="$index" FAKE_LOG="$tmp/$name.log")
  [ -z "$status_file" ] || env_args+=(TEST_SHARD_STATUS_FILE="$status_file")
  rc=0
  if [ "$total" = unset ]; then
    env -u TEST_TOTAL_SHARDS "${env_args[@]}" "$wrapper" "$bin_to_run" "$@" \
      >"$tmp/$name.out" 2>"$tmp/$name.err" || rc=$?
  else
    env TEST_TOTAL_SHARDS="$total" "${env_args[@]}" "$wrapper" "$bin_to_run" "$@" \
      >"$tmp/$name.out" 2>"$tmp/$name.err" || rc=$?
  fi
}

bin_to_run=$fake
total=4
status_file=""

for i in 0 1 2 3; do
  index=$i
  status_file="$tmp/status$i"
  run_wrapper "t1-s$i"
  [ "$rc" -eq 0 ] || fail "case1 shard $i exit $rc"
  [ -f "$status_file" ] || fail "case1 shard $i missing status file"
done
expected=("a::t0 a::t4" "a::t1 a::t5" "a::t2 a::t6" "a::t3")
for i in 0 1 2 3; do
  got=$(sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t1-s$i.out" | paste -sd' ' -)
  assert_eq "$got" "${expected[$i]}" "case1 shard $i tests"
done
union=$(for i in 0 1 2 3; do sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t1-s$i.out"; done | sort)
assert_eq "$(paste -sd' ' - <<<"$union")" "a::t0 a::t1 a::t2 a::t3 a::t4 a::t5 a::t6" "case1 union"
[ "$(wc -l <<<"$union")" -eq 7 ] || fail "case1 duplicate or missing tests"

export FAIL_TESTS="a::t0 a::t3"
for i in 0 1 2 3; do
  index=$i
  status_file=""
  run_wrapper "t2-s$i"
  case $i in
    0)
      [ "$rc" -eq 101 ] || fail "case2 shard 0 exit $rc"
      grep -qxF "test a::t0 ... FAILED" "$tmp/t2-s$i.out" || fail "case2 shard 0 output" ;;
    3)
      [ "$rc" -eq 101 ] || fail "case2 shard 3 exit $rc"
      grep -qxF "test a::t3 ... FAILED" "$tmp/t2-s$i.out" || fail "case2 shard 3 output" ;;
    *) [ "$rc" -eq 0 ] || fail "case2 shard $i exit $rc" ;;
  esac
done
unset FAIL_TESTS

for i in 0 1 2 3; do
  index=$i
  status_file=""
  run_wrapper "t3a-s$i" t1 t5
  [ "$rc" -eq 0 ] || fail "case3a shard $i exit $rc"
done
assert_eq "$(sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t3a-s0.out")" "a::t1" "case3a shard 0"
assert_eq "$(sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t3a-s1.out")" "a::t5" "case3a shard 1"
for i in 2 3; do
  ! grep -q '^test .* \.\.\.' "$tmp/t3a-s$i.out" || fail "case3a shard $i ran tests"
  [ ! -e "$tmp/t3a-s$i.log.run" ] || fail "case3a shard $i invoked binary"
done

for i in 0 1 2 3; do
  index=$i
  status_file=""
  run_wrapper "t3b-s$i" a::t5
  [ "$rc" -eq 0 ] || fail "case3b shard $i exit $rc"
done
grep -qxF "test a::t5 ... ok" "$tmp/t3b-s0.out" || fail "case3b shard 0 missing a::t5"
for i in 1 2 3; do
  ! grep -q '^test .* \.\.\.' "$tmp/t3b-s$i.out" || fail "case3b shard $i ran tests"
done

for i in 0 1 2 3; do
  index=$i
  status_file=""
  run_wrapper "t4-s$i" --skip=t0
  [ "$rc" -eq 0 ] || fail "case4 shard $i exit $rc"
done
union=$(for i in 0 1 2 3; do sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t4-s$i.out"; done | sort)
assert_eq "$(paste -sd' ' - <<<"$union")" "a::t1 a::t2 a::t3 a::t4 a::t5 a::t6" "case4 union"
[ "$(wc -l <<<"$union")" -eq 6 ] || fail "case4 duplicate or missing tests"

index=0
status_file=""
run_wrapper "t5" --format=pretty -Z unstable-options --report-time --nocapture --test-threads=1
[ "$rc" -eq 0 ] || fail "case5 exit $rc"
assert_eq "$(cat "$tmp/t5.log.list")" "--list --format=terse -Z unstable-options" "case5 list args"
expected_run="--format=pretty -Z unstable-options --report-time --nocapture"
expected_run+=" --test-threads=1 --exact -- a::t0 a::t4"
assert_eq "$(cat "$tmp/t5.log.run")" "$expected_run" "case5 run args"
assert_eq "$(sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t5.out" | paste -sd' ' -)" \
  "a::t0 a::t4" "case5 shard 0 tests"

bin_to_run=$empty
index=0
status_file=""
run_wrapper "t6"
[ "$rc" -eq 1 ] || fail "case6 expected exit 1, got $rc"
grep -qF "listed 0 tests without a filter" "$tmp/t6.err" || fail "case6 error message"

index=0
status_file=""
run_wrapper "t7a" does_not_match
[ "$rc" -eq 0 ] || fail "case7a exit $rc"
grep -qF "running 0 tests" "$tmp/t7a.out" || fail "case7a output"
bin_to_run=$fake
run_wrapper "t7b" does_not_match
[ "$rc" -eq 0 ] || fail "case7b exit $rc"
grep -qF "running 0 tests" "$tmp/t7b.out" || fail "case7b output"

for mode in unset 1; do
  total=$mode
  index=0
  status_file="$tmp/status8-$mode"
  run_wrapper "t8-$mode"
  [ "$rc" -eq 0 ] || fail "case8 $mode exit $rc"
  [ -f "$status_file" ] || fail "case8 $mode missing status file"
  got=$(sed -n 's/^test \(.*\) \.\.\. ok$/\1/p' "$tmp/t8-$mode.out" | paste -sd' ' -)
  assert_eq "$got" "a::t0 a::t1 a::t2 a::t3 a::t4 a::t5 a::t6" "case8 $mode tests"
  [ ! -e "$tmp/t8-$mode.log.list" ] || fail "case8 $mode invoked --list"
  [ "$(wc -l <"$tmp/t8-$mode.log.run")" -eq 1 ] || fail "case8 $mode run calls"
done

total=4
index=0
status_file=""
run_wrapper "t9" --bench
[ "$rc" -eq 2 ] || fail "case9 expected exit 2, got $rc"
grep -qF "sharded_test.sh: unknown argument --bench; add it to bazel/rust/sharded_test.sh" \
  "$tmp/t9.err" || fail "case9 error message"
[ ! -e "$tmp/t9.log.list" ] && [ ! -e "$tmp/t9.log.run" ] || fail "case9 invoked binary"

echo "all sharded_test tests passed"
