// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use rustc_hash::{FxHashMap, FxHashSet};

use crate::atom::{AtomId, AtomTable};
use crate::conditional::{eval_media_query_list, eval_supports_condition};
use crate::cssom::container::{compile_container_query, CompiledContainerQuery};
use crate::cssom::PropertyRegistry;
use crate::dom::{ElementState, MediaEnv};
use crate::limits::StyleLimits;
use crate::properties::{
    expand_shorthand, lookup_property, lookup_shorthand, shorthand_longhands, PropertyId,
};
use crate::selectors::{
    parse_selector_list, CompiledSelector, NamespaceMatch, PseudoClass, RightmostKey,
    RuleFeatureSet, SelectorList, SelectorOp, Specificity,
};
use crate::syntax::{parse_stylesheet, AtRule, RawDecl, Rule, StyleRule};

#[path = "compiled_val.rs"]
pub mod compiled_val;

pub use compiled_val::{compile_value, CompiledValue};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Origin {
    UserAgent = 0,
    PresentationalHint = 1,
    Author = 2,
    Inline = 3,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CascadeKey {
    pub origin_band: u8,
    pub layer_key: u16,
    pub scope_proximity: u16,
    pub specificity: u32,
    pub source_order: u32,
}

impl CascadeKey {
    pub const fn new(
        origin: Origin,
        important: bool,
        layer_rank: u16,
        scope_hops: u16,
        specificity: Specificity,
        source_order: u32,
    ) -> Self {
        let origin_band = match (important, origin) {
            (false, Origin::UserAgent) => 0,
            (false, Origin::PresentationalHint) => 1,
            (false, Origin::Author) => 2,
            (false, Origin::Inline) => 3,
            (true, Origin::Author) => 4,
            (true, Origin::Inline) => 5,
            (true, Origin::PresentationalHint) => 6,
            (true, Origin::UserAgent) => 7,
        };
        let layer_key = if important { !layer_rank } else { layer_rank };
        Self {
            origin_band,
            layer_key,
            scope_proximity: u16::MAX - scope_hops,
            specificity: specificity.0,
            source_order,
        }
    }
}

#[derive(Clone, Debug)]
pub struct IndexedDecl {
    pub property: PropertyId,
    pub custom_name: Option<String>,
    pub value: String,
    pub important: bool,
    pub pending_shorthand: Option<&'static str>,
    pub compiled: CompiledValue,
}

#[derive(Clone, Debug)]
pub struct IndexedRule {
    pub selector: CompiledSelector,
    pub origin: Origin,
    pub layer_rank: u16,
    pub source_order: u32,
    pub decl_start: u32,
    pub decl_len: u32,
    pub scope_root: Option<SelectorList>,
    pub scope_limit: Option<SelectorList>,
    pub bloom_safe: bool,
    pub has_content_decl: bool,
    pub container_query: Option<CompiledContainerQuery>,
    pub is_trivial_single: bool,
    pub requires_state: ElementState,
}

#[derive(Clone, Debug, Default)]
pub struct RuleIndex {
    pub rules: Vec<IndexedRule>,
    pub decls: Vec<IndexedDecl>,
    pub atoms: AtomTable,
    pub bucket_rules: Vec<u32>,
    pub id_ranges: FxHashMap<AtomId, (u32, u32)>,
    pub class_ranges: FxHashMap<AtomId, (u32, u32)>,
    pub tag_ranges: FxHashMap<AtomId, (u32, u32)>,
    pub by_attr: Vec<u32>,
    pub universal: Vec<u32>,
    pub has_structural_rules: bool,
    pub has_attr_rules: bool,
    pub feature_set: RuleFeatureSet,
    pub properties: PropertyRegistry,
    pub referenced_attrs: FxHashSet<String>,
    pub structural_tags: FxHashSet<AtomId>,
    pub has_unscoped_structural: bool,
    pub has_scope_rules: bool,
    pub has_container_rules: bool,
    pub has_pseudo_rules: bool,
}

impl RuleIndex {
    pub fn rules_for_id(&self, id: &str) -> &[u32] {
        self.rules_for(&self.id_ranges, id)
    }

    pub fn rules_for_class(&self, class: &str) -> &[u32] {
        self.rules_for(&self.class_ranges, class)
    }

    pub fn rules_for_tag(&self, tag_lower: &str) -> &[u32] {
        self.rules_for(&self.tag_ranges, tag_lower)
    }

    pub fn universal_rules(&self) -> &[u32] {
        &self.universal
    }

    /// Whether any indexed selector references the attribute `name`.
    pub fn is_referenced_attr(&self, name: &str) -> bool {
        with_ascii_lower(name, |lower| self.referenced_attrs.contains(lower))
    }

    pub fn release_invalidation(&mut self) {
        self.feature_set = RuleFeatureSet::default();
    }

    fn rules_for(&self, ranges: &FxHashMap<AtomId, (u32, u32)>, key: &str) -> &[u32] {
        let Some(atom) = self.atoms.get(key) else {
            return &[];
        };
        let Some(&(start, len)) = ranges.get(&atom) else {
            return &[];
        };
        let start = start as usize;
        let end = start.saturating_add(len as usize);
        self.bucket_rules.get(start..end).unwrap_or(&[])
    }
}

pub fn build_rule_index<M: MediaEnv>(
    ua_css: &str,
    author_sheets: &[&str],
    media: &M,
    limits: &StyleLimits,
) -> RuleIndex {
    let mut builder = Builder {
        media,
        limits,
        index: RuleIndex::default(),
        buckets: BucketBuilder::default(),
        layers: Vec::new(),
        source_order: 0,
    };
    builder.add_sheet(ua_css, Origin::UserAgent);
    builder.layers.clear();
    for sheet in author_sheets {
        builder.add_sheet(sheet, Origin::Author);
    }
    builder.finish()
}

pub fn expand_raw_decl(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    out: &mut Vec<IndexedDecl>,
) {
    let (name, value) = (name.trim(), value.trim());
    let mut push = |property: PropertyId,
                    custom_name: Option<String>,
                    value: String,
                    pending_shorthand: Option<&'static str>| {
        let compiled = if pending_shorthand.is_none() {
            compile_value(property, &value)
        } else {
            CompiledValue::Raw
        };
        out.push(IndexedDecl {
            property,
            custom_name,
            value,
            important,
            pending_shorthand,
            compiled,
        });
    };
    if name.starts_with("--") {
        let custom_name = Some(name.to_owned());
        push(PropertyId::Custom, custom_name, value.to_owned(), None);
        return;
    }
    if name.is_empty() || value.is_empty() {
        return;
    }
    if let Some((canonical, longhands)) = shorthand_longhands(name) {
        if contains_substitution(value) {
            for &property in longhands {
                push(property, None, value.to_owned(), Some(canonical));
            }
            return;
        }
    }
    if let Some(shorthand) = lookup_shorthand(name) {
        if let Some(expanded) = expand_shorthand(shorthand, value, limits) {
            for decl in expanded {
                push(decl.property, None, decl.value, None);
            }
        }
        return;
    }
    if let Some(property) = lookup_property(name) {
        push(property, None, value.to_owned(), None);
    }
}

