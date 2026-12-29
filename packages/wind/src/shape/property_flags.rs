// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::ops::BitOr;

/// Property attribute bits stored in shapes and dictionary entries.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct PropertyFlags(pub u8);

impl PropertyFlags {
    /// No attributes set.
    pub const NONE: Self = Self(0);
    /// `[[Writable]]` is true.
    pub const WRITABLE: Self = Self(1 << 0);
    /// `[[Enumerable]]` is true.
    pub const ENUMERABLE: Self = Self(1 << 1);
    /// `[[Configurable]]` is true.
    pub const CONFIGURABLE: Self = Self(1 << 2);
    /// Accessor property holding getter and setter instead of a value.
    pub const ACCESSOR: Self = Self(1 << 3);
    /// Shaped accessor slot holds a 2-slot cell (`inline[0] = getter`, `inline[1] = setter`)
    /// instead of a direct getter; stripped whenever flags leave shape storage.
    pub const ACCESSOR_PAIR: Self = Self(1 << 4);
    /// Default data-property attributes used by object literals.
    pub const DEFAULT: Self = Self(Self::WRITABLE.0 | Self::ENUMERABLE.0 | Self::CONFIGURABLE.0);

    /// Returns `true` when every bit in `other` is set.
    #[inline(always)]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Returns a copy with the bits in `other` set.
    #[inline(always)]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` when the property is writable.
    #[inline(always)]
    pub const fn is_writable(self) -> bool {
        self.contains(Self::WRITABLE)
    }

    /// Returns `true` when the property is an accessor.
    #[inline(always)]
    pub const fn is_accessor(self) -> bool {
        self.contains(Self::ACCESSOR)
    }

    #[inline(always)]
    pub const fn is_accessor_pair(self) -> bool {
        self.contains(Self::ACCESSOR_PAIR)
    }

    #[inline(always)]
    pub const fn without_accessor_pair(self) -> Self {
        Self(self.0 & !Self::ACCESSOR_PAIR.0)
    }

    /// Returns `true` when adding this property can change prototype-chain reads.
    #[inline(always)]
    pub const fn invalidates_prototype_ic(self) -> bool {
        self.is_accessor() || !self.is_writable()
    }
}

impl BitOr for PropertyFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}
