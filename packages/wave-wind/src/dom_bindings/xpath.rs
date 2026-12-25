// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native Rust `document.evaluate` and `XPathResult` over the Wave DOM.
#![cfg_attr(rustfmt, rustfmt::skip)]

use std::collections::{HashMap, HashSet};
use markup5ever::LocalName;
use wave_dom::{NodeId, NodeKind};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, install_ctor, install_data, install_method, make_js_array, make_proto, with_state};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveNode, WavePage};
use super::document::doc_root_for_this;
use super::helpers::{arg, arg_i32, arg_str, ctor_illegal, get_internal, get_prop, global_proto, make_plain_object_with_proto, set_internal, str_value, throw_dom_exception, wrap_node};

const ANY_TYPE: i32 = 0;
const NUMBER_TYPE: i32 = 1;
const STRING_TYPE: i32 = 2;
const BOOLEAN_TYPE: i32 = 3;
const ORDERED_NODE_ITERATOR_TYPE: i32 = 5;
const ANY_UNORDERED_NODE_TYPE: i32 = 8;
const FIRST_ORDERED_NODE_TYPE: i32 = 9;
const AXES: [&str; 12] = ["child", "descendant", "descendant-or-self", "parent", "ancestor", "ancestor-or-self", "following-sibling", "preceding-sibling", "self", "following", "preceding", "attribute"];
const XPATH_CONSTS: [&str; 10] = ["ANY_TYPE", "NUMBER_TYPE", "STRING_TYPE", "BOOLEAN_TYPE", "UNORDERED_NODE_ITERATOR_TYPE", "ORDERED_NODE_ITERATOR_TYPE", "UNORDERED_NODE_SNAPSHOT_TYPE", "ORDERED_NODE_SNAPSHOT_TYPE", "ANY_UNORDERED_NODE_TYPE", "FIRST_ORDERED_NODE_TYPE"];

pub(super) fn install_xpath(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    let ctor = install_ctor(vm, host, "XPathResult", proto, ctor_illegal);
    for (i, &name) in XPATH_CONSTS.iter().enumerate() {
        let val = Value::from_i32(i as i32);
        install_data(vm, host, ctor, name, val, false, true, false);
        install_data(vm, host, proto, name, val, false, true, false);
    }
    install_method(vm, host, proto, "iterateNext", xpath_iterate_next);
    install_method(vm, host, proto, "snapshotItem", xpath_snapshot_item);
}

pub(super) fn document_evaluate(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let expr = arg_str(vm, host, args, 0);
    let ctx = WaveWindState::unwrap_node(vm, arg(args, 1)).unwrap_or_else(|| doc_root_for_this(vm, this));
    let requested = arg_i32(vm, host, args, 3);
    match with_state(|s| eval_xpath(&s.page, ctx, &expr)) {
        Ok(value) => Ok(make_result(vm, host, value, requested)),
        Err(message) => Err(throw_dom_exception(vm, host, "SyntaxError", &message)),
    }
}

fn xpath_item(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, index: i32) -> Result<Value, JsError> {
    let Some(nodes) = get_internal(vm, host, this, "__ks_xpath_nodes") else { return Ok(Value::NULL); };
    let len = get_internal(vm, host, this, "__ks_xpath_len").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
    if index < 0 || index >= len { return Ok(Value::NULL); }
    get_prop(vm, host, nodes, &index.to_string())
}

fn xpath_iterate_next(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let index = get_internal(vm, host, this, "__ks_xpath_idx").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
    let item = xpath_item(vm, host, this, index)?;
    if !item.is_null() { set_internal(vm, host, this, "__ks_xpath_idx", Value::from_i32(index + 1)); }
    Ok(item)
}

fn xpath_snapshot_item(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let index = arg_i32(vm, host, args, 0);
    xpath_item(vm, host, this, index)
}

