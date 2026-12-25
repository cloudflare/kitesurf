// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::dom::DomView;
use smallvec::SmallVec;

type Ctx = MatchContext;
type Sel = CompiledSelector;
type NodeStack = SmallVec<[NodeId; 16]>;

#[inline]
fn passes_doc_presence(sel: &Sel, ctx: &Ctx) -> bool {
    let states_missing = sel.required_states.0 != 0
        && ctx
            .doc_state_mask
            .is_some_and(|mask| (mask.0 & sel.required_states.0) != sel.required_states.0);
    if states_missing {
        return false;
    }
    let bloom_missing = (sel.doc_bloom_mask[0] | sel.doc_bloom_mask[1]) != 0
        && ctx
            .doc_bloom
            .is_some_and(|bloom| !bloom.matches_mask(sel.doc_bloom_mask));
    if bloom_missing {
        return false;
    }
    true
}

pub fn matches_selector<D: DomView>(dom: &D, node: NodeId, sel: &Sel, ctx: &Ctx) -> bool {
    if !passes_doc_presence(sel, ctx) {
        return false;
    }
    let allowed = ctx
        .ancestor_filter
        .as_ref()
        .is_none_or(|filter| filter.matches_mask(sel.ancestor_hash_mask));
    if !dom.is_element(node) || !allowed {
        return false;
    }
    match_ops(dom, node, &sel.ops, ctx)
}

pub fn matches_selector_list<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &SelectorList,
    ctx: &Ctx,
) -> Option<Specificity> {
    list.selectors
        .iter()
        .filter(|sel| matches_selector(dom, node, sel, ctx))
        .map(|sel| sel.specificity)
        .max()
}

fn tree_parent<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    if dom.has_shadow_roots() {
        dom.flat_parent(node)
    } else {
        dom.parent(node)
    }
}

fn match_ops<D: DomView>(dom: &D, node: NodeId, ops: &[SelectorOp], ctx: &Ctx) -> bool {
    match ops {
        [op] if !matches!(op, SelectorOp::Combinator(_)) => {
            return dom.is_element(node) && match_op(dom, node, op, ctx);
        }
        [first, second]
            if !matches!(first, SelectorOp::Combinator(_))
                && !matches!(second, SelectorOp::Combinator(_)) =>
        {
            return dom.is_element(node)
                && match_op(dom, node, first, ctx)
                && match_op(dom, node, second, ctx);
        }
        _ => {}
    }
    let Some(split) = ops
        .iter()
        .position(|op| matches!(op, SelectorOp::Combinator(_)))
    else {
        return match_compound(dom, node, ops, ctx);
    };
    if !match_compound(dom, node, &ops[..split], ctx) {
        return false;
    }
    let SelectorOp::Combinator(comb) = ops[split] else {
        return false;
    };
    let rest = &ops[split + 1..];
    match comb {
        Combinator::Child => {
            tree_parent(dom, node).is_some_and(|parent| match_ops(dom, parent, rest, ctx))
        }
        Combinator::Descendant => match_ancestors(dom, node, rest, ctx),
        Combinator::NextSibling => {
            prev_element_sibling(dom, node).is_some_and(|sib| match_ops(dom, sib, rest, ctx))
        }
        Combinator::SubsequentSibling => match_prev_siblings(dom, node, rest, ctx),
    }
}

fn prev_element_sibling<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    let mut current = dom.prev_sibling(node);
    while let Some(sibling) = current {
        if dom.is_element(sibling) {
            return Some(sibling);
        }
        current = dom.prev_sibling(sibling);
    }
    None
}

fn match_ancestors<D: DomView>(dom: &D, node: NodeId, rest: &[SelectorOp], ctx: &Ctx) -> bool {
    let mut current = tree_parent(dom, node);
    while let Some(ancestor) = current {
        if match_ops(dom, ancestor, rest, ctx) {
            return true;
        }
        current = tree_parent(dom, ancestor);
    }
    false
}

