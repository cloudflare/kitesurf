// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::{format, vec};
use alloc::vec::Vec;

use super::*;

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn limb(&mut self) -> u64 {
        match self.next() % 9 {
            0 | 1 => self.next(),
            2 => 0,
            3 => 1,
            4 => u64::from(u32::MAX),
            5 => 1u64 << 32,
            6 => (1u64 << 63) - 1,
            7 => 1u64 << 63,
            _ => u64::MAX,
        }
    }
}

fn biguint_from_u64_limbs(limbs: &[u64]) -> BigUint {
    let mut digits = Vec::with_capacity(limbs.len() * 2);
    for &limb in limbs {
        digits.push(limb as u32);
        digits.push((limb >> 32) as u32);
    }
    BigUint::new(digits)
}

fn fixed_magnitude(limbs: usize, seed: u64) -> BigUint {
    let mut words = Vec::with_capacity(limbs);
    for index in 0..limbs {
        let mixed = seed
            .wrapping_add((index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .rotate_left(17)
            | 1;
        words.push(mixed);
    }
    words[limbs - 1] |= 1u64 << 63;
    biguint_from_u64_limbs(&words)
}

fn check_all_signs(scratch: &mut DivisionScratch, x_mag: &BigUint, y_mag: &BigUint) {
    for (x_sign, y_sign) in [
        (Sign::Plus, Sign::Plus),
        (Sign::Plus, Sign::Minus),
        (Sign::Minus, Sign::Plus),
        (Sign::Minus, Sign::Minus),
    ] {
        let x = BigInt::from_biguint(x_sign, x_mag.clone());
        let y = BigInt::from_biguint(y_sign, y_mag.clone());
        assert_eq!(try_rem(scratch, &x, &y).unwrap(), &x % &y, "rem {x} % {y}");
        assert_eq!(try_div(scratch, &x, &y).unwrap(), &x / &y, "div {x} / {y}");
    }
}

#[test]
fn edge_values_match_bigint() {
    let mut scratch = DivisionScratch::default();
    let zero = BigUint::ZERO;
    for y_mag in [
        BigUint::from(1u64),
        BigUint::from(10u64),
        BigUint::from(u64::MAX),
        (BigUint::from(1u64) << 129u32) + BigUint::from(7u64),
        (BigUint::from(1u64) << 4095u32) + BigUint::from(19u64),
    ] {
        check_all_signs(&mut scratch, &zero, &y_mag);
    }
    for limbs in [1usize, 2, 3, 8, 64] {
        let y_mag = fixed_magnitude(limbs, 0x1234_5678_9abc_def0);
        let smaller = &y_mag - &BigUint::ONE;
        check_all_signs(&mut scratch, &y_mag, &y_mag);
        check_all_signs(&mut scratch, &smaller, &y_mag);
        check_all_signs(&mut scratch, &BigUint::from(1u64), &y_mag);
    }
    let divisors = [
        1u64,
        2,
        3,
        10,
        u64::from(u32::MAX),
        1u64 << 32,
        (1u64 << 63) - 1,
        1u64 << 63,
        u64::MAX - 1,
        u64::MAX,
    ];
    for &d in &divisors {
        let y_mag = BigUint::from(d);
        for limbs in [1usize, 2, 3, 8, 65] {
            let x_mag = fixed_magnitude(limbs, d ^ (limbs as u64));
            check_all_signs(&mut scratch, &x_mag, &y_mag);
        }
    }
    let mut powers = Vec::new();
    for bit in [1u32, 31, 32, 33, 62, 63, 64, 65, 127, 128, 129] {
        let base = BigUint::from(1u64) << bit;
        powers.push(base.clone());
        powers.push(&base - &BigUint::ONE);
        powers.push(&base + &BigUint::ONE);
    }
    for x_mag in &powers {
        for y_mag in &powers {
            if y_mag == &BigUint::ZERO {
                continue;
            }
            check_all_signs(&mut scratch, x_mag, y_mag);
        }
    }
    let x_mag = fixed_magnitude(9, 0xfeed_face_cafe_beef);
    let d1 = fixed_magnitude(4, 0x1111_2222_3333_4444);
    let d2 = fixed_magnitude(4, 0x5555_6666_7777_8888);
    assert_ne!(d1, d2);
    for _ in 0..2 {
        check_all_signs(&mut scratch, &x_mag, &d1);
        check_all_signs(&mut scratch, &x_mag, &d2);
    }
    let big_divisor = BigUint::from(1u64) << 4160u32;
    let big_dividend = fixed_magnitude(130, 0x0f0f_0f0f_0f0f_0f0f);
    check_all_signs(&mut scratch, &big_dividend, &big_divisor);
}

#[test]
fn add_back_correction_matches_bigint() {
    let mut scratch = DivisionScratch::default();
    for d0 in [1u64, 1u64 << 63, u64::MAX] {
        for sh in [0u32, 1, 7, 31, 32, 62] {
            let y_mag =
                BigUint::new(vec![d0 as u32, (d0 >> 32) as u32, 0, 0, 1, 0x8000_0000]) >> sh;
            let x_mag =
                BigUint::new(vec![0, 0, 0, 0, 0xffff_ffff, 0x7fff_ffff, 0, 0x8000_0000]) >> sh;
            check_all_signs(&mut scratch, &x_mag, &y_mag);
        }
    }
}

fn random_limbs(rng: &mut XorShift, count: usize) -> Vec<u64> {
    (0..count).map(|_| rng.limb()).collect()
}

#[test]
fn random_pairs_up_to_4096_bits_match_bigint() {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let mut scratch = DivisionScratch::default();
    for _ in 0..1000 {
        let divisor_limbs = (rng.next() as usize % 65) + 1;
        let max_dividend_limbs = (64 + 2 * divisor_limbs).min(128);
        let dividend_limbs = (rng.next() as usize % max_dividend_limbs) + 1;
        let mut y_limbs = random_limbs(&mut rng, divisor_limbs);
        let top = divisor_limbs - 1;
        if y_limbs[top] == 0 {
            y_limbs[top] = 1;
        }
        let x_limbs = random_limbs(&mut rng, dividend_limbs);
        let x_mag = biguint_from_u64_limbs(&x_limbs);
        let y_mag = biguint_from_u64_limbs(&y_limbs);
        check_all_signs(&mut scratch, &x_mag, &y_mag);
    }
}

#[test]
fn reciprocal_and_division_match_u128() {
    let boundary_divisors = [
        1u64 << 63,
        (1u64 << 63) + 1,
        (1u64 << 63) + u64::from(u32::MAX),
        u64::MAX - 1,
        u64::MAX,
    ];
    for d in boundary_divisors {
        let v = reciprocal_u64(d);
        let expected_v = ((u128::MAX / u128::from(d)) - (1u128 << 64)) as u64;
        assert_eq!(v, expected_v, "reciprocal {d}");
        for u1 in [0, 1, d - 1] {
            for u0 in [0, 1, d - 1, d, u64::MAX] {
                let numerator = (u128::from(u1) << 64) | u128::from(u0);
                let expected = (
                    (numerator / u128::from(d)) as u64,
                    (numerator % u128::from(d)) as u64,
                );
                assert_eq!(
                    div_by_reciprocal_u64(u1, u0, d, v),
                    expected,
                    "{u1} {u0} {d}"
                );
            }
        }
    }
    let mut rng = XorShift(0x243f_6a88_85a3_08d3);
    for _ in 0..10_000 {
        let d = rng.next() | (1u64 << 63);
        let v = reciprocal_u64(d);
        let expected_v = ((u128::MAX / u128::from(d)) - (1u128 << 64)) as u64;
        assert_eq!(v, expected_v, "reciprocal {d}");
        let u1 = rng.next() % d;
        let u0 = rng.next();
        let numerator = (u128::from(u1) << 64) | u128::from(u0);
        let expected = (
            (numerator / u128::from(d)) as u64,
            (numerator % u128::from(d)) as u64,
        );
        assert_eq!(
            div_by_reciprocal_u64(u1, u0, d, v),
            expected,
            "{u1} {u0} {d}"
        );
    }
}

fn limbs_with_top(rng: &mut XorShift, count: usize) -> Vec<u64> {
    let mut limbs = random_limbs(rng, count);
    limbs[count - 1] |= 1u64 << 63;
    limbs
}

#[test]
fn mul_mod_and_div_rem_1_to_80_limbs_dirty_scratch_and_gc_cache() {
    let mut scratch = DivisionScratch::default();
    let mut next_id = 1u32;
    let dirty_x = BigInt::from_u64_slice(Sign::Plus, &[u64::MAX; 16]);
    let dirty_y = BigInt::from_u64_slice(Sign::Plus, &[u64::MAX; 16]);
    let dirty_m = BigInt::from_u64_slice(Sign::Plus, &[u64::MAX; 32]);
    let dirty = try_mul_mod_fast(&mut scratch, &dirty_x, &dirty_y, &dirty_m, 0, 0, false)
        .unwrap()
        .expect("dirty product");
    assert_eq!(dirty, &dirty_x * &dirty_y % &dirty_m);
    let sizes = [1usize, 2, 4, 6, 8, 9, 16, 32, 64, 80];
    for &n in &sizes {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15 ^ n as u64);
        let m_limbs = limbs_with_top(&mut rng, n);
        let x_limbs = limbs_with_top(&mut rng, n);
        let y_limbs = limbs_with_top(&mut rng, n);
        let m = BigInt::from_u64_slice(Sign::Plus, &m_limbs);
        let (m_id, y_id) = (next_id, next_id + 1);
        next_id += 2;
        for (xs, ys) in [
            (Sign::Plus, Sign::Plus),
            (Sign::Plus, Sign::Minus),
            (Sign::Minus, Sign::Plus),
            (Sign::Minus, Sign::Minus),
        ] {
            let x = BigInt::from_u64_slice(xs, &x_limbs);
            let y = BigInt::from_u64_slice(ys, &y_limbs);
            let prod = &x * &y % &m;
            let sq = &x * &x % &m;
            let got = try_mul_mod_fast(&mut scratch, &x, &y, &m, m_id, 1, false).unwrap();
            let got_sq = try_mul_mod_fast(&mut scratch, &x, &x, &m, m_id, 1, true).unwrap();
            if n <= MAX_DIVISOR_LIMBS && n > 1 {
                assert_eq!(got.expect("mul_mod"), prod, "mul_mod {n} {xs:?} {ys:?}");
                assert_eq!(got_sq.expect("sqr mod"), sq, "sqr_mod {n} {xs:?}");
            } else {
                assert!(got.is_none(), "mul_mod fallback {n}");
                assert!(got_sq.is_none(), "sqr_mod fallback {n}");
            }
            let rem = try_rem_fast(&mut scratch, &x, &y, y_id, 1)
                .unwrap()
                .unwrap_or_else(|| x.clone());
            assert_eq!(rem, &x % &y, "rem {n} {xs:?} {ys:?}");
            assert_eq!(
                try_div_fast(&mut scratch, &x, &y, y_id, 1).unwrap(),
                &x / &y,
                "div {n}"
            );
        }
        let q_limbs = limbs_with_top(&mut rng, n);
        let q = BigInt::from_u64_slice(Sign::Plus, &q_limbs);
        let base = &q * &m;
        for delta in [-1i32, 0, 1] {
            let x = &base + &BigInt::from(delta);
            for ys in [Sign::Plus, Sign::Minus] {
                let y = BigInt::from_u64_slice(ys, &m_limbs);
                let rem = try_rem_fast(&mut scratch, &x, &y, m_id, 1)
                    .unwrap()
                    .unwrap_or_else(|| x.clone());
                assert_eq!(rem, &x % &y, "rem exact {n} {delta}");
                assert_eq!(
                    try_div_fast(&mut scratch, &x, &y, m_id, 1).unwrap(),
                    &x / &y,
                    "div exact {n}"
                );
            }
        }
    }
    for &n in &[4usize, 6, 9, 16, 64] {
        let mut m_limbs = vec![0u64; n];
        m_limbs[n - 1] = 0x8000_0000_0000_0001;
        m_limbs[n / 2] = u64::MAX;
        let mut x_limbs = vec![0u64; n];
        x_limbs[n - 1] = 0x8000_0000_0000_0003;
        x_limbs[1] = 1;
        let mut y_limbs = vec![0u64; n];
        y_limbs[n - 1] = 0x4000_0000_0000_0001;
        y_limbs[n / 2] = 2;
        let m = BigInt::from_u64_slice(Sign::Plus, &m_limbs);
        let x = BigInt::from_u64_slice(Sign::Plus, &x_limbs);
        let y = BigInt::from_u64_slice(Sign::Plus, &y_limbs);
        let (m_id, y_id) = (next_id, next_id + 1);
        next_id += 2;
        for same in [false, true] {
            let rhs = if same { &x } else { &y };
            let expected = if same { &x * &x % &m } else { &x * &y % &m };
            let got = try_mul_mod_fast(&mut scratch, &x, rhs, &m, m_id, 1, same)
                .unwrap()
                .expect("zero limbs mul_mod");
            assert_eq!(got, expected, "zero limbs mul_mod {n} {same}");
        }
        let mut xd_limbs = vec![0u64; n + 2];
        xd_limbs[n + 1] = 3;
        xd_limbs[1] = 1;
        let xd = BigInt::from_u64_slice(Sign::Plus, &xd_limbs);
        let rem = try_rem_fast(&mut scratch, &xd, &y, y_id, 1)
            .unwrap()
            .unwrap_or_else(|| xd.clone());
        assert_eq!(rem, &xd % &y, "zero limbs rem {n}");
        assert_eq!(
            try_div_fast(&mut scratch, &xd, &y, y_id, 1).unwrap(),
            &xd / &y,
            "zero limbs div {n}"
        );
    }
    let m1_limbs = limbs_with_top(&mut XorShift(0x1111_2222_3333_4444), 8);
    let m2_limbs = limbs_with_top(&mut XorShift(0x5555_6666_7777_8888), 8);
    let m1 = BigInt::from_u64_slice(Sign::Plus, &m1_limbs);
    let m2 = BigInt::from_u64_slice(Sign::Plus, &m2_limbs);
    let x = BigInt::from_u64_slice(Sign::Plus, &limbs_with_top(&mut XorShift(0xabcd), 20));
    assert_ne!(&x % &m1, &x % &m2);
    let cache_id = next_id;
    for (id, gc, m, expected) in [
        (cache_id, 1u64, &m1, &x % &m1),
        (cache_id, 1, &m1, &x % &m1),
        (cache_id, 2, &m1, &x % &m1),
        (cache_id, 3, &m2, &x % &m2),
        (0, 0, &m1, &x % &m1),
    ] {
        let got = try_rem_fast(&mut scratch, &x, m, id, gc)
            .unwrap()
            .unwrap_or_else(|| x.clone());
        assert_eq!(got, expected, "cache {id} {gc}");
    }
}

#[test]
fn js_bigint_1_to_80_limbs_matches_v8() {
    let (zeal, expected) = if cfg!(feature = "gc_zeal") {
        ("true", "41d07f24978db572")
    } else {
        ("false", "5fbc5881ce99e18d")
    };
    let script = format!(
        r#"(function(zeal) {{
          let s = 0x123456789abcdef1n;
          const M64 = (1n << 64n) - 1n;
          function next64() {{
            s = (s ^ ((s << 13n) & M64)) & M64;
            s = (s ^ (s >> 7n)) & M64;
            s = (s ^ ((s << 17n) & M64)) & M64;
            return s;
          }}
          function limb() {{
            const k = Number(next64() % 10n);
            if (k < 4) return next64();
            if (k === 4) return 0n;
            if (k === 5) return 1n;
            if (k === 6) return 0xffffffffn;
            if (k === 7) return 1n << 32n;
            if (k === 8) return 1n << 63n;
            return M64;
          }}
          function randLimbs(n) {{
            let v = 0n;
            for (let i = 0; i < n; i++) {{
              let w = limb();
              if (i === n - 1 && w === 0n) w = 1n;
              v |= w << (64n * BigInt(i));
            }}
            return v;
          }}
          function mix(h, x) {{
            const neg = x < 0n ? 1n : 0n;
            const mag = x < 0n ? -x : x;
            const str = (neg ? "-" : "") + mag.toString(16);
            for (let i = 0; i < str.length; i++) {{
              h = (h * 1315423911n + BigInt(str.charCodeAt(i))) & M64;
            }}
            return h;
          }}
          const sizes = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 16, 20, 24, 32, 48, 64, 65, 80];
          let h = 0xcbf29ce484222325n;
          const rounds = zeal ? 19 : 300;
          for (let t = 0; t < rounds; t++) {{
            const ms = sizes[t % sizes.length];
            const as = sizes[(t * 7 + 3) % sizes.length];
            const bs = sizes[(t * 11 + 5) % sizes.length];
            const m = ((t & 1) ? -1n : 1n) * randLimbs(ms);
            const a = ((t & 2) ? -1n : 1n) * randLimbs(as);
            const b = ((t & 4) ? -1n : 1n) * randLimbs(bs);
            h = mix(h, a * b % m);
            h = mix(h, a ** 2n % m);
            h = mix(h, a % m);
            h = mix(h, a / m);
          }}
          const exactSizes = zeal
            ? [1, 4, 9, 32, 65]
            : [1, 2, 4, 6, 8, 9, 16, 32, 64, 80];
          for (const ms of exactSizes) {{
            const m0 = randLimbs(ms);
            const q0 = randLimbs(ms);
            for (const msgn of [1n, -1n]) {{
              const m = msgn * m0;
              for (const delta of [-1n, 0n, 1n]) {{
                for (const asgn of [1n, -1n]) {{
                  const x = asgn * (q0 * m0 + delta);
                  h = mix(h, x % m);
                  h = mix(h, x / m);
                }}
              }}
              const a0 = (randLimbs(ms) << 64n);
              const b0 = randLimbs(ms) | 1n;
              h = mix(h, a0 * b0 % m);
              h = mix(h, a0 ** 2n % m);
              h = mix(h, (-a0) * b0 % m);
              h = mix(h, (-a0) ** 2n % m);
            }}
          }}
          const special = [
            (1n << 128n) - 1n,
            (1n << 255n) - 19n,
            (1n << 256n) - (1n << 32n) - 977n,
            (1n << 512n) + (randLimbs(8) | 1n),
            (1n << 2047n) + (randLimbs(31) | 1n),
          ];
          const steps = zeal ? 2 : 8;
          for (const m of special) {{
            let acc = randLimbs(8) % m;
            let base = randLimbs(8) % m;
            for (let i = 0; i < steps; i++) {{
              acc = acc * base % m;
              base = base ** 2n % m;
              h = mix(h, acc);
              h = mix(h, base);
            }}
          }}
          return h.toString(16);
        }})({zeal})"#
    );
    assert_eq!(crate::eval_fresh(&script).expect("bigint v8"), expected);
}

