// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fused host method call cache and fast DOM dispatch state.
//! Entries are epoch-guarded: any crossing that may run V8 code bumps the
//! epoch, so cached method slots only serve immutable no-JS windows.
#![allow(dead_code)]

use wind::host::PropDesc;
use wind::value::Value;

const METHOD_SLOTS: usize = 64;

/// One cached host method slot.
#[derive(Clone, Copy)]
struct MethodEntry {
    key: u64,
    fn_slot: u32,
    epoch: u32,
}

impl MethodEntry {
    const EMPTY: Self = Self {
        key: 0,
        fn_slot: 0,
        epoch: 0,
    };
}

/// Direct-mapped cache from `(host slot, key id)` to a V8 function mirror slot.
pub struct DomFast {
    methods: [MethodEntry; METHOD_SLOTS],
    hits: u32,
}

impl Default for DomFast {
    fn default() -> Self {
        Self::new()
    }
}

impl DomFast {
    /// Creates an empty dispatch cache.
    pub fn new() -> Self {
        Self {
            methods: [MethodEntry::EMPTY; METHOD_SLOTS],
            hits: 0,
        }
    }

    #[inline]
    fn index(slot: u32) -> usize {
        ((slot.wrapping_mul(0x9e37_79b1)) >> 26) as usize & (METHOD_SLOTS - 1)
    }

    #[inline]
    fn pack(slot: u32, key_id: u32) -> u64 {
        (u64::from(slot) << 32) | u64::from(key_id)
    }

    /// Returns the cached function slot for `(slot, key_id)` in `epoch`.
    #[inline]
    pub fn lookup(&mut self, slot: u32, key_id: u32, epoch: u32) -> Option<u32> {
        let entry = &self.methods[Self::index(slot)];
        if entry.epoch == epoch && entry.key == Self::pack(slot, key_id) && entry.fn_slot != 0 {
            self.hits = self.hits.wrapping_add(1);
            return Some(entry.fn_slot);
        }
        None
    }

    /// Records a plain own method function slot for the current epoch.
    #[inline]
    pub fn record(&mut self, slot: u32, key_id: u32, epoch: u32, fn_slot: u32) {
        if fn_slot == 0 || epoch == 0 {
            return;
        }
        let entry = &mut self.methods[Self::index(slot)];
        entry.key = Self::pack(slot, key_id);
        entry.fn_slot = fn_slot;
        entry.epoch = epoch;
    }

    /// Clears cached entries after any crossing that may run V8 code.
    #[inline]
    pub fn clear(&mut self) {
        for entry in &mut self.methods {
            entry.epoch = 0;
            entry.fn_slot = 0;
        }
    }

    /// Returns the number of cache hits served.
    #[inline]
    pub fn hits(&self) -> u32 {
        self.hits
    }

    /// Returns the cached method slot count capacity.
    #[inline]
    pub const fn capacity(&self) -> usize {
        METHOD_SLOTS
    }
}

/// Packs a two-word host call result into the fused `u64` ABI shape.
#[inline]
pub const fn pack_u64(hi: u32, lo: u32) -> u64 {
    (hi as u64) << 32 | lo as u64
}

/// Unpacks the high 32 bits of a fused result word.
#[inline]
pub const fn unpack_hi(word: u64) -> u32 {
    (word >> 32) as u32
}

/// Unpacks the low 32 bits of a fused result word.
#[inline]
pub const fn unpack_lo(word: u64) -> u32 {
    word as u32
}

const INDEX_LEASE_SLOTS: usize = 64;

/// Numeric element snapshot and dirty flag for one host slot.
pub struct IndexLease {
    /// Element kind: 1 generic/Array, 2 Float32, 3 Uint8.
    pub kind: u8,
    /// Snapshot element values.
    pub values: Vec<f64>,
    /// Written since snapshot and needs writeback.
    pub dirty: bool,
}

struct IndexSlot {
    slot: u32,
    epoch: u32,
    lease: IndexLease,
}

impl IndexSlot {
    const EMPTY: Self = Self {
        slot: 0,
        epoch: 0,
        lease: IndexLease {
            kind: 0,
            values: Vec::new(),
            dirty: false,
        },
    };
}