fn match_prev_siblings<D: DomView>(dom: &D, node: NodeId, rest: &[SelectorOp], ctx: &Ctx) -> bool {
    let mut current = prev_element_sibling(dom, node);
    while let Some(sibling) = current {
        if match_ops(dom, sibling, rest, ctx) {
            return true;
        }
        current = prev_element_sibling(dom, sibling);
    }
    false
}

#[inline]
fn match_compound<D: DomView>(dom: &D, node: NodeId, ops: &[SelectorOp], ctx: &Ctx) -> bool {
    dom.is_element(node) && ops.iter().all(|op| match_op(dom, node, op, ctx))
}

fn match_op<D: DomView>(dom: &D, node: NodeId, op: &SelectorOp, ctx: &Ctx) -> bool {
    match op {
        SelectorOp::Universal => true,
        SelectorOp::Tag { name, ns } => match_tag(dom, node, name, *ns),
        SelectorOp::Id(id) => dom.id_str(node) == Some(id.as_str()),
        SelectorOp::Class(class) => dom.has_class(node, class, false),
        SelectorOp::Attr(attr) => match_attr(dom, node, attr),
        SelectorOp::Pseudo(pseudo) => match_pseudo(dom, node, pseudo, ctx),
        SelectorOp::Part(part) => dom.has_part(node, part),
        SelectorOp::Is(list) => matches_any(dom, node, list, ctx),
        SelectorOp::Not(list) => !matches_any(dom, node, list, ctx),
        SelectorOp::Has(list) => list.iter().any(|rel| match_relative(dom, node, rel, ctx)),
        SelectorOp::Anchor => ctx.scope_root == Some(node),
        SelectorOp::Combinator(_) => false,
    }
}

fn match_tag<D: DomView>(dom: &D, node: NodeId, name: &str, ns: NamespaceMatch) -> bool {
    let ns_ok = match ns {
        NamespaceMatch::Any => true,
        NamespaceMatch::None => dom.namespace(node) == NamespaceId::Other,
        NamespaceMatch::Id(expected) => dom.namespace(node) == expected,
    };
    let tag_ok = match dom.tag_name(node) {
        Some(tag) if dom.is_html_document() => tag.eq_ignore_ascii_case(name),
        Some(tag) => tag == name,
        None => false,
    };
    ns_ok && (name.is_empty() || tag_ok)
}

fn matches_any<D: DomView>(dom: &D, node: NodeId, list: &[Sel], ctx: &Ctx) -> bool {
    list.iter().any(|sel| matches_selector(dom, node, sel, ctx))
}

fn relative_combinator(rel: &Sel) -> Combinator {
    let anchor = rel
        .ops
        .iter()
        .rposition(|op| matches!(op, SelectorOp::Anchor));
    match anchor
        .and_then(|i| i.checked_sub(1))
        .and_then(|i| rel.ops.get(i))
    {
        Some(SelectorOp::Combinator(comb)) => *comb,
        _ => Combinator::Descendant,
    }
}

fn push_element_children<D: DomView>(dom: &D, parent: NodeId, stack: &mut NodeStack) {
    let mut child = dom.first_child(parent);
    while let Some(current) = child {
        if dom.is_element(current) {
            stack.push(current);
        }
        child = dom.next_sibling(current);
    }
}

