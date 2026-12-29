load("//bazel/kani:defs.bzl", "kani_proof_test")
load("//packages/wind/proofs:sources.bzl", "WIND_PROOF_SRCS")

_WIND_HOT_PROOF_SRCS = [
    "verify_hot_harness.inc.rs",
] + WIND_PROOF_SRCS

WIND_HOT_PROOF_SRCS = _WIND_HOT_PROOF_SRCS

_WIND_SLOW_PROOF_SRCS = [
    "verify_slow_harness.inc.rs",
] + WIND_PROOF_SRCS

WIND_SLOW_PROOF_SRCS = _WIND_SLOW_PROOF_SRCS

def hot_proof_test(
        name,
        harness,
        expect_output,
        verify_src = ":verify_real.inc.rs",
        const_arrays = ":const_arrays_real.inc.rs",
        expect_fail = False,
        concrete_playback = False):
    kani_proof_test(
        name = name,
        concrete_playback = concrete_playback,
        env_paths = {
            "WIND_CONST_ARRAYS": const_arrays,
            "WIND_VERIFY_SRC": verify_src,
        },
        expect_fail = expect_fail,
        expect_output = expect_output,
        extern_crates = {
            "smallvec": "smallvec_stub.rs",
        },
        harnesses = [harness],
        kani_args = ["-Z", "stubbing"],
        size = "large",
        src = "verify_hot.rs",
        srcs = _WIND_HOT_PROOF_SRCS,
    )


def slow_proof_test(
        name,
        harness,
        expect_output):
    kani_proof_test(
        name = name,
        env_paths = {
            "WIND_CONST_ARRAYS": ":const_arrays_real.inc.rs",
            "WIND_VERIFY_SRC": ":verify_real.inc.rs",
        },
        expect_output = expect_output,
        extern_crates = {
            "smallvec": "smallvec_stub.rs",
        },
        harnesses = [harness],
        kani_args = ["-Z", "stubbing"],
        size = "large",
        src = "verify_slow.rs",
        srcs = _WIND_SLOW_PROOF_SRCS,
    )
