// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM writes: batched ops, node creation, and attribute and text edits.

use std::sync::Arc;

use blitz_dom::{local_name, ns, Attribute, BaseDocument, LocalName, Namespace, NodeData, QualName};
use blitz_html::HtmlProvider;
use blitz_traits::NodeId;
use serde::Deserialize;
use wasm_bindgen::prelude::*;

use crate::{DomHandle, NodeHandleMap};

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum Op {
    #[serde(rename = "setAttribute")]
    SetAttribute {
        node: u32,
        name: String,
        value: String,
    },

    #[serde(rename = "removeAttribute")]
    RemoveAttribute { node: u32, name: String },

    #[serde(rename = "setTextContent")]
    SetTextContent { node: u32, text: String },

    #[serde(rename = "setNodeText")]
    SetNodeText { node: u32, text: String },

    // `scriptingOff` marks a node of a document with no browsing context, such as one from
    // createHTMLDocument: its markup parses with scripting off even in a scripted handle.
    #[serde(rename = "setInnerHtml")]
    SetInnerHtml {
        node: u32,
        html: String,
        #[serde(default, rename = "scriptingOff")]
        scripting_off: bool,
    },

    #[serde(rename = "appendChildHtml")]
    AppendChildHtml { parent: u32, html: String },
}

fn apply_one(
    mutr: &mut blitz_dom::DocumentMutator<'_>,
    node_handles: &NodeHandleMap,
    op: Op,
) -> Result<(), String> {
    match op {
        Op::SetAttribute { node, name, value } => {
            let node_id = resolve_op_target(node_handles, node, "setAttribute")?;
            let qname = attr_name_for_key(&*mutr.doc, node_id, &name);
            mutr.set_attribute(node_id, qname, &value);
            Ok(())
        }
        Op::RemoveAttribute { node, name } => {
            let node_id = resolve_op_target(node_handles, node, "removeAttribute")?;
            let qname = attr_name_for_key(&*mutr.doc, node_id, &name);
            mutr.clear_attribute(node_id, qname);
            Ok(())
        }
        Op::SetTextContent { node, text } => {
            let nid = node_handles.resolve(node).unwrap();
            let child_ids = mutr.child_ids(nid);
            for cid in child_ids {
                mutr.remove_node(cid);
            }
            if !text.is_empty() {
                let tid = mutr.create_text_node(&text);
                mutr.append_children(nid, &[tid]);
            }
            Ok(())
        }
        Op::SetNodeText { node, text } => {
            mutr.set_node_text(node_handles.resolve(node).unwrap(), &text);
            Ok(())
        }
        Op::SetInnerHtml {
            node,
            html,
            scripting_off,
        } => {
            let node_id = node_handles.resolve(node).unwrap();
            if scripting_off {
                let own =
                    std::mem::replace(&mut mutr.doc.html_parser_provider, Arc::new(HtmlProvider));
                mutr.set_inner_html(node_id, &html);
                mutr.doc.html_parser_provider = own;
            } else {
                mutr.set_inner_html(node_id, &html);
            }
            Ok(())
        }
        Op::AppendChildHtml { parent, html } => {
            let tmp_qname = QualName::new(None, ns!(html), local_name!("div"));
            let tmp = mutr.create_element(tmp_qname, Vec::new());
            mutr.set_inner_html(tmp, &html);
            let child_ids = mutr.child_ids(tmp);
            mutr.append_children(node_handles.resolve(parent).unwrap(), &child_ids);
            mutr.remove_and_drop_node(tmp);
            Ok(())
        }
    }
}

fn resolve_op_target(
    node_handles: &NodeHandleMap,
    node: u32,
    op_name: &str,
) -> Result<NodeId, String> {
    node_handles
        .resolve(node)
        .ok_or_else(|| format!("{op_name}: node id {node} does not exist (stale or never created)"))
}

fn check_op_targets(
    doc: &BaseDocument,
    node_handles: &NodeHandleMap,
    op: &Op,
) -> Result<(), String> {
    let (target, op_name): (u32, &'static str) = match op {
        Op::SetAttribute { node, .. } => (*node, "setAttribute"),
        Op::RemoveAttribute { node, .. } => (*node, "removeAttribute"),
        Op::SetTextContent { node, .. } => (*node, "setTextContent"),
        Op::SetNodeText { node, .. } => (*node, "setNodeText"),
        Op::SetInnerHtml { node, .. } => (*node, "setInnerHtml"),
        Op::AppendChildHtml { parent, .. } => (*parent, "appendChildHtml"),
    };
    if node_handles
        .resolve(target)
        .and_then(|id| doc.get_node(id))
        .is_some()
    {
        Ok(())
    } else {
        Err(format!(
            "{op_name}: node id {target} does not exist (stale or never created)"
        ))
    }
}

fn attr_qname(name: &str) -> QualName {
    QualName::new(None, Namespace::from(""), LocalName::from(name))
}

/// Map a namespace URI to the atom the DOM uses. Kept in one place so element
/// creation and namespaced attribute writes agree on HTML, SVG, MathML, XML,
/// and XMLNS.
fn namespace_atom(namespace_uri: &str) -> Namespace {
    if namespace_uri.is_empty() {
        ns!()
    } else if namespace_uri == "http://www.w3.org/1999/xhtml" {
        ns!(html)
    } else if namespace_uri == "http://www.w3.org/2000/svg" {
        ns!(svg)
    } else if namespace_uri == "http://www.w3.org/1998/Math/MathML" {
        ns!(mathml)
    } else if namespace_uri == "http://www.w3.org/XML/1998/namespace" {
        ns!(xml)
    } else if namespace_uri == "http://www.w3.org/2000/xmlns/" {
        ns!(xmlns)
    } else {
        Namespace::from(namespace_uri)
    }
}

