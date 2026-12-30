// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use super::directionality::is_rtl;
use crate::dom::DomView;
use crate::inline_vec::InlineVec;
use rustc_hash::FxHashSet;

type Ctx = MatchContext;
type Sel = CompiledSelector;
type NodeStack = InlineVec<NodeId, 16>;

const FACT_SLOTS_LOG2: u32 = 9;
const MAX_MATCH_DEPTH: u32 = 256;
/// Depth from which repeated nested `:is()` lists are remembered.
const MEMO_DEPTH: u32 = 4;

/// Something learned about `node`. `key` is the address of a selector tail or language, where
/// `value` says if the search from `node` upwards matched.
#[derive(Clone, Copy)]
struct Fact {
    node: u32,
    key: usize,
    scope: u32,
    value: i32,
}

/// Normal selectors finish within this many attempts and never allocate the table.
const FREE_ATTEMPTS: u32 = 64;

/// Match results that stay valid while neither the document nor the rules change.
#[derive(Default)]
pub struct MatchCache {
    has: rustc_hash::FxHashMap<(u32, usize, Option<NodeId>), bool>,
    facts: Vec<Fact>,
    /// The last anchor that failed each one-branch `:has()` list, and its scope root.
    has_failed: rustc_hash::FxHashMap<usize, (NodeId, Option<NodeId>)>,
    positions: rustc_hash::FxHashMap<(u32, usize, u32), i32>,
    attempts: rustc_hash::FxHashMap<(u32, usize, u32), bool>,
    /// Attempts of the current match. The map is used only after `FREE_ATTEMPTS` of them.
    attempt_count: u32,
    memo_enabled: bool,
    backtrack_depth: u32,
    /// Nested `:is()` results for one top-level match; keys are list pointers into the
    /// borrowed rule index, so they are cleared before the next match.
    is_memo: rustc_hash::FxHashMap<(u32, usize, u32), MatchResult>,
    /// The recursion guard ran out, so the current match has no answer and counts as failed.
    exhausted: bool,
}

impl MatchCache {
    /// Drops every memoized result so the cache can be reused on a new document or rule set.
    pub fn clear(&mut self) {
        self.has.clear();
        self.has_failed.clear();
        self.facts.clear();
        self.positions.clear();
        self.memo_enabled = false;
        self.backtrack_depth = 0;
        self.forget_match();
    }

    fn begin_match(&mut self, needs_memo: bool) {
        self.memo_enabled = needs_memo;
        // Everything that lives for one match raises the count.
        if self.attempt_count != 0 {
            self.forget_match();
        }
    }

    #[cold]
    #[inline(never)]
    fn forget_match(&mut self) {
        self.attempts.clear();
        self.is_memo.clear();
        self.attempt_count = 0;
        self.exhausted = false;
    }

    #[cold]
    #[inline(never)]
    fn run_out(&mut self) -> MatchResult {
        self.exhausted = true;
        self.attempt_count = self.attempt_count.max(1);
        MatchResult::Failed
    }

    /// Runs a match whose answer outlives the current one, so it must not see or set its state.
    fn isolated(&mut self, run: impl FnOnce(&mut Self) -> MatchResult) -> bool {
        let outer = std::mem::replace(&mut self.exhausted, false);
        let matched = run(self) == MatchResult::Matched && !self.exhausted;
        self.exhausted = outer;
        matched
    }

    fn is_memo_get(&self, node: NodeId, list: usize, scope: u32) -> Option<MatchResult> {
        self.is_memo.get(&(node.0, list, scope)).copied()
    }

    fn is_memo_put(&mut self, node: NodeId, list: usize, scope: u32, result: MatchResult) {
        if !self.exhausted {
            self.attempt_count = self.attempt_count.max(1);
            self.is_memo.insert((node.0, list, scope), result);
        }
    }

    fn attempt(&self, node: NodeId, key: usize, scope: u32) -> Option<bool> {
        if self.attempt_count <= FREE_ATTEMPTS {
            return None;
        }
        self.attempts.get(&(node.0, key, scope)).copied()
    }

    fn remember(&mut self, node: NodeId, key: usize, scope: u32, matched: bool) {
        if !self.memo_enabled {
            return;
        }
        self.attempt_count = self.attempt_count.saturating_add(1);
        if self.attempt_count <= FREE_ATTEMPTS {
            return;
        }
        self.attempts.insert((node.0, key, scope), matched);
    }

    fn slot(node: NodeId, key: usize, scope: u32) -> usize {
        let mixed = node.0.wrapping_mul(0x9e37_79b1) ^ ((key >> 3) as u32) ^ scope;
        (mixed.wrapping_mul(0x85eb_ca6b) >> (32 - FACT_SLOTS_LOG2)) as usize
    }

    fn fact(&self, node: NodeId, key: usize, scope: u32) -> Option<i32> {
        let fact = self.facts.get(Self::slot(node, key, scope))?;
        (fact.node == node.0 && fact.key == key && fact.scope == scope).then_some(fact.value)
    }

    fn store(&mut self, node: NodeId, key: usize, scope: u32, value: i32) {
        if self.facts.is_empty() {
            let empty = Fact {
                node: u32::MAX,
                key: 0,
                scope: 0,
                value: 0,
            };
            self.facts = vec![empty; 1 << FACT_SLOTS_LOG2];
        }
        if let Some(fact) = self.facts.get_mut(Self::slot(node, key, scope)) {
            *fact = Fact {
                node: node.0,
                key,
                scope,
                value,
            };
        }
    }

    pub(super) fn chain(&self, node: NodeId, tail: usize, scope: u32) -> Option<bool> {
        self.fact(node, tail, scope).map(|value| value != 0)
    }

    pub(super) fn store_chain(&mut self, node: NodeId, tail: usize, scope: u32, matched: bool) {
        self.store(node, tail, scope, i32::from(matched));
    }
}

/// How a match ended. `Failed` leaves an outer search free to try its next candidate; the
/// `No...` results say no candidate further up or back can match, so that search can stop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchResult {
    Matched,
    Failed,
    /// No ancestor of the node matches the rest of the selector.
    NoAncestors,
    /// No earlier sibling of the node matches the rest of the selector.
    NoSiblings,
}

/// Runs `f` under one more level of the recursion guard; `None` once the guard is spent.
fn with_depth<T, F: for<'b> FnOnce(&'b mut MatchCache) -> T>(
    cache: &mut MatchCache,
    f: F,
) -> Option<T> {
    if cache.backtrack_depth >= MAX_MATCH_DEPTH {
        return None;
    }
    cache.backtrack_depth += 1;
    let result = f(&mut *cache);
    cache.backtrack_depth -= 1;
    Some(result)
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
fn passes_ancestor_filter(masks: &[[u64; 2]], branch: usize, ctx: &Ctx) -> bool {
    match (masks.get(branch), &ctx.ancestor_filter) {
        (Some(mask), Some(filter)) => filter.matches_mask(*mask),
        _ => true,
    }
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
    matches_selector_inner(dom, node, sel, ctx, cache) == MatchResult::Matched && !cache.exhausted
}

fn matches_selector_inner<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    if !passes_doc_presence(sel, ctx) {
        return MatchResult::Failed;
    }
    matches_selector_ready(dom, node, sel, ctx, cache)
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
    matches_selector_ready(dom, node, sel, ctx, cache) == MatchResult::Matched && !cache.exhausted
}

/// False when the last compound of `sel` fails on `node` whatever the scope root is.
pub(crate) fn subject_can_match<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    let Some(subject) = sel.ops.split(is_combinator).next() else {
        return true;
    };
    if ops_refer_to_scope(subject) {
        return true;
    }
    cache.begin_match(sel.flags.needs_memo);
    dom.is_element(node)
        && match_compound(dom, node, subject, ctx, cache) == MatchResult::Matched
        && !cache.exhausted
}

#[inline]
fn matches_selector_ready<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    // Unhandled pseudo-elements match nothing.
    if sel.pseudo_element == Some(PseudoElement::Never) || !dom.is_element(node) {
        return MatchResult::Failed;
    }
    if sel.pseudo_element == Some(PseudoElement::Slotted)
        && (ctx.document_sheet || !dom.has_shadow_roots() || dom.assigned_slot(node).is_none())
    {
        return MatchResult::Failed;
    }
    match_complex(dom, node, &sel.ops, ctx, cache)
}

