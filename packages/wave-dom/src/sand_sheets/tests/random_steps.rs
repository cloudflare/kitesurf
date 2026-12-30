// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Random sheet edits must leave Sand's styles equal to a document built fresh.

use std::borrow::Cow;
use std::sync::Arc;

use markup5ever::LocalName;
use sand::cascade::resolve_document_with_index;
use sand::dom::DefaultFontMetrics;
use sand::SandConfig;

use crate::linked_rules::SheetSource;
use crate::sand_dom::SandDom;
use crate::sand_sheets::{SandSheets, SheetKey, SheetSpec, SheetTree};
use crate::{Document, NamespaceId, NodeId, ShadowRootMode};

const PAGE: &str = "<!doctype html><html><body>\
    <div id=a class=t>a</div><div id=b class=t>b</div>\
    <div id=host><span id=light class=t>l</span></div></body></html>";
const SELECTORS: &[&str] = &["#a", "#b", ".t", "#light", "#s1", "#s2", "#host"];
const MEDIA: &[Option<&str>] = &[
    None,
    Some("screen"),
    Some("print"),
    Some("all"),
    Some("(min-width: 1px)"),
    Some("(max-width: 1px)"),
];
const STEPS: usize = 300;
const MAX_SHEETS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tree {
    Document,
    Shadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Style,
    Link,
    Adopted,
}

#[derive(Clone, Debug)]
struct Entry {
    tree: Tree,
    kind: Kind,
    owner: NodeId,
    rules: Vec<String>,
    media: Option<String>,
    disabled: bool,
    shared: Option<usize>,
    key: Option<SheetKey>,
}

#[derive(Clone, Debug)]
struct Model {
    document: Vec<Entry>,
    shadow: Vec<Entry>,
    shared: Vec<Vec<String>>,
}

impl Model {
    fn sheets(&self, tree: Tree) -> &[Entry] {
        match tree {
            Tree::Document => &self.document,
            Tree::Shadow => &self.shadow,
        }
    }

    fn sheets_mut(&mut self, tree: Tree) -> &mut Vec<Entry> {
        match tree {
            Tree::Document => &mut self.document,
            Tree::Shadow => &mut self.shadow,
        }
    }

    fn locations(&self) -> Vec<(Tree, usize)> {
        let mut out = Vec::new();
        for index in 0..self.document.len() {
            out.push((Tree::Document, index));
        }
        for index in 0..self.shadow.len() {
            out.push((Tree::Shadow, index));
        }
        out
    }

    fn owned_locations(&self) -> Vec<(Tree, usize)> {
        self.locations()
            .into_iter()
            .filter(|&(tree, index)| self.sheets(tree)[index].shared.is_none())
            .collect()
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        (self.next() % n as u64) as usize
    }
}

struct Fixture {
    doc: Document,
    body: NodeId,
    shadow: NodeId,
    host: NodeId,
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect(id)
}

fn fixture() -> Fixture {
    let mut doc = Document::from_html(PAGE);
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<span id=s1 class=t>s</span><span id=s2 class=t>s</span>",
    );
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("body query")
        .expect("body");
    Fixture {
        doc,
        body,
        shadow,
        host,
    }
}

fn random_rule(rng: &mut Rng) -> String {
    let selector = SELECTORS[rng.below(SELECTORS.len())];
    let red = rng.below(256);
    let green = rng.below(256);
    let blue = rng.below(256);
    let important = if rng.below(5) == 0 { " !important" } else { "" };
    format!("{selector} {{ color: rgb({red}, {green}, {blue}){important} }}")
}

fn random_rules(rng: &mut Rng) -> Vec<String> {
    let count = 1 + rng.below(2);
    (0..count).map(|_| random_rule(rng)).collect()
}

fn sheet_tree(tree: Tree, fix: &Fixture) -> SheetTree {
    match tree {
        Tree::Document => SheetTree::Document,
        Tree::Shadow => SheetTree::Shadow(fix.host),
    }
}

fn entry_css(entry: &Entry, model: &Model) -> String {
    match entry.shared {
        Some(shared) => model.shared[shared].join("\n"),
        None => entry.rules.join("\n"),
    }
}

fn new_owner(fix: &mut Fixture, tree: Tree) -> NodeId {
    let node = fix
        .doc
        .create_element(LocalName::from("div"), NamespaceId::Html, None);
    let ok = match tree {
        Tree::Document => fix.doc.append_child(fix.body, node),
        Tree::Shadow => fix.doc.append_child(fix.shadow, node),
    };
    assert!(ok, "owner insert");
    node
}

