// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Minimal crate-module shims needed to compile verify.rs without the full Wind crate.
// These types back only the verifier paths exercised by the Family D jump proofs.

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

    pub(crate) struct PError(JsError);

    impl PError {
        pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
            Self(JsError::new(kind, message))
        }

        pub(crate) fn stub() -> Self {
            Self(JsError::from_static(ErrorKind::InternalError, ""))
        }

        pub(crate) fn into_inner(self) -> JsError {
            self.0
        }
    }
}

pub mod builtins {
    pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = 1_048_576;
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
