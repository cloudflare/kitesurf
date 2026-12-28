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

def _parse_lock_packages(text):
    blocks = text.split("\n[[package]]\n")
    header = blocks[0]
    pkgs = []
    for raw in blocks[1:]:
        pkg = {"raw": "[[package]]\n" + raw.strip() + "\n", "deps": []}
        in_deps = False
        for line in raw.splitlines():
            stripped = line.strip()
            if in_deps:
                if stripped == "]":
                    in_deps = False
                elif stripped.startswith('"'):
                    pkg["deps"].append(stripped.rstrip(",").strip('"'))
            elif stripped == "dependencies = [":
                in_deps = True
            elif stripped.startswith("dependencies = [") and stripped.endswith("]"):
                inner = stripped[len("dependencies = ["):-1].strip()
                if inner:
                    for item in inner.split(","):
                        token = item.strip().strip('"')
                        if token:
                            pkg["deps"].append(token)
            elif " = " in stripped:
                key, _, val = stripped.partition(" = ")
                if key in ("name", "version", "source", "checksum"):
                    pkg[key] = val.strip('"')
        pkgs.append(pkg)
    return header, pkgs

def _strip_nested_build_files(ctx, root):
    stack = [ctx.path(root)]
    for _ in range(10000):
        if not stack:
            break
        current = stack.pop()
        for entry in current.readdir():
            if entry.is_dir:
                stack.append(entry)
            elif entry.basename in ("BUILD", "BUILD.bazel"):
                ctx.delete(entry)

def _miri_patched_crate_impl(ctx):
    # Mirror the workspace's patched crate series in a lazy repo so default builds stay untouched.
    # Bazel's ctx.patch applies the patch series without requiring a host patch binary.
    key = "%s-%s" % (ctx.attr.crate, ctx.attr.version)
    ctx.download_and_extract(
        url = "https://static.crates.io/crates/%s/%s.crate" % (ctx.attr.crate, key),
        sha256 = ctx.attr.sha256,
        type = "tar.gz",
        strip_prefix = key,
    )
    manifest = ctx.read("Cargo.toml")
    if not [line for line in manifest.splitlines() if line.startswith("[workspace]")]:
        ctx.file("Cargo.toml", manifest + "\n[workspace]\n", executable = False)
    series = ctx.path(ctx.attr.patches_marker).dirname.get_child(key)
    ctx.watch_tree(series)
    patches = sorted(
        [path for path in series.readdir() if path.basename.endswith(".patch")],
        key = lambda path: path.basename,
    )
    for patch in patches:
        ctx.patch(patch, strip = 1)
    ctx.file(
        "BUILD.bazel",
        """exports_files(
    ["Cargo.toml"],
    visibility = ["//visibility:public"],
)

filegroup(
    name = "files",
    srcs = glob(
        ["**"],
        exclude = ["BUILD.bazel"],
    ),
    visibility = ["//visibility:public"],
)
""",
    )
    return ctx.repo_metadata(reproducible = True)

miri_patched_crate = repository_rule(
    implementation = _miri_patched_crate_impl,
    attrs = {
        "crate": attr.string(mandatory = True),
        "patches_marker": attr.label(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "version": attr.string(mandatory = True),
    },
)

def _miri_wind_vendor_impl(ctx):
    # Vendor only Wind's transitive closure from Cargo.lock to keep downloads and upload trees minimal.
    # Writing the pruned lockfile seeds cargo miri --offline with exact SHA-256-pinned crates.
    header, pkgs = _parse_lock_packages(ctx.read(ctx.attr.lockfile))
    by_name = {}
    by_key = {}
    for pkg in pkgs:
        key = (pkg["name"], pkg["version"])
        by_key[key] = pkg
        by_name.setdefault(pkg["name"], []).append(key)

    queue = list(by_name.get("wind", []))
    if not queue:
        fail("Package 'wind' not found in %s" % ctx.attr.lockfile)
    visited = {key: True for key in queue}
    for _ in range(len(pkgs) + 1):
        if not queue:
            break
        next_queue = []
        for key in queue:
            for dep in by_key[key]["deps"]:
                parts = dep.split(" ")
                matches = (
                    [(parts[0], parts[1])]
                    if len(parts) >= 2 and (parts[0], parts[1]) in by_key
                    else by_name.get(parts[0], [])
                )
                for dep_key in matches:
                    if dep_key not in visited:
                        visited[dep_key] = True
                        next_queue.append(dep_key)
        queue = next_queue

    reachable = [pkg for pkg in pkgs if (pkg["name"], pkg["version"]) in visited]
    registry_only = [
        pkg
        for pkg in reachable
        if pkg.get("source", "").startswith("registry+") and "checksum" in pkg
    ]
    vendor_crates(ctx, registry_only, "vendor")
    _strip_nested_build_files(ctx, "vendor")
    ctx.file("vendor/.miri-vendor", "")
    ctx.file(
        "Cargo.lock",
        header.strip() + "\n\n" + "\n".join([pkg["raw"] for pkg in reachable]),
        executable = False,
    )
    ctx.file(
        "BUILD.bazel",
        """exports_files(
    [
        "Cargo.lock",
        "vendor/.miri-vendor",
    ],
    visibility = ["//visibility:public"],
)

filegroup(
    name = "files",
    srcs = glob(
        ["vendor/**"],
        allow_empty = False,
    ),
    visibility = ["//visibility:public"],
)
""",
    )
    return ctx.repo_metadata(reproducible = True)

miri_wind_vendor = repository_rule(
    implementation = _miri_wind_vendor_impl,
    attrs = {
        "lockfile": attr.label(mandatory = True, allow_single_file = True),
    },
)