fn move_owner(fix: &mut Fixture, node: NodeId, tree: Tree) {
    let ok = match tree {
        Tree::Document => fix.doc.append_child(fix.body, node),
        Tree::Shadow => fix.doc.append_child(fix.shadow, node),
    };
    assert!(ok, "owner move");
}

fn spec<'a>(entry: &'a Entry, css: &str, fix: &Fixture) -> SheetSpec<'a> {
    SheetSpec {
        css: Arc::from(css),
        owner: Some(entry.owner),
        tree: sheet_tree(entry.tree, fix),
        media: entry.media.as_deref(),
        media_conditions: &[],
        layer: None,
        supports: None,
        import_parent: None,
        disabled: entry.disabled,
        base: None,
    }
}

fn add_entry(
    fix: &mut Fixture,
    model: &mut Model,
    sheets: &mut SandSheets,
    tree: Tree,
    index: usize,
    mut entry: Entry,
) {
    let dom = SandDom::new(&fix.doc);
    let css = entry_css(&entry, model);
    let tree_key = sheet_tree(tree, fix);
    let key = if let Some(shared) = entry.shared {
        let source = model
            .document
            .iter()
            .chain(model.shadow.iter())
            .find_map(|other| {
                if other.shared == Some(shared) {
                    other.key
                } else {
                    None
                }
            });
        if let Some(source) = source {
            match sheets.share_constructable(source, index, Some(entry.owner), tree_key, &dom) {
                Some(key) => key,
                None => sheets.insert_sheet(index, spec(&entry, &css, fix), &dom),
            }
        } else if index == model.sheets(tree).len() {
            sheets.adopt_constructable(spec(&entry, &css, fix), &dom)
        } else {
            sheets.insert_sheet(index, spec(&entry, &css, fix), &dom)
        }
    } else {
        sheets.insert_sheet(index, spec(&entry, &css, fix), &dom)
    };
    entry.key = Some(key);
    model.sheets_mut(tree).insert(index, entry);
}

fn add_fresh(
    sheets: &mut SandSheets,
    entry: &Entry,
    model: &Model,
    fix: &Fixture,
    dom: &SandDom<'_>,
    tree: Tree,
) {
    let css = entry_css(entry, model);
    let spec = SheetSpec {
        css: Arc::from(css),
        owner: Some(entry.owner),
        tree: sheet_tree(tree, fix),
        media: entry.media.as_deref(),
        media_conditions: &[],
        layer: None,
        supports: None,
        import_parent: None,
        disabled: entry.disabled,
        base: None,
    };
    sheets.add_sheet(spec, dom);
}

fn build_fresh(fix: &Fixture, model: &Model) -> SandSheets {
    let dom = SandDom::new(&fix.doc);
    let mut sheets = SandSheets::new();
    for entry in &model.document {
        add_fresh(&mut sheets, entry, model, fix, &dom, Tree::Document);
    }
    for entry in &model.shadow {
        add_fresh(&mut sheets, entry, model, fix, &dom, Tree::Shadow);
    }
    sheets.publish();
    sheets
}

fn styles(fix: &Fixture, sheets: &mut SandSheets) -> Vec<(String, Option<String>)> {
    sheets.publish();
    let dom = SandDom::new(&fix.doc);
    let config = SandConfig::default();
    let styles =
        resolve_document_with_index(&dom, sheets.index(), &dom, &DefaultFontMetrics, &config);
    let mut out = Vec::new();
    for id in ["a", "b", "light"] {
        let node = by_id(&fix.doc, id);
        let style = styles.style_for(node.index() as usize);
        out.push((
            id.to_owned(),
            styles.pool.serialize_property(style, "color"),
        ));
    }
    for id in ["s1", "s2"] {
        let node = fix
            .doc
            .query_selector(fix.shadow, &format!("#{id}"))
            .expect("selector")
            .expect("shadow element");
        let style = styles.style_for(node.index() as usize);
        out.push((
            format!("shadow {id}"),
            styles.pool.serialize_property(style, "color"),
        ));
    }
    out
}

enum RuleEdit {
    Replace,
    Insert(usize, String),
    Delete(usize),
}

fn random_edit(rng: &mut Rng, len: usize) -> RuleEdit {
    match rng.below(3) {
        0 => RuleEdit::Replace,
        1 => RuleEdit::Insert(rng.below(len + 1), random_rule(rng)),
        _ if len > 0 => RuleEdit::Delete(rng.below(len)),
        _ => RuleEdit::Replace,
    }
}