#[test]
fn sub_mul_inverted_matches_u128_for_1_to_70_limbs() {
    fn ref_sub_mul(lower: &mut [u64], divisor: &[u64], q: u64) -> u64 {
        let mut borrow = 0u64;
        for (slot, &digit) in lower.iter_mut().zip(divisor) {
            let sum = u128::from(*slot) + u128::from(digit) * u128::from(q) + u128::from(borrow);
            *slot = sum as u64;
            borrow = (sum >> 64) as u64;
        }
        borrow
    }

    fn pattern(kind: usize, len: usize, rng: &mut XorShift) -> Vec<u64> {
        match kind {
            0 => vec![0u64; len],
            1 => vec![u64::MAX; len],
            2 => (0..len)
                .map(|i| if i % 2 == 0 { 0 } else { u64::MAX })
                .collect(),
            _ => (0..len).map(|_| rng.limb()).collect(),
        }
    }

    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    for len in 1usize..=70 {
        for kind in 0..4 {
            let divisor = pattern(kind, len, &mut rng);
            let base_lower = pattern(kind, len, &mut rng);
            let qs = [
                0,
                1,
                u64::from(u32::MAX),
                1u64 << 32,
                u64::MAX - 1,
                u64::MAX,
                rng.next(),
            ];
            for &q in &qs {
                let mut lower = base_lower.clone();
                let mut expected_lower = base_lower.clone();
                let expected_borrow = ref_sub_mul(&mut expected_lower, &divisor, q);
                let borrow = sub_mul_inverted(&mut lower, &divisor, q);
                assert_eq!(lower, expected_lower, "len={len} kind={kind} q={q}");
                assert_eq!(borrow, expected_borrow, "len={len} kind={kind} q={q}");
            }
        }
    }
}

