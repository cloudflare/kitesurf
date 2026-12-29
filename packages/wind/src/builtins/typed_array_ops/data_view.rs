// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DataView endian reads/writes, ArrayBuffer lifecycle helpers, and scalar codecs.

use alloc::vec::Vec;

use memchr::{memchr, memrchr};

use crate::platform::math;

use super::{
    Buf, DETACHED, OOB, Res, TypedArrayKind, TypedElement, View, checked_view, element_from_bits,
    element_to_bits, range_error, read_le, type_error, write_le,
};

const OFFSET_OOB: &str = "Offset is outside the bounds of the DataView";
const DATA_VIEW_OOB: &str = "DataView is out of bounds";
const ALLOC_FAILED: &str = "ArrayBuffer allocation failed";
const MAX_LENGTH: &str = "new ArrayBuffer length exceeds maxByteLength";

/// Converts binary16 bits to an exact `f64`, preserving signed zero.
pub(super) fn f16_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = (bits >> 10) & 0x1F;
    let mantissa = bits & 0x3FF;
    match (exponent, mantissa) {
        (0, 0) => 0.0 * sign,
        (0, _) => sign * f64::from(mantissa) * math::powi(2.0, -24),
        (31, 0) => f64::INFINITY * sign,
        (31, _) => f64::NAN,
        _ => {
            sign * (1.0 + f64::from(mantissa) / 1024.0) * math::powi(2.0, i32::from(exponent) - 15)
        }
    }
}

/// Rounds an `f64` to binary16 bits with round-to-nearest-even.
pub(super) fn f64_to_f16(value: f64) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exponent = ((bits >> 52) & 0x7FF) as i32;
    let mantissa = bits & 0x000F_FFFF_FFFF_FFFF;
    if exponent == 0x7FF {
        return sign | if mantissa == 0 { 0x7C00 } else { 0x7E00 };
    }
    if exponent == 0 {
        return sign;
    }
    let unbiased = exponent - 1023;
    if unbiased > 15 {
        return sign | 0x7C00;
    }
    let significand = (1u64 << 52) | mantissa;
    if unbiased < -14 {
        let rounded = if unbiased < -25 {
            0
        } else {
            round_shift_even(significand, (28 - unbiased) as u32)
        };
        return sign | rounded as u16;
    }
    let rounded = round_shift_even(significand, 42);
    if rounded == 2048 {
        return if unbiased == 15 {
            sign | 0x7C00
        } else {
            sign | (((unbiased + 16) as u16) << 10)
        };
    }
    sign | (((unbiased + 15) as u16) << 10) | (rounded as u16 & 0x3FF)
}

fn round_shift_even(value: u64, shift: u32) -> u64 {
    let quotient = value >> shift;
    let remainder = value & ((1u64 << shift) - 1);
    let halfway = 1u64 << (shift - 1);
    let round_up = remainder > halfway || (remainder == halfway && quotient & 1 == 1);
    quotient + u64::from(round_up)
}

pub(super) fn to_uint8_clamp(value: f64) -> u8 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    if value >= 255.0 {
        return 255;
    }
    math::rint(value) as u8
}

fn checked_data_view(buffer: &Buf, view: &View) -> Res<(usize, usize)> {
    if buffer.is_detached() {
        return Err(type_error(DETACHED));
    }
    let start = view.byte_offset as usize;
    let length = view.length as usize;
    let end = start
        .checked_add(length)
        .ok_or_else(|| type_error(DATA_VIEW_OOB))?;
    if end > buffer.len() {
        return Err(type_error(DATA_VIEW_OOB));
    }
    Ok((start, length))
}

fn reject_clamped(kind: TypedArrayKind) -> Res<()> {
    if kind == TypedArrayKind::Uint8Clamped {
        return Err(type_error("DataView has no Uint8Clamped accessor"));
    }
    Ok(())
}

fn read_ordered(bytes: &[u8], little_endian: bool) -> u64 {
    if little_endian {
        return read_le(bytes);
    }
    bytes
        .iter()
        .fold(0u64, |raw, &byte| (raw << 8) | u64::from(byte))
}

fn write_ordered(bytes: &mut [u8], raw: u64, little_endian: bool) {
    if little_endian {
        write_le(bytes, raw);
        return;
    }
    let mut value = raw;
    for slot in bytes.iter_mut().rev() {
        *slot = value as u8;
        value >>= 8;
    }
}