/// Split a qualified name into its prefix and local name, keeping the
/// namespace the caller supplied.
fn qual_name_for(namespace_uri: &str, qualified_name: &str) -> QualName {
    let (prefix, local) = match qualified_name.split_once(':') {
        Some((p, l)) if !p.is_empty() && !l.is_empty() => (Some(blitz_dom::Prefix::from(p)), l),
        _ => (None, qualified_name),
    };
    QualName::new(
        prefix,
        namespace_atom(namespace_uri),
        LocalName::from(local),
    )
}

/// Match shim keys against stored qualified names (`prefix:local` or `local`).
/// `crate::js::dom_fastpath::attr_lookup` uses the same prefix rule after HTML lowercasing.
fn attr_matches_key(attr: &Attribute, key: &str) -> bool {
    match attr.prefix() {
        None => &*attr.name.local == key,
        Some(prefix) => key
            .strip_prefix(&**prefix)
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|local| local == &*attr.name.local),
    }
}

fn attr_name_for_key(doc: &BaseDocument, node_id: NodeId, key: &str) -> QualName {
    doc.get_node(node_id)
        .and_then(|node| node.element_data())
        .and_then(|data| data.attrs.iter().find(|attr| attr_matches_key(attr, key)))
        .map(Attribute::qual_name)
        .unwrap_or_else(|| attr_qname(key))
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "applyOps")]
    pub fn apply_ops(&self, json: &str) -> Result<u32, JsError> {
        let _ks_span = tracing::info_span!("wasm.apply_ops", json_bytes = json.len()).entered();
        let ops: Vec<Op> = serde_json::from_str(json)
            .map_err(|e| JsError::new(&format!("apply_ops: bad JSON: {e}")))?;
        let mut applied: u32 = 0;
        let mut errors: Vec<String> = Vec::new();

        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return Ok(0),
        };

        for op in ops {
            if let Err(e) = check_op_targets(&doc, &self.node_handles.borrow(), &op) {
                errors.push(e);
                continue;
            }
            let mut mutr = doc.mutate();
            match apply_one(&mut mutr, &self.node_handles.borrow(), op) {
                Ok(()) => {
                    applied += 1;
                    drop(mutr);
                }
                Err(e) => {
                    errors.push(e);
                    drop(mutr);
                }
            }
        }

        drop(doc);
        if applied > 0 {
            self.topo_mark_dirty();
            self.layout_dirty.set(true);
        }
        if applied == 0 && !errors.is_empty() {
            return Err(JsError::new(&format!(
                "all ops failed: {}",
                errors.join("; ")
            )));
        }
        Ok(applied)
    }

    #[wasm_bindgen(js_name = "setAttribute")]
    pub fn set_attribute(&self, node_id: u32, name: &str, value: &str) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.get_node(internal_id).is_none() {
            drop(doc);
            return false;
        }
        let qname = attr_name_for_key(&doc, internal_id, name);
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        mutr.set_attribute(internal_id, qname, value);
        drop(mutr);
        self.topo_refresh_flags(node_id, &doc, internal_id, tree_len_before);
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    /// Write an attribute with its real namespace. The shim calls this for
    /// `setAttributeNS`, which otherwise reaches the tree as a literal qualified
    /// name: `setAttributeNS(XML, "xml:lang", ...)` would be indistinguishable
    /// from an HTML `xml:lang` attribute that `:lang()` must ignore.
    #[wasm_bindgen(js_name = "setAttributeNS")]
    pub fn set_attribute_ns(
        &self,
        node_id: u32,
        namespace_uri: &str,
        qualified_name: &str,
        value: &str,
    ) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.get_node(internal_id).is_none() {
            drop(doc);
            return false;
        }
        let qname = qual_name_for(namespace_uri, qualified_name);
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        mutr.set_attribute(internal_id, qname, value);
        drop(mutr);
        self.topo_refresh_flags(node_id, &doc, internal_id, tree_len_before);
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "removeAttribute")]
    pub fn remove_attribute(&self, node_id: u32, name: &str) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.get_node(internal_id).is_none() {
            drop(doc);
            return false;
        }
        let qname = attr_name_for_key(&doc, internal_id, name);
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        mutr.clear_attribute(internal_id, qname);
        drop(mutr);
        self.topo_refresh_flags(node_id, &doc, internal_id, tree_len_before);
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "setSelectLabel")]
    pub fn set_select_label(&self, node_id: u32, text: Option<String>) -> bool {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.get_node(node_id).is_none() {
            drop(doc);
            return false;
        }
        let mut mutr = doc.mutate();
        mutr.set_select_label(node_id, text.as_deref());
        drop(mutr);
        drop(doc);
        self.topo_mark_dirty();
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "createElementVerbatim")]
    pub fn create_element_verbatim(&self, local_name: &str, namespace_uri: &str) -> u32 {
        let qname = QualName::new(
            None,
            namespace_atom(namespace_uri),
            LocalName::from(local_name),
        );
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let mut mutr = doc.mutate();
        let id = mutr.create_element(qname, Vec::new());
        drop(mutr);
        let ext = self.external_node_id(id);
        self.topo_on_create(ext, &doc, id);
        drop(doc);
        ext
    }
    #[wasm_bindgen(js_name = "createElement")]
    pub fn create_element(&self, tag_name: &str) -> u32 {
        let qname = QualName::new(
            None,
            ns!(html),
            LocalName::from(tag_name.to_lowercase().as_str()),
        );
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let mut mutr = doc.mutate();
        let id = mutr.create_element(qname, Vec::new());
        drop(mutr);
        let ext = self.external_node_id(id);
        self.topo_on_create(ext, &doc, id);
        drop(doc);
        ext
    }

    #[wasm_bindgen(js_name = "createElementNS")]
    pub fn create_element_ns(&self, namespace_uri: &str, qualified_name: &str) -> u32 {
        let qname = qual_name_for(namespace_uri, qualified_name);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let mut mutr = doc.mutate();
        let id = mutr.create_element(qname, Vec::new());
        drop(mutr);
        let ext = self.external_node_id(id);
        self.topo_on_create(ext, &doc, id);
        drop(doc);
        ext
    }

    #[wasm_bindgen(js_name = "createTextNode")]
    pub fn create_text_node(&self, text: &str) -> u32 {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let mut mutr = doc.mutate();
        let id = mutr.create_text_node(text);
        drop(mutr);
        let ext = self.external_node_id(id);
        self.topo_on_create(ext, &doc, id);
        drop(doc);
        ext
    }

    #[wasm_bindgen(js_name = "createComment")]
    pub fn create_comment(&self, text: &str) -> u32 {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let mut mutr = doc.mutate();
        let id = mutr.create_comment_node(text);
        drop(mutr);
        let ext = self.external_node_id(id);
        self.topo_on_create(ext, &doc, id);
        drop(doc);
        ext
    }

    #[wasm_bindgen(js_name = "setCommentData")]
    pub fn set_comment_data(&self, node_id: u32, text: &str) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        let Some(node) = doc.get_node_mut(internal_id) else {
            return false;
        };
        let NodeData::Comment { contents } = &mut node.data else {
            return false;
        };
        contents.clear();
        contents.push_str(text);
        true
    }

    #[wasm_bindgen(js_name = "getCommentData")]
    pub fn get_comment_data(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return String::new();
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return String::new();
        };
        match doc.get_node(internal_id).map(|node| &node.data) {
            Some(NodeData::Comment { contents }) => String::clone(contents),
            _ => String::new(),
        }
    }

    /// Copies the subtree at `source_id` in `source` into this document, unattached, with every
    /// element and attribute name's namespace and prefix. Returns the copies' element ids, the
    /// root's first, or nothing when the node is missing or not an element.
    #[wasm_bindgen(js_name = "importSubtree")]
    pub fn import_subtree(&self, source: &DomHandle, source_id: u32) -> Vec<u32> {
        let Some(source_root) = source.resolve_node_id(source_id) else {
            return Vec::new();
        };
        let (Ok(from), Ok(mut to)) = (source.doc.try_borrow(), self.doc.try_borrow_mut()) else {
            return Vec::new();
        };
        if !matches!(
            from.get_node(source_root).map(|n| &n.data),
            Some(NodeData::Element(_))
        ) {
            return Vec::new();
        }
        let mut mutr = to.mutate();
        let mut elements = Vec::new();
        // An explicit stack, so a deeply nested subtree cannot overflow the wasm stack.
        let mut pending: Vec<(NodeId, Option<NodeId>)> = vec![(source_root, None)];
        while let Some((from_id, parent)) = pending.pop() {
            let Some(node) = from.get_node(from_id) else {
                continue;
            };
            let id = match &node.data {
                NodeData::Element(data) => {
                    let name = QualName::new(
                        data.prefix().cloned(),
                        data.namespace().clone(),
                        data.name.local.clone(),
                    );
                    let id = mutr.create_element(name, data.attrs().to_vec());
                    elements.push(id);
                    id
                }
                NodeData::Text(text) => mutr.create_text_node(&text.content),
                NodeData::Comment { contents } => mutr.create_comment_node(contents),
                _ => continue,
            };
            if let Some(parent) = parent {
                mutr.append_children(parent, &[id]);
            }
            pending.extend(node.children().iter().rev().map(|child| (child, Some(id))));
        }
        drop(mutr);
        if let Some(&root_imported) = elements.first() {
            self.topo_note_select_subtree(&to, root_imported);
        }
        drop(to);
        drop(from);
        self.topo_mark_dirty();
        elements
            .into_iter()
            .map(|id| self.external_node_id(id))
            .collect()
    }

    #[wasm_bindgen(js_name = "deepCloneNode")]
    pub fn deep_clone_node(&self, node_id: u32) -> u32 {
        let Some(source_id) = self.resolve_node_id(node_id) else {
            return 0;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        if doc.get_node(source_id).is_none() {
            drop(doc);
            return 0;
        }
        let mut mutr = doc.mutate();
        let id = mutr.deep_clone_node(source_id);
        drop(mutr);
        self.topo_note_select_subtree(&doc, id);
        drop(doc);
        self.topo_mark_dirty();
        self.external_node_id(id)
    }

    #[wasm_bindgen(js_name = "appendChildNode")]
    pub fn append_child_node(&self, parent_id: u32, child_id: u32) -> bool {
        let (Some(parent_internal), Some(child_internal)) = (
            self.resolve_node_id(parent_id),
            self.resolve_node_id(child_id),
        ) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if !doc
            .get_node(parent_internal)
            .is_some_and(|n| n.can_have_children())
            || doc.get_node(child_internal).is_none()
        {
            drop(doc);
            return false;
        }
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        mutr.append_children(parent_internal, &[child_internal]);
        drop(mutr);
        self.topo_on_append(
            parent_id,
            child_id,
            &doc,
            parent_internal,
            child_internal,
            tree_len_before,
        );
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "insertBeforeNode")]
    pub fn insert_before_node(&self, parent_id: u32, new_child_id: u32, ref_child_id: u32) -> bool {
        let (Some(parent_internal), Some(new_child_internal)) = (
            self.resolve_node_id(parent_id),
            self.resolve_node_id(new_child_id),
        ) else {
            return false;
        };
        let ref_node_id = (ref_child_id != 0)
            .then(|| self.resolve_node_id(ref_child_id))
            .flatten();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if !doc
            .get_node(parent_internal)
            .is_some_and(|n| n.can_have_children())
            || doc.get_node(new_child_internal).is_none()
            || (ref_child_id != 0 && ref_node_id.is_none_or(|id| doc.get_node(id).is_none()))
        {
            drop(doc);
            return false;
        }
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        if ref_child_id == 0 {
            mutr.append_children(parent_internal, &[new_child_internal]);
        } else {
            mutr.insert_nodes_before(ref_node_id.unwrap(), &[new_child_internal]);
        }
        drop(mutr);
        self.topo_on_insert_before(
            (parent_id, parent_internal),
            (new_child_id, new_child_internal),
            ref_child_id,
            &doc,
            tree_len_before,
        );
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    /// Records that `contents_id` holds the content of the template `template_id`, which the
    /// caller moved there. Serialization then writes that content inside the template.
    #[wasm_bindgen(js_name = "setTemplateContents")]
    pub fn set_template_contents(&self, template_id: u32, contents_id: u32) -> bool {
        let (Some(template), Some(contents)) = (
            self.resolve_node_id(template_id),
            self.resolve_node_id(contents_id),
        ) else {
            return false;
        };
        self.template_contents
            .borrow_mut()
            .insert(template, contents);
        true
    }

    #[wasm_bindgen(js_name = "removeNode")]
    pub fn remove_node(&self, node_id: u32) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.get_node(internal_id).is_none() {
            drop(doc);
            return false;
        }
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        mutr.remove_node(internal_id);
        drop(mutr);
        self.topo_on_remove(node_id, &doc, tree_len_before);
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "dropNode")]
    pub fn drop_node(&self, node_id: u32) -> bool {
        self.drop_node_inner(node_id)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn drop_node_inner(&self, node_id: u32) -> bool {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Some(root_id) = self.resolve_node_id(0) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if internal_id == root_id || doc.get_node(internal_id).is_none() {
            drop(doc);
            return false;
        }
        let tree_len_before = doc.tree().len();
        let mut node_handles = self.node_handles.borrow_mut();
        let mut template_contents = self.template_contents.borrow_mut();
        let track_topo = {
            let topo = self.topology.borrow();
            let clean = !topo.is_dirty();
            drop(topo);
            clean
        };
        let mut dropped_exts = Vec::new();
        let mut dropped_count: usize = 0;
        let mut mutr = doc.mutate();
        mutr.remove_and_drop_node_with(internal_id, &mut |dropped| {
            dropped_count += 1;
            if track_topo {
                if let Some(ext) = node_handles.existing_external(dropped) {
                    dropped_exts.push(ext);
                }
            }
            node_handles.retire(dropped);
            template_contents.remove(&dropped);
        });
        drop(mutr);
        let tree_len_after = doc.tree().len();
        drop(template_contents);
        drop(node_handles);
        drop(doc);
        if track_topo {
            let mut topo = self.topology.borrow_mut();
            if tree_len_after + dropped_count != tree_len_before {
                topo.mark_dirty();
            } else {
                topo.on_drop(node_id, &dropped_exts);
            }
            drop(topo);
        }
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "replaceChildNode")]
    pub fn replace_child_node(&self, new_child_id: u32, old_child_id: u32) -> bool {
        let (Some(new_child_internal), Some(old_child_internal)) = (
            self.resolve_node_id(new_child_id),
            self.resolve_node_id(old_child_id),
        ) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.get_node(new_child_internal).is_none() || doc.get_node(old_child_internal).is_none()
        {
            drop(doc);
            return false;
        }
        let tree_len_before = doc.tree().len();
        let mut mutr = doc.mutate();
        mutr.replace_node_with(old_child_internal, &[new_child_internal]);
        drop(mutr);
        self.topo_on_replace(
            new_child_id,
            old_child_id,
            &doc,
            new_child_internal,
            tree_len_before,
        );
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "setNodeText")]
    pub fn set_node_text(&self, node_id: u32, text: &str) -> bool {
        self.set_node_text_inner(node_id, text)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn set_node_text_inner(&self, node_id: u32, text: &str) -> bool {
        let Some(nid) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };

        let node = match doc.get_node(nid) {
            Some(n) => n,
            None => {
                drop(doc);
                return false;
            }
        };
        let is_text = matches!(node.data, NodeData::Text(_));

        let mut mutr = doc.mutate();
        if is_text {
            mutr.set_node_text(nid, text);
            drop(mutr);
            drop(doc);
            self.layout_dirty.set(true);
            return true;
        }

        mutr.remove_and_drop_all_children(nid);
        if !text.is_empty() {
            let tid = mutr.create_text_node(text);
            mutr.append_children(nid, &[tid]);
        }
        drop(mutr);
        self.forget_dropped_templates(&doc);
        drop(doc);
        self.topo_mark_dirty();
        self.layout_dirty.set(true);
        true
    }

    #[wasm_bindgen(js_name = "appendNodeText")]
    pub fn append_node_text(&self, node_id: u32, text: &str) -> bool {
        let Some(nid) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        // A text node that `set_node_text` dropped keeps its handle, so resolve
        // can still return an id that Blitz no longer holds; check before mutate.
        if doc.get_node(nid).is_none() {
            return false;
        }
        let mut mutr = doc.mutate();
        let ok = mutr.append_text_to_node(nid, text).is_ok();
        drop(mutr);
        if ok {
            self.layout_dirty.set(true);
        }
        ok
    }

    #[wasm_bindgen(js_name = "styleTextEpoch")]
    pub fn style_text_epoch(&self) -> u32 {
        self.doc
            .try_borrow()
            .map(|doc| doc.style_text_epoch)
            .unwrap_or(0)
    }

    /// Reserve consecutive external node IDs so JS can batch node creation and wiring.
    #[wasm_bindgen(js_name = "reserveNodeIds")]
    pub fn reserve_node_ids(&self, count: u32) -> u32 {
        let clamped = count.clamp(1, MAX_RESERVE_NODE_IDS);
        let mut node_handles = self.node_handles.borrow_mut();
        let start = node_handles.reserve_external_ids(clamped);
        drop(node_handles);
        start
    }

    /// Drain unprefixed `id` attribute values removed by batched `set textContent` ops.
    #[wasm_bindgen(js_name = "takeRemovedIds")]
    pub fn take_removed_ids(&self) -> Vec<String> {
        let mut ids = self.removed_ids_scratch.borrow_mut();
        let out = std::mem::take(&mut *ids);
        drop(ids);
        out
    }

    /// Decode and apply a flat binary command buffer of DOM writes in one crossing.
    /// Bitmask: 1 = mutated, 2 = removed node had `id`, 4 = borrow busy, 8 = decode error.
    #[wasm_bindgen(js_name = "applyBinaryOps")]
    pub fn apply_binary_ops(&self, data: &[u8]) -> u32 {
        self.apply_binary_ops_inner(data)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn apply_binary_ops_inner(&self, data: &[u8]) -> u32 {
        if data.is_empty() {
            return 0;
        }
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return BATCH_FLAG_BORROW_BUSY;
        };
        let Ok(mut node_handles) = self.node_handles.try_borrow_mut() else {
            return BATCH_FLAG_BORROW_BUSY;
        };
        let Ok(mut template_contents) = self.template_contents.try_borrow_mut() else {
            return BATCH_FLAG_BORROW_BUSY;
        };
        let Ok(mut topo) = self.topology.try_borrow_mut() else {
            return BATCH_FLAG_BORROW_BUSY;
        };
        let mut mutr = doc.mutate();
        let mut reader = BinReader::new(data);
        let mut stack: Vec<NodeId> = Vec::new();
        let mut removed_ids: Vec<String> = Vec::new();
        let mut flags: u32 = 0;

        while let Some(op) = reader.read_u8() {
            let mut ctx = BinaryBatchCtx {
                mutr: &mut mutr,
                node_handles: &mut node_handles,
                template_contents: &mut template_contents,
                topo: &mut topo,
                stack: &mut stack,
                removed_ids: &mut removed_ids,
            };
            let Some(op_flags) = apply_binary_op(op, &mut reader, &mut ctx) else {
                flags |= BATCH_FLAG_DECODE_ERROR;
                break;
            };
            flags |= op_flags;
        }

        let tree_len_before_drop = mutr.doc.tree().len();
        drop(mutr);
        if !topo.is_dirty() && doc.tree().len() != tree_len_before_drop {
            topo.mark_dirty();
        }
        drop(topo);
        drop(template_contents);
        drop(node_handles);
        drop(doc);
        if !removed_ids.is_empty() {
            let mut scratch = self.removed_ids_scratch.borrow_mut();
            scratch.extend(removed_ids);
            drop(scratch);
            flags |= BATCH_FLAG_REMOVED_ID;
        }
        if (flags & BATCH_FLAG_MUTATED) != 0 {
            self.layout_dirty.set(true);
        }
        flags
    }
}