pub(crate) fn contains_substitution(value: &str) -> bool {
    value.as_bytes().windows(4).any(|window| {
        window[3] == b'('
            && (window[..3].eq_ignore_ascii_case(b"var")
                || window[..3].eq_ignore_ascii_case(b"env"))
    })
}

fn layer_rank(layers: &mut Vec<String>, name: &str) -> u16 {
    if let Some(rank) = layers.iter().position(|existing| existing.as_str() == name) {
        return rank as u16;
    }
    let rank = layers.len() as u16;
    layers.push(name.to_owned());
    rank
}

type Scope = (SelectorList, Option<SelectorList>);
type ScopeRef<'a> = Option<&'a Scope>;

#[derive(Clone)]
struct ContainerQuery {
    prelude: String,
    compiled: CompiledContainerQuery,
}

struct RuleCtx<'a> {
    origin: Origin,
    layer_rank: u16,
    parent: Option<&'a str>,
    scope: ScopeRef<'a>,
    container_query: Option<ContainerQuery>,
}

impl<'a> RuleCtx<'a> {
    fn new(
        origin: Origin,
        layer_rank: u16,
        parent: Option<&'a str>,
        scope: ScopeRef<'a>,
        container_query: Option<ContainerQuery>,
    ) -> Self {
        Self {
            origin,
            layer_rank,
            parent,
            scope,
            container_query,
        }
    }
}