/// Direct-mapped index lease cache replacing per-crossing hash lookups.
pub struct IndexLeases {
    slots: Box<[IndexSlot]>,
    used: bool,
    epoch: u32,
}

impl Default for IndexLeases {
    fn default() -> Self {
        Self::new()
    }
}

impl IndexLeases {
    /// Creates an empty lease cache.
    pub fn new() -> Self {
        let slots = std::iter::repeat_with(|| IndexSlot::EMPTY)
            .take(INDEX_LEASE_SLOTS)
            .collect::<Box<[IndexSlot]>>();
        Self {
            slots,
            used: false,
            epoch: 1,
        }
    }

    #[inline]
    fn bucket(slot: u32) -> usize {
        ((slot.wrapping_mul(0x9e37_79b1)) >> 26) as usize & (INDEX_LEASE_SLOTS - 1)
    }

    /// Borrows the lease for `slot` when present.
    #[inline]
    pub fn get(&self, slot: u32) -> Option<&IndexLease> {
        if !self.used {
            return None;
        }
        let entry = &self.slots[Self::bucket(slot)];
        (entry.slot == slot && entry.epoch == self.epoch && !entry.lease.values.is_empty())
            .then_some(&entry.lease)
    }

    /// Mutably borrows the lease for `slot` when present.
    #[inline]
    pub fn get_mut(&mut self, slot: u32) -> Option<&mut IndexLease> {
        if !self.used {
            return None;
        }
        let epoch = self.epoch;
        let entry = &mut self.slots[Self::bucket(slot)];
        (entry.slot == slot && entry.epoch == epoch && !entry.lease.values.is_empty())
            .then_some(&mut entry.lease)
    }

    /// Inserts or replaces the lease for `slot`.
    #[inline]
    pub fn insert(&mut self, slot: u32, lease: IndexLease) {
        self.used = true;
        let epoch = self.epoch;
        let entry = &mut self.slots[Self::bucket(slot)];
        entry.slot = slot;
        entry.epoch = epoch;
        entry.lease.kind = lease.kind;
        entry.lease.dirty = false;
        entry.lease.values.clear();
        entry.lease.values.extend_from_slice(&lease.values);
    }

    /// Removes the lease for `slot`.
    #[inline]
    pub fn remove(&mut self, slot: u32) {
        let entry = &mut self.slots[Self::bucket(slot)];
        if entry.slot == slot && entry.epoch == self.epoch {
            entry.slot = 0;
            entry.lease.dirty = false;
            entry.lease.values.clear();
        }
    }

    /// Invalidates all leases in O(1) by advancing the generation.
    pub fn clear(&mut self) {
        if !self.used {
            return;
        }
        self.used = false;
        self.epoch = self.epoch.wrapping_add(1).max(1);
    }

    /// Returns whether any index lease slot has been allocated.
    #[inline]
    pub fn is_used(&self) -> bool {
        self.used
    }

    /// Clears the dirty flag and lists slots needing writeback.
    pub fn drain_dirty(&mut self, out: &mut [u32; INDEX_LEASE_SLOTS]) -> usize {
        if !self.used {
            return 0;
        }
        let epoch = self.epoch;
        let mut count = 0usize;
        for entry in &mut self.slots {
            if entry.slot != 0 && entry.epoch == epoch && entry.lease.dirty {
                entry.lease.dirty = false;
                out[count] = entry.slot;
                count += 1;
            }
        }
        count
    }
}

const OWN_KEYS_SLOTS: usize = 16;

struct OwnKeysSlot {
    slot: u32,
    epoch: u32,
    keys: Vec<Value>,
}

/// Cache of plain own-key vectors per host slot and epoch.
pub struct OwnKeysCache {
    slots: [Option<Box<OwnKeysSlot>>; OWN_KEYS_SLOTS],
}

impl Default for OwnKeysCache {
    fn default() -> Self {
        Self::new()
    }
}

impl OwnKeysCache {
    /// Creates an empty key cache.
    pub fn new() -> Self {
        Self {
            slots: [const { None }; OWN_KEYS_SLOTS],
        }
    }