fn match_relative<D: DomView>(dom: &D, anchor: NodeId, rel: &Sel, ctx: &Ctx) -> bool {
    if !passes_doc_presence(rel, ctx) {
        return false;
    }
    let mut sub = ctx.clone();
    sub.scope_root = Some(anchor);
    sub.ancestor_filter = None;
    let comb = relative_combinator(rel);
    let inner_end = rel.ops.len().saturating_sub(2);
    let inner = rel.ops[..inner_end]
        .iter()
        .any(|op| matches!(op, SelectorOp::Combinator(_)));
    if comb == Combinator::Child && !inner {
        let mut child = dom.first_child(anchor);
        while let Some(current) = child {
            if dom.is_element(current) && matches_selector(dom, current, rel, &sub) {
                return true;
            }
            child = dom.next_sibling(current);
        }
        return false;
    }
    if comb == Combinator::NextSibling && !inner {
        return element_sibling(dom, anchor, true)
            .is_some_and(|sibling| matches_selector(dom, sibling, rel, &sub));
    }
    let mut stack = NodeStack::new();
    match comb {
        Combinator::Child | Combinator::Descendant => {
            push_element_children(dom, anchor, &mut stack);
        }
        Combinator::NextSibling | Combinator::SubsequentSibling => {
            let mut sibling = element_sibling(dom, anchor, true);
            while let Some(current) = sibling {
                stack.push(current);
                if comb == Combinator::NextSibling {
                    break;
                }
                sibling = element_sibling(dom, current, true);
            }
        }
    }
    let descend = !matches!(comb, Combinator::Child) || inner;
    while let Some(node) = stack.pop() {
        if matches_selector(dom, node, rel, &sub) {
            return true;
        }
        if descend {
            push_element_children(dom, node, &mut stack);
        }
    }
    false
}

fn match_pseudo<D: DomView>(dom: &D, node: NodeId, pseudo: &PseudoClass, ctx: &Ctx) -> bool {
    match pseudo {
        PseudoClass::Root => is_root(dom, node),
        PseudoClass::Empty => dom.is_empty_for_pseudo(node),
        PseudoClass::FirstChild => element_sibling(dom, node, false).is_none(),
        PseudoClass::LastChild => element_sibling(dom, node, true).is_none(),
        PseudoClass::OnlyChild => {
            element_sibling(dom, node, false).is_none()
                && element_sibling(dom, node, true).is_none()
        }
        PseudoClass::FirstOfType => !has_sibling_of_type(dom, node, false),
        PseudoClass::LastOfType => !has_sibling_of_type(dom, node, true),
        PseudoClass::OnlyOfType => {
            !has_sibling_of_type(dom, node, false) && !has_sibling_of_type(dom, node, true)
        }
        PseudoClass::Scope => ctx
            .scope_root
            .map_or_else(|| is_root(dom, node), |scope| scope == node),
        PseudoClass::Host(list) => {
            dom.shadow_host(node).is_some()
                && list
                    .as_deref()
                    .is_none_or(|l| matches_any(dom, node, l, ctx))
        }
        PseudoClass::HostContext(list) => host_context_matches(dom, node, list, ctx),
        PseudoClass::State(state) => dom.element_state(node).contains(*state),
        PseudoClass::AnyLink => {
            let mask = ElementState::LINK.0 | ElementState::VISITED.0;
            (dom.element_state(node).0 & mask) != 0
        }
        PseudoClass::Lang(lang) => match_lang(dom, node, lang),
        PseudoClass::Nth { kind, anb, of } => match_nth(dom, node, *kind, *anb, of.as_deref(), ctx),
    }
}

fn is_root<D: DomView>(dom: &D, node: NodeId) -> bool {
    dom.parent(node)
        .is_none_or(|parent| !dom.is_element(parent))
}

fn element_sibling<D: DomView>(dom: &D, node: NodeId, forward: bool) -> Option<NodeId> {
    let mut current = if forward {
        dom.next_sibling(node)
    } else {
        dom.prev_sibling(node)
    };
    while let Some(sibling) = current {
        if dom.is_element(sibling) {
            return Some(sibling);
        }
        current = if forward {
            dom.next_sibling(sibling)
        } else {
            dom.prev_sibling(sibling)
        };
    }
    None
}

