// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Index of element ids and anchor names: the hash of a name to the nodes that carry it.

use std::cell::OnceCell;
use std::mem::size_of;

use rustc_hash::FxHashMap;

use crate::text_buf::hash_str;
use crate::NodeId;

/// A slot holds the low half of a name hash and the first node with that name. The node id is
/// non-zero, so an empty slot needs no extra byte.
type Slot = Option<(u32, NodeId)>;

const _: () = assert!(size_of::<Slot>() == 8);

/// The slot count a new table starts with.
const INITIAL_SLOTS: usize = 8;

/// Above this many carriers a lookup walks the tree instead of comparing carriers pairwise.
pub(crate) const MAX_SCANNED_CARRIERS: usize = 16;

/// One index, built by walking the document on the first read, so a page that never looks a name
/// up pays nothing. Edits before the build are dropped: the build reads the names the document
/// holds when it runs.
#[derive(Default)]
pub(crate) struct FragmentIndex {
    table: OnceCell<FragmentTable>,
}

impl FragmentIndex {
    /// Whether a read has built the table, which is when edits are kept.
    #[cfg(test)]
    pub(crate) fn is_built(&self) -> bool {
        self.table.get().is_some()
    }

    /// The table, built by `build` on the first read.
    pub(crate) fn table(&self, build: impl FnOnce() -> FragmentTable) -> &FragmentTable {
        self.table.get_or_init(build)
    }

    /// An upper bound on the carriers of `name`, 0 until the table is built, so the caller walks
    /// or builds instead of trusting a count.
    pub(crate) fn carriers_bound(&self, name: &str) -> usize {
        self.table
            .get()
            .map_or(0, |table| table.carriers_bound(name))
    }

    /// Add `node` as a carrier of `name`. Nothing happens before the build.
    pub(crate) fn insert<'a>(
        &mut self,
        name: &str,
        node: NodeId,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) {
        if let Some(table) = self.table.get_mut() {
            table.insert(name, node, name_of);
        }
    }

    /// Remove `node` as a carrier of `name`. Nothing happens before the build.
    pub(crate) fn remove<'a>(
        &mut self,
        name: &str,
        node: NodeId,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) {
        if let Some(table) = self.table.get_mut() {
            table.remove(name, node, name_of);
        }
    }
}

/// The nodes that carry one id or one anchor name, found by a hash of the name. The name is read
/// back from the node's attribute for equality, so the table keeps no copy of it. A slot holds
/// the first node of a name; a name that several nodes share lists the others at the side. Every
/// attribute change and node free updates it, and a lookup reads the attribute again.
#[derive(Default)]
pub(crate) struct FragmentTable {
    slots: Vec<Slot>,
    used: usize,
    shared: FxHashMap<u32, Vec<NodeId>>,
}

