//! Pool compaction and scratch release between resolves.
use crate::Document;
use crate::element;
use crate::{
    AttrPool, FxHashMap, FxHashSet, KnownRules, MIN_POOL_GROWTH, NodeKind, StringInterner,
    TextBuffer, TextSpan,
};

impl Document {
    /// Release temporary scratch allocations retained between resolves.
    pub fn release_scratch(&mut self) {
        let live = self.live_node_count().max(1);
        let text_limit = live.saturating_mul(512).max(MIN_POOL_GROWTH);
        let text_heavy =
            self.text_buf.reserved_bytes() > text_limit && self.dead_text_exceeds_live();
        if text_heavy {
            self.compact_text_buffer();
        }
        let pool_slots = self
            .attr_pool
            .attrs
            .len()
            .saturating_add(self.attr_pool.classes.len());
        let pool_heavy = pool_slots > live.saturating_mul(16);
        if (pool_heavy || text_heavy) && self.dead_attrs_exceed_live() {
            self.compact_attr_and_string_pools();
        } else {
            self.compact_grown_attr_pools();
        }
    }

    /// Reclaim dead attributes once writes have doubled the attribute and string pools. Waiting
    /// for that much growth pays for the scan and the copy, so a write is constant on average.
    pub(super) fn compact_grown_attr_pools(&mut self) {
        let due = self
            .attr_pool
            .kept_bytes
            .max(self.elements.len())
            .max(MIN_POOL_GROWTH);
        if self.attr_pool.added_bytes <= due {
            return;
        }
        if self.dead_attrs_exceed_live() {
            self.compact_attr_and_string_pools();
        } else {
            self.restart_attr_pool_growth();
        }
    }

    fn restart_attr_pool_growth(&mut self) {
        self.attr_pool.kept_bytes = self.attr_pool_bytes();
        self.attr_pool.added_bytes = 0;
    }

    pub(super) fn attr_pool_bytes(&self) -> usize {
        self.strings.reserved_bytes()
            + size_of_val(self.attr_pool.attrs.as_slice())
            + size_of_val(self.attr_pool.classes.as_slice())
    }

    /// Whether most of the attribute and string pools belongs to no element. Compacting pools that
    /// are mostly live would need room for a second copy and free little.
    pub(super) fn dead_attrs_exceed_live(&self) -> bool {
        let mut seen = vec![false; self.strings.len()];
        let mut seen_classes: FxHashSet<u64> = FxHashSet::default();
        let mut live = 0usize;
        let count = u32::try_from(self.elements.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(el) = self.elements.get(index) else {
                continue;
            };
            let attrs = el.attrs(&self.attr_pool);
            live += size_of_val(attrs);
            let class_len = el.class_len();
            if class_len > 0 {
                let key = (u64::from(el.class_start) << 32) | u64::from(class_len);
                if seen_classes.insert(key) {
                    live += size_of_val(el.classes(&self.attr_pool));
                }
            }
            for attr in attrs {
                if !std::mem::replace(&mut seen[attr.value.index() as usize], true) {
                    live += self.strings.stored_bytes(attr.value) + size_of::<TextSpan>();
                }
            }
        }
        self.attr_pool_bytes().saturating_sub(live) > live
    }

