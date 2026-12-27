// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::dom::DomView;
use smallvec::SmallVec;

type Ctx = MatchContext;
type Sel = CompiledSelector;
type NodeStack = SmallVec<[NodeId; 16]>;

const HAS_CACHE_MAX_ENTRIES: usize = 4096;
const FACT_SLOTS_LOG2: u32 = 9;
const ATTEMPT_SLOTS_LOG2: u32 = 12;
const ATTEMPT_SLOTS: usize = 1 << ATTEMPT_SLOTS_LOG2;
const MAX_BACKTRACK_STEPS: u32 = 4096;
const MAX_MATCH_DEPTH: u32 = 256;

/// Something learned about `node`. `key` is the address of a selector tail or language, where
/// `value` says if the search from `node` upwards matched, or an `nth_key` with its position.
#[derive(Clone, Copy)]
struct Fact {
    node: u32,
    key: usize,
    value: i32,
}

/// Normal selectors finish within this many attempts and never allocate the table.
const FREE_ATTEMPTS: u32 = 64;

#[derive(Clone, Copy, Default)]
struct Attempt {
    node: u32,
    key: usize,
    scope: u32,
    epoch: u32,
    matched: bool,
}

/// Match results that stay valid while neither the document nor the rules change.
#[derive(Default)]
pub struct MatchCache {
    has: rustc_hash::FxHashMap<(u32, usize, Option<NodeId>), bool>,
    facts: Vec<Fact>,
    attempts: Vec<Attempt>,
    attempt_epoch: u32,
    /// Attempts of the current match. The table is used only after `FREE_ATTEMPTS` of them.
    attempt_count: u32,
    memo_enabled: bool,
    backtrack_steps: u32,
    backtrack_depth: u32,
    budget_epoch: u32,
}

impl MatchCache {
    /// Drops every memoized result so the cache can be reused on a new document or rule set.
    pub fn clear(&mut self) {
        self.has.clear();
        self.facts.clear();
        self.attempts.clear();
        self.attempt_epoch = 0;
        self.attempt_count = 0;
        self.memo_enabled = false;
        self.budget_epoch = 0;
    }

    fn begin_match(&mut self, needs_memo: bool) {
        let spent = self.backtrack_steps == 0;
        if spent && self.attempt_epoch != 0 && self.budget_epoch == self.attempt_epoch {
            self.clear();
        }
        self.memo_enabled = needs_memo;
        self.attempt_count = 0;
        self.attempt_epoch = self.attempt_epoch.wrapping_add(1);
        if self.attempt_epoch == 0 {
            self.attempts.fill(Attempt::default());
            self.attempt_epoch = 1;
            self.budget_epoch = 0;
        }
    }

    fn attempt_slot(node: NodeId, key: usize, scope: u32) -> usize {
        let mut mixed =
            node.0.wrapping_mul(0x9e37_79b1) ^ (key as u32).wrapping_mul(0x85eb_ca6b) ^ scope;
        mixed ^= mixed >> 16;
        (mixed.wrapping_mul(0x7feb_352d) >> (32 - ATTEMPT_SLOTS_LOG2)) as usize
    }

    fn attempt(&self, node: NodeId, key: usize, scope: u32) -> Option<bool> {
        if self.attempt_count <= FREE_ATTEMPTS {
            return None;
        }
        let slot = self.attempts.get(Self::attempt_slot(node, key, scope))?;
        let same = slot.epoch == self.attempt_epoch
            && slot.node == node.0
            && slot.key == key
            && slot.scope == scope;
        same.then_some(slot.matched)
    }

    fn remember(&mut self, node: NodeId, key: usize, scope: u32, matched: bool) {
        if !self.memo_enabled {
            return;
        }
        self.attempt_count = self.attempt_count.saturating_add(1);
        if self.attempt_count <= FREE_ATTEMPTS {
            return;
        }
        if self.attempts.is_empty() {
            self.attempts = vec![Attempt::default(); ATTEMPT_SLOTS];
        }
        let index = Self::attempt_slot(node, key, scope);
        self.attempts[index] = Attempt {
            node: node.0,
            key,
            scope,
            epoch: self.attempt_epoch,
            matched,
        };
    }

    fn slot(node: NodeId, key: usize) -> usize {
        let mixed = node.0.wrapping_mul(0x9e37_79b1) ^ ((key >> 3) as u32);
        (mixed.wrapping_mul(0x85eb_ca6b) >> (32 - FACT_SLOTS_LOG2)) as usize
    }

    fn fact(&self, node: NodeId, key: usize) -> Option<i32> {
        let fact = self.facts.get(Self::slot(node, key))?;
        (fact.node == node.0 && fact.key == key).then_some(fact.value)
    }

    fn store(&mut self, node: NodeId, key: usize, value: i32) {
        if self.facts.is_empty() {
            let empty = Fact {
                node: u32::MAX,
                key: 0,
                value: 0,
            };
            self.facts = vec![empty; 1 << FACT_SLOTS_LOG2];
        }
        if let Some(fact) = self.facts.get_mut(Self::slot(node, key)) {
            *fact = Fact {
                node: node.0,
                key,
                value,
            };
        }
    }

    fn chain(&self, node: NodeId, tail: usize) -> Option<bool> {
        self.fact(node, tail).map(|value| value != 0)
    }

    fn store_chain(&mut self, node: NodeId, tail: usize, matched: bool) {
        self.store(node, tail, i32::from(matched));
    }
}

type CacheRef<'a> = Option<&'a mut MatchCache>;

fn sync_budget(cache: &mut MatchCache) {
    if cache.budget_epoch != cache.attempt_epoch {
        cache.budget_epoch = cache.attempt_epoch;
        cache.backtrack_steps = MAX_BACKTRACK_STEPS;
        cache.backtrack_depth = 0;
    }
}

#[inline]
fn spend_step(cache: CacheRef<'_>) -> bool {
    let Some(cache) = cache else { return true };
    sync_budget(cache);
    if cache.backtrack_steps == 0 {
        return false;
    }
    cache.backtrack_steps -= 1;
    true
}