pub fn matches_selector_list<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &SelectorList,
    ctx: &Ctx,
) -> bool {
    let mut cache = MatchCache::default();
    matches_selector_list_with_cache(dom, node, list, ctx, &mut cache)
}

pub(crate) fn matches_selector_list_with_cache<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &SelectorList,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    let needs_memo = list.selectors.iter().any(|sel| sel.flags.needs_memo);
    cache.begin_match(needs_memo);
    list.selectors
        .iter()
        .any(|sel| cache.isolated(|cache| matches_selector_inner(dom, node, sel, ctx, cache)))
}

#[inline(always)]
pub(super) fn tree_parent<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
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
    cache: &mut MatchCache,
) -> bool {
    dom.is_element(node) && match_complex(dom, node, ops, ctx, cache) == MatchResult::Matched
}

fn is_combinator(op: &SelectorOp) -> bool {
    matches!(op, SelectorOp::Combinator(_))
}

/// Matches a compound and the combinators after it, reporting how far a failure reaches.
fn match_complex<D: DomView>(
    dom: &D,
    mut node: NodeId,
    mut ops: &[SelectorOp],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    if dom.has_shadow_roots() {
        let split = ops.iter().position(is_combinator).unwrap_or(ops.len());
        if let Some((prefix, rest)) = ops.split_at_checked(split) {
            let part_at = prefix
                .iter()
                .position(|op| matches!(op, SelectorOp::Part(_)));
            if let Some(part_at) = part_at {
                return match_part_complex(dom, node, prefix, part_at, rest, ctx, cache);
            }
        }
    }
    loop {
        if !dom.is_element(node) {
            return MatchResult::Failed;
        }
        let Some(split) = ops.iter().position(is_combinator) else {
            return match_compound(dom, node, ops, ctx, cache);
        };
        let Some((prefix, tail)) = ops.split_at_checked(split) else {
            return MatchResult::Failed;
        };
        let compound = match_compound(dom, node, prefix, ctx, cache);
        if compound != MatchResult::Matched {
            return compound;
        }
        let Some((SelectorOp::Combinator(comb), rest)) = tail.split_first() else {
            return MatchResult::Failed;
        };
        let chain = |siblings: bool, cache: &mut MatchCache| -> MatchResult {
            let step: fn(&D, NodeId) -> Option<NodeId> = if siblings {
                prev_element_sibling::<D>
            } else {
                parent_step::<D>
            };
            with_depth(cache, |cache| {
                match_chain(dom, node, rest, ctx, cache, step, siblings)
            })
            .unwrap_or_else(|| cache.run_out())
        };
        let next = match *comb {
            Combinator::Child => dom.parent(node),
            Combinator::Descendant => {
                let result = chain(false, cache);
                if result == MatchResult::Matched || shadow_host_match(dom, node, rest, ctx, cache)
                {
                    return MatchResult::Matched;
                }
                return result;
            }
            Combinator::NextSibling => prev_element_sibling(dom, node),
            Combinator::SubsequentSibling => return chain(true, cache),
        };
        let Some(next) = next else {
            return MatchResult::Failed;
        };
        node = next;
        ops = rest;
    }
}

fn parent_step<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    dom.parent_in_tree(node)
}

/// Offers the shadow host as the last candidate for a compound with `:host` or `:host-context`.
fn shadow_host_match<D: DomView>(
    dom: &D,
    node: NodeId,
    rest: &[SelectorOp],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    if !dom.has_shadow_roots() || rest.iter().any(is_combinator) || !has_host_pseudo(rest) {
        return false;
    }
    let Some(host) = shadow_tree_host(dom, node) else {
        return false;
    };
    match_ops(dom, host, rest, ctx, cache)
}

fn has_host_pseudo(ops: &[SelectorOp]) -> bool {
    let mut seen = FxHashSet::default();
    has_host_pseudo_inner(ops, &mut seen)
}

fn has_host_pseudo_inner(ops: &[SelectorOp], seen: &mut FxHashSet<usize>) -> bool {
    ops.iter().any(|op| match op {
        SelectorOp::Pseudo(PseudoClass::Host(_) | PseudoClass::HostContext(_)) => true,
        _ => nested_selector_list(op).is_some_and(|list| {
            if matches!(op, SelectorOp::Is(_)) && !seen.insert(list.as_ptr() as usize) {
                return false;
            }
            list.iter()
                .any(|selector| has_host_pseudo_inner(&selector.ops, seen))
        }),
    })
}

fn shadow_tree_host<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    loop {
        let Some(parent) = dom.parent(current) else {
            return dom
                .flat_parent(current)
                .filter(|host| dom.is_element(*host));
        };
        if dom.is_element(parent) {
            current = parent;
            continue;
        }
        return dom
            .parent(parent)
            .or_else(|| dom.flat_parent(parent))
            .filter(|host| dom.is_element(*host));
    }
}

#[inline(always)]
fn prev_element_sibling<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    element_sibling(dom, node, false)
}

/// Whether `ops` refer to the enclosing `:scope` or `&`. Inner lists answer from their flags.
pub(crate) fn ops_refer_to_scope(ops: &[SelectorOp]) -> bool {
    let refers = |list: &[Sel]| list.iter().any(|sel| sel.flags.refers_to_scope);
    ops.iter().any(|op| match op {
        SelectorOp::Pseudo(PseudoClass::Scope) | SelectorOp::Anchor => true,
        SelectorOp::Is(list) => refers(list),
        SelectorOp::Not(list) | SelectorOp::Has(list) => refers(list),
        SelectorOp::Pseudo(PseudoClass::Host(Some(list)) | PseudoClass::HostContext(list)) => {
            refers(list)
        }
        SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
            nth.of.as_ref().is_some_and(|list| refers(list))
        }
        _ => false,
    })
}

/// Looks for a match of `rest` along `step`, reusing what an earlier element found from there on.
/// `:scope` and `:has()` anchors change the answer, so those searches are not remembered.
/// `siblings` is true when `step` walks earlier siblings: a failure that no earlier sibling can
/// fix also rules out the remaining ones. An ancestor search stops only when no ancestor can match.
fn match_chain<D: DomView>(
    dom: &D,
    node: NodeId,
    rest: &[SelectorOp],
    ctx: &Ctx,
    cache: &mut MatchCache,
    step: fn(&D, NodeId) -> Option<NodeId>,
    siblings: bool,
) -> MatchResult {
    let exhausted = if siblings {
        MatchResult::NoSiblings
    } else {
        MatchResult::NoAncestors
    };
    let Some(first) = step(dom, node) else {
        return exhausted;
    };
    let tail = rest.as_ptr() as usize;
    let remember = ctx.scope_root.is_none() || !ops_refer_to_scope(rest);
    let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
    let mut matched = false;
    let mut outcome = exhausted;
    let mut current = Some(first);
    while let Some(candidate) = current {
        let known = if remember {
            cache.chain(candidate, tail, scope)
        } else {
            None
        };
        if let Some(known) = known {
            matched = known;
            if known {
                outcome = MatchResult::Matched;
            }
            break;
        }
        if let Some(known) = cache.attempt(candidate, tail, scope) {
            if known {
                matched = true;
                outcome = MatchResult::Matched;
                break;
            }
            current = step(dom, candidate);
            continue;
        }
        let hit = match_complex(dom, candidate, rest, ctx, cache);
        if cache.exhausted {
            return MatchResult::Failed;
        }
        let matched_here = hit == MatchResult::Matched;
        cache.remember(candidate, tail, scope, matched_here);
        if matched_here {
            matched = true;
            outcome = MatchResult::Matched;
            break;
        }
        if hit == MatchResult::NoAncestors || (siblings && hit == MatchResult::NoSiblings) {
            outcome = hit;
            break;
        }
        current = step(dom, candidate);
    }
    if remember {
        cache.store_chain(first, tail, scope, matched);
    }
    outcome
}

#[inline(always)]
fn result_of(matched: bool) -> MatchResult {
    if matched {
        MatchResult::Matched
    } else {
        MatchResult::Failed
    }
}

/// Compound matching for a node the caller already knows is an element.
#[inline(always)]
fn match_compound<D: DomView>(
    dom: &D,
    node: NodeId,
    ops: &[SelectorOp],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    for op in ops {
        let hit = match_op(dom, node, op, ctx, cache);
        if hit != MatchResult::Matched {
            return hit;
        }
    }
    MatchResult::Matched
}

