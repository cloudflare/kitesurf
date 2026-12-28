# Bazel test macro for standalone single-file Kani verification harnesses on Linux x86_64.
# All targets stay manual so default builds and CI never fetch or run the Kani toolchain.

load("@rules_shell//shell:sh_test.bzl", "sh_test")
load("//bazel:executors.bzl", "RUST", "for_test")

_DRIVER = Label("@kani_linux_x86_64//:bin/kani-driver")
_FILES = Label("@kani_linux_x86_64//:files")
_RUNNER = Label("//bazel/kani:run-kani.sh")

def kani_proof_test(
        name,
        src,
        srcs = [],
        harnesses = [],
        edition = "2024",
        expect_fail = False,
        expect_output = "",
        concrete_playback = False,
        kani_args = [],
        size = "medium",
        tags = [],
        **kwargs):
    args = [
        "--driver",
        "$(rootpath %s)" % _DRIVER,
        "--src",
        "$(rootpath %s)" % src,
        "--edition",
        edition,
        "--expect-fail",
        "1" if expect_fail else "0",
    ]
    if expect_output:
        args.extend(["--expect-output", "'%s'" % expect_output])
    if concrete_playback:
        args.append("--concrete-playback")
    for harness in harnesses:
        args.extend(["--harness", "'%s'" % harness])
    for arg in kani_args:
        args.extend(["--kani-arg", "'%s'" % arg])

    all_tags = list(tags)
    if "manual" not in all_tags:
        all_tags.append("manual")

    sh_test(
        name = name,
        srcs = [_RUNNER],
        args = args,
        data = [_DRIVER, _FILES, src] + srcs,
        exec_properties = for_test(RUST),
        size = size,
        tags = all_tags,
        target_compatible_with = [
            "@platforms//os:linux",
            "@platforms//cpu:x86_64",
        ],
        **kwargs
    )