#[cold]
fn has_sibling_of_type<D: DomView>(dom: &D, node: NodeId, forward: bool) -> bool {
    let Some(tag) = dom.tag_name(node) else {
        return false;
    };
    let mut current = element_sibling(dom, node, forward);
    while let Some(sibling) = current {
        if dom.tag_name(sibling) == Some(tag) {
            return true;
        }
        current = element_sibling(dom, sibling, forward);
    }
    false
}

fn host_context_matches<D: DomView>(dom: &D, node: NodeId, list: &[Sel], ctx: &Ctx) -> bool {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if matches_any(dom, candidate, list, ctx) {
            return true;
        }
        current = tree_parent(dom, candidate);
    }
    false
}

fn match_lang<D: DomView>(dom: &D, node: NodeId, lang: &str) -> bool {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if let Some(value) = dom.lang_value(candidate) {
            let hyphen = value.as_bytes().get(lang.len()) == Some(&b'-');
            let prefix_ok = value
                .get(..lang.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(lang));
            return value.eq_ignore_ascii_case(lang) || (hyphen && prefix_ok);
        }
        current = tree_parent(dom, candidate);
    }
    false
}

#[cold]
fn match_nth<D: DomView>(
    dom: &D,
    node: NodeId,
    kind: NthKind,
    anb: AnPlusB,
    of: Option<&[Sel]>,
    ctx: &Ctx,
) -> bool {
    if of.is_some_and(|list| !matches_any(dom, node, list, ctx)) {
        return false;
    }
    let forward = matches!(kind, NthKind::Child | NthKind::OfType);
    let by_type = matches!(kind, NthKind::OfType | NthKind::LastOfType);
    let tag = dom.tag_name(node);
    let mut index = 1i32;
    let mut current = if forward {
        dom.prev_sibling(node)
    } else {
        dom.next_sibling(node)
    };
    while let Some(sibling) = current {
        let counts = dom.is_element(sibling)
            && (!by_type || dom.tag_name(sibling) == tag)
            && of.is_none_or(|list| matches_any(dom, sibling, list, ctx));
        if counts {
            index += 1;
        }
        current = if forward {
            dom.prev_sibling(sibling)
        } else {
            dom.next_sibling(sibling)
        };
    }
    anb.matches(index)
}

fn fold(value: &str, case_insensitive: bool) -> String {
    if case_insensitive {
        value.to_ascii_lowercase()
    } else {
        value.to_owned()
    }
}

fn match_attr<D: DomView>(dom: &D, node: NodeId, attr: &AttrSelector) -> bool {
    let Some(actual) = dom.attr_value(node, attr.name.as_str()) else {
        return false;
    };
    match attr.op {
        AttrOp::Exists => true,
        AttrOp::Exact if !attr.case_insensitive => actual == attr.value.as_str(),
        AttrOp::Exact => actual.eq_ignore_ascii_case(attr.value.as_str()),
        _ => match_attr_slow(actual, attr),
    }
}

#[cold]
fn match_attr_slow(actual: &str, attr: &AttrSelector) -> bool {
    let ci = attr.case_insensitive;
    if !ci {
        return match_attr_value(actual, attr.value.as_str(), attr.op);
    }
    let actual = fold(actual, ci);
    let expected = fold(attr.value.as_str(), ci);
    match_attr_value(&actual, &expected, attr.op)
}

fn match_attr_value(actual: &str, expected: &str, op: AttrOp) -> bool {
    let nonempty = !expected.is_empty();
    match op {
        AttrOp::Exists => true,
        AttrOp::Exact => actual == expected,
        AttrOp::Includes => actual.split_ascii_whitespace().any(|part| part == expected),
        AttrOp::DashMatch => {
            nonempty
                && (actual == expected
                    || actual
                        .strip_prefix(expected)
                        .is_some_and(|r| r.starts_with('-')))
        }
        AttrOp::Prefix => nonempty && actual.starts_with(expected),
        AttrOp::Suffix => nonempty && actual.ends_with(expected),
        AttrOp::Substring => nonempty && actual.contains(expected),
    }
}