fn match_op<D: DomView>(
    dom: &D,
    node: NodeId,
    op: &SelectorOp,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    let matched = match op {
        SelectorOp::Universal => true,
        SelectorOp::Tag { name, ns } => match_tag(dom, node, name, *ns),
        SelectorOp::Id(id) => {
            if dom.is_quirks_mode() {
                match_id_quirks(dom, node, id)
            } else {
                dom.id_str(node).is_some_and(|actual| str_eq(actual, id))
            }
        }
        SelectorOp::Class(class) => {
            if dom.is_quirks_mode() {
                match_class_quirks(dom, node, class)
            } else {
                dom.has_class(node, class, false)
            }
        }
        SelectorOp::Attr(attr) => match_attr(dom, node, attr),
        SelectorOp::Pseudo(PseudoClass::State(state)) => state_matches(dom, node, *state),
        SelectorOp::Pseudo(pseudo) => match_pseudo(dom, node, pseudo, ctx, cache),
        SelectorOp::Part(part) => match_part(dom, node, part),
        SelectorOp::Is(list) => return match_is(dom, node, list, ctx, cache),
        SelectorOp::Not(list) => match_not(dom, node, list, ctx, cache),
        SelectorOp::Has(list) => match_has(dom, node, list, ctx, cache),
        SelectorOp::Anchor => ctx.scope_root == Some(node),
        SelectorOp::Combinator(_) => false,
    };
    result_of(matched)
}

/// Quirks-mode id matching stays out of the hot `match_op` frame.
#[cold]
#[inline(never)]
fn match_id_quirks<D: DomView>(dom: &D, node: NodeId, id: &str) -> bool {
    dom.id_str(node)
        .is_some_and(|actual| eq_ascii_icase(actual, id))
}

/// Quirks-mode class matching stays out of the hot `match_op` frame.
#[cold]
#[inline(never)]
fn match_class_quirks<D: DomView>(dom: &D, node: NodeId, class: &str) -> bool {
    dom.has_class(node, class, true)
}

#[cold]
#[inline(never)]
fn match_has<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    let key = (
        node.as_usize() as u32,
        list.as_ptr() as usize,
        ctx.scope_root,
    );
    if let Some(&hit) = cache.has.get(&key) {
        return hit;
    }
    let list_key = (list.len() == 1).then_some(list.as_ptr() as usize);
    let result = list.iter().any(|rel| {
        with_depth(cache, |cache| {
            match_relative(dom, node, rel, ctx, cache, list_key)
        })
        .unwrap_or(false)
    });
    cache.has.insert(key, result);
    result
}

#[inline]
fn match_tag<D: DomView>(dom: &D, node: NodeId, name: &str, ns: NamespaceMatch) -> bool {
    if matches!(ns, NamespaceMatch::Any | NamespaceMatch::Unprefixed) && dom.is_html_document() {
        if name.is_empty() {
            return true;
        }
        return dom
            .tag_name(node)
            .is_some_and(|tag| eq_ascii_icase(tag, name));
    }
    match_tag_slow(dom, node, name, ns)
}

/// Namespace checks and non-HTML documents stay out of `match_op`'s hot tag arm.
#[cold]
#[inline(never)]
fn match_tag_slow<D: DomView>(dom: &D, node: NodeId, name: &str, ns: NamespaceMatch) -> bool {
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

/// Matches a compound with `::part()`: its other ops test the shadow host, the ops after
/// `::part()` and the part names test the element in the shadow tree.
#[cold]
#[inline(never)]
fn match_part_complex<D: DomView>(
    dom: &D,
    node: NodeId,
    prefix: &[SelectorOp],
    part_at: usize,
    rest: &[SelectorOp],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    if !dom.is_element(node) {
        return MatchResult::Failed;
    }
    let Some((host_ops, tail)) = prefix.split_at_checked(part_at) else {
        return MatchResult::Failed;
    };
    let Some((SelectorOp::Part(part), after)) = tail.split_first() else {
        return MatchResult::Failed;
    };
    let Some(host) = part_host(dom, node, part) else {
        return MatchResult::Failed;
    };
    for (target, ops) in [(node, after), (host, host_ops)] {
        let compound = match_compound(dom, target, ops, ctx, cache);
        if compound != MatchResult::Matched {
            return compound;
        }
    }
    match_complex(dom, host, rest, ctx, cache)
}

/// Cold: `::part()` selectors are rare, so the part scan stays out of `match_op`.
#[cold]
#[inline(never)]
fn match_part<D: DomView>(dom: &D, node: NodeId, part: &str) -> bool {
    part_host(dom, node, part).is_some()
}

/// The host in the document tree through which `node` is visible as `part`.
fn part_host<D: DomView>(dom: &D, node: NodeId, part: &str) -> Option<NodeId> {
    let Some(host) = shadow_part_host(dom, node) else {
        return nested_part_host(dom, node, part);
    };
    part.split_ascii_whitespace()
        .all(|name| dom.has_part(node, name))
        .then_some(host)
}

/// The host of the shadow tree `node` sits in directly, when that host is in the document tree.
fn shadow_part_host<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    direct_shadow_host(dom, node).and_then(|host| document_tree_host(dom, host))
}

fn direct_shadow_host<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    if !dom.has_shadow_roots() {
        return None;
    }
    let mut current = node;
    let host = loop {
        match dom.parent(current) {
            Some(parent) if dom.is_element(parent) => current = parent,
            Some(parent) if parent != dom.root() => break dom.parent(parent)?,
            Some(_) => return None,
            None if current == dom.root() => return None,
            None => break dom.flat_parent(current)?,
        }
    };
    dom.is_element(host).then_some(host)
}

fn document_tree_host<D: DomView>(dom: &D, host: NodeId) -> Option<NodeId> {
    let mut ancestor = host;
    loop {
        match dom.parent(ancestor) {
            Some(parent) if dom.is_element(parent) => ancestor = parent,
            Some(parent) => return (parent == dom.root()).then_some(host),
            None => return (ancestor == dom.root()).then_some(host),
        }
    }
}

/// A part in a nested shadow tree is visible outside only through each host's `exportparts`.
fn nested_part_host<D: DomView>(dom: &D, node: NodeId, part: &str) -> Option<NodeId> {
    let mut names: Vec<String> = dom
        .attr_value(node, "part")?
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return None;
    }
    let mut host = direct_shadow_host(dom, node)?;
    loop {
        let value = dom.attr_value(host, "exportparts")?;
        names = export_parts(value, &names)?;
        host = direct_shadow_host(dom, host)?;
        if let Some(doc_host) = document_tree_host(dom, host) {
            let matched = part
                .split_ascii_whitespace()
                .all(|want| names.iter().any(|name| name == want));
            return matched.then_some(doc_host);
        }
    }
}

fn export_parts(value: &str, names: &[String]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for entry in value.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (inner, outer) = match entry.split_once(':') {
            Some((inner, outer)) => (inner.trim(), outer.trim()),
            None => (entry, entry),
        };
        if inner.is_empty()
            || outer.is_empty()
            || inner.bytes().any(|b| b.is_ascii_whitespace())
            || outer.bytes().any(|b| b.is_ascii_whitespace())
        {
            continue;
        }
        if names.iter().any(|name| name == inner) {
            out.push(outer.to_owned());
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `:is()`/`:where()` stay out of `match_op` so its hot arms keep a small frame.
#[cold]
#[inline(never)]
fn match_is<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &IsList,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    match &**list {
        [_] if !passes_ancestor_filter(&list.branch_masks, 0, ctx) => MatchResult::Failed,
        [one] => {
            if cache.backtrack_depth < MEMO_DEPTH {
                return match_single_branch(dom, node, one, ctx, cache);
            }
            let key = list.as_ptr() as usize;
            let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
            if let Some(known) = cache.is_memo_get(node, key, scope) {
                return known;
            }
            let result = match_single_branch(dom, node, one, ctx, cache);
            cache.is_memo_put(node, key, scope, result);
            result
        }
        _ => matches_any(dom, node, list, &list.branch_masks, ctx, cache),
    }
}

/// `:not()` shares the `:is()` helpers; the outer selector already covers its presence.
#[cold]
#[inline(never)]
fn match_not<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    let result = match list {
        [one] if !passes_doc_presence(one, ctx) => return true,
        [one] => match_single_branch(dom, node, one, ctx, cache),
        _ => matches_any(dom, node, list, &[], ctx, cache),
    };
    result != MatchResult::Matched && !cache.exhausted
}

