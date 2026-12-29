// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use sand::atom::AtomTable;
use sand::conditional::eval_media_query_list;
use sand::dom::{DomView, ElementState, MediaEnv, NamespaceId, NodeId};
use sand::limits::StyleLimits;
use stylo_dom::ElementState as StyloState;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId as WaveNodeId, NodeKind, TreeLinks, Viewport};

/// Sand node positions fit in the low 24 bits of a packed wave-to-sand slot.
const SAND_POSITION_MASK: u32 = 0x00FF_FFFF;

pub struct WaveDomAdapter<'a> {
    doc: &'a Document,
    nodes: Vec<WaveNodeId>,
    wave_to_sand: Vec<u32>,
    elements: Vec<Option<&'a ElementData>>,
    tree_links: Vec<Option<&'a TreeLinks>>,
    states: Vec<ElementState>,
    inline_styles: Vec<Option<&'a str>>,
    atoms: AtomTable,
    author_sheets: Vec<String>,
    container_size: (f32, f32),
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
        let mut wave_to_sand = vec![0u32; slots];
        let mut elements = Vec::with_capacity(nodes.len());
        let mut tree_links = Vec::with_capacity(nodes.len());
        let mut states = Vec::with_capacity(nodes.len());
        let mut inline_styles = Vec::with_capacity(nodes.len());
        let mut atoms = AtomTable::new();
        for (position, &wave_node) in nodes.iter().enumerate() {
            let generation = u32::from(wave_node.generation()) << 24;
            wave_to_sand[wave_node.index() as usize] = generation | position as u32;
            let element = doc.element(wave_node);
            elements.push(element);
            tree_links.push(doc.links(wave_node));
            states.push(element.map_or(ElementState::EMPTY, |el| map_state(el.state())));
            inline_styles.push(element.and_then(|el| element_attr(doc, el, "style")));
            let Some(el) = element else {
                continue;
            };
            atoms.intern(doc.attr_pool().tag_name(el));
            if let Some(id) = el.id_str(doc.attr_pool(), doc.strings()) {
                atoms.intern(id);
            }
        }
        let author_sheets = collect_author_stylesheets(doc);
        Self {
            doc,
            nodes,
            wave_to_sand,
            elements,
            tree_links,
            states,
            inline_styles,
            atoms,
            author_sheets,
            // The oracle resolves before layout, where Stylo sees 0 x 0.
            container_size: (0.0, 0.0),
        }
    }

    /// Gives every size container the same content box.
    pub fn with_container_size(mut self, size: (f32, f32)) -> Self {
        self.container_size = size;
        self
    }

    #[inline]
    pub fn nodes(&self) -> &[WaveNodeId] {
        &self.nodes
    }

    #[inline]
    pub fn sand_id(&self, node: WaveNodeId) -> Option<NodeId> {
        let entry = *self.wave_to_sand.get(node.index() as usize)?;
        if entry == 0 || (entry >> 24) != u32::from(node.generation()) {
            return None;
        }
        Some(NodeId(entry & SAND_POSITION_MASK))
    }

    #[inline]
    pub fn author_stylesheets(&self) -> &[String] {
        &self.author_sheets
    }

    #[inline]
    fn wave_id(&self, node: NodeId) -> Option<WaveNodeId> {
        self.nodes.get(node.as_usize()).copied()
    }

    #[inline]
    fn element(&self, node: NodeId) -> Option<&'a ElementData> {
        *self.elements.get(node.as_usize())?
    }

    #[inline]
    fn links(&self, node: NodeId) -> Option<&'a TreeLinks> {
        *self.tree_links.get(node.as_usize())?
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

#[inline]
fn element_attr<'a>(doc: &'a Document, el: &ElementData, name: &str) -> Option<&'a str> {
    let pool = doc.attr_pool();
    pool.attrs(el).iter().find_map(|attr| {
        let local: &str = pool.names.name(attr.name);
        if attr.name.ns() != wave_dom::NamespaceId::None || !local.eq_ignore_ascii_case(name) {
            return None;
        }
        Some(doc.strings().get(attr.value))
    })
}