struct Builder<'a, M: MediaEnv> {
    media: &'a M,
    limits: &'a StyleLimits,
    index: RuleIndex,
    buckets: BucketBuilder,
    layers: Vec<String>,
    source_order: u32,
}

#[derive(Default)]
struct BucketBuilder {
    atoms: AtomTable,
    ids: FxHashMap<AtomId, Vec<u32>>,
    classes: FxHashMap<AtomId, Vec<u32>>,
    tags: FxHashMap<AtomId, Vec<u32>>,
}

impl BucketBuilder {
    fn push(&mut self, key: &RightmostKey, idx: u32) {
        let (atom, map) = match key {
            RightmostKey::Id(id) => (self.atoms.intern(id), &mut self.ids),
            RightmostKey::Class(class) => (self.atoms.intern(class), &mut self.classes),
            RightmostKey::Tag(tag) => (self.atoms.intern_ascii_lowercase(tag), &mut self.tags),
            RightmostKey::Attr(_) | RightmostKey::Universal => return,
        };
        map.entry(atom).or_default().push(idx);
    }
}

impl<M: MediaEnv> Builder<'_, M> {
    fn add_sheet(&mut self, src: &str, origin: Origin) {
        let sheet = parse_stylesheet(src, self.limits);
        self.index.properties.register_from_stylesheet(src, &sheet);
        let ctx = RuleCtx::new(origin, u16::MAX, None, None, None);
        self.add_rules(&sheet.rules, src, &sheet.decls, &ctx);
    }

    fn add_rules(&mut self, rules: &[Rule], src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        for rule in rules {
            match rule {
                Rule::Style(style) => self.add_style(style, src, decls, ctx),
                Rule::At(at) => self.add_at(at, src, decls, ctx),
            }
        }
    }

    fn add_style(&mut self, rule: &StyleRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let raw = rule.selector_span.slice(src).trim();
        let selector_text = ctx.parent.map_or_else(
            || raw.to_owned(),
            |parent| flatten_nested_selector(parent, raw),
        );
        let Ok(list) = parse_selector_list(&selector_text, self.limits) else {
            return;
        };
        let mut selectors = list.selectors;
        selectors.retain(|selector| {
            matches!(
                selector.pseudo_element,
                None | Some(
                    crate::selectors::PseudoElement::Before
                        | crate::selectors::PseudoElement::After
                        | crate::selectors::PseudoElement::Marker
                )
            )
        });
        if !selectors.is_empty() && rule.decl_len > 0 {
            let start = self.index.decls.len() as u32;
            let lo = rule.decl_start as usize;
            let hi = rule.decl_start.saturating_add(rule.decl_len) as usize;
            let limits = self.limits;
            let out = &mut self.index.decls;
            for raw in decls.get(lo..hi).unwrap_or(&[]) {
                let name = raw.name_span.slice(src);
                let value = raw.value_span.slice(src);
                expand_raw_decl(name, value, raw.important, limits, out);
            }
            let len = (self.index.decls.len() as u32).saturating_sub(start);
            if len > 0 {
                let expanded = self.index.decls.get(start as usize..).unwrap_or(&[]);
                let has_content = expanded.iter().any(|d| d.property == PropertyId::Content);
                self.push_rules(ctx, selectors, (start, len), has_content);
            }
        }
        let child = RuleCtx::new(
            ctx.origin,
            ctx.layer_rank,
            Some(&selector_text),
            ctx.scope,
            ctx.container_query.clone(),
        );
        self.add_rules(&rule.nested_rules, src, decls, &child);
    }

    fn add_at(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let name = at
            .name_span
            .slice(src)
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        let prelude = at.prelude_span.slice(src).trim();
        match name.as_str() {
            "media" if eval_media_query_list(prelude, self.media, self.limits) => {}
            "supports" if eval_supports_condition(prelude, self.limits) => {}
            "layer" => return self.add_layer(at, src, decls, ctx),
            "container" => return self.add_container(at, src, decls, ctx),
            "scope" => {
                let Some(scope) = self.resolve_scope(prelude, ctx.scope) else {
                    return;
                };
                let child = RuleCtx::new(
                    ctx.origin,
                    ctx.layer_rank,
                    ctx.parent,
                    Some(&scope),
                    ctx.container_query.clone(),
                );
                self.add_rules(&at.nested_rules, src, decls, &child);
                return;
            }
            _ => return,
        }
        self.add_rules(&at.nested_rules, src, decls, ctx);
    }

    fn add_container(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let prelude = at.prelude_span.slice(src).trim();
        let text = match ctx.container_query.as_ref().map(|q| q.prelude.as_str()) {
            Some(parent) if !parent.is_empty() && !prelude.is_empty() => {
                format!("{parent} and {prelude}")
            }
            Some(parent) if !parent.is_empty() => parent.to_owned(),
            _ => prelude.to_owned(),
        };
        let compiled = compile_container_query(&text, self.limits);
        let child = RuleCtx::new(
            ctx.origin,
            ctx.layer_rank,
            ctx.parent,
            ctx.scope,
            Some(ContainerQuery {
                prelude: text,
                compiled,
            }),
        );
        self.add_rules(&at.nested_rules, src, decls, &child);
    }

    fn add_layer(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let prelude = at.prelude_span.slice(src).trim();
        if at.block_span.is_none() {
            for name in prelude.split(',').map(str::trim) {
                if name.is_empty() {
                    continue;
                }
                let full = qualify_layer(self.layer_prefix(ctx.layer_rank), name);
                layer_rank(&mut self.layers, &full);
            }
            return;
        }
        let rank = if prelude.is_empty() {
            let rank = self.layers.len() as u16;
            self.layers.push(format!("#{rank}"));
            rank
        } else {
            let full = qualify_layer(self.layer_prefix(ctx.layer_rank), prelude);
            layer_rank(&mut self.layers, &full)
        };
        let child = RuleCtx::new(
            ctx.origin,
            rank,
            ctx.parent,
            ctx.scope,
            ctx.container_query.clone(),
        );
        self.add_rules(&at.nested_rules, src, decls, &child);
    }

    fn layer_prefix(&self, rank: u16) -> &str {
        self.layers.get(rank as usize).map_or("", String::as_str)
    }

    fn resolve_scope(&self, prelude: &str, inherited: Option<&Scope>) -> Option<Scope> {
        if prelude.is_empty() {
            let (root, limit) = inherited?;
            return Some((root.clone(), limit.clone()));
        }
        let (root_text, rest) = take_paren_group(prelude)?;
        let root = parse_selector_list(root_text, self.limits).ok()?;
        let rest = rest.trim();
        let mut limit = None;
        if !rest.is_empty() {
            let keyword = rest.get(..2)?;
            if !keyword.eq_ignore_ascii_case("to") {
                return None;
            }
            let (limit_text, trailing) = take_paren_group(rest.get(2..)?.trim_start())?;
            if !trailing.trim().is_empty() {
                return None;
            }
            limit = Some(parse_selector_list(limit_text, self.limits).ok()?);
        }
        Some((root, limit))
    }

    fn push_rules(
        &mut self,
        ctx: &RuleCtx<'_>,
        list: Vec<CompiledSelector>,
        range: (u32, u32),
        has_content_decl: bool,
    ) {
        let source_order = self.source_order;
        self.source_order = self.source_order.wrapping_add(1);
        let scope_root = ctx.scope.map(|scope| scope.0.clone());
        let scope_limit = ctx.scope.and_then(|scope| scope.1.clone());
        for selector in list {
            let bloom_safe = selector.features.attrs.is_empty() && ctx.scope.is_none();
            let is_trivial_single = selector_is_trivial_single(&selector, ctx);
            let requires_state = rightmost_compound_state(&selector.ops);
            let rule = IndexedRule {
                selector,
                origin: ctx.origin,
                layer_rank: ctx.layer_rank,
                source_order,
                decl_start: range.0,
                decl_len: range.1,
                scope_root: scope_root.clone(),
                scope_limit: scope_limit.clone(),
                bloom_safe,
                has_content_decl,
                container_query: ctx
                    .container_query
                    .as_ref()
                    .map(|query| query.compiled.clone()),
                is_trivial_single,
                requires_state,
            };
            self.bucket(rule);
        }
    }

    fn bucket(&mut self, rule: IndexedRule) {
        let idx = self.index.rules.len() as u32;
        self.index.feature_set.collect_selector(&rule.selector);
        let features = &rule.selector.features;
        let structural = features.uses_structural || features.uses_has;
        self.index.has_structural_rules |= structural;
        self.index.has_scope_rules |= rule.scope_root.is_some();
        self.index.has_container_rules |= rule.container_query.is_some();
        self.index.has_pseudo_rules |= rule.selector.pseudo_element.is_some()
            || rule
                .selector
                .ops
                .iter()
                .any(|op| matches!(op, SelectorOp::Pseudo(_)));
        for attr in &features.attrs {
            self.index
                .referenced_attrs
                .insert(attr.to_ascii_lowercase());
        }
        if structural {
            match &rule.selector.rightmost {
                RightmostKey::Tag(tag) => {
                    let atom = self.buckets.atoms.intern_ascii_lowercase(tag);
                    self.index.structural_tags.insert(atom);
                }
                _ => self.index.has_unscoped_structural = true,
            }
        }
        match &rule.selector.rightmost {
            RightmostKey::Attr(_) => self.index.by_attr.push(idx),
            RightmostKey::Universal => self.index.universal.push(idx),
            key => self.buckets.push(key, idx),
        }
        self.index.has_attr_rules |= !features.attrs.is_empty() || !self.index.by_attr.is_empty();
        self.index.rules.push(rule);
    }

    fn finish(self) -> RuleIndex {
        let mut index = self.index;
        let buckets = self.buckets;
        index.atoms = buckets.atoms;
        let mut bucket_rules = Vec::new();
        index.id_ranges = pack_buckets(buckets.ids, &mut bucket_rules);
        index.class_ranges = pack_buckets(buckets.classes, &mut bucket_rules);
        index.tag_ranges = pack_buckets(buckets.tags, &mut bucket_rules);
        index.bucket_rules = bucket_rules;
        index
    }
}

