// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-monomorphized TypedArray element kernels and DataView/ArrayBuffer helpers.

pub mod data_view;

use core::cmp::Ordering;

use memchr::{memchr, memrchr};

use data_view::{to_int32, to_uint8_clamp};

pub use data_view::{f16_to_f64, f64_to_f16};

use crate::error::{ErrorKind, JsError};
use crate::heap::data::{ArrayBufferData, TypedArrayData};
use crate::value::Value;

type Buf = ArrayBufferData;
type View = TypedArrayData;
type Res<T> = Result<T, JsError>;

const DETACHED: &str = "detached ArrayBuffer";
const OOB: &str = "TypedArray view is out of bounds";
const INVALID_KIND: &str = "invalid TypedArray element kind";

/// Element kind of a TypedArray view; codes are stable indices `0..=11`.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TypedArrayKind {
    Int8 = 0,
    Uint8 = 1,
    Uint8Clamped = 2,
    Int16 = 3,
    Uint16 = 4,
    Int32 = 5,
    Uint32 = 6,
    Float32 = 7,
    Float64 = 8,
    Float16 = 9,
    BigInt64 = 10,
    BigUint64 = 11,
}

impl TypedArrayKind {
    /// Converts a stored kind byte back into a kind.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Int8),
            1 => Some(Self::Uint8),
            2 => Some(Self::Uint8Clamped),
            3 => Some(Self::Int16),
            4 => Some(Self::Uint16),
            5 => Some(Self::Int32),
            6 => Some(Self::Uint32),
            7 => Some(Self::Float32),
            8 => Some(Self::Float64),
            9 => Some(Self::Float16),
            10 => Some(Self::BigInt64),
            11 => Some(Self::BigUint64),
            _ => None,
        }
    }

    /// Returns the stable kind code stored in `TypedArrayData::kind`.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Returns the element size in bytes.
    pub const fn elem_size(self) -> u32 {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    /// Returns `true` for BigInt64 and BigUint64 views.
    pub const fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }
}

/// One typed element: numeric kinds use `f64`, bigint kinds keep exact integers.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TypedElement {
    Number(f64),
    BigInt(i64),
    BigUint(u64),
}

impl TypedElement {
    /// Converts a numeric element back to a JavaScript number `Value`.
    pub fn to_value(self) -> Option<Value> {
        match self {
            Self::Number(value) => Some(Value::from_number(value)),
            Self::BigInt(_) | Self::BigUint(_) => None,
        }
    }
}

