#!/usr/bin/env bash
# checks.sh format FILES... | check | test | measure, started in the worktree of a task with
# ORCH_FILES (changed files, one per line) and ORCH_BASE (branch it started from) set.
set -uo pipefail
step=$1; shift
top=$(git rev-parse --show-toplevel) && cd "$top" || exit 2
zoo=${WIND_WORK:-$HOME/.cache/kitesurf-wind}
[[ "$top" == "$zoo"/* ]] || { echo "error: this config is for Wind, in worktrees below $zoo"; exit 2; }

if [ "$step" = format ]; then
  other=()
  for file in "$@"; do
    case "$file" in
      *.rs)
        # rustfmt breaks lines differently per edition, and packages/wind has another one than
        # packages/core, so a fixed edition would undo what CI asks for.
        dir=$file; until [ "$dir" = . ] || [ -f "$dir/BUILD.bazel" ]; do dir=$(dirname "$dir"); done
        edition=$(grep -oE 'edition = "[0-9]+"' "$dir/BUILD.bazel" | grep -oE '[0-9]+' | head -1)
        rustfmt --edition "${edition:-2021}" --config-path rustfmt.toml --config skip_children=true "$file" || exit 1 ;;
      *.cjs|*.cts|*.js|*.jsx|*.mjs|*.mts|*.ts|*.tsx|*.css|*.html|*.json|*.jsonc|*.md|*.mdx|*.toml|*.yaml|*.yml) other+=("$file") ;;
    esac
  done
  [ ${#other[@]} = 0 ] && exit 0
  exec "$HOME/.cache/orch-tools/node_modules/.bin/oxfmt" --config .oxfmtrc.json --disable-nested-config --no-error-on-unmatched-pattern --write "${other[@]}"
fi

changed() { grep -qE "$1" <<<"${ORCH_FILES:-}"; }
nothing() { echo "$step: $1"; exit 0; }
# The lockfile has the dependencies of every Rust workspace. Without it Bazel asks cargo for them
# again, which takes minutes. Progress lines are left out: "thiserror" in them reads as an error.
bz() {
  local command=$1; shift
  bazel --host_jvm_args=-XX:ActiveProcessorCount=6 --host_jvm_args=-Xmx1280m "$command" \
    --config=bazelflare --jobs=64 --lockfile_mode=error --noshow_progress "$@" 8>&-
}
# "bazel run" analyzes for another platform and throws away what the tests need next, so a tool
# is built like everything else and its launcher is started from here.
tool() {
  local name=$1; shift
  bz build --remote_download_outputs=toplevel "//scripts:$name" &&
    BUILD_WORKSPACE_DIRECTORY=$PWD BAZEL_BINDIR=. "bazel-bin/scripts/${name}_/$name" "$@" 8>&-
}
tests() { bz test --remote_download_minimal --keep_going --test_output=errors "$@"; }
login() {
  cloudflared access token -app=https://bazelflare.kitesurf.workers.dev >/dev/null 2>&1 && return
  echo "error: no login for Bazelflare; run: cloudflared access login https://bazelflare.kitesurf.workers.dev"; exit 3
}
free_memory() {
  [ "$(awk '/MemAvailable/ { print int($2 / 1048576) }' /proc/meminfo)" -ge 3 ] || bazel shutdown >/dev/null 2>&1
}
# The worktree as a commit, uncommitted edits included. The same content always gets the same
# hash, so an engine that was built for the step "test" is found again by "measure".
snapshot() (
  [ -n "$(git status --porcelain)" ] || { git rev-parse HEAD; exit; }
  GIT_INDEX_FILE=$(mktemp) && cp "$(git rev-parse --path-format=absolute --git-path index)" "$GIT_INDEX_FILE" || exit 2
  export GIT_INDEX_FILE GIT_AUTHOR_DATE="@0 +0000" GIT_COMMITTER_DATE="@0 +0000"
  git add -A && git commit-tree "$(git write-tree)" -p HEAD -m check; status=$?
  rm -f "$GIT_INDEX_FILE"; exit $status
)
# Loading Bazel takes minutes in a new worktree, so checks run in a few shared ones that stay
# loaded. The state of the task, uncommitted edits included, is checked out there.
enter_lane() {
  local line=$1 places=$2 lanes=$zoo/lanes n said=-1 start=$SECONDS commit
  # Without a line to stand in, whoever asks at the right moment gets the place: one check waited
  # for 13 minutes while others that came later went ahead.
  echo "in line for a loaded worktree"; exec 6>"$lanes/$line-line.lock"; flock 6
  until for n in $places; do exec 8>"$lanes/check-$n.lock"; flock -n 8 && break; exec 8>&-; false; done; do
    [ $(((SECONDS - start) / 15)) = $said ] || { said=$(((SECONDS - start) / 15)); echo "waiting for a loaded worktree ($((SECONDS - start))s)"; }
    sleep 0.5
  done
  exec 6>&-
  commit=$(snapshot) || exit 2
  cd "$lanes/check-$n" && git -c core.hooksPath=/dev/null checkout -qf --detach "$commit" && git clean -qfd || exit 2
  # Clippy of all five variants of packages/wind takes over a minute. This one covers the two that
  # find nearly everything, and the step "test" runs the full one.
  printf '\nload("@rules_rust//rust:defs.bzl", "rust_clippy_test")\nrust_clippy_test(name = "clippy_quick_test", size = "large", targets = ["wind", "wind_test"])\n' >>packages/wind/BUILD.bazel
  echo "in lanes/check-$n after $((SECONDS - start))s"
}
[ -n "${ORCH_FILES:-}" ] || nothing "no changed files"

case "$step" in
check)
  targets=()
  changed '^packages/wind/' && targets+=(//packages/wind:{clippy_quick_test,fmt_test,comments_test,nesting_test})
  changed '^packages/wind-bench/.*\.rs$' && targets+=(//packages/wind-bench:{clippy_test,fmt_test,comments_test,nesting_test})
  changed '^packages/core/.*\.rs$' && targets+=(//packages/core:{fmt_test,comments_test,nesting_test})
  # A check of one minute waited five behind tests that run for four to eleven, so tests
  # stand in a line of their own and never take place 1 or 4.
  login; enter_lane check "4 1 2 3"; trap free_memory EXIT
  [ ${#targets[@]} = 0 ] || tests "${targets[@]}" || exit 1
  # Rules with types resolve imports between packages through node_modules, which only an
  # install creates and a new worktree does not have.
  if changed '\.(cjs|cts|js|jsx|mjs|mts|ts|tsx)$'; then
    cmp -s pnpm-lock.yaml node_modules/.installed || { CI=1 pnpm install --frozen-lockfile --prefer-offline 8>&- && cp pnpm-lock.yaml node_modules/.installed; } || exit 1
    tool lint lint:js || exit 1
  fi
  tool workspace_checks || exit 1 ;;
test)
  targets=()
  if changed '^packages/wind/'; then
    # //:rust_lint leaves packages/wind out. packages/core is the only code that compiles against
    # it, so a change of its API shows up nowhere else.
    targets+=(//packages/wind:clippy_test //packages/core:clippy_test //packages/wind:wind_test)
  fi
  # Clippy of packages/core takes eight minutes and kept the three places from short checks, so it
  # runs once before landing. The build for the measurement finds compile errors earlier.
  grep -qE '\.(rs|patch)$|Cargo|clippy|rustfmt' < <(grep -vE '^packages/wind(-bench)?/' <<<"$ORCH_FILES") && targets+=(//:rust_lint)
  grep -qvE '\.(rs|md)$' <<<"$ORCH_FILES" && targets+=(//:check)
  changed '^packages/(core|renderer-core)/|^scripts/patches/' && targets+=(//packages/core:host_tests)
  changed '^packages/(engine|page-script|dom-shim|page-renderer|worker-script|script-gate)/' && targets+=(//packages/engine:vitest)
  e2e='s#^packages/engine/test/e2e/(.*)\.e2e\.test\.ts$#//packages/engine/test/e2e:\1#p'
  targets+=($(sed -nE "$e2e" <<<"$ORCH_FILES"))
  login
  # Measurements run one at a time and tests do not, so the engines for the measurement are
  # built here and other tasks do not have to wait for them.
  build=0
  if changed '^packages/(wind/src|core/src/(swap_alloc|small_alloc|talc_heap))'; then bash "$0" engines & build=$!; fi
  status=0
  if [ ${#targets[@]} != 0 ]; then enter_lane test "2 3 4"; 
    tests "${targets[@]}" || status=1; free_memory; exec 8>&-
  fi
  [ $build = 0 ] || wait $build || status=1
  exit $status ;;
engines|measure)
  changed '^packages/(wind/src|core/src/(swap_alloc|small_alloc|talc_heap))' || nothing "no benchmark covers these files"
  login
  old=$(git merge-base "$ORCH_BASE" HEAD) new=$(snapshot) || exit 2
  # Engines are kept by name, and one from before a change of the harness is not comparable with
  # one from after it. The recipe is build.sh without the choice of the worktree.
  harness=$(cat "$zoo"/zoo/harness/{lib.rs,BUILD.bazel} "$zoo/zoo/recipe-307f.sh" | sha1sum | cut -c1-4)
  a=wind-$harness-${old:0:9} b=wind-$harness-${new:0:9} log=orch-$(basename "$top")
  bash "$zoo/zoo/build.sh" "$a" "$old" & pid=$!
  bash "$zoo/zoo/build.sh" "$b" "$new"; status=$?
  wait $pid && [ $status = 0 ] || { echo "error: the benchmark engine does not build"; exit 1; }
  [ "$step" = engines ] && exit 0
  # Every program runs on a remote machine of its own, where both engines take turns, so two
  # measurements at once do not disturb each other. Here each needs a worktree of its own.
  until for run in place-3 place-4 base weak; do exec 7>"$zoo/lanes/measure-$run.lock"; flock -n 7 && flock -n "$zoo/run-$run.lock" true && break; exec 7>&-; false; done; do sleep 1; done
  echo "in measure place $run after ${SECONDS}s, builds included"
  # The two largest heaps are left out of jsq because they run long, but memory changes are judged by them.
  kernels=octane,builtins,jsq
  changed '^packages/(core/src/(swap_alloc|small_alloc|talc_heap)|wind/src/(heap|gc))' && kernels+=,js_typescript_octane,js_threejs
  changed '^packages/wind/src/builtins/(function|install|generator)' && kernels+=,n_newfunction
  # With WIND_KERNELS only the named programs run, so there is time for 24 pairs, and close rows
  # are shown as well: they decide whether an idea is worth a full version.
  pairs=8 rows='[0178]/8'
  [ -z "${WIND_KERNELS:-}" ] || { kernels=$WIND_KERNELS pairs=24 rows='/24' log+=-quick; }
  bash "$zoo/zoo/ab.sh" "$log" $pairs "$kernels" "$a,$b" "$run" >"$zoo/$log.out" 2>&1 7>&-; status=$?
  exec 7>&-
  if [ $status != 0 ]; then echo "error: the benchmark run failed, see $zoo/$log.log"; tail -3 "$zoo/$log.out"; exit $status; fi
  echo "$a is the base, $b the change. $pairs pairs per row; of 8 pairs, rows with 2 to 6 wins are left out."
  grep -E "^(score|JetStream|ns)|geometric|$rows|^FAILED|^ERROR|^exit" "$zoo/$log.out" | cut -c1-100
  python3 "$zoo/zoo/mem.py" "$zoo/$log.log" "$a" "$b" | head -24
  exit $status ;;
*) echo "error: unknown step $step"; exit 2 ;;
esac