fn data_view_span(
    buffer: &Buf,
    view: &View,
    offset: u32,
    kind: TypedArrayKind,
) -> Res<(usize, usize)> {
    let (start, length) = checked_data_view(buffer, view)?;
    let size = kind.elem_size() as usize;
    let end = (offset as usize)
        .checked_add(size)
        .ok_or_else(|| range_error(OFFSET_OOB))?;
    if end > length {
        return Err(range_error(OFFSET_OOB));
    }
    Ok((start + offset as usize, size))
}

/// Decodes a DataView scalar from bytes in the requested byte order.
pub(crate) fn get_value_bytes(
    kind: TypedArrayKind,
    bytes: &[u8],
    little_endian: bool,
) -> TypedElement {
    element_from_bits(kind, read_ordered(bytes, little_endian))
}

/// Encodes a DataView scalar into bytes in the requested byte order.
pub(crate) fn set_value_bytes(
    kind: TypedArrayKind,
    element: TypedElement,
    out: &mut [u8],
    little_endian: bool,
) -> Res<()> {
    let raw = element_to_bits(kind, element)?;
    write_ordered(out, raw, little_endian);
    Ok(())
}

/// Reads a scalar from bytes the caller has already validated.
pub(crate) fn get_value_at(
    buffer: &Buf,
    start: usize,
    size: usize,
    kind: TypedArrayKind,
    little_endian: bool,
) -> Res<TypedElement> {
    let mut bytes = [0u8; 8];
    if !buffer.read_bytes(start, &mut bytes[..size]) {
        return Err(type_error(DATA_VIEW_OOB));
    }
    Ok(get_value_bytes(kind, &bytes[..size], little_endian))
}

/// Writes a scalar into bytes the caller has already validated.
pub(crate) fn set_value_at(
    buffer: &mut Buf,
    start: usize,
    size: usize,
    kind: TypedArrayKind,
    little_endian: bool,
    value: TypedElement,
) -> Res<()> {
    let mut raw = [0u8; 8];
    set_value_bytes(kind, value, &mut raw[..size], little_endian)?;
    let need = buffer
        .write_need_end(start, &raw[..size])
        .ok_or_else(|| type_error(DATA_VIEW_OOB))?;
    if need > 0 && !buffer.ensure_committed_local(need) {
        return Err(range_error(ALLOC_FAILED));
    }
    buffer.write_into_committed(start, &raw[..size]);
    Ok(())
}

/// Reads a DataView scalar using the requested byte order.
pub fn get_value(
    buffer: &Buf,
    view: &View,
    offset: u32,
    kind: TypedArrayKind,
    little_endian: bool,
) -> Res<TypedElement> {
    reject_clamped(kind)?;
    let (start, size) = data_view_span(buffer, view, offset, kind)?;
    let mut bytes = [0u8; 8];
    if !buffer.read_bytes(start, &mut bytes[..size]) {
        return Err(type_error(DATA_VIEW_OOB));
    }
    Ok(get_value_bytes(kind, &bytes[..size], little_endian))
}

/// Writes a DataView scalar using the requested byte order.
pub fn set_value(
    buffer: &mut Buf,
    view: &View,
    offset: u32,
    kind: TypedArrayKind,
    little_endian: bool,
    value: TypedElement,
) -> Res<()> {
    reject_clamped(kind)?;
    let (start, size) = data_view_span(buffer, view, offset, kind)?;
    set_value_at(buffer, start, size, kind, little_endian, value)
}

pub(crate) fn check_buffer(buffer: &Buf, new_byte_length: u32, max: Option<u32>) -> Res<()> {
    if buffer.is_detached() {
        return Err(type_error(DETACHED));
    }
    if max.is_some_and(|max| new_byte_length > max) {
        return Err(range_error(MAX_LENGTH));
    }
    Ok(())
}

/// Marks an ArrayBuffer detached and releases its storage.
pub fn detach(buffer: &mut Buf) {
    buffer.detach();
}

/// Resizes an ArrayBuffer, zero-filling growth and enforcing any maximum.
/// Rejects non-owned buffers as out-of-bounds and OOM as a JS RangeError.
pub fn resize(buffer: &mut Buf, new_byte_length: u32, max_byte_length: Option<u32>) -> Res<()> {
    check_buffer(buffer, new_byte_length, max_byte_length)?;
    if !buffer.is_local() {
        return Err(type_error(DATA_VIEW_OOB));
    }
    if !buffer.resize_owned(new_byte_length as usize) {
        return Err(range_error(ALLOC_FAILED));
    }
    Ok(())
}