fn is_style_element(doc: &Document, node: WaveNodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let name: &str = doc.attr_pool().tag_name(el);
    el.ns().is_html() && name == "style"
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
    #[inline]
    fn node_count(&self) -> usize {
        self.nodes.len()
    }
    #[inline]
    fn root(&self) -> NodeId {
        NodeId(0)
    }
    #[inline]
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.links(node)?.parent?)
    }
    #[inline]
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.links(node)?.first_child()?)
    }
    #[inline]
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.doc.last_child(self.wave_id(node)?)?)
    }
    #[inline]
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.doc.prev_sibling(self.wave_id(node)?)?)
    }
    #[inline]
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.sand_id(self.links(node)?.next_sibling?)
    }
    #[inline]
    fn has_shadow_roots(&self) -> bool {
        self.doc.has_shadow_roots()
    }
    #[inline]
    fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        if !self.doc.has_shadow_roots() {
            return self.parent(node);
        }
        let wave = self.wave_id(node)?;
        self.sand_id(wave_dom::flat_tree::flat_parent(self.doc, wave)?)
    }
    #[inline]
    fn is_element(&self, node: NodeId) -> bool {
        self.element(node).is_some()
    }
    #[inline]
    fn is_text(&self, node: NodeId) -> bool {
        self.links(node)
            .is_some_and(|links| links.kind == NodeKind::Text)
    }
    fn text(&self, node: NodeId) -> Option<&str> {
        self.doc.text(self.wave_id(node)?)
    }
    #[inline]
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            let links = self.doc.links(id);
            if links.is_some_and(|l| l.kind == NodeKind::Element) && self.doc.element(id).is_some()
            {
                return false;
            }
            if links.is_some_and(|l| l.kind == NodeKind::Text)
                && self.doc.text(id).is_some_and(|text| !text.is_empty())
            {
                return false;
            }
            child = links.and_then(|l| l.next_sibling);
        }
        true
    }
    #[inline]
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        let el = self.element(node)?;
        let name: &str = self.doc.attr_pool().tag_name(el);
        Some(name)
    }
    #[inline]
    fn tag_atom(&self, node: NodeId) -> Option<sand::AtomId> {
        self.atoms.get(self.tag_name(node)?)
    }
    #[inline]
    fn namespace(&self, node: NodeId) -> NamespaceId {
        self.element(node)
            .map_or(NamespaceId::Html, |el| map_namespace(el.ns()))
    }
    #[inline]
    fn id_str(&self, node: NodeId) -> Option<&str> {
        let el = self.element(node)?;
        el.id_str(self.doc.attr_pool(), self.doc.strings())
    }
    #[inline]
    fn id_atom(&self, node: NodeId) -> Option<sand::AtomId> {
        self.atoms.get(self.id_str(node)?)
    }
    #[inline]
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        el.classes(self.doc.attr_pool()).iter().any(|class| {
            let name: &str = &class.0;
            name == class_name || (ascii_case_insensitive && name.eq_ignore_ascii_case(class_name))
        })
    }
    #[inline]
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        let Some(el) = self.element(node) else {
            return;
        };
        for class in el.classes(self.doc.attr_pool()) {
            let name: &str = &class.0;
            f(name);
        }
    }
    #[inline]
    fn has_any_attr_matching(&self, node: NodeId, mut pred: impl FnMut(&str) -> bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        let pool = self.doc.attr_pool();
        pool.attrs(el).iter().any(|attr| {
            let local: &str = pool.names.name(attr.name);
            pred(local)
        })
    }
    #[inline]
    fn for_each_attr_name(&self, node: NodeId, mut visit: impl FnMut(&str)) -> bool {
        let Some(el) = self.element(node) else {
            return true;
        };
        let pool = self.doc.attr_pool();
        for attr in pool.attrs(el) {
            let local: &str = pool.names.name(attr.name);
            visit(local);
        }
        true
    }
    #[inline]
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        if name.eq_ignore_ascii_case("style") {
            return self.inline_style(node);
        }
        element_attr(self.doc, self.element(node)?, name)
    }
    #[inline]
    fn element_state(&self, node: NodeId) -> ElementState {
        self.states
            .get(node.as_usize())
            .copied()
            .unwrap_or_default()
    }
    #[inline]
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        *self.inline_styles.get(node.as_usize())?
    }
    fn container_size(&self, _node: NodeId) -> Option<(f32, f32)> {
        Some(self.container_size)
    }
    #[inline]
    fn is_quirks_mode(&self) -> bool {
        self.doc.is_quirks_mode()
    }
    #[inline]
    fn element_fingerprint(&self, node: NodeId) -> u64 {
        let Some(el) = self.element(node) else {
            return 0;
        };
        let pool = self.doc.attr_pool();
        let name: &str = pool.tag_name(el);
        let mut hash = fnv1a(FNV_OFFSET_BASIS, name.as_bytes());
        for class in el.classes(pool) {
            let class_name: &str = &class.0;
            hash = fnv1a(hash, class_name.as_bytes());
            hash = fnv1a(hash, &[0xff]);
        }
        let state = self.element_state(node).0 as u64;
        let has_id = u64::from(el.id_str(pool, self.doc.strings()).is_some());
        let has_inline = u64::from(self.inline_style(node).is_some());
        (hash << 34) | (has_id << 33) | (has_inline << 32) | state
    }
}