const MAX_RESERVE_NODE_IDS: u32 = 4096;
const BATCH_FLAG_MUTATED: u32 = 1;
const BATCH_FLAG_REMOVED_ID: u32 = 2;
const BATCH_FLAG_BORROW_BUSY: u32 = 4;
const BATCH_FLAG_DECODE_ERROR: u32 = 8;

const BIN_OP_CREATE_ELEMENT: u8 = 1;
const BIN_OP_CREATE_TEXT: u8 = 2;
const BIN_OP_CREATE_COMMENT: u8 = 3;
const BIN_OP_SET_ATTR: u8 = 4;
const BIN_OP_REMOVE_ATTR: u8 = 5;
const BIN_OP_SET_NODE_TEXT: u8 = 6;
const BIN_OP_SET_TEXT_CONTENT: u8 = 7;
const BIN_OP_APPEND_CHILD: u8 = 8;
const BIN_OP_INSERT_BEFORE: u8 = 9;
const BIN_OP_REMOVE_NODE: u8 = 10;
const BIN_OP_REPLACE_CHILD: u8 = 11;
const BIN_OP_SET_CHECKBOX_CHECKED: u8 = 12;
const BIN_OP_MARK_WRAPPED_BATCH: u8 = 13;

struct BinaryBatchCtx<'a, 'doc> {
    mutr: &'a mut blitz_dom::DocumentMutator<'doc>,
    node_handles: &'a mut NodeHandleMap,
    template_contents: &'a mut crate::dom::tree::TemplateContents,
    topo: &'a mut crate::dom::topology::TopologyTable,
    stack: &'a mut Vec<NodeId>,
    removed_ids: &'a mut Vec<String>,
}