/// A one-branch `:is()`/`:where()` list; the outer selector already covers its presence.
#[cold]
#[inline(never)]
fn match_single_branch<D: DomView>(
    dom: &D,
    node: NodeId,
    sel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    with_depth(cache, |cache| {
        match_complex(dom, node, &sel.ops, ctx, cache)
    })
    .unwrap_or_else(|| cache.run_out())
}

#[cold]
#[inline(never)]
fn matches_any<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    masks: &[[u64; 2]],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    if cache.backtrack_depth < MEMO_DEPTH {
        cache.backtrack_depth += 1;
        let result = match_branches(dom, node, list, masks, ctx, cache);
        cache.backtrack_depth -= 1;
        return result;
    }
    let key = list.as_ptr() as usize;
    let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
    if let Some(known) = cache.is_memo_get(node, key, scope) {
        return known;
    }
    let result = with_depth(cache, |cache| {
        match_branches(dom, node, list, masks, ctx, cache)
    })
    .unwrap_or_else(|| cache.run_out());
    cache.is_memo_put(node, key, scope, result);
    result
}

/// Tries each branch of a selector list on `node`.
fn match_branches<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    masks: &[[u64; 2]],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> MatchResult {
    for (branch, sel) in list.iter().enumerate() {
        if !passes_doc_presence(sel, ctx) || !passes_ancestor_filter(masks, branch, ctx) {
            continue;
        }
        let result = match_complex(dom, node, &sel.ops, ctx, cache);
        if result == MatchResult::Matched || cache.exhausted {
            return result;
        }
    }
    MatchResult::Failed
}

