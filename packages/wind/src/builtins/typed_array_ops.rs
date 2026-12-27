// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-monomorphized TypedArray element kernels and DataView/ArrayBuffer helpers.

pub mod data_view;

use memchr::{memchr, memrchr};

use data_view::{f16_to_f64, f64_to_f16, to_uint8_clamp};

use crate::builtins::number_ops::to_int32;
use crate::error::{ErrorKind, JsError};
use crate::heap::data::{ArrayBufferData, TypedArrayData};
use crate::value::Value;

type Buf = ArrayBufferData;
type View = TypedArrayData;
type Res<T> = Result<T, JsError>;

const DETACHED: &str = "detached ArrayBuffer";
pub(super) const OOB: &str = "TypedArray view is out of bounds";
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

#[derive(Clone, Copy)]
pub(crate) struct KindMeta {
    pub(crate) kind: TypedArrayKind,
    pub(crate) name: &'static str,
    size: u32,
    bigint: bool,
}

const fn meta(kind: TypedArrayKind, name: &'static str, size: u32, bigint: bool) -> KindMeta {
    KindMeta {
        kind,
        name,
        size,
        bigint,
    }
}

/// Kind metadata indexed by the stable kind code stored in `TypedArrayData::kind`.
pub(crate) const KIND_TABLE: [KindMeta; 12] = [
    meta(TypedArrayKind::Int8, "Int8Array", 1, false),
    meta(TypedArrayKind::Uint8, "Uint8Array", 1, false),
    meta(TypedArrayKind::Uint8Clamped, "Uint8ClampedArray", 1, false),
    meta(TypedArrayKind::Int16, "Int16Array", 2, false),
    meta(TypedArrayKind::Uint16, "Uint16Array", 2, false),
    meta(TypedArrayKind::Int32, "Int32Array", 4, false),
    meta(TypedArrayKind::Uint32, "Uint32Array", 4, false),
    meta(TypedArrayKind::Float32, "Float32Array", 4, false),
    meta(TypedArrayKind::Float64, "Float64Array", 8, false),
    meta(TypedArrayKind::Float16, "Float16Array", 2, false),
    meta(TypedArrayKind::BigInt64, "BigInt64Array", 8, true),
    meta(TypedArrayKind::BigUint64, "BigUint64Array", 8, true),
];

impl TypedArrayKind {
    /// Converts a stored kind byte back into a kind.
    pub const fn from_code(code: u8) -> Option<Self> {
        if (code as usize) < KIND_TABLE.len() {
            Some(KIND_TABLE[code as usize].kind)
        } else {
            None
        }
    }