fn pack_buckets(
    pending: FxHashMap<AtomId, Vec<u32>>,
    bucket_rules: &mut Vec<u32>,
) -> FxHashMap<AtomId, (u32, u32)> {
    let total: usize = pending.values().map(Vec::len).sum();
    bucket_rules.reserve(total);
    let mut ranges = FxHashMap::default();
    ranges.reserve(pending.len());
    for (atom, list) in pending {
        let start = bucket_rules.len() as u32;
        let len = list.len() as u32;
        bucket_rules.extend(list);
        ranges.insert(atom, (start, len));
    }
    ranges
}

pub(crate) fn with_ascii_lower<R>(text: &str, f: impl FnOnce(&str) -> R) -> R {
    if !text.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(text);
    }
    let bytes = text.as_bytes();
    if bytes.len() <= 64 {
        let mut buf = [0u8; 64];
        for (slot, &byte) in buf.iter_mut().zip(bytes) {
            *slot = byte.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) {
            return f(lower);
        }
    }
    f(&text.to_ascii_lowercase())
}

fn selector_is_trivial_single(selector: &CompiledSelector, ctx: &RuleCtx<'_>) -> bool {
    let plain =
        selector.pseudo_element.is_none() && ctx.scope.is_none() && ctx.container_query.is_none();
    plain
        && matches!(
            selector.ops.as_slice(),
            [SelectorOp::Class(_)]
                | [SelectorOp::Id(_)]
                | [SelectorOp::Tag {
                    ns: NamespaceMatch::Any,
                    ..
                }]
        )
}