#[derive(Clone, Debug)]
enum Val { Nodes(Vec<NodeId>), Attr(Option<String>), Str(String), Num(f64), Bool(bool) }
#[derive(Clone, Debug)]
enum Test { Any, Name(String), Node, Text, Comment }
struct Step { axis: &'static str, test: Test, preds: Vec<String>, descendant_before: bool }
struct Ctx<'a> { page: &'a WavePage, node: NodeId, pos: usize, size: usize }

fn make_result(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Val, requested: i32) -> Value {
    let resolved = if requested != ANY_TYPE { requested } else {
        match &value {
            Val::Nodes(_) => ORDERED_NODE_ITERATOR_TYPE,
            Val::Num(_) => NUMBER_TYPE,
            Val::Str(_) | Val::Attr(_) => STRING_TYPE,
            Val::Bool(_) => BOOLEAN_TYPE,
        }
    };
    let (number, text, boolean) = match &value {
        Val::Nodes(nodes) => {
            let text: String = nodes.iter().map(|&n| with_state(|s| nstr(&s.page, n))).collect::<Vec<_>>().concat();
            (f64::NAN, text, !nodes.is_empty())
        }
        Val::Num(n) => (*n, num_str(*n), *n != 0.0 && !n.is_nan()),
        Val::Str(s) | Val::Attr(Some(s)) => (f64::NAN, s.clone(), !s.is_empty()),
        Val::Attr(None) => (f64::NAN, String::new(), false),
        Val::Bool(b) => (if *b { 1.0 } else { 0.0 }, b.to_string(), *b),
    };
    let single = match &value {
        Val::Nodes(nodes) if matches!(resolved, FIRST_ORDERED_NODE_TYPE | ANY_UNORDERED_NODE_TYPE) => nodes.first().map(|&n| wrap_node(vm, n)).unwrap_or(Value::NULL),
        _ => Value::NULL,
    };
    let len = match &value { Val::Nodes(nodes) => nodes.len() as i32, _ => 0 };
    let proto = global_proto(vm, host, "XPathResult");
    let text_val = str_value(vm, &text);
    let obj = make_plain_object_with_proto(vm, host, proto, &[
        ("resultType", Value::from_i32(resolved)),
        ("snapshotLength", Value::from_i32(len)),
        ("singleNodeValue", single),
        ("numberValue", Value::from_number(number)),
        ("stringValue", text_val),
        ("booleanValue", if boolean { Value::TRUE } else { Value::FALSE }),
        ("invalidIteratorState", Value::FALSE),
    ]);
    if let Val::Nodes(nodes) = &value {
        let items: Vec<Value> = nodes.iter().map(|&n| wrap_node(vm, n)).collect();
        let array = make_js_array(vm, host, &items, None);
        set_internal(vm, host, obj, "__ks_xpath_nodes", array);
        set_internal(vm, host, obj, "__ks_xpath_idx", Value::from_i32(0));
        set_internal(vm, host, obj, "__ks_xpath_len", Value::from_i32(len));
    }
    obj
}

fn eval_xpath(p: &WavePage, ctx: NodeId, expr: &str) -> Result<Val, String> {
    let t = expr.trim();
    if t.is_empty() { return Err("Empty XPath expression".into()); }
    let parts = split_top(t, '|')?;
    if parts.len() == 1 { return eval_single(p, ctx, t); }
    let mut all = Vec::new();
    for part in parts {
        match eval_single(p, ctx, part.trim())? {
            Val::Nodes(mut nodes) => all.append(&mut nodes),
            _ => return Err("Union requires node-set operands".into()),
        }
    }
    sort_doc(p, ctx, &mut all);
    Ok(Val::Nodes(all))
}

fn eval_single(p: &WavePage, ctx: NodeId, expr: &str) -> Result<Val, String> {
    let t = expr.trim();
    if is_scalar_expr(t) { return ev(&Ctx { page: p, node: ctx, pos: 1, size: 1 }, t); }
    Ok(Val::Nodes(loc_path(p, ctx, t)?))
}

fn is_scalar_expr(s: &str) -> bool {
    s.parse::<f64>().is_ok() || is_quoted(s) || func_call(s).is_some_and(|(n, _)| is_scalar_func(n)) || find_kw(s, "or").is_some() || find_kw(s, "and").is_some() || find_cmp(s).is_some()
}

