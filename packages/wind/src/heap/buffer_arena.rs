    meta: ArenaMeta,
            meta: self.meta.clone_for_snapshot(0),
        let total = copy.recompute_bytes() + copy.live_len() * Self::SLOT_BYTES;
        copy.meta.set_bytes(total);
            meta: ArenaMeta::new(),
            meta: ArenaMeta::new(),
        self.meta.add_bytes(value.buffer_bytes() + Self::SLOT_BYTES);
        if let Some(raw) = self.meta.take_free()
        let raw = super::budget::checked_arena_slot(self.slots.len());
        self.meta.release_slot(raw, bytes);
        self.meta.note_needed(self.live_len());
        let free_slots = self.meta.free_slots(self.slots.len(), cap);
        if !self
            .meta
            .should_trim(self.slots.len(), capacity, Self::SLOT_BYTES, at_once)
        {
        let free: Vec<u32> = (1..len as u32)
        self.meta.finish_trim_with_free(len, free);
            + self.meta.free_capacity() * size_of::<u32>()
        self.meta.live_len(self.slots.len())
        self.meta.bytes()
        self.meta.bytes().saturating_sub(slots)
        self.meta.has_grown()
        self.meta.expect_growth();
