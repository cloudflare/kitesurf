// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host DOM, media, and font metric traits plus a standalone TestDom for tests and fuzzers.

use crate::atom::{AtomId, AtomTable};

/// Flat arena node index.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(pub u32);

impl NodeId {
    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

/// Element XML/HTML namespace tag.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum NamespaceId {
    #[default]
    Html = 0,
    Svg = 1,
    MathMl = 2,
    Other = 3,
}

/// Bitset of interactive and structural element pseudo-class states.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ElementState(pub u32);

impl ElementState {
    pub const EMPTY: Self = Self(0);
    pub const HOVER: Self = Self(1 << 0);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_WITHIN: Self = Self(1 << 3);
    pub const FOCUS_VISIBLE: Self = Self(1 << 4);
    pub const CHECKED: Self = Self(1 << 5);
    pub const INDETERMINATE: Self = Self(1 << 6);
    pub const DISABLED: Self = Self(1 << 7);
    pub const ENABLED: Self = Self(1 << 8);
    pub const REQUIRED: Self = Self(1 << 9);
    pub const OPTIONAL: Self = Self(1 << 10);
    pub const READ_ONLY: Self = Self(1 << 11);
    pub const READ_WRITE: Self = Self(1 << 12);
    pub const VALID: Self = Self(1 << 13);
    pub const INVALID: Self = Self(1 << 14);
    pub const USER_VALID: Self = Self(1 << 15);
    pub const USER_INVALID: Self = Self(1 << 16);
    pub const IN_RANGE: Self = Self(1 << 17);
    pub const OUT_OF_RANGE: Self = Self(1 << 18);
    pub const LINK: Self = Self(1 << 19);
    pub const VISITED: Self = Self(1 << 20);
    pub const TARGET: Self = Self(1 << 21);
    pub const DEFAULT: Self = Self(1 << 22);
    pub const DEFINED: Self = Self(1 << 23);
    pub const FULLSCREEN: Self = Self(1 << 24);
    pub const MODAL: Self = Self(1 << 25);
    pub const POPOVER_OPEN: Self = Self(1 << 26);
    pub const OPEN: Self = Self(1 << 27);
    pub const PLACEHOLDER_SHOWN: Self = Self(1 << 28);
    pub const AUTOFILL: Self = Self(1 << 29);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Active media device category for @media evaluation.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MediaType {
    #[default]
    Screen = 0,
    Print = 1,
}

/// Static-generic media environment provided by the host.
pub trait MediaEnv {
    fn viewport_width(&self) -> f32;
    fn viewport_height(&self) -> f32;
    fn device_pixel_ratio(&self) -> f32 {
        1.0
    }
    fn media_type(&self) -> MediaType {
        MediaType::Screen
    }
    fn prefers_dark_color_scheme(&self) -> bool {
        false
    }
    fn prefers_reduced_motion(&self) -> bool {
        false
    }
}

/// Static-generic font metric hook for font-relative length units.
pub trait FontMetrics {
    fn root_font_size(&self) -> f32 {
        16.0
    }
    fn ch_ratio(&self) -> f32 {
        0.5
    }
    fn ex_ratio(&self) -> f32 {
        0.5
    }
    fn ic_ratio(&self) -> f32 {
        1.0
    }
    fn cap_ratio(&self) -> f32 {
        0.7
    }
}

/// Default media environment (1280x720 screen, 1x DPR).
#[derive(Clone, Copy, Debug)]
pub struct DefaultMediaEnv {
    pub width: f32,
    pub height: f32,
    pub dpr: f32,
    pub media_type: MediaType,
    pub dark: bool,
    pub reduced_motion: bool,
}

impl Default for DefaultMediaEnv {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 720.0,
            dpr: 1.0,
            media_type: MediaType::Screen,
            dark: false,
            reduced_motion: false,
        }
    }
}

impl MediaEnv for DefaultMediaEnv {
    fn viewport_width(&self) -> f32 {
        self.width
    }
    fn viewport_height(&self) -> f32 {
        self.height
    }
    fn device_pixel_ratio(&self) -> f32 {
        self.dpr
    }
    fn media_type(&self) -> MediaType {
        self.media_type
    }
    fn prefers_dark_color_scheme(&self) -> bool {
        self.dark
    }
    fn prefers_reduced_motion(&self) -> bool {
        self.reduced_motion
    }
}