fn is_scalar_func(n: &str) -> bool { ["count", "string", "boolean", "number", "normalize-space", "concat", "contains", "starts-with", "not", "last", "position", "text"].contains(&n) }

fn parse_path(expr: &str) -> Result<(bool, Vec<Step>), String> {
    let t = expr.trim();
    if t.is_empty() { return Err("Empty XPath expression".into()); }
    if t == "/" { return Ok((true, Vec::new())); }
    let (abs, first, rest) = if let Some(r) = t.strip_prefix("//") { (true, true, r) } else if let Some(r) = t.strip_prefix('/') { (true, false, r) } else { (false, false, t) };
    if rest.trim().is_empty() { return Err("Trailing '/' in XPath".into()); }
    let mut steps = Vec::new();
    for (desc, seg) in split_path(rest, first)? {
        let mut step = parse_step(seg.trim())?;
        step.descendant_before = desc;
        steps.push(step);
    }
    Ok((abs, steps))
}

fn split_path(s: &str, first: bool) -> Result<Vec<(bool, &str)>, String> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut desc = first;
    for i in top_offsets(s)? {
        if i < start || !s[i..].starts_with('/') { continue; }
        let seg = &s[start..i];
        if seg.trim().is_empty() { return Err("Unexpected '/' in XPath".into()); }
        parts.push((desc, seg));
        let double = s[i..].starts_with("//");
        desc = double;
        start = i + if double { 2 } else { 1 };
    }
    let tail = &s[start..];
    if tail.trim().is_empty() { return Err("Trailing '/' in XPath".into()); }
    parts.push((desc, tail));
    Ok(parts)
}

fn parse_step(seg: &str) -> Result<Step, String> {
    if seg.is_empty() { return Err("Empty XPath step".into()); }
    let end = seg.find('[').unwrap_or(seg.len());
    let head = seg[..end].trim();
    if head.is_empty() { return Err("Missing node test".into()); }
    let mut preds = Vec::new();
    let mut rest = &seg[end..];
    while !rest.trim_start().is_empty() {
        let t = rest.trim_start();
        if !t.starts_with('[') { return Err("Invalid XPath predicate".into()); }
        let close = close_at(t, '[', ']')?;
        preds.push(t[1..close].trim().to_owned());
        rest = &t[close + 1..];
    }
    let (axis, test) = parse_head(head)?;
    Ok(Step { axis, test, preds, descendant_before: false })
}

fn parse_head(h: &str) -> Result<(&'static str, Test), String> {
    if let Some(i) = h.find("::") {
        let name = h[..i].trim();
        let axis = AXES.iter().copied().find(|&a| a == name).ok_or_else(|| format!("Unknown XPath axis: {name}"))?;
        let t = h[i + 2..].trim();
        let test = match t {
            "*" => Test::Any, "node()" => Test::Node, "text()" => Test::Text, "comment()" => Test::Comment,
            "" => return Err("Missing node test".into()),
            _ if t.contains(['(', ')']) => return Err(format!("Unsupported node test: {t}")),
            _ => Test::Name(t.to_owned()),
        };
        return Ok((axis, test));
    }
    if let Some(name) = h.strip_prefix('@') {
        let name = name.trim();
        if name.is_empty() { return Err("Empty attribute name".into()); }
        return Ok(("attribute", Test::Name(name.to_owned())));
    }
    Ok(match h {
        "." => ("self", Test::Node), ".." => ("parent", Test::Node), "*" => ("child", Test::Any),
        "node()" => ("child", Test::Node), "text()" => ("child", Test::Text), "comment()" => ("child", Test::Comment),
        _ if h.contains(['(', ')', '/']) => return Err(format!("Unsupported node test: {h}")),
        _ => ("child", Test::Name(h.to_owned())),
    })
}

