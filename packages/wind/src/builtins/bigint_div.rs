// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


    BigInt, BigIntOverflow, BigUint, Sign, mul_schoolbook_into, mul_wide, sqr_schoolbook_into,
    trim_slice,

const MAX_DIVISOR_LIMBS: usize = 64;

#[derive(Clone, Default)]
pub(crate) struct DivisionScratch {
}

impl DivisionScratch {
    fn release_large_buffers(&mut self) {
            if buffer.capacity() > MAX_CACHED_LIMBS {
                *buffer = Vec::new();
            }
        }
    }

    }
}

pub(crate) fn try_rem_fast(
) -> Result<Option<BigInt>, BigIntOverflow> {
pub(crate) fn try_div_fast(
) -> Result<BigInt, BigIntOverflow> {
    div_or_rem_fast(scratch, x, y, true, y_id, gc_count).map(|value| value.unwrap_or(BigInt::ZERO))
pub(crate) fn try_rem(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
) -> Result<BigInt, BigIntOverflow> {
pub(crate) fn try_div(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    y: &BigInt,
) -> Result<BigInt, BigIntOverflow> {
) -> Result<BigInt, BigIntOverflow> {
        return Err(BigIntOverflow);
        return Ok(if want_quotient {
        });
    Ok(div_or_rem_fast(scratch, x, y, want_quotient, 0, 0)?.unwrap_or_else(|| x.clone()))
) -> Result<Option<BigInt>, BigIntOverflow> {
    if y.is_zero() {
        return Err(BigIntOverflow);
    }
                return Ok(if want_quotient {
                });
            return Ok(Some(if want_quotient {
            }));
            return Err(BigIntOverflow);
                return Ok(Some(from_u64_word(x.sign(), x_slice[0] & (d - 1))));
                return Ok(Some(if y.sign() == Sign::Plus {
                }));
            return Ok(Some(div_by_pow2_u64(
            )?));
            div_by_u64(scratch, quotient_sign(x, y), x_slice, d)?
        return Ok(Some(result));
    }
        return Err(BigIntOverflow);
        return Ok(if want_quotient {
        });
            return Ok(if want_quotient {
            });
            return Ok(Some(if want_quotient {
            }));
    }
        let value = if want_quotient {
            x.checked_div(y)?
        } else {
            x.checked_rem(y)?
        };
        return Ok(Some(value));
            && let Some(rem) = crate::builtins::bigint_mod::rem_slices(x.sign(), x_slice, y_slice)?
            return Ok(Some(rem));
        div_long(scratch, quotient_sign(x, y), x_slice, divisor)?
        rem_long(scratch, x.sign(), x_slice, divisor)?
    scratch.release_large_buffers();
    Ok(Some(result))
}

    }
        return BigInt::ZERO;
    }
}

    let mut r = u0.wrapping_sub(q1.wrapping_mul(d));
    if r > q0 {
        q1 = q1.wrapping_sub(1);
        r = r.wrapping_add(d);
    }
    if r >= d {
        q1 = q1.wrapping_add(1);
        r = r.wrapping_sub(d);
    }
    (q1, r)
}

fn div_by_u64(
    scratch: &mut DivisionScratch,
    q_sign: Sign,
    x_slice: &[u64],
    d: u64,
) -> Result<BigInt, BigIntOverflow> {
    let x_len = x_slice.len();
    let mut iter = x_slice.iter().rev().copied();
        } else {
        };
    BigInt::try_from_u64_slice(q_sign, &quotient[..x_len])
) -> Result<BigInt, BigIntOverflow> {
        return Ok(from_u64_word(q_sign, word));
    let result = BigInt::try_from_u64_slice(q_sign, &scratch.quotient[..out_len]);
pub(crate) fn try_mul_mod_fast(
) -> Result<Option<BigInt>, BigIntOverflow> {
        return Ok(Some(BigInt::ZERO));
    let Some(m_slice) = modulus.magnitude().heap_limbs() else {
        return Ok(None);
    };
        return Ok(None);
) -> Result<BigInt, BigIntOverflow> {
        Ordering::Less => return BigInt::try_from_u64_slice(prod_sign, prod),
        Ordering::Equal => return Ok(BigInt::ZERO),
            && let Some(rem) = crate::builtins::bigint_mod::rem_slices(prod_sign, prod, m_slice)?
            return Ok(rem);
    let res = rem_long(scratch, prod_sign, prod, divisor)?;
    Ok(res)
) -> Result<BigInt, BigIntOverflow> {
) -> Result<BigInt, BigIntOverflow> {
) -> Result<Option<BigInt>, BigIntOverflow> {
        return mul_mod_4x4(scratch, prod_sign, x_slice, y_slice, divisor, same).map(Some);
        return mul_mod_6x6(scratch, prod_sign, x_slice, y_slice, divisor).map(Some);
        return Ok(None);
        Ordering::Less => return Ok(Some(BigInt::try_from_u64_slice(prod_sign, prod)?)),
        Ordering::Equal => return Ok(Some(BigInt::ZERO)),
            && let Some(rem) = crate::builtins::bigint_mod::rem_slices(prod_sign, prod, m_slice)?
            return Ok(Some(rem));
    let res = rem_long_product(scratch, prod_sign, prod_len, divisor)?;
    Ok(Some(res))
fn normalize_divisor(raw: &[u64], shift: u32, out: &mut [u64]) {
    if shift == 0 {
        out.copy_from_slice(raw);
        return;
    }
    let mut carry = 0u64;
    for (dst, &src) in out.iter_mut().zip(raw) {
        *dst = (src << shift) | carry;
        carry = src >> (64 - shift);
    }
}

fn prepare_divisor(
    scratch: &mut DivisionScratch,
    divisor: Divisor<'_>,
) -> Result<(), BigIntOverflow> {
        return Ok(());
    prepare_divisor_slow(scratch, divisor)
fn prepare_divisor_slow(
    scratch: &mut DivisionScratch,
    divisor: Divisor<'_>,
) -> Result<(), BigIntOverflow> {
        return Ok(());
    scratch.divisor_raw.extend_from_slice(y_digits);
    let shift = y_digits[n - 1].leading_zeros();
    Ok(())
fn load_dividend_inverted(x_digits: &[u64], shift: u32, out: &mut [u64]) {
        for (slot, &limb) in out[..len].iter_mut().zip(x_digits) {
        }
    for (slot, &limb) in out[..len].iter_mut().zip(x_digits) {
            }
        }
fn finish_rem(
    dividend: &mut [u64],
    n: usize,
    shift: u32,
    x_sign: Sign,
) -> Result<BigInt, BigIntOverflow> {
    } else {
        }
    }
    BigInt::try_from_u64_slice(x_sign, rem)
) -> Result<BigInt, BigIntOverflow> {
    prepare_divisor(scratch, divisor)?;
) -> Result<BigInt, BigIntOverflow> {
    prepare_divisor(scratch, divisor)?;
) -> Result<BigInt, BigIntOverflow> {
    prepare_divisor(scratch, divisor)?;
    BigInt::try_from_u64_slice(q_sign, &quotient[..=m])
}

#[cfg(test)]
