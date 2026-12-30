// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use selectors::matching::ElementSelectorFlags;
use sand::cascade::DocumentStyles;
use sand::computed::StyleId;
use sand::conditional::{changed_media_selectors, eval_media_query_list};
use sand::dom::{DefaultMediaEnv, MediaEnv, MediaType};
use sand::limits::StyleLimits;
use sand::selectors::{
    matches_selector_list, parse_selector_list, Combinator, CompiledSelector, MatchContext,
    PseudoClass, SelectorList, SelectorOp,
};
use sand::NodeId as SandNodeId;

use crate::sand_dom::SandDom;
use crate::{Document, MediaFeatures, NodeId, NodeKind, QuirksMode, Viewport};

type Env<'a> = &'a dyn MediaEnv;

#[derive(Clone, Debug, PartialEq)]
pub enum MediaRestyle {
    Nothing,
    Elements(Vec<NodeId>),
    ViewportUnits(Vec<NodeId>),
    All,
}

pub fn make_media_data(
    viewport: Viewport,
    _quirks_mode: QuirksMode,
    print_media: bool,
    dark_scheme: bool,
    features: MediaFeatures,
) -> DefaultMediaEnv {
    DefaultMediaEnv {
        width: viewport.width,
        height: viewport.height,
        dpr: viewport.hidpi_scale,
        media_type: if print_media {
            MediaType::Print
        } else {
            MediaType::Screen
        },
        dark: dark_scheme,
        reduced_motion: features.reduced_motion,
        contrast: features.contrast,
        forced_colors: features.forced_colors,
        gamut: features.color_gamut,
    }
}

pub fn media_list_matches(list: &str, env: &dyn MediaEnv, limits: &StyleLimits) -> bool {
    eval_media_query_list(list, &env, limits)
}

fn sheet_states(media: Option<&str>, old: Env, new: Env, limits: &StyleLimits) -> (bool, bool) {
    match media {
        Some(text) => (
            media_list_matches(text, old, limits),
            media_list_matches(text, new, limits),
        ),
        None => (true, true),
    }
}

pub fn sheet_conditional_rules_need_epoch(
    css: &str,
    sheet_media: Option<&str>,
    old: Env,
    new: Env,
) -> bool {
    let limits = StyleLimits::default();
    let (was, is) = sheet_states(sheet_media, old, new, &limits);
    changed_media_selectors(css, old, new, was, is, &limits).is_none()
}

pub fn rules_media_changed_need_epoch(css: &str, old: Env, new: Env) -> bool {
    sheet_conditional_rules_need_epoch(css, None, old, new)
}

pub fn origins_need_epoch(sheets: &[(&str, Option<&str>)], old: Env, new: Env) -> bool {
    sheets
        .iter()
        .any(|(css, media)| sheet_conditional_rules_need_epoch(css, *media, old, new))
}

pub fn flipped_rules(sheets: &[(&str, Option<&str>)], old: Env, new: Env) -> Option<Vec<String>> {
    let limits = StyleLimits::default();
    let mut out = Vec::new();
    for (css, media) in sheets {
        let (was, is) = sheet_states(*media, old, new, &limits);
        out.extend(changed_media_selectors(css, old, new, was, is, &limits)?);
    }
    Some(out)
}

fn uses_viewport_units(styles: &DocumentStyles, node: NodeId) -> bool {
    let style = styles.style_for(node.index() as usize);
    if style != StyleId::INITIAL && styles.pool.uses_viewport_units(style) {
        return true;
    }
    styles.pseudo_styles.iter().any(|(&(owner, _), &pseudo)| {
        owner == node.index() as u32 && styles.pool.uses_viewport_units(pseudo)
    })
}

pub fn invalidate_viewport_unit_styles(doc: &Document, styles: &DocumentStyles) -> Vec<NodeId> {
    doc.iter_nodes()
        .filter(|&(node, links)| {
            links.kind == NodeKind::Element && uses_viewport_units(styles, node)
        })
        .map(|(node, _)| node)
        .collect()
}

pub fn recascade_styles(doc: &Document, styles: &DocumentStyles) -> Vec<NodeId> {
    doc.iter_nodes()
        .filter(|&(node, links)| {
            links.kind == NodeKind::Element
                && styles.style_for(node.index() as usize) != StyleId::INITIAL
        })
        .map(|(node, _)| node)
        .collect()
}