fn apply_rule_edit(rules: &mut Vec<String>, edit: &RuleEdit, rng: &mut Rng) {
    match edit {
        RuleEdit::Replace => *rules = random_rules(rng),
        RuleEdit::Insert(at, rule) => {
            let at = (*at).min(rules.len());
            rules.insert(at, rule.clone());
        }
        RuleEdit::Delete(at) => {
            if *at < rules.len() {
                rules.remove(*at);
            }
        }
    }
}

fn step_insert(fix: &mut Fixture, model: &mut Model, sheets: &mut SandSheets, rng: &mut Rng) {
    if model.document.len() + model.shadow.len() >= MAX_SHEETS {
        return;
    }
    let tree = if rng.below(2) == 0 {
        Tree::Document
    } else {
        Tree::Shadow
    };
    let mut kind = match rng.below(10) {
        0..=4 => Kind::Style,
        5..=8 => Kind::Link,
        _ => Kind::Adopted,
    };
    let (rules, shared) = if kind == Kind::Adopted {
        let shared = if model.shared.is_empty() || rng.below(2) == 0 {
            model.shared.push(random_rules(rng));
            model.shared.len() - 1
        } else {
            rng.below(model.shared.len())
        };
        let present = model
            .sheets(tree)
            .iter()
            .any(|entry| entry.shared == Some(shared));
        if present {
            kind = Kind::Style;
            (random_rules(rng), None)
        } else {
            (Vec::new(), Some(shared))
        }
    } else {
        (random_rules(rng), None)
    };
    let owner = new_owner(fix, tree);
    let index = rng.below(model.sheets(tree).len() + 1);
    let entry = Entry {
        tree,
        kind,
        owner,
        rules,
        media: None,
        disabled: false,
        shared,
        key: None,
    };
    add_entry(fix, model, sheets, tree, index, entry);
}

fn step_remove(fix: &mut Fixture, model: &mut Model, sheets: &mut SandSheets, rng: &mut Rng) {
    let locations = model.locations();
    if locations.is_empty() {
        return;
    }
    let (tree, index) = locations[rng.below(locations.len())];
    let entry = model.sheets_mut(tree).remove(index);
    assert!(sheets.remove_by_node(entry.owner));
    fix.doc.detach_node(entry.owner);
}

fn step_move(fix: &mut Fixture, model: &mut Model, sheets: &mut SandSheets, rng: &mut Rng) {
    let locations = model.locations();
    if locations.is_empty() {
        return;
    }
    let (from_tree, from_index) = locations[rng.below(locations.len())];
    let entry = model.sheets_mut(from_tree).remove(from_index);
    assert!(sheets.remove_by_node(entry.owner));
    let to_tree = if rng.below(2) == 0 {
        Tree::Document
    } else {
        Tree::Shadow
    };
    move_owner(fix, entry.owner, to_tree);
    let to_index = rng.below(model.sheets(to_tree).len() + 1);
    let entry = Entry {
        tree: to_tree,
        ..entry
    };
    add_entry(fix, model, sheets, to_tree, to_index, entry);
}

fn step_edit(fix: &Fixture, model: &mut Model, sheets: &mut SandSheets, rng: &mut Rng) {
    let locations = model.locations();
    if locations.is_empty() {
        return;
    }
    let (tree, index) = locations[rng.below(locations.len())];
    if let Some(shared) = model.sheets(tree)[index].shared {
        let keys: Vec<SheetKey> = model
            .document
            .iter()
            .chain(model.shadow.iter())
            .filter_map(|entry| {
                (entry.shared == Some(shared))
                    .then_some(entry.key)
                    .flatten()
            })
            .collect();
        let edit = random_edit(rng, model.shared[shared].len());
        apply_rule_edit(&mut model.shared[shared], &edit, rng);
        let css = model.shared[shared].join("\n");
        let dom = SandDom::new(&fix.doc);
        for key in keys {
            assert!(sheets.replace_sheet(key, Arc::from(css.as_str()), &dom));
        }
        return;
    }
    let old_len = model.sheets(tree)[index].rules.len();
    let edit = random_edit(rng, old_len);
    if let RuleEdit::Insert(at, rule) = &edit {
        if *at == old_len {
            let key = model.sheets(tree)[index].key.expect("key");
            model.sheets_mut(tree)[index].rules.push(rule.clone());
            let dom = SandDom::new(&fix.doc);
            assert!(sheets.append_css(key, &format!("\n{rule}"), &dom));
            return;
        }
    }
    apply_rule_edit(&mut model.sheets_mut(tree)[index].rules, &edit, rng);
    let css = model.sheets(tree)[index].rules.join("\n");
    let entry = &model.sheets(tree)[index];
    let (key, owner, media) = (entry.key.expect("key"), entry.owner, entry.media.clone());
    let dom = SandDom::new(&fix.doc);
    let source = SheetSource {
        css: Cow::Borrowed(&css),
        media: media.clone(),
        base: None,
    };
    match sheets.rule_change(owner, &source) {
        Some(change) => {
            sheets.apply_rule_change(change, &dom, |_| false);
        }
        None => assert!(sheets.replace_sheet(key, Arc::from(css.as_str()), &dom)),
    }
}

