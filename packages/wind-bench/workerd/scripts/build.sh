#!/usr/bin/env bash
# build.sh NAME REF: builds REF as zoo engine NAME in whichever warm worktree is free.
# Skips a build that exists.
set -u
root="$HOME/.cache/kitesurf-wind"; name=$1; out=$root/zoo/repo/engines/$name; log=$root/build-$name.log
# Engines built before the harness had the product's allocator stay in use under their names.
# Their memory and speed do not compare with newer ones, so every answer names the allocator.
allocator() {
  local loop; loop=$("$root/zoo/loopcheck.sh" "$name" 2>/dev/null | cut -f2-7 | tr '\t' ' ')
  case $loop in *" loads=0 "*) loop="loop ok ($loop)";; *) loop="WARNING: V8 keeps pc on the stack or the loop was not found, speed is not comparable ($loop)";; esac
  rg -q ks_swap_alloc_stats "$out/wind_zoo.js" && echo "product allocator, $loop" || echo "DEFAULT allocator, memory is not the product's, $loop"
}
# An engine that exists needs no worktree, and waiting for one took minutes when all were busy.
# A full commit is asked for by most callers, so it can be compared before that.
[ "$(cat "$out/ref" 2>/dev/null)" = "$2" ] && { echo "$name is $2 already, $(allocator)"; exit 0; }
while :; do
  dir=$root/update; exec 9>"$root/build.lock"; flock -n 9 && break
  dir=$root/roots; exec 9>"$root/build2.lock"; flock -n 9 && break
  # Each worktree in use holds a Bazel server of about 1 GB, and other sessions build here as well.
  # The two extra ones are therefore only taken while there is room.
  [ "$(awk '/MemAvailable/ { print int($2 / 1048576) }' /proc/meminfo)" -ge 6 ] || { sleep 1; continue; }
  dir=$root/build-3; [ -d "$dir" ] && { exec 9>"$root/build3.lock"; flock -n 9 && break; }
  dir=$root/build-4; [ -d "$dir" ] && { exec 9>"$root/build4.lock"; flock -n 9 && break; }
  sleep 1
done
ref=$(git -C "$dir" rev-parse --verify "$2^{commit}") || exit 2
[ "$(cat "$out/ref" 2>/dev/null)" = "$ref" ] && { echo "$name is $ref already, $(allocator)"; exit 0; }
cd "$root" && ROOM_GB=6 python3 room2.py || exit 90
cd "$dir" || exit 91
git checkout -q -- . && rm -rf packages/wind-zoo && git switch -q --detach "$ref" || exit 92
mkdir -p packages/wind-zoo && cp --no-preserve=mode ../zoo/harness/* packages/wind-zoo/
# Late compilation starts at the size that REF ships with, so its cost and gain are both measured.
# A revision without the constant keeps the 512 bytes that every one of them had.
lazy=$(grep -rhoE 'LAZY_MIN_BYTES: u32 = [0-9]+' packages/core/src/js | grep -oE '[0-9]+$' | head -1)
sed -i "s/enable_lazy_compilation(512)/enable_lazy_compilation(${lazy:-512})/" packages/wind-zoo/lib.rs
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
# Since the rewrite the shipped library leaves number formatting, dates, URIs and Intl to V8.
# The harness has no such host, so it takes the variant that brings them along, plus Intl.
if 'name = "wind_standalone"' in s:
    head,tail=s.split('name = "wind_standalone"',1)
    tail=tail.replace('"annex-b",','"annex-b",\n        "intl",',1)
    open(p,'w').write(head+'name = "wind_standalone"'+tail)
    q='packages/wind-zoo/BUILD.bazel'
    b=open(q).read(); assert b.count('"//packages/wind"')+b.count('"//packages/wind:wind"')==1, 'wind dependency not found'
    open(q,'w').write(b.replace('"//packages/wind:wind"','"//packages/wind"').replace('"//packages/wind"','"//packages/wind:wind_standalone"'))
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