fn with_depth<F: for<'b> FnOnce(CacheRef<'b>) -> bool>(cache: CacheRef<'_>, f: F) -> bool {
    let Some(cache) = cache else { return f(None) };
    sync_budget(cache);
    if cache.backtrack_depth >= MAX_MATCH_DEPTH {
        cache.backtrack_steps = 0;
        return false;
    }
    cache.backtrack_depth += 1;
    let result = f(Some(&mut *cache));
    cache.backtrack_depth -= 1;
    result
}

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

#[inline]
fn passes_ancestor_filter(sel: &Sel, ctx: &Ctx) -> bool {
    ctx.ancestor_filter
        .as_ref()
        .is_none_or(|filter| filter.matches_mask(sel.ancestor_hash_mask))
}

#[inline]
pub fn matches_selector<D: DomView>(dom: &D, node: NodeId, sel: &Sel, ctx: &Ctx) -> bool {
    let mut cache = MatchCache::default();
    matches_selector_with_has_cache(dom, node, sel, ctx, &mut cache)
}

pub fn matches_selector_with_has_cache<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    cache.begin_match(sel.flags.needs_memo);
    matches_selector_inner(dom, node, sel, ctx, Some(cache))
}

fn matches_selector_inner<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    passes_doc_presence(sel, ctx) && matches_selector_ready(dom, node, sel, ctx, cache)
}

/// Matches `sel` for a caller that already rejected it with `passes_doc_presence`.
pub(crate) fn matches_selector_presence_checked<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    cache.begin_match(sel.flags.needs_memo);
    matches_selector_ready(dom, node, sel, ctx, Some(cache))
}

#[inline]
fn matches_selector_ready<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    dom.is_element(node)
        && passes_ancestor_filter(sel, ctx)
        && match_ops_element(dom, node, &sel.ops, ctx, cache)
}

pub fn matches_selector_list<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &SelectorList,
    ctx: &Ctx,
) -> Option<Specificity> {
    let mut cache = MatchCache::default();
    list.selectors
        .iter()
        .filter(|sel| matches_selector_with_has_cache(dom, node, sel, ctx, &mut cache))
        .map(|sel| sel.specificity)
        .max()
}

#[inline(always)]
fn tree_parent<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    if dom.has_shadow_roots() {
        dom.flat_parent(node)
    } else {
        dom.parent(node)
    }
}

#[inline]
fn match_ops<D: DomView>(
    dom: &D,
    node: NodeId,
    ops: &[SelectorOp],
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    dom.is_element(node) && match_ops_element(dom, node, ops, ctx, cache)
}

fn is_combinator(op: &SelectorOp) -> bool {
    matches!(op, SelectorOp::Combinator(_))
}

/// Matching for a node the caller already knows is an element.
fn match_ops_element<D: DomView>(
    dom: &D,
    node: NodeId,
    ops: &[SelectorOp],
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    let Some(split) = ops.iter().position(is_combinator) else {
        return match_compound(dom, node, ops, ctx, cache.as_deref_mut());
    };
    let Some((prefix, tail)) = ops.split_at_checked(split) else {
        return false;
    };
    if !match_compound(dom, node, prefix, ctx, cache.as_deref_mut()) {
        return false;
    }
    let Some((SelectorOp::Combinator(comb), rest)) = tail.split_first() else {
        return false;
    };
    let step_to = |next: Option<NodeId>, cache: CacheRef<'_>| {
        with_depth(cache, |mut cache| {
            spend_step(cache.as_deref_mut())
                && next.is_some_and(|node| match_ops(dom, node, rest, ctx, cache))
        })
    };
    let chain = |step: fn(&D, NodeId) -> Option<NodeId>, cache: CacheRef<'_>| {
        with_depth(cache, |cache| {
            match_chain(dom, node, rest, ctx, cache, step)
        })
    };
    match *comb {
        Combinator::Child => step_to(tree_parent(dom, node), cache.as_deref_mut()),
        Combinator::Descendant => chain(tree_parent::<D>, cache.as_deref_mut()),
        Combinator::NextSibling => step_to(prev_element_sibling(dom, node), cache.as_deref_mut()),
        Combinator::SubsequentSibling => chain(prev_element_sibling::<D>, cache),
    }
}

#[inline(always)]
fn prev_element_sibling<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    element_sibling(dom, node, false)
}

/// Looks for a match of `rest` along `step`, reusing what an earlier element found from there on.
/// `:scope` and `:has()` anchors change the answer, so those searches are not remembered.
fn match_chain<D: DomView>(
    dom: &D,
    node: NodeId,
    rest: &[SelectorOp],
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
    step: fn(&D, NodeId) -> Option<NodeId>,
) -> bool {
    let Some(first) = step(dom, node) else {
        return false;
    };
    let tail = rest.as_ptr() as usize;
    let remember = ctx.scope_root.is_none();
    let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
    let mut matched = false;
    let mut current = Some(first);
    while let Some(candidate) = current {
        if !spend_step(cache.as_deref_mut()) {
            break;
        }
        let known = match cache.as_deref() {
            Some(cache) if remember => cache.chain(candidate, tail),
            _ => None,
        };
        if let Some(known) = known {
            matched = known;
            break;
        }
        let known = cache
            .as_deref()
            .and_then(|cache| cache.attempt(candidate, tail, scope));
        if let Some(known) = known {
            if known {
                matched = true;
                break;
            }
            current = step(dom, candidate);
            continue;
        }
        let hit = match_ops(dom, candidate, rest, ctx, cache.as_deref_mut());
        if let Some(cache) = cache.as_deref_mut() {
            cache.remember(candidate, tail, scope, hit);
        }
        if hit {
            matched = true;
            break;
        }
        current = step(dom, candidate);
    }
    if let Some(cache) = cache.filter(|_| remember) {
        cache.store_chain(first, tail, matched);
    }
    matched
}

/// Compound matching for a node the caller already knows is an element.
#[inline]
fn match_compound<D: DomView>(
    dom: &D,
    node: NodeId,
    ops: &[SelectorOp],
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    for op in ops {
        if !match_op(dom, node, op, ctx, cache.as_deref_mut()) {
            return false;
        }
    }
    true
}