/// Transfers bytes to a new ArrayBuffer and detaches the source.
pub fn transfer(
    buffer: &mut Buf,
    new_byte_length: u32,
    max_byte_length: Option<u32>,
) -> Res<Vec<u8>> {
    check_buffer(buffer, new_byte_length, max_byte_length)?;
    if !buffer.is_local() {
        return Err(type_error(DATA_VIEW_OOB));
    }
    let new_len = new_byte_length as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(new_len)
        .map_err(|_| range_error(ALLOC_FAILED))?;
    let committed = buffer
        .committed()
        .ok_or_else(|| type_error(DATA_VIEW_OOB))?;
    let copied = committed.len().min(new_len);
    bytes.extend_from_slice(&committed[..copied]);
    bytes.resize(new_len, 0);
    detach(buffer);
    Ok(bytes)
}

/// Transfers an ArrayBuffer into new backing storage, detaching the source only after success.
/// Keeps the committed prefix lazily for large targets so trailing zeroes are not allocated.
pub(crate) fn transfer_data(
    buffer: &mut Buf,
    new_byte_length: u32,
    max_byte_length: Option<u32>,
) -> Res<Buf> {
    check_buffer(buffer, new_byte_length, max_byte_length)?;
    if !buffer.is_local() {
        return Err(type_error(DATA_VIEW_OOB));
    }
    let new_len = new_byte_length as usize;
    if new_len >= crate::heap::data::LAZY_BUFFER_MIN {
        let mut prefix = core::mem::take(&mut buffer.bytes).into_vec();
        prefix.truncate(prefix.len().min(new_len));
        detach(buffer);
        return Ok(Buf::lazy_zero_with_prefix(prefix, new_byte_length));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(new_len)
        .map_err(|_| range_error(ALLOC_FAILED))?;
    let committed = buffer
        .committed()
        .ok_or_else(|| type_error(DATA_VIEW_OOB))?;
    let copied = committed.len().min(new_len);
    bytes.extend_from_slice(&committed[..copied]);
    bytes.resize(new_len, 0);
    detach(buffer);
    Ok(Buf::new(bytes))
}

fn byte_matches(kind: TypedArrayKind, target: TypedElement) -> Option<u8> {
    let TypedElement::Number(value) = target else {
        return None;
    };
    match kind {
        TypedArrayKind::Int8 if (-128.0..=127.0).contains(&value) && math::fract(value) == 0.0 => {
            Some(value as i8 as u8)
        }
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped
            if (0.0..=255.0).contains(&value) && math::fract(value) == 0.0 =>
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

fn zero_matches(kind: TypedArrayKind, value: TypedElement, same_value_zero: bool) -> bool {
    element_equal(element_from_bits(kind, 0), value, same_value_zero)
}

/// Finds the first element matching `value` in a view, scanning only committed bytes.
/// Uncommitted bytes are zero, so their match is answered in O(1) without allocating.
pub(super) fn search(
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
    if !buffer.is_local() {
        return Err(type_error(OOB));
    }
    let size = kind.elem_size() as usize;
    let committed = buffer.committed_len();
    let length = view.length as usize;
    let full = (committed.saturating_sub(offset) / size).min(length);
    let straddle = full < length && offset + full * size < committed;
    let tail_start = full + usize::from(straddle);
    let bytes = buffer.committed().ok_or_else(|| type_error(OOB))?;
    if size == 1 {
        let Some(byte) = byte_matches(kind, value) else {
            return Ok(None);
        };
        let start = from as usize;
        let end = (offset + length).min(committed);
        if offset + start < end
            && let Some(rel) = memchr(byte, &bytes[offset + start..end])
        {
            return Ok(Some(start as u32 + rel as u32));
        }
        if byte == 0 && tail_start < length {
            return Ok(Some(from.max(tail_start as u32)));
        }
        return Ok(None);
    }
    for index in from as usize..full {
        let start = offset + index * size;
        let element = element_from_bits(kind, read_le(&bytes[start..start + size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(index as u32));
        }
    }
    if straddle && from as usize <= full {
        let start = offset + full * size;
        let mut raw = [0u8; 8];
        if !buffer.read_bytes(start, &mut raw[..size]) {
            return Err(type_error(OOB));
        }
        let element = element_from_bits(kind, read_le(&raw[..size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(full as u32));
        }
    }
    if tail_start < length {
        let candidate = (from as usize).max(tail_start);
        if candidate < length && zero_matches(kind, value, same_value_zero) {
            return Ok(Some(candidate as u32));
        }
    }
    Ok(None)
}

/// Finds the last element matching `value` in a view, scanning only committed bytes.
/// Uncommitted bytes are zero, so their match is answered in O(1) without allocating.
pub(super) fn reverse_search(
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
    if !buffer.is_local() {
        return Err(type_error(OOB));
    }
    let last = from.min(view.length - 1);
    let size = kind.elem_size() as usize;
    let committed = buffer.committed_len();
    let length = view.length as usize;
    let full = (committed.saturating_sub(offset) / size).min(length);
    let straddle = full < length && offset + full * size < committed;
    let tail_start = full + usize::from(straddle);
    let bytes = buffer.committed().ok_or_else(|| type_error(OOB))?;
    if size == 1 {
        let Some(byte) = byte_matches(kind, value) else {
            return Ok(None);
        };
        if byte == 0 && tail_start < length && last as usize >= tail_start {
            return Ok(Some(last));
        }
        let end = (offset + last as usize + 1).min(committed);
        if offset < end
            && let Some(rel) = memrchr(byte, &bytes[offset..end])
        {
            return Ok(Some(rel as u32));
        }
        return Ok(None);
    }
    if tail_start < length
        && last as usize >= tail_start
        && zero_matches(kind, value, same_value_zero)
    {
        return Ok(Some(last));
    }
    if straddle && last as usize >= full {
        let start = offset + full * size;
        let mut raw = [0u8; 8];
        if !buffer.read_bytes(start, &mut raw[..size]) {
            return Err(type_error(OOB));
        }
        let element = element_from_bits(kind, read_le(&raw[..size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(full as u32));
        }
    }
    let scan_end = (last as usize + 1).min(full);
    for index in (0..scan_end).rev() {
        let start = offset + index * size;
        let element = element_from_bits(kind, read_le(&bytes[start..start + size]));
        if element_equal(element, value, same_value_zero) {
            return Ok(Some(index as u32));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{
        Buf, Res, TypedArrayKind as K, TypedElement as E, View, detach, f16_to_f64, f64_to_f16,
        get_value as get, resize, set_value as set, transfer,
    };
    use crate::error::ErrorKind::{self, RangeError, TypeError};

    fn buf(bytes: Vec<u8>) -> Buf {
        Buf::new(bytes)
    }

    fn bytes(buffer: &Buf) -> &[u8] {
        buffer.owned().expect("owned buffer")
    }

    fn view(offset: u32, length: u32) -> View {
        View {
            byte_offset: offset,
            length,
            ..View::default()
        }
    }

    fn err<T: core::fmt::Debug>(result: Res<T>, kind: ErrorKind) {
        assert_eq!(result.expect_err("expected error").kind, kind);
    }

    #[test]
    fn binary16_roundtrips_and_rounds_ties_even() {
        assert_eq!(f16_to_f64(0x0000).to_bits(), 0.0f64.to_bits());
        assert_eq!(f16_to_f64(0x8000).to_bits(), (-0.0f64).to_bits());
        assert_eq!(f16_to_f64(0x3C00), 1.0);
        assert_eq!(f16_to_f64(0x7BFF), 65504.0);
        assert_eq!(f16_to_f64(0x0001), 2f64.powi(-24));
        assert!(f16_to_f64(0x7E00).is_nan());
        assert!(f16_to_f64(0x7C00).is_infinite());
        assert_eq!(f64_to_f16(1.0), 0x3C00);
        assert_eq!(f64_to_f16(1.0 + 2f64.powi(-11)), 0x3C00);
        assert_eq!(f64_to_f16(1.0 + 3.0 * 2f64.powi(-11)), 0x3C02);
        assert_eq!(f64_to_f16(65520.0), 0x7C00);
        assert_eq!(f64_to_f16(3.0 * 2f64.powi(-25)), 0x0002);
        assert_eq!(f64_to_f16(f64::NAN), 0x7E00);
        assert_eq!(f64_to_f16(-0.0), 0x8000);
    }

    #[test]
    fn data_view_reads_and_writes_both_byte_orders() {
        let mut b = buf(vec![0xAA; 40]);
        let v = view(2, 36);
        set(&mut b, &v, 0, K::Uint16, true, E::Number(4660.0)).unwrap();
        assert_eq!(&bytes(&b)[2..4], &[0x34, 0x12]);
        set(&mut b, &v, 2, K::Uint16, false, E::Number(4660.0)).unwrap();
        assert_eq!(&bytes(&b)[4..6], &[0x12, 0x34]);
        assert_eq!(get(&b, &v, 0, K::Uint16, true).unwrap(), E::Number(4660.0));
        assert_eq!(get(&b, &v, 2, K::Uint16, false).unwrap(), E::Number(4660.0));
        set(&mut b, &v, 4, K::Int32, true, E::Number(-2.0)).unwrap();
        assert_eq!(get(&b, &v, 4, K::Int32, true).unwrap(), E::Number(-2.0));
        set(&mut b, &v, 8, K::Float16, true, E::Number(1.5)).unwrap();
        assert_eq!(&bytes(&b)[10..12], &[0x00, 0x3E]);
        assert_eq!(get(&b, &v, 8, K::Float16, true).unwrap(), E::Number(1.5));
        set(&mut b, &v, 10, K::Float32, false, E::Number(-2.5)).unwrap();
        assert_eq!(&bytes(&b)[12..16], &(-2.5f32).to_bits().to_be_bytes());
        assert_eq!(get(&b, &v, 10, K::Float32, false).unwrap(), E::Number(-2.5));
        set(&mut b, &v, 12, K::Float64, true, E::Number(-0.0)).unwrap();
        assert_eq!(&bytes(&b)[14..22], &(-0.0f64).to_bits().to_le_bytes());
        set(&mut b, &v, 20, K::BigInt64, true, E::BigInt(-2)).unwrap();
        assert_eq!(get(&b, &v, 20, K::BigInt64, true).unwrap(), E::BigInt(-2));
        let max = E::BigUint(u64::MAX);
        set(&mut b, &v, 28, K::BigUint64, false, max).unwrap();
        assert_eq!(get(&b, &v, 28, K::BigUint64, false).unwrap(), max);
        assert_eq!(&bytes(&b)[..2], &[0xAA, 0xAA]);
        assert_eq!(&bytes(&b)[38..], &[0xAA, 0xAA]);
    }

    #[test]
    fn data_view_rejects_bounds_detached_and_clamped() {
        let mut b = buf(vec![0; 8]);
        let v = view(2, 4);
        err(get(&b, &v, 3, K::Uint32, true), RangeError);
        err(get(&b, &v, u32::MAX, K::Uint8, true), RangeError);
        err(get(&b, &v, 0, K::Uint8Clamped, true), TypeError);
        err(get(&b, &view(6, 4), 0, K::Uint8, true), TypeError);
        b.detach();
        err(get(&b, &v, 0, K::Uint8, true), TypeError);
        let write = set(&mut b, &v, 0, K::Uint8, true, E::Number(1.0));
        err(write, TypeError);
    }

    #[test]
    fn array_buffer_resize_transfer_and_detach() {
        let mut b = buf(vec![1, 2, 3]);
        resize(&mut b, 5, Some(8)).unwrap();
        assert_eq!(bytes(&b), &[1, 2, 3, 0, 0][..]);
        resize(&mut b, 2, Some(8)).unwrap();
        assert_eq!(bytes(&b), &[1, 2][..]);
        err(resize(&mut b, 9, Some(8)), RangeError);
        let next = transfer(&mut b, 4, Some(8)).unwrap();
        assert!(b.is_detached());
        assert!(b.owned().is_none());
        assert_eq!(next, vec![1, 2, 0, 0]);
        err(resize(&mut b, 1, None), TypeError);
        err(transfer(&mut b, 1, None), TypeError);
        let mut detached = buf(vec![3, 4]);
        detach(&mut detached);
        assert!(detached.is_detached());
        assert!(detached.owned().is_none());
        let truncated = transfer(&mut buf(vec![9, 8, 7]), 2, None).unwrap();
        assert_eq!(truncated, vec![9, 8]);
    }
}
