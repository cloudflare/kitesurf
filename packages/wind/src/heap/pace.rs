#[derive(Clone, Debug)]
    young_room: usize,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            full_at: 0,
            kept: 0,
            misses: 0,
            skips: 0,
            compile_after: 0,
            young_room: MIN_YOUNG_BYTES,
        }
    }
        self.young_room = MIN_YOUNG_BYTES;
            self.young_room = (self.young_room * 2).min(MAX_YOUNG_BYTES);
        self.young_room = (self.young_room / 2).max(MIN_YOUNG_BYTES);