    /// Whether the text arena reserves more for dead text and unused chunk space than for the
    /// text of live nodes.
    fn dead_text_exceeds_live(&self) -> bool {
        let mut seen: FxHashMap<u32, usize> = FxHashMap::default();
        let mut live = 0usize;
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(links) = self.nodes.get(index) else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) || links.is_inline_text() {
                continue;
            }
            if let Some(span) = links.text_span() {
                let held = self.text_buf.held_bytes(span);
                let key = (u32::from(span.chunk) << 16) | u32::from(span.offset);
                let entry = seen.entry(key).or_insert(0);
                if held > *entry {
                    live = live.saturating_add(held - *entry);
                    *entry = held;
                }
            }
        }
        self.text_buf.reserved_bytes().saturating_sub(live) > live
    }

    /// Give back what the parse of a page left unused. All attributes and texts are in use then, so
    /// a copy only pays where texts that came in pieces reserve much more than they need.
    pub fn settle_parsed_pools(&mut self) {
        let mut live = 0usize;
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(links) = self.nodes.get(index) else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) || links.is_inline_text() {
                continue;
            }
            if let Some(span) = links.text_span() {
                live = live.saturating_add(span.len as usize);
            }
        }
        if crate::text_buf::more_than_eighth_spare(self.text_buf.reserved_bytes(), live) {
            self.compact_text_buffer();
        }
        self.text_buf.shrink_to_fit();
        self.strings.shrink_to_fit();
        self.attr_pool.shrink_to_fit();
        self.restart_attr_pool_growth();
    }

    pub(super) fn compact_text_buffer(&mut self) {
        let old_text = std::mem::take(&mut self.text_buf);
        let has_written = self
            .author_stylesheets
            .iter()
            .any(|entry| matches!(entry.rule_texts, Some(KnownRules::Written(_))));
        let mut moved: FxHashMap<TextSpan, TextSpan> = FxHashMap::default();
        let mut new_text = TextBuffer::new();
        let mut remapped: FxHashMap<TextSpan, TextSpan> = FxHashMap::default();
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(links) = self.nodes.get(index) else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) || links.is_inline_text() {
                continue;
            }
            let Some(span) = links.text_span() else {
                continue;
            };
            let new_span = if !old_text.is_shared(span) {
                new_text.compact_from(&old_text, span)
            } else {
                match remapped.entry(span) {
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        let shared = *entry.get();
                        new_text.mark_shared(shared);
                        shared
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        *entry.insert(new_text.compact_from(&old_text, span))
                    }
                }
            };
            if has_written {
                moved.insert(span, new_span);
            }
            if let Some(slot) = self.nodes.get_mut(index) {
                slot.set_text_span(new_span);
            }
        }
        if has_written {
            self.remap_written_rules(&old_text, &moved, &mut new_text);
        }
        self.text_buf = new_text;
    }

    pub(super) fn compact_attr_and_string_pools(&mut self) {
        let mut new_pool = AttrPool::new();
        let mut new_strings = StringInterner::new();
        let mut remapped_classes: FxHashMap<u64, u32> = FxHashMap::default();
        let old_pool = &self.attr_pool;
        let old_strings = &self.strings;
        let elements = &mut self.elements;
        let count = u32::try_from(elements.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(el) = elements.get_mut(index) else {
                continue;
            };
            let attr_len = el.attr_len() as usize;
            if attr_len == 0 {
                el.attr_start = 0;
            } else {
                let old_start = el.attr_start as usize;
                let new_start =
                    u32::try_from(new_pool.attrs.len()).unwrap_or(element::ATTR_SLOT_OVERFLOW);
                for rel in 0..attr_len {
                    let old_slot = (old_start + rel) as u32;
                    let old_entry = &old_pool.attrs[old_start + rel];
                    let interned = new_strings.adopt_attr_value(old_strings, old_entry.value);
                    let new_slot = new_pool.attrs.len() as u32;
                    new_pool.attrs.push(element::AttrEntry {
                        name: old_entry.name,
                        value: interned,
                    });
                    if let Some(prefix) = old_pool.prefixes.get(&old_slot) {
                        new_pool.prefixes.insert(new_slot, prefix.clone());
                    }
                    if let Some(namespace) = old_pool.custom_attr_ns(old_slot) {
                        new_pool.set_custom_attr_ns(new_slot, namespace.clone());
                    }
                }
                el.attr_start = new_start;
            }
            let class_len = el.class_len() as usize;
            if class_len == 0 {
                el.class_start = 0;
            } else {
                let old_start = el.class_start as usize;
                let key = (u64::from(el.class_start) << 32) | u64::from(el.class_len());
                let new_start = *remapped_classes.entry(key).or_insert_with(|| {
                    let start =
                        u32::try_from(new_pool.classes.len()).expect("class pool exceeded u32");
                    new_pool.classes.extend(
                        old_pool.classes[old_start..old_start + class_len]
                            .iter()
                            .cloned(),
                    );
                    start
                });
                el.class_start = new_start;
            }
        }
        // The keys of the elements stay valid only with the table that gave them out.
        new_pool.names = std::mem::take(&mut self.attr_pool.names);
        *self.attr_pool = new_pool;
        self.strings = new_strings;
        self.restart_attr_pool_growth();
    }
}
