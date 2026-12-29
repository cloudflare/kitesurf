// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Copied helper types and constants needed to compile verify.rs without the full Wind crate.
// Tail-scan proofs bind the real bytecode leaves and only use these leaf stand-ins.

pub mod atom {
    use crate::value::SymbolId;

    #[repr(transparent)]
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
    pub struct Atom(pub u32);

    impl Atom {
        pub const INVALID: Self = Self(u32::MAX);
        const SYMBOL_BIT: u32 = 1 << 31;

        #[inline]
        pub const fn is_invalid(self) -> bool {
            self.0 == Self::INVALID.0
        }

        #[inline]
        pub const fn is_symbol(self) -> bool {
            self.0 & Self::SYMBOL_BIT != 0
        }

        #[inline]
        pub const fn symbol_id(self) -> Option<SymbolId> {
            if self.is_symbol() {
                Some(SymbolId(self.0 & !Self::SYMBOL_BIT))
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
    pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = 1_048_576;
}

pub mod small_map {
    pub(crate) struct SmallSet<T>(Vec<T>);

    impl<T: PartialEq> SmallSet<T> {
        pub(crate) fn contains(&self, value: &T) -> bool {
            self.0.contains(value)
        }
    }

    impl<T> FromIterator<T> for SmallSet<T> {
        fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
            Self(iter.into_iter().collect())
        }
    }
}

pub mod heap {
    pub(crate) fn cell_table_hint() -> usize {
        0
    }
}

pub mod shape {
    impl crate::value::ShapeId {
        pub const EMPTY: Self = Self(0);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct PropertyFlags(u8);

    impl PropertyFlags {
        pub(crate) const DEFAULT: Self = Self(0);
        pub(crate) const WRITABLE: Self = Self(1 << 0);
        pub(crate) const CONFIGURABLE: Self = Self(1 << 1);
        pub(crate) const ACCESSOR: Self = Self(1 << 2);
        pub(crate) const ACCESSOR_PAIR: Self = Self(1 << 3);

        pub(crate) const fn union(self, other: Self) -> Self {
            Self(self.0 | other.0)
        }
    }
}

pub mod vm {
    pub mod arguments {
        pub(crate) const ARG_INDEX_IMM: u32 = 1 << 16;
    }
}