impl FragmentTable {
    /// Call `visit` for every node that carries `name`, which `name_of` reads from a node.
    pub(crate) fn for_each<'a>(
        &self,
        name: &str,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
        mut visit: impl FnMut(NodeId),
    ) {
        if self.slots.is_empty() {
            return;
        }
        let key = key_of(name);
        if let Ok(slot) = self.probe(key, name, name_of) {
            if let Some((_, node)) = self.slots[slot] {
                visit(node);
            }
        }
        let Some(nodes) = self.shared.get(&key) else {
            return;
        };
        for &node in nodes {
            if name_of(node) == Some(name) {
                visit(node);
            }
        }
    }

    /// How many nodes carry `name`.
    pub(crate) fn count<'a>(
        &self,
        name: &str,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) -> usize {
        let mut count = 0;
        self.for_each(name, name_of, |_| count += 1);
        count
    }

    pub(crate) fn len(&self) -> usize {
        self.used + self.shared.values().map(Vec::len).sum::<usize>()
    }

    /// An upper bound on the nodes that carry `name`, found without reading any node.
    pub(crate) fn carriers_bound(&self, name: &str) -> usize {
        if self.slots.is_empty() {
            return 0;
        }
        1 + self.shared.get(&key_of(name)).map_or(0, Vec::len)
    }

    pub(crate) fn any_node(&self, mut pred: impl FnMut(NodeId) -> bool) -> bool {
        for entry in &self.slots {
            if let Some((_, node)) = *entry {
                if pred(node) {
                    return true;
                }
            }
        }
        for nodes in self.shared.values() {
            for &node in nodes {
                if pred(node) {
                    return true;
                }
            }
        }
        false
    }

    /// Size the table to hold `carriers` names without growing again.
    pub(crate) fn reserve(&mut self, carriers: usize) {
        if carriers == 0 {
            return;
        }
        let mut capacity = INITIAL_SLOTS;
        while carriers * 4 > capacity * 3 {
            capacity *= 2;
        }
        self.slots = vec![None; capacity];
    }

    /// Add `node` as a carrier of `name`, whose attribute must already hold it. The caller removes
    /// the name the node had before, so a node is never added twice.
    pub(crate) fn insert<'a>(
        &mut self,
        name: &str,
        node: NodeId,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) {
        let key = key_of(name);
        if self.slots.is_empty() || (self.used + 1) * 4 > self.slots.len() * 3 {
            self.grow();
        }
        match self.probe(key, name, name_of) {
            Err(slot) => {
                self.slots[slot] = Some((key, node));
                self.used += 1;
            }
            Ok(slot) if self.slots[slot].is_some_and(|(_, entry)| entry == node) => {}
            Ok(_) => self.shared.entry(key).or_default().push(node),
        }
    }

    /// Remove `node` as a carrier of `name`. The node's attribute already holds its new value or
    /// none, so the caller passes the name it had before.
    pub(crate) fn remove<'a>(
        &mut self,
        name: &str,
        node: NodeId,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) {
        if self.slots.is_empty() {
            return;
        }
        let key = key_of(name);
        if remove_shared(&mut self.shared, key, node) {
            return;
        }
        let Some(slot) = self.slot_of(key, node) else {
            return;
        };
        let mut promoted = None;
        let mut empty = false;
        if let Some(nodes) = self.shared.get_mut(&key) {
            if let Some(position) = nodes.iter().position(|&entry| name_of(entry) == Some(name)) {
                promoted = Some(nodes.swap_remove(position));
            }
            empty = nodes.is_empty();
        }
        if empty {
            self.shared.remove(&key);
        }
        match promoted {
            Some(next) => self.slots[slot] = Some((key, next)),
            None => self.delete_slot(slot),
        }
    }

    /// The slot that holds a node carrying `name`, or the first empty slot of its probe path.
    fn probe<'a>(
        &self,
        key: u32,
        name: &str,
        name_of: &impl Fn(NodeId) -> Option<&'a str>,
    ) -> Result<usize, usize> {
        let mask = self.slots.len() - 1;
        let mut slot = (key as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots[slot] {
                None => return Err(slot),
                Some((entry_key, node)) if entry_key == key && name_of(node) == Some(name) => {
                    return Ok(slot);
                }
                Some(_) => slot = (slot + 1) & mask,
            }
        }
        Err(slot)
    }

    /// The slot that holds `node`, probed from `key`. The node's attribute no longer holds the
    /// name, so only its id can be matched.
    fn slot_of(&self, key: u32, node: NodeId) -> Option<usize> {
        let mask = self.slots.len() - 1;
        let mut slot = (key as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots[slot] {
                None => return None,
                Some((_, entry)) if entry == node => return Some(slot),
                Some(_) => slot = (slot + 1) & mask,
            }
        }
        None
    }

    /// Double the slots and place every entry again by the hash it holds.
    fn grow(&mut self) {
        let capacity = if self.slots.is_empty() {
            INITIAL_SLOTS
        } else {
            self.slots.len() * 2
        };
        let old = std::mem::replace(&mut self.slots, vec![None; capacity]);
        self.used = 0;
        let mask = capacity - 1;
        for entry in old.into_iter().flatten() {
            let mut slot = (entry.0 as usize) & mask;
            while self.slots[slot].is_some() {
                slot = (slot + 1) & mask;
            }
            self.slots[slot] = Some(entry);
            self.used += 1;
        }
    }

    /// Clear the slot at `hole` and shift back the later entries whose probe path crosses it.
    fn delete_slot(&mut self, mut hole: usize) {
        let mask = self.slots.len() - 1;
        self.used -= 1;
        let mut scan = hole;
        loop {
            scan = (scan + 1) & mask;
            let Some((key, node)) = self.slots[scan] else {
                break;
            };
            let home = (key as usize) & mask;
            let to_hole = hole.wrapping_sub(home) & mask;
            let to_scan = scan.wrapping_sub(home) & mask;
            if to_hole < to_scan {
                self.slots[hole] = Some((key, node));
                hole = scan;
            }
        }
        self.slots[hole] = None;
    }
}

/// The low half of the hash of a name, which keys a slot and the side list.
fn key_of(name: &str) -> u32 {
    hash_str(name) as u32
}