fn loc_path(p: &WavePage, ctx: NodeId, expr: &str) -> Result<Vec<NodeId>, String> {
    let t = expr.trim();
    if t.starts_with('(') {
        let close = close_at(t, '(', ')')?;
        let mut cur = match eval_xpath(p, ctx, &t[1..close])? {
            Val::Nodes(nodes) => nodes,
            _ => return Err("Parenthesized XPath must be a node-set".into()),
        };
        cur = apply_suffix(p, cur, &t[close + 1..])?;
        sort_doc(p, ctx, &mut cur);
        return Ok(cur);
    }
    let (abs, steps) = parse_path(t)?;
    let mut cur = if abs { vec![p.document_root()] } else { vec![ctx] };
    for step in steps {
        let mut next = Vec::new();
        for &node in &cur { eval_step(p, node, &step, &mut next)?; }
        cur = dedup(next);
    }
    sort_doc(p, ctx, &mut cur);
    Ok(cur)
}

fn apply_suffix(p: &WavePage, mut cur: Vec<NodeId>, suffix: &str) -> Result<Vec<NodeId>, String> {
    let mut rest = suffix.trim();
    while !rest.is_empty() {
        if rest.starts_with('[') {
            let close = close_at(rest, '[', ']')?;
            cur = pred(p, &cur, rest[1..close].trim())?;
            rest = rest[close + 1..].trim();
            continue;
        }
        if !rest.starts_with('/') { return Err(format!("Unsupported XPath suffix: {rest}")); }
        let double = rest.starts_with("//");
        let body = if double { &rest[2..] } else { &rest[1..] };
        for (desc, seg) in split_path(body, double)? {
            let mut step = parse_step(seg.trim())?;
            step.descendant_before = desc;
            let mut next = Vec::new();
            for &node in &cur { eval_step(p, node, &step, &mut next)?; }
            cur = dedup(next);
        }
        rest = "";
    }
    Ok(cur)
}

fn eval_step(p: &WavePage, node: NodeId, step: &Step, out: &mut Vec<NodeId>) -> Result<(), String> {
    let sources = if step.descendant_before { desc_self(p, node) } else { vec![node] };
    for src in sources {
        let mut cand = if step.axis == "attribute" {
            if matches_attr(p, src, &step.test) { vec![src] } else { Vec::new() }
        } else {
            let mut c = axis_nodes(p, src, step.axis);
            c.retain(|&x| matches_test(p, x, &step.test));
            c
        };
        for pr in &step.preds { cand = pred(p, &cand, pr)?; }
        out.extend(cand);
    }
    Ok(())
}

fn pred(p: &WavePage, cand: &[NodeId], pr: &str) -> Result<Vec<NodeId>, String> {
    if pr.trim().is_empty() { return Err("Empty XPath predicate".into()); }
    let size = cand.len();
    let mut out = Vec::new();
    for (i, &node) in cand.iter().enumerate() {
        let keep = match ev(&Ctx { page: p, node, pos: i + 1, size }, pr)? {
            Val::Num(k) => (i + 1) as f64 == k,
            other => sbool(&other),
        };
        if keep { out.push(node); }
    }
    Ok(out)
}

fn axis_nodes(p: &WavePage, n: NodeId, axis: &str) -> Vec<NodeId> {
    match axis {
        "child" => p.child_nodes(n),
        "descendant" => desc(p, n),
        "descendant-or-self" => desc_self(p, n),
        "parent" => p.parent_node(n).into_iter().collect(),
        "ancestor" | "ancestor-or-self" => {
            let mut v = Vec::new();
            let mut cur = if axis == "ancestor-or-self" { Some(n) } else { p.parent_node(n) };
            while let Some(x) = cur { v.push(x); cur = p.parent_node(x); }
            v
        }
        "following-sibling" | "preceding-sibling" => {
            let fwd = axis == "following-sibling";
            let mut v = Vec::new();
            let mut cur = if fwd { p.next_sibling(n) } else { p.prev_sibling(n) };
            while let Some(x) = cur { v.push(x); cur = if fwd { p.next_sibling(x) } else { p.prev_sibling(x) }; }
            v
        }
        "self" => vec![n],
        "following" => around(p, n, true),
        "preceding" => around(p, n, false),
        _ => Vec::new(),
    }
}