/// The combinator linking a relative selector to its anchor, and where its inner ops end.
fn relative_tail(rel: &Sel) -> (Combinator, usize) {
    let inner_end = rel.ops.len().saturating_sub(2);
    match (rel.ops.last(), rel.ops.get(inner_end)) {
        (Some(SelectorOp::Anchor), Some(SelectorOp::Combinator(comb))) => (*comb, inner_end),
        (Some(SelectorOp::Anchor), _) => (Combinator::Descendant, inner_end),
        _ => (Combinator::Descendant, rel.ops.len()),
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

/// The next element whose search for the same `:has()` list includes all that `node` searches.
fn wider_has_anchor<D: DomView>(dom: &D, node: NodeId, comb: Combinator) -> Option<NodeId> {
    if comb == Combinator::Descendant {
        dom.parent(node).filter(|&parent| dom.is_element(parent))
    } else {
        prev_element_sibling(dom, node)
    }
}

/// True when the anchor at `wider` already failed. Otherwise moves `wider` one element out.
/// A descendant search takes one step per element it visits, so neither walk outgrows the other.
fn step_out<D: DomView>(
    dom: &D,
    comb: Combinator,
    has_key: Option<(usize, Option<NodeId>)>,
    wider: &mut Option<NodeId>,
    cache: &MatchCache,
) -> bool {
    let (Some((list, scope_root)), Some(node)) = (has_key, *wider) else {
        return false;
    };
    let answer = cache.has.get(&(node.0, list, scope_root)).copied();
    *wider = match answer {
        Some(_) => None,
        None => wider_has_anchor(dom, node, comb),
    };
    answer == Some(false)
}

#[cold]
#[inline(never)]
fn match_relative<D: DomView>(
    dom: &D,
    anchor: NodeId,
    rel: &Sel,
    ctx: &Ctx,
    cache: &mut MatchCache,
    list_key: Option<usize>,
) -> bool {
    if !passes_doc_presence(rel, ctx) {
        return false;
    }
    let mut sub = ctx.clone();
    sub.scope_root = Some(anchor);
    sub.ancestor_filter = None;
    let (comb, inner_end) = relative_tail(rel);
    let inner_ops = rel.ops.get(..inner_end).unwrap_or(&[]);
    let inner = inner_ops.iter().any(is_combinator);
    let sibling_inner = inner_ops.iter().any(|op| {
        matches!(
            op,
            SelectorOp::Combinator(Combinator::NextSibling | Combinator::SubsequentSibling)
        )
    });
    if comb == Combinator::NextSibling && !inner {
        let Some(sibling) = element_sibling(dom, anchor, true) else {
            return false;
        };
        return cache.isolated(|cache| matches_selector_inner(dom, sibling, rel, &sub, cache));
    }
    let fixed_next = comb == Combinator::NextSibling
        && inner_ops.iter().all(|op| {
            !is_combinator(op) || matches!(op, SelectorOp::Combinator(Combinator::NextSibling))
        });
    if fixed_next {
        let steps = inner_ops
            .iter()
            .filter(|op| matches!(op, SelectorOp::Combinator(Combinator::NextSibling)))
            .count()
            + 1;
        let mut current = Some(anchor);
        for _ in 0..steps {
            current = current.and_then(|node| element_sibling(dom, node, true));
        }
        let Some(node) = current else {
            return false;
        };
        return cache.isolated(|cache| matches_selector_inner(dom, node, rel, &sub, cache));
    }
    let descends_inner = inner_ops.iter().any(|op| {
        matches!(
            op,
            SelectorOp::Combinator(Combinator::Child | Combinator::Descendant)
        )
    });
    let descend = comb == Combinator::Descendant || descends_inner;
    let propagate = !ops_refer_to_scope(inner_ops)
        && (comb == Combinator::Descendant || (comb == Combinator::SubsequentSibling && !descend));
    let list_key = list_key.filter(|_| propagate);
    let has_key = list_key.map(|key| (key, ctx.scope_root));
    let mut wider = has_key.and_then(|_| wider_has_anchor(dom, anchor, comb));
    // Siblings are all collected below, so look through every earlier one first.
    while comb == Combinator::SubsequentSibling && wider.is_some() {
        if step_out(dom, comb, has_key, &mut wider, cache) {
            return false;
        }
    }
    // Matching outwards from a descendant: the anchor that just failed has nothing below it.
    let searched = list_key
        .filter(|_| !inner)
        .and_then(|key| cache.has_failed.get(&key).copied());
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
    while let Some(node) = stack.pop() {
        if step_out(dom, comb, has_key, &mut wider, cache) {
            return false;
        }
        if cache.isolated(|cache| matches_selector_inner(dom, node, rel, &sub, cache)) {
            return true;
        }
        if descend && searched != Some((node, ctx.scope_root)) {
            push_element_children(dom, node, &mut stack);
        }
    }
    if let Some(key) = list_key {
        cache.has_failed.insert(key, (anchor, ctx.scope_root));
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
    cache: &mut MatchCache,
) -> bool {
    match pseudo {
        PseudoClass::Root => is_root(dom, node),
        PseudoClass::Empty => match_empty(dom, node),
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
        PseudoClass::Host(_) | PseudoClass::HostContext(_) if ctx.document_sheet => false,
        PseudoClass::Host(list) => match_host(
            dom,
            node,
            list.as_deref().map(SelectorSlice::as_slice),
            ctx,
            cache,
        ),
        PseudoClass::HostContext(list) => {
            host_context_matches(dom, node, list.as_slice(), ctx, cache)
        }
        PseudoClass::State(state) => state_matches(dom, node, *state),
        PseudoClass::AnyLink => {
            let mask = ElementState::LINK.0 | ElementState::VISITED.0;
            (dom.element_state(node).0 & mask) != 0
        }
        PseudoClass::Lang(lang) => match_lang(dom, node, lang.as_str(), cache),
        PseudoClass::Dir(dir) => dir.is_some_and(|rtl| is_rtl(dom, node, cache) == rtl),
        PseudoClass::Nth(nth) => {
            let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
            match nth.of.as_deref().map(SelectorSlice::as_slice) {
                None => nth
                    .anb
                    .matches(nth_position(dom, node, nth.kind, scope, cache)),
                Some(list) => {
                    match_of(dom, node, list, ctx, cache)
                        && nth
                            .anb
                            .matches(nth_of_position(dom, node, nth.kind, list, ctx, cache))
                }
            }
        }
    }
}

#[cold]
#[inline(never)]
fn match_host<D: DomView>(
    dom: &D,
    node: NodeId,
    list: Option<&[Sel]>,
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    dom.shadow_host(node).is_some()
        && list.is_none_or(|l| cache.isolated(|cache| matches_any(dom, node, l, &[], ctx, cache)))
}

#[inline(never)]
/// The document root element. A shadow tree's top element is not one: its shadow root has a host.
pub(crate) fn is_root<D: DomView>(dom: &D, node: NodeId) -> bool {
    dom.parent(node).is_none_or(|parent| {
        !dom.is_element(parent) && !dom.parent(parent).is_some_and(|host| dom.is_element(host))
    })
}

#[inline(always)]
fn sibling_step<D: DomView>(dom: &D, node: NodeId, forward: bool) -> Option<NodeId> {
    if forward {
        dom.next_sibling(node)
    } else {
        dom.prev_sibling(node)
    }
}

/// Keeps the sibling walk out of `match_pseudo`'s dispatch frame.
#[inline(never)]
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

#[inline]
fn state_matches<D: DomView>(dom: &D, node: NodeId, state: ElementState) -> bool {
    if state == ElementState::VISITED {
        return false;
    }
    dom.element_state(node).contains(state)
}

#[cold]
#[inline(never)]
fn host_context_matches<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    if dom.shadow_host(node).is_none() {
        return false;
    }
    let mut current = Some(node);
    while let Some(candidate) = current {
        if cache.isolated(|cache| matches_any(dom, candidate, list, &[], ctx, cache)) {
            return true;
        }
        current = tree_parent(dom, candidate);
    }
    false
}

/// Keeps the child scan of `:empty` out of `match_pseudo`'s dispatch frame.
#[cold]
#[inline(never)]
fn match_empty<D: DomView>(dom: &D, node: NodeId) -> bool {
    dom.is_empty_for_pseudo(node)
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
fn match_lang<D: DomView>(dom: &D, node: NodeId, lang: &str, cache: &mut MatchCache) -> bool {
    let tail = lang.as_ptr() as usize;
    let scope = u32::MAX;
    let mut matched = false;
    let mut current = Some(node);
    while let Some(candidate) = current {
        if let Some(value) = dom.lang_value(candidate) {
            matched = lang_matches(value, lang);
            break;
        }
        current = tree_parent(dom, candidate);
        let known = current.and_then(|parent| cache.chain(parent, tail, scope));
        if let Some(known) = known {
            matched = known;
            break;
        }
    }
    if let Some(parent) = tree_parent(dom, node) {
        if dom.lang_value(node).is_none() {
            cache.store_chain(parent, tail, scope, matched);
        }
    }
    matched
}

/// Position keys count down from the top, where no selector can be allocated.
fn nth_key(kind: NthKind) -> usize {
    usize::MAX - kind as usize
}

/// 1-based position among the siblings that `kind` counts, from the start or from the end.
#[inline(never)]
fn nth_position<D: DomView>(
    dom: &D,
    node: NodeId,
    kind: NthKind,
    scope: u32,
    cache: &mut MatchCache,
) -> i32 {
    let from_start = matches!(kind, NthKind::Child | NthKind::OfType);
    let by_type = matches!(kind, NthKind::OfType | NthKind::LastOfType);
    let tag = dom.tag_name(node);
    let counts =
        |sibling: NodeId, _: &mut MatchCache| sibling_counts(dom, sibling, node, by_type, tag);
    position_among(dom, node, nth_key(kind), scope, from_start, cache, counts)
}

/// 1-based position among the siblings that match an `of` list, which only child kinds take.
#[cold]
#[inline(never)]
fn nth_of_position<D: DomView>(
    dom: &D,
    node: NodeId,
    kind: NthKind,
    list: &[Sel],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> i32 {
    // Odd, so it never equals the address of a selector part.
    let list_key = list.as_ptr() as usize + 1;
    let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
    let counts = |sibling: NodeId, cache: &mut MatchCache| {
        dom.is_element(sibling) && match_of(dom, sibling, list, ctx, cache)
    };
    position_among(
        dom,
        node,
        list_key,
        scope,
        kind == NthKind::Child,
        cache,
        counts,
    )
}

/// Counts back only to the nearest sibling with a known position, so long lists stay linear.
#[inline(always)]
fn position_among<D: DomView>(
    dom: &D,
    node: NodeId,
    key: usize,
    scope: u32,
    from_start: bool,
    cache: &mut MatchCache,
    counts: impl Fn(NodeId, &mut MatchCache) -> bool,
) -> i32 {
    if let Some(position) = cache.positions.get(&(node.0, key, scope)).copied() {
        return position;
    }
    let mut before = 0i32;
    let mut found = None;
    let mut current = dom.prev_sibling(node);
    while let Some(sibling) = current {
        if counts(sibling, cache) {
            before += 1;
            found = cache.positions.get(&(sibling.0, key, scope)).copied();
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
            let mut after = 0i32;
            let mut next = dom.next_sibling(node);
            while let Some(sibling) = next {
                if counts(sibling, cache) {
                    after += 1;
                }
                next = dom.next_sibling(sibling);
            }
            after + 1
        }
    };
    cache.positions.insert((node.0, key, scope), position);
    position
}

#[cold]
#[inline(never)]
fn match_of<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &[Sel],
    ctx: &Ctx,
    cache: &mut MatchCache,
) -> bool {
    if list.is_empty() {
        return false;
    }
    let key = list.as_ptr() as usize;
    let scope = ctx.scope_root.map_or(u32::MAX, |node| node.0);
    if let Some(known) = cache.attempt(node, key, scope) {
        return known;
    }
    let matched = cache.isolated(|cache| matches_any(dom, node, list, &[], ctx, cache));
    cache.remember(node, key, scope, matched);
    matched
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
    actual.first() == Some(&first) && actual.get(1..).is_some_and(|after| after.starts_with(tail))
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
pub(crate) fn eval_attr_matcher(op: AttrOp, expected: &str, ci: bool, actual: &str) -> bool {
    match op {
        AttrOp::Exists => true,
        AttrOp::Exact if !ci => str_eq(actual, expected),
        AttrOp::Exact if actual.len() != expected.len() => false,
        // Every other test needs a value at least as long as the text it looks for.
        _ if actual.len() < expected.len() => false,
        _ => eval_attr_slow(op, expected, ci, actual),
    }
}

#[cold]
#[inline(never)]
fn eval_attr_slow(op: AttrOp, expected: &str, ci: bool, actual: &str) -> bool {
    match op {
        AttrOp::Exact => eq_ascii_icase(actual, expected),
        AttrOp::Includes => actual
            .split_ascii_whitespace()
            .any(|part| eq(part, expected, ci)),
        AttrOp::DashMatch => {
            eq(actual, expected, ci)
                || (attr_starts(actual, expected, ci)
                    && actual.as_bytes().get(expected.len()) == Some(&b'-'))
        }
        AttrOp::Prefix => !expected.is_empty() && attr_starts(actual, expected, ci),
        AttrOp::Suffix => !expected.is_empty() && attr_ends(actual, expected, ci),
        AttrOp::Substring => !expected.is_empty() && attr_contains(actual, expected, ci),
        AttrOp::Exists => true,
    }
}

/// Whether `name` can be one class: it is not empty and has no spaces.
fn is_class_name(name: &str) -> bool {
    !name.is_empty() && !name.bytes().any(|byte| byte.is_ascii_whitespace())
}

#[cold]
#[inline(never)]
fn match_attr<D: DomView>(dom: &D, node: NodeId, attr: &AttrSelector) -> bool {
    // `[class~=name]` asks what `.name` does, but always with exact case.
    if attr.op == AttrOp::Includes && !attr.case_insensitive && &attr.name[..] == "class" {
        let name = attr.value.as_deref().unwrap_or("");
        return is_class_name(name) && dom.has_class(node, name, false);
    }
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
    use crate::test_support::CountingDom as ShadowView;

    fn parse(input: &str) -> Sel {
        let mut list = crate::selectors::parse_selector_list(input, &StyleLimits::default())
            .expect("selector parses");
        assert_eq!(list.selectors.len(), 1);
        list.selectors.remove(0)
    }

    fn element(dom: &mut TestDom, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let node = dom.create_element(tag);
        for &(name, value) in attrs {
            dom.set_attr(node, name, value);
        }
        dom.append_child(parent, node);
        node
    }

    fn matches_with<D: DomView>(dom: &D, node: NodeId, input: &str) -> bool {
        matches_selector(dom, node, &parse(input), &Ctx::default())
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
        for _ in 0..100 {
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
        let long = parse(&format!("p > div{}", " div".repeat(11)));
        cache.begin_match(true);
        let scoped = Ctx {
            scope_root: Some(dom.root()),
            ..Ctx::default()
        };
        assert!(!match_ops(&dom, node, &long.ops, &scoped, &mut cache));
        assert!(!cache.attempts.is_empty());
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
        assert!(!check(note, "p::part(label)") && check(outer, "div#main"));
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

    fn nested_is_chain(levels: usize, step: &str, leaf: &str) -> Sel {
        let limits = StyleLimits::default();
        let names = crate::selectors::NamespaceMap::default();
        let mut parent = crate::selectors::NestingParent::from_selectors(
            crate::selectors::parse_selector_list(".a, #b", &limits)
                .expect("base")
                .selectors,
            None,
        );
        for _ in 0..levels {
            let mut child = Vec::new();
            crate::selectors::parse_selector_list_nesting_into(
                step, &limits, &names, &parent, &mut child,
            )
            .expect("nested");
            let next = crate::selectors::NestingParent::from_selectors(child, Some(&parent));
            parent = next;
        }
        let mut selectors = Vec::new();
        crate::selectors::parse_selector_list_nesting_into(
            leaf,
            &limits,
            &names,
            &parent,
            &mut selectors,
        )
        .expect("leaf");
        selectors.remove(0)
    }

    #[test]
    fn nested_shared_is_lists_match_in_linear_time() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let hit = element(&mut dom, root, "div", &[("class", "a c")]);
        let miss = element(&mut dom, root, "div", &[("class", "c")]);
        let ctx = Ctx::default();
        for step in ["&, &", "&&"] {
            let deep = nested_is_chain(60, step, "&.c");
            assert!(matches_selector(&dom, hit, &deep, &ctx), "{step}");
            assert!(!matches_selector(&dom, miss, &deep, &ctx), "{step}");
            let five = nested_is_chain(5, step, "&.c");
            let flat = |node| {
                matches_selector(&dom, node, &parse(".a.c"), &ctx)
                    || matches_selector(&dom, node, &parse("#b.c"), &ctx)
            };
            for node in [hit, miss] {
                assert_eq!(
                    matches_selector(&dom, node, &five, &ctx),
                    flat(node),
                    "{step}"
                );
            }
        }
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

        let view = ShadowView {
            shadow_host_all: true,
            ..ShadowView::new(&dom)
        };
        let selector = parse(":host-context(.x:has(.a))");
        let ctx = Ctx::default();
        let mut cache = MatchCache::default();
        let hit_match = matches_selector_with_has_cache(&view, hit, &selector, &ctx, &mut cache);
        assert!(hit_match);
        let miss_match = matches_selector_with_has_cache(&view, miss, &selector, &ctx, &mut cache);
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
        let matched_after_clear =
            matches_selector_with_has_cache(&dom, outer, &selector, &scope_a, &mut cache);
        assert!(matched_after_clear, "clear() drops the poisoned entry");
    }

    #[test]
    fn nth_last_of_counts_only_matching_siblings_from_the_end() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = dom.create_element("ul");
        dom.append_child(root, ul);
        let mut items = Vec::new();
        for _ in 0..4 {
            let li = dom.create_element("li");
            dom.set_attr(li, "class", "x");
            dom.append_child(ul, li);
            items.push(li);
        }
        let plain = dom.create_element("li");
        dom.append_child(ul, plain);
        let ctx = Ctx::default();
        let first_from_end = parse(":nth-last-child(1 of .x)");
        assert!(matches_selector(&dom, items[3], &first_from_end, &ctx));
        assert!(!matches_selector(&dom, items[2], &first_from_end, &ctx));
        assert!(!matches_selector(&dom, plain, &first_from_end, &ctx));
        let second_from_end = parse(":nth-last-child(2 of .x)");
        assert!(matches_selector(&dom, items[2], &second_from_end, &ctx));
        assert!(!matches_selector(&dom, items[3], &second_from_end, &ctx));
    }

    #[test]
    fn lang_matching_folds_only_ascii_case() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let non_ascii = dom.create_element("div");
        dom.set_attr(non_ascii, "lang", "én");
        dom.append_child(root, non_ascii);
        let ascii = dom.create_element("div");
        dom.set_attr(ascii, "lang", "EN-us");
        dom.append_child(root, ascii);
        let ctx = Ctx::default();
        assert!(matches_selector(&dom, non_ascii, &parse(":lang(én)"), &ctx));
        assert!(!matches_selector(
            &dom,
            non_ascii,
            &parse(":lang(ÉN)"),
            &ctx
        ));
        assert!(matches_selector(&dom, ascii, &parse(":lang(en)"), &ctx));
        assert!(!matches_selector(&dom, ascii, &parse(":lang(e)"), &ctx));
    }

    #[test]
    fn has_cache_grows_with_the_document() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        let span = dom.create_element("span");
        dom.append_child(root, parent);
        dom.append_child(parent, span);
        let ctx = Ctx::default();
        let mut cache = MatchCache::default();
        for i in 0..4_096 {
            cache.has.insert((i as u32, i, None), false);
        }
        assert!(matches_selector_with_has_cache(
            &dom,
            parent,
            &parse("div:has(span)"),
            &ctx,
            &mut cache
        ));
        assert_eq!(cache.has.len(), 4_097);
    }

    #[test]
    fn nth_of_has_sibling_scan_keeps_its_results() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = element(&mut dom, root, "ul", &[]);
        let mut items = Vec::new();
        for _ in 0..100 {
            items.push(element(&mut dom, ul, "li", &[]));
        }
        let view = ShadowView::new(&dom);
        let sel = parse("li:nth-child(n of :has(~ .miss))");
        let mut cache = MatchCache::default();
        for i in 0..4_096 {
            cache.has.insert((i as u32, i, None), false);
        }
        let ctx = Ctx::default();
        for &li in &items {
            assert!(!matches_selector_with_has_cache(
                &view, li, &sel, &ctx, &mut cache
            ));
        }
        assert!(matches_with(&dom, items[1], "li:nth-child(2)"));
    }

    #[test]
    fn has_next_chain_and_failed_scans_stay_linear() {
        let work = |n: usize| -> (usize, bool) {
            let mut dom = TestDom::new();
            let root = dom.root();
            let ul = element(&mut dom, root, "ul", &[]);
            let mut items = Vec::new();
            for _ in 0..n {
                items.push(element(&mut dom, ul, "li", &[]));
            }
            element(&mut dom, ul, "span", &[("class", "rare")]);
            let view = ShadowView::new(&dom);
            let next = parse("li:has(+ li + .rare)");
            let miss = parse("li:has(~ .miss)");
            let mut cache = MatchCache::default();
            let mut ok = true;
            for (index, &li) in items.iter().enumerate() {
                ok &=
                    matches_selector_with_has_cache(&view, li, &next, &Ctx::default(), &mut cache)
                        == (index + 2 == n);
                ok &=
                    !matches_selector_with_has_cache(&view, li, &miss, &Ctx::default(), &mut cache);
            }
            (view.calls.get(), ok)
        };
        let (c1, ok1) = work(100);
        let (c2, ok2) = work(200);
        assert!(ok1 && ok2);
        assert!(
            c2 <= c1 * 2 + 64,
            "quadratic :has: 100 -> {c1}, 200 -> {c2}"
        );
    }

    #[test]
    fn failed_has_searches_are_reused_inwards_and_outwards() {
        let work = |n: usize| {
            let mut dom = TestDom::new();
            let root = dom.root();
            let leaf = chain_under(&mut dom, root, n, "a");
            element(&mut dom, leaf, "p", &[]);
            let view = ShadowView::new(&dom);
            let mut cache = MatchCache::default();
            let ctx = Ctx::default();
            let outwards = parse(".a:has(.miss) .a");
            assert!(!matches_selector_with_has_cache(
                &view, leaf, &outwards, &ctx, &mut cache
            ));
            let found = parse(".a:has(p)");
            assert!(matches_selector_with_has_cache(
                &view, leaf, &found, &ctx, &mut cache
            ));
            view.calls.get()
        };
        let (short, long) = (work(100), work(200));
        assert!(long <= short * 2 + 64, "100 -> {short}, 200 -> {long}");
    }

    #[test]
    fn depth_exhaustion_inside_not_fails_closed() {
        let mut dom = TestDom::new();
        let mut cur = dom.root();
        for _ in 0..MAX_MATCH_DEPTH + 4 {
            cur = element(&mut dom, cur, "div", &[]);
        }
        let inner = format!("{}div", "div > ".repeat(MAX_MATCH_DEPTH as usize));
        let deep = parse(&format!("div:not({inner})"));
        assert!(!matches_selector(&dom, cur, &deep, &Ctx::default()));
    }

    #[test]
    fn long_sibling_lists_keep_their_not_results() {
        let mut sdom = TestDom::new();
        let root = sdom.root();
        let wrap = element(&mut sdom, root, "div", &[]);
        let first = element(&mut sdom, wrap, "span", &[("class", "target")]);
        let mut last = first;
        for _ in 0..5_000 {
            last = element(&mut sdom, wrap, "span", &[]);
        }
        let step = parse("span:not(.target ~ span)");
        assert!(!matches_selector(&sdom, last, &step, &Ctx::default()));
        assert!(matches_with(&sdom, first, "span:not(.miss)"));
    }

    #[test]
    fn shadow_boundaries_block_combinators_host_context_and_parts() {
        let mut inner = TestDom::new();
        let root = inner.root();
        let outer = element(&mut inner, root, "div", &[("class", "outer")]);
        let host = element(&mut inner, outer, "x-host", &[]);
        let shadow_child = inner.create_element("span");
        inner.set_attr(shadow_child, "class", "secret");
        inner.set_attr(shadow_child, "part", "p");
        let light_span = element(
            &mut inner,
            outer,
            "span",
            &[("class", "secret"), ("part", "p")],
        );
        let view = ShadowView {
            shadow_child: Some((shadow_child, host)),
            has_shadow_roots: true,
            ..ShadowView::new(&inner)
        };
        assert!(!matches_with(&view, shadow_child, ".outer > .secret"));
        assert!(!matches_with(&view, shadow_child, ".outer .secret"));
        assert!(!matches_with(&view, host, ":host-context(.outer)"));
        assert!(!matches_with(&view, light_span, ":host-context(.outer)"));
        assert!(!matches_with(&view, light_span, "x-host::part(p)"));
        assert!(!matches_with(&view, shadow_child, "span::part(p)"));
        assert!(matches_with(&view, shadow_child, "x-host::part(p)"));
        assert!(matches_with(&view, shadow_child, "::part(p)"));
        assert!(matches_with(&view, light_span, ".outer > .secret"));
    }

    #[test]
    fn long_lists_and_large_pages_still_match() {
        let mut dom = TestDom::new();
        let doc = dom.root();
        let root = element(&mut dom, doc, "html", &[]);
        let list = element(&mut dom, root, "ul", &[]);
        let count = 4_200usize;
        let items: Vec<NodeId> = (0..count)
            .map(|_| element(&mut dom, list, "li", &[("class", "item")]))
            .collect();
        let wrap = element(&mut dom, root, "p", &[("class", "wrap")]);
        element(&mut dom, wrap, "b", &[("class", "modal")]);
        let (first, last) = (items[0], items[count - 1]);
        for (selector, node) in [
            (format!("li:nth-last-child({count})"), first),
            (format!("li:nth-child({count})"), last),
            (format!("li:nth-child({count} of .item)"), last),
            (format!("li:nth-last-of-type({count})"), first),
            (":root:has(.modal)".to_owned(), root),
            (":root:has(.wrap .modal)".to_owned(), root),
            (":root:has(ul > b, .wrap > .modal)".to_owned(), root),
        ] {
            assert!(matches_with(&dom, node, &selector), "{selector}");
        }
        assert!(!matches_with(&dom, root, ":root:has(ul .modal)"));
    }

    #[test]
    fn visited_never_matches_and_link_covers_visited() {
        use crate::cascade::resolve_document;
        use crate::dom::{DefaultFontMetrics, DefaultMediaEnv};
        use crate::limits::SandConfig;
        let mut dom = TestDom::new();
        let root = dom.root();
        let box_el = element(&mut dom, root, "div", &[]);
        let link = element(&mut dom, box_el, "a", &[]);
        let sib = element(&mut dom, box_el, "span", &[]);
        dom.set_state(link, ElementState::VISITED);
        assert!(
            !matches_with(&dom, link, "a:visited")
                && matches_with(&dom, link, "a:link")
                && matches_with(&dom, link, "a:any-link")
        );
        let other = element(&mut dom, root, "a", &[]);
        dom.set_state(other, ElementState::LINK);
        assert!(matches_with(&dom, other, "a:link"));
        dom.set_state(box_el, ElementState::HOVER);
        assert!(matches_with(&dom, box_el, "div:hover"));
        let css = "a:visited { width: 200px; color: rgb(1, 2, 3); --v: yes; } a:visited + span { width: 99px; } div:has(a:visited) { width: 88px; }";
        let styles = resolve_document(
            &dom,
            &DefaultMediaEnv::default(),
            &DefaultFontMetrics,
            &SandConfig::default(),
            &[css],
        );
        let prop = |node: NodeId, name: &str| {
            styles
                .pool
                .serialize_property(styles.style_for(node.as_usize()), name)
        };
        for (node, name, want) in [
            (link, "width", Some("auto")),
            (link, "color", Some("rgb(0, 0, 0)")),
            (link, "--v", None),
            (sib, "width", Some("auto")),
            (box_el, "width", Some("auto")),
        ] {
            assert_eq!(prop(node, name).as_deref(), want);
        }
    }

    #[test]
    fn of_type_sibling_walk_reaches_the_end_of_a_long_list() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut last = root;
        for i in 0..5_000 {
            let node = dom.create_element(&format!("x-{i}"));
            dom.append_child(root, node);
            last = node;
        }
        let view = ShadowView::new(&dom);
        let sel = parse(":first-of-type");
        let mut cache = MatchCache::default();
        assert!(matches_selector_with_has_cache(
            &view,
            last,
            &sel,
            &Ctx::default(),
            &mut cache
        ));
        assert!(view.calls.get() >= 4_999, "calls={}", view.calls.get());
    }

    #[test]
    fn nth_of_over_a_long_list_stays_linear() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let count = 2_000usize;
        let mut items = Vec::new();
        for index in 0..count {
            let class = if index % 3 == 0 { "skip" } else { "row" };
            items.push(element(&mut dom, root, "li", &[("class", class)]));
        }
        let rows = count - count.div_ceil(3);
        for (text, last) in [
            ("li:nth-child(3n + 1 of .row)", false),
            ("li:nth-last-child(3n + 1 of .row)", true),
        ] {
            let sel = parse(text);
            let mut cache = MatchCache::default();
            let mut seen = 0usize;
            for (index, item) in items.iter().enumerate() {
                let row = index % 3 != 0;
                seen += usize::from(row);
                let position = if last { rows + 1 - seen } else { seen };
                let want = row && position % 3 == 1;
                let ctx = Ctx::default();
                let got = matches_selector_with_has_cache(&dom, *item, &sel, &ctx, &mut cache);
                assert_eq!(got, want, "{text} at {index}");
            }
        }
    }

    #[test]
    fn nested_is_descendant_backtracking_stays_linear() {
        let work = |n: usize, k: usize| -> (usize, bool) {
            let mut dom = TestDom::new();
            let mut cur = dom.root();
            element(&mut dom, cur, "span", &[("class", "z")]);
            for _ in 0..n {
                cur = element(&mut dom, cur, "div", &[("class", "a")]);
            }
            let mut s = String::from(".z .a");
            for _ in 0..k {
                s = format!(":is({s}) .a");
            }
            let sel = parse(&s);
            let view = ShadowView::new(&dom);
            let matched = matches_selector(&view, cur, &sel, &Ctx::default());
            (view.calls.get(), matched)
        };
        let (c1, m1) = work(200, 25);
        let (c2, m2) = work(400, 25);
        assert!(!m1 && !m2);
        assert!(
            c2 <= c1 * 2 + 64,
            "backtracking: n=200 -> {c1}, n=400 -> {c2}"
        );
        let mut dom = TestDom::new();
        let root = dom.root();
        let z = element(&mut dom, root, "span", &[("class", "z")]);
        let a = element(&mut dom, z, "div", &[("class", "a")]);
        let b = element(&mut dom, a, "div", &[("class", "a")]);
        assert!(matches_selector(
            &dom,
            b,
            &parse(":is(.z .a) .a"),
            &Ctx::default()
        ));
    }

    #[test]
    fn scoped_nth_of_survives_child_subtrees() {
        let work = |n: usize| -> (usize, bool) {
            let mut dom = TestDom::new();
            let root = dom.root();
            let ul = element(&mut dom, root, "ul", &[("class", "r")]);
            let mut items = Vec::new();
            for _ in 0..n {
                let li = element(&mut dom, ul, "li", &[]);
                element(&mut dom, li, "div", &[("class", "kid")]);
                items.push(li);
            }
            let sel = parse("li:nth-child(n of :scope > li)");
            let kid_sel = parse("li .kid");
            let ctx = Ctx {
                scope_root: Some(ul),
                ..Ctx::default()
            };
            let view = ShadowView::new(&dom);
            let mut cache = MatchCache::default();
            let mut ok = true;
            for &li in &items {
                ok &= matches_selector_with_has_cache(&view, li, &sel, &ctx, &mut cache);
                let kid = dom.first_child(li).expect("kid");
                ok &= matches_selector_with_has_cache(&view, kid, &kid_sel, &ctx, &mut cache);
            }
            (view.calls.get(), ok)
        };
        let (c1, ok1) = work(100);
        let (c2, ok2) = work(200);
        assert!(ok1 && ok2);
        assert!(
            c2 <= c1 * 2 + 64,
            "quadratic scoped nth-of: 100 -> {c1}, 200 -> {c2}"
        );
    }

    #[test]
    fn slotted_selector_matches_nothing() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let a = element(&mut dom, root, "span", &[("class", "a")]);
        let b = element(&mut dom, root, "span", &[("class", "b")]);
        assert!(!matches_with(&dom, a, "::slotted(.a)"));
        assert!(!matches_with(&dom, b, "::slotted(.a)"));
        assert!(!matches_with(&dom, b, "::slotted(.a)::before"));
        assert!(matches_with(&dom, a, "span.a") && !matches_with(&dom, b, "span.a"));
    }

    #[test]
    fn scoped_nth_of_stays_linear() {
        let nth_work = |n: usize| -> (usize, bool) {
            let mut dom = TestDom::new();
            let root = dom.root();
            let ul = element(&mut dom, root, "ul", &[]);
            let items: Vec<_> = (0..n)
                .map(|_| element(&mut dom, ul, "li", &[("class", "x")]))
                .collect();
            let selector = parse("li:nth-child(2n of .x)");
            let scoped = Ctx {
                scope_root: Some(ul),
                ..Ctx::default()
            };
            let view = ShadowView::new(&dom);
            let mut cache = MatchCache::default();
            let mut even = true;
            for (pos, &li) in items.iter().enumerate() {
                even &= matches_selector_with_has_cache(&view, li, &selector, &scoped, &mut cache)
                    == (pos % 2 == 1);
            }
            (view.calls.get(), even)
        };
        let (s1, ok1) = nth_work(100);
        let (s2, ok2) = nth_work(200);
        assert!(
            ok1 && ok2,
            "scoped nth-of must keep matching even positions"
        );
        assert!(
            s2 <= s1 * 3,
            "quadratic scoped nth-of: n=100 -> {s1}, n=200 -> {s2}"
        );
    }
    #[test]
    fn twelve_compound_descendant_chain_stays_linear() {
        let selector = parse(&format!("{}.b x", ".a ".repeat(10)));
        let work = |n: usize| -> usize {
            let mut dom = TestDom::new();
            let mut cur = dom.root();
            for _ in 0..n {
                cur = element(&mut dom, cur, "div", &[("class", "a")]);
            }
            let target = element(&mut dom, cur, "x", &[]);
            let view = ShadowView::new(&dom);
            assert!(!matches_selector(&view, target, &selector, &Ctx::default()));
            view.calls.get()
        };
        let (c1, c2) = (work(200), work(400));
        assert!(
            c2 <= c1 * 2 + 64,
            "backtracking: n=200 -> {c1}, n=400 -> {c2}"
        );
    }
    #[test]
    fn mixed_combinator_chains_backtrack_correctly() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let a = element(&mut dom, root, "div", &[("class", "a")]);
        let b = element(&mut dom, a, "div", &[("class", "b")]);
        let inner = element(&mut dom, b, "div", &[("class", "b")]);
        let c = element(&mut dom, inner, "div", &[("class", "c")]);
        let w = element(&mut dom, root, "i", &[("class", "w")]);
        element(&mut dom, root, "i", &[("class", "x")]);
        let y = element(&mut dom, root, "i", &[("class", "y")]);
        let ctx = Ctx::default();
        assert!(
            matches_selector(&dom, c, &parse(".a > .b .c"), &ctx),
            "nearest .b has the wrong parent"
        );
        assert!(matches_selector(&dom, c, &parse(".a .b > .c"), &ctx));
        assert!(!matches_selector(&dom, c, &parse(".a > .c"), &ctx));
        assert!(
            matches_selector(&dom, y, &parse(".w ~ .y"), &ctx),
            "nearest .x sibling must not stop the scan"
        );
        assert!(!matches_selector(&dom, y, &parse(".z ~ .y"), &ctx));
        assert!(matches_selector(
            &dom,
            y,
            &parse(":is(.a > .b .c, .w ~ .y)"),
            &ctx
        ));
        assert!(!matches_selector(&dom, w, &parse(".w ~ .y"), &ctx));
        assert!(matches_selector(
            &dom,
            c,
            &parse(":is(.a .b ~ .c, .a > .b .c)"),
            &ctx
        ));
    }
    #[test]
    fn has_sibling_combinators_do_not_descend_into_sibling_subtrees() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let anchor = element(&mut dom, root, "section", &[("class", "anchor")]);
        let a = element(&mut dom, root, "section", &[("class", "a")]);
        let mid = element(&mut dom, a, "div", &[("class", "mid")]);
        let b = element(&mut dom, mid, "div", &[("class", "b")]);
        let ctx = Ctx::default();
        assert!(matches_selector(
            &dom,
            anchor,
            &parse(".anchor:has(~ .a .b)"),
            &ctx
        ));
        assert!(
            matches_selector(&dom, anchor, &parse(".anchor:has(+ .a > .mid)"), &ctx)
                && matches_selector(&dom, b, &parse(".b"), &ctx)
        );
        assert!(
            !matches_selector(&dom, anchor, &parse(".anchor:has(~ .a > .b)"), &ctx)
                && !matches_selector(&dom, anchor, &parse(".anchor:has(+ .a > .b)"), &ctx)
        );
        assert!(!matches_selector(
            &dom,
            anchor,
            &parse(".anchor:has(~ .b)"),
            &ctx
        ));
        let work = |k: usize| -> usize {
            let mut dom = TestDom::new();
            let root = dom.root();
            let first = element(&mut dom, root, "section", &[]);
            let second = element(&mut dom, root, "section", &[]);
            for _ in 0..k {
                element(&mut dom, second, "div", &[]);
            }
            let view = ShadowView::new(&dom);
            assert!(!matches_selector(
                &view,
                first,
                &parse("section:has(~ .x)"),
                &ctx
            ));
            view.calls.get()
        };
        let (c1, c2) = (work(50), work(500));
        assert!(
            c2 <= c1 + 10,
            "has(~ .x) descended into sibling children: k=50 -> {c1}, k=500 -> {c2}"
        );
    }

    #[test]
    fn class_word_attributes_match_whole_names_with_exact_case() {
        let mut dom = TestDom::new();
        let ctx = Ctx::default();
        let root = dom.root();
        let node = element(&mut dom, root, "p", &[("class", "one Two-x")]);
        for (selector, want) in [
            ("[class~=one]", true),
            ("[class~='Two-x']", true),
            ("[class~=two-x]", false),
            ("[class~=two-x i]", true),
            ("[class~=Two]", false),
            ("[class~='one Two-x']", false),
            ("[class~='']", false),
        ] {
            let attr = parse(selector);
            assert_eq!(
                matches_selector(&dom, node, &attr, &ctx),
                want,
                "{selector}"
            );
        }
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

    #[test]
    fn selector_deeper_than_the_match_depth_limit_returns_false() {
        let mut dom = TestDom::new();
        let mut cur = dom.root();
        for _ in 0..MAX_MATCH_DEPTH + 4 {
            cur = child(&mut dom, cur, "div");
        }
        let ctx = Ctx::default();
        let shallow = parse(&format!("{}div", "div ".repeat(99)));
        assert!(matches_selector(&dom, cur, &shallow, &ctx));
        let deep = parse(&format!(
            "{}div",
            "div ".repeat(MAX_MATCH_DEPTH as usize + 3)
        ));
        assert!(!matches_selector(&dom, cur, &deep, &ctx));
    }
}