fn match_op<D: DomView>(
    dom: &D,
    node: NodeId,
    op: &SelectorOp,
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    match op {
        SelectorOp::Universal => true,
        SelectorOp::Tag { name, ns } => match_tag(dom, node, name, *ns),
        SelectorOp::Id(id) => {
            let quirks = dom.is_quirks_mode();
            dom.id_str(node)
                .is_some_and(|actual| eq(actual, id, quirks))
        }
        SelectorOp::Class(class) => dom.has_class(node, class, dom.is_quirks_mode()),
        SelectorOp::Attr(attr) => match_attr(dom, node, attr),
        SelectorOp::Pseudo(PseudoClass::Lang(lang)) => match_lang(dom, node, lang.as_str(), cache),
        SelectorOp::Pseudo(PseudoClass::Nth(nth)) if nth.of.is_none() => {
            nth.anb.matches(nth_position(dom, node, nth.kind, cache))
        }
        SelectorOp::Pseudo(pseudo) => match_pseudo(dom, node, pseudo, ctx, cache),
        SelectorOp::Part(part) => match_part(dom, node, part),
        SelectorOp::Is(list) => match &list[..] {
            [one] => match_single_branch(dom, node, one, ctx, cache),
            _ => matches_any(dom, node, list, ctx, cache.as_deref_mut()),
        },
        SelectorOp::Not(list) => match &list[..] {
            [one] => {
                !(passes_doc_presence(one, ctx) && match_single_branch(dom, node, one, ctx, cache))
            }
            _ => !matches_any(dom, node, list, ctx, cache.as_deref_mut()),
        },
        SelectorOp::Has(list) => match_has(dom, node, list, ctx, cache),
        SelectorOp::Anchor => ctx.scope_root == Some(node),
        SelectorOp::Combinator(_) => false,
    }
}

#[cold]
#[inline(never)]
fn match_has<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    let Some(cache) = cache else {
        return list
            .iter()
            .any(|rel| match_relative(dom, node, rel, ctx, None));
    };
    let key = (
        node.as_usize() as u32,
        list.as_ptr() as usize,
        ctx.scope_root,
    );
    if let Some(&hit) = cache.has.get(&key) {
        return hit;
    }
    let result = list.iter().any(|rel| {
        with_depth(Some(&mut *cache), |cache| {
            match_relative(dom, node, rel, ctx, cache)
        })
    });
    if cache.has.len() < HAS_CACHE_MAX_ENTRIES {
        cache.has.insert(key, result);
    }
    result
}

#[inline]
fn match_tag<D: DomView>(dom: &D, node: NodeId, name: &str, ns: NamespaceMatch) -> bool {
    let ns_ok = match ns {
        NamespaceMatch::Any | NamespaceMatch::Unprefixed => true,
        NamespaceMatch::None => dom.namespace(node) == NamespaceId::Other,
        NamespaceMatch::Id(expected) => dom.namespace(node) == expected,
    };
    if !ns_ok {
        return false;
    }
    if name.is_empty() {
        return true;
    }
    let Some(tag) = dom.tag_name(node) else {
        return false;
    };
    // Like Chrome and Stylo: SVG names such as foreignObject also ignore case in HTML documents.
    if dom.is_html_document() {
        eq_ascii_icase(tag, name)
    } else {
        str_eq(tag, name)
    }
}

/// Compares equal-length strings, expecting the common already-lowercase HTML case to match.
#[inline(always)]
fn eq_ascii_icase(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a == b {
        return true;
    }
    a.len() == b.len() && eq_ascii_icase_slow(a, b)
}

/// Only reached when the bytes differ, so case folding stays out of the hot matcher frame.
#[cold]
#[inline(never)]
fn eq_ascii_icase_slow(a: &[u8], b: &[u8]) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Cold: `::part()` selectors are rare, so the part scan stays out of `match_op`.
#[cold]
#[inline(never)]
fn match_part<D: DomView>(dom: &D, node: NodeId, part: &str) -> bool {
    dom.has_part(node, part)
}

/// A one-branch `:is()`/`:where()` list; the outer selector already covers its presence.
#[cold]
#[inline(never)]
fn match_single_branch<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    with_depth(cache, |cache| {
        passes_ancestor_filter(sel, ctx) && match_ops_element(dom, node, &sel.ops, ctx, cache)
    })
}

#[cold]
#[inline(never)]
fn matches_any<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    with_depth(cache, |mut cache| {
        dom.is_element(node)
            && list.iter().any(|sel| {
                passes_doc_presence(sel, ctx)
                    && passes_ancestor_filter(sel, ctx)
                    && match_ops_element(dom, node, &sel.ops, ctx, cache.as_deref_mut())
            })
    })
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

#[inline(never)]
fn match_relative<D: DomView>(
    dom: &D,
    anchor: NodeId,
    rel: &Sel,
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    if !passes_doc_presence(rel, ctx) {
        return false;
    }
    let mut sub = ctx.clone();
    sub.scope_root = Some(anchor);
    sub.ancestor_filter = None;
    let comb = relative_combinator(rel);
    let inner_end = rel.ops.len().saturating_sub(2);
    let inner_ops = rel.ops.get(..inner_end).unwrap_or(&[]);
    let inner = inner_ops.iter().any(is_combinator);
    let sibling_inner = inner_ops.iter().any(|op| {
        matches!(
            op,
            SelectorOp::Combinator(Combinator::NextSibling | Combinator::SubsequentSibling)
        )
    });
    if comb == Combinator::NextSibling && !inner {
        return element_sibling(dom, anchor, true).is_some_and(|sibling| {
            matches_selector_inner(dom, sibling, rel, &sub, cache.as_deref_mut())
        });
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
                if comb == Combinator::NextSibling && !sibling_inner {
                    break;
                }
                sibling = element_sibling(dom, current, true);
            }
        }
    }
    let descend = !matches!(comb, Combinator::Child) || inner;
    while let Some(node) = stack.pop() {
        if matches_selector_inner(dom, node, rel, &sub, cache.as_deref_mut()) {
            return true;
        }
        if descend {
            push_element_children(dom, node, &mut stack);
        }
    }
    false
}

