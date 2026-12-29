// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::parser::parse_module_with_proposals;
type Src = (&'static str, Option<&'static str>, &'static str);
fn info(src: &str, atoms: &mut AtomTable) -> ModuleStaticInfo {
    let p = parse_module_with_proposals(src, atoms, true).expect("parse");
    extract_module_info(&p, atoms).expect("extract")
}
fn src_of(s: &[Src], url: &str, mt: Option<&str>) -> &'static str {
    s.iter().find(|(u, m, _)| *u == url && *m == mt).unwrap().2
}
struct L(Vec<Src>, AtomTable, usize);
impl ModuleLoader for L {
    fn resolve(&mut self, _: &ModuleGraph, _: ModuleId, r: &ModuleRequest) -> Res<String> {
        Ok(r.specifier.clone())
    }
    fn load(&mut self, url: &str, mt: Option<&str>) -> Res<ModuleStaticInfo> {
        self.2 += 1;
        Ok(info(src_of(&self.0, url, mt), &mut self.1))
    }
}
fn setup(src: Vec<Src>, entry: &str) -> (ModuleGraph, L, ModuleId) {
    let mut l = L(src, AtomTable::new(), 0);
    let g = ModuleGraph::default();
    let src = src_of(&l.0, entry, None);
    let id = g.add_module(entry, None, info(src, &mut l.1)).unwrap();
    g.prefetch(id, &mut l).unwrap();
    (g, l, id)
}
struct H(Vec<ModuleId>, Vec<ModuleId>);
impl ModuleHost for H {
    fn execute(&mut self, _: &ModuleGraph, m: ModuleId) -> EvalRes<()> {
        self.0.push(m);
        Ok(())
    }
    fn execute_async(&mut self, _: &ModuleGraph, m: ModuleId) {
        self.1.push(m);
    }
}
#[test]
fn extracts_requests_attributes_and_separates_json_cache() {
    let mut atoms = AtomTable::new();
    let s =
        r#"import d,{a as b}from"a";import"j"with{type:"json"};export{b as c};export default d;"#;
    let m = info(s, &mut atoms);
    assert_eq!(m.requests.len(), 2);
    assert_eq!(m.requests[0].specifier, "a");
    assert_eq!(m.requests[1].mod_type.as_deref(), Some("json"));
    assert_eq!(m.attributes[1][0], ("type".to_owned(), "json".to_owned()));
    assert_eq!(m.imports.len(), 2);
    assert!(!m.has_tla);
    assert!(!info("async function f(){await 1;}", &mut atoms).has_tla);
    assert!(info("export default await 1;", &mut atoms).has_tla);
    let (g, l, entry) = setup(
        vec![
            (
                "entry",
                None,
                r#"import a from"d";import b from"d"with{type:"json"};export{a,b};"#,
            ),
            ("d", None, "export default 1;"),
            ("d", Some("json"), "export default 2;"),
        ],
        "entry",
    );
    assert_eq!(l.2, 2);
    let js = g.lookup_module("d", None).unwrap();
    let json = g.lookup_module("d", Some("json")).unwrap();
    assert_ne!(js, json);
    g.link(entry).unwrap();
    let live = g.record(entry).live_bindings.clone();
    assert!(live.values().any(|b| b.module == js) && live.values().any(|b| b.module == json));
}
#[test]
fn links_cycles_resolves_exports_and_rejects_bad_graphs() {
    let src = [
        ("a", None, r#"import{b}from"b";export const a=1;export{b};"#),
        ("b", None, r#"import{a}from"a";export const b=2;export{a};"#),
        ("x1", None, "export const x=1;"),
        ("x2", None, "export const x=2;"),
        ("star", None, r#"export*from"x1";export*from"x2";"#),
        ("bad", None, r#"import{x}from"star";"#),
        ("miss", None, r#"import{nope}from"x1";"#),
        ("cyc", None, r#"export*from"cyc";"#),
    ];
    let (g, _, a) = setup(src.to_vec(), "a");
    let b = g.lookup_module("b", None).unwrap();
    g.link(a).unwrap();
    assert_eq!(g.record(a).dfs_index, Some(0));
    assert_eq!(g.record(b).dfs_index, Some(1));
    assert_eq!(g.record(b).dfs_ancestor_index, Some(0));
    assert_eq!(g.resolve_export(a, "b").unwrap().unwrap().module, b);
    let local = g.record(a).info.imports[0].2;
    assert_eq!(g.record(a).live_bindings.get(&local).unwrap().module, b);
    let kind = crate::error::ErrorKind::SyntaxError;
    let (g, _, star) = setup(src.to_vec(), "star");
    g.link(star).unwrap();
    assert_eq!(g.resolve_export(star, "x").unwrap_err().kind, kind);
    let (g, _, bad) = setup(src.to_vec(), "bad");
    assert_eq!(g.link(bad).unwrap_err().kind, kind);
    let (g, _, miss) = setup(src.to_vec(), "miss");
    assert_eq!(g.link(miss).unwrap_err().kind, kind);
    let (g, _, cyc) = setup(src.to_vec(), "cyc");
    g.link(cyc).unwrap();
    assert!(g.resolve_export(cyc, "x").unwrap().is_none());
}
#[test]
fn extracts_deferred_namespace_and_evaluates_on_demand() {
    let mut atoms = AtomTable::new();
    let m = info(r#"import defer * as ns from "d";export{ns};"#, &mut atoms);
    assert_eq!(m.requests.len(), 1);
    assert!(m.requests[0].defer);
    assert_eq!(m.imports[0].1, ImportName::DeferredNamespace);
    let (g, _, entry) = setup(
        vec![
            (
                "entry",
                None,
                r#"import defer * as ns from "d";export{ns};"#,
            ),
            ("d", None, "export const x=1;"),
        ],
        "entry",
    );
    let d = g.lookup_module("d", None).unwrap();
    g.link(entry).unwrap();
    let binding = g.resolve_export(entry, "ns").unwrap().unwrap();
    assert_eq!(binding.module, d);
    assert_eq!(binding.binding, BindingName::DeferredNamespace);
    let mut h = H(Vec::new(), Vec::new());
    assert_eq!(g.evaluate(entry, &mut h).unwrap(), ModuleStatus::Evaluated);
    assert_eq!(h.0, vec![entry]);
    g.ensure_deferred(d, &mut h).unwrap();
    assert_eq!(h.0, vec![entry, d]);
    g.ensure_deferred(d, &mut h).unwrap();
    assert_eq!(h.0, vec![entry, d]);
}

#[test]
fn schedules_top_level_await_and_propagates_errors() {
    let src = [
        ("entry", None, r#"import"a";import"b";export const e=1;"#),
        ("a", None, "await 0;export const a=1;"),
        ("b", None, r#"import"c";export const b=2;"#),
        ("c", None, "await 0;export const c=3;"),
    ];
    let (g, _, entry) = setup(src.to_vec(), "entry");
    let a = g.lookup_module("a", None).unwrap();
    let b = g.lookup_module("b", None).unwrap();
    let c = g.lookup_module("c", None).unwrap();
    g.link(entry).unwrap();
    let mut h = H(Vec::new(), Vec::new());
    assert_eq!(
        g.evaluate(entry, &mut h).unwrap(),
        ModuleStatus::EvaluatingAsync
    );
    assert_eq!(h.1, vec![a, c]);
    assert_eq!(g.record(entry).pending_async_deps, 2);
    assert_eq!(g.record(b).pending_async_deps, 1);
    let o = |id| g.record(id).async_eval_order;
    assert!(o(a) < o(c) && o(c) < o(b) && o(b) < o(entry));
    g.async_module_fulfilled(a, &mut h);
    assert_eq!(g.record(entry).pending_async_deps, 1);
    g.async_module_fulfilled(c, &mut h);
    assert_eq!(h.0, vec![b, entry]);
    let r = g.evaluate(entry, &mut h);
    assert_eq!(r.unwrap(), ModuleStatus::Evaluated);
    let (g, _, e2) = setup(
        vec![("e2", None, r#"import"a2";"#), ("a2", None, "await 0;")],
        "e2",
    );
    let a2 = g.lookup_module("a2", None).unwrap();
    g.link(e2).unwrap();
    assert_eq!(
        g.evaluate(e2, &mut h).unwrap(),
        ModuleStatus::EvaluatingAsync
    );
    g.async_module_rejected(a2, internal("boom").into());
    assert!(g.evaluate(e2, &mut h).is_err());
}

#[test]
fn await_using_marks_module_async_and_eager_under_defer() {
    let mut atoms = AtomTable::new();
    let tla = [
        "await using r = null;",
        "if (true) { await using r = null; }",
        "for (await using r of []);",
        "for (await using r = null; ; ) break;",
    ];
    for src in tla {
        assert!(info(src, &mut atoms).has_tla, "{src}");
    }
    let sync = [
        "using r = null;",
        "async function f() { await using r = null; }",
    ];
    for src in sync {
        assert!(!info(src, &mut atoms).has_tla, "{src}");
    }
    let (g, _, entry) = setup(
        vec![
            (
                "entry",
                None,
                r#"import defer * as ns from "d";export{ns};"#,
            ),
            ("d", None, "await using r = null;"),
        ],
        "entry",
    );
    let d = g.lookup_module("d", None).unwrap();
    g.link(entry).unwrap();
    let mut h = H(Vec::new(), Vec::new());
    assert_eq!(
        g.evaluate(entry, &mut h).unwrap(),
        ModuleStatus::EvaluatingAsync
    );
    assert_eq!(h.1, vec![d]);
    assert!(h.0.is_empty());
}

#[test]
fn class_computed_key_await_marks_module_async() {
    let mut atoms = AtomTable::new();
    let tla = [
        "class C { [await 'k']() {} }",
        "class C { static get [await 'k']() { return 1; } }",
        "class C { set [await 'k'](v) {} }",
        "class C { static [await 'k'] = 1; }",
        "class C { accessor [await 'k'] = 1; }",
        "export class C { [await 'k']; }",
        "export default class { static async *[await 'k']() {} }",
        "const C = class { [await 'k']() {} };",
        "{ class C { [`${await 'k'}`]() {} } }",
        "class C extends class { [await 'k']() {} } {}",
        "class C { [class { static [await 'k'] = 1; }.name]() {} }",
    ];
    for src in tla {
        assert!(info(src, &mut atoms).has_tla, "{src}");
    }
    let sync = [
        "class C { ['k']() {} static #p = 1; }",
        "class C { async m() { await 0; } }",
        "class C { static async [Symbol.iterator]() { await 0; } }",
        "class C { f = async () => await 0; }",
        "class C { async m() { class D { [await 0]() {} } } }",
        "class C { static f = async () => { class D { [await 0]() {} } }; }",
        "class C { static { (async () => { await 0; })(); } }",
        "class C { [async () => { await 0; }]() {} }",
        "class C extends f(async () => { await 0; }) {}",
    ];
    for src in sync {
        assert!(!info(src, &mut atoms).has_tla, "{src}");
    }
    let (g, _, entry) = setup(
        vec![
            (
                "entry",
                None,
                r#"import defer * as ns from "d";export{ns};"#,
            ),
            ("d", None, "export class C { static [await 'k'] = 1; }"),
        ],
        "entry",
    );
    let d = g.lookup_module("d", None).unwrap();
    g.link(entry).unwrap();
    let mut h = H(Vec::new(), Vec::new());
    assert_eq!(
        g.evaluate(entry, &mut h).unwrap(),
        ModuleStatus::EvaluatingAsync
    );
    assert_eq!(h.1, vec![d]);
    assert!(h.0.is_empty());
}

#[test]
fn object_key_and_pattern_await_marks_module_async() {
    let mut atoms = AtomTable::new();
    let tla = [
        "({ [await 'k']: 1 });",
        "export const o = { [await 'k']() {} };",
        "({ get [await 'k']() { return 1; } });",
        "({ set [await 'k'](v) {} });",
        "export default { async *[await 'k']() {} };",
        "const { [await 'k']: v } = {};",
        "let [x = await 0] = [];",
        "var { a = await 0 } = {};",
        "export const { a: [b = await 0] } = { a: [] };",
        "const [...[r = await 0]] = [];",
        "try {} catch ({ [await 'k']: e }) {}",
        "try {} catch ([e = await 0]) {}",
        "for (const [x = await 0] of []);",
        "for (let { [await 'k']: v } in {});",
        "for (let { a = await 0 } = {}; ; ) break;",
        "for (var [x = await 0] of []);",
        "let a; ({ a = await 0 } = {});",
        "let a; ({ [await 'k']: a } = {});",
        "let a; for ({ a = await 0 } of []);",
        "let a; for ({ [await 'k']: a } in {});",
    ];
    let missed: Vec<&str> = tla
        .into_iter()
        .filter(|src| !info(src, &mut atoms).has_tla)
        .collect();
    let sync = [
        "const k = 'k', { [k]: v = 1, ...r } = {};",
        "let [x = 0, , ...y] = [];",
        "try {} catch ({ e = 0 }) {} try {} catch {}",
        "for (const [x = 0] of []); for (let { [0]: y } in {});",
        "let a; ({ a = 0, ['k']: a } = {});",
        "({ async m() { await 0; } });",
        "({ async [Symbol.iterator]() { const { a = await 0 } = {}; } });",
        "({ m: async () => await 0, [(async () => await 0)()]: 1 });",
        "const { a = async () => await 0 } = {};",
        "const f = async () => { const [x = await 0] = []; };",
        "async function g() { try {} catch ({ [await 'k']: e }) {} }",
        "async function h() { for (const [x = await 0] of []); }",
    ];
    let flagged: Vec<&str> = sync
        .into_iter()
        .filter(|src| info(src, &mut atoms).has_tla)
        .collect();
    assert_eq!((missed, flagged), (vec![], vec![]));
    let entry_src = concat!(
        "import defer * as o from 'o';",
        "import defer * as c from 'c';",
        "import defer * as l from 'l';",
        "import defer * as n from 'n';",
    );
    let (g, _, entry) = setup(
        vec![
            ("entry", None, entry_src),
            ("o", None, "export const o = { [await 'k']: 1 };"),
            ("c", None, "try { throw []; } catch ([e = await 0]) {}"),
            ("l", None, "for (const { a = await 0 } of [{}]);"),
            ("n", None, "const { [Symbol.iterator]: i = 0 } = [];"),
        ],
        "entry",
    );
    let id = |url| g.lookup_module(url, None).unwrap();
    let (o, c, l) = (id("o"), id("c"), id("l"));
    g.link(entry).unwrap();
    let mut h = H(Vec::new(), Vec::new());
    assert_eq!(
        g.evaluate(entry, &mut h).unwrap(),
        ModuleStatus::EvaluatingAsync
    );
    assert_eq!(h.1, vec![o, c, l]);
    assert!(h.0.is_empty());
}

#[test]
fn five_thousand_module_chain_links_resolves_and_collects_exports() {
    let mut atoms = AtomTable::new();
    let atom = atoms.intern("x");
    let count = 5_000u32;
    let g = ModuleGraph::default();
    let mut ids = Vec::with_capacity(count as usize);
    for i in 0..count {
        let requests = if i + 1 < count {
            vec![ModuleRequest {
                specifier: format!("m{}", i + 1),
                mod_type: None,
                defer: false,
            }]
        } else {
            Vec::new()
        };
        let last = i + 1 == count;
        let info = ModuleStaticInfo {
            requests,
            attributes: Vec::new(),
            imports: Vec::new(),
            local_exports: if last {
                vec![("x".to_owned(), atom)]
            } else {
                Vec::new()
            },
            indirect_exports: Vec::new(),
            star_exports: if last { Vec::new() } else { vec![0] },
            has_tla: false,
        };
        ids.push(g.add_module(&format!("m{i}"), None, info).unwrap());
    }
    for i in 0..(count as usize - 1) {
        g.bind_request(ids[i], 0, ids[i + 1]).unwrap();
    }
    g.link(ids[0]).unwrap();
    assert_eq!(
        g.resolve_export(ids[0], "x").unwrap().unwrap(),
        ResolvedBinding {
            module: ids[ids.len() - 1],
            binding: BindingName::Name(atom),
        }
    );
    assert_eq!(
        crate::module::namespace::collect_export_names(&g, ids[0]).unwrap(),
        vec!["x".to_owned()]
    );
    let mut h = H(Vec::new(), Vec::new());
    assert_eq!(g.evaluate(ids[0], &mut h).unwrap(), ModuleStatus::Evaluated);
    assert_eq!(h.0.len(), count as usize);
    assert_eq!(h.0[0], ids[ids.len() - 1]);
    assert_eq!(h.0[h.0.len() - 1], ids[0]);
}

#[test]
fn module_ids_fail_cleanly_at_an_injected_ceiling_without_reuse() {
    let g = ModuleGraph::default();
    g.state.borrow_mut().max_id = Some(0);
    let first = g
        .add_module("m0", None, ModuleStaticInfo::default())
        .unwrap();
    assert_eq!(first, ModuleId(0));
    let error = g
        .add_module("m1", None, ModuleStaticInfo::default())
        .expect_err("id space exhausted");
    assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
    assert!(error.to_string().contains("maximum number of modules"));
    assert_eq!(g.state.borrow().records.len(), 1);
    assert!(g.lookup_module("m1", None).is_none());
    assert_eq!(
        g.add_module("m0", None, ModuleStaticInfo::default())
            .unwrap(),
        first
    );
}