fn rightmost_compound_state(ops: &[SelectorOp]) -> ElementState {
    ops.iter()
        .take_while(|op| !matches!(op, SelectorOp::Combinator(_)))
        .filter_map(|op| match op {
            SelectorOp::Pseudo(PseudoClass::State(bits)) => Some(*bits),
            _ => None,
        })
        .fold(ElementState::EMPTY, ElementState::union)
}

fn qualify_layer(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        return name.to_owned();
    }
    format!("{prefix}.{name}")
}

pub(crate) fn take_paren_group(s: &str) -> Option<(&str, &str)> {
    s.strip_prefix('(')?;
    let (mut depth, mut quote) = (1u32, 0u8);
    for (index, &byte) in s.as_bytes().iter().enumerate().skip(1) {
        if quote != 0 {
            quote = if byte == quote { 0 } else { quote };
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = byte,
            b'(' => depth += 1,
            b')' if depth == 1 => return Some((s.get(1..index)?, s.get(index + 1..)?)),
            b')' => depth -= 1,
            _ => {}
        }
    }
    None
}

const MAX_FLATTENED_PARTS: usize = 1024;

fn flatten_nested_selector(parent: &str, child: &str) -> String {
    let (parents, children) = (split_commas(parent), split_commas(child));
    let mut out = Vec::new();
    for p in &parents {
        for c in &children {
            if out.len() >= MAX_FLATTENED_PARTS {
                break;
            }
            out.push(if c.contains('&') {
                c.replace('&', p)
            } else {
                format!("{p} {c}")
            });
        }
    }
    out.join(", ")
}