fn matches_attr(p: &WavePage, n: NodeId, t: &Test) -> bool {
    match t {
        Test::Any => !p.attribute_names(n).is_empty(),
        Test::Name(name) => p.has_attribute(n, &LocalName::from(name.as_str())),
        _ => false,
    }
}

fn matches_test(p: &WavePage, n: NodeId, t: &Test) -> bool {
    match t {
        Test::Any => p.node_type(n) == 1,
        Test::Node => true,
        Test::Text => kind(p, n) == Some(NodeKind::Text),
        Test::Comment => kind(p, n) == Some(NodeKind::Comment),
        Test::Name(name) => p.node_type(n) == 1 && p.local_name(n).is_some_and(|l| l.to_string().eq_ignore_ascii_case(name)),
    }
}

fn kind(p: &WavePage, n: NodeId) -> Option<NodeKind> { p.doc.links(n).map(|l| l.kind) }

fn pre(p: &WavePage, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        out.push(n);
        let children = p.child_nodes(n);
        for &child in children.iter().rev() { stack.push(child); }
    }
    out
}

fn desc(p: &WavePage, n: NodeId) -> Vec<NodeId> { pre(p, n).into_iter().skip(1).collect() }

fn desc_self(p: &WavePage, n: NodeId) -> Vec<NodeId> {
    let mut out = vec![n];
    out.extend(desc(p, n));
    out
}

fn around(p: &WavePage, node: NodeId, after: bool) -> Vec<NodeId> {
    let all = pre(p, p.get_root_node(node));
    let mut out = Vec::new();
    let mut seen = false;
    for cand in all {
        if cand == node && after { seen = true; continue; }
        if cand == node { break; }
        if after && !seen { continue; }
        let keep = if after { !p.contains(node, cand) } else { !p.contains(cand, node) };
        if keep { out.push(cand); }
    }
    if !after { out.reverse(); }
    out
}

fn dedup(nodes: Vec<NodeId>) -> Vec<NodeId> {
    let mut seen = HashSet::new();
    nodes.into_iter().filter(|n| seen.insert(*n)).collect()
}

fn sort_doc(p: &WavePage, ctx: NodeId, nodes: &mut Vec<NodeId>) {
    if nodes.len() < 2 { return; }
    let order = pre(p, p.get_root_node(ctx));
    let mut ranks = HashMap::new();
    for (i, &n) in order.iter().enumerate() { ranks.insert(n, i); }
    nodes.sort_by_key(|n| ranks.get(n).copied().unwrap_or(usize::MAX));
    nodes.dedup();
}

fn ev(c: &Ctx, expr: &str) -> Result<Val, String> {
    let t = strip_parens(expr);
    if t.is_empty() { return Err("Empty XPath expression".into()); }
    if let Some((i, end)) = find_kw(t, "or") {
        if sbool(&ev(c, &t[..i])?) { return Ok(Val::Bool(true)); }
        return Ok(Val::Bool(sbool(&ev(c, &t[end..])?)));
    }
    if let Some((i, end)) = find_kw(t, "and") {
        if !sbool(&ev(c, &t[..i])?) { return Ok(Val::Bool(false)); }
        return Ok(Val::Bool(sbool(&ev(c, &t[end..])?)));
    }
    if let Some((i, len, op)) = find_cmp(t) {
        let l = ev(c, &t[..i])?;
        let r = ev(c, &t[i + len..])?;
        return Ok(Val::Bool(compare(c.page, &l, &r, op)));
    }
    if let Some((name, args)) = func_call(t) { return eval_func(c, name, args); }
    if let Ok(n) = t.parse::<f64>() { return Ok(Val::Num(n)); }
    if is_quoted(t) { return Ok(Val::Str(unquote(t).to_owned())); }
    if let Some(name) = t.strip_prefix('@') {
        let local = LocalName::from(name.trim());
        let v = c.page.get_attribute(c.node, &local).map(|(_, v)| v.to_owned());
        return Ok(Val::Attr(v));
    }
    if t == "." { return Ok(Val::Str(nstr(c.page, c.node))); }
    Ok(Val::Nodes(loc_path(c.page, c.node, t)?))
}

