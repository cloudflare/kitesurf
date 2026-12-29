// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic sizes and trial layouts of boxes, kept across passes while the box stays clean.

mod requests;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::Document;

use super::probe::Probed;
use crate::box_tree::BoxTree;
use crate::context::ConstraintSpace;
use crate::geometry::IntrinsicSizes;
use crate::BoxId;
use requests::{Marks, Requests};
pub(crate) use requests::{Question, Request};

/// Most probe answers kept for one box. A box that many constraints reach cannot hold them all.
pub(crate) const MAX_PROBE_ENTRIES_PER_BOX: usize = 8;

/// Intrinsic sizes and trial layouts of boxes, kept across passes while the box stays clean.
#[derive(Clone, Debug, Default)]
pub(crate) struct MeasureCache {
    pass: u32,
    /// By box index: the first pass whose measurements of that box still hold.
    valid_from: Vec<u32>,
    intrinsic: StampMap<IntrinsicSizes>,
    probed: StampMap<u32>,
    probed_values: ProbedPool,
    requests: Requests,
    open_trials: Marks, // Boxes that were as high as their content in a trial layout.
    probed_boxes: Marks,
    /// Entry count after the last prune, to prune again only once it has doubled.
    kept: usize,
    #[cfg(test)]
    pub(crate) misses: u32,
}

#[derive(Clone, Debug)]
struct Stamped<T> {
    value: T,
    measured: u32,
    used: u32,
}

/// Measurements of one kind, keyed by box and constraint hash.
#[derive(Clone, Debug, Default)]
struct StampMap<T> {
    entries: FxHashMap<BoxId, SmallVec<[(u64, Stamped<T>); 1]>>,
}

impl<T: Copy> StampMap<T> {
    fn get(&mut self, box_id: BoxId, hash: u64, pass: u32, valid_from: &[u32]) -> Option<T> {
        let from = valid_from_at(valid_from, box_id);
        let list = self.entries.get_mut(&box_id)?;
        let (_, entry) = list.iter_mut().find(|(known, _)| *known == hash)?;
        if entry.measured < from {
            return None;
        }
        entry.used = pass;
        Some(entry.value)
    }

    fn insert(&mut self, box_id: BoxId, hash: u64, value: T, pass: u32) -> bool {
        let stamped = Stamped {
            value,
            measured: pass,
            used: pass,
        };
        let list = self.entries.entry(box_id).or_default();
        if let Some((_, entry)) = list.iter_mut().find(|(known, _)| *known == hash) {
            *entry = stamped;
            return false;
        }
        list.push((hash, stamped));
        true
    }

    fn take(&mut self, box_id: BoxId, hash: u64, valid_from: &[u32]) -> Option<T> {
        let list = self.entries.get_mut(&box_id)?;
        let at = list.iter().position(|(known, _)| *known == hash)?;
        let (_, entry) = list.remove(at);
        let is_empty = list.is_empty();
        if is_empty {
            self.entries.remove(&box_id);
        }
        (entry.measured >= valid_from_at(valid_from, box_id)).then_some(entry.value)
    }

    fn remove_box(&mut self, box_id: BoxId) {
        self.entries.remove(&box_id);
    }

