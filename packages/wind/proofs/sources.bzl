"""The files every Wind proof compiles, so that all proof crates see the same engine sources."""

WIND_PROOF_SRCS = [
    "//packages/wind/proofs:bytecode_shim.rs",
    "//packages/wind/proofs:support.rs",
] + ["//packages/wind:src/" + path for path in [
    "compiler/bytecode/body.rs",
    "compiler/bytecode/cache.rs",
    "compiler/bytecode/class_def.rs",
    "compiler/bytecode/cold.rs",
    "compiler/bytecode/const_array.rs",
    "compiler/bytecode/decode.rs",
    "compiler/bytecode/entry.rs",
    "compiler/bytecode/exports.rs",
    "compiler/bytecode/isa.rs",
    "compiler/bytecode/known_error.rs",
    "compiler/bytecode/layout.rs",
    "compiler/bytecode/number.rs",
    "compiler/bytecode/operands.rs",
    "compiler/bytecode/spans.rs",
    "compiler/proof_facts.rs",
    "compiler/strict_key.rs",
    "error.rs",
    "shape/property_flags.rs",
    "tuning.rs",
    "value.rs",
]]