    /// Returns the stable kind code stored in `TypedArrayData::kind`.
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Returns the constructor name for this kind.
    pub const fn name(self) -> &'static str {
        KIND_TABLE[self as usize].name
    }

    /// Returns the element size in bytes.
    pub const fn elem_size(self) -> u32 {
        KIND_TABLE[self as usize].size
    }

    /// Returns `true` for BigInt64 and BigUint64 views.
    pub const fn is_bigint(self) -> bool {
        KIND_TABLE[self as usize].bigint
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

pub(super) fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

pub(super) fn range_error(message: &str) -> JsError {
    JsError::new(ErrorKind::RangeError, message)
}

pub(super) fn checked_view(buffer: &Buf, view: &View) -> Res<(TypedArrayKind, usize, usize)> {
    if buffer.is_detached() {
        return Err(type_error(DETACHED));
    }
    let kind = TypedArrayKind::from_code(view.kind).ok_or_else(|| type_error(INVALID_KIND))?;
    let byte_length = view_byte_length(kind, view, buffer.len())?;
    Ok((kind, view.byte_offset as usize, byte_length))
}

/// Validates a view's byte span against a backing buffer of `buffer_len` bytes.
pub(super) fn view_byte_length(kind: TypedArrayKind, view: &View, buffer_len: usize) -> Res<usize> {
    let size = kind.elem_size() as usize;
    let byte_length = (view.length as usize)
        .checked_mul(size)
        .ok_or_else(|| type_error(OOB))?;
    let end = (view.byte_offset as usize)
        .checked_add(byte_length)
        .ok_or_else(|| type_error(OOB))?;
    if end > buffer_len {
        return Err(type_error(OOB));
    }
    Ok(byte_length)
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

pub(crate) fn number_bits(kind: TypedArrayKind, value: f64) -> Res<u64> {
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
    let bytes = buffer.owned().ok_or_else(|| type_error(OOB))?;
    let raw = read_le(&bytes[start..start + size]);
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
    let bytes = buffer.owned_mut().ok_or_else(|| type_error(OOB))?;
    write_le(&mut bytes[start..start + size], raw);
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
    let bytes = buffer.owned_mut().ok_or_else(|| type_error(OOB))?;
    let span = &mut bytes[offset + start * size..offset + end * size];
    match size {
        1 => span.fill(raw as u8),
        2 => fill_chunks(span, (raw as u16).to_le_bytes()),
        4 => fill_chunks(span, (raw as u32).to_le_bytes()),
        _ => fill_chunks(span, raw.to_le_bytes()),
    }
    Ok(())
}

fn fill_chunks<const N: usize>(span: &mut [u8], chunk: [u8; N]) {
    for slot in span.chunks_exact_mut(N) {
        slot.copy_from_slice(&chunk);
    }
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
    let owned = buffer.owned_mut().ok_or_else(|| type_error(OOB))?;
    owned.copy_within(source..source + bytes, target);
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
    let bytes = buffer.owned_mut().ok_or_else(|| type_error(OOB))?;
    bytes[target..target + source.len()].copy_from_slice(source);
    Ok(())
}

/// Reverses all elements in place, preserving buffer guard bytes.
pub fn reverse(buffer: &mut Buf, view: &View) -> Res<()> {
    let (kind, offset, byte_length) = checked_view(buffer, view)?;
    let size = kind.elem_size() as usize;
    let bytes = buffer.owned_mut().ok_or_else(|| type_error(OOB))?;
    reverse_span(&mut bytes[offset..offset + byte_length], size);
    Ok(())
}

/// Reverses element-sized chunks within `span` in place.
pub(super) fn reverse_span(span: &mut [u8], size: usize) {
    let count = span.len() / size;
    for index in 0..count / 2 {
        let left = index * size;
        let right = (count - 1 - index) * size;
        let (low, high) = span.split_at_mut(right);
        low[left..left + size].swap_with_slice(&mut high[..size]);
    }
}

fn swap_chunks(bytes: &mut [u8], left: usize, right: usize, size: usize) {
    let mut temp = [0u8; 8];
    temp[..size].copy_from_slice(&bytes[left..left + size]);
    bytes.copy_within(right..right + size, left);
    bytes[right..right + size].copy_from_slice(&temp[..size]);
}

/// Finds the first element strictly equal to `value` at or after `from`.
pub fn index_of(buffer: &Buf, view: &View, value: TypedElement, from: u32) -> Res<Option<u32>> {
    find_match(buffer, view, value, from, false, false)
}

/// Finds the first element equal to `value` under SameValueZero at or after `from`.
pub fn includes(buffer: &Buf, view: &View, value: TypedElement, from: u32) -> Res<Option<u32>> {
    find_match(buffer, view, value, from, true, false)
}

/// Finds the last element strictly equal to `value` at or before `from`.
pub fn last_index_of(
    buffer: &Buf,
    view: &View,
    value: TypedElement,
    from: u32,
) -> Res<Option<u32>> {
    find_match(buffer, view, value, from, false, true)
}

/// Scans `view` for `value` forward or backward, using `memchr` for byte kinds.
fn find_match(
    buffer: &Buf,
    view: &View,
    value: TypedElement,
    from: u32,
    same_value_zero: bool,
    reverse: bool,
) -> Res<Option<u32>> {
    let (kind, offset, _) = checked_view(buffer, view)?;
    let length = view.length as usize;
    if length == 0 {
        return Ok(None);
    }
    let (first, last) = if reverse {
        (0, from.min(view.length - 1) as usize)
    } else if from >= view.length {
        return Ok(None);
    } else {
        (from as usize, length - 1)
    };
    let bytes = buffer.owned().ok_or_else(|| type_error(OOB))?;
    if kind.elem_size() == 1 {
        let Some(byte) = search_byte(kind, value) else {
            return Ok(None);
        };
        if reverse {
            let end = offset + last + 1;
            return Ok(memrchr(byte, &bytes[offset..end]).map(|rel| rel as u32));
        }
        let end = offset + length;
        return Ok(memchr(byte, &bytes[offset + first..end]).map(|rel| (first + rel) as u32));
    }
    let size = kind.elem_size() as usize;
    let stop = if reverse { first } else { last };
    let mut index = if reverse { last } else { first };
    loop {
        let start = offset + index * size;
        let element = element_from_bits(kind, read_le(&bytes[start..start + size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(index as u32));
        }
        if index == stop {
            return Ok(None);
        }
        index = if reverse { index - 1 } else { index + 1 };
    }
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
    if length < 2 {
        return Ok(());
    }
    let owned = buffer.owned_mut().ok_or_else(|| type_error(OOB))?;
    let span = owned
        .get_mut(offset..offset + length * size)
        .ok_or_else(|| type_error(OOB))?;
    match kind {
        TypedArrayKind::Int8 => sort_bytes(span, true),
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => sort_bytes(span, false),
        TypedArrayKind::Int16 => sort_integers(span, length, 2, true)?,
        TypedArrayKind::Uint16 => sort_integers(span, length, 2, false)?,
        TypedArrayKind::Float16 => sort_float(span, 2, 0x7C00, 0x03FF, 0x8000)?,
        TypedArrayKind::Int32 => sort_integers(span, length, 4, true)?,
        TypedArrayKind::Uint32 => sort_integers(span, length, 4, false)?,
        TypedArrayKind::Float32 => sort_float(span, 4, 0x7F80_0000, 0x007F_FFFF, 0x8000_0000)?,
        TypedArrayKind::Float64 => sort_float(
            span,
            8,
            0x7FF0_0000_0000_0000,
            0x000F_FFFF_FFFF_FFFF,
            0x8000_0000_0000_0000,
        )?,
        TypedArrayKind::BigInt64 => sort_integers(span, length, 8, true)?,
        TypedArrayKind::BigUint64 => sort_integers(span, length, 8, false)?,
    }
    Ok(())
}

fn sort_bytes(span: &mut [u8], signed: bool) {
    let mut counts = [0usize; 256];
    for &byte in span.iter() {
        counts[byte as usize] += 1;
    }
    let mut pos = 0;
    if signed {
        for value in i8::MIN..=i8::MAX {
            let byte = value as u8;
            let count = counts[byte as usize];
            if count > 0 {
                span[pos..pos + count].fill(byte);
                pos += count;
            }
        }
    } else {
        for byte in u8::MIN..=u8::MAX {
            let count = counts[byte as usize];
            if count > 0 {
                span[pos..pos + count].fill(byte);
                pos += count;
            }
        }
    }
}

fn sort_integers(span: &mut [u8], length: usize, size: usize, signed: bool) -> Res<()> {
    let sign = if signed { 1u64 << (size * 8 - 1) } else { 0 };
    sort_by_key(span, size, length, |raw| raw ^ sign, |key| key ^ sign)
}

/// Sorts the first `active` chunks of `span` through `to_key`/`from_key`.
fn sort_by_key(
    span: &mut [u8],
    size: usize,
    active: usize,
    to_key: impl Fn(u64) -> u64,
    from_key: impl Fn(u64) -> u64,
) -> Res<()> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(active)
        .map_err(|_| range_error("ArrayBuffer allocation failed"))?;
    let active = &mut span[..active * size];
    for chunk in active.chunks_exact(size) {
        values.push(to_key(read_le(chunk)));
    }
    crate::cold_sort::cold_sort_u64(&mut values);
    for (chunk, value) in active.chunks_exact_mut(size).zip(values.iter()) {
        write_le(chunk, from_key(*value));
    }
    Ok(())
}

/// Sorts IEEE-754 bit patterns ascending with `-0.0 < +0.0` and all NaNs last.
fn sort_float(span: &mut [u8], size: usize, exp: u64, mant: u64, sign: u64) -> Res<()> {
    let mask = if size == 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    };
    let is_nan = |bits: u64| (bits & exp) == exp && (bits & mant) != 0;
    let mut finite = 0;
    for index in 0..span.len() / size {
        let start = index * size;
        if is_nan(read_le(&span[start..start + size])) {
            continue;
        }
        if finite != index {
            swap_chunks(span, finite * size, start, size);
        }
        finite += 1;
    }
    let flip = |bits: u64| {
        if bits & sign != 0 {
            !bits & mask
        } else {
            bits ^ sign
        }
    };
    let unflip = |bits: u64| {
        if bits & sign != 0 {
            bits ^ sign
        } else {
            !bits & mask
        }
    };
    sort_by_key(span, size, finite, flip, unflip)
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
        Buf::new(bytes)
    }

    fn owned_bytes(buffer: &Buf) -> &[u8] {
        buffer.owned().expect("owned buffer")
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
        detached.detach();
        assert_eq!(err(get(&detached, &view, 0)), TypeError);
        let oob = mk(K::Uint16, 7, 1);
        assert_eq!(err(get(&buf, &oob, 0)), TypeError);
    }

    #[test]
    fn fill_copy_within_slice_and_reverse_preserve_guards() {
        let mut buf = mk_buf(vec![0xCC; 32]);
        buf.owned_mut().expect("owned")[4..20].fill(0);
        let view = mk(K::Uint32, 4, 4);
        put_fill(&mut buf, &view, 1, 3, n(7.0)).unwrap();
        assert_eq!(get(&buf, &view, 1).unwrap(), Some(n(7.0)));
        assert_eq!(get(&buf, &view, 2).unwrap(), Some(n(7.0)));
        put(&mut buf, &view, 0, &[1, 0, 0, 0, 2, 0, 0, 0]).unwrap();
        copy(&mut buf, &view, 0, 1, 2).unwrap();
        rev(&mut buf, &view).unwrap();
        let expected = [0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
        assert_eq!(&owned_bytes(&buf)[4..20], &expected);
        assert_eq!(&owned_bytes(&buf)[..4], &[0xCC; 4][..]);
        assert_eq!(&owned_bytes(&buf)[20..], &[0xCC; 12][..]);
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
        assert_eq!(
            &owned_bytes(&buf)[8..16],
            &(-0.0f64).to_bits().to_le_bytes()
        );
        assert_eq!(&owned_bytes(&buf)[16..24], &0.0f64.to_bits().to_le_bytes());
        assert!(matches!(get(&buf, &view, 5).unwrap(), Some(E::Number(x)) if x.is_nan()));
        let mut bigs = mk_buf([3i64, -5].iter().flat_map(|v| v.to_le_bytes()).collect());
        let big_view = mk(K::BigInt64, 0, 2);
        sort(&mut bigs, &big_view).unwrap();
        assert_eq!(get(&bigs, &big_view, 0).unwrap(), Some(E::BigInt(-5)));
    }

    fn test_order(a: E, b: E) -> core::cmp::Ordering {
        use core::cmp::Ordering;
        match (a, b) {
            (E::Number(x), E::Number(y)) => {
                if x.is_nan() && y.is_nan() {
                    Ordering::Equal
                } else if x.is_nan() {
                    Ordering::Greater
                } else if y.is_nan() {
                    Ordering::Less
                } else {
                    x.total_cmp(&y)
                }
            }
            (E::BigInt(x), E::BigInt(y)) => x.cmp(&y),
            (E::BigUint(x), E::BigUint(y)) => x.cmp(&y),
            _ => Ordering::Equal,
        }
    }

    fn same_element(a: E, b: E) -> bool {
        match (a, b) {
            (E::Number(x), E::Number(y)) => {
                (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits()
            }
            (E::BigInt(x), E::BigInt(y)) => x == y,
            (E::BigUint(x), E::BigUint(y)) => x == y,
            _ => false,
        }
    }

    #[test]
    fn sort_numeric_handles_all_kinds_offsets_guards_and_tiny_or_empty_views() {
        let nums = |values: &[f64]| values.iter().map(|&value| n(value)).collect::<Vec<E>>();
        let bigs = |values: &[i64]| {
            values
                .iter()
                .map(|&value| E::BigInt(value))
                .collect::<Vec<E>>()
        };
        let bigu = |values: &[u64]| {
            values
                .iter()
                .map(|&value| E::BigUint(value))
                .collect::<Vec<E>>()
        };
        let range = |min: f64, max: f64| nums(&[min, max, 0.0, -1.0, max]);
        let ext = |max: f64| nums(&[max, 0.0, 1.0, 0.0, max]);
        let floats = nums(&[f64::NAN, 1.5, -0.0, 0.0, -2.0, f64::NAN, 3.0]);
        let cases: [(K, Vec<E>); 12] = [
            (K::Int8, nums(&[127.0, -128.0, 0.0, -1.0, 127.0, -128.0])),
            (K::Uint8, nums(&[255.0, 0.0, 1.0, 0.0, 255.0, 1.0])),
            (K::Uint8Clamped, nums(&[255.0, 0.0, 1.0, 0.0, 255.0, 1.0])),
            (K::Int16, range(f64::from(i16::MIN), f64::from(i16::MAX))),
            (K::Uint16, ext(f64::from(u16::MAX))),
            (K::Int32, range(f64::from(i32::MIN), f64::from(i32::MAX))),
            (K::Uint32, ext(f64::from(u32::MAX))),
            (K::Float32, floats.clone()),
            (K::Float64, floats.clone()),
            (K::Float16, floats.clone()),
            (K::BigInt64, bigs(&[i64::MAX, i64::MIN, 0, -1, i64::MAX])),
            (K::BigUint64, bigu(&[u64::MAX, 0, 1, 0, u64::MAX])),
        ];
        let guard = 8usize;
        for (kind, input) in cases {
            let size = kind.elem_size() as usize;
            let total = guard + input.len() * size + guard;
            let mut buf = mk_buf(vec![0xCC; total]);
            let view = mk(kind, guard as u32, input.len() as u32);
            for (index, &value) in input.iter().enumerate() {
                set(&mut buf, &view, index as u32, value).unwrap();
            }
            let mut expected = Vec::new();
            for index in 0..input.len() {
                expected.push(get(&buf, &view, index as u32).unwrap().unwrap());
            }
            expected.sort_unstable_by(|a, b| test_order(*a, *b));
            sort(&mut buf, &view).unwrap();
            let mut actual = Vec::new();
            for index in 0..input.len() {
                actual.push(get(&buf, &view, index as u32).unwrap().unwrap());
            }
            assert_eq!(actual.len(), expected.len(), "{kind:?}");
            for (index, pair) in actual.iter().zip(expected.iter()).enumerate() {
                assert!(same_element(*pair.0, *pair.1), "{kind:?} at {index}");
                if index > 0 {
                    assert_ne!(
                        test_order(actual[index - 1], actual[index]),
                        core::cmp::Ordering::Greater,
                        "{kind:?} at {index}"
                    );
                }
            }
            assert_eq!(
                &owned_bytes(&buf)[..guard],
                &vec![0xCC; guard][..],
                "{kind:?}"
            );
            let tail = guard + input.len() * size;
            assert_eq!(
                &owned_bytes(&buf)[tail..],
                &vec![0xCC; guard][..],
                "{kind:?}"
            );

            let mut tiny = mk_buf(vec![0xCC; guard * 2 + size]);
            let one = mk(kind, guard as u32, 1);
            set(&mut tiny, &one, 0, input[0]).unwrap();
            let kept = get(&tiny, &one, 0).unwrap().unwrap();
            sort(&mut tiny, &one).unwrap();
            assert!(same_element(get(&tiny, &one, 0).unwrap().unwrap(), kept));
            let empty = mk(kind, guard as u32, 0);
            sort(&mut tiny, &empty).unwrap();
            assert_eq!(
                &owned_bytes(&tiny)[..guard],
                &vec![0xCC; guard][..],
                "{kind:?}"
            );
            assert_eq!(
                &owned_bytes(&tiny)[guard + size..],
                &vec![0xCC; guard][..],
                "{kind:?}"
            );
        }
    }
}
