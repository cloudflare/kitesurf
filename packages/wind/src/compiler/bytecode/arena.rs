use core::sync::atomic::{AtomicU64, Ordering};
    swap_key: [u64; 2],
static NEXT_SWAP_KEY: AtomicU64 = AtomicU64::new(1);

fn next_swap_key(arena: &ChunkArena) -> [u64; 2] {
    let sequence = NEXT_SWAP_KEY.fetch_add(1, Ordering::Relaxed);
    let address = arena as *const ChunkArena as usize as u64;
    let seed = sequence ^ address.rotate_left(17);
    let mix = |value: u64| {
        let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    [mix(seed), mix(seed ^ 0xa5a5_5a5a_dead_beef)]
}

        let mut arena = Self::default();
        let key = next_swap_key(&arena);
        arena.swap_key = key;
        arena
    }

    pub(crate) fn swap_key(&self) -> [u64; 2] {
        self.swap_key
    #[cfg(test)]
    pub(crate) fn scratch_ast_stats(&self) -> Option<(usize, usize, usize)> {
        let arena = self.scratch.0.as_deref()?.ast_arena.as_ref()?;
        Some((arena.exprs.len(), arena.stmts.len(), arena.addr()))
    }

            arena.shrink_if_large();
        self.evictions = self.evictions.saturating_add(1);
    }

    #[cfg(test)]
    pub(crate) fn set_evictions(&mut self, value: u32) {
        self.evictions = value;
