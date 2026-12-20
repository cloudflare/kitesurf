// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS box tree construction from the DOM flat tree.

use style::selector_parser::PseudoElement;
use wave_dom::element::{ElementData, FormControlState, ReplacedData};
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::{Document, NodeId, NodeKind};
use markup5ever::LocalName;
use rustc_hash::FxHashMap;

use crate::box_tree::{
    is_inline_level_box, BoxKind, BoxMetadata, BoxNode, BoxTree, StyleId,
    BOX_FLAG_INLINE_DOM_DIRECT,
};
use crate::style_extract::{
    extract_box_style, BoxStyle, DisplayMode, FloatSide, ListStyleType, PositionKind,
};
use crate::BoxId;

const MAX_TABLE_SPAN: i64 = 1000;
const TEXT_INPUT_SIZE: (f32, f32) = (153.0, 21.0);
const CHECKBOX_SIZE: (f32, f32) = (13.0, 13.0);
const RANGE_SIZE: (f32, f32) = (129.0, 16.0);
const TEXTAREA_SIZE: (f32, f32) = (153.0, 36.0);
const SELECT_SIZE: (f32, f32) = (120.0, 21.0);
const BUTTON_SIZE: (f32, f32) = (60.0, 21.0);
const MAX_BOX_DEPTH: usize = 256;

/// Build a CSS box tree for `doc`, applying CSS anonymous box fixups.
pub fn build_box_tree(doc: &Document) -> BoxTree {
    let mut tree = BoxTree::new();
    let root_style = tree.push_style(BoxStyle {
        display: DisplayMode::Block,
        ..BoxStyle::default()
    });
    let mut builder = Builder {
        doc,
        tree,
        display_override_cache: FxHashMap::default(),
        anonymous_style_cache: FxHashMap::default(),
        default_display_cache: FxHashMap::default(),
        depth: 0,
        child_stack: Vec::new(),
    };
    let root_kind = BoxKind::AnonymousBlock;
    let mark = builder.child_stack.len();
    builder.build_children(doc.root(), root_style, root_kind);
    builder.normalize_children(root_kind, mark, root_style);
    let root = builder
        .tree
        .alloc_box(BoxNode::new(root_kind, None, root_style));
    let end = builder.child_stack.len();
    for i in mark..end {
        let child = builder.child_stack[i];
        builder.tree.append_child(root, child);
    }
    builder.child_stack.truncate(mark);
    builder.tree.set_root(root);
    builder.tree
}

struct Builder<'a> {
    doc: &'a Document,
    tree: BoxTree,
    display_override_cache: FxHashMap<(StyleId, DisplayMode), StyleId>,
    anonymous_style_cache: FxHashMap<(StyleId, DisplayMode), StyleId>,
    default_display_cache: FxHashMap<DisplayMode, StyleId>,
    depth: usize,
    child_stack: Vec<BoxId>,
}