    fn len(&self) -> usize {
        self.entries.values().map(SmallVec::len).sum()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut Stamped<T>> {
        self.entries
            .values_mut()
            .flat_map(|list| list.iter_mut().map(|(_, entry)| entry))
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune(&mut self, pass: u32, valid_from: &[u32]) {
        self.entries.retain(|&box_id, list| {
            let from = valid_from_at(valid_from, box_id);
            list.retain(|(_, entry)| entry.used + 1 >= pass && entry.measured >= from);
            !list.is_empty()
        });
    }

    fn keep_boxes(&mut self, new_id: &impl Fn(BoxId) -> Option<BoxId>, valid_from: &[u32]) {
        let old = std::mem::take(&mut self.entries);
        for (box_id, list) in old {
            let Some(kept) = new_id(box_id) else {
                continue;
            };
            let from = valid_from_at(valid_from, box_id);
            let kept_list = self.entries.entry(kept).or_default();
            for (hash, entry) in list {
                if entry.measured >= from {
                    kept_list.push((hash, entry));
                }
            }
        }
        self.entries.retain(|_, list| !list.is_empty());
    }

    /// Drop the entries whose box was invalidated since they were made, without copying the map.
    fn drop_stale(&mut self, valid_from: &[u32]) {
        self.entries.retain(|&box_id, list| {
            let from = valid_from_at(valid_from, box_id);
            list.retain(|(_, entry)| entry.measured >= from);
            !list.is_empty()
        });
    }

    fn shrink(&mut self) {
        for list in self.entries.values_mut() {
            if list.capacity() > 1 && list.capacity() > list.len() {
                list.shrink_to_fit();
            }
        }
        shrink_map(&mut self.entries);
    }
}

/// One copy of each distinct probe result, so the map keeps only a slot index per box.
#[derive(Clone, Debug, Default)]
struct ProbedPool {
    values: Vec<Probed>,
    index: FxHashMap<u64, SmallVec<[u32; 1]>>,
}

impl ProbedPool {
    fn intern(&mut self, value: Probed) -> u32 {
        let hash = value.bits_hash();
        if let Some(bucket) = self.index.get(&hash) {
            for &at in bucket {
                if self
                    .values
                    .get(at as usize)
                    .is_some_and(|known| known.same_bits(&value))
                {
                    return at;
                }
            }
        }
        let at = u32::try_from(self.values.len()).unwrap_or(u32::MAX);
        self.values.push(value);
        self.index.entry(hash).or_default().push(at);
        at
    }

    fn get(&self, at: u32) -> Probed {
        self.values.get(at as usize).copied().unwrap_or_default()
    }
}

/// Smallest hashbrown capacity that holds `len` entries.
fn min_capacity(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let mut buckets = 8usize;
    while buckets - buckets / 8 < len {
        buckets *= 2;
    }
    buckets - buckets / 8
}

/// Give back the buckets that a map no longer needs.
pub(super) fn shrink_map<K: Eq + std::hash::Hash, V>(map: &mut FxHashMap<K, V>) {
    if map.capacity() > min_capacity(map.len()) {
        map.shrink_to_fit();
    }
}

fn valid_from_at(valid_from: &[u32], box_id: BoxId) -> u32 {
    valid_from
        .get(box_id.index() as usize)
        .copied()
        .unwrap_or(0)
}

impl MeasureCache {
    pub(crate) fn get_intrinsic(&mut self, box_id: BoxId, hash: u64) -> Option<IntrinsicSizes> {
        self.intrinsic
            .get(box_id, hash, self.pass, &self.valid_from)
    }

    pub(crate) fn insert_intrinsic(&mut self, box_id: BoxId, hash: u64, value: IntrinsicSizes) {
        if valid_from_at(&self.valid_from, box_id) > self.pass {
            return;
        }
        self.intrinsic.insert(box_id, hash, value, self.pass);
    }

    pub(crate) fn get_probed(&mut self, box_id: BoxId, hash: u64) -> Option<Probed> {
        let pass = self.pass;
        if valid_from_at(&self.valid_from, box_id) <= pass {
            self.probed_boxes.set(box_id);
        }
        let at = self.probed.get(box_id, hash, pass, &self.valid_from)?;
        Some(self.probed_values.get(at))
    }

    pub(crate) fn insert_probed(&mut self, box_id: BoxId, hash: u64, value: Probed) {
        if valid_from_at(&self.valid_from, box_id) > self.pass {
            return;
        }
        let entries = self.probed.entries.get(&box_id);
        let count = entries.map_or(0, |list| list.len());
        let has = entries.is_some_and(|list| list.iter().any(|(known, _)| *known == hash));
        if count >= MAX_PROBE_ENTRIES_PER_BOX && !has {
            return;
        }
        let at = self.probed_values.intern(value);
        self.probed.insert(box_id, hash, at, self.pass);
    }

    /// Drop the measurements and trial answers of a box whose fragments were freed.
    pub(crate) fn drop_box(&mut self, box_id: BoxId) {
        self.intrinsic.remove_box(box_id);
        self.probed.remove_box(box_id);
    }

    /// Take out an answer, so that the next one is a new one. It can be gone, because answers that
    /// nobody asked for lately are dropped.
    pub(crate) fn take_intrinsic(&mut self, box_id: BoxId, hash: u64) -> Option<IntrinsicSizes> {
        self.intrinsic.take(box_id, hash, &self.valid_from)
    }

    pub(crate) fn note(&mut self, box_id: BoxId, question: Question, space: &ConstraintSpace) {
        if valid_from_at(&self.valid_from, box_id) > self.pass {
            return;
        }
        self.requests.note(box_id, question, space);
    }

    /// Tell that something was read of a box without a note of what it was. An edit in it cannot
    /// know then whether that is still the same.
    pub(crate) fn lose_requests(&mut self, box_id: BoxId) {
        self.requests.lose(box_id);
    }

    pub(crate) fn has_lost_requests(&self, box_id: BoxId) -> bool {
        self.requests.has_lost(box_id)
    }

    /// Tell that a trial layout read a height that follows from what is in the box. If that
    /// changes, whatever the trial was for can change too.
    pub(crate) fn note_open_trial(&mut self, box_id: BoxId) {
        if valid_from_at(&self.valid_from, box_id) <= self.pass {
            self.open_trials.set(box_id);
        }
    }

    pub(crate) fn has_open_trial(&self, box_id: BoxId) -> bool {
        self.open_trials.is_set(box_id)
    }

    /// Whether a container read a trial layout of the box itself, and not only of one around it.
    /// The result is in the cache for as long as the box is clean.
    pub(crate) fn was_probed(&self, box_id: BoxId) -> bool {
        self.probed_boxes.is_set(box_id)
    }
    #[cfg(test)]
    pub(crate) fn has_box_answers(&self, box_id: BoxId) -> bool {
        self.intrinsic.entries.contains_key(&box_id) || self.probed.entries.contains_key(&box_id)
    }

    pub(crate) fn requests_of(&self, box_id: BoxId) -> Vec<Request> {
        self.requests.of(box_id)
    }

    pub(crate) fn invalidate(&mut self, box_id: BoxId) {
        // A box can get another opacity without a pass, and then nobody asks about it again.
        // What was not known about it before that still is not.
        self.requests.drop_box(box_id);
        let index = box_id.index() as usize;
        if self.valid_from.len() <= index {
            self.valid_from.resize(index + 1, 0);
        }
        self.valid_from[index] = self.pass + 1;
    }

    /// Drop the measurements of boxes that were invalidated since, keeping the maps in place.
    pub(crate) fn drop_stale(&mut self) {
        let valid_from = std::mem::take(&mut self.valid_from);
        self.intrinsic.drop_stale(&valid_from);
        self.probed.drop_stale(&valid_from);
        self.intrinsic.shrink();
        self.probed.shrink();
    }

    /// Move the measurements of boxes to their new ids and drop the others.
    pub(crate) fn keep_boxes(&mut self, new_id: impl Fn(BoxId) -> Option<BoxId>) {
        let valid_from = std::mem::take(&mut self.valid_from);
        self.requests.keep_boxes(&new_id);
        self.open_trials.keep_boxes(&new_id);
        self.probed_boxes.keep_boxes(&new_id);
        self.intrinsic.keep_boxes(&new_id, &valid_from);
        self.probed.keep_boxes(&new_id, &valid_from);
    }

    pub(crate) fn pass(&self) -> u32 {
        self.pass
    }

    /// Whether what was derived from the content of `box_id` in pass `measured` still holds.
    pub(crate) fn holds(&self, box_id: BoxId, measured: u32) -> bool {
        measured >= valid_from_at(&self.valid_from, box_id)
    }

    /// Drop stale requests, give back map and pool room, and shrink maps that grew for old entries.
    /// This reads all of them, so a pass that laid out only a few boxes leaves it to a later one.
    pub(crate) fn finish_pass(&mut self, laid_out: usize) {
        if laid_out < self.requests.len() / 4 {
            return;
        }
        self.requests.finish_pass();
        self.shrink_probed_values();
        self.intrinsic.shrink();
        self.probed.shrink();
    }

    fn shrink_probed_values(&mut self) {
        if self.probed_values.values.len() <= 2 * self.probed.len() + 64 {
            return;
        }
        let mut pool = ProbedPool::default();
        let old = &self.probed_values;
        for entry in self.probed.values_mut() {
            entry.value = pool.intern(old.get(entry.value));
        }
        self.probed_values = pool;
    }

    /// `is_shared` says that something outside this cache relies on [`Self::holds`].
    pub(crate) fn begin_pass(&mut self, boxes: &BoxTree, doc: &Document, is_shared: bool) {
        self.pass += 1;
        let has_answers = !self.intrinsic.is_empty() || !self.probed.is_empty();
        if !is_shared && !has_answers && self.requests.is_empty() {
            self.valid_from.clear();
            return;
        }
        if let Some(root) = boxes.root() {
            self.mark_dirty(boxes, doc, root);
        }
        self.prune();
    }

    fn mark_dirty(&mut self, boxes: &BoxTree, doc: &Document, root: BoxId) {
        let mut stack = vec![(root, false)];
        while let Some((box_id, parent_invalid)) = stack.pop() {
            let node_id = boxes.get(box_id).and_then(|node| node.node_id);
            let dirty = parent_invalid || node_id.is_some_and(|n| doc.is_layout_dirty(n));
            let below = node_id.is_some_and(|n| doc.has_dirty_layout_descendants(n));
            if dirty || below {
                self.mark_valid(boxes, box_id);
            }
            if dirty || below || node_id.is_none() {
                for child in boxes.children(box_id) {
                    stack.push((child, dirty));
                }
            }
        }
    }

    /// `invalidate` has marked a restyled box already, but not the boxes around it. An anonymous
    /// one has no node that would tell, so the walk never stops at the box that it starts from.
    fn mark_valid(&mut self, boxes: &BoxTree, box_id: BoxId) {
        let pass = self.pass;
        let mut current = Some(box_id);
        while let Some(id) = current {
            let index = id.index() as usize;
            if self.valid_from.len() <= index {
                self.valid_from.resize(index + 1, 0);
            }
            if id != box_id && self.valid_from[index] == pass {
                break;
            }
            self.valid_from[index] = pass;
            self.requests.drop_box(id);
            self.requests.forget_lost(id);
            self.open_trials.clear(id);
            self.probed_boxes.clear(id);
            current = boxes.get(id).and_then(|node| node.parent);
        }
    }

    fn prune(&mut self) {
        let total = self.intrinsic.len() + self.probed.len();
        if total <= 2 * self.kept + 1024 {
            return;
        }
        let pass = self.pass;
        self.intrinsic.prune(pass, &self.valid_from);
        self.probed.prune(pass, &self.valid_from);
        self.kept = self.intrinsic.len() + self.probed.len();
    }
}

#[cfg(test)]
mod tests {
    use markup5ever::LocalName;
    use wave_dom::element::NamespaceId;
    use wave_dom::{Document, NodeId, NodeKind};
    use wave_text::TextContext;

    use crate::tests::incremental_layout;
    use crate::LayoutEngine;

    fn style_attr() -> LocalName {
        LocalName::from("style")
    }

    fn by_id(doc: &Document, id: &str) -> NodeId {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector")
            .expect("element")
    }

    fn set_style(doc: &mut Document, node: NodeId, style: &str) {
        assert!(doc.set_attr(node, style_attr(), NamespaceId::None, None, style));
    }

    fn clear_style(doc: &mut Document, node: NodeId) {
        assert!(doc.remove_attr(node, &style_attr(), NamespaceId::None));
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum CaseKind {
        Grid,
        FlexWrap,
        FlexColumn,
        Table,
        Floats,
        NestedFlexInGrid,
        InlineBlockList,
        AnonymousFlex,
    }

    const CASES: [CaseKind; 8] = [
        CaseKind::Grid,
        CaseKind::FlexWrap,
        CaseKind::FlexColumn,
        CaseKind::Table,
        CaseKind::Floats,
        CaseKind::NestedFlexInGrid,
        CaseKind::InlineBlockList,
        CaseKind::AnonymousFlex,
    ];

    fn repeat(count: usize, mut item: impl FnMut(usize) -> String) -> String {
        (0..count).map(|i| item(i)).collect()
    }

    fn div_items(count: usize, style: &str) -> String {
        repeat(count, |i| format!("<div id='i{i}'{style}>item {i}</div>"))
    }

    fn case_html(kind: CaseKind) -> String {
        let body = match kind {
            CaseKind::Grid => {
                let items = div_items(60, "");
                format!(
                    "<div id='container' style='display:grid;\
                     grid-template-columns:repeat(4,1fr);width:400px'>{items}</div>"
                )
            }
            CaseKind::FlexWrap => {
                let items = div_items(60, "");
                format!(
                    "<div id='container' style='display:flex;flex-wrap:wrap;width:400px'>\
                     {items}</div>"
                )
            }
            CaseKind::FlexColumn => {
                let items = div_items(60, "");
                format!(
                    "<div id='container' style='display:flex;flex-direction:column;width:400px'>\
                     {items}</div>"
                )
            }
            CaseKind::Table => {
                let rows = repeat(30, |i| format!("<tr id='i{i}'><td>item {i}</td></tr>"));
                format!("<table id='container' style='width:400px'>{rows}</table>")
            }
            CaseKind::Floats => {
                let items = div_items(20, " style='float:left'");
                format!(
                    "<div id='container' style='width:400px'>{items}\
                     <div style='clear:both'></div></div>"
                )
            }
            CaseKind::NestedFlexInGrid => {
                let items = div_items(20, "");
                format!(
                    "<div id='container' style='display:grid;\
                     grid-template-columns:1fr 1fr;width:400px'>\
                     <div id='inner' style='display:flex;flex-wrap:wrap;grid-column:1 / -1'>\
                     {items}</div></div>"
                )
            }
            CaseKind::InlineBlockList => {
                let items = repeat(20, |i| {
                    format!("<span id='i{i}' style='display:inline-block'>item {i}</span>")
                });
                format!("<div id='container' style='width:400px'>{items}</div>")
            }
            CaseKind::AnonymousFlex => {
                let parts = (0..20)
                    .map(|i| format!("item {i}"))
                    .collect::<Vec<_>>()
                    .join("<!-- -->");
                format!(
                    "<div id='container' style='display:flex;flex-wrap:wrap;width:400px'>\
                     {parts}</div>"
                )
            }
        };
        format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head>\
             <body>{body}</body></html>"
        )
    }

    fn first_text_node(doc: &Document, root: NodeId) -> Option<NodeId> {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if doc
                .links(node)
                .is_some_and(|links| links.kind == NodeKind::Text)
            {
                return Some(node);
            }
            for child in doc.children(node).into_iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    struct Case {
        kind: CaseKind,
        doc: Document,
        text: TextContext,
        engine: LayoutEngine,
        container: NodeId,
        item: NodeId,
        text_node: NodeId,
        original_text: String,
        original_item_style: String,
        original_container_style: String,
    }

    impl Case {
        fn new(kind: CaseKind) -> Self {
            let html = case_html(kind);
            let (doc, text, engine) = incremental_layout(&html);
            let container = by_id(&doc, "container");
            let item = if kind == CaseKind::AnonymousFlex {
                let children = doc.children(container);
                children
                    .into_iter()
                    .filter(|node| {
                        doc.links(*node)
                            .is_some_and(|links| links.kind == NodeKind::Text)
                    })
                    .nth(5)
                    .expect("fifth text item")
            } else {
                by_id(&doc, "i5")
            };
            let text_node = first_text_node(&doc, item).expect("text node");
            let original_text = doc.text(text_node).expect("text").to_owned();
            let original_item_style = doc.attr(item, &style_attr()).unwrap_or("").to_owned();
            let original_container_style =
                doc.attr(container, &style_attr()).unwrap_or("").to_owned();
            Self {
                kind,
                doc,
                text,
                engine,
                container,
                item,
                text_node,
                original_text,
                original_item_style,
                original_container_style,
            }
        }

        fn set_text(&mut self, value: &str) {
            assert!(self.doc.set_text(self.text_node, value));
            self.relayout();
        }

        fn set_item_font(&mut self) {
            let (node, base) = if self.kind == CaseKind::AnonymousFlex {
                (self.container, &self.original_container_style)
            } else {
                (self.item, &self.original_item_style)
            };
            let style = if base.is_empty() {
                "font-size:30px".to_owned()
            } else {
                format!("{base};font-size:30px")
            };
            set_style(&mut self.doc, node, &style);
            self.relayout();
        }

        fn remove_item_font(&mut self) {
            if self.kind == CaseKind::AnonymousFlex {
                let style = self.original_container_style.clone();
                set_style(&mut self.doc, self.container, &style);
            } else if self.original_item_style.is_empty() {
                clear_style(&mut self.doc, self.item);
            } else {
                let style = self.original_item_style.clone();
                set_style(&mut self.doc, self.item, &style);
            }
            self.relayout();
        }

        fn set_container_width(&mut self, width: f32) {
            let style = self
                .original_container_style
                .replace("width:400px", &format!("width:{width}px"));
            set_style(&mut self.doc, self.container, &style);
            self.relayout();
        }

        fn restore_container_width(&mut self) {
            let style = self.original_container_style.clone();
            set_style(&mut self.doc, self.container, &style);
            self.relayout();
        }

        fn relayout(&mut self) {
            self.doc.resolve_styles();
            let _ = self
                .engine
                .layout_document_incremental(&mut self.doc, &mut self.text);
        }

        fn assert_matches_fresh(&self, step: &str) {
            let html_node = self
                .doc
                .query_selector(self.doc.root(), "html")
                .expect("selector")
                .expect("html");
            let html = format!("<!doctype html>{}", self.doc.outer_html(html_node));
            let mut fresh_doc = Document::from_html(&html);
            fresh_doc.resolve_styles();
            let mut fresh = LayoutEngine::new();
            let _ = fresh.layout_document(&fresh_doc, &mut TextContext::new());
            let nodes = self
                .doc
                .query_selector_all(self.doc.root(), "*")
                .expect("selector");
            let fresh_nodes = fresh_doc
                .query_selector_all(fresh_doc.root(), "*")
                .expect("selector");
            assert_eq!(
                nodes.len(),
                fresh_nodes.len(),
                "{:?} {step}: element count",
                self.kind
            );
            for (node, fresh_node) in nodes.iter().zip(&fresh_nodes) {
                let incremental = self.engine.bounding_client_rect(*node);
                let expected = fresh.bounding_client_rect(*fresh_node);
                assert_eq!(
                    incremental, expected,
                    "{:?} {step}: node {node:?}",
                    self.kind
                );
            }
        }
    }

    #[test]
    fn restyling_one_item_measures_only_that_item() {
        for style in [
            "display:grid;grid-template-columns:repeat(4,1fr)",
            "display:flex;flex-wrap:wrap",
            "display:flex;flex-direction:column",
        ] {
            let items = div_items(60, "");
            let html = format!(
                "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
                 <div id='container' style='{style};width:400px'>{items}</div></body></html>"
            );
            let (mut doc, mut text, mut engine) = incremental_layout(&html);
            let first = engine.cache.measures.misses;
            assert!(first >= 60, "{style}: first pass misses {first}");
            let item = by_id(&doc, "i30");
            set_style(&mut doc, item, "color:red");
            doc.resolve_styles();
            engine.cache.measures.misses = 0;
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
            let misses = engine.cache.measures.misses;
            assert!(misses <= 12, "{style}: restyle misses {misses}");
            set_style(&mut doc, item, "color:red;font-size:30px");
            doc.resolve_styles();
            engine.cache.measures.misses = 0;
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
            let misses = engine.cache.measures.misses;
            assert!(misses <= 12, "{style}: layout restyle misses {misses}");
        }
    }

    #[test]
    fn incremental_matches_full_after_mutations() {
        for kind in CASES {
            let mut case = Case::new(kind);
            case.assert_matches_fresh("initial");
            let original = case.original_text.clone();
            case.set_text("a considerably longer item label");
            case.assert_matches_fresh("longer text");
            case.set_text(&original);
            case.assert_matches_fresh("text restored");
            case.set_item_font();
            case.assert_matches_fresh("font size");
            case.remove_item_font();
            case.assert_matches_fresh("font removed");
            case.set_container_width(300.0);
            case.assert_matches_fresh("width 300");
            case.restore_container_width();
            case.assert_matches_fresh("width restored");
            case.set_container_width(300.0);
            case.assert_matches_fresh("width 300 again");
            case.set_text("changed again");
            case.assert_matches_fresh("text changed at width 300");
            case.restore_container_width();
            case.assert_matches_fresh("width restored again");
        }
    }

    /// The block is in an anonymous box, which is in the box that takes the width of its content.
    #[test]
    fn a_restyled_block_in_an_inline_element_widens_the_box_around_it() {
        let html = "<!doctype html><html><body><div id='outer' style='float:left'><span>\
                    <strong id='block' style='display:block'>a</strong></span></div></body></html>";
        let (mut doc, mut text, mut engine) = incremental_layout(html);
        let (outer, block) = (by_id(&doc, "outer"), by_id(&doc, "block"));
        set_style(&mut doc, block, "display:block;width:300px");
        doc.resolve_styles();
        let fragments = engine.layout_document_incremental(&mut doc, &mut text);
        let outer = fragments.get(fragments.fragments_for_node(outer)[0]);
        assert_eq!(outer.expect("fragment").border_rect.width, 300.0);
    }

    #[test]
    fn a_lost_question_stays_lost_until_the_box_is_dirty_in_a_pass() {
        let html = "<!doctype html><html><body><p id='p'>text</p></body></html>";
        let (mut doc, mut text, mut engine) = incremental_layout(html);
        let node = by_id(&doc, "p");
        let fragments = engine.fragments();
        let fragment = fragments.get(fragments.fragments_for_node(node)[0]);
        let id = fragment.expect("fragment").box_id;
        assert!(!engine.cache.measures.has_lost_requests(id));
        engine.cache.measures.lose_requests(id);
        for _ in 0..2 {
            engine.cache.measures.invalidate(id);
            assert!(engine.cache.measures.has_lost_requests(id));
        }
        for color in ["red", "blue"] {
            let style = format!("width:90px;color:{color}");
            set_style(&mut doc, node, &style);
            doc.mark_layout_dirty(node);
            doc.resolve_styles();
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
        }
        assert!(!engine.cache.measures.has_lost_requests(id));
    }

    #[test]
    fn probe_entries_are_capped_per_box() {
        let mut cache = super::MeasureCache::default();
        let box_id = crate::BoxId::from_index(1).expect("box id");
        let limit = super::MAX_PROBE_ENTRIES_PER_BOX as u64;
        for hash in 0..limit * 4 {
            cache.insert_probed(box_id, hash, super::Probed::default());
        }
        assert_eq!(cache.probed.len(), super::MAX_PROBE_ENTRIES_PER_BOX);
        assert!(cache.get_probed(box_id, 0).is_some());
        let other = crate::BoxId::from_index(2).expect("box id");
        cache.insert_probed(other, 0, super::Probed::default());
        assert_eq!(cache.probed.len(), super::MAX_PROBE_ENTRIES_PER_BOX + 1);
    }

    #[test]
    fn measurements_do_not_pile_up() {
        let items = div_items(60, "");
        let html = format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
             <div id='container' style='display:grid;grid-template-columns:repeat(4,1fr);\
             width:400px'>{items}</div></body></html>"
        );
        let (mut doc, mut text, mut engine) = incremental_layout(&html);
        let container = by_id(&doc, "container");
        let entries = |engine: &LayoutEngine| {
            engine.cache.measures.intrinsic.len() + engine.cache.measures.probed.len()
        };
        let first = entries(&engine);
        let limit = first * 4 + 1024;
        for pass in 0..200 {
            let width = 100.0 + pass as f32;
            let style = format!("display:grid;grid-template-columns:repeat(4,1fr);width:{width}px");
            set_style(&mut doc, container, &style);
            doc.resolve_styles();
            let _ = engine.layout_document_incremental(&mut doc, &mut text);
            let total = entries(&engine);
            assert!(total < limit, "pass {pass}: entries {total} >= {limit}");
        }
    }
}
