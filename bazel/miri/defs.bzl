# Bazel rules for building cached Miri sysroots and running manual Miri tests on Linux x86_64.
# All targets stay manual so default builds and CI never fetch or run the Miri toolchain.

load("@rules_shell//shell:sh_test.bzl", "sh_test")
load("//bazel:executors.bzl", "RUST", "for_test")

_CARGO = Label("@miri_linux_x86_64//:toolchain/bin/cargo")
_CARGO_MIRI = Label("@miri_linux_x86_64//:toolchain/bin/cargo-miri")
_MIRI = Label("@miri_linux_x86_64//:toolchain/bin/miri")
_TOOLCHAIN_FILES = Label("@miri_linux_x86_64//:toolchain_files")
_RUNNER = Label("//bazel/miri:run-miri.sh")
_WIND_CARGO_TOML = Label("//packages/wind:Cargo.toml")
_WIND_SRCS = Label("//packages/wind:miri_srcs")
_WIND_LOCKFILE = Label("@miri_wind_vendor//:Cargo.lock")
_WIND_VENDOR_MARKER = Label("@miri_wind_vendor//:vendor/.miri-vendor")
_WIND_VENDOR_FILES = Label("@miri_wind_vendor//:files")
_REGRESS_CARGO_TOML = Label("@miri_regress//:Cargo.toml")
_REGRESS_FILES = Label("@miri_regress//:files")
_TALC_CARGO_TOML = Label("@miri_talc//:Cargo.toml")
_TALC_FILES = Label("@miri_talc//:files")
_BOA_CASES = Label("//scripts/hotpath:boa-cases.mjs")

_WIND_MIRI_FEATURES = ",".join([
    "annex-b",
    "local-unicode-normalize",
    "local-date-parse",
    "local-number-formatters",
    "local-uri",
    "local-base64-hex",
    "local-math-cold",
    "local-disposable",
])

_SYSROOTS = {
    "x86_64-unknown-linux-gnu": Label("//bazel/miri:sysroot_x86_64"),
    "i686-unknown-linux-gnu": Label("//bazel/miri:sysroot_i686"),
}

def _miri_sysroot_impl(ctx):
    out_dir = ctx.actions.declare_directory(ctx.label.name)
    args = ctx.actions.args()
    args.add("--cargo", ctx.file._cargo)
    args.add("--miri", ctx.file._miri)
    args.add("--lib-cargo-toml", ctx.file._lib_cargo_toml)
    args.add("--vendor-marker", ctx.file._vendor_marker)
    args.add("--target", ctx.attr.target)
    args.add("--out", out_dir.path)

    ctx.actions.run(
        executable = ctx.executable._builder,
        arguments = [args],
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin"},
        inputs = depset(
            [
                ctx.file._cargo,
                ctx.file._miri,
                ctx.file._lib_cargo_toml,
                ctx.file._vendor_marker,
            ],
            transitive = [
                ctx.attr._toolchain_files.files,
                ctx.attr._rust_src_files.files,
                ctx.attr._std_vendor_files.files,
            ],
        ),
        outputs = [out_dir],
        mnemonic = "MiriSysroot",
        progress_message = "Building Miri sysroot for %s" % ctx.attr.target,
    )
    return [DefaultInfo(files = depset([out_dir]))]

miri_sysroot = rule(
    implementation = _miri_sysroot_impl,
    attrs = {
        "target": attr.string(mandatory = True),
        "_builder": attr.label(
            default = Label("//bazel/miri:build_sysroot"),
            executable = True,
            cfg = "exec",
        ),
        "_cargo": attr.label(
            default = _CARGO,
            allow_single_file = True,
        ),
        "_lib_cargo_toml": attr.label(
            default = Label("@miri_linux_x86_64//:rust-src/library/Cargo.toml"),
            allow_single_file = True,
        ),
        "_miri": attr.label(
            default = _MIRI,
            allow_single_file = True,
        ),
        "_rust_src_files": attr.label(
            default = Label("@miri_linux_x86_64//:rust_src_files"),
        ),
        "_std_vendor_files": attr.label(
            default = Label("@miri_linux_x86_64//:std_vendor_files"),
        ),
        "_toolchain_files": attr.label(
            default = _TOOLCHAIN_FILES,
        ),
        "_vendor_marker": attr.label(
            default = Label("@miri_linux_x86_64//:std-vendor/.miri-vendor"),
            allow_single_file = True,
        ),
    },
)

def miri_test(
        name,
        src,
        srcs = [],
        target = "x86_64-unknown-linux-gnu",
        edition = "2024",
        expect_fail = False,
        expect_output = "",
        miri_flags = [],
        test_args = [],
        miri_timeout = 240,
        size = "medium",
        tags = [],
        **kwargs):
    if target not in _SYSROOTS:
        fail("Unsupported Miri target %r; expected one of %r" % (target, sorted(_SYSROOTS.keys())))
    sysroot = _SYSROOTS[target]

    args = [
        "--cargo",
        "$(rootpath %s)" % _CARGO,
        "--miri",
        "$(rootpath %s)" % _MIRI,
        "--sysroot",
        "$(rootpath %s)" % sysroot,
        "--src",
        "$(rootpath %s)" % src,
        "--target",
        target,
        "--edition",
        edition,
        "--expect-fail",
        "1" if expect_fail else "0",
        "--timeout",
        str(miri_timeout),
    ]
    if expect_output:
        args.extend(["--expect-output", "'%s'" % expect_output])
    for flag in miri_flags:
        args.extend(["--miri-flag", "'%s'" % flag])
    for arg in test_args:
        args.extend(["--test-arg", "'%s'" % arg])

    all_tags = list(tags)
    if "manual" not in all_tags:
        all_tags.append("manual")

    sh_test(
        name = name,
        srcs = [_RUNNER],
        args = args,
        data = [_CARGO, _CARGO_MIRI, _MIRI, _TOOLCHAIN_FILES, sysroot, src] + srcs,
        exec_properties = for_test(RUST),
        size = size,
        tags = all_tags,
        target_compatible_with = [
            "@platforms//os:linux",
            "@platforms//cpu:x86_64",
        ],
        **kwargs
    )

