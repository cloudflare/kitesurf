// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure-Rust bridge security invariants: per-realm PRNG, CSPRNG seeds, budgets, and key filters.

use wind::error::{ErrorKind, JsError};
use wind::vm::Vm;

/// Maximum interned host property keys cached per realm before dynamic fallback.
pub(crate) const KEY_INTERN_LIMIT: usize = 4096;
/// Maximum cached 4 KiB host buffer windows per realm.
pub(crate) const MAX_BUFFER_WINDOWS: usize = 64;
/// Maximum cached modules stored per realm in `ModuleState`.
pub(crate) const MAX_CACHED_MODULES: usize = 2048;

/// Lifecycle state of a Wind realm's shared bridge state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RealmState {
    Active,
    Disposed,
    Poisoned,
}

impl RealmState {
    pub(crate) const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Per-realm xoshiro256++ PRNG for `Math.random()`, independently seeded from `getrandom`.
#[derive(Clone, Debug)]
pub(crate) struct RealmPrng {
    state: [u64; 4],
}

impl RealmPrng {
    /// Seeds a fresh realm PRNG from platform CSPRNG; fails closed on entropy error.
    pub(crate) fn from_entropy() -> Result<Self, getrandom::Error> {
        for _ in 0..2 {
            let mut seed = [0u8; 32];
            getrandom::getrandom(&mut seed)?;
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
            if state.iter().any(|&word| word != 0) {
                return Ok(Self { state });
            }
        }
        Err(getrandom::Error::UNEXPECTED)
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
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
    pub(crate) fn next_f64(&mut self) -> f64 {
        const TWO_POW_53: f64 = 9_007_199_254_740_992.0;
        (self.next_u64() >> 11) as f64 / TWO_POW_53
    }
}

/// Draws a 64-bit security seed directly from platform CSPRNG, independent of `Math.random()`.
pub(crate) fn csprng_u64() -> Result<u64, getrandom::Error> {
    let mut bytes = [0u8; 8];
    getrandom::getrandom(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

pub(crate) const KEY_FLAG_BLOCKED: u8 = 1 << 0;
pub(crate) const KEY_FLAG_READONLY: u8 = 1 << 1;

/// Returns whether a byte slice is an engine-rewritten page import helper allowed on `globalThis`.
pub(crate) fn is_allowed_import_key_bytes(bytes: &[u8]) -> bool {
    if bytes == b"__ks_import" || bytes == b"__ks_resolve_import_map" {
        return true;
    }
    match bytes.strip_prefix(b"__ks_import_") {
        Some(suffix) => !suffix.is_empty() && suffix.iter().all(u8::is_ascii_hexdigit),
        None => false,
    }
}

/// Returns whether a byte slice is a global host key that stays read-only for page code.
pub(crate) fn is_readonly_host_key_bytes(bytes: &[u8]) -> bool {
    bytes == b"__ks_import" || bytes == b"__ks_resolve_import_map"
}

/// Returns whether a byte slice on the global host prototype is a blocked engine-internal name.
pub(crate) fn is_blocked_host_key_bytes(bytes: &[u8]) -> bool {
    if is_allowed_import_key_bytes(bytes) {
        return false;
    }
    bytes.starts_with(b"__ks_")
        || bytes.starts_with(b"__KS_")
        || bytes.starts_with(b"__Ks_")
        || bytes.starts_with(b"__memprof")
}

/// Checks UTF-16 code units of a non-Latin-1 key; non-ASCII keys never match allowlisted helpers.
pub(crate) fn is_blocked_host_key_utf16(units: &[u16]) -> bool {
    const PREFIXES: [&[u8]; 4] = [b"__ks_", b"__KS_", b"__Ks_", b"__memprof"];
    PREFIXES.iter().any(|prefix| {
        units.len() >= prefix.len()
            && units[..prefix.len()]
                .iter()
                .zip(prefix.iter())
                .all(|(&unit, &byte)| unit == u16::from(byte))
    })
}

/// Precomputes `KEY_FLAG_BLOCKED` / `KEY_FLAG_READONLY` bits for an interned host key.
pub(crate) fn host_key_flags(key: &str) -> u8 {
    let bytes = key.as_bytes();
    if is_blocked_host_key_bytes(bytes) {
        KEY_FLAG_BLOCKED
    } else if is_readonly_host_key_bytes(bytes) {
        KEY_FLAG_READONLY
    } else {
        0
    }
}

/// Returns whether a global host key must stay non-writable and non-configurable for page code.
pub(crate) fn is_readonly_host_key(key: &str) -> bool {
    is_readonly_host_key_bytes(key.as_bytes())
}

/// Returns whether a string key on the global host prototype is an engine-internal name.
pub(crate) fn is_blocked_host_key(key: &str) -> bool {
    is_blocked_host_key_bytes(key.as_bytes())
}

/// Returns whether a registered symbol key is reserved for engine-internal state.
pub(crate) fn is_blocked_symbol_key(key: &str) -> bool {
    key.starts_with("kitesurf.")
}

/// Checks a crossing string's UTF-16 length against the arena's string maximum.
pub(crate) fn check_string_units(vm: &Vm, len: usize) -> Result<(), JsError> {
    let units = u32::try_from(len).map_err(|_| string_length_error())?;
    if units > vm.heap.string_max_units() {
        return Err(string_length_error());
    }
    Ok(())
}

/// Builds the RangeError reported when a crossing string is over the string limit.
pub(crate) fn string_length_error() -> JsError {
    JsError::new(ErrorKind::RangeError, "Invalid string length")
}

/// Records a catchable crossing error for the host boundary to raise.
pub(crate) fn record_string_error(vm: &mut Vm, error: JsError) {
    if vm.pending_error.is_none() {
        vm.pending_error = Some(error);
    }
}

/// Rejects a host call whose argument count would truncate Wind's u16 frame argc.
/// V8 rejects calls past roughly 65,535 arguments with the same RangeError.
pub(crate) fn check_call_args_len(len: u32) -> Result<(), JsError> {
    if len > u32::from(u16::MAX) {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    }
    Ok(())
}
