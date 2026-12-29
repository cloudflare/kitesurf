pub(crate) fn rem_slices(
    x_sign: Sign,
    x_buf: &[u64],
    y_buf: &[u64],
) -> Result<Option<BigInt>, crate::bigint::BigIntOverflow> {
        return Ok(None);
        return Ok(None);
    Ok(Some(BigInt::try_from_u64_slice(x_sign, &out)?))
    let n = y_buf.len();
    let top = y_buf[n - 1];
        BigInt::try_from_u64_slice(x.sign(), &out).ok()
                bigint_div::try_rem(&mut scratch, &x, &y).unwrap(),
            ((BigUint::from(1u64) << 128u32) - &BigUint::ONE, 128),
            (
                (BigUint::from(1u64) << 128u32) - BigUint::from(u64::MAX),
                128,
            ),
            (
                (BigUint::from(1u64) << 129u32) - BigUint::from(u64::MAX),
                129,
            ),
            ((BigUint::from(1u64) << 130u32) - BigUint::from(5u64), 130),
            ((BigUint::from(1u64) << 255u32) - BigUint::from(19u64), 255),
            (
                (BigUint::from(1u64) << 256u32) - BigUint::from((1u64 << 32) + 977),
                256,
            ),
            ((BigUint::from(1u64) << 521u32) - &BigUint::ONE, 521),
    fn pseudo_mersenne_edges_match_bigint() {
            let max_x = (BigUint::from(1u64) << (2 * bits)) - &BigUint::ONE;
                &m - &BigUint::ONE,
                &m + &BigUint::ONE,
                (&m << 1u32) - &BigUint::ONE,
                &m << 1u32,
                &pow_b - &BigUint::ONE,
                &pow_b + &BigUint::ONE,
                (&m - &BigUint::ONE) * (&m - &BigUint::ONE),
                &max_mult - &BigUint::ONE,
            (BigUint::from(1u64) << 65u32) - &BigUint::ONE,
            (BigUint::from(1u64) << 127u32) - &BigUint::ONE,
            (BigUint::from(1u64) << 256u32) - (BigUint::from(1u64) << 64u32),
            (BigUint::from(1u64) << 704u32) - &BigUint::ONE,
            let x = (m * BigUint::from(3u64)) + BigUint::from(7u64);
    fn random_pairs_match_bigint() {
