#!/usr/bin/env bash
# build.sh NAME REF: builds REF as zoo engine NAME in whichever warm worktree is free.
# Skips a build that exists.
set -u
root="$HOME/.cache/kitesurf-wind"; name=$1; out=$root/zoo/repo/engines/$name; log=$root/build-$name.log
# Engines built before the harness had the product's allocator stay in use under their names.
# Their memory and speed do not compare with newer ones, so every answer names the allocator.
allocator() { rg -q ks_swap_alloc_stats "$out/wind_zoo.js" && echo "product allocator" || echo "DEFAULT allocator, memory is not the product's"; }
while :; do
  dir=$root/update; exec 9>"$root/build.lock"; flock -n 9 && break
  dir=$root/roots; exec 9>"$root/build2.lock"; flock -n 9 && break
  sleep 1
done
ref=$(git -C "$dir" rev-parse --verify "$2^{commit}") || exit 2
[ "$(cat "$out/ref" 2>/dev/null)" = "$ref" ] && { echo "$name is $ref already, $(allocator)"; exit 0; }
cd "$root" && ROOM_GB=6 python3 room2.py || exit 90
cd "$dir" || exit 91
git checkout -q -- . && rm -rf packages/wind-zoo && git switch -q --detach "$ref" || exit 92
mkdir -p packages/wind-zoo && cp ../zoo/harness/* packages/wind-zoo/
# The allocator decides the peak memory, so it has to be the one of REF, as it is there.
# If a file is missing, BUILD.bazel builds without it and the last line says so.
cp packages/core/src/{small,swap}_alloc.rs packages/wind-zoo/
[ ! -f packages/core/src/talc_heap.rs ] || cp packages/core/src/talc_heap.rs packages/wind-zoo/
python3 - <<'PY'
import re
p='packages/wind/BUILD.bazel'
s=open(p).read()
s=re.sub(r'visibility = \[[^\]]*\]','visibility = ["//visibility:public"]',s)
open(p,'w').write(s)
# A revision whose allocator is built on the talc crate needs it here as well, and in all
# other revisions the label does not exist.
if re.search(r'^talc\b',open('packages/core/Cargo.toml').read(),re.M):
    p='packages/wind-zoo/BUILD.bazel'
    s=open(p).read()
    s=s.replace('"@crates//:wasm-bindgen"]','"@crates//:wasm-bindgen", "@crates//:talc"]')
    open(p,'w').write(s)
PY
start=$SECONDS; used="no engine"
bazel --max_idle_secs=120 --host_jvm_args=-XX:ActiveProcessorCount=4 --host_jvm_args=-Xmx1024m build --config=bazelflare --jobs=32 --remote_download_outputs=toplevel \
  --lockfile_mode=update --inject_repository=zoo="$root/zoo/repo" //packages/wind-zoo:pkg >"$log" 2>&1 9>&-; s=$?
if [ $s = 0 ]; then
  rm -rf "$out"; mkdir -p "$out"
  cp -L bazel-bin/packages/wind-zoo/pkg/wind_zoo.js bazel-bin/packages/wind-zoo/pkg/wind_zoo_bg.wasm "$out/" && echo "$ref" >"$out/ref"
  used=$(allocator)
fi
rg -A9 '^error' "$log" | head -60 | cut -c1-170
echo "$name $ref exit $s after $((SECONDS - start))s, $used"
exit $s
