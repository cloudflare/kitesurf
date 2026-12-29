// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Values the Kani proofs need from modules they cannot compile. The test below compares each
// with its original, so changing one there fails an ordinary test run and not only the proofs.

pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = 1_048_576;
pub(crate) const ARG_INDEX_IMM: u32 = 1 << 16;
pub(crate) const INVALID_ATOM: u32 = u32::MAX;
pub(crate) const ATOM_SYMBOL_BIT: u32 = 1 << 31;
pub(crate) const EMPTY_SHAPE: u32 = 0;

#[cfg(test)]
mod tests {
    use crate::atom::Atom;
    use crate::value::ShapeId;

    #[test]
    fn the_proofs_use_the_values_of_the_engine() {
        assert_eq!(
            super::MAX_DENSE_ARRAY_LEN,
            crate::builtins::MAX_DENSE_ARRAY_LEN
        );
        assert_eq!(super::ARG_INDEX_IMM, crate::vm::arguments::ARG_INDEX_IMM);
        assert_eq!(super::INVALID_ATOM, Atom::INVALID.0);
        assert_eq!(super::ATOM_SYMBOL_BIT, Atom::SYMBOL_BIT);
        assert_eq!(super::EMPTY_SHAPE, ShapeId::EMPTY.0);
    }
}