impl Builder<'_> {
    fn text_style_for(&mut self, base: StyleId) -> StyleId {
        let s = self.tree.style_by_id(base);
        if s.display == DisplayMode::Inline
            && s.position == PositionKind::Static
            && s.float == FloatSide::None
        {
            return base;
        }
        if let Some(&cached) = self
            .display_override_cache
            .get(&(base, DisplayMode::Inline))
        {
            return cached;
        }
        let mut cloned = s.clone();
        cloned.display = DisplayMode::Inline;
        cloned.position = PositionKind::Static;
        cloned.float = FloatSide::None;
        let id = self.tree.push_style(cloned);
        self.display_override_cache
            .insert((base, DisplayMode::Inline), id);
        id
    }

    fn build_node(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        if self.depth >= MAX_BOX_DEPTH {
            return;
        }
        let Some(node_kind) = self.doc.links(node).map(|links| links.kind) else {
            return;
        };
        self.depth += 1;
        match node_kind {
            NodeKind::Element => self.build_element(node, kind),
            NodeKind::Text => self.build_text(node, style, kind),
            NodeKind::Document | NodeKind::ShadowRoot => self.build_children(node, style, kind),
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
        }
        self.depth -= 1;
    }

    fn build_children(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        let doc = self.doc;
        for_each_flat_child(doc, node, |child| {
            self.build_node(child, style, kind);
        });
    }

    fn build_text(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        let Some(text) = self.doc.text(node) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let skip_whitespace = matches!(
            kind,
            BoxKind::Table
                | BoxKind::TableRowGroup
                | BoxKind::TableHeaderGroup
                | BoxKind::TableFooterGroup
                | BoxKind::TableRow
                | BoxKind::Flex
                | BoxKind::Grid
        );
        if skip_whitespace
            && text
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
        {
            return;
        }
        let text_style = self.text_style_for(style);
        let id = self
            .tree
            .alloc_box(BoxNode::new(BoxKind::Text, Some(node), text_style));
        self.child_stack.push(id);
    }

    fn build_element(&mut self, node: NodeId, parent_kind: BoxKind) {
        let Some(el) = self.doc.element(node) else {
            return;
        };
        let style = self.element_style(node, el);
        let display = self.tree.style_by_id(style).display;
        if display == DisplayMode::None {
            return;
        }
        if display == DisplayMode::Contents {
            self.build_children(node, style, parent_kind);
            return;
        }
        let Some(kind) = box_kind_for_element(el, display) else {
            return;
        };
        let extra_idx = self.element_meta_idx(node, el, kind);
        let needs_full = display == DisplayMode::ListItem || self.has_generated_pseudo(node);
        if is_direct_inline_host(kind) && !needs_full && self.is_pure_inline_dom_subtree(node, 0) {
            let mut box_node = BoxNode::new(kind, Some(node), style);
            box_node.extra_idx = extra_idx;
            box_node.flags = BOX_FLAG_INLINE_DOM_DIRECT;
            let box_id = self.tree.alloc_box(box_node);
            self.child_stack.push(box_id);
            return;
        }
        let mark = self.child_stack.len();
        self.push_pseudo(node, PseudoElement::Before);
        if display == DisplayMode::ListItem {
            self.push_list_marker(node, style);
        }
        self.build_children(node, style, kind);
        self.push_pseudo(node, PseudoElement::After);
        if kind == BoxKind::Inline && self.has_block_child(mark) {
            return;
        }
        self.normalize_children(kind, mark, style);
        let mut box_node = BoxNode::new(kind, Some(node), style);
        box_node.extra_idx = extra_idx;
        let box_id = self.tree.alloc_box(box_node);
        let end = self.child_stack.len();
        for i in mark..end {
            let child = self.child_stack[i];
            self.tree.append_child(box_id, child);
        }
        self.child_stack.truncate(mark);
        self.child_stack.push(box_id);
    }

    /// Return `true` when every flat-tree descendant under `node` is pure in-flow text
    /// or a non-replaced, non-OOF `display: inline` element, so layout can read the DOM
    /// directly without materializing throwaway inline/text `BoxNode`s.
    fn is_pure_inline_dom_subtree(&mut self, node: NodeId, depth: usize) -> bool {
        if depth > 24 {
            return false;
        }
        let mut ok = true;
        let mut saw_content = false;
        let doc = self.doc;
        for_each_flat_child(doc, node, |child| {
            if !ok {
                return;
            }
            let Some(links) = doc.links(child) else {
                return;
            };
            match links.kind {
                NodeKind::Text => {
                    if doc.text(child).is_some_and(|t| !t.is_empty()) {
                        saw_content = true;
                    }
                }
                NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
                NodeKind::Element => {
                    let Some(el) = doc.element(child) else {
                        ok = false;
                        return;
                    };
                    if is_replaced_tag(el) || &*el.local_name == "br" {
                        ok = false;
                        return;
                    }
                    if self.has_generated_pseudo(child) {
                        ok = false;
                        return;
                    }
                    if doc.with_computed_style(child, |_| ()).is_none() {
                        ok = false;
                        return;
                    }
                    let sid = self.element_style(child, el);
                    let st = self.tree.style_by_id(sid);
                    if st.display == DisplayMode::None {
                        return;
                    }
                    if st.display != DisplayMode::Inline
                        || st.position != PositionKind::Static
                        || st.float != FloatSide::None
                    {
                        ok = false;
                        return;
                    }
                    saw_content = true;
                    if !self.is_pure_inline_dom_subtree(child, depth + 1) {
                        ok = false;
                    }
                }
                NodeKind::Document | NodeKind::ShadowRoot => {
                    ok = false;
                }
            }
        });
        ok && (depth > 0 || saw_content)
    }

    fn element_meta_idx(&mut self, node: NodeId, el: &ElementData, kind: BoxKind) -> u32 {
        if kind != BoxKind::TableCell && kind != BoxKind::Replaced {
            return crate::box_tree::NO_EXTRA;
        }
        let mut meta = BoxMetadata {
            col_span: 1,
            row_span: 1,
            ..BoxMetadata::default()
        };
        if kind == BoxKind::TableCell {
            meta.col_span = parse_table_span(self.doc, node, "colspan");
            meta.row_span = parse_table_span(self.doc, node, "rowspan");
        } else {
            populate_replaced_metadata(self.doc, node, el, &mut meta);
        }
        self.tree.push_meta(meta)
    }

    fn element_style(&mut self, node: NodeId, el: &ElementData) -> StyleId {
        if let Some(id) = self.doc.with_computed_style(node, |computed| {
            let key = computed as *const _ as usize;
            if let Some(id) = self.tree.style_id_for_computed(key) {
                return id;
            }
            let id = self.tree.push_style(extract_box_style(computed));
            self.tree.cache_computed_style(key, id);
            id
        }) {
            return id;
        }
        let display = default_display_for_element(el);
        if let Some(&id) = self.default_display_cache.get(&display) {
            return id;
        }
        let id = self.tree.push_style(BoxStyle {
            display,
            ..BoxStyle::default()
        });
        self.default_display_cache.insert(display, id);
        id
    }

    fn normalize_children(&mut self, kind: BoxKind, mark: usize, style: StyleId) {
        if self.child_stack.len() == mark {
            return;
        }
        match kind {
            BoxKind::Table
            | BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup => self.fixup_table_children(mark, style, kind),
            BoxKind::TableRow => self.fixup_row_children(mark, style),
            _ => self.wrap_orphan_table_children(mark, style),
        }
        if is_block_container(kind) {
            self.wrap_mixed_children(mark, style);
        }
    }

    fn fixup_table_children(&mut self, mark: usize, style: StyleId, container: BoxKind) {
        let mut i = mark;
        while i < self.child_stack.len() {
            let child = self.child_stack[i];
            let replacement = match self.box_kind(child) {
                Some(BoxKind::TableRow) if container != BoxKind::Table => child,
                Some(
                    BoxKind::TableRowGroup
                    | BoxKind::TableHeaderGroup
                    | BoxKind::TableFooterGroup
                    | BoxKind::TableCaption,
                ) if container == BoxKind::Table => child,
                Some(BoxKind::TableColumn | BoxKind::TableColumnGroup)
                    if matches!(container, BoxKind::Table | BoxKind::TableColumnGroup) =>
                {
                    child
                }
                Some(BoxKind::TableCell) => self.wrap_box(child, BoxKind::TableRow, style),
                _ => self.wrap_cell_in_row(child, style),
            };
            self.child_stack[i] = replacement;
            i += 1;
        }
    }

    fn fixup_row_children(&mut self, mark: usize, style: StyleId) {
        let mut i = mark;
        while i < self.child_stack.len() {
            let child = self.child_stack[i];
            if !matches!(self.box_kind(child), Some(BoxKind::TableCell)) {
                self.child_stack[i] = self.wrap_box(child, BoxKind::TableCell, style);
            }
            i += 1;
        }
    }

    fn wrap_orphan_table_children(&mut self, mark: usize, style: StyleId) {
        let mut i = mark;
        while i < self.child_stack.len() {
            let child = self.child_stack[i];
            if self.is_orphan_table_internal(child) {
                let table = self.alloc_anonymous(BoxKind::Table, style);
                let content = if matches!(self.box_kind(child), Some(BoxKind::TableCell)) {
                    let row = self.alloc_anonymous(BoxKind::TableRow, style);
                    self.tree.append_child(row, child);
                    row
                } else {
                    child
                };
                self.tree.append_child(table, content);
                self.child_stack[i] = self.wrap_box(table, BoxKind::AnonymousTableWrapper, style);
            }
            i += 1;
        }
    }

    fn is_orphan_table_internal(&self, id: BoxId) -> bool {
        matches!(
            self.box_kind(id),
            Some(
                BoxKind::TableRowGroup
                    | BoxKind::TableHeaderGroup
                    | BoxKind::TableFooterGroup
                    | BoxKind::TableRow
                    | BoxKind::TableCell
                    | BoxKind::TableCaption
            )
        )
    }

    fn wrap_mixed_children(&mut self, mark: usize, style: StyleId) {
        let mut has_block = false;
        let mut has_inline = false;
        for i in mark..self.child_stack.len() {
            if self.is_inline_level_box(self.child_stack[i]) {
                has_inline = true;
            } else {
                has_block = true;
            }
            if has_block && has_inline {
                break;
            }
        }
        if !(has_block && has_inline) {
            return;
        }
        let end = self.child_stack.len();
        let mut read = mark;
        let mut write = mark;
        while read < end {
            let child = self.child_stack[read];
            if !self.is_inline_level_box(child) {
                self.child_stack[write] = child;
                write += 1;
                read += 1;
                continue;
            }
            let wrapper = self.alloc_anonymous(BoxKind::AnonymousBlock, style);
            while read < end && self.is_inline_level_box(self.child_stack[read]) {
                let inline_child = self.child_stack[read];
                self.tree.append_child(wrapper, inline_child);
                read += 1;
            }
            self.child_stack[write] = wrapper;
            write += 1;
        }
        self.child_stack.truncate(write);
    }

    fn is_inline_level_box(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        let display = self.tree.style_by_id(node.style_id).display;
        is_inline_level_box(node.kind, display)
    }

    fn has_block_child(&self, mark: usize) -> bool {
        self.child_stack[mark..]
            .iter()
            .any(|&child| !self.is_inline_level_box(child))
    }

    fn has_generated_pseudo(&self, node: NodeId) -> bool {
        let Some(el) = self.doc.element(node) else {
            return false;
        };
        let data = el.stylo_data.borrow();
        let pseudos = &data.styles.pseudos;
        pseudos.get(&PseudoElement::Before).is_some()
            || pseudos.get(&PseudoElement::After).is_some()
    }

    fn pseudo_style(&self, node: NodeId, pseudo: PseudoElement) -> Option<BoxStyle> {
        let el = self.doc.element(node)?;
        let data = el.stylo_data.borrow();
        let style = data.styles.pseudos.get(&pseudo)?;
        Some(extract_box_style(style))
    }

    fn push_pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        let Some(style) = self.pseudo_style(node, pseudo) else {
            return;
        };
        if style.display == DisplayMode::None {
            return;
        }
        let Some(content) = style.content_text.clone() else {
            return;
        };
        let Some(kind) = BoxKind::from_display(style.display) else {
            return;
        };
        let style_id = self.tree.push_style(style);
        let pseudo_box = self.tree.alloc_box(BoxNode::new(kind, None, style_id));
        if !content.is_empty() {
            let text_style = self.text_style_for(style_id);
            let text = self.tree.alloc_synthetic_text(content, text_style);
            self.tree.append_child(pseudo_box, text);
        }
        self.child_stack.push(pseudo_box);
    }

    fn push_list_marker(&mut self, node: NodeId, style: StyleId) {
        let list_style = self.tree.style_by_id(style).list_style_type;
        if list_style == ListStyleType::None {
            return;
        }
        let Some(text) = self.list_marker_text(node, list_style) else {
            return;
        };
        let text_style = self.text_style_for(style);
        let marker = self.tree.alloc_synthetic_text(text, text_style);
        self.child_stack.push(marker);
    }

    fn list_marker_text(&self, node: NodeId, list_style: ListStyleType) -> Option<String> {
        let marker = match list_style {
            ListStyleType::None => return None,
            ListStyleType::Disc => "\u{2022} ".to_string(),
            ListStyleType::Circle => "\u{25E6} ".to_string(),
            ListStyleType::Square => "\u{25AA} ".to_string(),
            _ => format!("{}. ", self.list_item_ordinal(node)),
        };
        Some(marker)
    }

    fn list_item_ordinal(&self, node: NodeId) -> i32 {
        let mut ordinal = 1i32;
        let mut current = self.doc.prev_sibling(node);
        while let Some(sibling) = current {
            if self
                .doc
                .element(sibling)
                .is_some_and(|el| &*el.local_name == "li")
            {
                ordinal = ordinal.saturating_add(1);
            }
            current = self.doc.prev_sibling(sibling);
        }
        ordinal
    }

    fn box_kind(&self, id: BoxId) -> Option<BoxKind> {
        self.tree.get(id).map(|node| node.kind)
    }

    fn wrap_cell_in_row(&mut self, child: BoxId, style: StyleId) -> BoxId {
        let cell = self.wrap_box(child, BoxKind::TableCell, style);
        self.wrap_box(cell, BoxKind::TableRow, style)
    }

    fn alloc_anonymous(&mut self, kind: BoxKind, base_style: StyleId) -> BoxId {
        let display = match kind {
            BoxKind::Table => DisplayMode::Table,
            BoxKind::TableRow => DisplayMode::TableRow,
            BoxKind::TableCell => DisplayMode::TableCell,
            _ => DisplayMode::Block,
        };
        let style_id = if let Some(&cached) = self.anonymous_style_cache.get(&(base_style, display))
        {
            cached
        } else {
            let style =
                BoxStyle::inherited_for_anonymous(self.tree.style_by_id(base_style), display);
            let id = self.tree.push_style(style);
            self.anonymous_style_cache.insert((base_style, display), id);
            id
        };
        self.tree.alloc_box(BoxNode::new(kind, None, style_id))
    }

    fn wrap_box(&mut self, child: BoxId, kind: BoxKind, base_style: StyleId) -> BoxId {
        let wrapper = self.alloc_anonymous(kind, base_style);
        self.tree.append_child(wrapper, child);
        wrapper
    }
}

