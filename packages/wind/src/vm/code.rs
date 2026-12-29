        self.source_tables.drop_unused();
        self.after_freed_code(&stats);
    /// Clears every cache that a freed chunk invalidates. Runs before `adopt_texts` and
    /// `clear_collection_caches`, which both read the chunk table.
    pub(super) fn after_freed_code(&mut self, stats: &GcStats) {
        if stats.chunks_freed == 0 {
            return;
        }
        self.forget_freed_code();
    }

    /// The same clear, for a path whose collection freed chunks but reported no stats.
    pub(super) fn forget_freed_code(&mut self) {
        self.private_names.forget_freed_code(&self.chunks);
        self.call_cache.clear();
        self.proto_cache.clear_getters();
        if self.parked_gen.is_some() {
            super::iter::spill_parked(self);
        }
    }

