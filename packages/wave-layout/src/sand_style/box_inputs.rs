// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the style reads that box construction makes, over Sand styles.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use sand::cascade::{apply::ResolveEnv, rule_index::RuleIndex, DocumentStyles};
use sand::computed::bg_filters::BgImage;
use sand::computed::{
    BorderStyle, DisplayMode as SandDisplay, FloatSide as SandFloat,
    ListStyleType as SandListStyleType, PositionKind as SandPosition, StyleId, StylePool,
    Visibility as SandVisibility,
};
use sand::dom::{DomView, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::selectors::PseudoElement;
use wave_dom::{flat_tree::flat_parent, Document, NaturalSize, NodeId};

use super::box_style;
use crate::counters::CounterOp;
use crate::style_extract::{DisplayMode, ListStyleType};

pub fn display(pool: &StylePool, style: StyleId) -> DisplayMode {
    box_style(pool, style).display
}

pub fn element_display(pool: &StylePool, style: StyleId) -> (bool, bool) {
    let display = pool.get(style).display;
    let item = matches!(
        display.as_str(),
        "list-item" | "flow-root list-item" | "inline list-item" | "inline flow-root list-item"
    );
    (display == SandDisplay::None, item)
}

pub fn in_flow(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    box_.position == SandPosition::Static
        && box_.float == SandFloat::None
        && !content_visibility_auto(pool, style)
}

pub fn content_visibility_auto(pool: &StylePool, style: StyleId) -> bool {
    ext_keyword(pool, style, PropertyId::ContentVisibility) == Some("auto")
}

fn ext_keyword(pool: &StylePool, style: StyleId, prop: PropertyId) -> Option<&'static str> {
    match pool.ext_value(pool.get(style).ext, prop) {
        Some(ExtValue::Keyword(word)) => Some(*word),
        _ => None,
    }
}

fn counter_items(pool: &StylePool, style: StyleId, prop: PropertyId) -> Option<&[ExtValue]> {
    match pool.ext_value(pool.get(style).ext, prop) {
        Some(ExtValue::List { items, .. }) => Some(items),
        _ => None,
    }
}

pub fn has_counters(pool: &StylePool, style: StyleId) -> bool {
    [
        PropertyId::CounterReset,
        PropertyId::CounterIncrement,
        PropertyId::CounterSet,
    ]
    .into_iter()
    .any(|prop| counter_items(pool, style, prop).is_some())
}

pub fn counter_ops(pool: &StylePool, style: StyleId) -> Vec<CounterOp> {
    let mut ops = Vec::new();
    push_counter_ops(pool, style, PropertyId::CounterReset, &mut ops);
    push_counter_ops(pool, style, PropertyId::CounterIncrement, &mut ops);
    push_counter_ops(pool, style, PropertyId::CounterSet, &mut ops);
    ops
}

fn push_counter_ops(pool: &StylePool, style: StyleId, prop: PropertyId, ops: &mut Vec<CounterOp>) {
    let Some(items) = counter_items(pool, style, prop) else {
        return;
    };
    let mut index = 0usize;
    while index < items.len() {
        let (name, reversed) = match &items[index] {
            ExtValue::Ident(name) => (name.as_ref(), false),
            ExtValue::Func {
                name: "reversed",
                args,
            } => match args.as_ref() {
                ExtValue::Ident(name) => (name.as_ref(), true),
                _ => {
                    index += 1;
                    continue;
                }
            },
            _ => {
                index += 1;
                continue;
            }
        };
        index += 1;
        let value = match items.get(index) {
            Some(ExtValue::Integer(value)) => {
                index += 1;
                *value
            }
            _ if prop == PropertyId::CounterIncrement => 1,
            _ => 0,
        };
        let name = name.to_owned();
        let op = match prop {
            PropertyId::CounterReset => CounterOp::Reset {
                name,
                value,
                reversed,
            },
            PropertyId::CounterIncrement => CounterOp::Increment { name, delta: value },
            _ => CounterOp::Set { name, value },
        };
        ops.push(op);
    }
}