fn is_direct_inline_host(kind: BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::Block | BoxKind::InlineBlock | BoxKind::TableCell | BoxKind::TableCaption
    )
}

fn is_block_container(kind: BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::InlineBlock | BoxKind::TableCell
    )
}

fn default_display_for_element(el: &ElementData) -> DisplayMode {
    let name: &str = &el.local_name;
    match name {
        "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "body" | "html" | "section"
        | "article" | "header" | "footer" | "main" | "nav" | "ul" | "ol" | "form"
        | "blockquote" | "pre" => DisplayMode::Block,
        "li" => DisplayMode::ListItem,
        "table" => DisplayMode::Table,
        "thead" => DisplayMode::TableHeaderGroup,
        "tbody" => DisplayMode::TableRowGroup,
        "tfoot" => DisplayMode::TableFooterGroup,
        "tr" => DisplayMode::TableRow,
        "td" | "th" => DisplayMode::TableCell,
        "col" => DisplayMode::TableColumn,
        "colgroup" => DisplayMode::TableColumnGroup,
        "caption" => DisplayMode::TableCaption,
        "style" | "script" | "head" | "meta" | "link" | "title" | "template" => DisplayMode::None,
        _ => DisplayMode::Inline,
    }
}

fn box_kind_for_element(el: &ElementData, display: DisplayMode) -> Option<BoxKind> {
    if is_replaced_tag(el) {
        return Some(BoxKind::Replaced);
    }
    BoxKind::from_display(display)
}