struct BinReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline]
    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline]
    fn read_u32(&mut self) -> Option<u32> {
        let end = self.pos.checked_add(4)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    #[inline]
    fn read_str(&mut self) -> Option<&'a str> {
        let len = self.read_u32()? as usize;
        let end = self.pos.checked_add(len)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        std::str::from_utf8(slice).ok()
    }
}

fn inspect_removed_subtree(
    doc: &BaseDocument,
    node_handles: &NodeHandleMap,
    template_contents: &crate::dom::tree::TemplateContents,
    root: NodeId,
    removed_ids: &mut Vec<String>,
    stack: &mut Vec<NodeId>,
) -> bool {
    let mut keep_detached = false;
    stack.clear();
    stack.push(root);
    while let Some(id) = stack.pop() {
        if !keep_detached
            && (template_contents.contains_key(&id) || node_handles.has_live_wrapper(id))
        {
            keep_detached = true;
        }
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if let Some(id_val) = node_unprefixed_id(node) {
            removed_ids.push(id_val.to_string());
        }
        if !node.children().is_empty() {
            stack.extend(node.children().iter());
        }
    }
    keep_detached
}

fn node_unprefixed_id(node: &blitz_dom::Node) -> Option<&str> {
    let elem = node.element_data()?;
    elem.attrs
        .iter()
        .find(|a| a.prefix().is_none() && a.name.local == local_name!("id") && !a.value.is_empty())
        .map(|a| a.value.as_str())
}