pub(super) fn type_error(message: &'static str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

pub(super) fn range_error(message: &'static str) -> JsError {
    JsError::new(ErrorKind::RangeError, message)
}

pub(super) fn checked_view(buffer: &Buf, view: &View) -> Res<(TypedArrayKind, usize, usize)> {
    if buffer.detached {
        return Err(type_error(DETACHED));
    }
    let kind = TypedArrayKind::from_code(view.kind).ok_or_else(|| type_error(INVALID_KIND))?;
    let size = kind.elem_size() as usize;
    let length = view.length as usize;
    let byte_length = length.checked_mul(size).ok_or_else(|| type_error(OOB))?;
    let start = view.byte_offset as usize;
    let end = start
        .checked_add(byte_length)
        .ok_or_else(|| type_error(OOB))?;
    if end > buffer.bytes.len() {
        return Err(type_error(OOB));
    }
    Ok((kind, start, byte_length))
}

pub(super) fn element_from_bits(kind: TypedArrayKind, raw: u64) -> TypedElement {
    let number = match kind {
        TypedArrayKind::Int8 => f64::from(raw as u8 as i8),
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => f64::from(raw as u8),
        TypedArrayKind::Int16 => f64::from(raw as u16 as i16),
        TypedArrayKind::Uint16 => f64::from(raw as u16),
        TypedArrayKind::Int32 => f64::from(raw as u32 as i32),
        TypedArrayKind::Uint32 => f64::from(raw as u32),
        TypedArrayKind::Float16 => f16_to_f64(raw as u16),
        TypedArrayKind::Float32 => f64::from(f32::from_bits(raw as u32)),
        TypedArrayKind::Float64 => f64::from_bits(raw),
        TypedArrayKind::BigInt64 => return TypedElement::BigInt(raw as i64),
        TypedArrayKind::BigUint64 => return TypedElement::BigUint(raw),
    };
    TypedElement::Number(number)
}

fn number_bits(kind: TypedArrayKind, value: f64) -> Res<u64> {
    Ok(match kind {
        TypedArrayKind::Int8 | TypedArrayKind::Uint8 => u64::from(to_int32(value) as u8),
        TypedArrayKind::Uint8Clamped => u64::from(to_uint8_clamp(value)),
        TypedArrayKind::Int16 | TypedArrayKind::Uint16 => u64::from(to_int32(value) as u16),
        TypedArrayKind::Int32 | TypedArrayKind::Uint32 => u64::from(to_int32(value) as u32),
        TypedArrayKind::Float16 => u64::from(f64_to_f16(value)),
        TypedArrayKind::Float32 => u64::from((value as f32).to_bits()),
        TypedArrayKind::Float64 => value.to_bits(),
        TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64 => {
            return Err(type_error("cannot convert Number to BigInt element"));
        }
    })
}

pub(super) fn element_to_bits(kind: TypedArrayKind, element: TypedElement) -> Res<u64> {
    match (kind.is_bigint(), element) {
        (false, TypedElement::Number(value)) => number_bits(kind, value),
        (true, TypedElement::BigInt(value)) => Ok(value as u64),
        (true, TypedElement::BigUint(value)) => Ok(value),
        _ => Err(type_error("typed array element type mismatch")),
    }
}

pub(super) fn read_le(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0u64, |raw, &byte| (raw << 8) | u64::from(byte))
}

pub(super) fn write_le(bytes: &mut [u8], mut raw: u64) {
    for slot in bytes {
        *slot = raw as u8;
        raw >>= 8;
    }
}

/// Decodes an element from little-endian bytes of `kind`.
pub(crate) fn read_element_bytes(kind_code: u8, bytes: &[u8]) -> Option<TypedElement> {
    let kind = TypedArrayKind::from_code(kind_code)?;
    if bytes.len() != kind.elem_size() as usize {
        return None;
    }
    Some(element_from_bits(kind, read_le(bytes)))
}

/// Encodes an element into little-endian bytes of `kind`.
pub(crate) fn write_element_bytes(kind_code: u8, element: TypedElement, out: &mut [u8]) -> bool {
    let Some(kind) = TypedArrayKind::from_code(kind_code) else {
        return false;
    };
    if out.len() != kind.elem_size() as usize {
        return false;
    }
    let Ok(raw) = element_to_bits(kind, element) else {
        return false;
    };
    write_le(out, raw);
    true
}

/// Reads an in-bounds element from a view; out-of-range indices yield `None`.
pub fn get_elem(buffer: &Buf, view: &View, index: u32) -> Res<Option<TypedElement>> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    if index >= view.length {
        return Ok(None);
    }
    let size = kind.elem_size() as usize;
    let start = offset + index as usize * size;
    let raw = read_le(&buffer.bytes[start..start + size]);
    Ok(Some(element_from_bits(kind, raw)))
}

/// Writes an in-bounds element; returns `false` when the index is out of range.
pub fn set_elem(buffer: &mut Buf, view: &View, index: u32, value: TypedElement) -> Res<bool> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    if index >= view.length {
        return Ok(false);
    }
    let size = kind.elem_size() as usize;
    let start = offset + index as usize * size;
    let raw = element_to_bits(kind, value)?;
    write_le(&mut buffer.bytes[start..start + size], raw);
    Ok(true)
}

/// Fills elements in `[start, end)`, clamping both bounds to the view length.
pub fn fill(buffer: &mut Buf, view: &View, start: u32, end: u32, value: TypedElement) -> Res<()> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    let start = start.min(view.length) as usize;
    let end = end.min(view.length) as usize;
    if start >= end {
        return Ok(());
    }
    let size = kind.elem_size() as usize;
    let raw = element_to_bits(kind, value)?;
    let mut encoded = [0u8; 8];
    write_le(&mut encoded[..size], raw);
    let begin = offset + start * size;
    let finish = offset + end * size;
    if size == 1 {
        buffer.bytes[begin..finish].fill(encoded[0]);
        return Ok(());
    }
    for chunk in buffer.bytes[begin..finish].chunks_exact_mut(size) {
        chunk.copy_from_slice(&encoded[..size]);
    }
    Ok(())
}