#[test]
fn refine_quotient_fast_and_exact_paths_match_u128() {
    fn ref_refine(u1: u64, u0: u64, w2: u64, d_top: u64, d_next: u64) -> u64 {
        let (mut q, r, overflow) = if u1 < d_top {
            let numerator = (u128::from(u1) << 64) | u128::from(u0);
            (
                (numerator / u128::from(d_top)) as u64,
                (numerator % u128::from(d_top)) as u64,
                false,
            )
        } else {
            let sum = u128::from(u0) + u128::from(d_top);
            (u64::MAX, sum as u64, sum >> 64 != 0)
        };
        if overflow {
            return q;
        }
        let prod = u128::from(q) * u128::from(d_next);
        let rhs = (u128::from(r) << 64) | u128::from(w2);
        if prod <= rhs {
            return q;
        }
        q -= 1;
        let (r2, wrapped) = r.overflowing_add(d_top);
        if wrapped {
            return q;
        }
        let prod2 = prod - u128::from(d_next);
        let rhs2 = (u128::from(r2) << 64) | u128::from(w2);
        if prod2 > rhs2 {
            q -= 1;
        }
        q
    }

    let d_tops = [1u64 << 63, (1u64 << 63) + 1, u64::MAX - 1, u64::MAX];
    let d_nexts = [
        0,
        1,
        u64::from(u32::MAX),
        1u64 << 32,
        1u64 << 63,
        u64::MAX - 1,
        u64::MAX,
    ];
    let u0s = [0, 1, u64::from(u32::MAX), 1u64 << 63, u64::MAX];
    let w2s = [0, 1, u64::MAX];
    let mut tails = Vec::new();
    for &u0 in &u0s {
        for &w2 in &w2s {
            tails.push((u0, w2));
        }
    }
    for &d_top in &d_tops {
        let reciprocal = reciprocal_u64(d_top);
        let u1s = [0, 1, d_top - 1, d_top];
        for &d_next in &d_nexts {
            for &u1 in &u1s {
                for &(u0, w2) in &tails {
                    let rem = [!w2, !u0, !u1];
                    let got = refine_quotient(u1, u0, &rem, 0, d_top, d_next, reciprocal);
                    let expected = ref_refine(u1, u0, w2, d_top, d_next);
                    assert_eq!(got, expected, "{u1} {u0} {w2} {d_top} {d_next}");
                }
            }
        }
    }
    let mut rng = XorShift(0x243f_6a88_85a3_08d3);
    for _ in 0..2_000 {
        let d_top = rng.next() | (1u64 << 63);
        let d_next = rng.next();
        let u1 = rng.next();
        let u0 = rng.next();
        let w2 = rng.next();
        let rem = [!w2, !u0, !u1];
        let got = refine_quotient(u1, u0, &rem, 0, d_top, d_next, reciprocal_u64(d_top));
        let expected = ref_refine(u1, u0, w2, d_top, d_next);
        assert_eq!(got, expected, "{u1} {u0} {w2} {d_top} {d_next}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_wide_div_helpers_match_portable() {
    let mut rng = XorShift(0x243f_6a88_85a3_08d3);
    let divisors = [
        1u64 << 63,
        (1u64 << 63) + 1,
        (1u64 << 63) + u64::from(u32::MAX),
        u64::MAX - 1,
        u64::MAX,
    ];
    for &d in &divisors {
        let v = reciprocal_u64(d);
        for &u1 in &[0, 1, d - 1] {
            for &u0 in &[0, 1, d - 1, d, u64::MAX] {
                assert_eq!(
                    div_by_reciprocal_u64(u1, u0, d, v),
                    div_by_reciprocal_u64_portable(u1, u0, d, v),
                    "div_by_reciprocal_u64 d={d} u1={u1} u0={u0}"
                );
            }
        }
    }
    for _ in 0..5_000 {
        let d = rng.next() | (1u64 << 63);
        let u1 = rng.next() % d;
        let u0 = rng.next();
        let v = reciprocal_u64(d);
        assert_eq!(
            div_by_reciprocal_u64(u1, u0, d, v),
            div_by_reciprocal_u64_portable(u1, u0, d, v),
            "div_by_reciprocal_u64 d={d} u1={u1} u0={u0}"
        );
    }

    let d_tops = [1u64 << 63, (1u64 << 63) + 1, u64::MAX - 1, u64::MAX];
    let d_nexts = [
        0,
        1,
        u64::from(u32::MAX),
        1u64 << 32,
        1u64 << 63,
        u64::MAX - 1,
        u64::MAX,
    ];
    let u0s = [0, 1, u64::from(u32::MAX), 1u64 << 63, u64::MAX];
    let w2s = [0, 1, u64::MAX];
    let mut tails = Vec::new();
    for &u0 in &u0s {
        for &w2 in &w2s {
            tails.push((u0, w2));
        }
    }
    for &d_top in &d_tops {
        let reciprocal = reciprocal_u64(d_top);
        let u1s = [0, 1, d_top - 1, d_top];
        for &d_next in &d_nexts {
            for &u1 in &u1s {
                for &(u0, w2) in &tails {
                    let rem = [!w2, !u0, !u1];
                    assert_eq!(
                        refine_quotient(u1, u0, &rem, 0, d_top, d_next, reciprocal),
                        refine_quotient_portable(u1, u0, &rem, 0, d_top, d_next, reciprocal),
                        "refine_quotient u1={u1} u0={u0} w2={w2} d_top={d_top} d_next={d_next}"
                    );
                }
            }
        }
    }
    for case in 0..5_000 {
        let (d_top, d_next) = if case % 10 == 0 {
            (1u64 << 63, u64::MAX)
        } else {
            (rng.next() | (1u64 << 63), rng.next())
        };
        let u1 = rng.next();
        let u0 = rng.next();
        let w2 = rng.next();
        let rem = [!w2, !u0, !u1];
        let reciprocal = reciprocal_u64(d_top);
        assert_eq!(
            refine_quotient(u1, u0, &rem, 0, d_top, d_next, reciprocal),
            refine_quotient_portable(u1, u0, &rem, 0, d_top, d_next, reciprocal),
            "refine_quotient case={case} u1={u1} u0={u0} w2={w2} d_top={d_top} d_next={d_next}"
        );
    }

    fn pattern(kind: usize, len: usize, rng: &mut XorShift) -> Vec<u64> {
        match kind {
            0 => vec![0u64; len],
            1 => vec![u64::MAX; len],
            2 => (0..len)
                .map(|i| if i % 2 == 0 { 0 } else { u64::MAX })
                .collect(),
            _ => (0..len).map(|_| rng.next()).collect(),
        }
    }

    for len in 1usize..=36 {
        for kind in 0..4 {
            let divisor = pattern(kind, len, &mut rng);
            let base = pattern(kind, len, &mut rng);
            let qs = [
                0,
                1,
                u64::from(u32::MAX),
                1u64 << 32,
                u64::MAX - 1,
                u64::MAX,
                rng.next(),
            ];
            for &q in &qs {
                let mut got = base.clone();
                let mut expected = base.clone();
                let got_borrow = sub_mul_inverted(&mut got, &divisor, q);
                let expected_borrow = sub_mul_inverted_portable(&mut expected, &divisor, q);
                assert_eq!(got, expected, "len={len} kind={kind} q={q}");
                assert_eq!(got_borrow, expected_borrow, "len={len} kind={kind} q={q}");
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn barrett_random_limbs(rng: &mut XorShift, len: usize) -> Vec<u64> {
    let mut limbs = Vec::with_capacity(len);
    for _ in 0..len {
        limbs.push(rng.next());
    }
    limbs[len - 1] |= 1u64 << 63;
    limbs
}

#[cfg(target_arch = "x86_64")]
fn barrett_moduli(n: usize, rng: &mut XorShift) -> Vec<Vec<u64>> {
    let mut moduli = Vec::new();
    let mut power = vec![0u64; n];
    power[n - 1] = 1;
    moduli.push(power);
    let mut plus1 = vec![0u64; n];
    plus1[0] = 1;
    plus1[n - 1] = 1;
    moduli.push(plus1);
    let mut plus5 = vec![0u64; n];
    plus5[0] = 5;
    plus5[n - 1] = 1;
    moduli.push(plus5);
    let mut top63 = vec![0u64; n];
    top63[n - 1] = 1u64 << 63;
    moduli.push(top63);
    moduli.push(vec![u64::MAX; n]);
    let mut minus19 = vec![u64::MAX; n];
    minus19[0] = u64::MAX - 18;
    moduli.push(minus19);
    let mut random_count = 0;
    while random_count < 2 {
        let r = barrett_random_limbs(rng, n);
        if !moduli.contains(&r) {
            moduli.push(r);
            random_count += 1;
        }
    }
    if n == 6 {
        moduli.push(vec![
            0xb9feffffffffaaab,
            0x1eabfffeb153ffff,
            0x6730d2a0f6b0f624,
            0x64774b84f38512bf,
            0x4b1ba7b6434bacd7,
            0x1a0111ea397fe69a,
        ]);
    }
    moduli
}

#[cfg(target_arch = "x86_64")]
fn barrett_check_rem(
    scratch: &mut DivisionScratch,
    x: &BigInt,
    m_limbs: &[u64],
    m: &BigInt,
    m_id: u32,
    n: usize,
    tag: &str,
) {
    let (sign, limbs) = x.to_u64_digits();
    let divisor = Divisor {
        limbs: m_limbs,
        id: m_id,
        gc_count: 1,
    };
    let got = rem_long(scratch, sign, &limbs, divisor).expect("rem_long");
    let expected = x.checked_rem(m).expect("checked_rem");
    assert_eq!(got, expected, "n={n} tag={tag} x={x} m={m}");
}

#[cfg(target_arch = "x86_64")]
fn barrett_check_both_signs(
    scratch: &mut DivisionScratch,
    mag: &BigInt,
    m_limbs: &[u64],
    m: &BigInt,
    m_id: u32,
    n: usize,
    tag: &str,
) {
    barrett_check_rem(scratch, mag, m_limbs, m, m_id, n, tag);
    let neg = -mag.clone();
    barrett_check_rem(scratch, &neg, m_limbs, m, m_id, n, tag);
}

#[cfg(target_arch = "x86_64")]
fn barrett_test_rem() {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let mut next_id = 1u32;
    for n in [2usize, 3, 4, 5, 6, 7, 8, 9, 16, 32, 64] {
        let moduli = barrett_moduli(n, &mut rng);
        for (m_idx, m_limbs) in moduli.iter().enumerate() {
            let m_id = next_id;
            next_id += 1;
            let is_power = m_idx == 0;
            let m = BigInt::from_u64_slice(Sign::Plus, m_limbs);
            let one = BigInt::from(1u8);
            let m_plus_1 = &m + &one;
            let two_m = &m + &m;
            let two_m_minus_1 = &two_m - &one;
            let two_m_plus_1 = &two_m + &one;
            let max_2n = BigInt::from_u64_slice(Sign::Plus, &vec![u64::MAX; 2 * n]);
            let mut scratch = DivisionScratch::default();

            barrett_check_rem(&mut scratch, &m_plus_1, m_limbs, &m, m_id, n, "M+1 hit1");
            assert_eq!(scratch.divisor_hits, 1, "n={n} m_idx={m_idx} hit1");
            assert!(scratch.barrett_mu.is_empty(), "n={n} m_idx={m_idx} mu1");

            barrett_check_rem(
                &mut scratch,
                &two_m_minus_1,
                m_limbs,
                &m,
                m_id,
                n,
                "2M-1 hit2",
            );
            assert_eq!(scratch.divisor_hits, 2, "n={n} m_idx={m_idx} hit2");
            if is_power {
                assert!(
                    scratch.barrett_mu.is_empty(),
                    "n={n} m_idx={m_idx} power mu"
                );
            } else {
                assert_eq!(scratch.barrett_mu.len(), n + 1, "n={n} m_idx={m_idx} mu2");
            }

            barrett_check_rem(&mut scratch, &two_m, m_limbs, &m, m_id, n, "2M hit3");
            assert_eq!(scratch.divisor_hits, 3, "n={n} m_idx={m_idx} hit3");
            if is_power {
                assert!(scratch.barrett_mu.is_empty());
            } else {
                assert_eq!(scratch.barrett_mu.len(), n + 1);
            }

            for (tag, x) in [("2M+1", &two_m_plus_1), ("B2n-1", &max_2n)] {
                barrett_check_both_signs(&mut scratch, x, m_limbs, &m, m_id, n, tag);
            }
            for (tag, x) in [("M+1", &m_plus_1), ("2M-1", &two_m_minus_1), ("2M", &two_m)] {
                let neg = -x.clone();
                barrett_check_rem(&mut scratch, &neg, m_limbs, &m, m_id, n, tag);
            }

            for len in n..=2 * n {
                let random_limbs = barrett_random_limbs(&mut rng, len);
                let random = BigInt::from_u64_slice(Sign::Plus, &random_limbs);
                barrett_check_both_signs(&mut scratch, &random, m_limbs, &m, m_id, n, "rand");
                let mut alt: Vec<u64> = (0..len)
                    .map(|i| if i % 2 == 0 { 0 } else { u64::MAX })
                    .collect();
                if alt[len - 1] == 0 {
                    alt[len - 1] = 1;
                }
                let alternating = BigInt::from_u64_slice(Sign::Plus, &alt);
                barrett_check_both_signs(&mut scratch, &alternating, m_limbs, &m, m_id, n, "alt");
            }

            let fallback_limbs = barrett_random_limbs(&mut rng, 2 * n + 2);
            let fallback = BigInt::from_u64_slice(Sign::Plus, &fallback_limbs);
            barrett_check_both_signs(&mut scratch, &fallback, m_limbs, &m, m_id, n, "fallback");
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn barrett_test_mul_mod() {
    const BLS_PRIME: [u64; 6] = [
        0xb9feffffffffaaab,
        0x1eabfffeb153ffff,
        0x6730d2a0f6b0f624,
        0x64774b84f38512bf,
        0x4b1ba7b6434bacd7,
        0x1a0111ea397fe69a,
    ];
    let mut rng = XorShift(0x243f_6a88_85a3_08d3);
    let cases = [
        (6usize, false),
        (6, true),
        (8, false),
        (8, true),
        (16, false),
        (32, false),
    ];
    for (case_idx, &(n, same)) in cases.iter().enumerate() {
        let m_limbs = if n == 6 {
            BLS_PRIME.to_vec()
        } else {
            let mut limbs: Vec<u64> = (0..n).map(|_| rng.next()).collect();
            limbs[n - 1] = 1;
            limbs[0] |= 1;
            limbs[1] = 1;
            limbs
        };
        let m = BigInt::from_u64_slice(Sign::Plus, &m_limbs);
        let x = BigInt::from_u64_slice(Sign::Plus, &barrett_random_limbs(&mut rng, n));
        let y = BigInt::from_u64_slice(Sign::Plus, &barrett_random_limbs(&mut rng, n));
        let rhs = if same { &x } else { &y };
        let expected = (&x * rhs).checked_rem(&m).expect("checked_rem");
        let mut scratch = DivisionScratch::default();
        let m_id = case_idx as u32 + 100;
        for call in 0..4 {
            let got = try_mul_mod_fast(&mut scratch, &x, rhs, &m, m_id, 1, same)
                .expect("try_mul_mod_fast")
                .expect("mul_mod result");
            assert_eq!(got, expected, "n={n} same={same} call={call}");
        }
        assert_eq!(scratch.barrett_mu.len(), n + 1, "n={n} same={same} mu");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_barrett_reduction_matches_knuth_division() {
    barrett_test_rem();
    barrett_test_mul_mod();
}

#[test]
fn rem_by_10_matches_checked_rem_across_limb_shapes() {
    let mut magnitudes: Vec<BigInt> = Vec::new();
    let fixed_slices: &[&[u64]] = &[
        &[0, 1],
        &[u64::MAX, u64::MAX],
        &[u64::MAX; 6],
        &[u64::MAX; 9],
    ];
    for &limbs in fixed_slices {
        magnitudes.push(BigInt::from_u64_slice(Sign::Plus, limbs));
    }
    let ten = BigInt::from(10u64);
    let ten20 = ten.pow(20);
    let ten40 = ten.pow(40);
    magnitudes.push(ten20.clone());
    magnitudes.push(&ten20 + &BigInt::from(7u64));
    magnitudes.push(&ten40 - &BigInt::ONE);
    magnitudes.push(ten40.clone());
    for len in 2..=9usize {
        let limbs: Vec<u64> = (0..len)
            .map(|index| if index % 2 == 0 { 0 } else { u64::MAX })
            .collect();
        magnitudes.push(BigInt::from_u64_slice(Sign::Plus, &limbs));
    }
    let divisors = [BigInt::from(10u64), BigInt::from(-10i64)];
    for mag in &magnitudes {
        for sign in [Sign::Plus, Sign::Minus] {
            let x = BigInt::from_biguint(sign, mag.magnitude().clone());
            for y in &divisors {
                let expected = x.checked_rem(y).unwrap();
                let mut scratch = DivisionScratch::default();
                assert_eq!(
                    try_rem(&mut scratch, &x, y).unwrap(),
                    expected,
                    "rem {x} % {y}"
                );
                assert_eq!(
                    try_rem_fast(&mut scratch, &x, y, 0, 0)
                        .unwrap()
                        .expect("fast rem"),
                    expected,
                    "fast rem {x} % {y}"
                );
            }
        }
    }
    let mut rng = XorShift(0x6a09_e667_f3bc_c908);
    for _ in 0..60 {
        let len = (rng.next() as usize % 7) + 2;
        let mut limbs = random_limbs(&mut rng, len);
        limbs[len - 1] |= 1;
        let sign = if rng.next() & 1 == 0 {
            Sign::Plus
        } else {
            Sign::Minus
        };
        let x = BigInt::from_u64_slice(sign, &limbs);
        for y in &divisors {
            let expected = x.checked_rem(y).unwrap();
            let mut scratch = DivisionScratch::default();
            assert_eq!(
                try_rem(&mut scratch, &x, y).unwrap(),
                expected,
                "random rem {x} % {y}"
            );
            assert_eq!(
                try_rem_fast(&mut scratch, &x, y, 0, 0)
                    .unwrap()
                    .expect("random fast rem"),
                expected,
                "random fast rem {x} % {y}"
            );
        }
    }
}

#[test]
fn u64_div_rem_and_pow2_cover_top_skip_shift_zero_and_stack_paths() {
    let divisors = [
        2u64,
        3,
        4,
        10,
        1u64 << 31,
        10_000_000_000,
        (1u64 << 63) - 1,
        1u64 << 63,
        (1u64 << 63) + 7,
        u64::MAX - 1,
        u64::MAX,
    ];
    let lengths = [2usize, 3, 6, 7, 9];
    let mut scratch = DivisionScratch::default();
    for &d in &divisors {
        let tops = [1u64, d.saturating_sub(1).max(1), d, u64::MAX];
        for &top in &tops {
            for &len in &lengths {
                let mut limbs = Vec::with_capacity(len);
                for index in 0..len - 1 {
                    limbs.push(0x9e37_79b9_7f4a_7c15u64.wrapping_mul(index as u64 + 1) | 1);
                }
                limbs.push(top);
                for (x_sign, y_sign) in [
                    (Sign::Plus, Sign::Plus),
                    (Sign::Plus, Sign::Minus),
                    (Sign::Minus, Sign::Plus),
                    (Sign::Minus, Sign::Minus),
                ] {
                    let x = BigInt::from_u64_slice(x_sign, &limbs);
                    let y = BigInt::from_biguint(y_sign, BigUint::from(d));
                    let expected_q = x.checked_div(&y).unwrap();
                    let expected_r = x.checked_rem(&y).unwrap();
                    assert_eq!(
                        try_div(&mut scratch, &x, &y).unwrap(),
                        expected_q,
                        "div {x} / {y}"
                    );
                    assert_eq!(
                        try_rem(&mut scratch, &x, &y).unwrap(),
                        expected_r,
                        "rem {x} % {y}"
                    );
                    assert_eq!(
                        try_div_fast(&mut scratch, &x, &y, 0, 0).unwrap(),
                        expected_q,
                        "fast div {x} / {y}"
                    );
                    assert_eq!(
                        try_rem_fast(&mut scratch, &x, &y, 0, 0)
                            .unwrap()
                            .expect("fast rem"),
                        expected_r,
                        "fast rem {x} % {y}"
                    );
                }
            }
        }
    }
}

#[test]
fn try_rem_small_sub_covers_close_modulus_and_fallbacks() {
    let moduli = [
        BigInt::from_u64_slice(
            Sign::Plus,
            &[
                0xb9fe_ffff_ffff_aaab,
                0x1eab_fffe_b153_ffff,
                0x6730_d2a0_f6b0_f624,
                0x6477_4b84_f385_12bf,
                0x4b1b_a7b6_434b_acd7,
                0x1a01_11ea_397f_e69a,
            ],
        ),
        BigInt::from_u64_slice(
            Sign::Plus,
            &[
                0xffff_ffff_ffff_ffed,
                u64::MAX,
                u64::MAX,
                0x7fff_ffff_ffff_ffff,
            ],
        ),
        BigInt::from_u64_slice(
            Sign::Plus,
            &[0xffff_fffe_ffff_fc2f, u64::MAX, u64::MAX, u64::MAX],
        ),
        BigInt::from_u64_slice(Sign::Plus, &[5, 0, 0, 1]),
        BigInt::from_u64_slice(Sign::Plus, &[0, 0, 0, 1 << 63]),
        BigInt::from_u64_slice(Sign::Plus, &[1, 0, 0, 1 << 62]),
    ];
    let mut scratch = DivisionScratch::default();
    for (index, m) in moduli.iter().enumerate() {
        let two_m = m + m;
        let three_m = &two_m + m;
        let mut xs = vec![
            m + &BigInt::ONE,
            &two_m - &BigInt::ONE,
            two_m.clone(),
            &two_m + &BigInt::ONE,
            &three_m - &BigInt::ONE,
            three_m.clone(),
            &three_m + &BigInt::ONE,
        ];
        if index == 4 {
            xs.push(BigInt::from_u64_slice(
                Sign::Plus,
                &[1, 0, 0, (1 << 63) - 1, 1],
            ));
        }
        if index == 5 {
            xs.push(BigInt::from_u64_slice(
                Sign::Plus,
                &[5, 0, 0, (1 << 62) - 1, 1],
            ));
        }
        for x_mag in &xs {
            for (x_sign, y_sign) in [
                (Sign::Plus, Sign::Plus),
                (Sign::Plus, Sign::Minus),
                (Sign::Minus, Sign::Plus),
                (Sign::Minus, Sign::Minus),
            ] {
                let x = BigInt::from_biguint(x_sign, x_mag.magnitude().clone());
                let y = BigInt::from_biguint(y_sign, m.magnitude().clone());
                let expected = x.checked_rem(&y).unwrap();
                let got = try_rem_fast(&mut scratch, &x, &y, 0, 0)
                    .unwrap()
                    .unwrap_or_else(|| x.clone());
                assert_eq!(got, expected, "fast rem {x} % {y} modulus {index}");
                let direct = try_rem_small_sub(
                    x.sign(),
                    x.magnitude().multi_limbs().unwrap(),
                    y.magnitude().multi_limbs().unwrap(),
                )
                .unwrap();
                if let Some(rem) = direct {
                    assert_eq!(rem, expected, "small sub {x} % {y} modulus {index}");
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn check_cached_barrett_modulus(
    scratch: &mut DivisionScratch,
    rng: &mut XorShift,
    m_limbs: &[u64],
    y_id: u32,
) {
    let n = m_limbs.len();
    let m = BigInt::from_u64_slice(Sign::Plus, m_limbs);
    let mut x_lens = vec![n, n + 1, 2 * n - 1, 2 * n];
    if n == 16 {
        x_lens.extend([13, 14, 15]);
    } else if n == 32 {
        x_lens.extend([22, 27, 31]);
    }
    for (step, &x_len) in x_lens.iter().enumerate() {
        let mut x_limbs = random_limbs(rng, x_len);
        x_limbs[x_len - 1] |= 1;
        let x_sign = if step % 2 == 0 {
            Sign::Plus
        } else {
            Sign::Minus
        };
        let x = BigInt::from_u64_slice(x_sign, &x_limbs);
        let expected = x.checked_rem(&m).unwrap();
        let got = try_rem_fast(scratch, &x, &m, y_id, 7)
            .unwrap()
            .unwrap_or_else(|| x.clone());
        assert_eq!(got, expected, "cached rem n={n} x_len={x_len}");
        let y_len = if n == 16 {
            13 + (step % 4)
        } else if n == 32 {
            22 + (step % 11)
        } else {
            n
        };
        let mut y_limbs = random_limbs(rng, y_len);
        y_limbs[y_len - 1] |= 1;
        let y = BigInt::from_u64_slice(Sign::Plus, &y_limbs);
        let same = step % 2 == 0;
        let (rhs, prod_rem) = if same {
            (&x, (&x * &x).checked_rem(&m).unwrap())
        } else {
            (&y, (&x * &y).checked_rem(&m).unwrap())
        };
        if let Some(got_mm) = try_mul_mod_fast(scratch, &x, rhs, &m, y_id, 7, same).unwrap() {
            assert_eq!(got_mm, prod_rem, "cached mul_mod n={n} same={same}");
        }
    }
    let mut alt_limbs = random_limbs(rng, n);
    alt_limbs[n - 1] |= 1u64 << 63;
    let alt_m = BigInt::from_u64_slice(Sign::Plus, &alt_limbs);
    let mut x_limbs = random_limbs(rng, 2 * n);
    x_limbs[2 * n - 1] |= 1;
    let x = BigInt::from_u64_slice(Sign::Plus, &x_limbs);
    let got = try_rem_fast(scratch, &x, &alt_m, y_id, 8)
        .unwrap()
        .unwrap_or_else(|| x.clone());
    assert_eq!(got, x.checked_rem(&alt_m).unwrap(), "gc invalidate n={n}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn x86_barrett_9_32_cached_and_small_odd_reciprocals_match_knuth() {
    for d in (3u64..1024).step_by(2) {
        let d_norm = d << d.leading_zeros();
        assert_eq!(
            SMALL_ODD_RECIPROCALS[(d >> 1) as usize],
            reciprocal_u64(d_norm),
            "small odd reciprocal d={d}"
        );
    }
    let mut rng = XorShift(0x517c_c1b7_2722_0a95);
    let mut scratch = DivisionScratch::default();
    let mut m9_one = random_limbs(&mut rng, 9);
    m9_one[8] = 1;
    let mut m32_one = random_limbs(&mut rng, 32);
    m32_one[31] = 1;
    let mut m32_max = random_limbs(&mut rng, 32);
    m32_max[31] = u64::MAX;
    let moduli: Vec<Vec<u64>> = vec![
        limbs_with_top(&mut rng, 6),
        limbs_with_top(&mut rng, 8),
        limbs_with_top(&mut rng, 9),
        m9_one,
        limbs_with_top(&mut rng, 16),
        limbs_with_top(&mut rng, 32),
        m32_one,
        m32_max,
    ];
    for (idx, m_limbs) in moduli.iter().enumerate() {
        check_cached_barrett_modulus(&mut scratch, &mut rng, m_limbs, (idx + 1) as u32);
    }
}
