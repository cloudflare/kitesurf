// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast path helpers for compiled code.
use super::*;
use crate::builtins::number_ops::INT_DIGITS;
use crate::heap::Heap;

#[unsafe(no_mangle)]
pub extern "C" fn h_strict_eq(a: u64, b: u64) -> i32 {
    let (a, b) = (Value::from_bits(a), Value::from_bits(b));
    if let (Some(x), Some(y)) = (a.as_string(), b.as_string()) {
        return i32::from(
            x == y || (!(is_canonical(x) && is_canonical(y)) && vm::same_text(vm(), x, y)),
        );
    }
    i32::from(vm::strict_eq_value(vm(), a, b))
}
#[unsafe(no_mangle)]
pub extern "C" fn h_same_value(a: u64, b: u64) -> i32 {
    i32::from(vm::same_value(
        vm(),
        Value::from_bits(a),
        Value::from_bits(b),
    ))
}
#[unsafe(no_mangle)]
pub extern "C" fn h_truthy(a: u64) -> i32 {
    i32::from(vm::to_boolean(vm(), Value::from_bits(a)))
}
#[unsafe(no_mangle)]
pub extern "C" fn h_typeof(a: u64) -> u64 {
    let vm = vm();
    let v = Value::from_bits(a);
    let callable = v.as_object().is_some_and(|id| {
        let h = vm.heap.header(id);
        matches!(h.kind, ObjectKind::Closure | ObjectKind::NativeFn)
            || matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy)
                && h.flags & crate::heap::FLAG_CALLABLE != 0
    });
    let slot = match () {
        () if v.is_undetectable() => 1,
        () if callable => 0,
        () if v.is_undefined() => 1,
        () if v.is_null() => 2,
        () if v.is_bool() => 3,
        () if v.is_number() => 4,
        () if v.is_string() => 5,
        () if v.is_object() => 6,
        // Symbols and big integers share a slot, so the general path answers.
        () => return vm::typeof_value(vm, v).to_bits(),
    };
    if rt().typeofs[slot].is_undefined() {
        let text = vm::typeof_value(vm, v);
        rt().typeofs[slot] = vm.gale_canonical(text);
    }
    rt().typeofs[slot].to_bits()
}
#[unsafe(no_mangle)]
pub extern "C" fn h_strlen(a: u64) -> i32 {
    Value::from_bits(a)
        .as_string()
        .map_or(0, |id| vm().heap.strings.len(id) as i32)
}
#[unsafe(no_mangle)]
pub extern "C" fn h_toint32(a: f64) -> i32 {
    crate::builtins::number_ops::to_int32(a)
}
/// `+v` for primitives (number, string, bool, null, undefined), else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_to_number(v: u64) -> u64 {
    let val = Value::from_bits(v);
    if val.is_number() {
        return v;
    }
    if val.is_undefined() {
        return Value::from_number(f64::NAN).to_bits();
    }
    if val.is_null() {
        return Value::from_i32(0).to_bits();
    }
    if let Some(b) = val.as_bool() {
        return Value::from_i32(i32::from(b)).to_bits();
    }
    if let Some(id) = val.as_string() {
        if id.is_static() {
            let code = id.0.wrapping_sub(1) as u8;
            if code.is_ascii_digit() {
                return Value::from_i32(i32::from(code - b'0')).to_bits();
            }
            return __slow_h_to_number_str(v);
        }
        // Read flat text in place: text() returns Option<Text> out of line, a stack frame.
        let vm = vm();
        let Some(data) = vm.heap.strings.get(id) else {
            return __slow_h_to_number_str(v);
        };
        let bytes = match data {
            crate::string::JsStringData::Latin1 { bytes, .. } => &bytes[..],
            _ => match data.ascii_bytes() {
                Some(bytes) => bytes,
                None => return __slow_h_to_number_str(v),
            },
        };
        if !(1..=9).contains(&bytes.len()) {
            return __slow_h_to_number_str(v);
        }
        let mut acc = 0i32;
        for &b in bytes {
            if !b.is_ascii_digit() {
                return __slow_h_to_number_str(v);
            }
            acc = acc * 10 + i32::from(b - b'0');
        }
        return Value::from_i32(acc).to_bits();
    }
    SENTINEL
}
/// String conversion for `h_to_number` when its flat-digit fast path does not apply.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_to_number_str(v: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(v).as_string() else {
        return SENTINEL;
    };
    let n = vm
        .heap
        .strings
        .with_text(id, crate::builtins::number_ops::string_to_number);
    Value::from_number(n).to_bits()
}
#[unsafe(no_mangle)]
pub extern "C" fn h_fmod(a: f64, b: f64) -> f64 {
    a % b
}
/// `base ** exp` (`Math.pow(base, exp)`) for finite/IEEE-754 numbers.
#[unsafe(no_mangle)]
pub extern "C" fn h_math_pow(base: f64, exp: f64) -> f64 {
    if exp == 2.0 {
        return base * base;
    }
    if exp == 1.0 {
        return base;
    }
    if exp == -1.0 {
        return 1.0 / base;
    }
    if exp == 0.0 {
        return 1.0;
    }
    if exp == 0.5 && base > 0.0 && base.is_finite() {
        return base.sqrt();
    }
    if base == 2.0 {
        let n = exp as i32;
        if f64::from(n) == exp && (-1022..=1023).contains(&n) {
            return f64::from_bits(((n + 1023) as u64) << 52);
        }
    }
    crate::builtins::math_ops::pow(base, exp)
}
/// `Math.<op>(x)` for ops 0..=18, calling the same `math_ops` kernels as `builtins::math`.
#[unsafe(no_mangle)]
pub extern "C" fn h_math_unary(op: i32, x: f64) -> f64 {
    #[cfg(feature = "local-math-cold")]
    {
        use crate::builtins::math_ops;
        match op {
            0 => math_ops::sin(x),
            1 => math_ops::cos(x),
            2 => math_ops::tan(x),
            3 => math_ops::asin(x),
            4 => math_ops::acos(x),
            5 => math_ops::atan(x),
            6 => math_ops::exp(x),
            7 => math_ops::expm1(x),
            8 => math_ops::log(x),
            9 => math_ops::log10(x),
            10 => math_ops::log2(x),
            11 => math_ops::log1p(x),
            12 => math_ops::cbrt(x),
            13 => math_ops::sinh(x),
            14 => math_ops::cosh(x),
            15 => math_ops::tanh(x),
            16 => math_ops::asinh(x),
            17 => math_ops::acosh(x),
            18 => math_ops::atanh(x),
            _ => f64::NAN,
        }
    }
    #[cfg(not(feature = "local-math-cold"))]
    {
        match op {
            0 => x.sin(),
            1 => x.cos(),
            2 => x.tan(),
            3 => x.asin(),
            4 => x.acos(),
            5 => x.atan(),
            6 => x.exp(),
            7 => x.exp_m1(),
            8 => x.ln(),
            9 => x.log10(),
            10 => x.log2(),
            11 => x.ln_1p(),
            12 => x.cbrt(),
            13 => x.sinh(),
            14 => x.cosh(),
            15 => x.tanh(),
            16 => x.asinh(),
            17 => x.acosh(),
            18 => x.atanh(),
            _ => f64::NAN,
        }
    }
}
/// `Math.atan2(y, x)`, exactly as `builtins::math::math_atan2` computes it.
#[unsafe(no_mangle)]
pub extern "C" fn h_math_atan2(y: f64, x: f64) -> f64 {
    #[cfg(feature = "local-math-cold")]
    {
        crate::builtins::math_ops::atan2(y, x)
    }
    #[cfg(not(feature = "local-math-cold"))]
    {
        y.atan2(x)
    }
}
/// Two decimal digits per entry for each value from 0 to 99.
const DIGITS2: &[u8; 200] = b"0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";
/// Number of decimal bytes of `value`, including the sign.
#[inline]
fn decimal_len(value: i32) -> usize {
    let rest = value.unsigned_abs();
    let digits = match rest {
        0..=9 => 1,
        10..=99 => 2,
        100..=999 => 3,
        1_000..=9_999 => 4,
        10_000..=99_999 => 5,
        100_000..=999_999 => 6,
        1_000_000..=9_999_999 => 7,
        10_000_000..=99_999_999 => 8,
        100_000_000..=999_999_999 => 9,
        _ => 10,
    };
    digits + usize::from(value < 0)
}
/// Writes the decimal text of `value` into the last `len` bytes at `out`.
/// # Safety
/// `len` must equal `decimal_len(value)` and `out` must be valid for `len` writes.
#[inline(always)]
unsafe fn write_decimal_at(value: i32, out: *mut u8, len: usize) {
    let mut rest = value.unsigned_abs();
    let mut pos = len;
    while rest >= 100 {
        let pair = (rest % 100) as usize * 2;
        rest /= 100;
        pos -= 2;
        // SAFETY: `pos` and `pos + 1` are below `len`, inside the caller's buffer.
        unsafe {
            out.add(pos).write(DIGITS2[pair]);
            out.add(pos + 1).write(DIGITS2[pair + 1]);
        }
    }
    if rest >= 10 {
        let pair = rest as usize * 2;
        pos -= 2;
        // SAFETY: `pos` and `pos + 1` are below `len`, inside the caller's buffer.
        unsafe {
            out.add(pos).write(DIGITS2[pair]);
            out.add(pos + 1).write(DIGITS2[pair + 1]);
        }
    } else {
        pos -= 1;
        // SAFETY: `pos` is below `len`, inside the caller's buffer.
        unsafe { out.add(pos).write(b'0' + rest as u8) };
    }
    if value < 0 {
        pos -= 1;
        // SAFETY: `pos` is below `len`, inside the caller's buffer.
        unsafe { out.add(pos).write(b'-') };
    }
    debug_assert_eq!(pos, 0);
}
/// Writes the decimal text of `value` into all of `out`.
#[inline]
fn write_decimal(value: i32, out: &mut [u8]) {
    debug_assert_eq!(out.len(), decimal_len(value));
    // SAFETY: `out` has `decimal_len(value)` initialized bytes to write into.
    unsafe { write_decimal_at(value, out.as_mut_ptr(), out.len()) };
}
/// Writes the decimal text of `value` at the end of an uninitialized buffer.
#[inline]
fn i32_text(value: i32, buffer: &mut [core::mem::MaybeUninit<u8>; INT_DIGITS]) -> &[u8] {
    let len = decimal_len(value);
    let start = INT_DIGITS - len;
    // SAFETY: `start..INT_DIGITS` holds `len` bytes, all written before the read.
    unsafe {
        let ptr = (buffer.as_mut_ptr() as *mut u8).add(start);
        write_decimal_at(value, ptr, len);
        core::slice::from_raw_parts(ptr, len)
    }
}
/// Writes the decimal digits of `value` at the end of `buffer`, like a radix-10 `int_digits`.
#[inline]
fn decimal_digits(value: i32, buffer: &mut [u8; INT_DIGITS]) -> &[u8] {
    let start = buffer.len() - decimal_len(value);
    write_decimal(value, &mut buffer[start..]);
    &buffer[start..]
}
/// Writes `value` (`< 10_000`) as decimal at `out` and returns the number of digit bytes.
/// # Safety
/// `out` must be valid for 4 bytes of writes.
#[inline(always)]
unsafe fn write_small_decimal(out: *mut u8, value: u32) -> usize {
    debug_assert!(value < 10_000);
    if value < 100 {
        if value < 10 {
            // SAFETY: `out` is valid for one byte of writes.
            unsafe { out.write(b'0' + value as u8) };
            1
        } else {
            let pair = value as usize * 2;
            // SAFETY: `out` is valid for at least two bytes of writes.
            unsafe {
                out.write(DIGITS2[pair]);
                out.add(1).write(DIGITS2[pair + 1]);
            }
            2
        }
    } else {
        let hi = (value / 100) as usize;
        let lo = (value % 100) as usize * 2;
        if hi < 10 {
            // SAFETY: `out` is valid for at least three bytes of writes.
            unsafe {
                out.write(b'0' + hi as u8);
                out.add(1).write(DIGITS2[lo]);
                out.add(2).write(DIGITS2[lo + 1]);
            }
            3
        } else {
            let pair = hi * 2;
            // SAFETY: `out` is valid for at least four bytes of writes.
            unsafe {
                out.write(DIGITS2[pair]);
                out.add(1).write(DIGITS2[pair + 1]);
                out.add(2).write(DIGITS2[lo]);
                out.add(3).write(DIGITS2[lo + 1]);
            }
            4
        }
    }
}
const TEMPLATE_STACK: usize = 256;
const TEMPLATE_MAX: usize = 4096;
/// Pieces up to this length copy a byte at a time; a Wasm bulk copy costs more than the bytes.
const SHORT_COPY: usize = 16;
/// Appends `bytes` to the initialized prefix of a stack buffer, or `false` past its end.
#[inline(always)]
fn push_flat_stack(
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    bytes: &[u8],
) -> bool {
    // `*len <= TEMPLATE_STACK` and `bytes.len() <= isize::MAX`, so this sum cannot overflow.
    let end = *len + bytes.len();
    if end > stack.len() {
        return false;
    }
    // SAFETY: slots `*len..end` are uninitialized and written before `len` advances.
    unsafe {
        let dst = stack.as_mut_ptr().add(*len) as *mut u8;
        if bytes.len() <= SHORT_COPY {
            let mut out = dst;
            for &byte in bytes {
                out.write(byte);
                out = out.add(1);
            }
        } else {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
    }
    *len = end;
    true
}
/// Returns the initialised prefix `0..len` of a flat stack buffer.
#[inline(always)]
fn flat_bytes(stack: &[core::mem::MaybeUninit<u8>; TEMPLATE_STACK], len: usize) -> &[u8] {
    debug_assert!(len <= stack.len());
    // SAFETY: callers pass a `len` whose bytes were written before it reached that value.
    unsafe { core::slice::from_raw_parts(stack.as_ptr() as *const u8, len) }
}
/// Appends `bytes` to the initialized prefix of a stack buffer, or `false` past `TEMPLATE_MAX`.
#[inline(always)]
fn push_flat(
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    heap: &mut Option<Vec<u8>>,
    bytes: &[u8],
) -> bool {
    if let Some(out) = heap {
        let Some(end) = len.checked_add(bytes.len()).filter(|&n| n <= TEMPLATE_MAX) else {
            return false;
        };
        out.extend_from_slice(bytes);
        *len = end;
        return true;
    }
    if push_flat_stack(stack, len, bytes) {
        return true;
    }
    let Some(end) = len.checked_add(bytes.len()).filter(|&n| n <= TEMPLATE_MAX) else {
        return false;
    };
    // SAFETY: the bytes in `0..*len` were written before `len` reached this value.
    let prefix = unsafe { core::slice::from_raw_parts(stack.as_ptr() as *const u8, *len) };
    *heap = Some(spill_flat(prefix, end, bytes));
    *len = end;
    true
}
/// The first append past the stack buffer: moves the prefix and `bytes` into a heap buffer.
#[cold]
#[inline(never)]
fn spill_flat(stack: &[u8], end: usize, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(end.max(512));
    out.extend_from_slice(stack);
    out.extend_from_slice(bytes);
    out
}
/// Appends the decimal digits of `value` to the stack buffer, or `false` past its end.
#[inline(always)]
fn push_flat_i32_stack(
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    value: i32,
) -> bool {
    let unsigned = value as u32;
    let pos = *len;
    if unsigned < 10_000 && pos + 4 <= stack.len() {
        // SAFETY: `pos..pos + 4` lies inside the buffer, so the digits fit.
        let width = unsafe {
            let base = stack.as_mut_ptr().add(pos) as *mut u8;
            write_small_decimal(base, unsigned)
        };
        *len = pos + width;
        true
    } else {
        push_flat_i32_stack_slow(stack, len, value)
    }
}
/// Appends the decimal digits of `value` that the small inline path does not handle.
#[inline(never)]
fn push_flat_i32_stack_slow(
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    value: i32,
) -> bool {
    let mut digits = [0u8; INT_DIGITS];
    push_flat_stack(stack, len, decimal_digits(value, &mut digits))
}
/// Appends the decimal digits of `value` to the stack buffer, or spills into `heap`.
#[inline(always)]
fn push_flat_i32(
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    heap: &mut Option<Vec<u8>>,
    value: i32,
) -> bool {
    if heap.is_none() && push_flat_i32_stack(stack, len, value) {
        return true;
    }
    push_flat_i32_slow(stack, len, heap, value)
}
/// Appends the decimal digits of `value` when the inline stack path does not apply.
#[inline(never)]
fn push_flat_i32_slow(
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    heap: &mut Option<Vec<u8>>,
    value: i32,
) -> bool {
    let mut digits = [0u8; INT_DIGITS];
    push_flat(stack, len, heap, decimal_digits(value, &mut digits))
}
/// Why one primitive part could not go straight into a flat stack buffer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlatPush {
    Done,
    Slow,
    Invalid,
}
/// Appends one primitive part to `stack`, or says the caller must take another path.
#[inline(always)]
fn push_flat_part(
    strings: &crate::string::StringArena,
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: &mut usize,
    ascii: &mut bool,
    v: Value,
) -> FlatPush {
    if let Some(id) = v.as_string() {
        if !id.is_gc_managed() {
            if id.0 == 0 {
                return FlatPush::Done;
            }
            return match stack.get_mut(*len) {
                Some(slot) => {
                    slot.write((id.0 - 1) as u8);
                    *len += 1;
                    FlatPush::Done
                }
                None => FlatPush::Slow,
            };
        }
        let Some((bytes, piece_ascii)) = strings.latin1_with_ascii(id) else {
            return FlatPush::Slow;
        };
        *ascii &= piece_ascii;
        if push_flat_stack(stack, len, bytes) {
            FlatPush::Done
        } else {
            FlatPush::Slow
        }
    } else if let Some(n) = v.as_i32() {
        if push_flat_i32_stack(stack, len, n) {
            FlatPush::Done
        } else {
            FlatPush::Slow
        }
    } else if v.is_number() {
        let mut buffer = ryu_js::Buffer::new();
        let text = buffer.format(v.as_f64_unchecked()).as_bytes();
        if push_flat_stack(stack, len, text) {
            FlatPush::Done
        } else {
            FlatPush::Slow
        }
    } else if v.is_undefined() || v.is_null() || v.is_bool() {
        let text: &[u8] = if v.is_undefined() {
            b"undefined"
        } else if v.is_null() {
            b"null"
        } else if v == Value::TRUE {
            b"true"
        } else {
            b"false"
        };
        if push_flat_stack(stack, len, text) {
            FlatPush::Done
        } else {
            FlatPush::Slow
        }
    } else {
        FlatPush::Invalid
    }
}
/// Concatenates `count` primitive/string values from `vm.regs[at..at+count]`, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_template_concat(at: u32, count: u32) -> u64 {
    let vm = vm();
    if count == 0 {
        return Value::from_string(StringId::EMPTY).to_bits();
    }
    let start = at as usize;
    let Some(end) = start.checked_add(count as usize) else {
        return SENTINEL;
    };
    if end > vm.regs.len() {
        return SENTINEL;
    }
    let regs = vm.regs.as_ptr();
    let mut stack = [core::mem::MaybeUninit::<u8>::uninit(); TEMPLATE_STACK];
    let mut len = 0usize;
    let mut ascii = true;
    for i in start..end {
        // SAFETY: `start..end` fits in `vm.regs`, and nothing resizes it in this loop.
        let v = unsafe { *regs.add(i) };
        let pushed = push_flat_part(&vm.heap.strings, &mut stack, &mut len, &mut ascii, v);
        match pushed {
            FlatPush::Done => {}
            FlatPush::Slow => {
                return template_concat_slow(vm, start, end, i, &mut stack, len, ascii);
            }
            FlatPush::Invalid => return SENTINEL,
        }
    }
    let rests = vm.heap.rests(true);
    let text = flat_bytes(&stack, len);
    let id = if ascii {
        vm.heap.strings.intern_ascii(text)
    } else {
        vm.heap.strings.intern_latin1(text)
    };
    vm.heap.rests(rests);
    Value::from_string(id).to_bits()
}
/// Finishes a template from its stack prefix when a part spills or is not flat Latin-1.
#[cold]
#[inline(never)]
fn template_concat_slow(
    vm: &mut Vm,
    start: usize,
    end: usize,
    next: usize,
    stack: &mut [core::mem::MaybeUninit<u8>; TEMPLATE_STACK],
    len: usize,
    ascii: bool,
) -> u64 {
    let next_is_rope = vm.regs[next]
        .as_string()
        .is_some_and(|id| id.is_gc_managed() && vm.heap.strings.latin1_with_ascii(id).is_none());
    if next_is_rope {
        return template_concat_rope(vm, start, end, next);
    }
    let mut len = len;
    let mut ascii = ascii;
    let mut heap: Option<Vec<u8>> = if len == 0 {
        None
    } else {
        let prefix = flat_bytes(stack, len);
        let mut buf = Vec::with_capacity(len.max(512));
        buf.extend_from_slice(prefix);
        Some(buf)
    };
    let mut flat = true;
    let mut stopped = end;
    let regs = vm.regs.as_ptr();
    for i in next..end {
        // SAFETY: `next..end` fits in `vm.regs`, and nothing resizes it in this loop.
        let v = unsafe { *regs.add(i) };
        let pushed = if let Some(id) = v.as_string() {
            if !id.is_gc_managed() {
                if id.0 == 0 {
                    true
                } else if heap.is_none() && len < TEMPLATE_STACK {
                    stack[len].write((id.0 - 1) as u8);
                    len += 1;
                    true
                } else {
                    push_flat(stack, &mut len, &mut heap, &[(id.0 - 1) as u8])
                }
            } else {
                let Some((bytes, piece_ascii)) = vm.heap.strings.latin1_with_ascii(id) else {
                    flat = false;
                    stopped = i;
                    break;
                };
                ascii &= piece_ascii;
                push_flat(stack, &mut len, &mut heap, bytes)
            }
        } else if let Some(n) = v.as_i32() {
            push_flat_i32(stack, &mut len, &mut heap, n)
        } else if v.is_number() {
            let mut buffer = ryu_js::Buffer::new();
            let text = buffer.format(v.as_f64_unchecked()).as_bytes();
            push_flat(stack, &mut len, &mut heap, text)
        } else if v.is_undefined() || v.is_null() || v.is_bool() {
            let text: &[u8] = if v.is_undefined() {
                b"undefined"
            } else if v.is_null() {
                b"null"
            } else if v == Value::TRUE {
                b"true"
            } else {
                b"false"
            };
            push_flat(stack, &mut len, &mut heap, text)
        } else {
            return SENTINEL;
        };
        if !pushed {
            flat = false;
            stopped = i;
            break;
        }
    }
    if flat {
        let rests = vm.heap.rests(true);
        let id = match &mut heap {
            Some(buf) => vm.heap.strings.adopt_latin1(core::mem::take(buf)),
            None => {
                let text = flat_bytes(stack, len);
                if ascii {
                    vm.heap.strings.intern_ascii(text)
                } else {
                    vm.heap.strings.intern_latin1(text)
                }
            }
        };
        vm.heap.rests(rests);
        return Value::from_string(id).to_bits();
    }
    template_concat_rope(vm, start, end, stopped)
}
/// Builds a rope over template parts when flat text or a single buffer does not fit.
#[cold]
#[inline(never)]
fn template_concat_rope(vm: &mut Vm, start: usize, end: usize, stopped: usize) -> u64 {
    if vm.regs[stopped..end].iter().any(|v| !is_primitive(*v)) {
        return SENTINEL;
    }
    let rests = vm.heap.rests(true);
    let mut result = StringId::EMPTY;
    for i in start..end {
        let v = vm.regs[i];
        let id = match (v.as_string(), v.as_i32()) {
            (Some(id), _) => id,
            (_, Some(n)) => {
                let digits = &mut [core::mem::MaybeUninit::<u8>::uninit(); INT_DIGITS];
                vm.heap.strings.intern_ascii(i32_text(n, digits))
            }
            _ if v.is_number() => {
                let mut buffer = ryu_js::Buffer::new();
                vm.heap
                    .strings
                    .intern_ascii(buffer.format(v.as_f64_unchecked()).as_bytes())
            }
            _ => {
                let text: &[u8] = if v.is_undefined() {
                    b"undefined"
                } else if v.is_null() {
                    b"null"
                } else if v == Value::TRUE {
                    b"true"
                } else {
                    b"false"
                };
                vm.heap.strings.intern_ascii(text)
            }
        };
        let Ok(joined) = vm.heap.strings.try_rope(result, id) else {
            vm.heap.rests(rests);
            return SENTINEL;
        };
        result = joined;
    }
    vm.heap.rests(rests);
    Value::from_string(result).to_bits()
}
/// Whether `v` is a string, number, bool, null or undefined.
#[inline]
fn is_primitive(v: Value) -> bool {
    v.is_string() || v.is_number() || v.is_bool() || v.is_nullish()
}
/// The canonical `StringId` of one ASCII byte, or `None` for any other text.
#[inline]
fn ascii_char(pb: &[u8]) -> Option<StringId> {
    match pb {
        [b] if *b < 128 => Some(StringId(u32::from(*b) + 1)),
        _ => None,
    }
}
/// Copies `first` then `second` into `out` and returns all bytes written.
#[inline]
fn write_pair<'a>(
    out: &'a mut [core::mem::MaybeUninit<u8>],
    first: &[u8],
    second: &[u8],
) -> &'a [u8] {
    let total = first.len() + second.len();
    debug_assert!(total <= out.len());
    // SAFETY: callers size `out` for `total` bytes, and the inputs are separate.
    unsafe {
        let ptr = out.as_mut_ptr() as *mut u8;
        core::ptr::copy_nonoverlapping(first.as_ptr(), ptr, first.len());
        core::ptr::copy_nonoverlapping(second.as_ptr(), ptr.add(first.len()), second.len());
        core::slice::from_raw_parts(ptr, total)
    }
}
/// Concatenates string `str_id` with ASCII primitive text `pb`, or `SENTINEL` past the limit.
#[inline]
fn concat_prim(vm: &mut Vm, str_id: StringId, pb: &[u8], str_first: bool) -> u64 {
    const FLAT_MAX: usize = 80;
    if !str_id.is_gc_managed() {
        if str_id == StringId::EMPTY {
            if pb.is_empty() {
                return Value::from_string(StringId::EMPTY).to_bits();
            }
            if let Some(id) = ascii_char(pb) {
                return Value::from_string(id).to_bits();
            }
            return Value::from_string(vm.heap.strings.intern_ascii(pb)).to_bits();
        }
        if pb.is_empty() {
            return Value::from_string(str_id).to_bits();
        }
        let total = 1 + pb.len();
        if total <= FLAT_MAX {
            let mut buf = [core::mem::MaybeUninit::<u8>::uninit(); FLAT_MAX];
            let byte = (str_id.0 - 1) as u8;
            let text = if str_first {
                write_pair(&mut buf, &[byte], pb)
            } else {
                write_pair(&mut buf, pb, &[byte])
            };
            let id = vm.heap.strings.intern_ascii(text);
            return Value::from_string(id).to_bits();
        }
    }
    if let Some((sb, ascii)) = vm.heap.strings.latin1_with_ascii(str_id)
        && sb.len() + pb.len() <= FLAT_MAX
    {
        let mut buf = [core::mem::MaybeUninit::<u8>::uninit(); FLAT_MAX];
        let text = if str_first {
            write_pair(&mut buf, sb, pb)
        } else {
            write_pair(&mut buf, pb, sb)
        };
        let id = if ascii {
            vm.heap.strings.intern_ascii(text)
        } else {
            vm.heap.strings.intern_latin1(text)
        };
        return Value::from_string(id).to_bits();
    }
    let prim_id = ascii_char(pb).unwrap_or_else(|| vm.heap.strings.intern_ascii(pb));
    let (x, y) = if str_first {
        (str_id, prim_id)
    } else {
        (prim_id, str_id)
    };
    match vm.heap.strings.try_rope(x, y) {
        Ok(id) => Value::from_string(id).to_bits(),
        Err(_) => SENTINEL,
    }
}
/// `a + b` for strings and numbers, or `SENTINEL` when the general path must decide.
#[unsafe(no_mangle)]
pub extern "C" fn h_concat(a: u64, b: u64) -> u64 {
    let vm = vm();
    let (a, b) = (Value::from_bits(a), Value::from_bits(b));
    if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
        return Value::from_number(x + y).to_bits();
    }
    if let (Some(x), Some(y)) = (a.as_string(), b.as_string()) {
        if x == StringId::EMPTY {
            return Value::from_string(y).to_bits();
        }
        if y == StringId::EMPTY {
            return Value::from_string(x).to_bits();
        }
        return match vm.heap.strings.try_rope_opt(x, y) {
            Some(id) => Value::from_string(id).to_bits(),
            None => SENTINEL,
        };
    }
    h_concat_prim(vm, a, b)
}
/// Concatenates one string with a primitive value through the formatting buffers.
#[cold]
#[inline(never)]
fn h_concat_prim(vm: &mut Vm, a: Value, b: Value) -> u64 {
    let (str_id, prim, str_first) = if let Some(id) = a.as_string() {
        (id, b, true)
    } else if let Some(id) = b.as_string() {
        (id, a, false)
    } else {
        return SENTINEL;
    };
    if let Some(n) = prim.as_i32() {
        let digits = &mut [core::mem::MaybeUninit::<u8>::uninit(); INT_DIGITS];
        return concat_prim(vm, str_id, i32_text(n, digits), str_first);
    }
    if prim.is_number() {
        let mut float_buf = ryu_js::Buffer::new();
        let pb = float_buf.format(prim.as_f64_unchecked()).as_bytes();
        return concat_prim(vm, str_id, pb, str_first);
    }
    let pb: &[u8] = if prim.is_undefined() {
        b"undefined"
    } else if prim.is_null() {
        b"null"
    } else if prim.is_bool() {
        if prim == Value::TRUE {
            b"true"
        } else {
            b"false"
        }
    } else {
        return SENTINEL;
    };
    concat_prim(vm, str_id, pb, str_first)
}
/// `(a + b) + c` when `a + b` is a string join of three primitives, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_concat3(a: u64, b: u64, c: u64) -> u64 {
    let vm = vm();
    let parts = [a, b, c].map(Value::from_bits);
    if !(parts[0].is_string() || parts[1].is_string()) {
        return SENTINEL;
    }
    if !parts.iter().all(|&v| is_primitive(v)) {
        return SENTINEL;
    }
    let mut stack = [core::mem::MaybeUninit::<u8>::uninit(); TEMPLATE_STACK];
    let mut len = 0usize;
    let mut ascii = true;
    let mut flat = true;
    for v in parts {
        let pushed = push_flat_part(&vm.heap.strings, &mut stack, &mut len, &mut ascii, v);
        if pushed != FlatPush::Done {
            flat = false;
            break;
        }
    }
    if flat {
        let rests = vm.heap.rests(true);
        let text = flat_bytes(&stack, len);
        let id = if ascii {
            vm.heap.strings.intern_ascii(text)
        } else {
            vm.heap.strings.intern_latin1(text)
        };
        vm.heap.rests(rests);
        return Value::from_string(id).to_bits();
    }
    let rests = vm.heap.rests(true);
    let mut result = StringId::EMPTY;
    for v in parts {
        let id = if let Some(id) = v.as_string() {
            id
        } else if let Some(n) = v.as_i32() {
            let digits = &mut [core::mem::MaybeUninit::<u8>::uninit(); INT_DIGITS];
            vm.heap.strings.intern_ascii(i32_text(n, digits))
        } else if v.is_number() {
            let mut buffer = ryu_js::Buffer::new();
            vm.heap
                .strings
                .intern_ascii(buffer.format(v.as_f64_unchecked()).as_bytes())
        } else {
            let text: &[u8] = if v.is_undefined() {
                b"undefined"
            } else if v.is_null() {
                b"null"
            } else if v == Value::TRUE {
                b"true"
            } else {
                b"false"
            };
            vm.heap.strings.intern_ascii(text)
        };
        let Ok(joined) = vm.heap.strings.try_rope(result, id) else {
            vm.heap.rests(rests);
            return SENTINEL;
        };
        result = joined;
    }
    vm.heap.rests(rests);
    Value::from_string(result).to_bits()
}
/// An object cell of `class` with an empty header; the caller writes the header and slots.
#[unsafe(no_mangle)]
pub extern "C" fn h_alloc(class: u32) -> u32 {
    let vm = vm();
    rt().helper_calls[7] += 1;
    vm.heap
        .alloc_object(
            SlabClass::from_u8(class as u8).unwrap_or(SlabClass::Class3),
            ObjHeader::new(ObjectKind::Ordinary),
        )
        .raw()
}
/// What a built-in with up to two arguments returns, or `SENTINEL` when it has to be called.
#[unsafe(no_mangle)]
pub extern "C" fn h_answer(callee: u64, this: u64, first: u64, second: u64, count: u32) -> u64 {
    rt().helper_calls[19] += 1;
    let window = [this, first, second].map(Value::from_bits);
    let callee = Value::from_bits(callee);
    let value = vm::answer_call(vm(), host(), callee, window, count as usize);
    if value.is_empty() {
        SENTINEL
    } else {
        value.to_bits()
    }
}
/// The method of numbers with this name, or `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_fill_num(at: u32, name: u32) -> u64 {
    let vm = vm();
    let Some(value) = vm::number_method(vm, atom_of(name)) else {
        return SENTINEL;
    };
    fill_place(at, 1, 0, value.to_bits());
    value.to_bits()
}
/// `Object.create(proto)` with only a prototype, else `SENTINEL`.
fn quiet_object_create(vm: &mut Vm, [_, first, second]: [Value; 3], count: usize) -> u64 {
    if count > 2 || (count == 2 && !second.is_undefined()) {
        return SENTINEL;
    }
    let proto = if first.is_null() {
        None
    } else if let Some(id) = first.as_object() {
        Some(id)
    } else {
        return SENTINEL;
    };
    let rests = vm.heap.rests(true);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto;
    let class = crate::vm::class_for_create(vm, proto, None);
    let id = vm.heap.alloc_object(class, header);
    vm.heap.rests(rests);
    Value::from_object(id).to_bits()
}
/// `JSON.parse(text)` with a string and no reviver, else `SENTINEL`.
fn quiet_json_parse(vm: &mut Vm, [_, first, second]: [Value; 3], count: usize) -> u64 {
    if count > 2 || (count == 2 && !second.is_undefined()) {
        return SENTINEL;
    }
    let Some(text) = first.as_string() else {
        return SENTINEL;
    };
    let text = vm.heap.strings.name_text(text);
    let (object_proto, array_proto) = (vm.intrinsics.object_proto, vm.intrinsics.array_proto);
    let rests = vm.heap.rests(true);
    let parsed = crate::builtins::json_codec::json_parse_into_heap(
        &text,
        &mut vm.heap,
        &mut vm.atoms,
        object_proto,
        array_proto,
    );
    vm.heap.rests(rests);
    match parsed {
        Ok(value) => value.to_bits(),
        Err(_) => SENTINEL,
    }
}
/// `JSON.parse(text)` after `ToString`, for one argument.
#[unsafe(no_mangle)]
pub extern "C" fn h_json_parse(input: u64) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    let input = Value::from_bits(input);
    let base = vm.enter_roots();
    vm.root_temp(input);
    let result = json_parse_input(vm, host, input);
    vm.exit_roots(base);
    match result {
        Ok(parsed) => parsed.to_bits(),
        Err(error) => native_result(Err(error)),
    }
}
/// Converts `input` to text and parses it with the realm's prototypes.
fn json_parse_input(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: Value,
) -> Result<Value, JsError> {
    let id = match input.as_string() {
        Some(id) => id,
        None => crate::builtins::to_str(vm, host, input)?,
    };
    let text = vm.heap.strings.name_text(id);
    let (object_proto, array_proto) = (vm.intrinsics.object_proto, vm.intrinsics.array_proto);
    crate::builtins::json_codec::json_parse_into_heap(
        &text,
        &mut vm.heap,
        &mut vm.atoms,
        object_proto,
        array_proto,
    )
}
/// Calls the built-in `callee` when that runs nothing of the page, else `SENTINEL`. `what` holds
/// its number, its `Quiet` in 4 bits, and the argument count in 2.
fn run_quiet(callee: u64, this: u64, first: u64, second: u64, what: u32) -> u64 {
    let vm = vm();
    let (native, kind) = (what >> 6, vm::Quiet::from_bits(what >> 2 & 15));
    let Some(id) = Value::from_bits(callee).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn || header.aux_u32 != native {
        return SENTINEL;
    }
    let count = (what & 3) as usize;
    let quick = if kind == vm::Quiet::ObjValues {
        match vm
            .natives
            .get(native as usize)
            .and_then(|entry| vm.atoms.resolve(entry.name))
        {
            Some("create") => 1,
            Some("parse") => 2,
            _ => 0,
        }
    } else {
        0
    };
    let window = [this, first, second].map(Value::from_bits);
    match quick {
        1 => quiet_object_create(vm, window, count),
        2 => quiet_json_parse(vm, window, count),
        _ => {
            let value = vm::call_quiet(vm, host(), (native as usize, kind), window, count);
            if value.is_empty() {
                SENTINEL
            } else {
                value.to_bits()
            }
        }
    }
}
/// Calls a built-in that runs nothing of the page and allocates nothing.
#[unsafe(no_mangle)]
pub extern "C" fn h_quiet_pure(callee: u64, this: u64, first: u64, second: u64, what: u32) -> u64 {
    run_quiet(callee, this, first, second, what)
}
/// Calls a built-in that runs nothing of the page and may allocate.
#[unsafe(no_mangle)]
pub extern "C" fn h_quiet_alloc(callee: u64, this: u64, first: u64, second: u64, what: u32) -> u64 {
    run_quiet(callee, this, first, second, what)
}
/// Calls a regular expression method that runs nothing of the page.
#[unsafe(no_mangle)]
pub extern "C" fn h_quiet_rx(callee: u64, this: u64, first: u64, second: u64, what: u32) -> u64 {
    run_quiet(callee, this, first, second, what)
}
/// Whether `RegExp.prototype[Symbol.match]` is the stock native function.
fn match_protocol_clean(vm: &Vm) -> bool {
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_MATCH);
    let Some(entry) = crate::builtins::object::own_entry(vm, proto, atom) else {
        return false;
    };
    if entry.flags.is_accessor() {
        return false;
    }
    let Some(id) = entry.value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| {
                core::ptr::fn_addr_eq(
                    native.func,
                    crate::builtins::regexp::regexp_match as crate::vm::NativeFnPtr,
                )
            })
}
/// `object[key]` when that runs nothing of the page, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_elem(object: u64, key: u64) -> u64 {
    rt().helper_calls[20] += 1;
    let vm = vm();
    // Lets compiled capture-only `match` paths run again after prototype changes.
    if *regexp_proto_epoch() != vm.heap.shapes.global_proto_epoch() && match_protocol_clean(vm) {
        *regexp_proto_epoch() = vm.heap.shapes.global_proto_epoch();
    }
    let (obj, k) = (Value::from_bits(object), Value::from_bits(key));
    if let (Some(id), Some(n)) = (obj.as_object(), k.as_i32())
        && n >= 0
    {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Ordinary && header.flags & crate::heap::FLAG_EXOTIC == 0 {
            if let Some(elements) = header.elements {
                if let Some(value) = vm.heap.elements.get_elem(elements, n as u32)
                    && !value.is_empty()
                {
                    return value.to_bits();
                }
            } else if header.shape.is_dynamic() {
                let shape = header.shape.0;
                let known = u64::from(shape) << 32 | u64::from(n as u32);
                let at = ((shape.wrapping_mul(0x9E37_79B1) ^ (n as u32).wrapping_mul(0x85EB_CA6B))
                    >> 24) as usize;
                let e = int_named_cache()[at];
                if e.known == known {
                    if e.slot < ABSENT {
                        let value = vm::read_own_slot(vm, id, header, e.slot as u16);
                        if !value.is_empty() {
                            return value.to_bits();
                        }
                    } else if (e.slot == ABSENT_NULL_PROTO && header.proto.is_none())
                        || (e.slot == ABSENT_OBJ_PROTO
                            && header.proto == vm.intrinsics.object_proto
                            && *int_named_protos() == vm.heap.shapes.global_proto_epoch()
                            && header
                                .proto
                                .is_some_and(|proto| plain_leaf_proto(vm, proto)))
                    {
                        return Value::UNDEFINED.to_bits();
                    }
                }
                let atom = if n < 10 {
                    vm.atoms.find_bytes(&[b'0' + n as u8])
                } else {
                    let digits = &mut [0u8; INT_DIGITS];
                    vm.atoms.find_bytes(decimal_digits(n, digits))
                };
                match atom {
                    None => match header.proto {
                        None => {
                            remember_int_named(at, known, ABSENT_NULL_PROTO);
                            return Value::UNDEFINED.to_bits();
                        }
                        Some(proto) => {
                            if plain_leaf_proto(vm, proto) {
                                if header.proto == vm.intrinsics.object_proto {
                                    remember_absent_obj_proto(vm, at, known);
                                }
                                return Value::UNDEFINED.to_bits();
                            }
                        }
                    },
                    Some(atom) => {
                        if let Some(slot) = crate::vm::ic::place(vm, header.shape, atom) {
                            if !slot.flags.is_accessor() {
                                remember_int_named(at, known, u32::from(slot.offset));
                                let value = vm::read_own_slot(vm, id, header, slot.offset);
                                if !value.is_empty() {
                                    return value.to_bits();
                                }
                            }
                        } else {
                            match header.proto {
                                None => {
                                    remember_int_named(at, known, ABSENT_NULL_PROTO);
                                    return Value::UNDEFINED.to_bits();
                                }
                                Some(proto) => {
                                    if let Some(v) = vm::peek_plain(vm, proto, atom)
                                        && !v.is_empty()
                                    {
                                        if v.is_undefined()
                                            && header.proto == vm.intrinsics.object_proto
                                            && plain_leaf_proto(vm, proto)
                                        {
                                            remember_absent_obj_proto(vm, at, known);
                                        }
                                        return v.to_bits();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let value = vm::element(vm, obj, k);
    if value.is_empty() {
        SENTINEL
    } else {
        value.to_bits()
    }
}
/// Writes the global binding named by `name`, when the interpreter's fast path would. Unlocated
/// or watched bindings return 0 so the interpreter locates or unwatches them once.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_global_slot(name: u32, val: u64) -> i32 {
    let at = name as usize & (SET_GLOBAL_SLOTS - 1);
    let cached = set_global_cache()[at];
    if cached.name == name {
        let slot = (cached.slot >> 4) as u16;
        return i32::from(vm().set_global_at(slot, Value::from_bits(val)));
    }
    set_global_slot_miss(name, at, val)
}
/// Handles the first write to a global slot and remembers it for later writes.
#[cold]
#[inline(never)]
fn set_global_slot_miss(name: u32, at: usize, val: u64) -> i32 {
    let vm = vm();
    let Some(slot) = vm.slot_to_hold(atom_of(name)) else {
        return 0;
    };
    // A held slot keeps its name: removal vacates it for the same name only.
    vm.keep_global(slot);
    set_global_cache()[at] = SetGlobalEntry {
        name,
        slot: u32::from(slot) * 16,
    };
    i32::from(vm.set_global_at(slot, Value::from_bits(val)))
}
/// `obj[name] = val` for a plain object when that runs nothing of the page. Returns whether it
/// did it.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_any(obj: u64, name: u32, val: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    let atom = atom_of(name);
    i32::from(crate::vm::plain_object::assign(
        vm,
        id,
        atom,
        Value::from_bits(val),
    ))
}
/// `object[key] = value` when that runs nothing of the page. Returns whether it did it.
#[unsafe(no_mangle)]
pub extern "C" fn h_set_elem(object: u64, key: u64, value: u64) -> i32 {
    rt().helper_calls[21] += 1;
    let vm = vm();
    let [object, key, value] = [object, key, value].map(Value::from_bits);
    let ok = match set_dense_element(vm, object, key, value) {
        Some(done) => done,
        None => vm::set_element(vm, object, key, value),
    };
    if ok && unsafe { peek32(area() + AREA_ARRAY_PROTO_CLEAN) } == 0 {
        refresh_array_proto(vm);
    }
    i32::from(ok)
}
/// Whether `header` is an extensible dense array with no element attributes or exotic rules.
#[inline]
fn plain_dense_array(header: ObjHeader) -> bool {
    let plain = FLAG_EXTENSIBLE | FLAG_IS_PROTO | 0b110 | crate::heap::FLAG_SHARED_ELEMENTS;
    header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.flags & plain == FLAG_EXTENSIBLE
        && header.flags & crate::heap::FLAG_EXOTIC == 0
}
/// Writes `object[key] = value` on a plain dense array: an overwrite, a hole or an append.
fn set_dense_element(vm: &mut Vm, object: Value, key: Value, value: Value) -> Option<bool> {
    let id = object.as_object()?;
    let index = u32::try_from(key.as_i32()?).ok()?;
    let mut header = vm.heap.header(id);
    if !plain_dense_array(header) || index >= crate::builtins::MAX_DENSE_ARRAY_LEN {
        return None;
    }
    let Some(elements) = header.elements else {
        if index != 0 || !crate::vm::ic::inherits_no_index_at(vm, header.proto, index) {
            return None;
        }
        let kind = if value.is_i32() {
            ElementsKind::PackedI32(vec![value.as_i32_unchecked()])
        } else if value.is_f64() {
            ElementsKind::PackedF64(vec![value.as_f64_unchecked()])
        } else {
            ElementsKind::PackedValues(vec![value])
        };
        header.elements = Some(vm.heap.alloc_elements(kind));
        vm.heap.set_header(id, &header);
        return Some(true);
    };
    let len = vm.heap.elements.len(elements);
    if index < len {
        return overwrite_dense_element(vm, elements, index, value)
            .or_else(|| fill_dense_hole(vm, elements, header.proto, index, value));
    }
    if index != len || !crate::vm::ic::inherits_no_index_at(vm, header.proto, index) {
        return None;
    }
    append_dense_element(vm, elements, index, value)
}
/// Overwrites an element below the length when the value fits the dense storage unchanged.
fn overwrite_dense_element(
    vm: &mut Vm,
    elements: crate::value::ElementsId,
    index: u32,
    value: Value,
) -> Option<bool> {
    let at = index as usize;
    let mut slot = vm
        .heap
        .elements
        .get_mut_storing_at(elements, index, value)?;
    match &mut *slot {
        ElementsKind::PackedI32(list) if value.is_i32() => {
            *list.get_mut(at)? = value.as_i32_unchecked();
            Some(true)
        }
        ElementsKind::InlineI32 { len, data } if value.is_i32() && at < usize::from(*len) => {
            data[at] = value.as_i32_unchecked();
            Some(true)
        }
        ElementsKind::PackedF64(list) if value.is_number() => {
            let number = value.as_f64()?;
            *list.get_mut(at)? = number;
            Some(true)
        }
        ElementsKind::PackedValues(list) => {
            let item = list.get_mut(at)?;
            if item.is_empty() {
                return None;
            }
            *item = value;
            Some(true)
        }
        ElementsKind::InlineValue(item) if at == 0 && !item.is_empty() => {
            *item = value;
            Some(true)
        }
        _ => None,
    }
}
/// Writes `value` into a hole below the length when no prototype has an index at `index`.
fn fill_dense_hole(
    vm: &mut Vm,
    elements: crate::value::ElementsId,
    proto: Option<ObjectId>,
    index: u32,
    value: Value,
) -> Option<bool> {
    let at = index as usize;
    let hole = match vm.heap.elements.get(elements)? {
        ElementsKind::PackedValues(list) => list.get(at).is_some_and(|v| v.is_empty()),
        _ => false,
    };
    if !hole || !crate::vm::ic::inherits_no_index_at(vm, proto, index) {
        return None;
    }
    let mut slot = vm
        .heap
        .elements
        .get_mut_storing_at(elements, index, value)?;
    let ElementsKind::PackedValues(list) = &mut *slot else {
        return None;
    };
    *list.get_mut(at)? = value;
    Some(true)
}
/// Appends `value` at `index == len` of a dense array, widening its storage when needed.
fn append_dense_element(
    vm: &mut Vm,
    elements: crate::value::ElementsId,
    index: u32,
    value: Value,
) -> Option<bool> {
    if vm.heap.elements.push_fast(elements, value).is_some() {
        return Some(true);
    }
    if matches!(
        vm.heap.elements.get(elements),
        Some(ElementsKind::Sparse(_))
    ) {
        return None;
    }
    let mut slot = vm.heap.elements.get_mut_at(elements, index)?;
    slot.set(index, value);
    Some(true)
}
/// The first write to an old object since the last collection.
#[unsafe(no_mangle)]
pub extern "C" fn h_wrote(id: u32) {
    if let Some(id) = ObjectId::from_raw(id) {
        vm().heap.record_write(id);
    }
}
/// The same for the elements of an array, of which only `at` changes.
#[unsafe(no_mangle)]
pub extern "C" fn h_wrote_element(elements: u32, _at: u32) {
    let vm = vm();
    if let Some(id) = crate::value::ElementsId::from_raw(elements) {
        let _ = vm.heap.elements.get_mut(id);
    }
}
/// The same for a captured variable.
#[unsafe(no_mangle)]
pub extern "C" fn h_wrote_upvalue(raw: u32) {
    vm().heap.upvalues.note_write(raw);
}
/// The slot of a `switch` for a value, one past the last for a value without a case. Its cases are
/// among the constants of the link data.
#[unsafe(no_mangle)]
pub extern "C" fn h_clause(at: u32, mask: u32, value: u64) -> u32 {
    let slots =
        unsafe { core::slice::from_raw_parts(at as usize as *const Value, mask as usize + 1) };
    let vm = vm();
    let mut charge = crate::compiler::case_table::CaseFuel {
        fuel: vm.fuel,
        remainder: vm.work_remainder,
    };
    let outcome = vm::find_case(
        &mut vm.heap.strings,
        slots,
        Value::from_bits(value),
        &mut charge,
    );
    vm.fuel = charge.fuel;
    vm.work_remainder = charge.remainder;
    match outcome {
        Some(found) => found.map_or(mask + 1, |slot| slot as u32),
        None => u32::MAX,
    }
}
/// Appends the property that turns `id` into `shape`, past the inline slots.
#[unsafe(no_mangle)]
pub extern "C" fn h_push_slot(id: u32, shape: u32, value: u64) {
    let vm = vm();
    let Some(id) = ObjectId::from_raw(id) else {
        return;
    };
    let slot = vm
        .heap
        .shapes
        .shape(ShapeId(shape))
        .map_or(0, |s| s.last_slot().offset);
    let val = Value::from_bits(value);
    if vm.heap.push_shaped_slot(id, ShapeId(shape), slot, val) {
        return;
    }
    let _ = vm::write_own_slot(vm, id, slot, val);
}
/// Whether `proto` is an ordinary object with no elements, no proxy shape and no prototype.
#[inline]
pub(super) fn plain_leaf_proto(vm: &Vm, proto: ObjectId) -> bool {
    let ph = vm.heap.header(proto);
    ph.kind == ObjectKind::Ordinary
        && ph.elements.is_none()
        && ph.shape != ShapeId::PROXY
        && ph.proto.is_none()
}
/// Stores `slot` for the shape and index in `known` at cache index `at`.
#[inline]
fn remember_int_named(at: usize, known: u64, slot: u32) {
    int_named_cache()[at] = IntNamedEntry {
        known,
        slot,
        _pad: 0,
    };
}
/// Clears plain-`Object.prototype` absence entries when the prototype epoch moved.
#[inline]
fn sync_absent_obj_proto_epoch(vm: &Vm) {
    let epoch = vm.heap.shapes.global_proto_epoch();
    if *int_named_protos() != epoch {
        for entry in int_named_cache().iter_mut() {
            if entry.slot == ABSENT_OBJ_PROTO {
                entry.known = 0;
            }
        }
        for entry in named_cache().iter_mut() {
            if entry.slot == ABSENT_NAMED_OBJ {
                entry.known = u64::MAX;
            }
        }
        *int_named_protos() = epoch;
    }
}
/// Remembers that integer key `known` reads as `undefined` with plain `Object.prototype`.
#[inline]
fn remember_absent_obj_proto(vm: &Vm, at: usize, known: u64) {
    sync_absent_obj_proto_epoch(vm);
    remember_int_named(at, known, ABSENT_OBJ_PROTO);
}
/// Remembers that string key `known` is absent on its shape and on plain `Object.prototype`.
#[inline]
fn remember_absent_named_obj_proto(vm: &Vm, at: usize, known: u64) {
    sync_absent_obj_proto_epoch(vm);
    named_cache()[at] = NamedEntry {
        known,
        slot: ABSENT_NAMED_OBJ,
        gc: vm.heap.gc_count() as u32,
    };
}
/// `UNDEFINED` when a name missing from the atom table is not on a leaf plain prototype.
#[inline]
fn absent_from_proto(vm: &Vm, proto: Option<ObjectId>) -> u64 {
    let Some(proto) = proto else {
        return Value::UNDEFINED.to_bits();
    };
    let ph = vm.heap.header(proto);
    if ph.kind == ObjectKind::Ordinary
        && ph.elements.is_none()
        && ph.shape != ShapeId::PROXY
        && ph.proto.is_none()
    {
        return Value::UNDEFINED.to_bits();
    }
    SENTINEL
}
/// `peek_plain` from `proto`, remembering a plain chain that gives `undefined`.
#[inline]
fn peek_plain_proto(vm: &mut Vm, proto: Option<ObjectId>, atom: Atom) -> u64 {
    let Some(proto) = proto else {
        return Value::UNDEFINED.to_bits();
    };
    let epoch = vm.heap.shapes.global_proto_epoch();
    let raw = proto.raw();
    let at = ((raw ^ atom.0.wrapping_mul(0x9E37_79B1)) & 255) as usize;
    if rt().proto_absent[at] == (raw, atom.0, epoch) {
        return Value::UNDEFINED.to_bits();
    }
    match vm::peek_plain(vm, proto, atom) {
        Some(v) if !v.is_empty() => {
            if v.is_undefined() {
                vm::watch_chain(vm, proto);
                rt().proto_absent[at] = (raw, atom.0, vm.heap.shapes.global_proto_epoch());
            }
            v.to_bits()
        }
        _ => SENTINEL,
    }
}
/// `peek_plain` for a string key, or `SENTINEL` when reading runs page code.
#[inline]
fn peek_plain_named(vm: &mut Vm, id: ObjectId, key: StringId) -> u64 {
    let atom = string_to_atom(vm, key);
    match vm::peek_plain(vm, id, atom) {
        Some(v) if !v.is_empty() => v.to_bits(),
        _ => SENTINEL,
    }
}
/// Cache slot for a dynamic shape and string or symbol key id in the named caches.
#[inline]
fn named_slot(shape: u32, sid: u32) -> usize {
    let hi = shape.wrapping_mul(0x9E37_79B1) >> 8;
    let lo = sid.wrapping_mul(0x85EB_CA6B) >> 12;
    ((hi ^ lo) & 1023) as usize
}
/// `obj[key]` for an object or array whose shape has no own named properties.
#[inline]
fn get_named_empty(vm: &mut Vm, header: ObjHeader, key: StringId) -> u64 {
    if header.proto.is_none() {
        return Value::UNDEFINED.to_bits();
    }
    let on_object_proto = header.proto == vm.intrinsics.object_proto;
    if on_object_proto && *int_named_protos() == vm.heap.shapes.global_proto_epoch() {
        let known = u64::from(key.0);
        let e = named_cache()[named_slot(0, key.0)];
        if e.known == known && e.gc == vm.heap.gc_count() as u32 && e.slot == ABSENT_NAMED_OBJ {
            return Value::UNDEFINED.to_bits();
        }
    }
    let object_proto = on_object_proto && header.proto.is_some_and(|p| plain_leaf_proto(vm, p));
    let res = match crate::vm::string_key::find_string_atom(vm, key) {
        Some(atom) => peek_plain_proto(vm, header.proto, atom),
        None => absent_from_proto(vm, header.proto),
    };
    if object_proto && res == Value::UNDEFINED.to_bits() {
        remember_absent_named_obj_proto(vm, named_slot(0, key.0), u64::from(key.0));
    }
    res
}
/// Role of a short ASCII key on an array.
enum ArrayKey {
    Index(u32),
    Length,
    Other,
}
/// Parses a short ASCII string key as an array index without flattening it.
fn key_index_bytes(vm: &Vm, key: StringId) -> Option<u32> {
    let strings = &vm.heap.strings;
    let len = strings.len(key);
    if len == 0 || len > 10 || !strings.is_ascii(key) {
        return None;
    }
    strings.with_key_text(key, parse_key_index)
}
/// Classifies `key` on an array as an index, `length` or another name.
fn array_key_kind(vm: &Vm, key: StringId) -> ArrayKey {
    let strings = &vm.heap.strings;
    let len = strings.len(key);
    if len == 0 || len > 10 || !strings.is_ascii(key) {
        return ArrayKey::Other;
    }
    strings.with_key_text(key, |text| {
        if let Some(index) = parse_key_index(text) {
            ArrayKey::Index(index)
        } else if text == b"length" {
            ArrayKey::Length
        } else {
            ArrayKey::Other
        }
    })
}
/// Own named data property `atom` of a plain shape or dictionary, else `None`.
fn own_named_value(vm: &mut Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Option<u64> {
    if header.shape == ShapeId::DICT {
        let entry = vm.heap.dicts.get_raw(header.aux)?.get(atom)?;
        if entry.flags.is_accessor() || entry.value.is_empty() {
            return Some(SENTINEL);
        }
        return Some(entry.value.to_bits());
    }
    let slot = crate::vm::ic::place(vm, header.shape, atom)?;
    if slot.flags.is_accessor() {
        return Some(SENTINEL);
    }
    let value = vm::read_own_slot(vm, id, header, slot.offset);
    Some(if value.is_empty() {
        SENTINEL
    } else {
        value.to_bits()
    })
}
/// `obj[key]` for `key` parsed as array index `index`: elements, own names, prototypes.
fn get_named_index(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    key: StringId,
    index: u32,
    array: bool,
) -> u64 {
    if let Some(elements) = header.elements
        && let Some(value) = vm.heap.elements.get_elem(elements, index)
        && !value.is_empty()
    {
        return value.to_bits();
    }
    if header.shape == ShapeId::DICT || header.shape.is_dynamic() {
        if let Some(atom) = crate::vm::string_key::find_string_atom(vm, key)
            && let Some(value) = own_named_value(vm, id, header, atom)
        {
            return value;
        }
    } else if !matches!(header.shape, ShapeId::EMPTY | ShapeId::DENSE_ARRAY) {
        return SENTINEL;
    }
    let ok_proto = header.proto.is_none()
        || (header.proto == vm.intrinsics.array_proto || !array)
            && crate::vm::ic::inherits_no_index_at(vm, header.proto, index);
    if ok_proto {
        return Value::UNDEFINED.to_bits();
    }
    SENTINEL
}
/// `obj[key]` for a non-index string key on a plain shape, dictionary or prototype.
fn get_named_slow(vm: &mut Vm, id: ObjectId, header: ObjHeader, key: StringId) -> u64 {
    let shape = header.shape;
    if matches!(shape, ShapeId::EMPTY | ShapeId::DENSE_ARRAY) {
        return get_named_empty(vm, header, key);
    }
    if shape != ShapeId::DICT && !shape.is_dynamic() {
        return SENTINEL;
    }
    let Some(atom) = crate::vm::string_key::find_string_atom(vm, key) else {
        return absent_from_proto(vm, header.proto);
    };
    if let Some(value) = own_named_value(vm, id, header, atom) {
        return value;
    }
    peek_plain_proto(vm, header.proto, atom)
}
/// `obj[key]` for an array without exotic flags: indices, `length`, names and prototypes.
#[cold]
#[inline(never)]
fn get_named_array(vm: &mut Vm, id: ObjectId, header: ObjHeader, key: StringId) -> u64 {
    let shape = header.shape;
    if shape != ShapeId::EMPTY
        && shape != ShapeId::DENSE_ARRAY
        && shape != ShapeId::DICT
        && !shape.is_dynamic()
    {
        return SENTINEL;
    }
    match array_key_kind(vm, key) {
        ArrayKey::Index(index) => get_named_index(vm, id, header, key, index, true),
        ArrayKey::Length => {
            crate::vm::property::current_array_length(vm, id, header, Atom::LENGTH).to_bits()
        }
        ArrayKey::Other => get_named_slow(vm, id, header, key),
    }
}
/// `obj[key]` for an ordinary object with elements: elements, own names, prototypes.
#[cold]
#[inline(never)]
fn get_named_elements(vm: &mut Vm, id: ObjectId, header: ObjHeader, key: StringId) -> u64 {
    let shape = header.shape;
    if shape != ShapeId::EMPTY && shape != ShapeId::DICT && !shape.is_dynamic() {
        return SENTINEL;
    }
    if let Some(index) = key_index_bytes(vm, key) {
        return get_named_index(vm, id, header, key, index, false);
    }
    get_named_slow(vm, id, header, key)
}
/// `obj[key]` for a string key that names a data property or nothing, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_named(obj: u64, key: u64) -> u64 {
    let vm = vm();
    rt().helper_calls[8] += 1;
    let (Some(id), Some(key)) = (
        Value::from_bits(obj).as_object(),
        Value::from_bits(key).as_string(),
    ) else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Ordinary
        && header.elements.is_none()
        && header.flags & crate::heap::FLAG_EXOTIC == 0
    {
        let shape = header.shape;
        if shape == ShapeId::EMPTY {
            return get_named_empty(vm, header, key);
        }
        if shape == ShapeId::DICT {
            let atom = match crate::vm::string_key::find_string_atom(vm, key) {
                Some(atom) => atom,
                None => return absent_from_proto(vm, header.proto),
            };
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && let Some(entry) = dict.get(atom)
            {
                if entry.flags.is_accessor() || entry.value.is_empty() {
                    return SENTINEL;
                }
                return entry.value.to_bits();
            }
            return peek_plain_proto(vm, header.proto, atom);
        }
        if shape.is_dynamic() {
            let shape_raw = shape.0;
            let known = u64::from(shape_raw) << 32 | u64::from(key.0);
            let at = named_slot(shape_raw, key.0);
            let gc = vm.heap.gc_count() as u32;
            let e = named_cache()[at];
            let slot = if e.known == known && e.gc == gc {
                if e.slot == ABSENT_NULL_PROTO && header.proto.is_none() {
                    return Value::UNDEFINED.to_bits();
                }
                if e.slot == ABSENT_NAMED_OBJ
                    && header.proto == vm.intrinsics.object_proto
                    && *int_named_protos() == vm.heap.shapes.global_proto_epoch()
                {
                    return Value::UNDEFINED.to_bits();
                }
                e.slot
            } else {
                own_slot_ordinary(vm, id, header, key)
            };
            if slot < ABSENT_NAMED_OBJ {
                return vm::read_own_slot(vm, id, header, slot as u16).to_bits();
            }
            if slot == ABSENT_NAMED_OBJ {
                if header.proto.is_none()
                    || (header.proto == vm.intrinsics.object_proto
                        && *int_named_protos() == vm.heap.shapes.global_proto_epoch()
                        && header.proto.is_some_and(|p| plain_leaf_proto(vm, p)))
                {
                    return Value::UNDEFINED.to_bits();
                }
                return match crate::vm::string_key::find_string_atom(vm, key) {
                    Some(atom) => peek_plain_proto(vm, header.proto, atom),
                    None => absent_from_proto(vm, header.proto),
                };
            }
            if slot == ABSENT {
                if header.proto.is_none() {
                    named_cache()[at] = NamedEntry {
                        known,
                        slot: ABSENT_NULL_PROTO,
                        gc: vm.heap.gc_count() as u32,
                    };
                    return Value::UNDEFINED.to_bits();
                }
                let res = match crate::vm::string_key::find_string_atom(vm, key) {
                    Some(atom) => peek_plain_proto(vm, header.proto, atom),
                    None => absent_from_proto(vm, header.proto),
                };
                if res == Value::UNDEFINED.to_bits()
                    && header.proto == vm.intrinsics.object_proto
                    && header.proto.is_some_and(|p| plain_leaf_proto(vm, p))
                {
                    remember_absent_named_obj_proto(vm, at, known);
                }
                return res;
            }
            return peek_plain_named(vm, id, key);
        }
    }
    if header.flags & crate::heap::FLAG_EXOTIC == 0 && header.kind == ObjectKind::Array {
        return get_named_array(vm, id, header, key);
    }
    if header.flags & crate::heap::FLAG_EXOTIC == 0
        && header.kind == ObjectKind::Ordinary
        && header.elements.is_some()
    {
        return get_named_elements(vm, id, header, key);
    }
    let slot = own_slot(vm, id, key);
    if slot < ABSENT_NAMED_OBJ {
        return vm::read_own_slot(vm, id, header, slot as u16).to_bits();
    }
    peek_plain_named(vm, id, key)
}
/// Symbol-keyed path of `h_get_keyed`, kept out of line so the string path stays compact.
#[inline(never)]
fn get_keyed_symbol(
    vm: &mut Vm,
    cell: u32,
    id: ObjectId,
    obj: u64,
    key: u64,
    sym: crate::value::SymbolId,
) -> u64 {
    let atom = Atom::from_symbol(sym);
    if crate::vm::is_private_atom(atom) {
        return SENTINEL;
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Ordinary && header.flags & crate::heap::FLAG_EXOTIC == 0 {
        let shape = header.shape;
        if shape.is_dynamic() {
            if let Some(slot) = vm.heap.shapes.lookup(shape, atom) {
                if slot.flags.is_accessor() {
                    return SENTINEL;
                }
                let val = vm::read_own_slot(vm, id, header, slot.offset);
                if val.is_empty() {
                    return SENTINEL;
                }
                if header.elements.is_none() && sym.0 < 0x8000_0000 {
                    let sid = sym.0 | 0x8000_0000;
                    let known = u64::from(shape.0) << 32 | u64::from(sid);
                    let at = named_slot(shape.0, sid);
                    named_cache()[at] = NamedEntry {
                        known,
                        slot: u32::from(slot.offset),
                        gc: vm.heap.gc_count() as u32,
                    };
                }
                let cap = u32::from(header.inline_cap);
                let offset = u32::from(slot.offset);
                unsafe {
                    poke64(cell, key);
                    poke32(cell + 8, shape.0);
                    // Past the inline slots, the top bit says that this is an offset into the
                    // other storage.
                    poke32(
                        cell + 12,
                        if offset < cap {
                            32 + 8 * offset
                        } else {
                            (1 << 31) | (8 * (offset - cap))
                        },
                    );
                    poke32(cell + 20, header.inline_cap.into());
                    poke32(cell + 16, vm.heap.gc_count() as u32);
                }
                return val.to_bits();
            }
            return peek_plain_proto(vm, header.proto, atom);
        }
        if shape == ShapeId::EMPTY {
            return peek_plain_proto(vm, header.proto, atom);
        }
        if shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(header.aux)
                && let Some(entry) = dict.get(atom)
            {
                return if entry.flags.is_accessor() || entry.value.is_empty() {
                    SENTINEL
                } else {
                    entry.value.to_bits()
                };
            }
            return peek_plain_proto(vm, header.proto, atom);
        }
    }
    let value = vm::element(vm, Value::from_bits(obj), Value::from_bits(key));
    if value.is_empty() {
        SENTINEL
    } else {
        value.to_bits()
    }
}
/// `obj[key]` for a site that remembers one shape and key: `[key, shape, slot, collections]`. A
/// freed string's number can come back as another text, so the entry lasts until the next
/// collection.
#[unsafe(no_mangle)]
pub extern "C" fn h_get_keyed(cell: u32, obj: u64, key: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return SENTINEL;
    };
    let key_val = Value::from_bits(key);
    if let Some(k) = key_val.as_string() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Ordinary && header.shape.is_dynamic() {
            let slot = own_slot(vm, id, k);
            if slot < ABSENT_NAMED_OBJ {
                let cap = u32::from(header.inline_cap);
                unsafe {
                    poke64(cell, key);
                    poke32(cell + 8, header.shape.0);
                    // Past the inline slots, the top bit says that this is an offset into the
                    // other storage.
                    poke32(
                        cell + 12,
                        if slot < cap {
                            32 + 8 * slot
                        } else {
                            (1 << 31) | (8 * (slot - cap))
                        },
                    );
                    poke32(cell + 20, header.inline_cap.into());
                    poke32(cell + 16, vm.heap.gc_count() as u32);
                }
                return vm::read_own_slot(vm, id, header, slot as u16).to_bits();
            }
            if slot == ABSENT_NAMED_OBJ {
                if header.proto.is_none()
                    || (header.proto == vm.intrinsics.object_proto
                        && *int_named_protos() == vm.heap.shapes.global_proto_epoch()
                        && header.proto.is_some_and(|p| plain_leaf_proto(vm, p)))
                {
                    return Value::UNDEFINED.to_bits();
                }
                return match crate::vm::string_key::find_string_atom(vm, k) {
                    Some(atom) => peek_plain_proto(vm, header.proto, atom),
                    None => absent_from_proto(vm, header.proto),
                };
            }
            if slot == ABSENT {
                let res = match crate::vm::string_key::find_string_atom(vm, k) {
                    Some(atom) => peek_plain_proto(vm, header.proto, atom),
                    None => absent_from_proto(vm, header.proto),
                };
                if res == Value::UNDEFINED.to_bits()
                    && header.proto == vm.intrinsics.object_proto
                    && header.proto.is_some_and(|p| plain_leaf_proto(vm, p))
                {
                    let shape = header.shape.0;
                    let known = u64::from(shape) << 32 | u64::from(k.0);
                    let at = named_slot(shape, k.0);
                    remember_absent_named_obj_proto(vm, at, known);
                }
                return res;
            }
            return peek_plain_named(vm, id, k);
        }
        return h_get_named(obj, key);
    }
    if let Some(sym) = key_val.as_symbol() {
        return get_keyed_symbol(vm, cell, id, obj, key, sym);
    }
    SENTINEL
}
/// The value of a number as an `f64`.
#[inline(always)]
fn number_as_f64(value: Value) -> f64 {
    if value.is_i32() {
        f64::from(value.as_i32_unchecked())
    } else {
        value.as_f64_unchecked()
    }
}
/// The array of the values in `vals`, stored in the most packed elements kind that fits them.
fn array_from_slice(heap: &mut Heap, proto: Option<ObjectId>, vals: &[Value]) -> u64 {
    let kind = match vals {
        [] => None,
        [v0] if v0.is_i32() => Some(ElementsKind::InlineI32 {
            len: 1,
            data: [v0.as_i32_unchecked(), 0, 0],
        }),
        [v0] if !v0.is_empty() => Some(ElementsKind::InlineValue(*v0)),
        [a, b] if Value::both_i32(*a, *b) => Some(ElementsKind::InlineI32 {
            len: 2,
            data: [a.as_i32_unchecked(), b.as_i32_unchecked(), 0],
        }),
        [a, b] if Value::both_number(*a, *b) => Some(ElementsKind::PackedF64(vec![
            number_as_f64(*a),
            number_as_f64(*b),
        ])),
        [a, b] => Some(ElementsKind::PackedValues(vec![*a, *b])),
        [a, b, c] if a.is_i32() && b.is_i32() && c.is_i32() => Some(ElementsKind::InlineI32 {
            len: 3,
            data: [
                a.as_i32_unchecked(),
                b.as_i32_unchecked(),
                c.as_i32_unchecked(),
            ],
        }),
        [a, b, c] if a.is_number() && b.is_number() && c.is_number() => {
            Some(ElementsKind::PackedF64(vec![
                number_as_f64(*a),
                number_as_f64(*b),
                number_as_f64(*c),
            ]))
        }
        [a, b, c, d] if a.is_i32() && b.is_i32() && c.is_i32() && d.is_i32() => {
            Some(ElementsKind::PackedI32(vec![
                a.as_i32_unchecked(),
                b.as_i32_unchecked(),
                c.as_i32_unchecked(),
                d.as_i32_unchecked(),
            ]))
        }
        [a, b, c, d] if a.is_number() && b.is_number() && c.is_number() && d.is_number() => {
            Some(ElementsKind::PackedF64(vec![
                number_as_f64(*a),
                number_as_f64(*b),
                number_as_f64(*c),
                number_as_f64(*d),
            ]))
        }
        vals => Some(crate::builtins::array_ops::kind_from_values(vals)),
    };
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = proto;
    // Stress builds would collect here, and only the caller knows what else is alive.
    let rests = match kind {
        Some(kind) => {
            header.elements = Some(heap.alloc_elements(kind));
            Some(heap.rests(true))
        }
        None => None,
    };
    let array = heap.alloc_object(SlabClass::Class0, header);
    if let Some(rests) = rests {
        heap.rests(rests);
    }
    Value::from_object(array).to_bits()
}
/// The array of `n` values from register `at` on.
#[unsafe(no_mangle)]
pub extern "C" fn h_array(at: u32, n: u32) -> u64 {
    let vm = vm();
    let vals = &vm.regs[at as usize..(at + n) as usize];
    array_from_slice(&mut vm.heap, vm.intrinsics.array_proto, vals)
}
/// The array of `n` values stored contiguously at linear-memory address `ptr`.
#[unsafe(no_mangle)]
pub extern "C" fn h_array_mem(ptr: u32, n: u32) -> u64 {
    let vm = vm();
    let vals: &[Value] = if n == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(ptr as usize as *const Value, n as usize) }
    };
    array_from_slice(&mut vm.heap, vm.intrinsics.array_proto, vals)
}
/// An ordinary object of `class` with the given header fields and `n` inline values at `ptr`.
#[unsafe(no_mangle)]
pub extern "C" fn h_obj_mem(class: u32, shape: u32, proto: u32, ptr: u32, n: u32) -> u64 {
    let vm = vm();
    let c = SlabClass::from_u8(class as u8).unwrap_or(SlabClass::Class3);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId(shape);
    header.proto = ObjectId::from_raw(proto);
    let count = (n as usize).min(usize::from(c.inline_slots()));
    let values: &[Value] = if count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(ptr as usize as *const Value, count) }
    };
    // Stress builds would collect here, and only the caller knows what else is alive.
    let rests = vm.heap.rests(true);
    let obj = vm.heap.alloc_object_inline_slice(c, header, values);
    vm.heap.rests(rests);
    Value::from_object(obj).to_bits()
}
/// `new Array(length)`, or `SENTINEL` when that throws.
#[unsafe(no_mangle)]
pub extern "C" fn h_new_array(length: i32) -> u64 {
    let array = u32::try_from(length)
        .ok()
        .and_then(|length| crate::builtins::array_with_len(vm(), length).ok());
    array.map_or(SENTINEL, Value::to_bits)
}
/// `Object.keys(obj)` for a plain object, array or dictionary, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_keys(obj: u64) -> u64 {
    rt().helper_calls[9] += 1;
    let rec = keys_of_shape(obj);
    if rec != 0 {
        return h_keys_make(rec);
    }
    let vm = vm();
    match keys_general(vm, obj) {
        Some(values) => new_array(vm, values),
        None => SENTINEL,
    }
}
/// The own enumerable keys of an array or an ordinary object with elements or a dict.
fn keys_general(vm: &mut Vm, obj: u64) -> Option<Vec<Value>> {
    let id = Value::from_bits(obj).as_object()?;
    let header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_EXOTIC != 0 {
        return None;
    }
    let shape = header.shape;
    let shape_ok = shape == ShapeId::EMPTY || shape == ShapeId::DICT || shape.is_dynamic();
    let kind_ok = (header.kind == ObjectKind::Ordinary && shape_ok)
        || (header.kind == ObjectKind::Array && (shape_ok || shape == ShapeId::DENSE_ARRAY));
    if !kind_ok {
        return None;
    }
    let mut indices = Vec::new();
    present_element_indices(vm, header.elements, &mut indices);
    let mut named = Vec::new();
    let dense = header.kind == ObjectKind::Array
        && (shape == ShapeId::EMPTY || shape == ShapeId::DENSE_ARRAY);
    if !dense {
        collect_named_keys(vm, header, &mut indices, &mut named);
    }
    indices.sort_unstable();
    indices.dedup();
    let mut values = Vec::with_capacity(indices.len() + named.len());
    for index in indices {
        values.push(index_key(vm, index));
    }
    for atom in named {
        let key = crate::vm::atom_key_value(vm, atom);
        values.push(vm.gale_canonical(key));
    }
    Some(values)
}
/// Appends the indices of dense `elements` that hold a value.
fn present_element_indices(
    vm: &Vm,
    elements: Option<crate::value::ElementsId>,
    out: &mut Vec<u32>,
) {
    let kind = elements.and_then(|e| vm.heap.elements.get(e));
    match kind {
        None | Some(ElementsKind::Empty) => {}
        Some(ElementsKind::PackedI32(data)) => out.extend(0..data.len() as u32),
        Some(ElementsKind::PackedF64(data)) => out.extend(0..data.len() as u32),
        Some(ElementsKind::PackedValues(data)) => out.extend(
            data.iter()
                .enumerate()
                .filter(|(_, v)| !v.is_empty())
                .map(|(i, _)| i as u32),
        ),
        Some(ElementsKind::InlineI32 { len, .. }) => out.extend(0..u32::from(*len)),
        Some(ElementsKind::InlineValue(value)) => {
            if !value.is_empty() {
                out.push(0);
            }
        }
        Some(ElementsKind::Sparse(map)) => out.extend(
            map.iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(index, _)| *index),
        ),
    }
}
/// The string key `"index"`, canonical and rooted for compiled code.
fn index_key(vm: &mut Vm, index: u32) -> Value {
    if index < 10 {
        return Value::from_string(StringId(1 + u32::from(b'0' + index as u8)));
    }
    let mut digits = [0u8; 10];
    let mut start = digits.len();
    let mut rest = index;
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    let text = &digits[start..];
    if let Some(&id) = rt().canon.get(text) {
        return Value::from_string(id);
    }
    let id = vm.heap.strings.intern_latin1(text);
    vm.gale_canonical(Value::from_string(id))
}
/// Collects own enumerable named properties, splitting array-index keys into `indices`.
fn collect_named_keys(vm: &Vm, header: ObjHeader, indices: &mut Vec<u32>, named: &mut Vec<Atom>) {
    let mut push = |atom: Atom| {
        if atom.is_symbol() || crate::vm::is_private_atom(atom) {
            return;
        }
        if let Some(text) = vm.atoms.resolve(atom)
            && let Some(idx) = parse_key_index(text.as_bytes())
        {
            indices.push(idx);
            return;
        }
        named.push(atom);
    };
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux) {
            for entry in dict.iter() {
                if entry.flags.contains(PropertyFlags::ENUMERABLE) {
                    push(entry.atom);
                }
            }
        }
        return;
    }
    for (atom, _, flags) in crate::vm::property_cold::shape_props(vm, header.shape) {
        if flags.contains(PropertyFlags::ENUMERABLE) {
            push(atom);
        }
    }
}
/// Parses an ECMA-262 array index (canonical decimal below `u32::MAX`) from ASCII bytes.
fn parse_key_index(bytes: &[u8]) -> Option<u32> {
    let (&first, rest) = bytes.split_first()?;
    if !first.is_ascii_digit() || (first == b'0' && !rest.is_empty()) || bytes.len() > 10 {
        return None;
    }
    let mut idx = u32::from(first - b'0');
    for &b in rest {
        let d = b.checked_sub(b'0').filter(|&d| d <= 9)?;
        idx = idx.checked_mul(10)?.checked_add(u32::from(d))?;
    }
    (idx != u32::MAX).then_some(idx)
}
/// The record of names of a plain object's shape, or 0.
fn keys_of_shape(obj: u64) -> u32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    let header = vm.heap.header(id);
    let shape = header.shape;
    if header.kind != ObjectKind::Ordinary
        || header.elements.is_some()
        || shape == ShapeId::DICT
        || header.flags & crate::heap::FLAG_EXOTIC != 0
    {
        return 0;
    }
    let r = rt();
    if r.last_keys.0 == shape.0 && r.last_keys.1 != 0 {
        return r.last_keys.1;
    }
    if let std::collections::hash_map::Entry::Vacant(free) = r.keys_cache.entry(shape.0) {
        let Some(keys) = vm::shape_keys(vm, shape) else {
            return 0;
        };
        let values: Vec<Value> = keys.into_iter().map(|k| vm.gale_canonical(k)).collect();
        let slots: Vec<u32> = values
            .iter()
            .map(|k| {
                let atom = k.as_string().map(|k| string_to_atom(vm, k));
                atom.and_then(|a| vm.heap.shapes.lookup(shape, a))
                    .map_or(0, |s| u32::from(s.offset))
            })
            .collect();
        free.insert(Box::new(Keys {
            len: values.len() as u32,
            data: values.as_ptr(),
            shape: shape.0,
            slots: slots.leak().as_ptr(),
            values,
        }));
    }
    let rec = addr(&*r.keys_cache[&shape.0]);
    r.last_keys = (shape.0, rec);
    rec
}
/// The record of names of a plain object, array or dictionary, or 0. Records for the last kind
/// live in a 64 slot ring; shape 0 would match an object without a shape.
#[unsafe(no_mangle)]
pub extern "C" fn h_keys_of(obj: u64) -> u32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return __slow_h_keys_of(obj);
    };
    let (kind, _, flags) = vm.heap.callee_words(id);
    if kind == ObjectKind::Ordinary
        && vm.heap.elements_of(id).is_none()
        && flags & crate::heap::FLAG_EXOTIC == 0
    {
        let shape = vm.heap.shape_of(id);
        let r = rt();
        if shape != ShapeId::DICT && r.last_keys.0 == shape.0 && r.last_keys.1 != 0 {
            return r.last_keys.1;
        }
    }
    __slow_h_keys_of(obj)
}
/// Slow path for `h_keys_of`: builds or looks up the names record and fills the key ring.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_keys_of(obj: u64) -> u32 {
    let rec = keys_of_shape(obj);
    if rec != 0 {
        return rec;
    }
    let vm = vm();
    let rests = vm.heap.rests(true);
    let values = keys_general(vm, obj);
    vm.heap.rests(rests);
    let Some(values) = values else {
        return 0;
    };
    let r = rt();
    let slot = r.temp_keys_next & 63;
    let boxed = Box::new(Keys {
        len: values.len() as u32,
        data: values.as_ptr(),
        shape: u32::MAX,
        slots: core::ptr::null(),
        values,
    });
    let rec = addr(&*boxed);
    if slot < r.temp_keys.len() {
        r.temp_keys[slot] = boxed;
    } else {
        r.temp_keys.push(boxed);
    }
    r.temp_keys_next = (slot + 1) & 63;
    rec
}
/// The names that `for...in` visits on a plain object, or 0 when it takes more than its shape to
/// tell.
#[unsafe(no_mangle)]
pub extern "C" fn h_forin(obj: u64) -> u32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    let word = vm.heap.get_word(id.raw(), 0);
    let epoch = vm.heap.shapes.global_proto_epoch();
    let at = ((word ^ (word >> 24)) & 63) as usize;
    let e = rt().forin[at];
    if e.0 == word && e.1 == epoch {
        let (kind, _, flags) = vm.heap.callee_words(id);
        if vm.heap.elements_of(id).is_none()
            && kind == ObjectKind::Ordinary
            && flags & crate::heap::FLAG_EXOTIC == 0
        {
            return e.2;
        }
    }
    __slow_h_forin(obj)
}
/// Slow path for `h_forin`: builds the names record and fills the `for...in` cache.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_forin(obj: u64) -> u32 {
    let vm = vm();
    let Some(id) = Value::from_bits(obj).as_object() else {
        return 0;
    };
    let word = vm.heap.get_word(id.raw(), 0);
    let at = ((word ^ (word >> 24)) & 63) as usize;
    let rec = keys_of_shape(obj);
    if rec == 0 || !vm::enumerates_only_own(vm, id) {
        return 0;
    }
    if let Some(proto) = vm.heap.proto_of(id) {
        vm::watch_chain(vm, proto);
    }
    rt().forin[at] = (word, vm.heap.shapes.global_proto_epoch(), rec);
    rec
}
/// The position after the next name that the object still has, or 0 at the end. For objects whose
/// shape changed on the way.
#[unsafe(no_mangle)]
pub extern "C" fn h_forin_next(rec: u32, obj: u64, index: u32) -> u32 {
    let keys = unsafe { &*(rec as usize as *const Keys) };
    for i in index..keys.len {
        if h_in(keys.values[i as usize].to_bits(), obj) != 0 {
            return i + 1;
        }
    }
    0
}
/// The list a deopted `for-in` continues with, and the object it visits. Compiled code spills
/// one register for the iterator, so the list itself marks the register to fill in.
struct ForInMade {
    list: u32,
    target: u64,
}
thread_local! {
    static FORIN_MADE: core::cell::RefCell<Vec<ForInMade>> =
        const { core::cell::RefCell::new(Vec::new()) };
}
/// The interpreter's iterator for a loop that compiled code ran so far, from position `index`.
#[unsafe(no_mangle)]
pub extern "C" fn h_forin_make(rec: u32, obj: u64, index: u32) -> u64 {
    if rec == 0 {
        return obj;
    }
    let vm = vm();
    let roots = vm.enter_roots();
    vm.root_temp(Value::from_bits(obj));
    // SAFETY: compiled code passes the record `h_forin` returned for this loop.
    let keys = unsafe { &*(rec as usize as *const Keys) };
    let len = keys.len as usize;
    let start = (index as usize).min(len);
    let shape = ShapeId(keys.shape);
    let fast = shape.is_dynamic();
    let stride = if fast { 2 } else { 1 };
    let mut items = Vec::with_capacity(1 + (len - start) * stride);
    items.push(if fast {
        Value::from_i32(shape.0 as i32)
    } else {
        Value::from_i32(-1)
    });
    for i in start..len {
        let key = keys.values[i];
        items.push(key);
        if fast {
            let atom = key.as_string().map(|text| string_to_atom(vm, text));
            let slot = atom.and_then(|atom| vm.heap.shapes.lookup(shape, atom));
            let offset = slot
                .filter(|slot| !slot.flags.is_accessor())
                .map_or(Value::from_i32(-1), |slot| {
                    Value::from_i32(i32::from(slot.offset))
                });
            items.push(offset);
        }
    }
    let list = new_array(vm, items);
    vm.exit_roots(roots);
    let Some(id) = Value::from_bits(list).as_object() else {
        return obj;
    };
    FORIN_MADE.with(|made| {
        let mut made = made.borrow_mut();
        if made.len() >= 64 {
            made.remove(0);
        }
        made.push(ForInMade {
            list: id.raw(),
            target: obj,
        });
    });
    list
}
/// Writes the four registers of every `for-in` that a deopt stub spilled as one list value.
pub(super) fn restore_forin(vm: &mut Vm, base: u32, frames: &[DeoptFrame], fns: &[FnMeta]) {
    let made: Vec<ForInMade> = FORIN_MADE.with(|cell| core::mem::take(&mut *cell.borrow_mut()));
    for entry in made {
        let Some(list_id) = ObjectId::from_raw(entry.list) else {
            continue;
        };
        let Some(elems) = vm.heap.elements_of(list_id).map(|elems| elems.raw()) else {
            continue;
        };
        let Some(slot) = frame_slot(vm, base, frames, fns, list_id) else {
            continue;
        };
        vm.gale_note_regs_high(slot.saturating_add(4));
        let Some(regs) = vm.regs.get_mut(slot..slot.saturating_add(4)) else {
            continue;
        };
        regs[0] = Value::from_bits(entry.target);
        regs[1] = Value::from_i32(1);
        regs[2] = Value::from_object(list_id);
        regs[3] = Value::from_i32(elems as i32);
    }
}
/// The register of the deopt frames that holds the list object, as an index into `vm.regs`.
fn frame_slot(
    vm: &Vm,
    base: u32,
    frames: &[DeoptFrame],
    fns: &[FnMeta],
    list_id: ObjectId,
) -> Option<usize> {
    for (k, f) in frames.iter().enumerate() {
        let Some(meta) = fns.get(f.f as usize) else {
            continue;
        };
        let start = base as usize + f.win as usize;
        let next = frames.get(k + 1).map_or(usize::MAX, |g| g.win as usize);
        let limit = next
            .saturating_sub(f.win as usize)
            .min(usize::from(meta.max_regs));
        let end = start.saturating_add(limit).min(vm.regs.len());
        let Some(regs) = vm.regs.get(start..end) else {
            continue;
        };
        if let Some(at) = regs.iter().position(|v| v.as_object() == Some(list_id)) {
            return Some(start + at);
        }
    }
    None
}
/// The constant with this text, if there is one so far, else the string itself.
#[unsafe(no_mangle)]
pub extern "C" fn h_canon(text: u64) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(text).as_string() else {
        return text;
    };
    if is_canonical(id) {
        return text;
    }
    let len = vm.heap.strings.len(id) as usize;
    if len == 0 {
        return Value::from_string(StringId::EMPTY).to_bits();
    }
    let r = rt();
    if len >= 2 && r.canon_len_mask & (1u64 << len.min(63)) == 0 {
        return text;
    }
    let flat = vm.heap.strings.text(id).map(|t| match t {
        crate::string::Text::Latin1(_) => true,
        crate::string::Text::Utf16(_) | crate::string::Text::Wide(_) => false,
    });
    if flat == Some(false) {
        return text;
    }
    let finish = |bytes: &[u8]| -> u64 {
        if let [b] = bytes
            && *b < 128
        {
            return Value::from_string(StringId(u32::from(*b) + 1)).to_bits();
        }
        r.canon
            .get(bytes)
            .map_or(text, |&c| Value::from_string(c).to_bits())
    };
    if flat == Some(true) {
        return match vm.heap.strings.text(id) {
            Some(crate::string::Text::Latin1(bytes)) => finish(bytes),
            _ => text,
        };
    }
    match vm.heap.strings.as_latin1(id) {
        Some(bytes) => finish(bytes),
        None => text,
    }
}
/// The array that `Object.keys` returned, once something needs it.
#[unsafe(no_mangle)]
pub extern "C" fn h_keys_make(rec: u32) -> u64 {
    let keys = unsafe { &*(rec as usize as *const Keys) };
    new_array(vm(), keys.values.clone())
}
pub(super) fn new_array(vm: &mut Vm, values: Vec<Value>) -> u64 {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = vm.intrinsics.array_proto;
    header.elements = if values.is_empty() {
        None
    } else {
        Some(vm.heap.alloc_elements(ElementsKind::PackedValues(values)))
    };
    // Stress builds would collect here, and only the caller knows what else is alive.
    let rests = vm.heap.rests(true);
    let array = vm.heap.alloc_object(SlabClass::Class0, header);
    vm.heap.rests(rests);
    Value::from_object(array).to_bits()
}
/// Whether dynamic `shape` has an own property for string `s`, using the named slot cache.
fn has_own_dynamic_str(vm: &mut Vm, shape: ShapeId, s: StringId) -> i32 {
    let shape_raw = shape.0;
    let known = u64::from(shape_raw) << 32 | u64::from(s.0);
    let at = named_slot(shape_raw, s.0);
    let gc = vm.heap.gc_count() as u32;
    let e = named_cache()[at];
    if e.known == known && e.gc == gc {
        return i32::from(e.slot < ABSENT_NAMED_OBJ);
    }
    let Some(atom) = crate::vm::string_key::find_string_atom(vm, s) else {
        return 0;
    };
    match crate::vm::ic::place(vm, shape, atom) {
        Some(slot) => {
            if !slot.flags.is_accessor() {
                named_cache()[at] = NamedEntry {
                    known,
                    slot: u32::from(slot.offset),
                    gc,
                };
            }
            1
        }
        None => {
            let index_like = vm
                .atoms
                .resolve(atom)
                .is_none_or(|n| n.starts_with(|c: char| c.is_ascii_digit()));
            if !index_like {
                named_cache()[at] = NamedEntry {
                    known,
                    slot: ABSENT,
                    gc,
                };
            }
            0
        }
    }
}
/// Whether `obj` has an own property for `key`: 1, 0, or -1 when the general path must decide.
#[unsafe(no_mangle)]
pub extern "C" fn h_has_own(obj: u64, key: u64) -> i32 {
    #[derive(Clone, Copy)]
    enum Key {
        Index(u32),
        Atom(Atom),
        Str(StringId),
    }
    let vm = vm();
    rt().helper_calls[10] += 1;
    let Some(id) = Value::from_bits(obj).as_object() else {
        return -1;
    };
    let header = vm.heap.header(id);
    if header.shape == ShapeId::PROXY {
        return -1;
    }
    let dense_array = header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY;
    let ordinary =
        header.kind == ObjectKind::Ordinary && header.flags & crate::heap::FLAG_EXOTIC == 0;
    if !dense_array && !ordinary {
        return -1;
    }
    if ordinary && header.elements.is_none() && header.shape == ShapeId::EMPTY {
        return 0;
    }
    let key_val = Value::from_bits(key);
    if ordinary
        && header.elements.is_none()
        && header.shape.is_dynamic()
        && let Some(s) = key_val.as_string()
    {
        let shape1 = header.shape.0 + 1;
        let sid = s.0;
        let gc = vm.heap.gc_count() as u32;
        let slot =
            ((shape1.wrapping_mul(0x9E37_79B1) ^ sid.wrapping_mul(0x85EB_CA6B)) >> 24) as usize;
        let entry = has_own_cache()[slot];
        if entry.shape1 == shape1 && entry.str_id == sid && entry.gc == gc {
            return entry.result as i32;
        }
        let ans = has_own_dynamic_str(vm, header.shape, s);
        has_own_cache()[slot] = HasOwnEntry {
            shape1,
            str_id: sid,
            gc,
            result: ans as u32,
        };
        return ans;
    }
    let key = if let Some(s) = key_val.as_string() {
        Key::Str(s)
    } else if let Some(sym) = key_val.as_symbol() {
        let atom = Atom::from_symbol(sym);
        if crate::vm::is_private_atom(atom) {
            return -1;
        }
        Key::Atom(atom)
    } else if let Some(n) = key_val.as_i32() {
        if n >= 0 {
            Key::Index(n as u32)
        } else {
            let digits = &mut [0; INT_DIGITS];
            let Some(atom) = vm.atoms.find_bytes(decimal_digits(n, digits)) else {
                return 0;
            };
            Key::Atom(atom)
        }
    } else if key_val.is_undefined() || key_val.is_null() || key_val.is_bool() {
        let bytes: &[u8] = if key_val.is_undefined() {
            b"undefined"
        } else if key_val.is_null() {
            b"null"
        } else if key_val == Value::TRUE {
            b"true"
        } else {
            b"false"
        };
        let Some(atom) = vm.atoms.find_bytes(bytes) else {
            return 0;
        };
        Key::Atom(atom)
    } else {
        return -1;
    };
    if dense_array {
        return match key {
            Key::Index(idx) => dense_has(vm, header.elements, idx),
            Key::Atom(_) => 0,
            Key::Str(s) => {
                let atom = string_to_atom(vm, s);
                if atom == Atom::LENGTH {
                    return 1;
                }
                match crate::vm::property_cold::atom_index(vm, atom) {
                    Some(idx) => dense_has(vm, header.elements, idx),
                    None => 0,
                }
            }
        };
    }
    if header.elements.is_none() {
        match key {
            Key::Str(s) if header.shape == ShapeId::DICT => {
                return match crate::vm::string_key::find_string_atom(vm, s) {
                    Some(atom) => vm
                        .heap
                        .dicts
                        .get_raw(header.aux)
                        .map_or(-1, |d| i32::from(d.get(atom).is_some())),
                    None => {
                        if vm.heap.dicts.get_raw(header.aux).is_none() {
                            -1
                        } else {
                            0
                        }
                    }
                };
            }
            Key::Str(s) if header.shape.is_dynamic() => {
                return has_own_dynamic_str(vm, header.shape, s);
            }
            Key::Str(s) => match own_slot(vm, id, s) {
                ABSENT | ABSENT_NAMED_OBJ => return 0,
                UNKNOWN => {}
                _ => return 1,
            },
            Key::Index(idx) if header.shape.is_dynamic() => {
                let shape = header.shape.0;
                let known = u64::from(shape) << 32 | u64::from(idx);
                let at = ((shape.wrapping_mul(0x9E37_79B1) ^ idx.wrapping_mul(0x85EB_CA6B)) >> 24)
                    as usize;
                let e = int_named_cache()[at];
                if e.known == known {
                    return i32::from(e.slot < ABSENT);
                }
                let atom = if idx < 10 {
                    vm.atoms.find_bytes(&[b'0' + idx as u8])
                } else {
                    let digits = &mut [0u8; INT_DIGITS];
                    vm.atoms.find_bytes(decimal_digits(idx as i32, digits))
                };
                let Some(atom) = atom else {
                    if header.proto == vm.intrinsics.object_proto
                        && header.proto.is_some_and(|p| plain_leaf_proto(vm, p))
                    {
                        remember_absent_obj_proto(vm, at, known);
                    } else {
                        remember_int_named(at, known, ABSENT_NULL_PROTO);
                    }
                    return 0;
                };
                if let Some(slot) = crate::vm::ic::place(vm, header.shape, atom) {
                    if !slot.flags.is_accessor() {
                        remember_int_named(at, known, u32::from(slot.offset));
                    }
                    return 1;
                }
                if header.proto == vm.intrinsics.object_proto
                    && let Some(proto) = header.proto
                    && plain_leaf_proto(vm, proto)
                    && vm::peek_plain(vm, proto, atom).is_some_and(|v| v.is_undefined())
                {
                    remember_absent_obj_proto(vm, at, known);
                } else {
                    remember_int_named(at, known, ABSENT_NULL_PROTO);
                }
                return 0;
            }
            _ => {}
        }
    }
    if header.elements.is_some() {
        let idx = match key {
            Key::Index(i) => Some(i),
            Key::Atom(a) => crate::vm::property_cold::atom_index(vm, a),
            Key::Str(s) => {
                let a = string_to_atom(vm, s);
                crate::vm::property_cold::atom_index(vm, a)
            }
        };
        if let Some(idx) = idx {
            let hit = dense_has(vm, header.elements, idx);
            if hit != 0 {
                return hit;
            }
        }
    }
    let atom = match key {
        Key::Atom(a) => a,
        Key::Str(s) => string_to_atom(vm, s),
        Key::Index(idx) => {
            let digits = &mut [0; INT_DIGITS];
            let Some(atom) = vm.atoms.find_bytes(decimal_digits(idx as i32, digits)) else {
                return 0;
            };
            atom
        }
    };
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)
            .map_or(-1, |d| i32::from(d.get(atom).is_some()));
    }
    i32::from(vm.heap.shapes.lookup(header.shape, atom).is_some())
}
/// Whether dense `elements` holds `index`: 1 or 0.
fn dense_has(vm: &Vm, elements: Option<crate::value::ElementsId>, index: u32) -> i32 {
    let at = index as usize;
    let present = match elements.and_then(|e| vm.heap.elements.get(e)) {
        None | Some(ElementsKind::Empty) => false,
        Some(ElementsKind::PackedI32(d)) => at < d.len(),
        Some(ElementsKind::PackedF64(d)) => at < d.len(),
        Some(ElementsKind::PackedValues(d)) => d.get(at).is_some_and(|v| !v.is_empty()),
        Some(ElementsKind::InlineI32 { len, .. }) => at < usize::from(*len),
        Some(ElementsKind::InlineValue(v)) => at == 0 && !v.is_empty(),
        Some(ElementsKind::Sparse(map)) => map.get(&index).is_some_and(|v| !v.is_empty()),
    };
    i32::from(present)
}
/// `named_cache` slot value for a key absent on shape AND absent on plain `Object.prototype`.
pub(super) const ABSENT_NAMED_OBJ: u32 = u32::MAX - 2; // 0xFFFF_FFFD (-3)
pub(super) const ABSENT: u32 = u32::MAX - 1; // 0xFFFF_FFFE (-2)
pub(super) const UNKNOWN: u32 = u32::MAX; // 0xFFFF_FFFF (-1)
/// `int_named` slot value for a key that `header.proto == None` makes `undefined`.
const ABSENT_NULL_PROTO: u32 = ABSENT;
/// `int_named` slot value for a key that plain `Object.prototype` makes `undefined`.
const ABSENT_OBJ_PROTO: u32 = ABSENT + 1;
/// Where an ordinary object keeps the data property with this string key. A shape never changes its
/// answer; entries last until the next collection.
#[inline]
pub(super) fn own_slot(vm: &mut Vm, id: ObjectId, key: StringId) -> u32 {
    // Other kinds have properties that their shape does not show, like a function's name.
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary {
        return UNKNOWN;
    }
    own_slot_ordinary(vm, id, header, key)
}
/// `own_slot` for an object whose kind is already known to be ordinary.
#[inline]
fn own_slot_ordinary(vm: &mut Vm, _id: ObjectId, header: ObjHeader, key: StringId) -> u32 {
    let shape = header.shape;
    let known = u64::from(shape.0) << 32 | u64::from(key.0);
    let at = named_slot(shape.0, key.0);
    let gc = vm.heap.gc_count() as u32;
    let e = named_cache()[at];
    if e.known == known && e.gc == gc {
        return e.slot;
    }
    if shape == ShapeId::DICT || shape == ShapeId::PROXY {
        return UNKNOWN;
    }
    let atom = string_to_atom(vm, key);
    let slot = match vm.heap.shapes.lookup(shape, atom) {
        Some(s) if s.flags.is_accessor() => return UNKNOWN,
        Some(s) => u32::from(s.offset),
        None => {
            let index_like = vm
                .atoms
                .resolve(atom)
                .is_none_or(|n| n.bytes().next().is_some_and(|b| b.is_ascii_digit()));
            if index_like {
                return UNKNOWN;
            }
            ABSENT
        }
    };
    if shape.is_dynamic() {
        named_cache()[at] = NamedEntry { known, slot, gc };
    }
    slot
}
/// Upvalue `index` of a closure that is not unique. `EMPTY` cannot be told from a missing cell,
/// which cannot happen.
#[unsafe(no_mangle)]
pub extern "C" fn h_upval(closure: u32, index: u32) -> u64 {
    vm::upvalue_of(vm(), closure, index as usize)
        .unwrap_or(Value::UNDEFINED)
        .to_bits()
}
#[unsafe(no_mangle)]
pub extern "C" fn h_set_upval(closure: u32, index: u32, value: u64) {
    vm::set_upvalue_of(vm(), closure, index as usize, Value::from_bits(value));
}
/// Address of the `UpvalId` list of `callee`, or 0 when it is not a closure.
#[unsafe(no_mangle)]
pub extern "C" fn h_closure_ups(callee: u32) -> u32 {
    let vm = vm();
    let Some(id) = ObjectId::from_raw(callee) else {
        return 0;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return 0;
    }
    let raw = header.payload as u32;
    let list = if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        crate::heap::UpvalListId::from_raw(raw)
    } else {
        vm.heap.closures.get_raw(raw).map(|data| data.upvalues)
    };
    let Some(list) = list else {
        return 0;
    };
    vm.heap.upval_lists.slice(list).as_ptr() as usize as u32
}
/// Compiled code wrote a watched cell, whose value sits at `at` in the arena.
#[unsafe(no_mangle)]
pub extern "C" fn h_cell_written(at: u32) {
    let vm = vm();
    cell_written(vm, at / size_of::<Option<UpvalueCell>>() as u32);
}
#[unsafe(no_mangle)]
pub extern "C" fn h_push(array: u64, value: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return -1;
    };
    let (kind, _, flags) = vm.heap.callee_words(id);
    let blocked = FLAG_IS_PROTO
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_SHARED_ELEMENTS;
    if kind != ObjectKind::Array
        || vm.heap.shape_of(id) != ShapeId::DENSE_ARRAY
        || flags & (FLAG_EXTENSIBLE | blocked) != FLAG_EXTENSIBLE
    {
        return -1;
    }
    let value = Value::from_bits(value);
    if let Some(elements) = vm.heap.elements_of(id)
        && let Some(len) = vm.heap.elements.push_fast(elements, value)
    {
        return len;
    }
    __slow_h_push(id.raw(), value.to_bits())
}
/// Appends to an array that needs elements allocation or a slow grow.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_push(id_raw: u32, value: u64) -> i32 {
    let vm = vm();
    let Some(id) = ObjectId::from_raw(id_raw) else {
        return -1;
    };
    let value = Value::from_bits(value);
    let mut header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_SHARED_ELEMENTS != 0 {
        return -1;
    }
    let Some(elements) = header.elements else {
        let list = crate::builtins::array_ops::kind_from_values(&[value]);
        header.elements = Some(vm.heap.alloc_elements(list));
        vm.heap.set_header(id, &header);
        return 1;
    };
    let Some(mut slot) = vm.heap.elements.get_mut(elements) else {
        return -1;
    };
    match &mut *slot {
        ElementsKind::Empty => {
            *slot = crate::builtins::array_ops::kind_from_values(&[value]);
            1
        }
        ElementsKind::PackedI32(v) if v.len() < 60_000 => {
            if let Some(n) = value.as_i32() {
                v.push(n);
                v.len() as i32
            } else {
                crate::builtins::array_ops::push_dense(&mut slot, &[value]).map_or(-1, |n| n as i32)
            }
        }
        ElementsKind::PackedF64(v) if v.len() < 60_000 => {
            if let Some(f) = value.as_f64() {
                v.push(f);
                v.len() as i32
            } else {
                crate::builtins::array_ops::push_dense(&mut slot, &[value]).map_or(-1, |n| n as i32)
            }
        }
        ElementsKind::PackedValues(v) if v.len() < 60_000 => {
            v.push(value);
            v.len() as i32
        }
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => {
            crate::builtins::array_ops::push_dense(&mut slot, &[value]).map_or(-1, |n| n as i32)
        }
        _ => -1,
    }
}
/// Whether no prototype index at `len` or `len + 1` intercepts a two-element append.
#[inline]
fn two_indices_clear(vm: &mut Vm, proto: Option<ObjectId>, len: u32) -> bool {
    crate::vm::ic::inherits_no_index_at(vm, proto, len)
        && crate::vm::ic::inherits_no_index_at(vm, proto, len + 1)
}
/// Appends two values to an array with dense elements, or `-1` when it cannot stay dense.
fn push_two(
    vm: &mut Vm,
    elements: crate::value::ElementsId,
    proto: Option<ObjectId>,
    first: Value,
    second: Value,
) -> i32 {
    let len = vm.heap.elements.len(elements);
    if matches!(
        vm.heap.elements.get(elements),
        Some(ElementsKind::Sparse(_))
    ) || len + 2 > 60_000
        || !two_indices_clear(vm, proto, len)
    {
        return -1;
    }
    let Some(mut slot) = vm.heap.elements.get_mut(elements) else {
        return -1;
    };
    crate::builtins::array_ops::push_dense(&mut slot, &[first, second])
        .map_or(-1, |new_len| new_len as i32)
}
/// Appends two values to a plain dense array at once, else `-1` without changing it.
#[unsafe(no_mangle)]
pub extern "C" fn h_push2(array: u64, v0: u64, v1: u64) -> i32 {
    let vm = vm();
    let Some(id) = Value::from_bits(array).as_object() else {
        return -1;
    };
    let (kind, _, flags) = vm.heap.callee_words(id);
    let blocked = FLAG_IS_PROTO
        | crate::heap::FLAG_FROZEN
        | crate::heap::FLAG_SEALED
        | crate::heap::FLAG_EXOTIC
        | crate::heap::FLAG_SHARED_ELEMENTS;
    if kind != ObjectKind::Array
        || vm.heap.shape_of(id) != ShapeId::DENSE_ARRAY
        || flags & (FLAG_EXTENSIBLE | blocked) != FLAG_EXTENSIBLE
    {
        return -1;
    }
    // The guard compiled dense-array writes use: clean prototypes and empty prototype elements.
    let proto = vm.heap.proto_of(id);
    let object_proto = vm.intrinsics.object_proto;
    let clear = unsafe { peek32(area() + AREA_ARRAY_PROTO_CLEAN) } != 0
        && proto == vm.intrinsics.array_proto
        && proto.is_some_and(|proto| {
            let own = vm.heap.elements_of(proto);
            own.is_none_or(|eid| matches!(vm.heap.elements.get(eid), Some(ElementsKind::Empty)))
        })
        && object_proto.is_some_and(|object| vm.heap.elements_of(object).is_none());
    if !clear {
        return __slow_h_push2(id.raw(), v0, v1);
    }
    let Some(elements) = vm.heap.elements_of(id) else {
        return __slow_h_push2(id.raw(), v0, v1);
    };
    match vm
        .heap
        .elements
        .push2_fast(elements, Value::from_bits(v0), Value::from_bits(v1))
    {
        Some(len) => len,
        None => __slow_h_push2(id.raw(), v0, v1),
    }
}
/// Appends two values to a dense array that needs elements allocation or a slow grow.
#[cold]
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn __slow_h_push2(id_raw: u32, v0: u64, v1: u64) -> i32 {
    let vm = vm();
    let Some(id) = ObjectId::from_raw(id_raw) else {
        return -1;
    };
    let (first, second) = (Value::from_bits(v0), Value::from_bits(v1));
    let mut header = vm.heap.header(id);
    if !plain_dense_array(header) {
        return -1;
    }
    let Some(elements) = header.elements else {
        if !two_indices_clear(vm, header.proto, 0) {
            return -1;
        }
        let list = crate::builtins::array_ops::kind_from_values(&[first, second]);
        header.elements = Some(vm.heap.alloc_elements(list));
        vm.heap.set_header(id, &header);
        return 2;
    };
    push_two(vm, elements, header.proto, first, second)
}

#[cfg(test)]
mod tests {
    use crate::builtins::number_ops::{INT_DIGITS, int_digits};

    use super::decimal_digits;

    #[test]
    fn decimal_digits_match_int_digits() {
        let mut expected = [0u8; INT_DIGITS];
        let mut actual = [0u8; INT_DIGITS];
        let edge = [
            0,
            1,
            9,
            10,
            99,
            100,
            -1,
            -99,
            -100,
            123_456_789,
            i32::MAX,
            i32::MIN,
        ];
        for value in edge.iter().copied().chain(-1000..=1000) {
            assert_eq!(
                decimal_digits(value, &mut actual),
                int_digits(value, 10, &mut expected),
                "{value}"
            );
        }
    }
}
