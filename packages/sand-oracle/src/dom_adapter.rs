// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use sand::atom::AtomTable;
use sand::conditional::eval_media_query_list;
use sand::dom::{DomView, ElementState, MediaEnv, NamespaceId, NodeId};
use sand::limits::StyleLimits;
use stylo_dom::ElementState as StyloState;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId as WaveNodeId, TreeLinks, Viewport};

pub struct WaveDomAdapter<'a> {
    doc: &'a Document,
    nodes: Vec<WaveNodeId>,
    wave_to_sand: Vec<u32>,
    atoms: AtomTable,
    author_sheets: Vec<String>,
}

impl<'a> WaveDomAdapter<'a> {
    pub fn new(doc: &'a Document) -> Self {
        let root = doc.root();
        let mut nodes = vec![root];
        nodes.extend(
            doc.iter_nodes()
                .map(|(node, _)| node)
                .filter(|n| *n != root),
        );
        let slots = nodes
            .iter()
            .map(|n| n.index() as usize)
            .max()
            .map_or(0, |max| max + 1);
        let mut wave_to_sand = vec![u32::MAX; slots];
        let mut atoms = AtomTable::new();
        for (position, &wave_node) in nodes.iter().enumerate() {
            wave_to_sand[wave_node.index() as usize] = position as u32;
            let Some(el) = doc.element(wave_node) else {
                continue;
            };
            atoms.intern(&el.local_name);
            if let Some(id) = el.id_str(doc.attr_pool(), doc.strings()) {
                atoms.intern(id);
            }
        }
        let author_sheets = collect_author_stylesheets(doc);
        Self {
            doc,
            nodes,
            wave_to_sand,
            atoms,
            author_sheets,
        }
    }

    pub fn nodes(&self) -> &[WaveNodeId] {
        &self.nodes
    }

    pub fn sand_id(&self, node: WaveNodeId) -> Option<NodeId> {
        let position = *self.wave_to_sand.get(node.index() as usize)?;
        if position == u32::MAX {
            return None;
        }
        let id = NodeId(position);
        (self.wave_id(id) == Some(node)).then_some(id)
    }

    pub fn author_stylesheets(&self) -> &[String] {
        &self.author_sheets
    }

    fn wave_id(&self, node: NodeId) -> Option<WaveNodeId> {
        self.nodes.get(node.as_usize()).copied()
    }

    fn element(&self, node: NodeId) -> Option<&'a ElementData> {
        let wave = self.wave_id(node)?;
        self.doc.element(wave)
    }

    fn links(&self, node: NodeId) -> Option<&'a TreeLinks> {
        let wave = self.wave_id(node)?;
        self.doc.links(wave)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WaveMediaEnv {
    pub width: f32,
    pub height: f32,
    pub dpr: f32,
}

impl WaveMediaEnv {
    pub fn from_viewport(viewport: Viewport) -> Self {
        Self {
            width: viewport.width,
            height: viewport.height,
            dpr: viewport.hidpi_scale,
        }
    }
}

impl MediaEnv for WaveMediaEnv {
    fn viewport_width(&self) -> f32 {
        self.width
    }
    fn viewport_height(&self) -> f32 {
        self.height
    }
    fn device_pixel_ratio(&self) -> f32 {
        self.dpr
    }
}

pub fn collect_author_stylesheets(doc: &Document) -> Vec<String> {
    let media = WaveMediaEnv::from_viewport(doc.viewport());
    let limits = StyleLimits::default();
    let mut out = Vec::new();
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if is_style_element(doc, node)
            && doc.containing_shadow_root_id(node).is_none()
            && style_media_matches(doc, node, &media, &limits)
        {
            out.push(wave_dom::flat_tree::text_content(doc, node));
        }
        let mut children = doc.children(node);
        children.reverse();
        stack.extend(children);
    }
    out
}

fn style_media_matches(
    doc: &Document,
    node: WaveNodeId,
    media: &WaveMediaEnv,
    limits: &StyleLimits,
) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    match element_attr(doc, el, "media") {
        Some(query) if !query.trim().is_empty() => eval_media_query_list(query, media, limits),
        _ => true,
    }
}

fn element_attr<'a>(doc: &'a Document, el: &ElementData, name: &str) -> Option<&'a str> {
    el.attrs(doc.attr_pool()).iter().find_map(|attr| {
        let local: &str = &attr.local;
        if attr.ns != wave_dom::NamespaceId::None || !local.eq_ignore_ascii_case(name) {
            return None;
        }
        Some(doc.strings().get(attr.value))
    })
}

fn is_style_element(doc: &Document, node: WaveNodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let name: &str = &el.local_name;
    el.ns.is_html() && name == "style"
}

