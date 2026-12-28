load("//bazel/kani:defs.bzl", "kani_proof_test")

_WIND_HOT_PROOF_SRCS = [
    "bytecode_shim.rs",
    "support.rs",
    "verify_hot_harness.inc.rs",
    "//packages/wind:src/compiler/bytecode/body.rs",
    "//packages/wind:src/compiler/bytecode/cache.rs",
    "//packages/wind:src/compiler/bytecode/class_def.rs",
    "//packages/wind:src/compiler/bytecode/cold.rs",
    "//packages/wind:src/compiler/bytecode/const_array.rs",
    "//packages/wind:src/compiler/bytecode/decode.rs",
    "//packages/wind:src/compiler/bytecode/isa.rs",
    "//packages/wind:src/compiler/bytecode/known_error.rs",
    "//packages/wind:src/compiler/bytecode/layout.rs",
    "//packages/wind:src/compiler/bytecode/number.rs",
    "//packages/wind:src/compiler/bytecode/operands.rs",
    "//packages/wind:src/compiler/bytecode/spans.rs",
    "//packages/wind:src/error.rs",
    "//packages/wind:src/tuning.rs",
    "//packages/wind:src/value.rs",
]

WIND_HOT_PROOF_SRCS = _WIND_HOT_PROOF_SRCS

_WIND_SLOW_PROOF_SRCS = [
    "bytecode_shim.rs",
    "support.rs",
    "verify_slow_harness.inc.rs",
    "//packages/wind:src/compiler/bytecode/body.rs",
    "//packages/wind:src/compiler/bytecode/cache.rs",
    "//packages/wind:src/compiler/bytecode/class_def.rs",
    "//packages/wind:src/compiler/bytecode/cold.rs",
    "//packages/wind:src/compiler/bytecode/const_array.rs",
    "//packages/wind:src/compiler/bytecode/decode.rs",
    "//packages/wind:src/compiler/bytecode/isa.rs",
    "//packages/wind:src/compiler/bytecode/known_error.rs",
    "//packages/wind:src/compiler/bytecode/layout.rs",
    "//packages/wind:src/compiler/bytecode/number.rs",
    "//packages/wind:src/compiler/bytecode/operands.rs",
    "//packages/wind:src/compiler/bytecode/spans.rs",
    "//packages/wind:src/error.rs",
    "//packages/wind:src/tuning.rs",
    "//packages/wind:src/value.rs",
]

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