fn is_replaced_tag(el: &ElementData) -> bool {
    let name: &str = &el.local_name;
    matches!(
        name,
        "img" | "svg" | "canvas" | "iframe" | "input" | "textarea" | "select"
    )
}

fn populate_replaced_metadata(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    meta: &mut BoxMetadata,
) {
    match el.replaced() {
        Some(ReplacedData::Image(image)) => {
            set_u32_dimensions(meta, image.natural_width, image.natural_height)
        }
        Some(ReplacedData::Svg(snapshot)) => {
            meta.natural_width = snapshot.natural_width.or(meta.natural_width);
            meta.natural_height = snapshot.natural_height.or(meta.natural_height);
            meta.aspect_ratio = snapshot.aspect_ratio.or(meta.aspect_ratio);
        }
        Some(ReplacedData::Canvas { width, height, .. }) => {
            set_u32_dimensions(meta, *width, *height)
        }
        Some(ReplacedData::Iframe { width, height }) => set_u32_dimensions(meta, *width, *height),
        Some(ReplacedData::FormControl(state)) => {
            meta.is_form_control = true;
            let (width, height) = form_control_intrinsic(state);
            set_natural_dimensions(meta, width, height);
        }
        None => apply_default_form_control(doc, node, el, meta),
    }
    apply_dimension_attr(doc, node, "width", &mut meta.natural_width);
    apply_dimension_attr(doc, node, "height", &mut meta.natural_height);
    apply_svg_view_box(doc, node, el, meta);
    let ratio = meta.aspect_ratio.or_else(|| {
        let (width, height) = (meta.natural_width?, meta.natural_height?);
        (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
            .then_some(width / height)
    });
    meta.aspect_ratio = ratio;
}

fn apply_default_form_control(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    meta: &mut BoxMetadata,
) {
    let input_type = doc.attr(node, &LocalName::from("type")).unwrap_or("");
    let input_type = input_type.to_ascii_lowercase();
    if input_type == "hidden" {
        return;
    }
    let size = match (&*el.local_name, input_type.as_str()) {
        ("input", "checkbox" | "radio") => CHECKBOX_SIZE,
        ("input", "range") => RANGE_SIZE,
        ("input", "button" | "submit" | "reset") => BUTTON_SIZE,
        ("input", _) => TEXT_INPUT_SIZE,
        ("textarea", _) => TEXTAREA_SIZE,
        ("select", _) => SELECT_SIZE,
        ("button", _) => BUTTON_SIZE,
        _ => return,
    };
    meta.is_form_control = true;
    set_natural_dimensions(meta, size.0, size.1);
}

fn form_control_intrinsic(state: &FormControlState) -> (f32, f32) {
    match state {
        FormControlState::TextInput { .. } => TEXT_INPUT_SIZE,
        FormControlState::TextArea { .. } => TEXTAREA_SIZE,
        FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => CHECKBOX_SIZE,
        FormControlState::Range { .. } => RANGE_SIZE,
        FormControlState::Select { .. } => SELECT_SIZE,
        FormControlState::Button { .. } => BUTTON_SIZE,
    }
}

fn set_natural_dimensions(meta: &mut BoxMetadata, width: f32, height: f32) {
    let valid = |value: f32| value.is_finite() && value > 0.0;
    meta.natural_width = valid(width).then_some(width);
    meta.natural_height = valid(height).then_some(height);
    if valid(width) && valid(height) {
        meta.aspect_ratio = Some(width / height);
    }
}

fn set_u32_dimensions(meta: &mut BoxMetadata, width: u32, height: u32) {
    set_natural_dimensions(meta, width as f32, height as f32);
}

fn apply_dimension_attr(doc: &Document, node: NodeId, name: &str, target: &mut Option<f32>) {
    let attr = LocalName::from(name);
    let raw = doc.attr(node, &attr).unwrap_or("");
    let raw = raw.trim().trim_end_matches("px").trim_end_matches("PX");
    let parsed = raw.parse::<f32>().unwrap_or(0.0);
    *target = (parsed.is_finite() && parsed > 0.0)
        .then_some(parsed)
        .or(*target);
}

fn apply_svg_view_box(doc: &Document, node: NodeId, el: &ElementData, meta: &mut BoxMetadata) {
    if meta.aspect_ratio.is_some() || &*el.local_name != "svg" {
        return;
    }
    let raw = doc.attr(node, &LocalName::from("viewBox"));
    let raw = raw.or_else(|| doc.attr(node, &LocalName::from("viewbox")));
    let Some(raw) = raw else {
        return;
    };
    let parts = raw.split(|c: char| c.is_ascii_whitespace() || c == ',');
    let mut parts = parts.filter_map(|part| part.parse::<f32>().ok());
    let (Some(width), Some(height)) = (parts.nth(2), parts.next()) else {
        return;
    };
    if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
        meta.aspect_ratio = Some(width / height);
    }
}

