"""Unpack the pinned Debian libraries for chrome-headless-shell into one flat lib directory."""

_FLATTEN = """set -eu
mkdir -p lib
for dir in usr/lib/x86_64-linux-gnu usr/lib/x86_64-linux-gnu/nss; do
  if [ -d "$dir" ]; then
    for f in "$dir"/*.so*; do
      if [ -e "$f" ]; then
        cp -L "$f" lib/
      fi
    done
  fi
done
"""

_BUILD = """exports_files(glob(["lib/*"]))

filegroup(
    name = "files",
    srcs = glob(["lib/*"]),
    visibility = ["//visibility:public"],
)
"""

def _chrome_libs_impl(rctx):
    lock = json.decode(rctx.read(rctx.attr.lock))
    for entry in lock:
        rctx.download_and_extract(entry["urls"], sha256 = entry["sha256"], type = "deb")
        if rctx.path("data.tar.xz").exists:
            rctx.extract("data.tar.xz")
            rctx.delete("data.tar.xz")
        elif rctx.path("data.tar.zst").exists:
            rctx.extract("data.tar.zst")
            rctx.delete("data.tar.zst")
        else:
            fail("chrome_libs: %s has no data.tar.xz or data.tar.zst" % entry["name"])
    result = rctx.execute(["sh", "-c", _FLATTEN])
    if result.return_code != 0:
        fail("chrome_libs: flattening libraries failed:\n%s%s" % (result.stdout, result.stderr))
    rctx.file("BUILD.bazel", _BUILD)

chrome_libs = repository_rule(
    implementation = _chrome_libs_impl,
    attrs = {
        "lock": attr.label(mandatory = True, allow_single_file = True),
    },
)