/// Copies `count` elements like `memmove`, rejecting out-of-range spans.
pub fn copy_within(buffer: &mut Buf, view: &View, from: u32, to: u32, count: u32) -> Res<()> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    let from_end = from
        .checked_add(count)
        .ok_or_else(|| range_error("copyWithin overflow"))?;
    let to_end = to
        .checked_add(count)
        .ok_or_else(|| range_error("copyWithin overflow"))?;
    if from_end > view.length || to_end > view.length {
        return Err(range_error("copyWithin range is out of bounds"));
    }
    let size = kind.elem_size() as usize;
    let source = offset + from as usize * size;
    let target = offset + to as usize * size;
    let bytes = count as usize * size;
    buffer.bytes.copy_within(source..source + bytes, target);
    Ok(())
}

/// Copies same-kind element bytes into the view via slice `memcpy`.
pub fn set_from_slice(buffer: &mut Buf, view: &View, offset: u32, source: &[u8]) -> Res<()> {
    let (kind, start, _) = checked_view(buffer, view)?;
    let size = kind.elem_size() as usize;
    if !source.len().is_multiple_of(size) {
        return Err(range_error("source length is misaligned"));
    }
    let view_len = view.length as usize;
    let target_elem = offset as usize;
    if target_elem > view_len || source.len() / size > view_len - target_elem {
        return Err(range_error("source elements exceed the TypedArray bounds"));
    }
    let target = start + target_elem * size;
    buffer.bytes[target..target + source.len()].copy_from_slice(source);
    Ok(())
}

/// Reverses all elements in place, preserving buffer guard bytes.
pub fn reverse(buffer: &mut Buf, view: &View) -> Res<()> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    let size = kind.elem_size() as usize;
    let length = view.length as usize;
    for index in 0..length / 2 {
        let left = offset + index * size;
        let right = offset + (length - 1 - index) * size;
        swap_chunks(&mut buffer.bytes, left, right, size);
    }
    Ok(())
}

fn swap_chunks(bytes: &mut [u8], left: usize, right: usize, size: usize) {
    let mut temp = [0u8; 8];
    temp[..size].copy_from_slice(&bytes[left..left + size]);
    bytes.copy_within(right..right + size, left);
    bytes[right..right + size].copy_from_slice(&temp[..size]);
}

/// Finds the first element strictly equal to `value` at or after `from`.
pub fn index_of(buffer: &Buf, view: &View, value: TypedElement, from: u32) -> Res<Option<u32>> {
    search(buffer, view, value, from, false)
}

/// Finds the first element equal to `value` under SameValueZero at or after `from`.
pub fn includes(buffer: &Buf, view: &View, value: TypedElement, from: u32) -> Res<Option<u32>> {
    search(buffer, view, value, from, true)
}

/// Finds the last element strictly equal to `value` at or before `from`.
pub fn last_index_of(
    buffer: &Buf,
    view: &View,
    value: TypedElement,
    from: u32,
) -> Res<Option<u32>> {
    reverse_search(buffer, view, value, from, false)
}

fn search(
    buffer: &Buf,
    view: &View,
    value: TypedElement,
    from: u32,
    same_value_zero: bool,
) -> Res<Option<u32>> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    if from >= view.length {
        return Ok(None);
    }
    if kind.elem_size() == 1 {
        let Some(byte) = search_byte(kind, value) else {
            return Ok(None);
        };
        let start = offset + from as usize;
        let end = offset + view.length as usize;
        return Ok(memchr(byte, &buffer.bytes[start..end]).map(|rel| from + rel as u32));
    }
    let size = kind.elem_size() as usize;
    for index in from as usize..view.length as usize {
        let start = offset + index * size;
        let element = element_from_bits(kind, read_le(&buffer.bytes[start..start + size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(index as u32));
        }
    }
    Ok(None)
}