fn inline_text_style_id(tree: &mut BoxTree, base_id: StyleId) -> StyleId {
    let base = tree.style_by_id(base_id);
    if base.display == DisplayMode::Inline
        && base.position == PositionKind::Static
        && base.float == FloatSide::None
    {
        return base_id;
    }
    let mut cloned = base.clone();
    cloned.display = DisplayMode::Inline;
    cloned.position = PositionKind::Static;
    cloned.float = FloatSide::None;
    tree.push_style(cloned)
}

/// Refresh styles of layout-dirty boxes in place for incremental layout.
pub fn sync_dirty_styles(tree: &mut BoxTree, doc: &Document) {
    let Some(root) = tree.root() else {
        return;
    };
    let mut updates: Vec<(BoxId, StyleId)> = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let node_id = node.node_id;
        let kind = node.kind;
        let parent_style = node.parent.and_then(|p| tree.get(p)).map(|p| p.style_id);
        let children: Vec<BoxId> = tree.children(id).collect();
        let mut descend = node_id.is_none();
        if let Some(nid) = node_id {
            let dirty = doc.is_layout_dirty(nid);
            let dirty_desc = doc.has_dirty_layout_descendants(nid);
            descend |= dirty || dirty_desc;
            if dirty && kind == BoxKind::Text {
                if let Some(base_id) = parent_style {
                    let sid = inline_text_style_id(tree, base_id);
                    updates.push((id, sid));
                }
            } else if dirty {
                let sid = doc.with_computed_style(nid, |computed| {
                    let key = computed as *const _ as usize;
                    if let Some(existing) = tree.style_id_for_computed(key) {
                        return existing;
                    }
                    let style = extract_box_style(computed);
                    let sid = tree.push_style(style);
                    tree.cache_computed_style(key, sid);
                    sid
                });
                if let Some(sid) = sid {
                    updates.push((id, sid));
                }
            }
        }
        if descend {
            stack.extend(children);
        }
    }
    for (id, sid) in updates {
        if let Some(node) = tree.get_mut(id) {
            node.style_id = sid;
        }
    }
}

