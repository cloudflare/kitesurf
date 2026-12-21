// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-dependency xoshiro256++ PRNG, seeded once per isolate from `getrandom`.

use std::cell::RefCell;

/// Uniform random source seeded from the platform entropy source.
struct Xoshiro256PlusPlus {
    state: [u64; 4],
}

impl Xoshiro256PlusPlus {
    fn from_entropy() -> Self {
        let mut seed = [0u8; 32];
        let _ = getrandom::getrandom(&mut seed);
        let state = [
            u64::from_le_bytes([
                seed[0], seed[1], seed[2], seed[3], seed[4], seed[5], seed[6], seed[7],
            ]),
            u64::from_le_bytes([
                seed[8], seed[9], seed[10], seed[11], seed[12], seed[13], seed[14], seed[15],
            ]),
            u64::from_le_bytes([
                seed[16], seed[17], seed[18], seed[19], seed[20], seed[21], seed[22], seed[23],
            ]),
            u64::from_le_bytes([
                seed[24], seed[25], seed[26], seed[27], seed[28], seed[29], seed[30], seed[31],
            ]),
        ];
        let mut prng = Self { state };
        if prng.state.iter().all(|&word| word == 0) {
            prng.state = [
                0x9e37_79b9_7f4a_7c15,
                0xbf58_476d_1ce4_e5b9,
                0x94d0_49bb_1331_11eb,
                0x2545_f491_4f6c_dd1d,
            ];
        }
        prng
    }

    fn next_u64(&mut self) -> u64 {
        let result = self.state[0]
            .wrapping_add(self.state[3])
            .rotate_left(23)
            .wrapping_add(self.state[0]);
        let shifted = self.state[1] << 17;
        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= shifted;
        self.state[3] = self.state[3].rotate_left(45);
        result
    }

    /// Draws a uniform 53-bit `f64` in `[0, 1)`.
    fn next_f64(&mut self) -> f64 {
        const TWO_POW_53: f64 = 9_007_199_254_740_992.0;
        (self.next_u64() >> 11) as f64 / TWO_POW_53
    }
}

thread_local! {
    static RNG: RefCell<Xoshiro256PlusPlus> = RefCell::new(Xoshiro256PlusPlus::from_entropy());
}

/// Returns the next uniform `f64` in `[0, 1)`.
pub(crate) fn random_f64() -> f64 {
    RNG.with(|cell| cell.borrow_mut().next_f64())
}

/// Returns a fresh 64-bit isolate hash seed.
pub(crate) fn page_hash_seed() -> u64 {
    RNG.with(|cell| cell.borrow_mut().next_u64())
}