#[cold]
#[inline(never)]
fn match_pseudo<D: DomView>(
    dom: &D,
    node: NodeId,
    pseudo: &PseudoClass,
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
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
        PseudoClass::Host(list) => match_host(
            dom,
            node,
            list.as_deref().map(SelectorSlice::as_slice),
            ctx,
            cache.as_deref_mut(),
        ),
        PseudoClass::HostContext(list) => {
            host_context_matches(dom, node, list.as_slice(), ctx, cache.as_deref_mut())
        }
        PseudoClass::State(state) => dom.element_state(node).contains(*state),
        PseudoClass::AnyLink => {
            let mask = ElementState::LINK.0 | ElementState::VISITED.0;
            (dom.element_state(node).0 & mask) != 0
        }
        PseudoClass::Lang(lang) => match_lang(dom, node, lang.as_str(), cache),
        PseudoClass::Nth(nth) => match_nth(
            dom,
            node,
            nth.kind,
            nth.anb,
            nth.of.as_deref().map(SelectorSlice::as_slice),
            ctx,
            cache,
        ),
    }
}

#[cold]
#[inline(never)]
fn match_host<D: DomView>(
    dom: &D,
    node: NodeId,
    list: Option<&[Sel]>,
    ctx: &Ctx,
    cache: Option<&mut MatchCache>,
) -> bool {
    dom.shadow_host(node).is_some() && list.is_none_or(|l| matches_any(dom, node, l, ctx, cache))
}

fn is_root<D: DomView>(dom: &D, node: NodeId) -> bool {
    dom.parent(node)
        .is_none_or(|parent| !dom.is_element(parent))
}

#[inline(always)]
fn sibling_step<D: DomView>(dom: &D, node: NodeId, forward: bool) -> Option<NodeId> {
    if forward {
        dom.next_sibling(node)
    } else {
        dom.prev_sibling(node)
    }
}

fn element_sibling<D: DomView>(dom: &D, node: NodeId, forward: bool) -> Option<NodeId> {
    let mut current = sibling_step(dom, node, forward);
    while let Some(sibling) = current {
        if dom.is_element(sibling) {
            return Some(sibling);
        }
        current = sibling_step(dom, sibling, forward);
    }
    None
}

fn sibling_counts<D: DomView>(
    dom: &D,
    sibling: NodeId,
    node: NodeId,
    by_type: bool,
    tag: Option<&str>,
) -> bool {
    dom.is_element(sibling)
        && (!by_type
            || (dom.namespace(sibling) == dom.namespace(node) && dom.tag_name(sibling) == tag))
}

#[cold]
#[inline(never)]
fn has_sibling_of_type<D: DomView>(dom: &D, node: NodeId, forward: bool) -> bool {
    let Some(tag) = dom.tag_name(node) else {
        return false;
    };
    let mut current = element_sibling(dom, node, forward);
    while let Some(sibling) = current {
        if sibling_counts(dom, sibling, node, true, Some(tag)) {
            return true;
        }
        current = element_sibling(dom, sibling, forward);
    }
    false
}

#[cold]
#[inline(never)]
fn host_context_matches<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if matches_any(dom, candidate, list, ctx, cache.as_deref_mut()) {
            return true;
        }
        current = tree_parent(dom, candidate);
    }
    false
}

fn lang_matches(value: &str, lang: &str) -> bool {
    let hyphen = value.as_bytes().get(lang.len()) == Some(&b'-');
    let prefix_ok = value
        .get(..lang.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(lang));
    value.eq_ignore_ascii_case(lang) || (hyphen && prefix_ok)
}

/// The nearest `lang` decides, so an element without one reuses the answer of its parent.
#[cold]
#[inline(never)]
fn match_lang<D: DomView>(
    dom: &D,
    node: NodeId,
    lang: &str,
    cache: Option<&mut MatchCache>,
) -> bool {
    let tail = lang.as_ptr() as usize;
    let mut matched = false;
    let mut current = Some(node);
    while let Some(candidate) = current {
        if let Some(value) = dom.lang_value(candidate) {
            matched = lang_matches(value, lang);
            break;
        }
        current = tree_parent(dom, candidate);
        let known = cache
            .as_deref()
            .zip(current)
            .and_then(|(cache, parent)| cache.chain(parent, tail));
        if let Some(known) = known {
            matched = known;
            break;
        }
    }
    if let (Some(cache), Some(parent)) = (cache, tree_parent(dom, node)) {
        if dom.lang_value(node).is_none() {
            cache.store_chain(parent, tail, matched);
        }
    }
    matched
}

/// Position keys count down from the top, where no selector can be allocated.
fn nth_key(kind: NthKind) -> usize {
    usize::MAX - kind as usize
}

/// 1-based position among the siblings that `kind` counts, from the start or from the end.
/// Counts back only to the nearest sibling with a known position, so long lists stay linear.
#[inline(never)]
fn nth_position<D: DomView>(
    dom: &D,
    node: NodeId,
    kind: NthKind,
    cache: Option<&mut MatchCache>,
) -> i32 {
    let key = nth_key(kind);
    let from_start = matches!(kind, NthKind::Child | NthKind::OfType);
    let by_type = matches!(kind, NthKind::OfType | NthKind::LastOfType);
    let tag = dom.tag_name(node);
    let counts = |sibling: NodeId| sibling_counts(dom, sibling, node, by_type, tag);
    let known = |sibling: NodeId| cache.as_deref().and_then(|cache| cache.fact(sibling, key));
    if let Some(position) = known(node) {
        return position;
    }
    let mut before = 0i32;
    let mut found = None;
    let mut current = dom.prev_sibling(node);
    while let Some(sibling) = current {
        if counts(sibling) {
            before += 1;
            found = known(sibling);
        }
        if found.is_some() {
            break;
        }
        current = dom.prev_sibling(sibling);
    }
    let position = match found {
        Some(position) if from_start => position + before,
        Some(position) => position - before,
        None if from_start => before + 1,
        None => {
            let next = std::iter::successors(dom.next_sibling(node), |&n| dom.next_sibling(n));
            next.filter(|&sibling| counts(sibling)).count() as i32 + 1
        }
    };
    if let Some(cache) = cache {
        cache.store(node, key, position);
    }
    position
}