fn eval_func(c: &Ctx, name: &str, args: &str) -> Result<Val, String> {
    match name {
        "last" => Ok(Val::Num(c.size as f64)),
        "position" => Ok(Val::Num(c.pos as f64)),
        "not" => Ok(Val::Bool(!sbool(&ev(c, args)?))),
        "boolean" => Ok(Val::Bool(sbool(&ev(c, args)?))),
        "number" => Ok(Val::Num(snum(c.page, &ev(c, args)?))),
        "string" if args.trim().is_empty() => Ok(Val::Str(nstr(c.page, c.node))),
        "string" => Ok(Val::Str(sstr(c.page, &ev(c, args)?))),
        "normalize-space" => {
            let s = if args.trim().is_empty() { nstr(c.page, c.node) } else { sstr(c.page, &ev(c, args)?) };
            Ok(Val::Str(s.split_whitespace().collect::<Vec<_>>().join(" ")))
        }
        "count" => match ev(c, args)? {
            Val::Nodes(n) => Ok(Val::Num(n.len() as f64)),
            _ => Err("count() requires a node-set".into()),
        },
        "concat" => {
            let parts = split_top(args, ',')?;
            if parts.len() < 2 { return Err("concat() requires two arguments".into()); }
            let mut out = String::new();
            for part in parts { out.push_str(&sstr(c.page, &ev(c, part.trim())?)); }
            Ok(Val::Str(out))
        }
        "contains" | "starts-with" => {
            let parts = split_top(args, ',')?;
            if parts.len() != 2 { return Err("Function requires two arguments".into()); }
            let a = sstr(c.page, &ev(c, parts[0].trim())?);
            let b = sstr(c.page, &ev(c, parts[1].trim())?);
            Ok(Val::Bool(if name == "starts-with" { a.starts_with(&b) } else { a.contains(&b) }))
        }
        "text" => Ok(Val::Nodes(c.page.child_nodes(c.node).into_iter().filter(|&n| kind(c.page, n) == Some(NodeKind::Text)).collect())),
        _ => Err(format!("Unknown XPath function: {name}")),
    }
}

fn sbool(v: &Val) -> bool {
    match v { Val::Nodes(n) => !n.is_empty(), Val::Attr(v) => v.is_some(), Val::Str(v) => !v.is_empty(), Val::Num(v) => *v != 0.0 && !v.is_nan(), Val::Bool(v) => *v }
}

fn sstr(p: &WavePage, v: &Val) -> String {
    match v { Val::Nodes(n) => n.iter().map(|&x| nstr(p, x)).collect::<Vec<_>>().concat(), Val::Attr(v) => v.clone().unwrap_or_default(), Val::Str(v) => v.clone(), Val::Num(v) => num_str(*v), Val::Bool(v) => v.to_string() }
}

fn snum(p: &WavePage, v: &Val) -> f64 {
    match v { Val::Num(v) => *v, Val::Bool(v) => if *v { 1.0 } else { 0.0 }, _ => sstr(p, v).trim().parse::<f64>().unwrap_or(f64::NAN) }
}

fn num_str(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_owned();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    if v == 0.0 {
        return "0".to_owned();
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return (v as i64).to_string();
    }
    v.to_string()
}

fn nstr(p: &WavePage, n: NodeId) -> String {
    if p.node_type(n) == 9 {
        let mut out = String::new();
        for x in desc(p, n) {
            if kind(p, x) == Some(NodeKind::Text) && let Some(t) = p.data(x) { out.push_str(t); }
        }
        return out;
    }
    p.text_content(n)
}