pub fn quotes(pool: &StylePool, style: StyleId) -> Vec<(String, String)> {
    let Some(ExtValue::List { items, .. }) =
        pool.ext_value(pool.get(style).ext, PropertyId::Quotes)
    else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for item in items.iter() {
        if let ExtValue::List { items: pair, .. } = item {
            if let [ExtValue::Str(open), ExtValue::Str(close)] = pair.as_ref() {
                pairs.push((open.to_string(), close.to_string()));
            }
        }
    }
    pairs
}

pub fn has_native_appearance(pool: &StylePool, style: StyleId) -> bool {
    !matches!(
        ext_keyword(pool, style, PropertyId::Appearance),
        None | Some("none")
    )
}

pub fn is_base_select_appearance(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        ext_keyword(pool, style, PropertyId::Appearance),
        Some("base" | "base-select")
    )
}

pub fn field_sizing_content(pool: &StylePool, style: StyleId) -> bool {
    ext_keyword(pool, style, PropertyId::FieldSizing) == Some("content")
}

pub fn unicode_bidi(pool: &StylePool, style: StyleId) -> &'static str {
    ext_keyword(pool, style, PropertyId::UnicodeBidi).unwrap_or("normal")
}

pub fn visibility_collapse(pool: &StylePool, style: StyleId) -> bool {
    pool.paint(pool.get(style).paint).visibility == SandVisibility::Collapse
}

#[derive(Clone, Copy)]
pub struct TableEdge {
    pub width: f32,
    pub style_rank: u8,
    pub hidden: bool,
}

pub fn table_edges(pool: &StylePool, style: StyleId) -> [TableEdge; 4] {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let mut edges = [TableEdge {
        width: 0.0,
        style_rank: 0,
        hidden: false,
    }; 4];
    for (edge, (&width, &kind)) in edges
        .iter_mut()
        .zip(box_.border_width.iter().zip(paint.border_style.iter()))
    {
        *edge = table_edge(width, kind);
    }
    edges
}

fn table_edge(width: f32, style: BorderStyle) -> TableEdge {
    use BorderStyle::*;
    let rank = match style {
        Hidden => {
            return TableEdge {
                width: 0.0,
                style_rank: 9,
                hidden: true,
            }
        }
        Double => 8,
        Solid => 7,
        Dashed => 6,
        Dotted => 5,
        Ridge => 4,
        Outset => 3,
        Groove => 2,
        Inset => 1,
        _ => 0,
    };
    let width = if rank == 0 { 0.0 } else { width.max(0.0) };
    TableEdge {
        width,
        style_rank: rank,
        hidden: false,
    }
}

pub fn marker_image_size(doc: &Document, pool: &StylePool, style: StyleId) -> Option<NaturalSize> {
    let b = pool.get(style);
    let Some(ExtValue::Image(img)) = pool.ext_value(b.ext, PropertyId::ListStyleImage) else {
        return None;
    };
    match img.as_ref() {
        BgImage::Url(url) => doc.marker_image_size(url),
        BgImage::None => None,
        _ => Some(NaturalSize::default()),
    }
}

pub fn list_style_type(pool: &StylePool, style: StyleId) -> (ListStyleType, Option<String>) {
    let rare = pool.rare_layout(pool.get(style).rare_layout);
    let name = if rare.list_style_name.is_empty() {
        match rare.list_style_type {
            SandListStyleType::None => None,
            other => Some(other.as_str().to_owned()),
        }
    } else {
        Some(pool.atom_text(rare.list_style_name).to_owned())
    };
    (box_style(pool, style).list_style_type(), name)
}

pub fn pseudo_style(
    styles: &DocumentStyles,
    node: NodeId,
    pseudo: PseudoElement,
) -> Option<StyleId> {
    styles.pseudo_style_for(node.index() as usize, pseudo)
}

pub fn has_generated_pseudo(styles: &DocumentStyles, node: NodeId) -> bool {
    pseudo_style(styles, node, PseudoElement::Before).is_some()
        || pseudo_style(styles, node, PseudoElement::After).is_some()
}