#[cold]
#[inline(never)]
fn match_of<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    if list.is_empty() {
        return false;
    }
    let key = list.as_ptr() as usize;
    let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
    let known = cache
        .as_deref()
        .and_then(|cache| cache.attempt(node, key, scope));
    if let Some(known) = known {
        return known;
    }
    let matched = matches_any(dom, node, list, ctx, cache.as_deref_mut());
    if let Some(cache) = cache {
        cache.remember(node, key, scope, matched);
    }
    matched
}

#[cold]
#[inline(never)]
fn match_nth<D: DomView>(
    dom: &D,
    node: NodeId,
    kind: NthKind,
    anb: AnPlusB,
    of: Option<&[Sel]>,
    ctx: &Ctx,
    mut cache: Option<&mut MatchCache>,
) -> bool {
    let node_ok = of.is_none_or(|list| match_of(dom, node, list, ctx, cache.as_deref_mut()));
    if !node_ok {
        return false;
    }
    let forward = matches!(kind, NthKind::Child | NthKind::OfType);
    let by_type = matches!(kind, NthKind::OfType | NthKind::LastOfType);
    let tag = dom.tag_name(node);
    let mut index = 1i32;
    let mut current = sibling_step(dom, node, !forward);
    while let Some(sibling) = current {
        if sibling_counts(dom, sibling, node, by_type, tag)
            && of.is_none_or(|list| match_of(dom, sibling, list, ctx, cache.as_deref_mut()))
        {
            index += 1;
        }
        current = sibling_step(dom, sibling, !forward);
    }
    anb.matches(index)
}

/// Compares the leading byte inline so a mismatch does not call `memcmp`.
#[inline(always)]
fn str_eq(actual: &str, expected: &str) -> bool {
    let (actual, expected) = (actual.as_bytes(), expected.as_bytes());
    actual.len() == expected.len() && actual.first() == expected.first() && actual == expected
}

#[inline(always)]
fn eq(actual: &str, expected: &str, ci: bool) -> bool {
    if ci {
        eq_ascii_icase(actual, expected)
    } else {
        str_eq(actual, expected)
    }
}

fn attr_starts(actual: &str, expected: &str, ci: bool) -> bool {
    if actual.len() < expected.len() {
        return false;
    }
    actual
        .get(..expected.len())
        .is_some_and(|p| eq(p, expected, ci))
}

fn attr_ends(actual: &str, expected: &str, ci: bool) -> bool {
    if actual.len() < expected.len() {
        return false;
    }
    let start = actual.len() - expected.len();
    actual.get(start..).is_some_and(|p| eq(p, expected, ci))
}

fn attr_contains(actual: &str, expected: &str, ci: bool) -> bool {
    if ci {
        return contains_ignore_ascii_case(actual.as_bytes(), expected.as_bytes());
    }
    if expected.len() > SHORT_NEEDLE_MAX {
        return actual.contains(expected);
    }
    contains_short(actual.as_bytes(), expected.as_bytes())
}

/// Longest text that is searched for directly. `str::contains` sets up a searcher on every call,
/// which costs more than the search, but it stays linear for long needles.
const SHORT_NEEDLE_MAX: usize = 32;

fn contains_short(actual: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    let mut tail = actual;
    while let Some(index) = find_byte(tail, first) {
        let Some((_, after)) = tail.split_at_checked(index) else {
            return false;
        };
        let Some((_, rest_of_tail)) = after.split_first() else {
            return false;
        };
        if starts_with_short(rest_of_tail, rest) {
            return true;
        }
        tail = rest_of_tail;
    }
    false
}

/// Compares the leading byte inline so a mismatch does not call `memcmp`.
#[inline]
fn starts_with_short(actual: &[u8], rest: &[u8]) -> bool {
    let Some((&first, tail)) = rest.split_first() else {
        return true;
    };
    if actual.first() != Some(&first) {
        return false;
    }
    if tail.is_empty() {
        return true;
    }
    actual.get(1..).is_some_and(|after| after.starts_with(tail))
}

/// Finds the first `byte` in `haystack`, testing four bytes per step.
fn find_byte(haystack: &[u8], byte: u8) -> Option<usize> {
    let (chunks, tail) = haystack.as_chunks::<4>();
    let repeated = u32::from_le_bytes([byte; 4]);
    for (index, chunk) in chunks.iter().enumerate() {
        let bits = u32::from_le_bytes(*chunk) ^ repeated;
        let zero = bits.wrapping_sub(0x0101_0101) & !bits & 0x8080_8080;
        if zero != 0 {
            return Some(index * 4 + zero.trailing_zeros() as usize / 8);
        }
    }
    tail.iter()
        .position(|&candidate| candidate == byte)
        .map(|index| chunks.len() * 4 + index)
}

#[cold]
#[inline(never)]
fn contains_ignore_ascii_case(actual: &[u8], needle: &[u8]) -> bool {
    actual
        .windows(needle.len().max(1))
        .any(|window| window.eq_ignore_ascii_case(needle))
}

#[inline]
pub(crate) fn eval_attr_matcher(
    op: AttrOp,
    expected: &str,
    case_insensitive: bool,
    actual: &str,
) -> bool {
    match op {
        AttrOp::Exists => true,
        AttrOp::Exact => eq(actual, expected, case_insensitive),
        AttrOp::Includes => actual
            .split_ascii_whitespace()
            .any(|part| eq(part, expected, case_insensitive)),
        AttrOp::DashMatch => {
            eq(actual, expected, case_insensitive)
                || (attr_starts(actual, expected, case_insensitive)
                    && actual.as_bytes().get(expected.len()) == Some(&b'-'))
        }
        AttrOp::Prefix => !expected.is_empty() && attr_starts(actual, expected, case_insensitive),
        AttrOp::Suffix => !expected.is_empty() && attr_ends(actual, expected, case_insensitive),
        AttrOp::Substring => {
            !expected.is_empty() && attr_contains(actual, expected, case_insensitive)
        }
    }
}