fn parse_table_span(doc: &Document, node: NodeId, name: &str) -> u16 {
    let attr = LocalName::from(name);
    let raw = doc.attr(node, &attr);
    let parsed = raw.and_then(|raw| raw.trim().parse::<i64>().ok());
    let clamped = parsed.map_or(1, |value| value.clamp(1, MAX_TABLE_SPAN));
    u16::try_from(clamped).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wave_dom::Viewport;

    fn parse_doc(html: &str) -> Document {
        let base_url = Document::new().base_url().clone();
        Document::parse_html(html, base_url, Viewport::default())
    }

    fn parse_resolved(html: &str) -> Document {
        let mut doc = parse_doc(html);
        doc.resolve_styles();
        doc
    }

    fn find_by_id(doc: &Document, id: &str) -> NodeId {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("valid selector")
            .expect("element found")
    }

    fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
        let root = tree.root()?;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
                return Some(id);
            }
            stack.extend(tree.children(id));
        }
        None
    }

    fn box_for(tree: &BoxTree, doc: &Document, id: &str) -> BoxId {
        find_box(tree, find_by_id(doc, id)).expect("box for element")
    }

    fn meta_for(tree: &BoxTree, doc: &Document, id: &str) -> BoxMetadata {
        *tree.meta(box_for(tree, doc, id))
    }

    fn child_kinds(tree: &BoxTree, parent: BoxId) -> Vec<BoxKind> {
        tree.children(parent)
            .filter_map(|id| tree.get(id).map(|b| b.kind))
            .collect()
    }

    fn child_texts<'a>(tree: &'a BoxTree, doc: &'a Document, parent: BoxId) -> Vec<&'a str> {
        tree.children(parent)
            .filter_map(|id| tree.text(id, doc))
            .collect()
    }

    fn expect_child(tree: &BoxTree, parent: BoxId, kind: BoxKind) -> BoxId {
        tree.children(parent)
            .find(|&id| tree.get(id).is_some_and(|b| b.kind == kind))
            .expect("child")
    }

    #[test]
    fn mixed_block_and_inline_children_get_anonymous_block_wrappers() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\">\
             <p style=\"display:block\">block</p><span>inline</span>tail</div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        assert_eq!(tree.get(host).map(|b| b.kind), Some(BoxKind::Block));
        let kinds = child_kinds(&tree, host);
        assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
        let wrapper = tree.children(host).nth(1).expect("wrapper");
        let kinds = child_kinds(&tree, wrapper);
        assert_eq!(kinds, [BoxKind::Inline, BoxKind::Text]);
        assert_eq!(child_texts(&tree, &doc, wrapper), ["tail"]);
    }

    #[test]
    fn display_none_omits_subtree_and_contents_hoists_children() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\">\
             <span id=\"hidden\" style=\"display:none\"><b>gone</b></span>\
             <section id=\"contents\" style=\"display:contents\">\
             <em id=\"hoisted\" style=\"display:block\">hoisted</em></section>\
             <span id=\"kept\">kept</span></div>",
        );
        let tree = build_box_tree(&doc);
        assert!(find_box(&tree, find_by_id(&doc, "hidden")).is_none());
        assert!(find_box(&tree, find_by_id(&doc, "contents")).is_none());
        let host = box_for(&tree, &doc, "host");
        let hoisted = box_for(&tree, &doc, "hoisted");
        assert_eq!(tree.get(hoisted).and_then(|b| b.parent), Some(host));
        let kinds = child_kinds(&tree, host);
        assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
        let wrapper = tree.children(host).nth(1).expect("wrapper");
        assert_eq!(child_kinds(&tree, wrapper), [BoxKind::Inline]);
    }

    #[test]
    fn table_fixup_wraps_orphans_raw_text_and_skips_whitespace() {
        let mut doc = parse_doc(
            "<div id=\"host\" style=\"display:block\"></div>\
             <table><tr><td id=\"cell\" style=\"display:table-cell\" \
             colspan=\"2000\" rowspan=\"0\">x</td></tr></table>\
             <div style=\"display:block\">\
             <table id=\"table\" style=\"display:table\">\
             <tbody style=\"display:table-row-group\">\
             <tr id=\"row\" style=\"display:table-row\">\
             <td style=\"display:table-cell\">x</td></tr>\
             </tbody></table></div>",
        );
        let host = find_by_id(&doc, "host");
        let cell = find_by_id(&doc, "cell");
        doc.append_child(host, cell);
        let table_node = find_by_id(&doc, "table");
        let row_node = find_by_id(&doc, "row");
        let raw = doc.create_text("raw");
        let spaces = doc.create_text("   ");
        doc.append_child(table_node, raw);
        doc.append_child(row_node, spaces);
        doc.resolve_styles();

        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let wrapper = expect_child(&tree, host, BoxKind::AnonymousTableWrapper);
        let table = expect_child(&tree, wrapper, BoxKind::Table);
        let row = expect_child(&tree, table, BoxKind::TableRow);
        let cell_box = expect_child(&tree, row, BoxKind::TableCell);
        let meta = *tree.meta(cell_box);
        assert_eq!((meta.col_span, meta.row_span), (1000, 1));
        let table_box = box_for(&tree, &doc, "table");
        let kinds = child_kinds(&tree, table_box);
        assert_eq!(kinds, [BoxKind::TableRowGroup, BoxKind::TableRow]);
        let raw_row = expect_child(&tree, table_box, BoxKind::TableRow);
        let raw_cell = expect_child(&tree, raw_row, BoxKind::TableCell);
        assert_eq!(child_kinds(&tree, raw_cell), [BoxKind::Text]);
        assert_eq!(child_texts(&tree, &doc, raw_cell), ["raw"]);
        let group = expect_child(&tree, table_box, BoxKind::TableRowGroup);
        let row = expect_child(&tree, group, BoxKind::TableRow);
        assert_eq!(child_kinds(&tree, row), [BoxKind::TableCell]);
    }

    #[test]
    fn replaced_elements_populate_metadata() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\">\
             <img id=\"pic\" width=\"40\" height=\"20\">\
             <input id=\"txt\"><input id=\"box\" type=\"checkbox\">\
             <input id=\"range\" type=\"range\">\
             <svg id=\"icon\" viewBox=\"0 0 100 50\"></svg></div>",
        );
        let tree = build_box_tree(&doc);
        let pic = meta_for(&tree, &doc, "pic");
        assert_eq!(
            (pic.natural_width, pic.natural_height, pic.aspect_ratio),
            (Some(40.0), Some(20.0), Some(2.0))
        );
        assert!(!pic.is_form_control);
        let dims = |id| {
            let meta = meta_for(&tree, &doc, id);
            (meta.natural_width, meta.natural_height)
        };
        let txt = meta_for(&tree, &doc, "txt");
        assert!(txt.is_form_control);
        assert_eq!(dims("txt"), (Some(153.0), Some(21.0)));
        assert_eq!(dims("box"), (Some(13.0), Some(13.0)));
        assert_eq!(dims("range"), (Some(129.0), Some(16.0)));
        assert_eq!(meta_for(&tree, &doc, "icon").aspect_ratio, Some(2.0));
    }

    #[test]
    fn anonymous_wrapper_resets_non_inherited_properties() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block;padding:7px;margin:9px;width:150px;opacity:0.5;font-size:21px;line-height:1.5\">\
             <p style=\"display:block\">block</p><span>inline</span></div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let wrapper = expect_child(&tree, host, BoxKind::AnonymousBlock);
        let style = tree.style(wrapper).expect("wrapper style");
        assert_eq!(style.display, DisplayMode::Block);
        assert_eq!(style.width, crate::style_extract::LengthPctAuto::Auto);
        assert_eq!(
            style.margin,
            [crate::style_extract::LengthPctAuto::Px(0.0); 4]
        );
        assert_eq!(style.padding, [crate::style_extract::LengthPct::Px(0.0); 4]);
        assert_eq!(style.opacity, 1.0);
        assert_eq!(style.font_size, 21.0);
        assert_eq!(style.line_height, Some(31.5));
    }

    #[test]
    fn button_is_a_container_not_a_replaced_leaf() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><button id=\"btn\"><span style=\"display:block\">Click</span></button></div>",
        );
        let tree = build_box_tree(&doc);
        let button = box_for(&tree, &doc, "btn");
        let node = tree.get(button).expect("button box");
        assert_ne!(node.kind, BoxKind::Replaced);
        assert!(tree.children(button).next().is_some());
    }

    #[test]
    fn block_child_inside_inline_element_is_promoted() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><a id=\"link\">\
             <div id=\"inner\" style=\"display:block\">block</div></a>tail</div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let inner = box_for(&tree, &doc, "inner");
        assert_eq!(tree.get(inner).and_then(|b| b.parent), Some(host));
        let kinds = child_kinds(&tree, host);
        assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
        assert!(find_box(&tree, find_by_id(&doc, "link")).is_none());
    }

    #[test]
    fn hidden_input_is_skipped() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><input id=\"hidden\" type=\"hidden\"></div>",
        );
        let tree = build_box_tree(&doc);
        assert!(find_box(&tree, find_by_id(&doc, "hidden")).is_none());
    }

    #[test]
    fn list_items_get_markers() {
        let doc = parse_resolved("<ul><li id=\"first\">one</li><li id=\"second\">two</li></ul>");
        let tree = build_box_tree(&doc);
        let first = box_for(&tree, &doc, "first");
        assert!(child_texts(&tree, &doc, first)
            .iter()
            .any(|text| text.contains('\u{2022}')));
        let ordered = parse_resolved("<ol><li id=\"one\">one</li><li id=\"two\">two</li></ol>");
        let ordered_tree = build_box_tree(&ordered);
        let second = box_for(&ordered_tree, &ordered, "two");
        assert!(child_texts(&ordered_tree, &ordered, second)
            .iter()
            .any(|text| text.contains("2.")));
    }
}