fn apply_binary_set_text_content(ctx: &mut BinaryBatchCtx<'_, '_>, nid: NodeId, text: &str) -> u32 {
    let Some(has_children) = ctx.mutr.doc.get_node(nid).map(|n| !n.children().is_empty()) else {
        return 0;
    };
    let mut flags = if has_children || !text.is_empty() {
        BATCH_FLAG_MUTATED
    } else {
        0
    };
    if has_children {
        let before_ids = ctx.removed_ids.len();
        let child_ids = ctx.mutr.child_ids(nid);
        for cid in child_ids {
            let keep_detached = inspect_removed_subtree(
                &*ctx.mutr.doc,
                ctx.node_handles,
                ctx.template_contents,
                cid,
                ctx.removed_ids,
                ctx.stack,
            );
            if keep_detached {
                ctx.mutr.remove_node(cid);
            } else {
                ctx.mutr.remove_and_drop_node_with(cid, &mut |dropped| {
                    ctx.node_handles.retire(dropped);
                    ctx.template_contents.remove(&dropped);
                });
            }
        }
        if ctx.removed_ids.len() > before_ids {
            flags |= BATCH_FLAG_REMOVED_ID;
        }
    }
    if !text.is_empty() {
        let tid = ctx.mutr.create_text_node(text);
        ctx.mutr.append_children(nid, &[tid]);
    }
    flags
}