#[cold]
#[inline(never)]
fn match_attr<D: DomView>(dom: &D, node: NodeId, attr: &AttrSelector) -> bool {
    let Some(actual) = dom.attr_value(node, &attr.name[..]) else {
        return false;
    };
    let expected = attr.value.as_deref().unwrap_or("");
    eval_attr_matcher(attr.op, expected, attr.case_insensitive, actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::TestDom;
    use crate::limits::StyleLimits;

    fn parse(input: &str) -> Sel {
        let mut list = crate::selectors::parse_selector_list(input, &StyleLimits::default())
            .expect("selector parses");
        assert_eq!(list.selectors.len(), 1);
        list.selectors.remove(0)
    }

    #[test]
    fn one_branch_lists_match_like_the_expanded_list() {
        let mut dom = TestDom::new();
        let outer = dom.create_element("div");
        dom.set_attr(outer, "class", "outer");
        dom.append_child(dom.root(), outer);
        let node = dom.create_element("span");
        dom.set_attr(node, "class", "hit");
        dom.append_child(outer, node);
        let cases = [
            (":where(.hit)", ":where(.hit, .miss)", true),
            (":is(.hit)", ":is(.hit, .miss)", true),
            ("span:not(.hit)", "span:not(.hit, .miss)", false),
            (
                ":where(.outer > .hit)",
                ":where(.outer > .hit, .miss)",
                true,
            ),
            (":is(.miss)", ":is(.miss, .none)", false),
        ];
        let ctx = Ctx::default();
        let mut cache = MatchCache::default();
        for (single, multi, want) in cases {
            let one = parse(single);
            let many = parse(multi);
            let plain = matches_selector(&dom, node, &one, &ctx);
            assert_eq!(plain, want, "{single}");
            let cached = matches_selector_with_has_cache(&dom, node, &one, &ctx, &mut cache);
            assert_eq!(cached, want, "{single} with cache");
            let expanded = matches_selector(&dom, node, &many, &ctx);
            assert_eq!(expanded, want, "{multi}");
        }
    }

    #[test]
    fn eval_attr_matcher_covers_every_op_and_case_mode() {
        let cases = [
            (AttrOp::Exists, "a", "a", false, true),
            (AttrOp::Exists, "a", "b", true, true),
            (AttrOp::Exact, "abc", "abc", false, true),
            (AttrOp::Exact, "abc", "ABC", true, true),
            (AttrOp::Includes, "b", "a b c", false, true),
            (AttrOp::Includes, "B", "a b c", true, true),
            (AttrOp::DashMatch, "en", "en-US", false, true),
            (AttrOp::DashMatch, "EN", "en-US", true, true),
            (AttrOp::DashMatch, "en", "english", false, false),
            (AttrOp::DashMatch, "", "", false, true),
            (AttrOp::DashMatch, "", "-x", false, true),
            (AttrOp::DashMatch, "", "x", false, false),
            (AttrOp::Prefix, "ab", "abc", false, true),
            (AttrOp::Prefix, "AB", "abc", true, true),
            (AttrOp::Suffix, "bc", "abc", false, true),
            (AttrOp::Suffix, "BC", "abc", true, true),
            (AttrOp::Substring, "b", "abc", false, true),
            (AttrOp::Substring, "B", "abc", true, true),
            (AttrOp::Substring, "z", "abc", false, false),
            (AttrOp::Substring, "", "abc", false, false),
            (AttrOp::Prefix, "", "abc", false, false),
            (AttrOp::Suffix, "", "abc", false, false),
            (AttrOp::DashMatch, "", "abc", false, false),
            (AttrOp::Includes, "", "a b", false, false),
            (AttrOp::Includes, "b", "a\tb\nc", false, true),
            (AttrOp::DashMatch, "en", "en-", false, true),
            (AttrOp::Prefix, "abcdef", "abc", false, false),
            (AttrOp::Suffix, "abcdef", "abc", false, false),
            (AttrOp::Exact, "abc", "abd", false, false),
            (AttrOp::Substring, "language-", "class-abc", false, false),
        ];
        for (op, expected, actual, ci, want) in cases {
            assert_eq!(eval_attr_matcher(op, expected, ci, actual), want);
        }
    }

    #[test]
    fn short_needle_search_covers_chunk_edges_and_long_needles() {
        assert!(contains_short(b"abcdefgh", b"abc") && contains_short(b"abcdefgh", b"h"));
        assert!(contains_short(b"abcdefgh", b"efgh") && contains_short(b"aaaa", b"aaa"));
        assert!(contains_short(b"", b"") && contains_short(b"abc", b""));
        assert!(!contains_short(b"abcdefgh", b"abcdefghi") && !contains_short(b"abc", b"abcd"));
        assert!(!contains_short(b"abcdefgh", b"bcdz") && !contains_short(b"", b"a"));
        assert!(!contains_short(b"abcabcabc", b"cabd"));
        let long = "needle-longer-than-the-short-limit-xyz";
        let with_long = "a needle-longer-than-the-short-limit-xyz b";
        assert!(attr_contains(with_long, long, false));
        assert!(!attr_contains("short", long, false));
        let haystack = b"abcdefghij";
        for &byte in haystack {
            let want = haystack.iter().position(|&b| b == byte);
            assert_eq!(find_byte(haystack, byte), want);
        }
        assert_eq!(find_byte(b"ab\0cd", 0), Some(2));
        assert_eq!(find_byte(&[0x80, 0x80, 0x01], 0x01), Some(2));
        assert_eq!(find_byte(b"abc", b'z'), None);
    }

    #[test]
    fn str_eq_matches_equality_including_empty_and_non_ascii() {
        assert!(str_eq("", "") && str_eq("abc", "abc") && str_eq("é", "é"));
        assert!(!str_eq("", "a") && !str_eq("abc", "abd") && !str_eq("abc", "ab"));
        assert!(!str_eq("é", "è") && !str_eq("e\u{301}", "é"));
    }

    #[test]
    fn has_sibling_chain_matches_and_skips_non_adjacent() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let a = dom.create_element("i");
        dom.set_attr(a, "class", "a");
        let b = dom.create_element("i");
        dom.set_attr(b, "class", "b");
        let c = dom.create_element("i");
        dom.set_attr(c, "class", "c");
        dom.append_child(root, a);
        dom.append_child(root, b);
        dom.append_child(root, c);
        let ctx = Ctx::default();
        assert!(matches_selector(&dom, a, &parse(".a:has(+ .b + .c)"), &ctx));
        assert!(!matches_selector(
            &dom,
            a,
            &parse(".a:has(+ .b + .x)"),
            &ctx
        ));
        assert!(!matches_selector(
            &dom,
            b,
            &parse(".b:has(+ .b + .c)"),
            &ctx
        ));
    }

    #[test]
    fn escaped_attr_strings_and_nth_without_space_match() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let p = dom.create_element("p");
        dom.append_child(root, p);
        let mut items = Vec::new();
        for _ in 0..2 {
            let item = dom.create_element("i");
            dom.set_attr(item, "class", "x");
            dom.append_child(p, item);
            items.push(item);
        }
        let node = dom.create_element("div");
        dom.set_attr(node, "x", "abc");
        dom.append_child(root, node);
        let ctx = Ctx::default();
        assert!(matches_selector(
            &dom,
            node,
            &parse("[x=\"\\61 bc\"]"),
            &ctx
        ));
        assert!(!matches_selector(&dom, node, &parse("[x=\"\\62\"]"), &ctx));
        assert!(matches_selector(
            &dom,
            items[1],
            &parse(":nth-child(2 of.x)"),
            &ctx
        ));
        assert!(!matches_selector(
            &dom,
            items[0],
            &parse(":nth-child(2 of.x)"),
            &ctx
        ));
    }

    #[test]
    fn quirks_mode_matches_ids_and_classes_case_insensitively() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "id", "Foo");
        dom.set_attr(node, "class", "Bar");
        dom.append_child(dom.root(), node);
        let ctx = Ctx::default();
        assert!(!matches_selector(&dom, node, &parse("#foo"), &ctx));
        dom.quirks_mode = true;
        assert!(matches_selector(&dom, node, &parse("#foo"), &ctx));
        assert!(matches_selector(&dom, node, &parse(".bar"), &ctx));
        assert!(!matches_selector(&dom, node, &parse(".baz"), &ctx));
    }

    #[test]
    fn short_searches_do_not_allocate_the_attempt_table() {
        let mut dom = TestDom::new();
        let mut node = dom.root();
        for _ in 0..40 {
            let div = dom.create_element("div");
            dom.append_child(node, div);
            node = div;
        }
        let ctx = Ctx::default();
        let mut cache = MatchCache::default();
        let short = parse("p div div");
        assert!(short.flags.needs_memo);
        assert!(!matches_selector_with_has_cache(
            &dom,
            dom.root(),
            &short,
            &ctx,
            &mut cache
        ));
        assert!(cache.attempts.is_empty());
        let long = parse(&format!("p{}", " div".repeat(12)));
        cache.begin_match(true);
        let scoped = Ctx {
            scope_root: Some(dom.root()),
            ..Ctx::default()
        };
        assert!(!match_ops(&dom, node, &long.ops, &scoped, Some(&mut cache)));
        assert_eq!(cache.attempts.len(), ATTEMPT_SLOTS);
        assert!(cache.attempt_count < 2_000, "{}", cache.attempt_count);
    }

    #[test]
    fn nested_has_and_nth_of_memoization_stays_bounded() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = dom.create_element("div");
        dom.set_attr(outer, "class", "r");
        dom.append_child(root, outer);
        let p = dom.create_element("p");
        dom.append_child(outer, p);
        let mut cur = outer;
        for _ in 0..24 {
            let div = dom.create_element("div");
            dom.append_child(cur, div);
            cur = div;
        }
        let ctx = Ctx::default();
        let has = format!(".r:has(p >{})", " div".repeat(16));
        assert!(!matches_selector(&dom, outer, &parse(&has), &ctx));
        let ul = dom.create_element("ul");
        dom.append_child(root, ul);
        let mut items = Vec::new();
        for _ in 0..12 {
            let li = dom.create_element("li");
            dom.set_attr(li, "class", "x");
            dom.append_child(ul, li);
            items.push(li);
        }
        let plain = dom.create_element("li");
        dom.append_child(ul, plain);
        let mut nested = String::from(".x");
        for _ in 0..8 {
            nested = format!(":nth-child(n of {nested})");
        }
        let selector = parse(&format!("li{nested}"));
        assert!(matches_selector(&dom, items[5], &selector, &ctx));
        assert!(!matches_selector(&dom, plain, &selector, &ctx));
    }

    #[test]
    fn combined_combinators_parts_and_ids_still_match() {
        let mut dom = TestDom::new();
        let outer = dom.create_element("div");
        dom.set_attr(outer, "class", "wrap");
        dom.set_attr(outer, "id", "main");
        dom.append_child(dom.root(), outer);
        let note = dom.create_element("p");
        dom.set_attr(note, "class", "note");
        dom.set_attr(note, "part", "label value");
        dom.append_child(outer, note);
        let inner = dom.create_element("em");
        dom.append_child(note, inner);
        let ctx = Ctx::default();
        let check = |node, input| matches_selector(&dom, node, &parse(input), &ctx);
        assert!(check(note, ".wrap > .note") && check(note, ".wrap .note"));
        assert!(check(note, "p.note") && check(note, "#main > .note"));
        assert!(check(note, "p::part(label)") && check(outer, "div#main"));
        assert!(check(outer, ".wrap:has(> .note)") && check(note, "p::after"));
        assert!(check(note, "div > p::after") && !check(inner, "p::after"));
        assert!(!check(note, ".wrap > .miss") && !check(note, "#mains > .note"));
        assert!(!check(note, "p::part(miss)") && !check(note, "div::part(label)"));
        assert!(!check(outer, ".wrap:has(> .miss)") && !check(outer, "div#mains"));
        assert!(!check(note, "span::after") && !check(note, "p + .note"));
    }

    fn chain_under(dom: &mut TestDom, parent: NodeId, depth: usize, class: &str) -> NodeId {
        let mut cur = parent;
        for _ in 0..depth {
            let div = dom.create_element("div");
            dom.set_attr(div, "class", class);
            dom.append_child(cur, div);
            cur = div;
        }
        cur
    }

    #[test]
    fn nested_is_combinator_chains_match_deep_dom() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let top = dom.create_element("div");
        dom.set_attr(top, "class", "a");
        dom.append_child(root, top);
        let hit_parent = chain_under(&mut dom, top, 40, "b c");
        let hit = dom.create_element("div");
        dom.set_attr(hit, "class", "d");
        dom.append_child(hit_parent, hit);

        let miss_top = dom.create_element("div");
        dom.set_attr(miss_top, "class", "b c");
        dom.append_child(root, miss_top);
        let miss_parent = chain_under(&mut dom, miss_top, 40, "b c");
        let miss = dom.create_element("div");
        dom.set_attr(miss, "class", "d");
        dom.append_child(miss_parent, miss);

        let selector = parse(":is(:is(.a .b) .c) .d");
        assert!(selector.flags.needs_memo);
        let ctx = Ctx::default();
        let mut cache = MatchCache::default();
        let hit_match = matches_selector_with_has_cache(&dom, hit, &selector, &ctx, &mut cache);
        assert!(hit_match);
        let miss_match = matches_selector_with_has_cache(&dom, miss, &selector, &ctx, &mut cache);
        assert!(!miss_match);
    }

    #[test]
    fn host_context_reuses_cache_on_deep_dom() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let x = dom.create_element("div");
        dom.set_attr(x, "class", "x");
        dom.append_child(root, x);
        let a = dom.create_element("span");
        dom.set_attr(a, "class", "a");
        dom.append_child(x, a);
        let hit = chain_under(&mut dom, x, 40, "z");

        let y = dom.create_element("div");
        dom.set_attr(y, "class", "y");
        dom.append_child(root, y);
        let b = dom.create_element("span");
        dom.set_attr(b, "class", "a");
        dom.append_child(y, b);
        let miss = chain_under(&mut dom, y, 40, "z");

        let selector = parse(":host-context(.x:has(.a))");
        let ctx = Ctx::default();
        let mut cache = MatchCache::default();
        let hit_match = matches_selector_with_has_cache(&dom, hit, &selector, &ctx, &mut cache);
        assert!(hit_match);
        let miss_match = matches_selector_with_has_cache(&dom, miss, &selector, &ctx, &mut cache);
        assert!(!miss_match);
    }

    #[test]
    fn has_cache_keys_include_scope_root_and_clear_resets_entries() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = dom.create_element("div");
        dom.append_child(root, outer);
        let hit = dom.create_element("span");
        dom.set_attr(hit, "class", "hit");
        dom.append_child(outer, hit);
        let selector = parse("div:has(.hit)");
        let list = selector
            .ops
            .iter()
            .find_map(|op| match op {
                SelectorOp::Has(list) => Some(&list[..]),
                _ => None,
            })
            .expect("has list");
        let scope_a = Ctx {
            scope_root: Some(outer),
            ..Ctx::default()
        };
        let scope_b = Ctx {
            scope_root: Some(hit),
            ..Ctx::default()
        };
        let mut cache = MatchCache::default();
        let key_a = (outer.0, list.as_ptr() as usize, Some(outer));
        let key_b = (outer.0, list.as_ptr() as usize, Some(hit));
        cache.has.insert(key_a, false);
        let matched = matches_selector_with_has_cache(&dom, outer, &selector, &scope_b, &mut cache);
        assert!(matched, "scope_b must not reuse scope_a's :has() result");
        assert_eq!(cache.has.get(&key_a), Some(&false));
        assert_eq!(cache.has.get(&key_b), Some(&true));
        let matched_a =
            matches_selector_with_has_cache(&dom, outer, &selector, &scope_a, &mut cache);
        assert!(!matched_a, "scope_a still sees its poisoned entry");
        cache.clear();
        assert!(cache.has.is_empty() && cache.facts.is_empty() && cache.attempts.is_empty());
        assert_eq!(cache.attempt_epoch, 0);
        let matched_after_clear =
            matches_selector_with_has_cache(&dom, outer, &selector, &scope_a, &mut cache);
        assert!(matched_after_clear, "clear() drops the poisoned entry");
    }
}
#[cfg(test)]
mod backtrack_tests {
    use super::*;
    use crate::dom::TestDom;
    use crate::limits::StyleLimits;
    fn parse(input: &str) -> Sel {
        let mut list = crate::selectors::parse_selector_list(input, &StyleLimits::default())
            .expect("selector parses");
        list.selectors.remove(0)
    }
    fn child(dom: &mut TestDom, parent: NodeId, tag: &str) -> NodeId {
        let node = dom.create_element(tag);
        dom.append_child(parent, node);
        node
    }
    #[test]
    fn deep_descendant_chain_aborts_without_hanging() {
        let mut dom = TestDom::new();
        let mut cur = dom.root();
        for _ in 0..100 {
            cur = child(&mut dom, cur, "div");
        }
        let selector = parse(&format!("{} span", "div ".repeat(100)));
        let ctx = Ctx {
            scope_root: Some(dom.root()),
            ..Ctx::default()
        };
        assert!(!matches_selector(&dom, cur, &selector, &ctx));
    }
    #[test]
    fn normal_descendant_and_sibling_selectors_still_match() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let h1 = child(&mut dom, root, "h1");
        let div = child(&mut dom, root, "div");
        let p = child(&mut dom, div, "p");
        let span = child(&mut dom, p, "span");
        let sibling_p = child(&mut dom, root, "p");
        let ctx = Ctx::default();
        assert!(matches_selector(&dom, span, &parse("div p span"), &ctx));
        assert!(matches_selector(&dom, sibling_p, &parse("h1 ~ p"), &ctx));
        assert!(!matches_selector(&dom, h1, &parse("h1 ~ p"), &ctx));
    }
}
