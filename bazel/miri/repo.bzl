# Pinned nightly-2026-05-14 toolchain components and stdlib sources for remote Miri execution.
# Matching the workspace's RUST_NIGHTLY keeps Wind and its dependencies compiling identically.

load("//bazel/rust:repos.bzl", "registry_packages", "vendor_crates")

_DIST = "https://static.rust-lang.org/dist/2026-05-14/"

_COMPONENTS = [
    (
        "rustc.tar.xz",
        _DIST + "rustc-nightly-x86_64-unknown-linux-gnu.tar.xz",
        "889e0b0b8eefa198c8065b2786879bc451771e538f118e252b09bb1af6293a12",
        [
            "rustc-nightly-x86_64-unknown-linux-gnu/rustc/bin",
            "rustc-nightly-x86_64-unknown-linux-gnu/rustc/lib",
        ],
    ),
    (
        "miri.tar.xz",
        _DIST + "miri-nightly-x86_64-unknown-linux-gnu.tar.xz",
        "5ffd076580a27a52134a63f06a4d5c7e09f0cbc2b435833ceed4e88d8324730c",
        [
            "miri-nightly-x86_64-unknown-linux-gnu/miri-preview/bin",
        ],
    ),
    (
        "cargo.tar.xz",
        _DIST + "cargo-nightly-x86_64-unknown-linux-gnu.tar.xz",
        "988cfdd39920fbccaf37ee48b4927fce02a566bbbdd687556669258b9679a5f8",
        [
            "cargo-nightly-x86_64-unknown-linux-gnu/cargo/bin",
        ],
    ),
    (
        "rust-std.tar.xz",
        _DIST + "rust-std-nightly-x86_64-unknown-linux-gnu.tar.xz",
        "52c8cff09e19a8c08030d05f9ae26012ad488ad05850637311adb98df562b483",
        [
            "rust-std-nightly-x86_64-unknown-linux-gnu/rust-std-x86_64-unknown-linux-gnu/lib",
        ],
    ),
]

RUST_SRC_URL = _DIST + "rust-src-nightly.tar.xz"
RUST_SRC_SHA256 = "7750e3173dcd2bff481518bebeb9118856bd38930445718477cc56bbb858fe9b"

_BUILD_CONTENT = """exports_files(
    [
        "rust-src/library/Cargo.toml",
        "std-vendor/.miri-vendor",
        "toolchain/bin/cargo",
        "toolchain/bin/cargo-miri",
        "toolchain/bin/miri",
        "toolchain/bin/rustc",
    ],
    visibility = ["//visibility:public"],
)

filegroup(
    name = "toolchain_files",
    srcs = glob(
        [
            "toolchain/bin/**",
            "toolchain/lib/**",
        ],
        allow_empty = False,
    ),
    visibility = ["//visibility:public"],
)

filegroup(
    name = "rust_src_files",
    srcs = glob(
        ["rust-src/library/**"],
        allow_empty = False,
    ),
    visibility = ["//visibility:public"],
)

filegroup(
    name = "std_vendor_files",
    srcs = glob(
        ["std-vendor/**"],
        allow_empty = False,
    ),
    visibility = ["//visibility:public"],
)
"""

def _miri_toolchain_impl(ctx):
    # Extract bin/ and lib/ into one root so miri's $ORIGIN/../lib RUNPATH finds librustc_driver.
    # Downloading archives in parallel and deleting them immediately keeps local disk usage small.
    os = "darwin" if ctx.os.name == "mac os x" else "linux"
    arch = "arm64" if ctx.os.arch in ("aarch64", "arm64") else "amd64"
    tar = ctx.path(Label("@bsd_tar_toolchains_%s_%s//:tar" % (os, arch)))

    pending = [
        ctx.download(url = url, sha256 = sha256, output = archive, block = False)
        for archive, url, sha256, _ in _COMPONENTS
    ]
    for download in pending:
        download.wait()

    ctx.file("toolchain/.keep", "")
    for archive, _, _, paths in _COMPONENTS:
        result = ctx.execute(
            [tar, "-xf", archive, "-C", "toolchain", "--strip-components=2"] + paths,
            timeout = 600,
        )
        if result.return_code:
            fail("Cannot extract %s for Miri toolchain: %s" % (archive, result.stderr))
        ctx.delete(archive)

    ctx.download_and_extract(
        url = RUST_SRC_URL,
        sha256 = RUST_SRC_SHA256,
        output = "rust-src",
        strip_prefix = "rust-src-nightly/rust-src/lib/rustlib/src/rust",
    )
    vendor_crates(
        ctx,
        registry_packages(ctx.read("rust-src/library/Cargo.lock")),
        "std-vendor",
    )
    ctx.file("std-vendor/.miri-vendor", "")
    ctx.file("BUILD.bazel", _BUILD_CONTENT)
    return ctx.repo_metadata(reproducible = True)

miri_toolchain = repository_rule(
    implementation = _miri_toolchain_impl,
)