fn apply_binary_append(ctx: &mut BinaryBatchCtx<'_, '_>, parent_ext: u32, child_ext: u32) -> u32 {
    let (Some(parent), Some(child)) = (
        ctx.node_handles.resolve(parent_ext),
        ctx.node_handles.resolve(child_ext),
    ) else {
        return 0;
    };
    if !ctx
        .mutr
        .doc
        .get_node(parent)
        .is_some_and(|n| n.can_have_children())
        || ctx.mutr.doc.get_node(child).is_none()
    {
        return 0;
    }
    if ctx.mutr.doc.get_node(child).and_then(|n| n.parent_id()) == Some(parent) {
        ctx.mutr.remove_node(child);
    }
    ctx.mutr.append_children(parent, &[child]);
    if !ctx.topo.is_dirty() && !ctx.topo.note_insert_dirty_if_select(&*ctx.mutr.doc, child) {
        let expected = ctx
            .mutr
            .doc
            .get_node(parent)
            .map_or(0, |n| n.children().len()) as u32;
        ctx.topo.on_append(parent_ext, child_ext, expected);
    }
    BATCH_FLAG_MUTATED
}

fn apply_binary_insert_before(
    ctx: &mut BinaryBatchCtx<'_, '_>,
    parent_ext: u32,
    child_ext: u32,
    ref_ext: u32,
) -> u32 {
    let (Some(parent), Some(child)) = (
        ctx.node_handles.resolve(parent_ext),
        ctx.node_handles.resolve(child_ext),
    ) else {
        return 0;
    };
    let ref_nid = (ref_ext != 0)
        .then(|| ctx.node_handles.resolve(ref_ext))
        .flatten();
    if !ctx
        .mutr
        .doc
        .get_node(parent)
        .is_some_and(|n| n.can_have_children())
        || ctx.mutr.doc.get_node(child).is_none()
        || (ref_ext != 0 && ref_nid.is_none_or(|id| ctx.mutr.doc.get_node(id).is_none()))
    {
        return 0;
    }
    if ctx.mutr.doc.get_node(child).and_then(|n| n.parent_id()) == Some(parent) {
        ctx.mutr.remove_node(child);
    }
    if let Some(anchor) = ref_nid {
        ctx.mutr.insert_nodes_before(anchor, &[child]);
    } else {
        ctx.mutr.append_children(parent, &[child]);
    }
    if !ctx.topo.is_dirty() && !ctx.topo.note_insert_dirty_if_select(&*ctx.mutr.doc, child) {
        let expected = ctx
            .mutr
            .doc
            .get_node(parent)
            .map_or(0, |n| n.children().len()) as u32;
        ctx.topo
            .on_insert_before(parent_ext, child_ext, ref_ext, expected);
    }
    BATCH_FLAG_MUTATED
}