fn reverse_search(
    buffer: &Buf,
    view: &View,
    value: TypedElement,
    from: u32,
    same_value_zero: bool,
) -> Res<Option<u32>> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    if view.length == 0 {
        return Ok(None);
    }
    let last = from.min(view.length - 1);
    if kind.elem_size() == 1 {
        let Some(byte) = search_byte(kind, value) else {
            return Ok(None);
        };
        let end = offset + last as usize + 1;
        return Ok(memrchr(byte, &buffer.bytes[offset..end]).map(|rel| rel as u32));
    }
    let size = kind.elem_size() as usize;
    for index in (0..=last as usize).rev() {
        let start = offset + index * size;
        let element = element_from_bits(kind, read_le(&buffer.bytes[start..start + size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(index as u32));
        }
    }
    Ok(None)
}

fn search_byte(kind: TypedArrayKind, target: TypedElement) -> Option<u8> {
    let TypedElement::Number(value) = target else {
        return None;
    };
    match kind {
        TypedArrayKind::Int8 if (-128.0..=127.0).contains(&value) && value.fract() == 0.0 => {
            Some(value as i8 as u8)
        }
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped
            if (0.0..=255.0).contains(&value) && value.fract() == 0.0 =>
        {
            Some(value as u8)
        }
        _ => None,
    }
}

fn element_equal(left: TypedElement, right: TypedElement, same_value_zero: bool) -> bool {
    match (left, right) {
        (TypedElement::Number(a), TypedElement::Number(b)) => {
            a == b || (same_value_zero && a.is_nan() && b.is_nan())
        }
        (TypedElement::BigInt(a), TypedElement::BigInt(b)) => a == b,
        (TypedElement::BigUint(a), TypedElement::BigUint(b)) => a == b,
        (TypedElement::BigInt(a), TypedElement::BigUint(b)) => a >= 0 && a as u64 == b,
        (TypedElement::BigUint(a), TypedElement::BigInt(b)) => b >= 0 && a == b as u64,
        _ => false,
    }
}

/// Sorts elements ascending with `-0.0 < +0.0` and all `NaN` values last.
pub fn sort_numeric(buffer: &mut Buf, view: &View) -> Res<()> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    let size = kind.elem_size() as usize;
    let length = view.length as usize;
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        let start = offset + index * size;
        let raw = read_le(&buffer.bytes[start..start + size]);
        values.push(element_from_bits(kind, raw));
    }
    values.sort_by(|left, right| compare_elements(*left, *right));
    for (index, value) in values.into_iter().enumerate() {
        let start = offset + index * size;
        let raw = element_to_bits(kind, value)?;
        write_le(&mut buffer.bytes[start..start + size], raw);
    }
    Ok(())
}

fn compare_elements(left: TypedElement, right: TypedElement) -> Ordering {
    match (left, right) {
        (TypedElement::Number(a), TypedElement::Number(b)) => compare_numbers(a, b),
        (TypedElement::BigInt(a), TypedElement::BigInt(b)) => a.cmp(&b),
        (TypedElement::BigUint(a), TypedElement::BigUint(b)) => a.cmp(&b),
        _ => Ordering::Equal,
    }
}

