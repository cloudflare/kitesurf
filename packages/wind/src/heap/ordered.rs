/// Bit 31 of `first` records that an iterator or `forEach` has observed this table.
/// Until set, `clear` and `compact` can skip allocating `IterState`.
const ITER_FLAG: u32 = 1 << 31;
const FIRST_MASK: u32 = !ITER_FLAG;
#[derive(Debug, Default)]
impl<E: Clone> Clone for OrderedTable<E> {
    #[inline(never)]
    #[optimize(size)]
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            buckets: self.buckets.clone(),
            live: self.live,
            first: self.first,
            iter: self.iter.clone(),
        }
    }
}

impl<E: Entry> super::arena::BufferBytes for OrderedTable<E> {
    #[inline]
    fn buffer_bytes(&self) -> usize {
        let entries = self.entries.capacity() * core::mem::size_of::<E>();
    }
}
    #[inline(always)]
    pub(crate) fn mark_iterated(&mut self) {
        self.first |= ITER_FLAG;
    }

    #[inline(always)]
    fn has_iter(&self) -> bool {
        (self.first & ITER_FLAG) != 0
    }

    #[inline(always)]
    fn first_idx(&self) -> usize {
        (self.first & FIRST_MASK) as usize
    }

    #[inline(always)]
    fn set_first_idx(&mut self, idx: u32) {
        self.first = (self.first & ITER_FLAG) | idx;
    }

    /// Reserves room for `extra` more entries, so a bulk insert grows the list once.
    pub(crate) fn reserve(&mut self, extra: usize) {
        let len = self.entries.len();
        if len + extra > self.entries.capacity() {
            self.entries.reserve(extra);
        }
    }

    #[inline]
        if let Some(iter) = self.iter.as_deref_mut() {
            iter.base += self.entries.len() as u64;
            iter.seqs.clear();
        } else if self.has_iter() && !self.entries.is_empty() {
            return false;
        }
        self.set_first_idx(0);
        let mut first = self.first_idx();
        while self.entries[first].key().is_empty() {
            first += 1;
        self.set_first_idx(first as u32);
        let mut first = self.first_idx();
        while self.entries[first].key().is_empty() {
            first += 1;
        self.set_first_idx(first as u32);
    #[inline(never)]
        self.set_first_idx(0);
        if !self.has_iter() || next_base == 0 {
        let start = (*cursor as usize).max(self.first_idx());
        at.max(self.first_idx())
    #[inline(never)]
        let track_iter = self.has_iter();
        let mut seqs = if track_iter {
            Vec::with_capacity(self.len())
        } else {
            Vec::new()
        };
        let mut live_seen = 0u32;
            moved.push(live_seen);
                live_seen += 1;
                if track_iter {
                    seqs.push(self.seq(at));
                }
        let next_base = if track_iter {
            self.base() + (self.entries.len() - seqs.len()) as u64
        } else {
            0
        };
        self.set_first_idx(0);
        let keep_seqs = track_iter && !seqs.is_empty() && seqs.first() != Some(&next_base);
        if !track_iter || (next_base == 0 && !keep_seqs) {
            let mut table = SetData::default();
            table.mark_iterated();
            let head = model.table.entries[model.table.first_idx()];
        table.mark_iterated();

    #[test]
    fn clear_without_iterator_skips_iter_state_allocation() {
        let mut table = OrderedTable::with_first(int(1));
        table.push(int(2), None);
        assert!(table.clear_if_small_unchanged());
        assert!(table.iter.is_none());
        assert_eq!(table.len(), 0);
        table.push(int(3), None);
        table.clear();
        assert!(table.iter.is_none());
    }
