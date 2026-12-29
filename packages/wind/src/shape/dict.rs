use crate::small_map::{CompactIndex, TOMBSTONE_SLOT, TOMB_U32};
    index: CompactIndex,
            hot: Vec::new(),
            cold: Vec::new(),
            key_bloom: Vec::new(),
            return false;
        }
        let Some(cold) = self.cold.get(shape.0 as usize) else {
            return true;
        };
            || cold.computed_branches >= super::MAX_REPEATED_COMPUTED_BRANCHES
            || self.hot.len() >= super::MAX_TOTAL_SHAPES
    /// Creates an empty dictionary with fallible room for `count` properties.
    pub(crate) fn try_with_capacity(count: usize) -> Result<Self, ()> {
        Ok(Self {
            entries: Vec::with_capacity(count),
            ..Self::default()
        })
    }

            CompactIndex::bytes_for_capacity(count)
            CompactIndex::with_capacity(count, 0)
            CompactIndex::Empty
        if matches!(self.index, CompactIndex::Empty) {
            return self.entries.iter().position(|entry| entry.atom == atom);
        self.index.find(atom.0, |position| {
            self.entries
                .get(position)
                .is_some_and(|entry| entry.atom == atom)
        })
        if matches!(self.index, CompactIndex::Empty) && self.entries.len() > DICT_SCAN_MAX {
        let end = self.entries.len();
        let is_indexed = !matches!(self.index, CompactIndex::Empty);
            if self.index.needs_grow(self.used, end) {
            self.used += u32::from(self.index.claim(atom.0, end, |_| false).1);
        if matches!(self.index, CompactIndex::Empty) {
        if self.index.needs_grow(self.used, end) {
        let entries = &self.entries;
        let mut eq = |position: usize| {
            entries
                .get(position)
                .is_some_and(|entry| entry.atom == atom)
        };
        let (found, fresh) = self.index.claim(atom.0, end, &mut eq);
        self.used += u32::from(fresh);
        found
        if matches!(self.index, CompactIndex::Empty) {
            CompactIndex::Empty => {}
            CompactIndex::Compact(slots) => slots[slot_idx] = TOMB_U32,
            CompactIndex::Wide(slots) => slots[slot_idx] = TOMBSTONE_SLOT,
            if !matches!(self.index, CompactIndex::Empty) {
        let entries_len = self.entries.len();
        let items = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(position, entry)| {
                (entry.atom != REMOVED_ATOM).then_some((entry.atom.0, position))
            });
        self.used = self.index.rebuild(needed, entries_len, items);
            CompactIndex::Empty => 0,
            CompactIndex::Compact(slots) => slots.len() * 4,
            CompactIndex::Wide(slots) => slots.len() * 8,
    use crate::heap::arena::BufferBytes;
    use crate::small_map::COMPACT_POS_MAX;
    fn insert_i32(dict: &mut DictObject, name: u32, value: i32) -> Option<DictEntry> {
        dict.insert(
            atom(name),
            PropertyFlags::DEFAULT,
            Value::from_i32(value),
            Value::UNDEFINED,
        )
    }

    fn get_i32(dict: &DictObject, name: u32) -> Option<i32> {
        dict.get(atom(name)).and_then(|entry| entry.value.as_i32())
    }

    fn assert_bytes(count: usize, dict: &DictObject) {
        assert_eq!(
            DictObject::bytes_for_indexed_capacity(count),
            dict.buffer_bytes()
        );
    }

        assert_eq!(insert_i32(&mut dict, 1, 1), None);
        assert_eq!(insert_i32(&mut dict, 2, 2), None);
        assert_eq!(insert_i32(&mut dict, 3, 3), None);
        let replaced = insert_i32(&mut dict, 1, 9);
            insert_i32(&mut dict, index, index as i32);
        assert_eq!(get_i32(&dict, 151), Some(151));
        insert_i32(&mut dict, 201, 201);
                    let replaced = insert_i32(&mut dict, name, step);
                let found = get_i32(&dict, name);
        insert_i32(&mut dict, 0, 0);
            insert_i32(&mut dict, name, name as i32);
        }
        insert_i32(&mut dict, 65537, 65537);
        insert_i32(&mut dict, 65536, 65536);
        assert!(matches!(dict.index, CompactIndex::Compact(_)));
            assert_eq!(get_i32(&dict, name), Some(name as i32));
            insert_i32(&mut dict, name, name as i32);
            assert_eq!(get_i32(&dict, name), Some(name as i32));
            insert_i32(&mut wide, name, name as i32);
                assert!(matches!(wide.index, CompactIndex::Compact(_)));
        assert!(matches!(wide.index, CompactIndex::Wide(_)));
            assert_eq!(get_i32(&wide, name), Some(name as i32));
        assert_eq!(get_i32(&wide, 65543), Some(65543));
        assert!(matches!(small.index, CompactIndex::Empty));
        assert_bytes(4, &small);
            assert!(insert_i32(&mut small, i, i as i32).is_none());
        let prev = insert_i32(&mut small, 2, 20);
        assert!(matches!(compact.index, CompactIndex::Compact(_)));
        assert_bytes(128, &compact);
            assert!(insert_i32(&mut compact, i, i as i32).is_none());
        let prev = insert_i32(&mut compact, 64, 640);
        assert_eq!(get_i32(&compact, 64), Some(640));
        assert!(matches!(wide.index, CompactIndex::Wide(_)));
        assert_bytes(COMPACT_POS_MAX, &wide);
            insert_i32(&mut wide, i, i as i32);
        let prev = insert_i32(&mut wide, COMPACT_POS_MAX as u32, -1);
        assert_eq!(get_i32(&wide, COMPACT_POS_MAX as u32), Some(-1));