fn step_media(fix: &Fixture, model: &mut Model, sheets: &mut SandSheets, rng: &mut Rng) {
    let locations = model.owned_locations();
    if locations.is_empty() {
        return;
    }
    let (tree, index) = locations[rng.below(locations.len())];
    let media = MEDIA[rng.below(MEDIA.len())].map(str::to_owned);
    let key = model.sheets(tree)[index].key.expect("key");
    let dom = SandDom::new(&fix.doc);
    assert!(sheets.set_media(key, media.as_deref(), &dom));
    model.sheets_mut(tree)[index].media = media;
}

fn step_disabled(fix: &Fixture, model: &mut Model, sheets: &mut SandSheets, rng: &mut Rng) {
    let locations = model.owned_locations();
    if locations.is_empty() {
        return;
    }
    let (tree, index) = locations[rng.below(locations.len())];
    let disabled = !model.sheets(tree)[index].disabled;
    let owner = model.sheets(tree)[index].owner;
    let dom = SandDom::new(&fix.doc);
    assert!(sheets.set_owner_disabled(owner, disabled, &dom));
    model.sheets_mut(tree)[index].disabled = disabled;
}

#[test]
fn random_sheet_steps_match_a_fresh_document() {
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let mut fix = fixture();
    let mut model = Model {
        document: Vec::new(),
        shadow: Vec::new(),
        shared: Vec::new(),
    };
    let mut sheets = SandSheets::new();
    model.shared.push(random_rules(&mut rng));
    for tree in [Tree::Document, Tree::Shadow] {
        let owner = new_owner(&mut fix, tree);
        let entry = Entry {
            tree,
            kind: Kind::Adopted,
            owner,
            rules: Vec::new(),
            media: None,
            disabled: false,
            shared: Some(0),
            key: None,
        };
        let index = model.sheets(tree).len();
        add_entry(&mut fix, &mut model, &mut sheets, tree, index, entry);
    }
    for (tree, kind, rule) in [
        (Tree::Document, Kind::Style, "#a { color: rgb(1, 2, 3) }"),
        (Tree::Shadow, Kind::Link, "#s1 { color: rgb(4, 5, 6) }"),
    ] {
        let owner = new_owner(&mut fix, tree);
        let entry = Entry {
            tree,
            kind,
            owner,
            rules: vec![rule.to_owned()],
            media: None,
            disabled: false,
            shared: None,
            key: None,
        };
        let index = model.sheets(tree).len();
        add_entry(&mut fix, &mut model, &mut sheets, tree, index, entry);
    }
    let initial = styles(&fix, &mut sheets);
    assert_eq!(initial[0].1.as_deref(), Some("rgb(1, 2, 3)"));
    assert_eq!(initial[3].1.as_deref(), Some("rgb(4, 5, 6)"));
    for step in 0..STEPS {
        let op = match rng.below(100) {
            0..=24 => "insert",
            25..=36 => "remove",
            37..=48 => "move",
            49..=73 => "edit",
            74..=85 => "media",
            _ => "disabled",
        };
        match op {
            "insert" => step_insert(&mut fix, &mut model, &mut sheets, &mut rng),
            "remove" => step_remove(&mut fix, &mut model, &mut sheets, &mut rng),
            "move" => step_move(&mut fix, &mut model, &mut sheets, &mut rng),
            "edit" => step_edit(&fix, &mut model, &mut sheets, &mut rng),
            "media" => step_media(&fix, &mut model, &mut sheets, &mut rng),
            _ => step_disabled(&fix, &mut model, &mut sheets, &mut rng),
        }
        let got = styles(&fix, &mut sheets);
        let mut fresh = build_fresh(&fix, &model);
        let want = styles(&fix, &mut fresh);
        assert_eq!(got, want, "step {step} ({op})\nmodel: {model:#?}");
    }
}