pub struct PseudoResolver<'a, D: DomView> {
    pub styles: &'a mut DocumentStyles,
    pub dom: &'a D,
    pub index: &'a RuleIndex,
    pub env: ResolveEnv<'a>,
    pub limits: &'a StyleLimits,
}

impl<D: DomView> PseudoResolver<'_, D> {
    pub fn probe(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<StyleId> {
        if let Some(style) = pseudo_style(self.styles, node, pseudo) {
            return Some(style);
        }
        let parent = self.styles.style_for(node.index() as usize);
        self.probe_with_parent(node, pseudo, parent)
    }

    pub fn probe_with_parent(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        parent: StyleId,
    ) -> Option<StyleId> {
        self.styles.pseudo_style_with_parent(
            self.dom,
            self.index,
            SandNodeId(node.index()),
            pseudo,
            parent,
            self.env,
            self.limits,
        )
    }

    pub fn first_line(&mut self, node: NodeId) -> Option<StyleId> {
        self.probe(node, PseudoElement::FirstLine)
    }

    pub fn first_letter(&mut self, node: NodeId) -> Option<StyleId> {
        self.probe(node, PseudoElement::FirstLetter)
    }

    pub fn reparented(
        &mut self,
        doc: &Document,
        origin: NodeId,
        target: Option<NodeId>,
        pseudo: StyleId,
        element: NodeId,
        cache: &mut FxHashMap<NodeId, StyleId>,
    ) -> Option<StyleId> {
        let mut pending: SmallVec<[NodeId; 8]> = SmallVec::new();
        let mut current = element;
        let mut style = loop {
            if current == origin || Some(current) == target {
                break pseudo;
            }
            if let Some(&known) = cache.get(&current) {
                break known;
            }
            pending.push(current);
            current = flat_parent(doc, current)?;
        };
        while let Some(node) = pending.pop() {
            style = self.styles.style_with_parent(
                self.dom,
                self.index,
                SandNodeId(node.index()),
                style,
                self.env,
                self.limits,
            );
            cache.insert(node, style);
        }
        Some(style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sand::cascade::{build_rule_index, resolve_env};
    use sand::dom::{DefaultFontMetrics, DefaultMediaEnv};
    use wave_dom::sand_dom::{styled_by_both, SandDom};
    use wave_dom::{Document, NodeId as WaveNodeId};

    fn find(doc: &Document, selector: &str) -> WaveNodeId {
        doc.query_selector(doc.root(), selector)
            .expect("selector")
            .expect("node")
    }

    fn test_env() -> ResolveEnv<'static> {
        resolve_env(&DefaultMediaEnv::default(), &DefaultFontMetrics)
    }
    #[test]
    fn display_flow_counters_match_stylo() {
        let declarations = [
            "",
            "display:inline-block;float:left",
            "display:list-item",
            "content-visibility:auto",
            "counter-reset:a 3;counter-increment:b;counter-set:c 2",
            "counter-reset:reversed(a) 5",
            "counter-reset:a 1 b 2",
        ];
        for decl in declarations {
            let html = format!("<div id='x' style='{decl}'></div>");
            let (doc, styles) = styled_by_both(&html);
            let node = find(&doc, "#x");
            let cv = doc.computed_style(node).expect("stylo");
            let id = styles.style_for(node.index() as usize);
            let pool = &styles.pool;
            let el = doc.element(node).expect("element");
            let expected = crate::box_builder::element_box_style(&doc, node, el, &cv);
            assert_eq!(display(pool, id), expected.display, "{decl}");
            let (is_none, is_item) = element_display(pool, id);
            let box_ = cv.get_box();
            assert_eq!(
                is_none,
                matches!(box_.display, style::values::computed::Display::None),
                "{decl}"
            );
            assert_eq!(is_item, box_.display.is_list_item(), "{decl}");
            let in_flow_stylo = box_.position == style::values::computed::PositionProperty::Static
                && box_.float == style::values::computed::Float::None
                && *cv.get_content_visibility() != style::values::computed::ContentVisibility::Auto;
            assert_eq!(in_flow(pool, id), in_flow_stylo, "{decl}");
            assert_eq!(
                content_visibility_auto(pool, id),
                *cv.get_content_visibility() == style::values::computed::ContentVisibility::Auto,
                "{decl}"
            );
            let counters = cv.get_counters();
            let has = !counters.counter_reset.is_empty()
                || !counters.counter_increment.is_empty()
                || !counters.counter_set.is_empty();
            assert_eq!(has_counters(pool, id), has, "{decl}");
            assert_eq!(
                counter_ops(pool, id),
                crate::box_builder::counter_ops_from_computed(&cv),
                "{decl}"
            );
        }
    }

    #[test]
    fn appearance_and_ui_match_stylo() {
        let declarations = [
            "",
            "quotes:'\u{ab}' '\u{bb}' '\u{2039}' '\u{203a}'",
            "quotes:none",
            "appearance:auto",
            "appearance:base-select",
            "field-sizing:content",
            "unicode-bidi:isolate",
            "unicode-bidi:bidi-override",
        ];
        for decl in declarations {
            let html = format!("<div id='x' style='{decl}'></div>");
            let (doc, styles) = styled_by_both(&html);
            let node = find(&doc, "#x");
            let cv = doc.computed_style(node).expect("stylo");
            let id = styles.style_for(node.index() as usize);
            let pool = &styles.pool;
            let expected_quotes: Vec<(String, String)> = match cv.get_quotes() {
                style::values::computed::Quotes::QuoteList(list) => list
                    .0
                    .iter()
                    .map(|pair| {
                        let open: &str = &pair.opening;
                        let close: &str = &pair.closing;
                        (open.to_owned(), close.to_owned())
                    })
                    .collect(),
                _ => Vec::new(),
            };
            assert_eq!(quotes(pool, id), expected_quotes, "{decl}");
            let appearance = cv.get_box().appearance;
            let native = appearance != style::values::computed::Appearance::None;
            assert_eq!(has_native_appearance(pool, id), native, "{decl}");
            let base = matches!(
                appearance,
                style::values::computed::Appearance::Base
                    | style::values::computed::Appearance::BaseSelect
            );
            assert_eq!(is_base_select_appearance(pool, id), base, "{decl}");
            assert_eq!(
                field_sizing_content(pool, id),
                cv.get_ui().field_sizing == style::values::computed::FieldSizing::Content,
                "{decl}"
            );
            let bidi = match *cv.get_unicode_bidi() {
                style::values::computed::UnicodeBidi::Embed => "embed",
                style::values::computed::UnicodeBidi::Isolate => "isolate",
                style::values::computed::UnicodeBidi::BidiOverride => "bidi-override",
                style::values::computed::UnicodeBidi::IsolateOverride => "isolate-override",
                style::values::computed::UnicodeBidi::Plaintext => "plaintext",
                _ => "normal",
            };
            assert_eq!(unicode_bidi(pool, id), bidi, "{decl}");
        }
    }

    fn stylo_edge(
        width: &style::values::computed::BorderSideWidth,
        style: style::values::computed::BorderStyle,
    ) -> (f32, u8, bool) {
        use style::values::computed::BorderStyle as S;
        if style == S::Hidden {
            return (0.0, 9, true);
        }
        let rank = match style {
            S::Double => 8,
            S::Solid => 7,
            S::Dashed => 6,
            S::Dotted => 5,
            S::Ridge => 4,
            S::Outset => 3,
            S::Groove => 2,
            S::Inset => 1,
            _ => 0,
        };
        let width = if rank == 0 {
            0.0
        } else {
            width.0.to_f32_px().max(0.0)
        };
        (width, rank, false)
    }

    #[test]
    fn table_edges_and_visibility_match_stylo() {
        let declarations = [
            "",
            "border:2px solid red",
            "border-style:hidden;border-width:5px",
            "border:1px double;border-top-style:dotted;visibility:collapse",
        ];
        for decl in declarations {
            let html = format!("<div id='x' style='{decl}'></div>");
            let (doc, styles) = styled_by_both(&html);
            let node = find(&doc, "#x");
            let cv = doc.computed_style(node).expect("stylo");
            let id = styles.style_for(node.index() as usize);
            let pool = &styles.pool;
            let b = cv.get_border();
            let sides = [
                (&b.border_top_width, b.border_top_style),
                (&b.border_right_width, b.border_right_style),
                (&b.border_bottom_width, b.border_bottom_style),
                (&b.border_left_width, b.border_left_style),
            ];
            for (edge, (width, style)) in table_edges(pool, id).iter().zip(sides) {
                let expected = stylo_edge(width, style);
                let got = (edge.width, edge.style_rank, edge.hidden);
                assert_eq!(got, expected, "{decl}");
            }
            assert_eq!(
                visibility_collapse(pool, id),
                cv.get_inherited_box().visibility == style::values::computed::Visibility::Collapse,
                "{decl}"
            );
        }
    }

    #[test]
    fn marker_inputs_match_stylo() {
        let declarations = [
            "",
            "list-style-type:custom-name",
            "list-style-image:linear-gradient(red,blue)",
        ];
        for decl in declarations {
            let html = format!("<ul><li id='x' style='{decl}'></li></ul>");
            let (doc, styles) = styled_by_both(&html);
            let node = find(&doc, "#x");
            let cv = doc.computed_style(node).expect("stylo");
            let id = styles.style_for(node.index() as usize);
            let pool = &styles.pool;
            assert_eq!(
                marker_image_size(&doc, pool, id),
                crate::box_builder::marker_image_size(&doc, &cv),
                "{decl}"
            );
            let (kind, name) = list_style_type(pool, id);
            let expected = crate::style_extract::extract_box_style(&cv);
            assert_eq!(kind, expected.list_style_type(), "{decl}");
            let expected_name = match &cv.get_list().list_style_type.0 {
                style::counter_style::CounterStyle::Name(name) => Some(name.0.to_string()),
                _ => None,
            };
            assert_eq!(name, expected_name, "{decl}");
        }
    }

    #[test]
    fn pseudos_match_stylo() {
        let css = "#a::before{content:'x'} #b::after{content:'y'} \
            #c::first-line{color:red} #d::first-letter{color:blue}";
        let html = format!(
            "<style>{css}</style><div id='a'>a</div><div id='b'>b</div>\
             <div id='c'>c</div><div id='d'>d</div>"
        );
        let (doc, mut styles) = styled_by_both(&html);
        let dom = SandDom::new(&doc);
        let limits = StyleLimits::default();
        let index = build_rule_index(wave_dom::ua_css::HTML_UA_CSS, &[css], &dom, &limits);
        let env = test_env();
        for (selector, pseudo) in [
            ("#a", PseudoElement::Before),
            ("#b", PseudoElement::After),
            ("#c", PseudoElement::FirstLine),
            ("#d", PseudoElement::FirstLetter),
        ] {
            let node = find(&doc, selector);
            let stylo = match pseudo {
                PseudoElement::Before => style::selector_parser::PseudoElement::Before,
                PseudoElement::After => style::selector_parser::PseudoElement::After,
                PseudoElement::FirstLine => style::selector_parser::PseudoElement::FirstLine,
                PseudoElement::FirstLetter => style::selector_parser::PseudoElement::FirstLetter,
                _ => unreachable!(),
            };
            let stylo_has = match pseudo {
                PseudoElement::FirstLine => doc.first_line_style(node).is_some(),
                _ => doc.probe_pseudo_style(node, stylo).is_some(),
            };
            let mut resolver = PseudoResolver {
                styles: &mut styles,
                dom: &dom,
                index: &index,
                env,
                limits: &limits,
            };
            let sand_has = match pseudo {
                PseudoElement::Before | PseudoElement::After => {
                    pseudo_style(resolver.styles, node, pseudo).is_some()
                }
                PseudoElement::FirstLine => resolver.first_line(node).is_some(),
                PseudoElement::FirstLetter => resolver.first_letter(node).is_some(),
                _ => false,
            };
            assert_eq!(sand_has, stylo_has, "{selector}");
            let generated = matches!(pseudo, PseudoElement::Before | PseudoElement::After);
            assert_eq!(
                has_generated_pseudo(&styles, node),
                generated && sand_has,
                "{selector}"
            );
        }
    }
}