fn map_namespace(ns: wave_dom::NamespaceId) -> NamespaceId {
    match ns {
        wave_dom::NamespaceId::Html => NamespaceId::Html,
        wave_dom::NamespaceId::Svg => NamespaceId::Svg,
        wave_dom::NamespaceId::MathMl => NamespaceId::MathMl,
        _ => NamespaceId::Other,
    }
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

macro_rules! state_map {
    ($s:expr, $($a:ident => $b:ident),* $(,)?) => {{
        let mut out = ElementState::EMPTY;
        $(if $s.contains(StyloState::$a) { out = out.union(ElementState::$b); })*
        out
    }};
}

fn map_state(state: StyloState) -> ElementState {
    state_map!(state,
        HOVER => HOVER, ACTIVE => ACTIVE, FOCUS => FOCUS, FOCUS_WITHIN => FOCUS_WITHIN,
        FOCUSRING => FOCUS_VISIBLE, CHECKED => CHECKED, INDETERMINATE => INDETERMINATE,
        DISABLED => DISABLED, ENABLED => ENABLED, REQUIRED => REQUIRED, OPTIONAL_ => OPTIONAL,
        READONLY => READ_ONLY, READWRITE => READ_WRITE, VALID => VALID, INVALID => INVALID,
        USER_VALID => USER_VALID, USER_INVALID => USER_INVALID, INRANGE => IN_RANGE,
        OUTOFRANGE => OUT_OF_RANGE, UNVISITED => LINK, VISITED => VISITED, URLTARGET => TARGET,
        DEFAULT => DEFAULT, DEFINED => DEFINED, FULLSCREEN => FULLSCREEN, MODAL => MODAL,
        POPOVER_OPEN => POPOVER_OPEN, OPEN => OPEN, PLACEHOLDER_SHOWN => PLACEHOLDER_SHOWN,
        AUTOFILL => AUTOFILL,
    )
}

impl<'a> DomView for WaveDomAdapter<'a> {
    fn node_count(&self) -> usize {
        self.nodes.len()
    }
    fn root(&self) -> NodeId {
        NodeId(0)
    }
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.links(node)?.parent?)
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.links(node)?.first_child()?)
    }
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.doc.last_child(self.wave_id(node)?)?)
    }
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.doc.prev_sibling(self.wave_id(node)?)?)
    }
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.links(node)?.next_sibling?)
    }
    fn has_shadow_roots(&self) -> bool {
        self.doc.has_shadow_roots()
    }
    fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        if !self.doc.has_shadow_roots() {
            return self.parent(node);
        }
        let wave = self.wave_id(node)?;
        self.sand_id(wave_dom::flat_tree::flat_parent(self.doc, wave)?)
    }
    fn is_element(&self, node: NodeId) -> bool {
        self.wave_id(node).is_some_and(|w| self.doc.is_element(w))
    }
    fn is_text(&self, node: NodeId) -> bool {
        self.wave_id(node).is_some_and(|w| self.doc.is_text_node(w))
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        let Some(wave) = self.wave_id(node) else {
            return true;
        };
        for child in self.doc.children(wave) {
            if self.doc.is_element(child) {
                return false;
            }
            if self.doc.is_text_node(child)
                && self.doc.text(child).is_some_and(|text| !text.is_empty())
            {
                return false;
            }
        }
        true
    }
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        let el = self.element(node)?;
        let name: &str = &el.local_name;
        Some(name)
    }
    fn tag_atom(&self, node: NodeId) -> Option<sand::AtomId> {
        self.atoms.get(self.tag_name(node)?)
    }
    fn namespace(&self, node: NodeId) -> NamespaceId {
        self.element(node)
            .map_or(NamespaceId::Html, |el| map_namespace(el.ns))
    }
    fn id_str(&self, node: NodeId) -> Option<&str> {
        let el = self.element(node)?;
        el.id_str(self.doc.attr_pool(), self.doc.strings())
    }
    fn id_atom(&self, node: NodeId) -> Option<sand::AtomId> {
        self.atoms.get(self.id_str(node)?)
    }
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        el.classes(self.doc.attr_pool()).iter().any(|class| {
            let name: &str = &class.0;
            name == class_name || (ascii_case_insensitive && name.eq_ignore_ascii_case(class_name))
        })
    }
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        let Some(el) = self.element(node) else {
            return;
        };
        for class in el.classes(self.doc.attr_pool()) {
            let name: &str = &class.0;
            f(name);
        }
    }
    fn has_any_attr_matching(&self, node: NodeId, mut pred: impl FnMut(&str) -> bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        el.attrs(self.doc.attr_pool()).iter().any(|attr| {
            let local: &str = &attr.local;
            pred(local)
        })
    }
    fn for_each_attr_name(&self, node: NodeId, mut visit: impl FnMut(&str)) -> bool {
        let Some(el) = self.element(node) else {
            return true;
        };
        for attr in el.attrs(self.doc.attr_pool()) {
            let local: &str = &attr.local;
            visit(local);
        }
        true
    }
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        element_attr(self.doc, self.element(node)?, name)
    }
    fn element_state(&self, node: NodeId) -> ElementState {
        let state = self
            .element(node)
            .map_or_else(StyloState::empty, |el| el.state());
        map_state(state)
    }
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        self.attr_value(node, "style")
    }
    fn is_quirks_mode(&self) -> bool {
        self.doc.is_quirks_mode()
    }
    fn element_fingerprint(&self, node: NodeId) -> u64 {
        let Some(el) = self.element(node) else {
            return 0;
        };
        let pool = self.doc.attr_pool();
        let name: &str = &el.local_name;
        let mut hash = fnv1a(FNV_OFFSET_BASIS, name.as_bytes());
        for class in el.classes(pool) {
            let class_name: &str = &class.0;
            hash = fnv1a(hash, class_name.as_bytes());
            hash = fnv1a(hash, &[0xff]);
        }
        let state = map_state(el.state()).0 as u64;
        let has_id = u64::from(el.id_str(pool, self.doc.strings()).is_some());
        let has_inline = u64::from(element_attr(self.doc, el, "style").is_some());
        (hash << 34) | (has_id << 33) | (has_inline << 32) | state
    }
}