fn compare(p: &WavePage, l: &Val, r: &Val, op: &str) -> bool {
    match (l, r) {
        (Val::Nodes(a), Val::Nodes(b)) => a.iter().any(|&x| b.iter().any(|&y| pair(p, &Val::Str(nstr(p, x)), &Val::Str(nstr(p, y)), op))),
        (Val::Nodes(a), _) => a.iter().any(|&x| pair(p, &Val::Str(nstr(p, x)), r, op)),
        (_, Val::Nodes(b)) => b.iter().any(|&y| pair(p, l, &Val::Str(nstr(p, y)), op)),
        _ => pair(p, l, r, op),
    }
}

fn pair(p: &WavePage, l: &Val, r: &Val, op: &str) -> bool {
    if matches!(l, Val::Attr(None)) || matches!(r, Val::Attr(None)) { return false; }
    let numeric = matches!(l, Val::Num(_)) || matches!(r, Val::Num(_));
    if matches!(op, "=" | "!=") {
        let eq = if numeric { snum(p, l) == snum(p, r) } else { sstr(p, l) == sstr(p, r) };
        return if op == "=" { eq } else { !eq };
    }
    let a = snum(p, l);
    let b = snum(p, r);
    match op { "<" => a < b, ">" => a > b, "<=" => a <= b, ">=" => a >= b, _ => false }
}

fn func_call(s: &str) -> Option<(&str, &str)> {
    let open = s.find('(')?;
    let name = s[..open].trim();
    if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')) || !s.trim_end().ends_with(')') { return None; }
    let close = close_at(&s[open..], '(', ')').ok()? + open;
    if !s[close + 1..].trim().is_empty() { return None; }
    Some((name, &s[open + 1..close]))
}

fn top_offsets(s: &str) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    let mut brackets = 0i32;
    let mut parens = 0i32;
    let mut quote: Option<char> = None;
    for (i, ch) in s.char_indices() {
        if let Some(q) = quote {
            if ch == q { quote = None; }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '[' => brackets += 1, ']' => brackets -= 1,
            '(' => parens += 1, ')' => parens -= 1,
            _ => {}
        }
        if brackets == 0 && parens == 0 && quote.is_none() { out.push(i); }
    }
    if quote.is_some() || brackets != 0 || parens != 0 { return Err("Unbalanced XPath expression".into()); }
    Ok(out)
}

fn split_top(s: &str, sep: char) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    for i in top_offsets(s)? {
        if s[i..].starts_with(sep) {
            parts.push(&s[start..i]);
            start = i + sep.len_utf8();
        }
    }
    parts.push(&s[start..]);
    Ok(parts)
}

fn close_at(s: &str, open: char, close: char) -> Result<usize, String> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (i, ch) in s.char_indices() {
        if let Some(q) = quote {
            if ch == q { quote = None; }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            ch if ch == open => depth += 1,
            ch if ch == close => { depth -= 1; if depth == 0 { return Ok(i); } }
            _ => {}
        }
    }
    Err(format!("Unbalanced '{open}'"))
}

fn strip_parens(mut s: &str) -> &str {
    loop { let t = s.trim(); if t.starts_with('(') && close_at(t, '(', ')').ok() == Some(t.len() - 1) { s = &t[1..t.len() - 1]; } else { return t; } }
}

fn find_kw(s: &str, kw: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    for i in top_offsets(s).ok()? {
        if !s[i..].starts_with(kw) { continue; }
        let end = i + kw.len();
        let before = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b')' | b']');
        let after = end >= bytes.len() || matches!(bytes[end], b' ' | b'\t' | b'\n' | b'\r' | b'(' | b'@' | b'.' | b'/' | b'\'' | b'"' | b'$');
        if before && after { return Some((i, end)); }
    }
    None
}

fn find_cmp(s: &str) -> Option<(usize, usize, &'static str)> {
    for i in top_offsets(s).ok()? {
        for op in ["!=", "<=", ">="] { if s[i..].starts_with(op) { return Some((i, op.len(), op)); } }
        let ch = s[i..].chars().next()?;
        if matches!(ch, '=' | '<' | '>') { let op = match ch { '=' => "=", '<' => "<", _ => ">" }; return Some((i, 1, op)); }
    }
    None
}