/// Default fallback font metrics when no font engine is wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultFontMetrics;

impl FontMetrics for DefaultFontMetrics {}

/// Read-only static-generic DOM interface consumed by selector matching and cascade.
pub trait DomView {
    fn node_count(&self) -> usize;
    fn root(&self) -> NodeId;
    fn parent(&self, node: NodeId) -> Option<NodeId>;
    fn first_child(&self, node: NodeId) -> Option<NodeId>;
    fn last_child(&self, node: NodeId) -> Option<NodeId>;
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn next_sibling(&self, node: NodeId) -> Option<NodeId>;

    /// Fast-path flag: when false, parent() equals flat_parent().
    fn has_shadow_roots(&self) -> bool {
        false
    }
    fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        self.parent(node)
    }
    fn shadow_host(&self, _node: NodeId) -> Option<NodeId> {
        None
    }
    fn assigned_slot(&self, _node: NodeId) -> Option<NodeId> {
        None
    }
    /// Content-box size from the last layout; None before layout counts as 0 x 0.
    fn container_size(&self, _node: NodeId) -> Option<(f32, f32)> {
        None
    }

    fn is_element(&self, node: NodeId) -> bool;
    fn is_text(&self, node: NodeId) -> bool;
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool;
    fn tag_name(&self, node: NodeId) -> Option<&str>;
    fn tag_atom(&self, node: NodeId) -> Option<AtomId>;
    fn namespace(&self, node: NodeId) -> NamespaceId;
    fn id_str(&self, node: NodeId) -> Option<&str>;
    fn id_atom(&self, node: NodeId) -> Option<AtomId>;
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool;
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str));
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str>;
    fn has_attr(&self, node: NodeId, name: &str) -> bool {
        self.attr_value(node, name).is_some()
    }
    fn has_any_attr_matching(&self, _node: NodeId, _pred: impl FnMut(&str) -> bool) -> bool {
        true
    }
    /// Invoke `visit` for every attribute name on `node`. Returns `false` if unsupported.
    fn for_each_attr_name(&self, _node: NodeId, _visit: impl FnMut(&str)) -> bool {
        false
    }
    fn element_state(&self, node: NodeId) -> ElementState;
    fn inline_style(&self, node: NodeId) -> Option<&str>;
    fn is_html_document(&self) -> bool {
        true
    }
    fn is_quirks_mode(&self) -> bool {
        false
    }
    fn lang_value(&self, node: NodeId) -> Option<&str> {
        self.attr_value(node, "lang")
    }
    fn has_part(&self, _node: NodeId, _part: &str) -> bool {
        false
    }

    /// Compact element fingerprint for O(1) style-sharing rejection.
    fn element_fingerprint(&self, node: NodeId) -> u64 {
        let tag = self.tag_atom(node).map_or(0, AtomId::as_u32) as u64;
        let st = self.element_state(node).0 as u64;
        let has_id = u64::from(self.id_str(node).is_some());
        let has_inline = u64::from(self.inline_style(node).is_some());
        let mut h = (tag << 34) | (has_id << 33) | (has_inline << 32) | st;
        self.for_each_class(node, &mut |class| {
            for byte in class.bytes() {
                h ^= u64::from(byte);
                h = h.wrapping_mul(0x100_0000_01b3);
            }
            h ^= 0xff;
            h = h.wrapping_mul(0x100_0000_01b3);
        });
        h
    }
}

/// Minimal standalone arena DOM used by unit tests and fuzz targets.
#[derive(Clone, Debug)]
pub struct TestDom {
    pub atoms: AtomTable,
    nodes: Vec<TestNode>,
    container_sizes: Vec<(NodeId, f32, f32)>,
    pub quirks_mode: bool,
}

#[derive(Clone, Debug)]
struct TestNode {
    parent: Option<NodeId>,
    first_child: Option<NodeId>,
    last_child: Option<NodeId>,
    prev_sibling: Option<NodeId>,
    next_sibling: Option<NodeId>,
    kind: TestNodeKind,
}