fn compare_numbers(left: f64, right: f64) -> Ordering {
    match (left.is_nan(), right.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => left.total_cmp(&right),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Buf, Res, TypedArrayKind as K, TypedElement as E, View, copy_within as copy,
        fill as put_fill, get_elem as get, includes as has, index_of as find,
        last_index_of as rfind, reverse as rev, set_elem as set, set_from_slice as put,
        sort_numeric as sort,
    };
    use crate::error::ErrorKind::{self, RangeError, TypeError};

    fn mk_buf(bytes: Vec<u8>) -> Buf {
        Buf {
            bytes,
            detached: false,
        }
    }

    fn mk(kind: K, offset: u32, length: u32) -> View {
        View {
            byte_offset: offset,
            length,
            kind: kind.code(),
            ..View::default()
        }
    }

    fn n(value: f64) -> E {
        E::Number(value)
    }

    fn elem(kind: K, value: E) -> Option<E> {
        let mut buf = mk_buf(vec![0; 16]);
        let view = mk(kind, 0, 16 / kind.elem_size());
        set(&mut buf, &view, 0, value).unwrap();
        get(&buf, &view, 0).unwrap()
    }

    fn err<T: core::fmt::Debug>(result: Res<T>) -> ErrorKind {
        result.expect_err("expected error").kind
    }

    #[test]
    fn kind_codes_and_sizes_cover_all_twelve_kinds() {
        let sizes = [1u32, 1, 1, 2, 2, 4, 4, 4, 8, 2, 8, 8];
        for code in 0u8..12 {
            let kind = K::from_code(code).expect("valid kind code");
            assert_eq!(kind.code(), code);
            assert_eq!(kind.elem_size(), sizes[code as usize]);
            assert_eq!(kind.is_bigint(), code >= 10);
        }
        assert_eq!(K::from_code(12), None);
    }

    #[test]
    fn get_set_dispatch_covers_integers_clamped_float_bigint() {
        assert_eq!(elem(K::Int8, n(255.0)), Some(n(-1.0)));
        assert_eq!(elem(K::Uint8, n(-1.0)), Some(n(255.0)));
        assert_eq!(elem(K::Int16, n(-32768.0)), Some(n(-32768.0)));
        assert_eq!(elem(K::Uint16, n(65535.0)), Some(n(65535.0)));
        let min = n(f64::from(i32::MIN));
        assert_eq!(elem(K::Int32, n(2_147_483_648.0)), Some(min));
        assert_eq!(elem(K::Uint32, n(-1.0)), Some(n(4_294_967_295.0)));
        assert_eq!(elem(K::Float16, n(-1.5)), Some(n(-1.5)));
        assert_eq!(elem(K::Float32, n(0.1)), Some(n(f64::from(0.1f32))));
        let neg_zero = elem(K::Float64, n(-0.0)).unwrap().to_value().unwrap();
        assert_eq!(neg_zero.to_bits(), (-0.0f64).to_bits());
        assert_eq!(elem(K::BigInt64, E::BigInt(-5)), Some(E::BigInt(-5)));
        let max = E::BigUint(u64::MAX);
        assert_eq!(elem(K::BigUint64, max), Some(max));
        assert_eq!(elem(K::Uint8Clamped, n(0.5)), Some(n(0.0)));
        assert_eq!(elem(K::Uint8Clamped, n(1.5)), Some(n(2.0)));
        assert_eq!(elem(K::Uint8Clamped, n(2.5)), Some(n(2.0)));
        assert_eq!(elem(K::Uint8Clamped, n(f64::NAN)), Some(n(0.0)));
    }

    #[test]
    fn out_of_bounds_and_detached_access_follow_typed_array_rules() {
        let buf = mk_buf(vec![0; 8]);
        let view = mk(K::Uint8, 0, 4);
        assert_eq!(get(&buf, &view, 4).unwrap(), None);
        let mut buf = mk_buf(vec![0; 8]);
        assert!(!set(&mut buf, &view, 4, n(1.0)).unwrap());
        assert!(set(&mut buf, &view, 0, n(1.0)).unwrap());
        assert_eq!(err(set(&mut buf, &view, 0, E::BigInt(1))), TypeError);
        let mut detached = mk_buf(vec![0; 8]);
        detached.detached = true;
        assert_eq!(err(get(&detached, &view, 0)), TypeError);
        let oob = mk(K::Uint16, 7, 1);
        assert_eq!(err(get(&buf, &oob, 0)), TypeError);
    }

    #[test]
    fn fill_copy_within_slice_and_reverse_preserve_guards() {
        let mut buf = mk_buf(vec![0xCC; 32]);
        buf.bytes[4..20].fill(0);
        let view = mk(K::Uint32, 4, 4);
        put_fill(&mut buf, &view, 1, 3, n(7.0)).unwrap();
        assert_eq!(get(&buf, &view, 1).unwrap(), Some(n(7.0)));
        assert_eq!(get(&buf, &view, 2).unwrap(), Some(n(7.0)));
        put(&mut buf, &view, 0, &[1, 0, 0, 0, 2, 0, 0, 0]).unwrap();
        copy(&mut buf, &view, 0, 1, 2).unwrap();
        rev(&mut buf, &view).unwrap();
        let expected = [0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
        assert_eq!(&buf.bytes[4..20], &expected);
        assert_eq!(&buf.bytes[..4], &[0xCC; 4][..]);
        assert_eq!(&buf.bytes[20..], &[0xCC; 12][..]);
        assert_eq!(err(copy(&mut buf, &view, 3, 0, 2)), RangeError);
        assert_eq!(err(put(&mut buf, &view, 0, &[1, 2, 3])), RangeError);
        assert_eq!(err(put(&mut buf, &view, 3, &[0; 8])), RangeError);
    }

    #[test]
    fn search_uses_memchr_for_bytes_and_handles_nan_bigints() {
        let mut buf = mk_buf(vec![0; 40]);
        let bytes = mk(K::Uint8, 0, 5);
        put(&mut buf, &bytes, 0, &[1, 2, 3, 2, 1]).unwrap();
        assert_eq!(find(&buf, &bytes, n(2.0), 0).unwrap(), Some(1));
        assert_eq!(find(&buf, &bytes, n(2.0), 2).unwrap(), Some(3));
        assert_eq!(has(&buf, &bytes, n(9.0), 0).unwrap(), None);
        assert_eq!(rfind(&buf, &bytes, n(2.0), 4).unwrap(), Some(3));
        assert_eq!(rfind(&buf, &bytes, n(2.0), 2).unwrap(), Some(1));
        assert_eq!(rfind(&buf, &bytes, n(2.0), 0).unwrap(), None);
        let signed = mk(K::Int8, 0, 3);
        put(&mut buf, &signed, 0, &[0x7F, 0x80, 0x00]).unwrap();
        assert_eq!(find(&buf, &signed, n(-128.0), 0).unwrap(), Some(1));
        let floats = mk(K::Float64, 0, 5);
        for (index, value) in [f64::NAN, -0.0, 0.0, 1.5, f64::NAN].into_iter().enumerate() {
            set(&mut buf, &floats, index as u32, n(value)).unwrap();
        }
        assert_eq!(find(&buf, &floats, n(f64::NAN), 0).unwrap(), None);
        assert_eq!(has(&buf, &floats, n(f64::NAN), 0).unwrap(), Some(0));
        assert_eq!(find(&buf, &floats, n(0.0), 0).unwrap(), Some(1));
        assert_eq!(find(&buf, &floats, n(1.5), 4).unwrap(), None);
        assert_eq!(rfind(&buf, &floats, n(f64::NAN), 4).unwrap(), None);
        assert_eq!(rfind(&buf, &floats, n(0.0), 4).unwrap(), Some(2));
        assert_eq!(rfind(&buf, &floats, n(0.0), 1).unwrap(), Some(1));
    }

    #[test]
    fn sort_numeric_orders_signed_zero_and_nan_last() {
        let mut buf = mk_buf(vec![0; 56]);
        let view = mk(K::Float64, 0, 7);
        let input = [f64::NAN, 1.0, -0.0, 0.0, -2.0, f64::NAN, 3.0];
        for (index, value) in input.into_iter().enumerate() {
            set(&mut buf, &view, index as u32, n(value)).unwrap();
        }
        sort(&mut buf, &view).unwrap();
        assert_eq!(get(&buf, &view, 0).unwrap(), Some(n(-2.0)));
        assert_eq!(&buf.bytes[8..16], &(-0.0f64).to_bits().to_le_bytes());
        assert_eq!(&buf.bytes[16..24], &0.0f64.to_bits().to_le_bytes());
        assert!(matches!(get(&buf, &view, 5).unwrap(), Some(E::Number(x)) if x.is_nan()));
        let mut bigs = mk_buf([3i64, -5].iter().flat_map(|v| v.to_le_bytes()).collect());
        let big_view = mk(K::BigInt64, 0, 2);
        sort(&mut bigs, &big_view).unwrap();
        assert_eq!(get(&bigs, &big_view, 0).unwrap(), Some(E::BigInt(-5)));
    }
}