fn is_quoted(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && matches!(b[0], b'\'' | b'"') && b[b.len() - 1] == b[0]
}

fn unquote(s: &str) -> &str { &s[1..s.len() - 1] }

#[cfg(test)]
mod tests {
    use crate::WaveWindEngine;
    fn engine() -> WaveWindEngine { let mut e = WaveWindEngine::new(800.0, 600.0).expect("engine"); let html = r#"<!doctype html><html><body><div class="item"><span>one</span></div><div class="item"><span>two</span></div><div class="other"><span>three</span></div></body></html>"#; let m = e.load_page("https://example.test/", html, &[], false, false); assert!(m.errors.is_empty(), "errors: {:?}", m.errors); e }
    #[test]
    fn xpath_queries_and_errors() {
        let mut e = engine();
        let js = r#"(function(){
  var out = [];
  function all(expr, ctx, type) { var r = document.evaluate(expr, ctx, null, type), a = []; for (var i = 0; i < r.snapshotLength; i++) a.push(r.snapshotItem(i).textContent); return a.join(","); }
  out.push(all("//div[@class='item'] | //div[@class='other']", document, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE));
  out.push(all(".//span[contains(text(),'two')]", document.body, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE));
  out.push(all("//div[span][position() > 1]/following-sibling::div | //div[1]/span", document, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE));
  out.push(document.evaluate("//div[@class='item']/ancestor::body", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE).snapshotLength);
  out.push(document.evaluate("//div[@class='item'][@class='item' and not(@missing)]", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE).snapshotLength);
  out.push(document.evaluate("//span[text()='two']", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE).snapshotLength);
  var it = document.evaluate("//div[@class='item']", document, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE), a = [], n;
  while ((n = it.iterateNext())) a.push(n.textContent);
  out.push(a.join(",") + ":" + (it.iterateNext() === null));
  out.push(document.evaluate("//div[@class='item']", document, null, XPathResult.FIRST_ORDERED_NODE_TYPE).singleNodeValue.textContent);
  out.push(document.evaluate("//div[@class='missing']", document, null, XPathResult.FIRST_ORDERED_NODE_TYPE).singleNodeValue === null);
  out.push(document.evaluate("count(//div[@class='item'])", document, null, XPathResult.NUMBER_TYPE).numberValue);
  out.push(document.evaluate("normalize-space(string(//div[@class='other']))", document, null, XPathResult.STRING_TYPE).stringValue);
  out.push(document.evaluate("boolean(//div[@class='missing'])", document, null, XPathResult.BOOLEAN_TYPE).booleanValue);
  return out.join("|");
})()"#;
        assert_eq!(e.eval_js(js).expect("xpath queries"), "one,two,three|two|one,three|1|2|1|one,two:true|one|true|2|three|false");
        assert_eq!(e.eval_js(r#"(function(){ try { document.evaluate("//div[", document, null, 0); return "no-throw"; } catch (e) { return e.name + ":" + e.code; } })()"#).expect("syntax error"), "SyntaxError:12");
        assert!(e.eval_js("document.evaluate('//div/', document, null, 0)").is_err());
        assert!(e.eval_js("document.evaluate('bogus::div', document, null, 0)").is_err());
    }
    #[test]
    fn xpath_parenthesized_paths() {
        let mut e = engine();
        let js = r#"(function(){
  var out = [];
  function all(expr, ctx) { var r = document.evaluate(expr, ctx, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE), a = []; for (var i = 0; i < r.snapshotLength; i++) a.push(r.snapshotItem(i).textContent); return a.join(","); }
  out.push(all("(//div)[1]", document));
  out.push(all("(//div)[2]/span", document));
  out.push(all("(//div | //span)[3]", document));
  out.push(all("(.//span)", document.body));
  out.push(all("((//div)[1])", document));
  return out.join("|");
})()"#;
        assert_eq!(e.eval_js(js).expect("parenthesized xpath"), "one|two|two|one,two,three|one");
    }
}