fn apply_binary_op(
    op: u8,
    reader: &mut BinReader<'_>,
    ctx: &mut BinaryBatchCtx<'_, '_>,
) -> Option<u32> {
    match op {
        BIN_OP_CREATE_ELEMENT => {
            let ext_id = reader.read_u32()?;
            let tag = reader.read_str()?;
            let qname = QualName::new(None, ns!(html), LocalName::from(tag));
            let nid = ctx.mutr.create_element(qname, Vec::new());
            if !ctx.node_handles.bind_reserved_external(ext_id, nid) {
                return None;
            }
            if let Some(node) = ctx.mutr.doc.get_node(nid) {
                ctx.topo.on_create(ext_id, node);
            } else if !ctx.topo.is_dirty() {
                ctx.topo.mark_dirty();
            }
            Some(0)
        }
        BIN_OP_CREATE_TEXT => {
            let ext_id = reader.read_u32()?;
            let text = reader.read_str()?;
            let nid = ctx.mutr.create_text_node(text);
            if !ctx.node_handles.bind_reserved_external(ext_id, nid) {
                return None;
            }
            if !ctx.topo.is_dirty() {
                if let Some(node) = ctx.mutr.doc.get_node(nid) {
                    ctx.topo.on_create(ext_id, node);
                } else {
                    ctx.topo.mark_dirty();
                }
            }
            Some(0)
        }
        BIN_OP_CREATE_COMMENT => {
            let ext_id = reader.read_u32()?;
            let text = reader.read_str()?;
            let nid = ctx.mutr.create_comment_node(text);
            if !ctx.node_handles.bind_reserved_external(ext_id, nid) {
                return None;
            }
            if !ctx.topo.is_dirty() {
                if let Some(node) = ctx.mutr.doc.get_node(nid) {
                    ctx.topo.on_create(ext_id, node);
                } else {
                    ctx.topo.mark_dirty();
                }
            }
            Some(0)
        }
        BIN_OP_SET_ATTR => {
            let ext_id = reader.read_u32()?;
            let name = reader.read_str()?;
            let value = reader.read_str()?;
            let Some(nid) = ctx.node_handles.resolve(ext_id) else {
                return Some(0);
            };
            if ctx.mutr.doc.get_node(nid).is_none() {
                return Some(0);
            }
            let qname = attr_name_for_key(&*ctx.mutr.doc, nid, name);
            ctx.mutr.set_attribute(nid, qname, value);
            if !ctx.topo.is_dirty() {
                if let Some(node) = ctx.mutr.doc.get_node(nid) {
                    ctx.topo.on_refresh_flags(ext_id, node);
                } else {
                    ctx.topo.mark_dirty();
                }
            }
            Some(BATCH_FLAG_MUTATED)
        }
        BIN_OP_REMOVE_ATTR => {
            let ext_id = reader.read_u32()?;
            let name = reader.read_str()?;
            let Some(nid) = ctx.node_handles.resolve(ext_id) else {
                return Some(0);
            };
            if ctx.mutr.doc.get_node(nid).is_none() {
                return Some(0);
            }
            let qname = attr_name_for_key(&*ctx.mutr.doc, nid, name);
            ctx.mutr.clear_attribute(nid, qname);
            if !ctx.topo.is_dirty() {
                if let Some(node) = ctx.mutr.doc.get_node(nid) {
                    ctx.topo.on_refresh_flags(ext_id, node);
                } else {
                    ctx.topo.mark_dirty();
                }
            }
            Some(BATCH_FLAG_MUTATED)
        }
        BIN_OP_SET_NODE_TEXT => {
            let ext_id = reader.read_u32()?;
            let text = reader.read_str()?;
            let Some(nid) = ctx.node_handles.resolve(ext_id) else {
                return Some(0);
            };
            let is_text = matches!(
                ctx.mutr.doc.get_node(nid).map(|n| &n.data),
                Some(NodeData::Text(_))
            );
            if is_text {
                ctx.mutr.set_node_text(nid, text);
                return Some(BATCH_FLAG_MUTATED);
            }
            ctx.topo.mark_dirty();
            Some(apply_binary_set_text_content(ctx, nid, text))
        }
        BIN_OP_SET_TEXT_CONTENT => {
            let ext_id = reader.read_u32()?;
            let text = reader.read_str()?;
            let Some(nid) = ctx.node_handles.resolve(ext_id) else {
                return Some(0);
            };
            ctx.topo.mark_dirty();
            Some(apply_binary_set_text_content(ctx, nid, text))
        }
        BIN_OP_APPEND_CHILD => {
            let parent_ext = reader.read_u32()?;
            let child_ext = reader.read_u32()?;
            Some(apply_binary_append(ctx, parent_ext, child_ext))
        }
        BIN_OP_INSERT_BEFORE => {
            let parent_ext = reader.read_u32()?;
            let child_ext = reader.read_u32()?;
            let ref_ext = reader.read_u32()?;
            Some(apply_binary_insert_before(
                ctx, parent_ext, child_ext, ref_ext,
            ))
        }
        BIN_OP_REMOVE_NODE => {
            let ext_id = reader.read_u32()?;
            let Some(nid) = ctx.node_handles.resolve(ext_id) else {
                return Some(0);
            };
            if ctx.mutr.doc.get_node(nid).is_none() {
                return Some(0);
            }
            ctx.mutr.remove_node(nid);
            ctx.topo.on_remove(ext_id);
            Some(BATCH_FLAG_MUTATED)
        }
        BIN_OP_REPLACE_CHILD => {
            let new_ext = reader.read_u32()?;
            let old_ext = reader.read_u32()?;
            let (Some(new_nid), Some(old_nid)) = (
                ctx.node_handles.resolve(new_ext),
                ctx.node_handles.resolve(old_ext),
            ) else {
                return Some(0);
            };
            if ctx.mutr.doc.get_node(new_nid).is_none() || ctx.mutr.doc.get_node(old_nid).is_none()
            {
                return Some(0);
            }
            ctx.mutr.replace_node_with(old_nid, &[new_nid]);
            if !ctx.topo.is_dirty()
                && !ctx
                    .topo
                    .note_insert_dirty_if_select(&*ctx.mutr.doc, new_nid)
            {
                ctx.topo.on_replace(new_ext, old_ext);
            }
            Some(BATCH_FLAG_MUTATED)
        }
        BIN_OP_SET_CHECKBOX_CHECKED => {
            let ext_id = reader.read_u32()?;
            let checked = reader.read_u8()? != 0;
            let Some(nid) = ctx.node_handles.resolve(ext_id) else {
                return Some(0);
            };
            if crate::dom::input::set_checkbox_checked_on_doc(ctx.mutr.doc, nid, checked) {
                Some(BATCH_FLAG_MUTATED)
            } else {
                Some(0)
            }
        }
        BIN_OP_MARK_WRAPPED_BATCH => {
            let count = reader.read_u32()? as usize;
            let remaining = reader.bytes.len().saturating_sub(reader.pos);
            if count.checked_mul(4).is_none_or(|bytes| bytes > remaining) {
                return None;
            }
            for _ in 0..count {
                let ext_id = reader.read_u32()?;
                ctx.node_handles.mark_wrapped(ext_id);
            }
            Some(0)
        }
        _ => None,
    }
}