fn split_commas(s: &str) -> Vec<&str> {
    let (mut parts, mut start, mut depth, mut quote) = (Vec::new(), 0usize, 0i32, 0u8);
    for (index, &byte) in s.as_bytes().iter().enumerate() {
        if quote != 0 {
            quote = if byte == quote { 0 } else { quote };
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = byte,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(s.get(start..index).unwrap_or("").trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(s.get(start..).unwrap_or("").trim());
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::DefaultMediaEnv;

    fn pending(name: &str, value: &str) -> Vec<IndexedDecl> {
        let mut out = Vec::new();
        expand_raw_decl(name, value, false, &StyleLimits::default(), &mut out);
        out
    }

    #[test]
    fn pending_substitution_shorthand_expands_to_longhands() {
        let decls = pending("border", "var(--w) solid var(--c)");
        assert_eq!(decls.len(), 12);
        for decl in &decls {
            assert_eq!(decl.value, "var(--w) solid var(--c)");
            assert_eq!(decl.pending_shorthand, Some("border"));
            assert!(decl.custom_name.is_none());
        }
        assert_eq!(decls[0].property, PropertyId::BorderTopWidth);
        let env = pending("margin", "ENV(safe-area-inset-top)");
        assert_eq!(env.len(), 4);
        assert_eq!(env[0].pending_shorthand, Some("margin"));
        let normal = pending("margin", "1px");
        assert_eq!(normal.len(), 4);
        assert_eq!(normal[0].pending_shorthand, None);
        let custom = pending("--x", "var(--y)");
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].property, PropertyId::Custom);
        assert_eq!(custom[0].pending_shorthand, None);
    }

    #[test]
    fn csr_buckets_answer_element_lookups() {
        let css = "#main { color: red } .box { color: blue } .box { color: green } DIV { width: 1px } * { opacity: 1 } [data-x] { height: 2px }";
        let index = build_rule_index(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert_eq!(index.rules_for_id("main").len(), 1);
        assert_eq!(index.rules_for_class("box").len(), 2);
        assert_eq!(index.rules_for_tag("div").len(), 1);
        assert!(index.rules_for_tag("DIV").is_empty());
        assert!(index.rules_for_id("missing").is_empty());
        assert!(index.rules_for_class("missing").is_empty());
        assert!(index.rules_for_tag("missing").is_empty());
        assert_eq!(index.universal_rules().len(), 1);
        assert_eq!(index.by_attr.len(), 1);
        let first = index.rules_for_class("box")[0] as usize;
        let second = index.rules_for_class("box")[1] as usize;
        assert!(first < second);
        assert_eq!(
            index.rules[first].selector.rightmost,
            RightmostKey::Class("box".to_owned())
        );
    }

    #[test]
    fn build_rule_index_collects_features_and_properties() {
        let css = ".open .panel { color: red } \
                   @property --accent { syntax: \"<color>\"; inherits: false; initial-value: red; }";
        let mut index = build_rule_index(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        let open = index.feature_set.scope_for_class("open");
        assert!(open.descendants);
        assert_eq!(
            index.feature_set.scope_for_class("missing"),
            crate::selectors::InvalidationScope::default()
        );
        let accent = index.properties.get("--accent");
        assert!(accent.is_some());
        assert!(!index.properties.is_empty());
        index.release_invalidation();
        assert!(!index.feature_set.scope_for_class("open").descendants);
    }
}
