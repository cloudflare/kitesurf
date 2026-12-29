// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Stand-ins for the crate modules around the verifier, shared by all proof crates. Values come
// from the engine's compiler/proof_facts.rs; only containers are written for the model checker.

#[path = "../src/shape/property_flags.rs"]
mod property_flags;
#[path = "../src/compiler/proof_facts.rs"]
mod proof_facts;

pub mod atom {
    use super::proof_facts::{ATOM_SYMBOL_BIT, INVALID_ATOM};
    use crate::value::SymbolId;

    #[repr(transparent)]
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
    pub struct Atom(pub u32);

    impl Atom {
        pub const INVALID: Self = Self(INVALID_ATOM);

        #[inline]
        pub const fn is_invalid(self) -> bool {
            self.0 == Self::INVALID.0
        }

        #[inline]
        pub const fn is_symbol(self) -> bool {
            self.0 & ATOM_SYMBOL_BIT != 0
        }

        #[inline]
        pub const fn symbol_id(self) -> Option<SymbolId> {
            if self.is_symbol() {
                Some(SymbolId(self.0 & !ATOM_SYMBOL_BIT))
            } else {
                None
            }
        }
    }
}

pub mod parser {
    use crate::error::{ErrorKind, JsError};

    pub(crate) struct PError(Option<JsError>);

    impl PError {
        pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
            Self(Some(JsError::new(kind, message)))
        }

        pub(crate) fn stub() -> Self {
            Self(None)
        }

        pub(crate) fn into_inner(self) -> JsError {
            self.0
                .unwrap_or_else(|| JsError::from_static(ErrorKind::InternalError, ""))
        }
    }
}

pub mod builtins {
    pub(crate) use super::proof_facts::MAX_DENSE_ARRAY_LEN;
}

pub mod small_map {
    const SET_CAP: usize = 8;

    pub(crate) struct SmallSet<T> {
        buf: [T; SET_CAP],
        len: usize,
    }

    impl<T: PartialEq> SmallSet<T> {
        pub(crate) fn contains(&self, value: &T) -> bool {
            self.buf[..self.len].contains(value)
        }
    }

    impl<T: Copy + Default> FromIterator<T> for SmallSet<T> {
        fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
            let mut buf = [T::default(); SET_CAP];
            let mut len = 0;
            for item in iter {
                assert!(len < SET_CAP, "SmallSet stub capacity exceeded");
                buf[len] = item;
                len += 1;
            }
            Self { buf, len }
        }
    }
}

pub mod platform {
    pub(crate) const fn assert_size_32<T>(_expected: usize) {}

    pub(crate) fn cell_table_addr() -> usize {
        0
    }
}

pub mod shape {
    impl crate::value::ShapeId {
        pub const EMPTY: Self = Self(super::proof_facts::EMPTY_SHAPE);
    }

    pub use super::property_flags::PropertyFlags;
}

pub mod vm {
    pub mod arguments {
        pub(crate) use crate::support::proof_facts::ARG_INDEX_IMM;
    }
}