impl DomHandle {
    // Dropping an element's children for its text reports none of the nodes, so a template among
    // them leaves its entry behind; drop the entries whose template or content no longer exists.
    fn forget_dropped_templates(&self, doc: &blitz_dom::BaseDocument) {
        let mut template_contents = self.template_contents.borrow_mut();
        if !template_contents.is_empty() {
            template_contents.retain(|&template, &mut contents| {
                doc.get_node(template).is_some() && doc.get_node(contents).is_some()
            });
        }
    }
}

#[cfg(test)]
mod binary_batch_tests {
    use super::*;

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    #[test]
    fn apply_binary_ops_reports_borrow_busy_and_decode_error() {
        let dom = DomHandle::new(
            "<!doctype html><html><body><div id=\"box\"></div></body></html>",
            "https://example.test/",
        );
        let box_id = dom.query_selector("#box").unwrap() as u32;
        let mut valid = Vec::new();
        valid.push(BIN_OP_SET_ATTR);
        valid.extend_from_slice(&box_id.to_le_bytes());
        push_str(&mut valid, "data-k");
        push_str(&mut valid, "v");

        // Holding an active borrow returns BATCH_FLAG_BORROW_BUSY without mutating.
        let held = dom.doc.borrow();
        let busy_flags = dom.apply_binary_ops(&valid);
        drop(held);
        assert_eq!(busy_flags, BATCH_FLAG_BORROW_BUSY);
        assert_eq!(dom.query_selector("[data-k='v']").unwrap(), -1);

        // Retrying after the borrow drops applies the batch normally.
        let ok_flags = dom.apply_binary_ops(&valid);
        assert_eq!(ok_flags, BATCH_FLAG_MUTATED);
        assert_eq!(dom.query_selector("[data-k='v']").unwrap(), box_id as i32);

        // Unknown opcode and truncated op both set BATCH_FLAG_DECODE_ERROR.
        assert_ne!(dom.apply_binary_ops(&[255]) & BATCH_FLAG_DECODE_ERROR, 0);
        assert_ne!(
            dom.apply_binary_ops(&[BIN_OP_SET_ATTR, 1, 2]) & BATCH_FLAG_DECODE_ERROR,
            0
        );
    }

    #[test]
    fn binary_set_text_content_drops_unwrapped_children_and_records_removed_ids() {
        let dom = DomHandle::new(
            "<!doctype html><html><body><div id=\"box\"><span id=\"kept\">a</span><span id=\"gone\">b</span></div></body></html>",
            "https://example.test/",
        );
        let box_id = dom.query_selector("#box").unwrap() as u32;
        let kept = dom.query_selector("#kept").unwrap() as u32;
        let gone = dom.query_selector("#gone").unwrap() as u32;

        // Mark only #kept as having a live JS wrapper; #gone is seeded but unwrapped.
        let mut buf = Vec::new();
        buf.push(BIN_OP_MARK_WRAPPED_BATCH);
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&kept.to_le_bytes());
        buf.push(BIN_OP_SET_TEXT_CONTENT);
        buf.extend_from_slice(&box_id.to_le_bytes());
        push_str(&mut buf, "new");
        let flags = dom.apply_binary_ops(&buf);
        assert_eq!(flags, BATCH_FLAG_MUTATED | BATCH_FLAG_REMOVED_ID);
        // #kept stays detached for its live wrapper; #gone is retired and freed.
        assert!(dom.resolve_node_id(kept).is_some());
        assert!(dom.resolve_node_id(gone).is_none());
        let mut removed = dom.take_removed_ids();
        removed.sort();
        assert_eq!(removed, vec!["gone".to_string(), "kept".to_string()]);
        assert!(dom.take_removed_ids().is_empty());
        assert_eq!(dom.text_content(box_id), "new");
    }

    #[test]
    fn binary_set_checkbox_checked_under_shadow_root_does_not_panic() {
        let dom = DomHandle::new(
            "<!doctype html><html><body><div id=\"host\"></div></body></html>",
            "https://example.test/",
        );
        let host = dom.query_selector("#host").unwrap() as u32;
        let sr = dom.attach_shadow(host, "open") as u32;
        let radio = dom.create_element("input");
        assert!(dom.set_attribute(radio, "type", "radio"));
        assert!(dom.append_child_node(sr, radio));

        let mut buf = Vec::new();
        buf.push(BIN_OP_SET_CHECKBOX_CHECKED);
        buf.extend_from_slice(&radio.to_le_bytes());
        buf.push(1);
        assert_eq!(dom.apply_binary_ops(&buf), BATCH_FLAG_MUTATED);
    }
}