def miri_talc_test(
        name,
        src = None,
        srcs = [],
        wind_stub = None,
        target = "x86_64-unknown-linux-gnu",
        edition = "2021",
        features = "counters",
        expect_fail = False,
        expect_output = "",
        miri_flags = [],
        test_args = [],
        miri_timeout = 120,
        size = "medium",
        tags = [],
        **kwargs):
    if target not in _SYSROOTS:
        fail("Unsupported Miri target %r; expected one of %r" % (target, sorted(_SYSROOTS.keys())))
    sysroot = _SYSROOTS[target]

    args = [
        "--cargo",
        "$(rootpath %s)" % _CARGO,
        "--miri",
        "$(rootpath %s)" % _MIRI,
        "--sysroot",
        "$(rootpath %s)" % sysroot,
        "--talc-cargo-toml",
        "$(rootpath %s)" % _TALC_CARGO_TOML,
        "--cargo-features",
        "'%s'" % features,
        "--target",
        target,
        "--edition",
        edition,
        "--expect-fail",
        "1" if expect_fail else "0",
        "--timeout",
        str(miri_timeout),
    ]
    data = [
        _CARGO,
        _CARGO_MIRI,
        _MIRI,
        _TOOLCHAIN_FILES,
        sysroot,
        _TALC_CARGO_TOML,
        _TALC_FILES,
    ]
    if src != None:
        args.extend(["--src", "$(rootpath %s)" % src])
        data.append(src)
    for extra in srcs:
        args.extend(["--extra-src", "$(rootpath %s)" % extra])
        data.append(extra)
    if wind_stub != None:
        args.extend(["--wind-stub", "$(rootpath %s)" % wind_stub])
        data.append(wind_stub)
    if expect_output:
        args.extend(["--expect-output", "'%s'" % expect_output])
    for flag in miri_flags:
        args.extend(["--miri-flag", "'%s'" % flag])
    for arg in ["--test-threads=1"] + list(test_args):
        args.extend(["--test-arg", "'%s'" % arg])

    all_tags = list(tags)
    if "manual" not in all_tags:
        all_tags.append("manual")

    sh_test(
        name = name,
        srcs = [_RUNNER],
        args = args,
        data = data,
        exec_properties = for_test(RUST),
        size = size,
        tags = all_tags,
        target_compatible_with = [
            "@platforms//os:linux",
            "@platforms//cpu:x86_64",
        ],
        **kwargs
    )

def miri_wind_test(
        name,
        test_args = [],
        target = "x86_64-unknown-linux-gnu",
        expect_fail = False,
        expect_output = "",
        miri_flags = ["-Zmiri-disable-isolation"],
        features = _WIND_MIRI_FEATURES,
        miri_timeout = 600,
        size = "large",
        tags = [],
        **kwargs):
    if target not in _SYSROOTS:
        fail("Unsupported Miri target %r; expected one of %r" % (target, sorted(_SYSROOTS.keys())))
    sysroot = _SYSROOTS[target]

    args = [
        "--cargo",
        "$(rootpath %s)" % _CARGO,
        "--miri",
        "$(rootpath %s)" % _MIRI,
        "--sysroot",
        "$(rootpath %s)" % sysroot,
        "--wind-cargo-toml",
        "$(rootpath %s)" % _WIND_CARGO_TOML,
        "--wind-lockfile",
        "$(rootpath %s)" % _WIND_LOCKFILE,
        "--wind-vendor-marker",
        "$(rootpath %s)" % _WIND_VENDOR_MARKER,
        "--regress-cargo-toml",
        "$(rootpath %s)" % _REGRESS_CARGO_TOML,
        "--boa-cases",
        "$(rootpath %s)" % _BOA_CASES,
        "--cargo-features",
        "'%s'" % features,
        "--target",
        target,
        "--expect-fail",
        "1" if expect_fail else "0",
        "--timeout",
        str(miri_timeout),
    ]
    if expect_output:
        args.extend(["--expect-output", "'%s'" % expect_output])
    for flag in miri_flags:
        args.extend(["--miri-flag", "'%s'" % flag])
    for arg in ["--test-threads=1"] + list(test_args):
        args.extend(["--test-arg", "'%s'" % arg])

    all_tags = list(tags)
    if "manual" not in all_tags:
        all_tags.append("manual")

    sh_test(
        name = name,
        srcs = [_RUNNER],
        args = args,
        data = [
            _CARGO,
            _CARGO_MIRI,
            _MIRI,
            _TOOLCHAIN_FILES,
            sysroot,
            _WIND_CARGO_TOML,
            _WIND_SRCS,
            _WIND_LOCKFILE,
            _WIND_VENDOR_MARKER,
            _WIND_VENDOR_FILES,
            _REGRESS_CARGO_TOML,
            _REGRESS_FILES,
            _BOA_CASES,
        ],
        exec_properties = for_test(RUST),
        size = size,
        tags = all_tags,
        target_compatible_with = [
            "@platforms//os:linux",
            "@platforms//cpu:x86_64",
        ],
        **kwargs
    )
