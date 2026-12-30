//! The document id and anchor-name index, and fragment name decoding.
use crate::fragment_index::{FragmentTable, MAX_SCANNED_CARRIERS};
use crate::text_buf::InternedStr;
use crate::{Document, FragmentIndex, FragmentKey, LocalName, NamespaceId, NodeId, Url};
use markup5ever::local_name;

impl Document {
    pub(super) fn fragment_key(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> Option<FragmentKey> {
        if ns != NamespaceId::None {
            return None;
        }
        if *local == local_name!("id") {
            return Some(FragmentKey::Id);
        }
        (*local == local_name!("name") && self.is_html_tag(node, &local_name!("a")))
            .then_some(FragmentKey::AnchorName)
    }

    pub(super) fn index_add_name(&mut self, key: FragmentKey, node: NodeId, name: &str) {
        if name.is_empty() {
            return;
        }
        self.rare_doc_mut().note_fragment_name_change(name);
        self.edit_fragment_index(key, |index, doc| {
            index.insert(name, node, &|entry| doc.fragment_name(key, entry));
        });
    }

    pub(super) fn index_remove_interned_name(
        &mut self,
        key: FragmentKey,
        node: NodeId,
        name: InternedStr,
    ) {
        let affects_target = {
            let text = self.strings.get(name);
            if text.is_empty() {
                return;
            }
            self.rare_doc
                .as_deref()
                .is_some_and(|rare| rare.url_fragment_names.iter().any(|own| own == text))
        };
        let Some(rare) = self.rare_doc.as_mut() else {
            return;
        };
        rare.url_target_dirty |= affects_target;
        self.edit_fragment_index(key, |index, doc| {
            let name = doc.strings.get(name);
            index.remove(name, node, &|entry| doc.fragment_name(key, entry));
        });
    }

    /// Run `edit` on the index for `key`, taken out so it can read the document's attributes.
    fn edit_fragment_index(
        &mut self,
        key: FragmentKey,
        edit: impl FnOnce(&mut FragmentIndex, &Document),
    ) {
        let Some(rare) = self.rare_doc.as_mut() else {
            return;
        };
        let mut index = std::mem::take(rare.fragment_index_mut(key));
        if matches!(key, FragmentKey::AnchorName) {
            index.table(FragmentTable::default);
        }
        edit(&mut index, self);
        if let Some(rare) = self.rare_doc.as_mut() {
            *rare.fragment_index_mut(key) = index;
        }
    }

    /// Walk every live node to size the table, then walk again to insert each id, through the
    /// same function an attribute change uses. Anchor names are few, and are in it from the start.
    pub(crate) fn build_fragment_index(&self, key: FragmentKey) -> FragmentTable {
        let mut table = FragmentTable::default();
        if matches!(key, FragmentKey::AnchorName) {
            return table;
        }
        let name_of = |node: NodeId| self.fragment_name(key, node);
        let ids = || {
            let nodes = self.iter_nodes();
            nodes.filter_map(|(node, _)| Some((node, name_of(node).filter(|id| !id.is_empty())?)))
        };
        table.reserve(ids().count());
        for (node, id) in ids() {
            table.insert(id, node, &name_of);
        }
        table
    }

    /// Whether a read has built the id index.
    #[cfg(test)]
    pub(crate) fn id_index_built(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.id_index.is_built())
    }

    /// The value the index for `key` compares a node by: its `id`, or an anchor's `name`.
    fn fragment_name(&self, key: FragmentKey, node: NodeId) -> Option<&str> {
        match key {
            FragmentKey::Id => self
                .element(node)
                .and_then(|el| el.id_str(&self.attr_pool, &self.strings)),
            FragmentKey::AnchorName => self.attr(node, &local_name!("name")),
        }
    }

    /// Call `visit` for every node that carries `name` in the index for `key`.
    pub(super) fn for_each_fragment_node(
        &self,
        key: FragmentKey,
        name: &str,
        visit: impl FnMut(NodeId),
    ) {
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        rare.fragment_index(key)
            .table(|| self.build_fragment_index(key))
            .for_each(name, &|node| self.fragment_name(key, node), visit);
    }

    /// The first connected node in tree order that carries `name` in the index for `key`.
    pub(super) fn first_connected_fragment(&self, key: FragmentKey, name: &str) -> Option<NodeId> {
        let crowded = self.rare_doc.as_deref().is_some_and(|rare| {
            rare.fragment_index(key).carriers_bound(name) > MAX_SCANNED_CARRIERS
        });
        if crowded {
            // Many carriers: walk the light tree, which leaves out shadow roots and templates.
            let mut stack = vec![self.root];
            while let Some(node) = stack.pop() {
                if self.fragment_name(key, node) == Some(name) && self.is_connected_to_root(node) {
                    return Some(node);
                }
                let start = stack.len();
                let mut child = self.links(node).and_then(|links| links.first_child());
                while let Some(id) = child {
                    stack.push(id);
                    child = self.links(id).and_then(|links| links.next_sibling);
                }
                stack[start..].reverse();
            }
            return None;
        }
        let mut best: Option<NodeId> = None;
        self.for_each_fragment_node(key, name, |node| {
            if !self.is_connected_to_root(node) {
                return;
            }
            if best.is_none_or(|current| self.node_precedes(node, current)) {
                best = Some(node);
            }
        });
        best
    }

    /// Return the first connected element with the given `id` in tree order.
    /// Whether any strict descendant of `parent` may carry an `id` attribute.
    pub fn has_id_descendant(&self, parent: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_deref() else {
            return false;
        };
        // A template's contents fragment is detached from the template's parent chain.
        if rare
            .template_owners
            .values()
            .any(|&tpl| self.is_descendant_of(tpl, parent, false))
        {
            return true;
        }
        let key = FragmentKey::Id;
        let index = rare.id_index.table(|| self.build_fragment_index(key));
        let count = index.len();
        if count == 0 {
            return false;
        }
        if count > 64 {
            return true;
        }
        index.any_node(|node| self.is_descendant_of(node, parent, false))
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        self.first_connected_fragment(FragmentKey::Id, id)
    }

    // Quirks matching folds case and scripted queries can enter template contents.
    // Keep the walk for those and for duplicate IDs, which need tree ordering.
    pub(crate) fn query_first_by_id(&self, id: &str) -> Option<Option<NodeId>> {
        if self.is_quirks_mode() {
            return None;
        }
        let Some(rare) = self.rare_doc.as_deref() else {
            return Some(None);
        };
        if self.scripting() && !rare.template_owners.is_empty() {
            return None;
        }
        let key = FragmentKey::Id;
        let index = rare
            .fragment_index(key)
            .table(|| self.build_fragment_index(key));
        let name_of = |node: NodeId| self.fragment_name(key, node);
        match index.count(id, &name_of) {
            0 => Some(None),
            1 => Some(self.first_connected_fragment(FragmentKey::Id, id)),
            _ => None,
        }
    }
}

/// What the fragment of `url` can name: the fragment as written, then percent-decoded when that
pub(super) fn fragment_names(url: &Url) -> Vec<String> {
    let Some(raw) = url.fragment().filter(|raw| !raw.is_empty()) else {
        return Vec::new();
    };
    let mut names = vec![raw.to_owned()];
    let decoded = percent_decode(raw);
    if decoded != raw {
        names.push(decoded);
    }
    names
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
