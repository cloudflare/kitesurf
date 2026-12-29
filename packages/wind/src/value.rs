// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! NaN-boxed `Value(u64)` and niche-optimized 32-bit handle newtypes.

use core::fmt;
use core::num::NonZeroU32;

/// Tag prefix for `undefined`, `null`, booleans, and `EMPTY`.
pub const TAG_SPECIAL: u64 = 0xFFF9_0000_0000_0000;
/// Tag prefix for GC-managed strings.
pub const TAG_STRING: u64 = 0xFFFA_0000_0000_0000;
/// Tag prefix for GC-managed symbols.
pub const TAG_SYMBOL: u64 = 0xFFFB_0000_0000_0000;
/// Tag prefix for GC-managed bigints.
pub const TAG_BIGINT: u64 = 0xFFFC_0000_0000_0000;
/// Tag prefix for GC-managed objects.
pub const TAG_OBJECT: u64 = 0xFFFD_0000_0000_0000;
/// Tag prefix reserved for `gc_zeal` freed-slot poison sentinels.
pub const TAG_DEAD: u64 = 0xFFFE_0000_0000_0000;
/// Tag prefix for inline 32-bit integers (SMI).
pub const TAG_INT32: u64 = 0xFFFF_0000_0000_0000;

/// Canonical quiet NaN bits stored in every NaN `Value`.
pub const CANON_NAN: u64 = 0x7FF8_0000_0000_0000;
/// Bit pattern written into freed inline slots under `gc_zeal`.
pub const DEAD_POISON_BITS: u64 = 0xFFFE_DEAD_BEEF_CAFE;

const PAYLOAD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
/// Set in `undefined`, `null` and an undetectable object, and in no other value. So one mask
/// finds what `== null` accepts, and one shift an object that converts to `true`.
const NULLISH_BIT: u64 = 1 << 47;
const UNDEFINED_BITS: u64 = TAG_SPECIAL | NULLISH_BIT;
const NULL_BITS: u64 = UNDEFINED_BITS | 0x0001_0000_0000;
const LOOSELY_NULLISH_MASK: u64 = !((TAG_OBJECT ^ TAG_SPECIAL) | 0x0001_FFFF_FFFF);
const FALSE_BITS: u64 = TAG_SPECIAL | 0x0002_0000_0000;
const TRUE_BITS: u64 = TAG_SPECIAL | 0x0002_0000_0001;
const EMPTY_BITS: u64 = TAG_SPECIAL | 0x0003_0000_0000;

/// 64-bit NaN-boxed JavaScript value.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Value(pub u64);

impl Default for Value {
    fn default() -> Self {
        Self::UNDEFINED
    }
}

impl Value {
    /// JavaScript `undefined`.
    pub const UNDEFINED: Self = Self(UNDEFINED_BITS);
    /// JavaScript `null`.
    pub const NULL: Self = Self(NULL_BITS);
    /// JavaScript `false`.
    pub const FALSE: Self = Self(FALSE_BITS);
    /// JavaScript `true`.
    pub const TRUE: Self = Self(TRUE_BITS);
    /// Internal array-hole / TDZ sentinel; never exposed to JavaScript.
    pub const EMPTY: Self = Self(EMPTY_BITS);
    /// Poison written into freed object slots under `gc_zeal`.
    pub const DEAD_POISON: Self = Self(DEAD_POISON_BITS);
    /// Integer zero in the fast SMI representation.
    pub const ZERO: Self = Self(TAG_INT32);

    /// Returns the raw 64-bit representation.
    #[inline(always)]
    pub const fn to_bits(self) -> u64 {
        self.0
    }

    /// Builds a `Value` from canonical encoding bits.
    #[inline(always)]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Returns `true` when the value stores an `f64`.
    #[inline(always)]
    pub const fn is_f64(self) -> bool {
        self.0 < TAG_SPECIAL
    }

    /// Returns `true` when the value stores an inline 32-bit integer.
    #[inline(always)]
    pub const fn is_i32(self) -> bool {
        self.0 >= TAG_INT32
    }