    #[inline]
    fn bucket(slot: u32) -> usize {
        ((slot.wrapping_mul(0x9e37_79b1)) >> 28) as usize & (OWN_KEYS_SLOTS - 1)
    }

    /// Returns a copy of cached keys for `(slot, epoch)`.
    #[inline]
    pub fn lookup(&self, slot: u32, epoch: u32) -> Option<Vec<Value>> {
        let entry = self.slots[Self::bucket(slot)].as_deref()?;
        (entry.slot == slot && entry.epoch == epoch).then(|| entry.keys.clone())
    }

    /// Stores keys for `(slot, epoch)`.
    #[inline]
    pub fn insert(&mut self, slot: u32, epoch: u32, keys: Vec<Value>) {
        self.slots[Self::bucket(slot)] = Some(Box::new(OwnKeysSlot { slot, epoch, keys }));
    }

    /// Clears cached key lists.
    #[inline]
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
    }
}

const OWN_DESC_SLOTS: usize = 32;

struct OwnDescSlot {
    slot: u32,
    key_bits: u64,
    epoch: u32,
    desc: Option<PropDesc>,
}

/// Cache of membership test results per host slot, key and epoch.
pub struct HasCache {
    slots: [Option<Box<HasSlot>>; OWN_DESC_SLOTS],
}

struct HasSlot {
    slot: u32,
    key_bits: u64,
    epoch: u32,
    present: bool,
}

impl Default for HasCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HasCache {
    /// Creates an empty membership cache.
    pub fn new() -> Self {
        Self {
            slots: [const { None }; OWN_DESC_SLOTS],
        }
    }

    #[inline]
    fn bucket(slot: u32) -> usize {
        ((slot.wrapping_mul(0x9e37_79b1)) >> 27) as usize & (OWN_DESC_SLOTS - 1)
    }

    /// Returns the cached result for `(slot, key_bits, epoch)`.
    #[inline]
    pub fn lookup(&self, slot: u32, key_bits: u64, epoch: u32) -> Option<bool> {
        let entry = self.slots[Self::bucket(slot)].as_deref()?;
        (entry.slot == slot && entry.epoch == epoch && entry.key_bits == key_bits)
            .then_some(entry.present)
    }

    /// Stores the result for `(slot, key_bits, epoch)`.
    #[inline]
    pub fn insert(&mut self, slot: u32, key_bits: u64, epoch: u32, present: bool) {
        self.slots[Self::bucket(slot)] = Some(Box::new(HasSlot {
            slot,
            key_bits,
            epoch,
            present,
        }));
    }

    /// Clears cached results.
    #[inline]
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
    }
}

/// Cache of plain own-property descriptors per host slot, key and epoch.
pub struct OwnDescCache {
    slots: [Option<Box<OwnDescSlot>>; OWN_DESC_SLOTS],
}

impl Default for OwnDescCache {
    fn default() -> Self {
        Self::new()
    }
}

impl OwnDescCache {
    /// Creates an empty descriptor cache.
    pub fn new() -> Self {
        Self {
            slots: [const { None }; OWN_DESC_SLOTS],
        }
    }

    #[inline]
    fn bucket(slot: u32) -> usize {
        ((slot.wrapping_mul(0x9e37_79b1)) >> 27) as usize & (OWN_DESC_SLOTS - 1)
    }

    /// Returns a cached descriptor for `(slot, key_bits, epoch)`.
    #[inline]
    pub fn lookup(&self, slot: u32, key_bits: u64, epoch: u32) -> Option<Option<PropDesc>> {
        let entry = self.slots[Self::bucket(slot)].as_deref()?;
        (entry.slot == slot && entry.epoch == epoch && entry.key_bits == key_bits)
            .then_some(entry.desc)
    }

    /// Stores a descriptor for `(slot, key_bits, epoch)`.
    #[inline]
    pub fn insert(&mut self, slot: u32, key_bits: u64, epoch: u32, desc: Option<PropDesc>) {
        self.slots[Self::bucket(slot)] = Some(Box::new(OwnDescSlot {
            slot,
            key_bits,
            epoch,
            desc,
        }));
    }

    /// Clears cached descriptors.
    #[inline]
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
    }
}