const STRUCTURAL_FLAGS: ElementSelectorFlags = ElementSelectorFlags::HAS_SLOW_SELECTOR
    .union(ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS)
    .union(ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH)
    .union(ElementSelectorFlags::HAS_SLOW_SELECTOR_NTH_OF)
    .union(ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR);

/// The Stylo selector flags that matching these selectors leaves, for later DOM changes.
fn add_stylo_flags(
    selector: &CompiledSelector,
    self_flags: &mut ElementSelectorFlags,
    parent_flags: &mut ElementSelectorFlags,
) {
    for op in selector.ops.iter() {
        match op {
            SelectorOp::Pseudo(PseudoClass::Empty) => {
                *self_flags |= ElementSelectorFlags::HAS_EMPTY_SELECTOR;
            }
            SelectorOp::Pseudo(
                PseudoClass::FirstChild
                | PseudoClass::LastChild
                | PseudoClass::OnlyChild
                | PseudoClass::FirstOfType
                | PseudoClass::LastOfType
                | PseudoClass::OnlyOfType
                | PseudoClass::Nth(_),
            ) => *parent_flags |= STRUCTURAL_FLAGS,
            SelectorOp::Combinator(Combinator::NextSibling | Combinator::SubsequentSibling) => {
                *parent_flags |= ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS;
            }
            SelectorOp::Is(list) => {
                for branch in list.iter() {
                    add_stylo_flags(branch, self_flags, parent_flags);
                }
            }
            SelectorOp::Not(branches) => {
                for branch in branches.iter() {
                    add_stylo_flags(branch, self_flags, parent_flags);
                }
            }
            _ => {}
        }
    }
}

fn elements_matching(
    doc: &Document,
    styles: &DocumentStyles,
    selectors: &[String],
    limits: &StyleLimits,
) -> Vec<NodeId> {
    let parsed: Vec<SelectorList> = selectors
        .iter()
        .filter_map(|text| parse_selector_list(text, limits).ok())
        .collect();
    let Some(root) = doc.document_element() else {
        return Vec::new();
    };
    if parsed.is_empty() {
        return Vec::new();
    }
    let mut self_flags = ElementSelectorFlags::empty();
    let mut parent_flags = ElementSelectorFlags::empty();
    for list in &parsed {
        for selector in &list.selectors {
            add_stylo_flags(selector, &mut self_flags, &mut parent_flags);
        }
    }
    let dom = SandDom::new(doc);
    let ctx = MatchContext {
        document_sheet: true,
        ..MatchContext::default()
    };
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if styles.style_for(id.index() as usize) == StyleId::INITIAL {
            continue;
        }
        if let Some(element) = doc.element(id) {
            element.or_selector_flags(self_flags);
            if !parent_flags.is_empty() {
                if let Some(parent) = doc.links(id).and_then(|links| links.parent) {
                    if let Some(parent) = doc.element(parent) {
                        parent.or_selector_flags(parent_flags);
                    }
                }
            }
        }
        let sand_id = SandNodeId(id.index());
        let hit = parsed
            .iter()
            .any(|list| matches_selector_list(&dom, sand_id, list, &ctx));
        if hit {
            out.push(id);
        }
        crate::flat_tree::for_each_flat_child(doc, id, |child| stack.push(child));
    }
    out
}

/// The restyle plan for a media change whose flipped selectors are already known.
pub fn plan_media_restyle(
    doc: &Document,
    styles: &DocumentStyles,
    selectors: Option<Vec<String>>,
    old: Env,
    new: Env,
) -> MediaRestyle {
    let Some(selectors) = selectors else {
        return MediaRestyle::All;
    };
    let limits = StyleLimits::default();
    let mut elements = elements_matching(doc, styles, &selectors, &limits);
    let resized = old.viewport_width() != new.viewport_width()
        || old.viewport_height() != new.viewport_height();
    let units = if resized {
        invalidate_viewport_unit_styles(doc, styles)
    } else {
        Vec::new()
    };
    if !elements.is_empty() {
        for id in units {
            if !elements.contains(&id) {
                elements.push(id);
            }
        }
        return MediaRestyle::Elements(elements);
    }
    if units.is_empty() {
        MediaRestyle::Nothing
    } else {
        MediaRestyle::ViewportUnits(units)
    }
}

pub fn restyle_for_media_change(
    doc: &Document,
    styles: &DocumentStyles,
    sheets: &[(&str, Option<&str>)],
    old: Env,
    new: Env,
) -> MediaRestyle {
    let selectors = flipped_rules(sheets, old, new);
    plan_media_restyle(doc, styles, selectors, old, new)
}

#[cfg(test)]
mod tests;