#[derive(Clone, Debug)]
enum TestNodeKind {
    Document,
    Text(String),
    Element {
        tag: String,
        tag_atom: AtomId,
        ns: NamespaceId,
        id: Option<(String, AtomId)>,
        classes: Vec<String>,
        attrs: Vec<(String, String)>,
        state: ElementState,
        inline_style: Option<String>,
        parts: Vec<String>,
    },
}

impl Default for TestDom {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDom {
    pub fn new() -> Self {
        let root = TestNode {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            kind: TestNodeKind::Document,
        };
        Self {
            atoms: AtomTable::new(),
            nodes: vec![root],
            container_sizes: Vec::new(),
            quirks_mode: false,
        }
    }

    pub fn create_element(&mut self, tag: &str) -> NodeId {
        let lower = tag.to_ascii_lowercase();
        let tag_atom = self.atoms.intern(&lower);
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(TestNode {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            kind: TestNodeKind::Element {
                tag: lower,
                tag_atom,
                ns: NamespaceId::Html,
                id: None,
                classes: Vec::new(),
                attrs: Vec::new(),
                state: ElementState::EMPTY,
                inline_style: None,
                parts: Vec::new(),
            },
        });
        id
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(TestNode {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            kind: TestNodeKind::Text(text.to_owned()),
        });
        id
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        let prev_last = self.nodes[parent.as_usize()].last_child;
        self.nodes[child.as_usize()].parent = Some(parent);
        self.nodes[child.as_usize()].prev_sibling = prev_last;
        self.nodes[child.as_usize()].next_sibling = None;
        if let Some(last) = prev_last {
            self.nodes[last.as_usize()].next_sibling = Some(child);
        } else {
            self.nodes[parent.as_usize()].first_child = Some(child);
        }
        self.nodes[parent.as_usize()].last_child = Some(child);
    }

    pub fn set_attr(&mut self, node: NodeId, name: &str, value: &str) {
        let key = name.to_ascii_lowercase();
        let id_atom = if key == "id" {
            Some(self.atoms.intern(value))
        } else {
            None
        };
        let Some(TestNodeKind::Element {
            id,
            classes,
            attrs,
            inline_style,
            parts,
            ..
        }) = self.nodes.get_mut(node.as_usize()).map(|n| &mut n.kind)
        else {
            return;
        };
        if key == "id" {
            *id = id_atom.map(|a| (value.to_owned(), a));
        } else if key == "class" {
            *classes = value.split_ascii_whitespace().map(str::to_owned).collect();
        } else if key == "style" {
            *inline_style = Some(value.to_owned());
        } else if key == "part" {
            *parts = value.split_ascii_whitespace().map(str::to_owned).collect();
        }
        if let Some(existing) = attrs.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = value.to_owned();
        } else {
            attrs.push((key, value.to_owned()));
        }
    }

    pub fn set_container_size(&mut self, node: NodeId, size: (f32, f32)) {
        self.container_sizes.retain(|(id, _, _)| *id != node);
        self.container_sizes.push((node, size.0, size.1));
    }

    pub fn set_state(&mut self, node: NodeId, state: ElementState) {
        if let Some(TestNodeKind::Element { state: slot, .. }) =
            self.nodes.get_mut(node.as_usize()).map(|n| &mut n.kind)
        {
            *slot = state;
        }
    }

    pub fn set_namespace(&mut self, node: NodeId, ns: NamespaceId) {
        if let Some(TestNodeKind::Element { ns: slot, .. }) =
            self.nodes.get_mut(node.as_usize()).map(|n| &mut n.kind)
        {
            *slot = ns;
        }
    }
}