    /// Returns `true` when both values are inline 32-bit integers.
    #[inline(always)]
    pub const fn both_i32(a: Self, b: Self) -> bool {
        (a.0 & b.0) >= TAG_INT32
    }

    /// Returns `true` when both values are numbers (`i32` or `f64`).
    #[inline(always)]
    pub const fn both_number(a: Self, b: Self) -> bool {
        a.is_number() && b.is_number()
    }

    /// Returns `true` when the value is an `i32` or `f64`.
    #[inline(always)]
    pub const fn is_number(self) -> bool {
        self.0.wrapping_add(0x0001_0000_0000_0000) < 0xFFFA_0000_0000_0000
    }

    /// Extracts the `i32` payload without checking the tag.
    #[inline(always)]
    pub const fn as_i32_unchecked(self) -> i32 {
        self.0 as i32
    }

    /// Extracts the `i32` payload when present.
    #[inline(always)]
    pub const fn as_i32(self) -> Option<i32> {
        if self.is_i32() {
            Some(self.as_i32_unchecked())
        } else {
            None
        }
    }

    /// Packs a signed 32-bit integer.
    #[inline(always)]
    pub const fn from_i32(value: i32) -> Self {
        Self(TAG_INT32 | (value as u32 as u64))
    }

    /// Packs an `f64`, canonicalizing every NaN payload.
    #[inline]
    pub fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            return Self(CANON_NAN);
        }
        Self(value.to_bits())
    }

    /// Packs an arithmetic `f64` result without canonicalizing NaN on x86-64.
    /// Rust guarantees zero-payload quiet NaNs on x86-64, which stay below `TAG_SPECIAL`.
    #[inline(always)]
    pub(crate) fn from_arith_f64(value: f64) -> Self {
        #[cfg(all(target_arch = "x86_64", not(kani)))]
        {
            let bits = value.to_bits();
            debug_assert!(bits < TAG_SPECIAL);
            Self(bits)
        }
        #[cfg(not(all(target_arch = "x86_64", not(kani))))]
        {
            Self::from_f64(value)
        }
    }

    /// Packs a number as an `i32` when exact, else as a canonical `f64`. Comparing bits rejects
    /// `-0.0`, NaN, infinities, fractions, and out-of-range doubles without calling `fract`.
    #[inline]
    pub fn from_number(value: f64) -> Self {
        let int = value as i32;
        if f64::from(int).to_bits() == value.to_bits() {
            return Self::from_i32(int);
        }
        Self::from_f64(value)
    }

    /// Boxes an unsigned integer, as a double when it does not fit in an `i32`.
    #[inline]
    pub fn from_u32(value: u32) -> Self {
        match i32::try_from(value) {
            Ok(int) => Self::from_i32(int),
            Err(_) => Self::from_f64(f64::from(value)),
        }
    }

    /// Extracts the stored `f64` bits when the value is a number. Checking `is_f64` first saves a
    /// branch in hot arithmetic and comparison paths that already tested `both_i32`.
    #[inline]
    pub fn as_f64(self) -> Option<f64> {
        if self.is_f64() {
            return Some(f64::from_bits(self.0));
        }
        if self.is_i32() {
            return Some(f64::from(self.as_i32_unchecked()));
        }
        None
    }

    /// Extracts an `f64` assuming `self.is_number()` already succeeded. Callers that checked
    /// `is_number` avoid a second tag check and a synthetic `NaN` fallback.
    #[inline(always)]
    pub fn as_number_unchecked(self) -> f64 {
        if self.is_f64() {
            self.as_f64_unchecked()
        } else {
            f64::from(self.as_i32_unchecked())
        }
    }

    /// Extracts an `f64` assuming the value is already an `f64`.
    #[inline(always)]
    pub const fn as_f64_unchecked(self) -> f64 {
        f64::from_bits(self.0)
    }

    /// Returns `true` for `undefined` and `null`.
    #[inline(always)]
    pub const fn is_nullish(self) -> bool {
        (self.0 & !0x0001_0000_0000) == UNDEFINED_BITS
    }

    /// Returns `true` for everything that `== null` accepts, at the cost of `is_nullish`.
    #[inline(always)]
    pub const fn is_loosely_nullish(self) -> bool {
        (self.0 & LOOSELY_NULLISH_MASK) == UNDEFINED_BITS
    }

    /// Returns `true` for `true` and `false`.
    #[inline(always)]
    pub const fn is_bool(self) -> bool {
        (self.0 >> 1) == (FALSE_BITS >> 1)
    }

    /// Extracts a boolean payload when present.
    #[inline]
    pub const fn as_bool(self) -> Option<bool> {
        if self.is_bool() {
            Some(self.0 == TRUE_BITS)
        } else {
            None
        }
    }

    /// Returns `true` for `undefined`.
    #[inline(always)]
    pub const fn is_undefined(self) -> bool {
        self.0 == UNDEFINED_BITS
    }

    /// Returns `true` for `null`.
    #[inline(always)]
    pub const fn is_null(self) -> bool {
        self.0 == NULL_BITS
    }

    /// Returns `true` for the internal `EMPTY` sentinel.
    #[inline(always)]
    pub const fn is_empty(self) -> bool {
        self.0 == EMPTY_BITS
    }

    /// Returns `true` for the `gc_zeal` poison sentinel.
    #[inline(always)]
    pub const fn is_dead_poison(self) -> bool {
        (self.0 >> 48) == 0xFFFE
    }

    /// Returns `true` when the value has one of the four GC-managed tags.
    #[inline(always)]
    pub const fn is_gc_managed(self) -> bool {
        (self.0 >> 48).wrapping_sub(0xFFFA) < 4
    }

    /// Returns `true` when the value is an object handle.
    #[inline(always)]
    pub const fn is_object(self) -> bool {
        (self.0 >> 48) == 0xFFFD
    }

    /// Returns `true` for an object that converts to `true`, at the cost of `is_object`.
    #[inline(always)]
    pub const fn is_detectable_object(self) -> bool {
        (self.0 >> 47) == (TAG_OBJECT >> 47)
    }

    /// Returns `true` for an object like `document.all`.
    #[inline(always)]
    pub const fn is_undetectable(self) -> bool {
        (self.0 >> 47) == ((TAG_OBJECT | NULLISH_BIT) >> 47)
    }

    /// Returns `true` when the value is a string handle.
    #[inline(always)]
    pub const fn is_string(self) -> bool {
        (self.0 >> 48) == 0xFFFA
    }

    /// Returns `true` when the value is a symbol handle.
    #[inline(always)]
    pub const fn is_symbol(self) -> bool {
        (self.0 >> 48) == 0xFFFB
    }

    /// Returns `true` when the value is a bigint handle.
    #[inline(always)]
    pub const fn is_bigint(self) -> bool {
        (self.0 >> 48) == 0xFFFC
    }

    /// Packs a string handle.
    #[inline(always)]
    pub const fn from_string(id: StringId) -> Self {
        Self(TAG_STRING | id.0 as u64)
    }

    /// Extracts a string handle when present.
    #[inline]
    pub const fn as_string(self) -> Option<StringId> {
        if self.is_string() {
            Some(StringId((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    /// Packs a symbol handle.
    #[inline(always)]
    pub const fn from_symbol(id: SymbolId) -> Self {
        Self(TAG_SYMBOL | id.0 as u64)
    }

    /// Extracts a symbol handle when present.
    #[inline]
    pub const fn as_symbol(self) -> Option<SymbolId> {
        if self.is_symbol() {
            Some(SymbolId((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    /// Packs a bigint handle.
    #[inline(always)]
    pub const fn from_bigint(id: BigIntId) -> Self {
        Self(TAG_BIGINT | id.raw() as u64)
    }

    /// Extracts a bigint handle when present.
    #[inline]
    pub const fn as_bigint(self) -> Option<BigIntId> {
        if self.is_bigint() {
            BigIntId::from_raw((self.0 & PAYLOAD_MASK) as u32)
        } else {
            None
        }
    }

    /// Returns `true` when both values carry `TAG_BIGINT`.
    /// Compares both 16-bit tag prefixes with one branch.
    #[inline(always)]
    pub const fn both_bigint(a: Self, b: Self) -> bool {
        (((a.0 ^ TAG_BIGINT) | (b.0 ^ TAG_BIGINT)) >> 48) == 0
    }

    /// Extracts the raw one-based bigint slot index without checking the tag.
    /// Callers must verify `is_bigint` or `both_bigint` first.
    #[inline(always)]
    pub const fn bigint_raw_unchecked(self) -> u32 {
        self.0 as u32
    }

    /// Packs an object handle.
    #[inline(always)]
    pub const fn from_object(id: ObjectId) -> Self {
        Self(TAG_OBJECT | id.raw() as u64)
    }

    /// Packs an object that scripts take for `undefined`, except in strict comparisons. Only the
    /// value says so, not the object, so an embedder has to use this for it every time.
    #[inline(always)]
    pub const fn undetectable_object(id: ObjectId) -> Self {
        Self(TAG_OBJECT | NULLISH_BIT | id.raw() as u64)
    }

    /// Extracts an object handle when present.
    #[inline]
    pub const fn as_object(self) -> Option<ObjectId> {
        if self.is_object() {
            ObjectId::from_raw((self.0 & PAYLOAD_MASK) as u32)
        } else {
            None
        }
    }

    /// ECMAScript `SameValue`: NaN equals NaN and `+0` differs from `-0`.
    #[inline]
    pub fn same_value(a: Self, b: Self) -> bool {
        if a.is_number() && b.is_number() {
            return same_number(a, b, true);
        }
        a.0 == b.0
    }

    /// ECMAScript `SameValueZero`: NaN equals NaN and `+0` equals `-0`.
    #[inline]
    pub fn same_value_zero(a: Self, b: Self) -> bool {
        if a.is_number() && b.is_number() {
            return same_number(a, b, false);
        }
        a.0 == b.0
    }
}

#[inline]
fn is_negative_zero(value: f64) -> bool {
    value == 0.0 && value.is_sign_negative()
}

#[inline]
fn same_number(a: Value, b: Value, distinguish_zero: bool) -> bool {
    if Value::both_i32(a, b) {
        return a.0 == b.0;
    }
    if a.0 == b.0 {
        return true;
    }
    let left = a.as_number_unchecked();
    let right = b.as_number_unchecked();
    if left.is_nan() && right.is_nan() {
        return true;
    }
    if distinguish_zero && is_negative_zero(left) != is_negative_zero(right) {
        return false;
    }
    left == right
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_f64() {
            return write!(f, "f64({})", self.as_f64_unchecked());
        }
        if self.is_i32() {
            return write!(f, "i32({})", self.as_i32_unchecked());
        }
        if self.is_object() {
            return write!(f, "object({:?})", self.as_object());
        }
        if self.is_string() {
            return write!(f, "string({:?})", self.as_string());
        }
        if self.is_symbol() {
            return write!(f, "symbol({:?})", self.as_symbol());
        }
        if self.is_bigint() {
            return write!(f, "bigint({:?})", self.as_bigint());
        }
        if self.is_nullish() {
            return f.write_str(if self.is_null() { "null" } else { "undefined" });
        }
        if self.is_bool() {
            return write!(f, "bool({})", self.0 == TRUE_BITS);
        }
        if self.is_empty() {
            return f.write_str("EMPTY");
        }
        write!(f, "raw({:#018x})", self.0)
    }
}

/// Direct 16-byte-granule index into `Heap::cells`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ObjectId(pub NonZeroU32);

impl ObjectId {
    /// Builds an id from a nonzero raw granule index.
    #[inline(always)]
    pub const fn new(raw: NonZeroU32) -> Self {
        Self(raw)
    }

    /// Builds an id from a raw granule index, rejecting the reserved zero.
    #[inline]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match NonZeroU32::new(raw) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    /// Returns the raw granule index.
    #[inline(always)]
    pub const fn raw(self) -> u32 {
        self.0.get()
    }
}

const _: () = assert!(core::mem::size_of::<Value>() == 8);
const _: () = assert!(core::mem::size_of::<Option<ObjectId>>() == 4);

/// Unified string handle; `0` is `""`, `1..=128` are static 1-byte ASCII.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct StringId(pub u32);

impl Default for StringId {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl StringId {
    /// The empty string.
    pub const EMPTY: Self = Self(0);
    /// First dynamic (GC-managed) string id.
    pub const FIRST_DYNAMIC: u32 = 129;

    /// Returns `true` for the pre-allocated empty and ASCII strings.
    #[inline(always)]
    pub const fn is_static(self) -> bool {
        self.0 < Self::FIRST_DYNAMIC
    }

    /// Returns `true` when the handle requires GC marking.
    #[inline(always)]
    pub const fn is_gc_managed(self) -> bool {
        self.0 >= Self::FIRST_DYNAMIC
    }
}

/// Symbol handle; `0..32` are the well-known symbols.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct SymbolId(pub u32);

impl SymbolId {
    /// Number of reserved well-known symbols.
    pub const WELL_KNOWN_COUNT: u32 = 32;

    /// Returns `true` for a well-known symbol id.
    #[inline(always)]
    pub const fn is_well_known(self) -> bool {
        self.0 < Self::WELL_KNOWN_COUNT
    }

    /// Returns `true` when the handle requires GC marking.
    #[inline(always)]
    pub const fn is_gc_managed(self) -> bool {
        self.0 >= Self::WELL_KNOWN_COUNT
    }
}

/// Hidden-class identifier; sentinels occupy `0..=5`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ShapeId(pub u32);

/// Bytecode chunk handle reserved for the compiler and VM lanes.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ChunkId(pub NonZeroU32);

impl ChunkId {
    /// Builds a chunk id from a nonzero raw index.
    #[inline(always)]
    pub const fn new(raw: NonZeroU32) -> Self {
        Self(raw)
    }

    /// Its place in the table of chunks.
    /// Lists and bit sets that go by chunk start at zero, unlike the numbers.
    #[inline(always)]
    pub(crate) const fn index(self) -> usize {
        self.0.get() as usize - 1
    }

    #[inline]
    pub(crate) const fn from_index(index: usize) -> Self {
        Self(NonZeroU32::MIN.saturating_add(index as u32))
    }
}

/// One-based bigint arena handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct BigIntId(pub NonZeroU32);

/// One-based elements arena handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ElementsId(pub NonZeroU32);

/// Where an object has the values that do not fit in its cell, and how many it has room for.
/// `heap::outside` knows how the two share the number.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct OverflowId(pub NonZeroU32);

/// One-based dictionary object handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct DictId(pub NonZeroU32);

/// One-based upvalue cell handle.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct UpvalId(pub NonZeroU32);

macro_rules! nonzero_handle {
    ($name:ident) => {
        impl $name {
            /// Builds a handle from a nonzero raw index.
            #[inline(always)]
            pub const fn new(raw: NonZeroU32) -> Self {
                Self(raw)
            }

            /// Builds a handle from a raw index, rejecting zero.
            #[inline]
            pub const fn from_raw(raw: u32) -> Option<Self> {
                match NonZeroU32::new(raw) {
                    Some(value) => Some(Self(value)),
                    None => None,
                }
            }

            /// Returns the raw arena index.
            #[inline(always)]
            pub const fn raw(self) -> u32 {
                self.0.get()
            }
        }
    };
}

nonzero_handle!(BigIntId);
nonzero_handle!(ElementsId);
nonzero_handle!(OverflowId);
nonzero_handle!(DictId);
nonzero_handle!(UpvalId);

const _: () = assert!(core::mem::size_of::<Option<ChunkId>>() == 4);
const _: () = assert!(core::mem::size_of::<Option<BigIntId>>() == 4);
const _: () = assert!(core::mem::size_of::<Option<ElementsId>>() == 4);
const _: () = assert!(core::mem::size_of::<Option<OverflowId>>() == 4);
const _: () = assert!(core::mem::size_of::<Option<DictId>>() == 4);
const _: () = assert!(core::mem::size_of::<Option<UpvalId>>() == 4);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_bits_match_the_frozen_table() {
        assert_eq!(Value::UNDEFINED.to_bits(), 0xFFF9_8000_0000_0000);
        assert_eq!(Value::NULL.to_bits(), 0xFFF9_8001_0000_0000);
        assert_eq!(Value::FALSE.to_bits(), 0xFFF9_0002_0000_0000);
        assert_eq!(Value::TRUE.to_bits(), 0xFFF9_0002_0000_0001);
        assert_eq!(Value::EMPTY.to_bits(), 0xFFF9_0003_0000_0000);
        assert_eq!(Value::DEAD_POISON.to_bits(), 0xFFFE_DEAD_BEEF_CAFE);
        assert_eq!(Value::ZERO.to_bits(), 0xFFFF_0000_0000_0000);
    }

    #[test]
    fn only_an_undetectable_object_is_both_an_object_and_loosely_nullish() {
        let id = ObjectId::from_raw(u32::MAX).expect("id");
        let object = Value::from_object(id);
        let hidden = Value::undetectable_object(id);
        assert_eq!(hidden.as_object(), Some(id));
        assert_ne!(hidden, object);
        assert!(hidden.is_object() && hidden.is_undetectable() && hidden.is_gc_managed());
        assert!(!hidden.is_detectable_object() && !hidden.is_nullish() && !hidden.is_number());
        assert!(object.is_detectable_object() && !object.is_undetectable());
        for value in [Value::UNDEFINED, Value::NULL, hidden] {
            assert!(value.is_loosely_nullish(), "{value:?}");
        }
        for value in [
            object,
            Value::from_object(ObjectId::from_raw(1).expect("id")),
            Value::FALSE,
            Value::TRUE,
            Value::EMPTY,
            Value::DEAD_POISON,
            Value::ZERO,
            Value::from_i32(-1),
            Value::from_f64(f64::NEG_INFINITY),
            Value::from_f64(f64::NAN),
            Value::from_f64(-0.0),
            Value::from_string(StringId(u32::MAX)),
            Value::from_symbol(SymbolId(u32::MAX)),
            Value::from_bigint(BigIntId::from_raw(1).expect("id")),
        ] {
            assert!(!value.is_loosely_nullish(), "{value:?}");
            assert!(!value.is_undetectable(), "{value:?}");
        }
    }

    #[test]
    fn f64_roundtrip_preserves_bits_and_negative_zero() {
        for bits in [
            0x0000_0000_0000_0000u64,
            0x8000_0000_0000_0000,
            0x3FF8_0000_0000_0000,
            0xC05ED400_00000000,
            0x7FF0_0000_0000_0000,
            0xFFF0_0000_0000_0000,
            0x0000_0000_0000_0001,
        ] {
            let value = Value::from_f64(f64::from_bits(bits));
            assert!(value.is_f64());
            assert!(value.is_number());
            assert_eq!(value.to_bits(), bits);
            assert_eq!(value.as_f64_unchecked().to_bits(), bits);
        }
        assert!(Value::from_f64(0.0).is_f64());
        assert!(Value::from_f64(-0.0).is_f64());
        assert_ne!(Value::from_f64(0.0), Value::from_f64(-0.0));
    }

    #[test]
    fn raw_nan_payloads_canonicalize() {
        let nan_payloads = [
            0x7FF8_0000_0000_0001u64,
            0x7FF8_0000_0000_1234,
            0x7FF0_0000_0000_0001,
            0xFFF8_0000_0000_0001,
            0xFFFF_FFFF_FFFF_FFFF,
        ];
        for bits in nan_payloads {
            let value = Value::from_f64(f64::from_bits(bits));
            assert_eq!(value.to_bits(), CANON_NAN);
            assert!(value.is_f64());
            assert!(value.as_f64_unchecked().is_nan());
        }
    }

    #[test]
    fn int32_roundtrip_and_fast_predicates() {
        for value in [i32::MIN, -1, 0, 1, 42, i32::MAX] {
            let packed = Value::from_i32(value);
            assert!(packed.is_i32());
            assert!(packed.is_number());
            assert!(!packed.is_f64());
            assert_eq!(packed.as_i32_unchecked(), value);
            assert_eq!(packed.as_i32(), Some(value));
        }
        let left = Value::from_i32(7);
        let right = Value::from_i32(-9);
        assert!(Value::both_i32(left, right));
        assert!(!Value::both_i32(left, Value::from_f64(7.0)));
        assert!(!Value::both_i32(Value::from_f64(1.0), Value::from_f64(2.0)));
    }

    #[test]
    fn number_packing_prefers_i32_except_negative_zero() {
        assert_eq!(Value::from_number(0.0), Value::from_i32(0));
        assert_eq!(Value::from_number(-0.0), Value::from_f64(-0.0));
        assert_eq!(Value::from_number(1.5), Value::from_f64(1.5));
        assert_eq!(Value::from_number(2.0), Value::from_i32(2));
        assert_eq!(
            Value::from_number(-2_147_483_648.0),
            Value::from_i32(i32::MIN)
        );
        assert_eq!(
            Value::from_number(2_147_483_647.0),
            Value::from_i32(i32::MAX)
        );
        assert!(Value::from_number(2_147_483_648.0).is_f64());
        assert!(Value::from_number(f64::NAN).to_bits() == CANON_NAN);
        assert!(Value::from_number(f64::INFINITY).is_f64());
    }

    #[test]
    fn special_predicates_reject_adjacent_encodings() {
        assert!(Value::UNDEFINED.is_nullish());
        assert!(Value::NULL.is_nullish());
        assert!(Value::UNDEFINED.is_undefined());
        assert!(Value::NULL.is_null());
        assert!(!Value::FALSE.is_nullish());
        assert!(!Value::EMPTY.is_nullish());
        assert!(Value::FALSE.is_bool());
        assert!(Value::TRUE.is_bool());
        assert_eq!(Value::FALSE.as_bool(), Some(false));
        assert_eq!(Value::TRUE.as_bool(), Some(true));
        assert!(!Value::from_i32(1).is_bool());
        assert!(!Value::from_f64(1.0).is_bool());
        assert!(Value::EMPTY.is_empty());
        assert!(!Value::UNDEFINED.is_empty());
        assert!(!Value::UNDEFINED.is_number());
        assert!(!Value::TRUE.is_number());
        assert!(!Value::EMPTY.is_number());
    }

    #[test]
    fn handle_tags_roundtrip_without_overlap() {
        let object = ObjectId::from_raw(42).expect("42 is nonzero");
        let string = StringId(129);
        let symbol = SymbolId(32);
        let bigint = BigIntId::new(NonZeroU32::new(9).expect("9 is nonzero"));
        let values = [
            Value::from_object(object),
            Value::from_string(string),
            Value::from_symbol(symbol),
            Value::from_bigint(bigint),
        ];
        assert!(values[0].is_object());
        assert!(values[1].is_string());
        assert!(values[2].is_symbol());
        assert!(values[3].is_bigint());
        for value in values {
            assert!(value.is_gc_managed());
        }
        assert_eq!(Value::from_object(object).as_object(), Some(object));
        assert_eq!(Value::from_string(string).as_string(), Some(string));
        assert_eq!(Value::from_symbol(symbol).as_symbol(), Some(symbol));
        assert_eq!(Value::from_bigint(bigint).as_bigint(), Some(bigint));
        assert!(Value::from_object(object).is_object());
        assert!(Value::from_object(object).is_gc_managed());
        assert!(!Value::DEAD_POISON.is_gc_managed());
        assert!(Value::DEAD_POISON.is_dead_poison());
        assert!(!StringId(128).is_gc_managed());
        assert!(StringId(129).is_gc_managed());
        assert!(SymbolId(31).is_well_known());
        assert!(SymbolId(32).is_gc_managed());
    }

    #[test]
    fn same_value_and_same_value_zero_follow_ecmascript() {
        let nan = Value::from_f64(f64::NAN);
        let pos_zero = Value::from_f64(0.0);
        let neg_zero = Value::from_f64(-0.0);
        let int_zero = Value::from_i32(0);
        assert!(Value::same_value(nan, nan));
        assert!(Value::same_value_zero(nan, nan));
        assert!(!Value::same_value(pos_zero, neg_zero));
        assert!(Value::same_value_zero(pos_zero, neg_zero));
        assert!(Value::same_value(pos_zero, int_zero));
        assert!(!Value::same_value(neg_zero, int_zero));
        assert!(Value::same_value_zero(pos_zero, int_zero));
        assert!(!Value::same_value(Value::from_i32(1), Value::from_i32(2)));
        assert!(Value::same_value(Value::from_i32(1), Value::from_i32(1)));
        let first = Value::from_string(StringId(200));
        let second = Value::from_string(StringId(201));
        assert!(Value::same_value(first, first));
        assert!(!Value::same_value(first, second));
        assert!(!Value::same_value(Value::NULL, Value::UNDEFINED));
        assert!(Value::same_value(Value::EMPTY, Value::EMPTY));
    }

    #[test]
    fn same_value_treats_mixed_representations_of_zero_correctly() {
        let pos_zero = Value::from_f64(0.0);
        let neg_zero = Value::from_f64(-0.0);
        let int_zero = Value::from_i32(0);
        assert!(Value::same_value(pos_zero, int_zero));
        assert!(Value::same_value(int_zero, pos_zero));
        assert!(!Value::same_value(neg_zero, int_zero));
        assert!(!Value::same_value(int_zero, neg_zero));
        assert!(Value::same_value_zero(pos_zero, int_zero));
        assert!(Value::same_value_zero(neg_zero, int_zero));
        assert!(Value::same_value_zero(int_zero, neg_zero));
    }

    #[test]
    fn number_packing_boundaries_and_unboxing() {
        assert_eq!(Value::from_number(0.0), Value::from_i32(0));
        let neg_zero = Value::from_number(-0.0);
        assert!(neg_zero.is_f64());
        assert_eq!(neg_zero.to_bits(), (-0.0f64).to_bits());
        assert_eq!(
            Value::from_number(f64::from(i32::MIN)),
            Value::from_i32(i32::MIN)
        );
        assert_eq!(
            Value::from_number(f64::from(i32::MAX)),
            Value::from_i32(i32::MAX)
        );
        let out_of_range = [
            2_147_483_648.0,
            -2_147_483_649.0,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for input in out_of_range {
            let packed = Value::from_number(input);
            assert!(packed.is_f64());
            assert_eq!(packed.to_bits(), input.to_bits());
        }
        let nan_payloads = [
            0x7FF8_0000_0000_0001u64,
            0xFFF8_0000_0000_0042,
            0xFFFF_FFFF_FFFF_FFFF,
        ];
        for bits in nan_payloads {
            let packed = Value::from_number(f64::from_bits(bits));
            assert_eq!(packed.to_bits(), CANON_NAN);
        }
        let numbers = [
            Value::from_i32(i32::MIN),
            Value::from_i32(0),
            Value::from_i32(i32::MAX),
            Value::from_f64(-0.0),
            Value::from_f64(1.5),
            Value::from_f64(f64::INFINITY),
        ];
        for value in numbers {
            assert_eq!(value.as_f64(), Some(value.as_number_unchecked()));
        }
        for value in [
            Value::UNDEFINED,
            Value::NULL,
            Value::FALSE,
            Value::TRUE,
            Value::EMPTY,
        ] {
            assert_eq!(value.as_f64(), None);
        }
    }
}
