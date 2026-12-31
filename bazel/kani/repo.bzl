# Kani 0.69.0 standalone bundle paired with the beta rustc runtime libraries its compiler links.
# Downloads only run when a manual Kani target is requested.

KANI_VERSION = "0.69.0"
KANI_URL = (
    "https://github.com/model-checking/kani/releases/download/" +
    "kani-0.69.0/kani-0.69.0-x86_64-unknown-linux-gnu.tar.gz"
)
KANI_SHA256 = "1e1085ea784c153027bc0160b37fc530efbebad31751158f2a8063684de23e35"

RUSTC_URL = "https://static.rust-lang.org/dist/2026-12-22/rustc-beta-x86_64-unknown-linux-gnu.tar.xz"
RUSTC_SHA256 = "32e389d2aac5097ff6ad6398ce6fc23ae1c6a53957d3cb698ef725df90ace7f8"
_RUSTC_PREFIX = "rustc-beta-x86_64-unknown-linux-gnu/rustc/"

# kani-compiler has RUNPATH $ORIGIN/../toolchain/lib and links librustc_driver directly.
# Extracting only these runtime libraries avoids fetching or uploading the full toolchain.
_RUSTC_LIBS = [
    "lib/librustc_driver-c3291d518299faec.so",
    "lib/libLLVM-23-rust-1.102.0-beta.so",
    "lib/libLLVM.so.23.1-rust-1.102.0-beta",
]

_BUILD_CONTENT = """exports_files(
    ["bin/kani-driver"],
    visibility = ["//visibility:public"],
)

filegroup(
    name = "files",
    srcs = glob(
        [
            "bin/**",
            "lib/**",
            "library/**",
            "playback/**",
            "toolchain/lib/**",
        ],
        allow_empty = False,
    ),
    visibility = ["//visibility:public"],
)
"""

def _kani_toolchain_impl(ctx):
    ctx.download_and_extract(
        url = KANI_URL,
        sha256 = KANI_SHA256,
        strip_prefix = "kani-" + KANI_VERSION,
    )

    # Repository extraction runs on the Bazel client, so pick the matching host tar binary.
    # Creating toolchain/.keep ensures the destination directory exists for tar -C.
    os = "darwin" if ctx.os.name == "mac os x" else "linux"
    arch = "arm64" if ctx.os.arch in ("aarch64", "arm64") else "amd64"
    tar = ctx.path(Label("@bsd_tar_toolchains_%s_%s//:tar" % (os, arch)))
    ctx.download(
        url = RUSTC_URL,
        sha256 = RUSTC_SHA256,
        output = "rustc.tar.xz",
    )
    ctx.file("toolchain/.keep", "")
    result = ctx.execute(
        [tar, "-xf", "rustc.tar.xz", "-C", "toolchain", "--strip-components=2"] +
        [_RUSTC_PREFIX + lib for lib in _RUSTC_LIBS],
        timeout = 600,
    )
    if result.return_code:
        fail("Cannot extract rustc shared libraries for Kani: %s" % result.stderr)
    ctx.delete("rustc.tar.xz")
    ctx.file("BUILD.bazel", _BUILD_CONTENT)
    return ctx.repo_metadata(reproducible = True)

kani_toolchain = repository_rule(
    implementation = _kani_toolchain_impl,
)