/// Drop `node` from the side list of `key`, and drop the list when it empties.
fn remove_shared(shared: &mut FxHashMap<u32, Vec<NodeId>>, key: u32, node: NodeId) -> bool {
    let Some(nodes) = shared.get_mut(&key) else {
        return false;
    };
    let Some(position) = nodes.iter().position(|&entry| entry == node) else {
        return false;
    };
    nodes.swap_remove(position);
    let empty = nodes.is_empty();
    if empty {
        shared.remove(&key);
    }
    true
}

#[cfg(test)]
mod tests {
    use markup5ever::{local_name, LocalName};

    use crate::{Document, NamespaceId, NodeId, ShadowRootMode};

    fn page(html: &str) -> Document {
        Document::from_html(&format!("<!doctype html><body>{html}</body>"))
    }

    fn by_tag(doc: &Document, tag: &str) -> NodeId {
        doc.query_selector(doc.root(), tag)
            .expect("selector")
            .expect(tag)
    }

    fn create(doc: &mut Document, tag: &str, id: &str) -> NodeId {
        let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
        set_id(doc, node, id);
        node
    }

    fn set_id(doc: &mut Document, node: NodeId, id: &str) {
        doc.set_attr(node, LocalName::from("id"), NamespaceId::None, None, id);
    }

    /// Each answer as `tag#id`, so two documents compare without their node ids.
    fn lookups(doc: &Document, ids: &[&str]) -> Vec<Option<String>> {
        ids.iter()
            .map(|id| {
                let node = doc.get_element_by_id(id)?;
                let tag = doc.element(node).map(|el| doc.tag_name(el).to_string());
                let name = doc.attr(node, &local_name!("id")).unwrap_or_default();
                Some(format!("{}#{name}", tag.unwrap_or_default()))
            })
            .collect()
    }

    #[test]
    fn parsed_page_has_no_index_until_the_first_lookup() {
        let mut doc = page("<div id=\"a\"></div><p id=\"b\"></p>");
        assert!(!doc.id_index_built());
        doc.resolve_styles();
        assert!(!doc.id_index_built());
        assert!(doc.get_element_by_id("b").is_some());
        assert!(doc.id_index_built());
    }

    #[test]
    fn edits_before_the_first_lookup_match_a_built_document() {
        let html = "<div id=\"a\"></div><span id=\"b\"></span><i id=\"c\"></i>";
        let mut lazy = page(html);
        let mut built = page(html);
        assert!(built.get_element_by_id("a").is_some());
        for doc in [&mut lazy, &mut built] {
            let a = by_tag(doc, "div");
            set_id(doc, a, "moved");
            let c = by_tag(doc, "i");
            set_id(doc, c, "");
            let fresh = create(doc, "b", "new");
            let body = by_tag(doc, "body");
            doc.append_child(body, fresh);
            let span = by_tag(doc, "span");
            doc.insert_before(span, fresh);
            doc.detach_node(span);
        }
        let ids = ["a", "b", "c", "moved", "new"];
        assert_eq!(lookups(&lazy, &ids), lookups(&built, &ids));
        assert_eq!(lazy.get_element_by_id("moved"), Some(by_tag(&lazy, "div")));
        assert_eq!(lazy.get_element_by_id("new"), Some(by_tag(&lazy, "b")));
        assert!(lazy.get_element_by_id("b").is_none());
    }

    #[test]
    fn duplicate_ids_before_the_first_lookup() {
        let doc = page("<div id=\"dup\"></div><span id=\"dup\"></span>");
        let div = by_tag(&doc, "div");
        assert_eq!(doc.get_element_by_id("dup"), Some(div));

        let mut detached = page("<div id=\"dup\"></div><span id=\"dup\"></span>");
        let first = by_tag(&detached, "div");
        detached.detach_node(first);
        assert_eq!(
            detached.get_element_by_id("dup"),
            Some(by_tag(&detached, "span"))
        );
        set_id(&mut detached, first, "other");
        assert_eq!(detached.get_element_by_id("other"), Some(first));
        assert_eq!(
            detached.get_element_by_id("dup"),
            Some(by_tag(&detached, "span"))
        );
    }

    #[test]
    fn id_in_a_shadow_tree_before_the_first_lookup() {
        let mut doc = page("<div id=\"host\"></div>");
        let host = by_tag(&doc, "div");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow");
        let inner = create(&mut doc, "span", "hidden");
        doc.append_child(shadow, inner);
        assert!(doc.get_element_by_id("hidden").is_none());
        assert!(doc.id_index_built());
        assert!(doc.has_id_descendant(shadow));
        assert_eq!(doc.get_element_by_id("host"), Some(host));
    }
}
