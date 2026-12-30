// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-realm xoshiro256++ PRNG and direct CSPRNG hash seeds for the wasm32 V8 host.

pub(crate) use crate::js::wind_bridge::security::RealmPrng;

/// Draws a fresh 64-bit hash seed directly from platform CSPRNG (`getrandom`).
pub(crate) fn page_hash_seed() -> Result<u64, getrandom::Error> {
    crate::js::wind_bridge::security::csprng_u64()
}

/// Wind embedder hash seed source, drawn from the same platform CSPRNG.
pub(crate) fn hash_seed_source() -> u64 {
    page_hash_seed().expect("platform CSPRNG unavailable for hash seed")
}
