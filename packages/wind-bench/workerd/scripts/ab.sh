#!/usr/bin/env bash
# ab.sh LOG SHARDS KERNELS ENGINES [DIR]: every kernel and repetition gets a machine of its own.
# Within one of them the engines take turns, so each pair of numbers comes from the same machine.
set -u
zoo="$(cd -- "$(dirname -- "$0")" && pwd)"
root="$HOME/.cache/kitesurf-wind"; log=$1; shards=$2; kernels=$3; engines=$4; dir=${5:-base}; slim="$zoo/slim/$dir"
WORKERD_SHA256="2fd184b4c58d85c1379668be2e3bd8531ef4ea37a455cc1c56e293974618169e"
# "octane" leaves zlib out, which zlib17.sh measures apart; "octane17" includes all of them.
# "js", "jsq", and "js10" expand to the JetStream 3 workload lists kept alongside this script.
all="richards deltablue crypto raytrace earley-boyer regexp splay navier-stokes pdfjs mandreel gameboy code-load box2d typescript"
quick="richards,deltablue,crypto,raytrace,earley-boyer,splay,navier-stokes,pdfjs,gameboy,box2d,typescript"
kernels=",$kernels,"; kernels=${kernels/,octane,/,${all// /,},}; kernels=${kernels/,octane17,/,${all// /,},zlib,}; kernels=${kernels/,quick,/,$quick,}
js10="Babylon,Box2D,bigint-bigdenary,doxbee-async,espree-wtb,lebab-wtb,prettier-wtb,proxy-mobx,stanford-crypto-pbkdf2,tagcloud-SP"
js10=$(echo ",$js10" | sed 's/-/_/g; s/,/,js_/g'); js10=${js10#,}
kernels=${kernels/,js10,/,$js10,}; kernels=${kernels/,jsq,/,$(paste -sd, "$zoo/js-quick.txt" 2>/dev/null),}; kernels=${kernels/,js,/,$(paste -sd, "$zoo/js-fast.txt" 2>/dev/null),}
kernels=${kernels#,}; kernels=${kernels%,}
pick_repo() {
  [ -e "$zoo/repo/$1" ] && echo "$zoo/repo/$1" || echo "$root/zoo/repo/$1"
}
exec 9>"$root/run-$dir.lock"; flock 9
cd "$root" && ROOM_GB=6 python3 room2.py || exit 90
rm -rf "$slim"; mkdir -p "$slim/engines" "$slim/kernels"
cp "$zoo/repo/BUILD.bazel" "$slim/"; cp "$zoo/repo/"{MODULE,REPO,WORKSPACE}* "$slim/" 2>/dev/null
cp -al "$(pick_repo lib)" "$slim/lib"
targets=""
for k in ${kernels//,/ }; do
  from=kernels; case $k in js_*) from=kernels-js;; esac
  cp -l "$(pick_repo "$from/$k.js")" "$slim/kernels/" || exit 3
  targets="$targets //packages/wind-ab:k_${k//-/_}"
done
need_workerd=0
for spec in ${engines//,/ }; do
  e=${spec%%@*}
  case $e in hermes) e=hermes-v1;; v8jitless) e=v8;; esac
  case "$e" in wind*) case "@$spec@" in *@node@*) ;; *) need_workerd=1;; esac;; esac
  [ -d "$slim/engines/$e" ] || cp -al "$(pick_repo "engines/$e")" "$slim/engines/" || exit 4
done
if [ "$need_workerd" = 1 ]; then
  wdir="$(pick_repo engines/workerd)"
  got_sha=$(sha256sum "$wdir/workerd" 2>/dev/null | awk '{print $1}')
  if [ "$got_sha" != "$WORKERD_SHA256" ]; then
    echo "ERROR workerd checksum mismatch: got ${got_sha:-missing}, expected $WORKERD_SHA256" >&2
    exit 5
  fi
  cp -al "$wdir" "$slim/engines/workerd" || exit 5
fi
cd "$root/$dir" || exit 91
rm -rf packages/wind-ab packages/wind-zoo; mkdir -p packages/wind-ab
cp "$zoo/harness/"{bench,run,jsrun,workerd-run,workload-config,rival-wrap}.mjs "$zoo/harness/"{wbench,qjsrun,jscrun}.js packages/wind-ab/
cat >packages/wind-ab/BUILD.bazel <<'E'
load("@aspect_rules_js//js:defs.bzl", "js_test")
load("//bazel:executors.bzl", "RUST")

[
    js_test(
        name = "k_" + file.split("/")[-1][:-3].replace("-", "_"),
        size = "enormous",
        args = ["1", file],
        data = [
            "run.mjs",
            "jsrun.mjs",
            "workerd-run.mjs",
            "wbench.js",
            "workload-config.mjs",
            "rival-wrap.mjs",
            "qjsrun.js",
            "jscrun.js",
            "@zoo//:engines",
            "@zoo//:kernels/" + file + ".js",
        ],
        entry_point = "bench.mjs",
        exec_properties = RUST,
        no_copy_to_bin = ["@zoo//:engines", "@zoo//:kernels/" + file + ".js"],
        tags = ["manual", "no-cache"],
    )
    for file in KERNELS
]
E
list=$(printf '"%s",' ${kernels//,/ }); sed -i "s|^\[\$|KERNELS = [${list}]\n\n[|; s|file.split(\"/\")\[-1\]\[:-3\]|file|" packages/wind-ab/BUILD.bazel
start=$SECONDS; : >"$root/$log.log"
# The remote build service fails transiently at times. Another attempt adds its pairs to the log
# without discarding shards that already completed.
for attempt in 1 2 3; do
bazel --max_idle_secs=60 --host_jvm_args=-XX:ActiveProcessorCount=4 --host_jvm_args=-Xmx768m test --config=bazelflare --jobs=120 --remote_download_minimal --lockfile_mode=update \
  --nocache_test_results --runs_per_test="$shards" --test_output=all --test_timeout=2400 --remote_retries=10 --keep_going \
  --inject_repository=zoo="$slim" $targets --test_arg="$engines" ${PROFILE:+--test_arg=profile} >>"$root/$log.log" 2>&1 9>&-; s=$?
[ $s = 34 ] || [ $s = 38 ] || break
done
rg '^(ERROR|error)' "$root/$log.log" | head -6 | cut -c1-200
python3 "$zoo/pairs.py" "$root/$log.log" ${engines//,/ }
echo "exit $s after $((SECONDS - start))s"
exit $s