impl DomView for TestDom {
    fn node_count(&self) -> usize {
        self.nodes.len()
    }
    fn root(&self) -> NodeId {
        NodeId(0)
    }
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.nodes.get(node.as_usize()).and_then(|n| n.parent)
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.nodes.get(node.as_usize()).and_then(|n| n.first_child)
    }
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.nodes.get(node.as_usize()).and_then(|n| n.last_child)
    }
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.nodes.get(node.as_usize()).and_then(|n| n.prev_sibling)
    }
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.nodes.get(node.as_usize()).and_then(|n| n.next_sibling)
    }
    fn is_element(&self, node: NodeId) -> bool {
        matches!(
            self.nodes.get(node.as_usize()).map(|n| &n.kind),
            Some(TestNodeKind::Element { .. })
        )
    }
    fn is_text(&self, node: NodeId) -> bool {
        matches!(
            self.nodes.get(node.as_usize()).map(|n| &n.kind),
            Some(TestNodeKind::Text(_))
        )
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        let mut child = self.first_child(node);
        while let Some(c) = child {
            match &self.nodes[c.as_usize()].kind {
                TestNodeKind::Element { .. } => return false,
                TestNodeKind::Text(t) if !t.is_empty() => return false,
                _ => {}
            }
            child = self.next_sibling(c);
        }
        true
    }
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element { tag, .. }) => Some(tag.as_str()),
            _ => None,
        }
    }
    fn tag_atom(&self, node: NodeId) -> Option<AtomId> {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element { tag_atom, .. }) => Some(*tag_atom),
            _ => None,
        }
    }
    fn namespace(&self, node: NodeId) -> NamespaceId {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element { ns, .. }) => *ns,
            _ => NamespaceId::Html,
        }
    }
    fn id_str(&self, node: NodeId) -> Option<&str> {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element {
                id: Some((s, _)), ..
            }) => Some(s.as_str()),
            _ => None,
        }
    }
    fn id_atom(&self, node: NodeId) -> Option<AtomId> {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element {
                id: Some((_, a)), ..
            }) => Some(*a),
            _ => None,
        }
    }
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool {
        let Some(TestNodeKind::Element { classes, .. }) =
            self.nodes.get(node.as_usize()).map(|n| &n.kind)
        else {
            return false;
        };
        if ascii_case_insensitive {
            classes.iter().any(|c| c.eq_ignore_ascii_case(class_name))
        } else {
            classes.iter().any(|c| c == class_name)
        }
    }
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        if let Some(TestNodeKind::Element { classes, .. }) =
            self.nodes.get(node.as_usize()).map(|n| &n.kind)
        {
            for c in classes {
                f(c.as_str());
            }
        }
    }
    fn has_any_attr_matching(&self, node: NodeId, mut pred: impl FnMut(&str) -> bool) -> bool {
        let Some(TestNodeKind::Element { attrs, .. }) =
            self.nodes.get(node.as_usize()).map(|n| &n.kind)
        else {
            return false;
        };
        attrs.iter().any(|(name, _)| pred(name))
    }
    fn for_each_attr_name(&self, node: NodeId, mut visit: impl FnMut(&str)) -> bool {
        if let Some(TestNodeKind::Element { attrs, .. }) =
            self.nodes.get(node.as_usize()).map(|n| &n.kind)
        {
            for (name, _) in attrs {
                visit(name.as_str());
            }
        }
        true
    }
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        let Some(TestNodeKind::Element { attrs, .. }) =
            self.nodes.get(node.as_usize()).map(|n| &n.kind)
        else {
            return None;
        };
        attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn element_state(&self, node: NodeId) -> ElementState {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element { state, .. }) => *state,
            _ => ElementState::EMPTY,
        }
    }
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element { inline_style, .. }) => inline_style.as_deref(),
            _ => None,
        }
    }
    fn container_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.container_sizes
            .iter()
            .rev()
            .find(|(id, _, _)| *id == node)
            .map(|&(_, width, height)| (width, height))
    }
    fn is_quirks_mode(&self) -> bool {
        self.quirks_mode
    }
    fn has_part(&self, node: NodeId, part: &str) -> bool {
        match self.nodes.get(node.as_usize()).map(|n| &n.kind) {
            Some(TestNodeKind::Element { parts, .. }) => parts.iter().any(|p| p == part),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_fingerprint_hashes_classes() {
        let mut dom = TestDom::new();
        let a = dom.create_element("span");
        dom.set_attr(a, "class", "n");
        let b = dom.create_element("span");
        dom.set_attr(b, "class", "p");
        let c = dom.create_element("span");
        dom.set_attr(c, "class", "n");
        let d = dom.create_element("span");
        dom.set_attr(d, "class", "a bc");
        let e = dom.create_element("span");
        dom.set_attr(e, "class", "ab c");
        let fa = dom.element_fingerprint(a);
        assert_ne!(fa, dom.element_fingerprint(b));
        assert_eq!(fa, dom.element_fingerprint(c));
        assert_ne!(dom.element_fingerprint(d), dom.element_fingerprint(e));
    }
}
