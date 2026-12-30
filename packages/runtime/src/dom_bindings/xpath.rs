// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native Rust `document.evaluate` and `XPathResult` over the Wave DOM.
#![cfg_attr(rustfmt, rustfmt::skip)]

use std::collections::{HashMap, HashSet};
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::module::runtime::{error_value, take_thrown_value};
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_data, install_method, make_js_array,
    make_proto, type_error, with_state, with_state_mut,
};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveNode, WavePage};

use super::collections::current_dom_epoch;
use super::document::doc_root_for_this;
use super::element_attrs::namespace_uri_for;
use super::helpers::{
    arg, arg_i32, arg_str, ctor_illegal, get_internal, get_prop, global_proto, global_value,
    hidden_proto, make_plain_object_with_proto, set_internal, set_prop, str_of, str_value,
    throw_dom_exception, try_str_of, wrap_node,
};

const ANY_TYPE: i32 = 0;
const NUMBER_TYPE: i32 = 1;
const STRING_TYPE: i32 = 2;
const BOOLEAN_TYPE: i32 = 3;
const UNORDERED_NODE_ITERATOR_TYPE: i32 = 4;
const ORDERED_NODE_ITERATOR_TYPE: i32 = 5;
const UNORDERED_NODE_SNAPSHOT_TYPE: i32 = 6;
const ORDERED_NODE_SNAPSHOT_TYPE: i32 = 7;
const ANY_UNORDERED_NODE_TYPE: i32 = 8;
const FIRST_ORDERED_NODE_TYPE: i32 = 9;
const XPATH_CONSTS: [&str; 10] = ["ANY_TYPE", "NUMBER_TYPE", "STRING_TYPE", "BOOLEAN_TYPE", "UNORDERED_NODE_ITERATOR_TYPE", "ORDERED_NODE_ITERATOR_TYPE", "UNORDERED_NODE_SNAPSHOT_TYPE", "ORDERED_NODE_SNAPSHOT_TYPE", "ANY_UNORDERED_NODE_TYPE", "FIRST_ORDERED_NODE_TYPE"];
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

pub(super) fn install_xpath(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let result_proto = make_proto(vm, None);
    let result_ctor = install_ctor(vm, host, "XPathResult", result_proto, ctor_illegal);
    for (i, &name) in XPATH_CONSTS.iter().enumerate() {
        let val = Value::from_i32(i as i32);
        install_data(vm, host, result_ctor, name, val, false, true, false);
        install_data(vm, host, result_proto, name, val, false, true, false);
    }
    install_method(vm, host, result_proto, "iterateNext", xpath_iterate_next);
    install_method(vm, host, result_proto, "snapshotItem", xpath_snapshot_item);
    install_accessor(
        vm,
        host,
        result_proto,
        "invalidIteratorState",
        Some(xpath_invalid_iterator_state),
        None,
    );

    let evaluator_proto = make_proto(vm, None);
    install_ctor(vm, host, "XPathEvaluator", evaluator_proto, evaluator_ctor);
    install_method(vm, host, evaluator_proto, "createExpression", create_expression);
    install_method(vm, host, evaluator_proto, "createNSResolver", create_ns_resolver);
    install_method(vm, host, evaluator_proto, "evaluate", evaluator_evaluate);

    let expression_proto = make_proto(vm, None);
    install_ctor(vm, host, "XPathExpression", expression_proto, ctor_illegal);
    install_method(vm, host, expression_proto, "evaluate", expression_evaluate);

    if let Some(iframe_proto) = hidden_proto(vm, "__ks_iframe_window_proto") {
        install_accessor(
            vm,
            host,
            iframe_proto,
            "XPathEvaluator",
            Some(iframe_xpath_evaluator_get),
            None,
        );
        install_accessor(
            vm,
            host,
            iframe_proto,
            "Function",
            Some(iframe_function_get),
            None,
        );
    }
}

fn evaluator_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, host, "XPathEvaluator");
    if !this.is_object() || this != ctor {
        return Err(type_error("Constructor requires 'new'"));
    }
    let proto = global_proto(vm, host, "XPathEvaluator");
    Ok(make_plain_object_with_proto(vm, host, proto, &[]))
}

fn iframe_xpath_evaluator_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(global_value(vm, host, "XPathEvaluator"))
}

fn iframe_function_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(global_value(vm, host, "Function"))
}

pub(super) fn create_expression(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let src = arg_str(vm, host, args, 0);
    let resolver = normalize_resolver(arg(args, 1));
    compile(vm, host, &src, resolver)?;
    let proto = global_proto(vm, host, "XPathExpression");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    let src_val = str_value(vm, &src);
    set_internal(vm, host, obj, "__ks_xpath_expr_src", src_val);
    set_internal(vm, host, obj, "__ks_xpath_expr_resolver", resolver);
    Ok(obj)
}

pub(super) fn create_ns_resolver(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    Ok(arg(args, 0))
}

fn expression_evaluate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(src_val) = get_internal(vm, host, this, "__ks_xpath_expr_src") else {
        return Err(type_error("Illegal invocation"));
    };
    let src = str_of(vm, host, src_val);
    let resolver = get_internal(vm, host, this, "__ks_xpath_expr_resolver").unwrap_or(Value::NULL);
    let context = context_from_value(vm, host, arg(args, 0))?;
    let requested = arg_i32(vm, host, args, 1);
    let reuse = reusable_result(vm, host, arg(args, 2))?;
    evaluate_compiled(vm, host, &src, resolver, context, requested, reuse)
}

pub(super) fn document_evaluate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let fallback = Some(doc_root_for_this(vm, this));
    evaluate_args(vm, host, args, fallback)
}

fn evaluator_evaluate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    evaluate_args(vm, host, args, None)
}

fn evaluate_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    fallback: Option<NodeId>,
) -> Result<Value, JsError> {
    let src = arg_str(vm, host, args, 0);
    let ctx_val = arg(args, 1);
    let context = if ctx_val.is_nullish() {
        match fallback {
            Some(node) => XNode::Node(node),
            None => context_from_value(vm, host, ctx_val)?,
        }
    } else {
        context_from_value(vm, host, ctx_val)?
    };
    let resolver = normalize_resolver(arg(args, 2));
    let requested = arg_i32(vm, host, args, 3);
    let reuse = reusable_result(vm, host, arg(args, 4))?;
    evaluate_compiled(vm, host, &src, resolver, context, requested, reuse)
}

fn normalize_resolver(value: Value) -> Value {
    if value.is_nullish() { Value::NULL } else { value }
}

fn reusable_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<Value>, JsError> {
    if value.is_nullish() {
        return Ok(None);
    }
    if value.is_object() && get_internal(vm, host, value, "__ks_xpath_result").is_some() {
        return Ok(Some(value));
    }
    Err(type_error("The result is not an XPathResult."))
}

fn context_from_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<XNode, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, value) {
        return Ok(XNode::Node(node));
    }
    let nt = get_prop(vm, host, value, "nodeType").ok().and_then(|v| v.as_i32());
    if nt == Some(2) {
        let owner_val = get_prop(vm, host, value, "ownerElement").unwrap_or(Value::NULL);
        let owner = WaveWindState::unwrap_node(vm, owner_val);
        let name = get_prop(vm, host, value, "name")
            .ok()
            .map(|v| str_of(vm, host, v))
            .unwrap_or_default();
        let local = get_prop(vm, host, value, "localName")
            .ok()
            .filter(|v| !v.is_nullish())
            .map(|v| str_of(vm, host, v))
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        let prefix = get_prop(vm, host, value, "prefix")
            .ok()
            .filter(|v| !v.is_nullish())
            .map(|v| str_of(vm, host, v))
            .filter(|s| !s.is_empty());
        let ns = get_prop(vm, host, value, "namespaceURI")
            .ok()
            .filter(|v| !v.is_nullish())
            .map(|v| str_of(vm, host, v))
            .filter(|s| !s.is_empty());
        let attr_value = get_prop(vm, host, value, "value")
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| str_of(vm, host, v))
            .unwrap_or_default();
        return Ok(XNode::Attr(AttrNode { owner, local, ns, prefix, value: attr_value }));
    }
    Err(type_error(
        "Failed to execute 'evaluate': parameter 2 is not of type 'Node'.",
    ))
}

fn evaluate_compiled(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    src: &str,
    resolver: Value,
    context: XNode,
    requested: i32,
    reuse: Option<Value>,
) -> Result<Value, JsError> {
    let ast = compile(vm, host, src, resolver)?;
    let root = with_state(|s| xnode_root(&s.page, &context));
    let is_html = eval_is_html_doc(vm, host, root);
    let outcome = with_state(|s| {
        let order = root
            .map(|r| node_order(&s.page, r))
            .unwrap_or_default();
        let ev = EvalCtx { page: &s.page, root, is_html, order };
        let ctx = Ctx { node: context, pos: 1, size: 1 };
        eval_expr(&ev, &ast, &ctx)
    });
    let value = outcome.map_err(|msg| throw_dom_exception(vm, host, "SyntaxError", &msg))?;
    make_result(vm, host, value, requested, reuse)
}

fn eval_is_html_doc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: Option<NodeId>,
) -> bool {
    let Some(root_id) = root else {
        return false;
    };
    let (is_main, is_doc, is_frag) = with_state(|s| {
        (
            root_id == s.page.document_root(),
            s.page.node_type(root_id) == 9,
            s.page.is_fragment(root_id),
        )
    });
    if is_doc && !is_frag {
        if is_main {
            return !with_state(|s| s.page.doc.is_xml());
        }
        let val = with_state_mut(|s| s.wrap_node(vm, root_id));
        return get_internal(vm, host, val, "__ks_xml_document").is_none();
    }
    let val = with_state_mut(|s| s.wrap_node(vm, root_id));
    if let Some(owner) = get_internal(vm, host, val, "__ks_owner_document") {
        return get_internal(vm, host, owner, "__ks_xml_document").is_none();
    }
    !with_state(|s| s.page.doc.is_xml())
}

fn xpath_invalid_iterator_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let t = get_internal(vm, host, this, "__ks_xpath_type")
        .and_then(|v| v.as_i32().or_else(|| v.as_f64().map(|f| f as i32)))
        .unwrap_or(-1);
    if t != UNORDERED_NODE_ITERATOR_TYPE && t != ORDERED_NODE_ITERATOR_TYPE {
        return Ok(Value::FALSE);
    }
    let epoch = get_internal(vm, host, this, "__ks_xpath_epoch")
        .and_then(|v| v.as_f64())
        .unwrap_or(-1.0);
    let invalid = epoch != current_dom_epoch() as f64;
    Ok(if invalid { Value::TRUE } else { Value::FALSE })
}

fn xpath_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    index: i32,
) -> Result<Value, JsError> {
    let Some(nodes) = get_internal(vm, host, this, "__ks_xpath_nodes") else {
        return Ok(Value::NULL);
    };
    if nodes.is_null() {
        return Ok(Value::NULL);
    }
    let len = get_internal(vm, host, this, "__ks_xpath_len")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as i32;
    if index < 0 || index >= len {
        return Ok(Value::NULL);
    }
    let item = wind::vm::get_element(vm, host, nodes, Value::from_u32(index as u32))?;
    if item.is_undefined() { Ok(Value::NULL) } else { Ok(item) }
}

fn xpath_iterate_next(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(type_val) = get_internal(vm, host, this, "__ks_xpath_type") else {
        return Err(type_error("The result is not an XPathResult."));
    };
    let t = type_val
        .as_i32()
        .or_else(|| type_val.as_f64().map(|f| f as i32))
        .unwrap_or(-1);
    if t != UNORDERED_NODE_ITERATOR_TYPE && t != ORDERED_NODE_ITERATOR_TYPE {
        return Err(type_error("The result type is not an iterator."));
    }
    let epoch = get_internal(vm, host, this, "__ks_xpath_epoch")
        .and_then(|v| v.as_f64())
        .unwrap_or(-1.0);
    if epoch != current_dom_epoch() as f64 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The document has mutated since the result was returned.",
        ));
    }
    let index = get_internal(vm, host, this, "__ks_xpath_idx")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as i32;
    let item = xpath_item(vm, host, this, index)?;
    if !item.is_null() {
        set_internal(vm, host, this, "__ks_xpath_idx", Value::from_i32(index + 1));
    }
    Ok(item)
}

fn xpath_snapshot_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let type_val = get_internal(vm, host, this, "__ks_xpath_type");
    let t = type_val
        .and_then(|v| v.as_i32().or_else(|| v.as_f64().map(|f| f as i32)))
        .unwrap_or(-1);
    if t != UNORDERED_NODE_SNAPSHOT_TYPE && t != ORDERED_NODE_SNAPSHOT_TYPE {
        return Err(type_error("The result type is not a snapshot."));
    }
    let index = arg_i32(vm, host, args, 0);
    xpath_item(vm, host, this, index)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AttrNode {
    owner: Option<NodeId>,
    local: String,
    ns: Option<String>,
    prefix: Option<String>,
    value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum XNode {
    Node(NodeId),
    Attr(AttrNode),
}

#[derive(Clone, Debug)]
enum Val {
    Nodes(Vec<XNode>),
    Str(String),
    Num(f64),
    Bool(bool),
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Child,
    Descendant,
    DescendantOrSelf,
    Parent,
    Ancestor,
    AncestorOrSelf,
    FollowingSibling,
    PrecedingSibling,
    SelfAxis,
    Following,
    Preceding,
    Attribute,
    Namespace,
}

impl Axis {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "child" => Self::Child,
            "descendant" => Self::Descendant,
            "descendant-or-self" => Self::DescendantOrSelf,
            "parent" => Self::Parent,
            "ancestor" => Self::Ancestor,
            "ancestor-or-self" => Self::AncestorOrSelf,
            "following-sibling" => Self::FollowingSibling,
            "preceding-sibling" => Self::PrecedingSibling,
            "self" => Self::SelfAxis,
            "following" => Self::Following,
            "preceding" => Self::Preceding,
            "attribute" => Self::Attribute,
            "namespace" => Self::Namespace,
            _ => return None,
        })
    }

    fn is_reverse(self) -> bool {
        matches!(
            self,
            Self::Parent
                | Self::Ancestor
                | Self::AncestorOrSelf
                | Self::Preceding
                | Self::PrecedingSibling
        )
    }
}

#[derive(Clone, Debug)]
enum NodeTest {
    Name { ns: Option<String>, local: String },
    Any { ns: Option<String> },
    Node,
    Text,
    Comment,
    Pi(Option<String>),
}

#[derive(Clone, Debug)]
struct Step {
    axis: Axis,
    test: NodeTest,
    preds: Vec<Expr>,
}

#[derive(Clone, Debug)]
enum PathStart {
    Root,
    Context,
    Expr(Box<Expr>),
}

#[derive(Clone, Debug)]
enum Expr {
    Num(f64),
    Str(String),
    Func(String, Vec<Expr>),
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Cmp(&'static str, Box<Expr>, Box<Expr>),
    Arith(&'static str, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Union(Box<Expr>, Box<Expr>),
    Filter(Box<Expr>, Vec<Expr>),
    Path(PathStart, Vec<Step>),
}

struct EvalCtx<'a> {
    page: &'a WavePage,
    root: Option<NodeId>,
    is_html: bool,
    order: HashMap<XNode, usize>,
}

struct Ctx {
    node: XNode,
    pos: usize,
    size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokKind {
    Num,
    Str,
    Punct,
    Op,
    Name,
    Fn,
    Type,
    Axis,
    Var,
    Eof,
}

#[derive(Clone, Debug)]
struct Tok {
    kind: TokKind,
    value: String,
}

fn is_name_start(c: char) -> bool {
    let cp = c as u32;
    cp == 0x5f
        || c.is_ascii_alphabetic()
        || (0xc0..=0xd6).contains(&cp)
        || (0xd8..=0xf6).contains(&cp)
        || (0xf8..=0x2ff).contains(&cp)
        || (0x370..=0x37d).contains(&cp)
        || (0x37f..=0x1fff).contains(&cp)
        || (0x200c..=0x200d).contains(&cp)
        || (0x2070..=0x218f).contains(&cp)
        || (0x2c00..=0x2fef).contains(&cp)
        || (0x3001..=0xd7ff).contains(&cp)
        || (0xf900..=0xfdcf).contains(&cp)
        || (0xfdf0..=0xfffd).contains(&cp)
        || (0x10000..=0xeffff).contains(&cp)
}

fn is_name_char(c: char) -> bool {
    let cp = c as u32;
    is_name_start(c)
        || c.is_ascii_digit()
        || cp == 0x2d
        || cp == 0x2e
        || cp == 0xb7
        || (0x300..=0x36f).contains(&cp)
        || (0x203f..=0x2040).contains(&cp)
}

fn is_axis_name(name: &str) -> bool {
    Axis::from_name(name).is_some()
}

fn is_node_type(name: &str) -> bool {
    matches!(name, "comment" | "text" | "processing-instruction" | "node")
}

fn is_operator_name(name: &str) -> bool {
    matches!(name, "and" | "or" | "mod" | "div")
}

fn syntax_message(src: &str) -> String {
    format!("The string '{src}' is not a valid XPath expression.")
}

fn read_ncname(cs: &[char], i: &mut usize) -> Result<String, String> {
    let n = cs.len();
    if *i >= n || !is_name_start(cs[*i]) {
        return Err("invalid XPath name".to_owned());
    }
    let start = *i;
    *i += 1;
    while *i < n && is_name_char(cs[*i]) {
        *i += 1;
    }
    Ok(cs[start..*i].iter().collect())
}

fn peek_non_space(cs: &[char], from: usize) -> usize {
    let mut j = from;
    while j < cs.len() && matches!(cs[j], ' ' | '\t' | '\r' | '\n') {
        j += 1;
    }
    j
}

fn operator_may_follow(toks: &[Tok]) -> bool {
    let Some(prev) = toks.last() else {
        return false;
    };
    if prev.kind == TokKind::Op {
        return false;
    }
    if prev.kind == TokKind::Punct
        && matches!(prev.value.as_str(), "@" | "::" | "(" | "[" | ",")
    {
        return false;
    }
    true
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let cs: Vec<char> = src.chars().collect();
    let n = cs.len();
    let mut i = 0usize;
    let mut toks: Vec<Tok> = Vec::new();
    while i < n {
        let c = cs[i];
        if matches!(c, ' ' | '\t' | '\r' | '\n') {
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            let start = i;
            while i < n && cs[i] != quote {
                i += 1;
            }
            if i >= n {
                return Err(syntax_message(src));
            }
            let val: String = cs[start..i].iter().collect();
            i += 1;
            toks.push(Tok { kind: TokKind::Str, value: val });
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < n && cs[i + 1].is_ascii_digit()) {
            let start = i;
            while i < n && cs[i].is_ascii_digit() {
                i += 1;
            }
            if i < n && cs[i] == '.' {
                i += 1;
                while i < n && cs[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let val: String = cs[start..i].iter().collect();
            toks.push(Tok { kind: TokKind::Num, value: val });
            continue;
        }
        if i + 1 < n {
            let two: String = cs[i..i + 2].iter().collect();
            if two == ".." || two == "::" {
                toks.push(Tok { kind: TokKind::Punct, value: two });
                i += 2;
                continue;
            }
        }
        if matches!(c, '(' | ')' | '.' | '[' | ']' | '@' | ',') {
            toks.push(Tok { kind: TokKind::Punct, value: c.to_string() });
            i += 1;
            continue;
        }
        if i + 1 < n {
            let two: String = cs[i..i + 2].iter().collect();
            if matches!(two.as_str(), "//" | "!=" | "<=" | ">=") {
                toks.push(Tok { kind: TokKind::Op, value: two });
                i += 2;
                continue;
            }
        }
        if matches!(c, '/' | '|' | '+' | '-' | '=' | '<' | '>') {
            toks.push(Tok { kind: TokKind::Op, value: c.to_string() });
            i += 1;
            continue;
        }
        if c == '*' {
            let kind = if operator_may_follow(&toks) { TokKind::Op } else { TokKind::Name };
            toks.push(Tok { kind, value: "*".to_owned() });
            i += 1;
            continue;
        }
        if c == '$' {
            i += 1;
            let mut name = read_ncname(&cs, &mut i)?;
            if i < n && cs[i] == ':' && !(i + 1 < n && cs[i + 1] == ':') {
                i += 1;
                let second = read_ncname(&cs, &mut i)?;
                name.push(':');
                name.push_str(&second);
            }
            toks.push(Tok { kind: TokKind::Var, value: name });
            continue;
        }
        if !is_name_start(c) {
            return Err(syntax_message(src));
        }
        let mut name = read_ncname(&cs, &mut i)?;
        if operator_may_follow(&toks) {
            if !is_operator_name(&name) {
                return Err(syntax_message(src));
            }
            toks.push(Tok { kind: TokKind::Op, value: name });
            continue;
        }
        if i < n && cs[i] == ':' && !(i + 1 < n && cs[i + 1] == ':') {
            i += 1;
            if i < n && cs[i] == '*' {
                i += 1;
                name.push_str(":*");
            } else {
                let second = read_ncname(&cs, &mut i)?;
                name.push(':');
                name.push_str(&second);
            }
        }
        let next = peek_non_space(&cs, i);
        let kind = if next < n && cs[next] == '(' {
            if is_node_type(&name) { TokKind::Type } else { TokKind::Fn }
        } else if next + 1 < n && cs[next] == ':' && cs[next + 1] == ':' {
            if !is_axis_name(&name) {
                return Err(syntax_message(src));
            }
            TokKind::Axis
        } else {
            TokKind::Name
        };
        toks.push(Tok { kind, value: name });
    }
    toks.push(Tok { kind: TokKind::Eof, value: String::new() });
    Ok(toks)
}

struct Parser<'a> {
    vm: &'a mut Vm,
    host: &'a mut dyn HostHooks<Vm>,
    src: &'a str,
    toks: Vec<Tok>,
    i: usize,
    resolver: Value,
    prefix_cache: HashMap<String, String>,
}

fn compile<'a>(
    vm: &'a mut Vm,
    host: &'a mut dyn HostHooks<Vm>,
    src: &'a str,
    resolver: Value,
) -> Result<Expr, JsError> {
    let toks = match lex(src) {
        Ok(toks) => toks,
        Err(m) => {
            let msg = if m.starts_with("The string '") {
                m
            } else {
                syntax_message(src)
            };
            return Err(throw_dom_exception(vm, host, "SyntaxError", &msg));
        }
    };
    let mut p = Parser {
        vm,
        host,
        src,
        toks,
        i: 0,
        resolver,
        prefix_cache: HashMap::new(),
    };
    p.parse_program()
}

impl<'a> Parser<'a> {
    fn syntax_err(&mut self) -> JsError {
        let msg = syntax_message(self.src);
        throw_dom_exception(&mut *self.vm, &mut *self.host, "SyntaxError", &msg)
    }

    fn peek(&self) -> Tok {
        self.toks
            .get(self.i)
            .cloned()
            .unwrap_or(Tok { kind: TokKind::Eof, value: String::new() })
    }

    fn bump(&mut self) -> Tok {
        let t = self.peek();
        self.i += 1;
        t
    }

    fn is_punct(&self, value: &str) -> bool {
        let t = self.peek();
        t.kind == TokKind::Punct && t.value == value
    }

    fn is_op(&self, value: &str) -> bool {
        let t = self.peek();
        t.kind == TokKind::Op && t.value == value
    }

    fn expect_punct(&mut self, value: &str) -> Result<(), JsError> {
        if self.is_punct(value) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.syntax_err())
        }
    }

    fn parse_program(&mut self) -> Result<Expr, JsError> {
        let e = self.or_expr()?;
        if self.peek().kind != TokKind::Eof {
            return Err(self.syntax_err());
        }
        Ok(e)
    }

    fn or_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.and_expr()?;
        while self.is_op("or") {
            self.i += 1;
            let r = self.and_expr()?;
            l = Expr::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.equality_expr()?;
        while self.is_op("and") {
            self.i += 1;
            let r = self.equality_expr()?;
            l = Expr::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn equality_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.relational_expr()?;
        loop {
            let op = if self.is_op("=") {
                "="
            } else if self.is_op("!=") {
                "!="
            } else {
                break;
            };
            self.i += 1;
            let r = self.relational_expr()?;
            l = Expr::Cmp(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn relational_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.additive_expr()?;
        loop {
            let op = if self.is_op("<") {
                "<"
            } else if self.is_op(">") {
                ">"
            } else if self.is_op("<=") {
                "<="
            } else if self.is_op(">=") {
                ">="
            } else {
                break;
            };
            self.i += 1;
            let r = self.additive_expr()?;
            l = Expr::Cmp(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn additive_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.multiplicative_expr()?;
        loop {
            let op = if self.is_op("+") {
                "+"
            } else if self.is_op("-") {
                "-"
            } else {
                break;
            };
            self.i += 1;
            let r = self.multiplicative_expr()?;
            l = Expr::Arith(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn multiplicative_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.unary_expr()?;
        loop {
            let op = if self.is_op("*") {
                "*"
            } else if self.is_op("div") {
                "div"
            } else if self.is_op("mod") {
                "mod"
            } else {
                break;
            };
            self.i += 1;
            let r = self.unary_expr()?;
            l = Expr::Arith(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn unary_expr(&mut self) -> Result<Expr, JsError> {
        if self.is_op("-") {
            self.i += 1;
            let e = self.unary_expr()?;
            return Ok(Expr::Neg(Box::new(e)));
        }
        self.union_expr()
    }

    fn union_expr(&mut self) -> Result<Expr, JsError> {
        let mut l = self.path_expr()?;
        while self.is_op("|") {
            self.i += 1;
            let r = self.path_expr()?;
            l = Expr::Union(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn path_expr(&mut self) -> Result<Expr, JsError> {
        let p = self.peek();
        let starts_filter = matches!(
            p.kind,
            TokKind::Var | TokKind::Str | TokKind::Num | TokKind::Fn
        ) || (p.kind == TokKind::Punct && p.value == "(");
        if !starts_filter {
            return self.location_path();
        }
        let primary = self.primary_expr()?;
        let preds = self.predicates()?;
        let mut e = if preds.is_empty() {
            primary
        } else {
            Expr::Filter(Box::new(primary), preds)
        };
        if self.is_op("/") || self.is_op("//") {
            let mut steps = Vec::new();
            self.relative_path(&mut steps, true)?;
            e = Expr::Path(PathStart::Expr(Box::new(e)), steps);
        }
        Ok(e)
    }

    fn primary_expr(&mut self) -> Result<Expr, JsError> {
        let p = self.bump();
        match p.kind {
            TokKind::Num => {
                let n = match p.value.parse::<f64>() {
                    Ok(v) => v,
                    Err(_) => return Err(self.syntax_err()),
                };
                Ok(Expr::Num(n))
            }
            TokKind::Str => Ok(Expr::Str(p.value)),
            TokKind::Var => Err(self.syntax_err()),
            TokKind::Punct if p.value == "(" => {
                let e = self.or_expr()?;
                self.expect_punct(")")?;
                Ok(e)
            }
            TokKind::Fn => {
                let Some((min, max)) = function_arity(&p.value) else {
                    return Err(self.syntax_err());
                };
                self.expect_punct("(")?;
                let mut args = Vec::new();
                if !self.is_punct(")") {
                    args.push(self.or_expr()?);
                    while self.is_punct(",") {
                        self.i += 1;
                        args.push(self.or_expr()?);
                    }
                }
                self.expect_punct(")")?;
                if args.len() < min || args.len() > max {
                    return Err(self.syntax_err());
                }
                Ok(Expr::Func(p.value, args))
            }
            _ => Err(self.syntax_err()),
        }
    }

    fn predicates(&mut self) -> Result<Vec<Expr>, JsError> {
        let mut preds = Vec::new();
        while self.is_punct("[") {
            self.i += 1;
            let pred = self.or_expr()?;
            self.expect_punct("]")?;
            preds.push(pred);
        }
        Ok(preds)
    }

    fn location_path(&mut self) -> Result<Expr, JsError> {
        let mut steps = Vec::new();
        if self.is_op("/") {
            self.i += 1;
            if self.starts_step() {
                self.relative_path(&mut steps, false)?;
            }
            return Ok(Expr::Path(PathStart::Root, steps));
        }
        if self.is_op("//") {
            self.relative_path(&mut steps, true)?;
            return Ok(Expr::Path(PathStart::Root, steps));
        }
        self.relative_path(&mut steps, false)?;
        Ok(Expr::Path(PathStart::Context, steps))
    }

    fn starts_step(&self) -> bool {
        let p = self.peek();
        p.kind == TokKind::Name
            || p.kind == TokKind::Type
            || p.kind == TokKind::Axis
            || (p.kind == TokKind::Punct
                && matches!(p.value.as_str(), "@" | "." | ".."))
    }

    fn relative_path(
        &mut self,
        steps: &mut Vec<Step>,
        leading_separator: bool,
    ) -> Result<(), JsError> {
        if leading_separator {
            self.separator(steps);
        }
        steps.push(self.step()?);
        while self.is_op("/") || self.is_op("//") {
            self.separator(steps);
            steps.push(self.step()?);
        }
        Ok(())
    }

    fn separator(&mut self, steps: &mut Vec<Step>) {
        let sep = self.bump().value;
        if sep == "//" {
            steps.push(Step {
                axis: Axis::DescendantOrSelf,
                test: NodeTest::Node,
                preds: Vec::new(),
            });
        }
    }

    fn step(&mut self) -> Result<Step, JsError> {
        if self.is_punct(".") {
            self.i += 1;
            return Ok(Step {
                axis: Axis::SelfAxis,
                test: NodeTest::Node,
                preds: Vec::new(),
            });
        }
        if self.is_punct("..") {
            self.i += 1;
            return Ok(Step {
                axis: Axis::Parent,
                test: NodeTest::Node,
                preds: Vec::new(),
            });
        }
        let mut axis = Axis::Child;
        if self.peek().kind == TokKind::Axis {
            let name = self.bump().value;
            let Some(parsed) = Axis::from_name(&name) else {
                return Err(self.syntax_err());
            };
            axis = parsed;
            self.expect_punct("::")?;
        } else if self.is_punct("@") {
            self.i += 1;
            axis = Axis::Attribute;
        }
        let test = self.node_test()?;
        let preds = self.predicates()?;
        Ok(Step { axis, test, preds })
    }

    fn node_test(&mut self) -> Result<NodeTest, JsError> {
        let p = self.bump();
        match p.kind {
            TokKind::Type => {
                self.expect_punct("(")?;
                let mut target = None;
                if p.value == "processing-instruction" && self.peek().kind == TokKind::Str {
                    target = Some(self.bump().value);
                }
                self.expect_punct(")")?;
                Ok(match p.value.as_str() {
                    "node" => NodeTest::Node,
                    "text" => NodeTest::Text,
                    "comment" => NodeTest::Comment,
                    _ => NodeTest::Pi(target),
                })
            }
            TokKind::Name => {
                if p.value == "*" {
                    return Ok(NodeTest::Any { ns: None });
                }
                if let Some((prefix, local)) = p.value.split_once(':') {
                    if prefix.is_empty() || local.is_empty() || local.contains(':') {
                        return Err(self.syntax_err());
                    }
                    let ns = self.resolve_prefix(prefix)?;
                    if local == "*" {
                        Ok(NodeTest::Any { ns: Some(ns) })
                    } else {
                        Ok(NodeTest::Name { ns: Some(ns), local: local.to_owned() })
                    }
                } else {
                    let local = p.value.clone();
                    Ok(NodeTest::Name { ns: None, local })
                }
            }
            _ => Err(self.syntax_err()),
        }
    }

    fn resolve_prefix(&mut self, prefix: &str) -> Result<String, JsError> {
        if let Some(cached) = self.prefix_cache.get(prefix) {
            return Ok(cached.clone());
        }
        let uri = resolve_prefix_js(&mut *self.vm, &mut *self.host, self.resolver, prefix)?;
        self.prefix_cache.insert(prefix.to_owned(), uri.clone());
        Ok(uri)
    }
}

fn function_arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "last" | "position" | "true" | "false" => (0, 0),
        "count" | "boolean" | "not" | "lang" | "sum" | "floor" | "ceiling" | "round" | "id" => {
            (1, 1)
        }
        "local-name" | "namespace-uri" | "name" | "string" | "string-length"
        | "normalize-space" | "number" => (0, 1),
        "concat" => (2, usize::MAX),
        "starts-with" | "contains" | "substring-before" | "substring-after" => (2, 2),
        "substring" => (2, 3),
        "translate" => (3, 3),
        _ => return None,
    })
}

fn report_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) {
    let atom = vm.intern("reportError");
    let Some(binding) = vm.global_binding(atom) else {
        return;
    };
    let func = binding.value;
    if !wind::vm::is_callable(vm, func) {
        return;
    }
    let global = vm.global_object.map(Value::from_object).unwrap_or(Value::UNDEFINED);
    let _ = vm.call_value(func, global, &[value], host);
}

fn report_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, err: JsError) {
    let value = match take_thrown_value(vm, &err) {
        Some(v) => v,
        None => error_value(vm, &err),
    };
    report_value(vm, host, value);
}

fn namespace_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, prefix: &str) -> JsError {
    let msg = format!("The string '{prefix}' is not a valid namespace prefix.");
    throw_dom_exception(vm, host, "NamespaceError", &msg)
}

fn resolve_prefix_js(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    resolver: Value,
    prefix: &str,
) -> Result<String, JsError> {
    let ns_value;
    if wind::vm::is_callable(vm, resolver) {
        let arg = str_value(vm, prefix);
        match vm.call_value(resolver, Value::UNDEFINED, &[arg], host) {
            Ok(v) => ns_value = v,
            Err(e) => {
                report_error(vm, host, e);
                return Err(namespace_error(vm, host, prefix));
            }
        }
    } else if resolver.is_object() {
        let lookup = match get_prop(vm, host, resolver, "lookupNamespaceURI") {
            Ok(v) => v,
            Err(e) => {
                report_error(vm, host, e);
                return Err(namespace_error(vm, host, prefix));
            }
        };
        if !wind::vm::is_callable(vm, lookup) {
            let err = type_error("XPathNSResolver.lookupNamespaceURI is not callable");
            report_error(vm, host, err);
            return Err(namespace_error(vm, host, prefix));
        }
        let arg = str_value(vm, prefix);
        match vm.call_value(lookup, resolver, &[arg], host) {
            Ok(v) => ns_value = v,
            Err(e) => {
                report_error(vm, host, e);
                return Err(namespace_error(vm, host, prefix));
            }
        }
    } else if resolver.is_null() || resolver.is_undefined() {
        return Err(namespace_error(vm, host, prefix));
    } else {
        let err = type_error("XPathNSResolver.lookupNamespaceURI is not callable");
        report_error(vm, host, err);
        return Err(namespace_error(vm, host, prefix));
    }
    if ns_value.is_null() || ns_value.is_undefined() {
        return Err(namespace_error(vm, host, prefix));
    }
    if ns_value.is_symbol() {
        let err = type_error("Cannot convert a Symbol value to a string");
        report_error(vm, host, err);
        return Err(namespace_error(vm, host, prefix));
    }
    match try_str_of(vm, host, ns_value) {
        Ok(s) => Ok(s),
        Err(e) => {
            report_error(vm, host, e);
            Err(namespace_error(vm, host, prefix))
        }
    }
}

fn xpath_root_id(page: &WavePage, mut cur: NodeId) -> NodeId {
    loop {
        if is_shadow_root(page, cur) {
            return cur;
        }
        match page.parent_node(cur) {
            Some(p) => cur = p,
            None => return cur,
        }
    }
}

fn xnode_root(page: &WavePage, n: &XNode) -> Option<NodeId> {
    match n {
        XNode::Node(id) => Some(xpath_root_id(page, *id)),
        XNode::Attr(a) => a.owner.map(|o| xpath_root_id(page, o)),
    }
}

fn is_shadow_root(page: &WavePage, id: NodeId) -> bool {
    page.doc
        .links(id)
        .is_some_and(|l| l.kind == NodeKind::ShadowRoot)
}

fn parent_of(page: &WavePage, n: &XNode) -> Option<XNode> {
    match n {
        XNode::Node(id) => {
            if is_shadow_root(page, *id) {
                return None;
            }
            page.parent_node(*id).map(XNode::Node)
        }
        XNode::Attr(a) => a.owner.map(XNode::Node),
    }
}

fn x_children(page: &WavePage, n: &XNode) -> Vec<NodeId> {
    let XNode::Node(id) = n else {
        return Vec::new();
    };
    page.child_nodes(*id)
        .into_iter()
        .filter(|&c| {
            page.doc
                .links(c)
                .is_some_and(|l| l.kind != NodeKind::DocumentType)
        })
        .collect()
}

fn x_next_sibling(page: &WavePage, id: NodeId) -> Option<NodeId> {
    let mut cur = page.next_sibling(id);
    while let Some(c) = cur {
        if page.doc.links(c).is_some_and(|l| l.kind != NodeKind::DocumentType) {
            return Some(c);
        }
        cur = page.next_sibling(c);
    }
    None
}

fn x_prev_sibling(page: &WavePage, id: NodeId) -> Option<NodeId> {
    let mut cur = page.prev_sibling(id);
    while let Some(c) = cur {
        if page.doc.links(c).is_some_and(|l| l.kind != NodeKind::DocumentType) {
            return Some(c);
        }
        cur = page.prev_sibling(c);
    }
    None
}

fn element_ns_uri(page: &WavePage, id: NodeId) -> Option<String> {
    let el = page.doc.element(id)?;
    if el.ns() == NamespaceId::Custom {
        el.custom_namespace().map(|n| n.to_string())
    } else {
        namespace_uri_for(el.ns())
    }
}

fn attr_nodes_of(page: &WavePage, el: NodeId) -> Vec<AttrNode> {
    let Some(data) = page.doc.element(el) else {
        return Vec::new();
    };
    let pool = page.doc.attr_pool();
    let strings = page.doc.strings();
    let mut out = Vec::new();
    for (rel, entry) in data.attrs(pool).iter().enumerate() {
        if entry.name.ns() == NamespaceId::Xmlns {
            continue;
        }
        let slot = data.attr_start + rel as u32;
        let prefix = pool
            .prefix(slot)
            .map(|p| p.to_string())
            .filter(|s| !s.is_empty());
        let local: String = pool.names.name(entry.name).to_string();
        if local == "xmlns" || local.starts_with("xmlns:") || prefix.as_deref() == Some("xmlns") {
            continue;
        }
        let ns = if entry.name.ns() == NamespaceId::Custom {
            pool.custom_attr_ns(slot).map(|n| n.to_string())
        } else {
            namespace_uri_for(entry.name.ns())
        };
        out.push(AttrNode {
            owner: Some(el),
            local,
            ns,
            prefix,
            value: strings.get(entry.value).to_owned(),
        });
    }
    out
}

fn node_order(page: &WavePage, root: NodeId) -> HashMap<XNode, usize> {
    let mut map = HashMap::new();
    let mut k = 0usize;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        map.insert(XNode::Node(id), k);
        k += 1;
        if page.doc.element(id).is_some() {
            for a in attr_nodes_of(page, id) {
                map.insert(XNode::Attr(a), k);
                k += 1;
            }
        }
        let kids = x_children(page, &XNode::Node(id));
        for kid in kids.into_iter().rev() {
            stack.push(kid);
        }
    }
    map
}

fn sort_nodes(ev: &EvalCtx, nodes: Vec<XNode>) -> Vec<XNode> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for n in nodes {
        if seen.insert(n.clone()) {
            unique.push(n);
        }
    }
    if unique.len() < 2 {
        return unique;
    }
    unique.sort_by_key(|n| ev.order.get(n).copied().unwrap_or(usize::MAX));
    unique
}

fn xnode_string(page: &WavePage, n: &XNode) -> String {
    match n {
        XNode::Attr(a) => a.value.clone(),
        XNode::Node(id) => match page.doc.links(*id).map(|l| l.kind) {
            Some(NodeKind::Text | NodeKind::Comment) => {
                page.data(*id).unwrap_or("").to_owned()
            }
            Some(NodeKind::ProcessingInstruction) => page
                .doc
                .pi_info(*id)
                .map(|p| p.data.clone())
                .unwrap_or_default(),
            Some(NodeKind::Document) if !page.is_fragment(*id) => {
                let mut out = String::new();
                let mut stack: Vec<NodeId> = x_children(page, n).into_iter().rev().collect();
                while let Some(cid) = stack.pop() {
                    if page
                        .doc
                        .links(cid)
                        .is_some_and(|l| l.kind == NodeKind::Text)
                        && let Some(t) = page.data(cid)
                    {
                        out.push_str(t);
                    }
                    for k in x_children(page, &XNode::Node(cid)).into_iter().rev() {
                        stack.push(k);
                    }
                }
                out
            }
            _ => page.text_content(*id),
        },
    }
}

fn sbool(v: &Val) -> bool {
    match v {
        Val::Nodes(n) => !n.is_empty(),
        Val::Str(s) => !s.is_empty(),
        Val::Num(n) => *n != 0.0 && !n.is_nan(),
        Val::Bool(b) => *b,
    }
}

fn atom_str(v: &Val) -> String {
    match v {
        Val::Str(s) => s.clone(),
        Val::Num(n) => num_str(*n),
        Val::Bool(b) => b.to_string(),
        Val::Nodes(_) => String::new(),
    }
}

fn atom_num(v: &Val) -> f64 {
    match v {
        Val::Num(n) => *n,
        Val::Bool(b) => if *b { 1.0 } else { 0.0 },
        Val::Str(s) => string_to_number(s),
        Val::Nodes(_) => f64::NAN,
    }
}

fn sstr(ev: &EvalCtx, v: &Val) -> String {
    match v {
        Val::Nodes(nodes) => nodes
            .first()
            .map(|n| xnode_string(ev.page, n))
            .unwrap_or_default(),
        _ => atom_str(v),
    }
}

fn snum(ev: &EvalCtx, v: &Val) -> f64 {
    match v {
        Val::Nodes(nodes) => {
            let text = nodes
                .first()
                .map(|n| xnode_string(ev.page, n))
                .unwrap_or_default();
            string_to_number(&text)
        }
        _ => atom_num(v),
    }
}

fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r'));
    if t.is_empty() {
        return f64::NAN;
    }
    let b = t.as_bytes();
    let mut i = 0usize;
    if b[i] == b'-' {
        i += 1;
        if i >= b.len() {
            return f64::NAN;
        }
    }
    let mut digits = 0usize;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 || i != b.len() {
        return f64::NAN;
    }
    let parsed = if let Some(rest) = t.strip_prefix("-.") {
        format!("-0.{rest}")
    } else if let Some(rest) = t.strip_prefix('.') {
        format!("0.{rest}")
    } else {
        t.to_owned()
    };
    parsed.parse::<f64>().unwrap_or(f64::NAN)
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

fn compare_atoms(op: &str, a: &Val, b: &Val) -> bool {
    if op == "=" || op == "!=" {
        let eq = if matches!(a, Val::Bool(_)) || matches!(b, Val::Bool(_)) {
            sbool(a) == sbool(b)
        } else if matches!(a, Val::Num(_)) || matches!(b, Val::Num(_)) {
            atom_num(a) == atom_num(b)
        } else {
            atom_str(a) == atom_str(b)
        };
        return if op == "=" { eq } else { !eq };
    }
    let x = atom_num(a);
    let y = atom_num(b);
    match op {
        "<" => x < y,
        "<=" => x <= y,
        ">" => x > y,
        ">=" => x >= y,
        _ => false,
    }
}

fn compare(ev: &EvalCtx, l: &Val, r: &Val, op: &str) -> bool {
    match (l, r) {
        (Val::Nodes(a), Val::Nodes(b)) => {
            let bs: Vec<String> = b.iter().map(|n| xnode_string(ev.page, n)).collect();
            a.iter().any(|n| {
                let s = xnode_string(ev.page, n);
                bs.iter().any(|t| {
                    compare_atoms(op, &Val::Str(s.clone()), &Val::Str(t.clone()))
                })
            })
        }
        (Val::Nodes(set), other) | (other, Val::Nodes(set)) => {
            let set_left = matches!(l, Val::Nodes(_));
            if matches!(other, Val::Bool(_)) {
                let set_bool = Val::Bool(!set.is_empty());
                return if set_left {
                    compare_atoms(op, &set_bool, other)
                } else {
                    compare_atoms(op, other, &set_bool)
                };
            }
            set.iter().any(|n| {
                let sv = xnode_string(ev.page, n);
                let lv = if matches!(other, Val::Num(_)) {
                    Val::Num(string_to_number(&sv))
                } else {
                    Val::Str(sv)
                };
                if set_left {
                    compare_atoms(op, &lv, other)
                } else {
                    compare_atoms(op, other, &lv)
                }
            })
        }
        _ => compare_atoms(op, l, r),
    }
}

fn node_set_of(v: Val) -> Result<Vec<XNode>, String> {
    match v {
        Val::Nodes(nodes) => Ok(nodes),
        _ => Err("The expression does not evaluate to a node-set.".to_owned()),
    }
}

fn xpath_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    (x + 0.5).floor()
}

fn normalize_space(s: &str) -> String {
    let mut out = String::new();
    let mut pending = false;
    let mut started = false;
    for ch in s.chars() {
        if matches!(ch, ' ' | '\t' | '\r' | '\n') {
            pending = true;
        } else {
            if pending && started {
                out.push(' ');
            }
            pending = false;
            started = true;
            out.push(ch);
        }
    }
    out
}

fn ascii_lower(s: &str) -> String {
    s.chars().map(|c| c.to_ascii_lowercase()).collect()
}

fn descendants(page: &WavePage, n: &XNode, out: &mut Vec<XNode>) {
    let mut stack: Vec<NodeId> = x_children(page, n).into_iter().rev().collect();
    while let Some(id) = stack.pop() {
        out.push(XNode::Node(id));
        let kids = x_children(page, &XNode::Node(id));
        for k in kids.into_iter().rev() {
            stack.push(k);
        }
    }
}

fn descendants_reversed(page: &WavePage, n: &XNode, out: &mut Vec<XNode>) {
    let kids = x_children(page, n);
    for kid in kids.into_iter().rev() {
        descendants_reversed(page, &XNode::Node(kid), out);
        out.push(XNode::Node(kid));
    }
}

fn following_nodes(ev: &EvalCtx, n: &XNode) -> Vec<XNode> {
    let mut out = Vec::new();
    let mut cur = match n {
        XNode::Attr(a) => match a.owner {
            Some(o) => {
                let base = XNode::Node(o);
                descendants(ev.page, &base, &mut out);
                base
            }
            None => return out,
        },
        XNode::Node(id) => {
            if is_shadow_root(ev.page, *id) {
                return out;
            }
            XNode::Node(*id)
        }
    };
    loop {
        if let XNode::Node(id) = &cur {
            let mut sib = x_next_sibling(ev.page, *id);
            while let Some(s) = sib {
                out.push(XNode::Node(s));
                descendants(ev.page, &XNode::Node(s), &mut out);
                sib = x_next_sibling(ev.page, s);
            }
        }
        match parent_of(ev.page, &cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    out
}

fn preceding_nodes(ev: &EvalCtx, n: &XNode) -> Vec<XNode> {
    let mut out = Vec::new();
    let start = match n {
        XNode::Attr(a) => a.owner.map(XNode::Node),
        XNode::Node(_) => Some(n.clone()),
    };
    let mut cur = start;
    while let Some(node) = cur {
        if let XNode::Node(id) = &node
            && !is_shadow_root(ev.page, *id)
        {
            let mut sib = x_prev_sibling(ev.page, *id);
            while let Some(s) = sib {
                descendants_reversed(ev.page, &XNode::Node(s), &mut out);
                out.push(XNode::Node(s));
                sib = x_prev_sibling(ev.page, s);
            }
        }
        cur = parent_of(ev.page, &node);
    }
    out
}

fn axis_nodes(ev: &EvalCtx, axis: Axis, n: &XNode) -> Vec<XNode> {
    match axis {
        Axis::SelfAxis => vec![n.clone()],
        Axis::Child => x_children(ev.page, n).into_iter().map(XNode::Node).collect(),
        Axis::Descendant => {
            let mut v = Vec::new();
            descendants(ev.page, n, &mut v);
            v
        }
        Axis::DescendantOrSelf => {
            let mut v = vec![n.clone()];
            descendants(ev.page, n, &mut v);
            v
        }
        Axis::Parent => parent_of(ev.page, n).into_iter().collect(),
        Axis::Ancestor | Axis::AncestorOrSelf => {
            let mut v = Vec::new();
            if axis == Axis::AncestorOrSelf {
                v.push(n.clone());
            }
            let mut cur = parent_of(ev.page, n);
            while let Some(p) = cur {
                let next = parent_of(ev.page, &p);
                v.push(p);
                cur = next;
            }
            v
        }
        Axis::FollowingSibling => {
            let mut v = Vec::new();
            if let XNode::Node(id) = n {
                let mut cur = x_next_sibling(ev.page, *id);
                while let Some(x) = cur {
                    v.push(XNode::Node(x));
                    cur = x_next_sibling(ev.page, x);
                }
            }
            v
        }
        Axis::PrecedingSibling => {
            let mut v = Vec::new();
            if let XNode::Node(id) = n {
                let mut cur = x_prev_sibling(ev.page, *id);
                while let Some(x) = cur {
                    v.push(XNode::Node(x));
                    cur = x_prev_sibling(ev.page, x);
                }
            }
            v
        }
        Axis::Following => following_nodes(ev, n),
        Axis::Preceding => preceding_nodes(ev, n),
        Axis::Attribute => {
            if let XNode::Node(id) = n {
                attr_nodes_of(ev.page, *id)
                    .into_iter()
                    .map(XNode::Attr)
                    .collect()
            } else {
                Vec::new()
            }
        }
        Axis::Namespace => Vec::new(),
    }
}

fn matches_test(ev: &EvalCtx, test: &NodeTest, axis: Axis, n: &XNode) -> bool {
    match test {
        NodeTest::Node => true,
        NodeTest::Text => matches!(n, XNode::Node(id) if ev.page.doc.links(*id).is_some_and(|l| l.kind == NodeKind::Text)),
        NodeTest::Comment => matches!(n, XNode::Node(id) if ev.page.doc.links(*id).is_some_and(|l| l.kind == NodeKind::Comment)),
        NodeTest::Pi(target) => match n {
            XNode::Node(id) if ev.page.doc.links(*id).is_some_and(|l| l.kind == NodeKind::ProcessingInstruction) => {
                target.as_ref().is_none_or(|want| {
                    ev.page
                        .doc
                        .pi_info(*id)
                        .is_some_and(|p| p.target.as_str() == want.as_str())
                })
            }
            _ => false,
        },
        NodeTest::Any { ns } => match n {
            XNode::Attr(a) if axis == Axis::Attribute => match ns {
                None => true,
                Some(uri) => a.ns.as_deref() == Some(uri.as_str()),
            },
            XNode::Node(id) if ev.page.node_type(*id) == 1 => match ns {
                None => true,
                Some(uri) => element_ns_uri(ev.page, *id).as_deref() == Some(uri.as_str()),
            },
            _ => false,
        },
        NodeTest::Name { ns, local } => match n {
            XNode::Attr(a) if axis == Axis::Attribute => {
                let attr_ns = a.ns.as_deref();
                if ns.is_none() && attr_ns.is_none() {
                    let owner_html = a.owner.is_some_and(|o| {
                        ev.is_html
                            && element_ns_uri(ev.page, o).as_deref() == Some(HTML_NS)
                    });
                    if owner_html {
                        a.local.eq_ignore_ascii_case(local)
                    } else {
                        a.local.as_str() == local.as_str()
                    }
                } else {
                    a.local.as_str() == local.as_str() && attr_ns == ns.as_deref()
                }
            }
            XNode::Node(id) if ev.page.node_type(*id) == 1 => {
                let Some(name) = ev.page.local_name(*id) else {
                    return false;
                };
                let name_text: &str = name.as_ref();
                let elem_ns = element_ns_uri(ev.page, *id);
                if ev.is_html && elem_ns.as_deref() == Some(HTML_NS) {
                    let ns_ok = ns.is_none() || ns.as_deref() == elem_ns.as_deref();
                    ns_ok && name_text.eq_ignore_ascii_case(local)
                } else if ev.is_html {
                    ns.is_some()
                        && elem_ns.as_deref() == ns.as_deref()
                        && name_text == local.as_str()
                } else {
                    elem_ns.as_deref() == ns.as_deref() && name_text == local.as_str()
                }
            }
            _ => false,
        },
    }
}

fn filter_by_predicates(
    mut nodes: Vec<XNode>,
    preds: &[Expr],
    ev: &EvalCtx,
) -> Result<Vec<XNode>, String> {
    for pred in preds {
        let size = nodes.len();
        let mut kept = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let ctx = Ctx { node: node.clone(), pos: i + 1, size };
            let v = eval_expr(ev, pred, &ctx)?;
            let keep = match v {
                Val::Num(k) => k == (i + 1) as f64,
                other => sbool(&other),
            };
            if keep {
                kept.push(node.clone());
            }
        }
        nodes = kept;
    }
    Ok(nodes)
}

fn apply_step(step: &Step, contexts: &[XNode], ev: &EvalCtx) -> Result<Vec<XNode>, String> {
    let mut out = Vec::new();
    for n in contexts {
        let mut picked: Vec<XNode> = axis_nodes(ev, step.axis, n)
            .into_iter()
            .filter(|m| matches_test(ev, &step.test, step.axis, m))
            .collect();
        picked = filter_by_predicates(picked, &step.preds, ev)?;
        out.extend(picked);
    }
    if contexts.len() == 1 {
        if step.axis.is_reverse() {
            out.reverse();
        }
        Ok(out)
    } else {
        Ok(sort_nodes(ev, out))
    }
}

fn local_name_of(page: &WavePage, n: &XNode) -> String {
    match n {
        XNode::Attr(a) => a.local.clone(),
        XNode::Node(id) => match page.doc.links(*id).map(|l| l.kind) {
            Some(NodeKind::Element) => page.local_name(*id).map(|l| l.to_string()).unwrap_or_default(),
            Some(NodeKind::ProcessingInstruction) => page
                .doc
                .pi_info(*id)
                .map(|p| p.target.clone())
                .unwrap_or_default(),
            _ => String::new(),
        },
    }
}

fn qualified_name_of(page: &WavePage, n: &XNode) -> String {
    match n {
        XNode::Attr(a) => {
            if let Some(p) = &a.prefix
                && !p.is_empty()
            {
                format!("{p}:{}", a.local)
            } else {
                a.local.clone()
            }
        }
        XNode::Node(id) => match page.doc.links(*id).map(|l| l.kind) {
            Some(NodeKind::Element) => {
                let local = page.local_name(*id).map(|l| l.to_string()).unwrap_or_default();
                let prefix = page
                    .doc
                    .element(*id)
                    .and_then(|e| e.prefix().map(|p| p.to_string()))
                    .filter(|s| !s.is_empty());
                if let Some(p) = prefix {
                    format!("{p}:{local}")
                } else {
                    local
                }
            }
            Some(NodeKind::ProcessingInstruction) => page
                .doc
                .pi_info(*id)
                .map(|p| p.target.clone())
                .unwrap_or_default(),
            _ => String::new(),
        },
    }
}

fn namespace_uri_of(page: &WavePage, n: &XNode) -> String {
    match n {
        XNode::Attr(a) => a.ns.clone().unwrap_or_default(),
        XNode::Node(id) if page.node_type(*id) == 1 => {
            element_ns_uri(page, *id).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn first_of_node_set(c: &Ctx, args: &[Expr], ev: &EvalCtx) -> Result<Option<XNode>, String> {
    if args.is_empty() {
        return Ok(Some(c.node.clone()));
    }
    let nodes = sort_nodes(ev, node_set_of(eval_expr(ev, &args[0], c)?)?);
    Ok(nodes.into_iter().next())
}

fn attr_id_value(page: &WavePage, el: NodeId) -> Option<String> {
    let data = page.doc.element(el)?;
    let pool = page.doc.attr_pool();
    let strings = page.doc.strings();
    for (rel, entry) in data.attrs(pool).iter().enumerate() {
        let slot = data.attr_start + rel as u32;
        if entry.name.ns() != NamespaceId::None {
            continue;
        }
        if pool.prefix(slot).is_some() {
            continue;
        }
        let local: &str = pool.names.name(entry.name).as_ref();
        if local == "id" {
            return Some(strings.get(entry.value).to_owned());
        }
    }
    None
}

fn xml_lang_value(page: &WavePage, el: NodeId) -> Option<String> {
    let data = page.doc.element(el)?;
    let pool = page.doc.attr_pool();
    let strings = page.doc.strings();
    for (rel, entry) in data.attrs(pool).iter().enumerate() {
        let slot = data.attr_start + rel as u32;
        let local: &str = pool.names.name(entry.name).as_ref();
        if local != "lang" {
            continue;
        }
        let prefix_xml = pool.prefix(slot).is_some_and(|p| {
            let s: &str = p.as_ref();
            s == "xml"
        });
        if entry.name.ns() == NamespaceId::Xml || prefix_xml {
            return Some(strings.get(entry.value).to_owned());
        }
    }
    None
}

fn id_lookup(ev: &EvalCtx, tokens: &[String]) -> Vec<XNode> {
    let Some(root) = ev.root else {
        return Vec::new();
    };
    let mut wanted: HashSet<String> = tokens
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if !wanted.is_empty()
            && ev.page.node_type(id) == 1
            && let Some(value) = attr_id_value(ev.page, id)
            && wanted.contains(&value)
        {
            found.push(XNode::Node(id));
            wanted.remove(&value);
        }
        let kids = x_children(ev.page, &XNode::Node(id));
        for kid in kids.into_iter().rev() {
            stack.push(kid);
        }
    }
    sort_nodes(ev, found)
}

fn split_xml_ws(s: &str) -> Vec<String> {
    s.split([' ', '\t', '\r', '\n'])
        .filter(|part| !part.is_empty())
        .map(|part| part.to_owned())
        .collect()
}

fn lang_matches(ev: &EvalCtx, start: &XNode, want: &str) -> bool {
    let mut cur = if let XNode::Attr(a) = start {
        a.owner.map(XNode::Node)
    } else {
        Some(start.clone())
    };
    while let Some(node) = cur {
        if let XNode::Node(id) = &node
            && ev.page.node_type(*id) == 1
            && let Some(lang) = xml_lang_value(ev.page, *id)
        {
            let l = ascii_lower(&lang);
            return l.as_str() == want || l.starts_with(&format!("{want}-"));
        }
        cur = parent_of(ev.page, &node);
    }
    false
}

fn eval_func(ev: &EvalCtx, name: &str, args: &[Expr], c: &Ctx) -> Result<Val, String> {
    match name {
        "last" => Ok(Val::Num(c.size as f64)),
        "position" => Ok(Val::Num(c.pos as f64)),
        "count" => {
            let nodes = node_set_of(eval_expr(ev, &args[0], c)?)?;
            Ok(Val::Num(nodes.len() as f64))
        }
        "id" => {
            let v = eval_expr(ev, &args[0], c)?;
            let tokens: Vec<String> = match &v {
                Val::Nodes(nodes) => {
                    let mut out = Vec::new();
                    for n in nodes {
                        out.extend(split_xml_ws(&xnode_string(ev.page, n)));
                    }
                    out
                }
                _ => split_xml_ws(&sstr(ev, &v)),
            };
            Ok(Val::Nodes(id_lookup(ev, &tokens)))
        }
        "local-name" => {
            let n = first_of_node_set(c, args, ev)?;
            Ok(Val::Str(n.map(|n| local_name_of(ev.page, &n)).unwrap_or_default()))
        }
        "namespace-uri" => {
            let n = first_of_node_set(c, args, ev)?;
            Ok(Val::Str(n.map(|n| namespace_uri_of(ev.page, &n)).unwrap_or_default()))
        }
        "name" => {
            let n = first_of_node_set(c, args, ev)?;
            Ok(Val::Str(n.map(|n| qualified_name_of(ev.page, &n)).unwrap_or_default()))
        }
        "string" => {
            if args.is_empty() {
                Ok(Val::Str(xnode_string(ev.page, &c.node)))
            } else {
                let v = eval_expr(ev, &args[0], c)?;
                Ok(Val::Str(sstr(ev, &v)))
            }
        }
        "concat" => {
            let mut out = String::new();
            for arg_expr in args {
                let v = eval_expr(ev, arg_expr, c)?;
                out.push_str(&sstr(ev, &v));
            }
            Ok(Val::Str(out))
        }
        "starts-with" | "contains" => {
            let a = sstr(ev, &eval_expr(ev, &args[0], c)?);
            let b = sstr(ev, &eval_expr(ev, &args[1], c)?);
            let res = if name == "starts-with" { a.starts_with(&b) } else { a.contains(&b) };
            Ok(Val::Bool(res))
        }
        "substring-before" | "substring-after" => {
            let s = sstr(ev, &eval_expr(ev, &args[0], c)?);
            let t = sstr(ev, &eval_expr(ev, &args[1], c)?);
            let out = match s.find(&t) {
                None => String::new(),
                Some(i) => {
                    if name == "substring-before" {
                        s[..i].to_owned()
                    } else {
                        s[i + t.len()..].to_owned()
                    }
                }
            };
            Ok(Val::Str(out))
        }
        "substring" => {
            let s = sstr(ev, &eval_expr(ev, &args[0], c)?);
            let chars: Vec<char> = s.chars().collect();
            let start = xpath_round(snum(ev, &eval_expr(ev, &args[1], c)?));
            let end = if args.len() > 2 {
                start + xpath_round(snum(ev, &eval_expr(ev, &args[2], c)?))
            } else {
                f64::INFINITY
            };
            let mut out = String::new();
            for (i, ch) in chars.iter().enumerate() {
                let pos = (i + 1) as f64;
                if pos >= start && pos < end {
                    out.push(*ch);
                }
            }
            Ok(Val::Str(out))
        }
        "string-length" => {
            let s = if args.is_empty() {
                xnode_string(ev.page, &c.node)
            } else {
                let v = eval_expr(ev, &args[0], c)?;
                sstr(ev, &v)
            };
            Ok(Val::Num(s.chars().count() as f64))
        }
        "normalize-space" => {
            let s = if args.is_empty() {
                xnode_string(ev.page, &c.node)
            } else {
                let v = eval_expr(ev, &args[0], c)?;
                sstr(ev, &v)
            };
            Ok(Val::Str(normalize_space(&s)))
        }
        "translate" => {
            let s = sstr(ev, &eval_expr(ev, &args[0], c)?);
            let from: Vec<char> = sstr(ev, &eval_expr(ev, &args[1], c)?).chars().collect();
            let to: Vec<char> = sstr(ev, &eval_expr(ev, &args[2], c)?).chars().collect();
            let mut out = String::new();
            for ch in s.chars() {
                match from.iter().position(|c| *c == ch) {
                    Some(i) => {
                        if let Some(mapped) = to.get(i) {
                            out.push(*mapped);
                        }
                    }
                    None => out.push(ch),
                }
            }
            Ok(Val::Str(out))
        }
        "boolean" => {
            let v = eval_expr(ev, &args[0], c)?;
            Ok(Val::Bool(sbool(&v)))
        }
        "not" => {
            let v = eval_expr(ev, &args[0], c)?;
            Ok(Val::Bool(!sbool(&v)))
        }
        "true" => Ok(Val::Bool(true)),
        "false" => Ok(Val::Bool(false)),
        "lang" => {
            let want = ascii_lower(&sstr(ev, &eval_expr(ev, &args[0], c)?));
            Ok(Val::Bool(lang_matches(ev, &c.node, &want)))
        }
        "number" => {
            if args.is_empty() {
                let s = xnode_string(ev.page, &c.node);
                Ok(Val::Num(string_to_number(&s)))
            } else {
                let v = eval_expr(ev, &args[0], c)?;
                Ok(Val::Num(snum(ev, &v)))
            }
        }
        "sum" => {
            let nodes = node_set_of(eval_expr(ev, &args[0], c)?)?;
            let mut total = 0.0;
            for n in nodes {
                total += string_to_number(&xnode_string(ev.page, &n));
            }
            Ok(Val::Num(total))
        }
        "floor" => {
            let v = snum(ev, &eval_expr(ev, &args[0], c)?);
            Ok(Val::Num(v.floor()))
        }
        "ceiling" => {
            let v = snum(ev, &eval_expr(ev, &args[0], c)?);
            Ok(Val::Num(v.ceil()))
        }
        "round" => {
            let v = snum(ev, &eval_expr(ev, &args[0], c)?);
            Ok(Val::Num(xpath_round(v)))
        }
        _ => Err(format!("Unknown XPath function: {name}")),
    }
}

fn eval_expr(ev: &EvalCtx, expr: &Expr, c: &Ctx) -> Result<Val, String> {
    match expr {
        Expr::Num(v) => Ok(Val::Num(*v)),
        Expr::Str(s) => Ok(Val::Str(s.clone())),
        Expr::Func(name, args) => eval_func(ev, name, args, c),
        Expr::Or(l, r) => {
            let lv = eval_expr(ev, l, c)?;
            if sbool(&lv) {
                return Ok(Val::Bool(true));
            }
            let rv = eval_expr(ev, r, c)?;
            Ok(Val::Bool(sbool(&rv)))
        }
        Expr::And(l, r) => {
            let lv = eval_expr(ev, l, c)?;
            if !sbool(&lv) {
                return Ok(Val::Bool(false));
            }
            let rv = eval_expr(ev, r, c)?;
            Ok(Val::Bool(sbool(&rv)))
        }
        Expr::Cmp(op, l, r) => {
            let lv = eval_expr(ev, l, c)?;
            let rv = eval_expr(ev, r, c)?;
            Ok(Val::Bool(compare(ev, &lv, &rv, op)))
        }
        Expr::Arith(op, l, r) => {
            let x = snum(ev, &eval_expr(ev, l, c)?);
            let y = snum(ev, &eval_expr(ev, r, c)?);
            let out = match *op {
                "+" => x + y,
                "-" => x - y,
                "*" => x * y,
                "div" => x / y,
                _ => x % y,
            };
            Ok(Val::Num(out))
        }
        Expr::Neg(e) => {
            let v = snum(ev, &eval_expr(ev, e, c)?);
            Ok(Val::Num(-v))
        }
        Expr::Union(l, r) => {
            let mut all = node_set_of(eval_expr(ev, l, c)?)?;
            all.extend(node_set_of(eval_expr(ev, r, c)?)?);
            Ok(Val::Nodes(sort_nodes(ev, all)))
        }
        Expr::Filter(e, preds) => {
            let nodes = node_set_of(eval_expr(ev, e, c)?)?;
            let sorted = sort_nodes(ev, nodes);
            Ok(Val::Nodes(filter_by_predicates(sorted, preds, ev)?))
        }
        Expr::Path(start, steps) => {
            let mut nodes: Vec<XNode> = match start {
                PathStart::Root => ev.root.map(XNode::Node).into_iter().collect(),
                PathStart::Context => vec![c.node.clone()],
                PathStart::Expr(e) => {
                    let v = eval_expr(ev, e, c)?;
                    sort_nodes(ev, node_set_of(v)?)
                }
            };
            for step in steps {
                nodes = apply_step(step, &nodes, ev)?;
            }
            Ok(Val::Nodes(nodes))
        }
    }
}

fn make_result(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Val,
    requested: i32,
    reuse: Option<Value>,
) -> Result<Value, JsError> {
    let mut resolved = requested;
    if resolved == ANY_TYPE {
        resolved = match &value {
            Val::Nodes(_) => UNORDERED_NODE_ITERATOR_TYPE,
            Val::Num(_) => NUMBER_TYPE,
            Val::Str(_) => STRING_TYPE,
            Val::Bool(_) => BOOLEAN_TYPE,
        };
    }
    if !(0..=9).contains(&resolved) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "The result type is not supported.",
        ));
    }
    let node_type = (4..=9).contains(&resolved);
    if node_type && !matches!(&value, Val::Nodes(_)) {
        return Err(type_error(
            "The result is not a node set, and therefore cannot be converted to the desired type.",
        ));
    }
    let (number, text, boolean) = match &value {
        Val::Nodes(nodes) => {
            let text = with_state(|s| {
                nodes
                    .first()
                    .map(|n| xnode_string(&s.page, n))
                    .unwrap_or_default()
            });
            let number = string_to_number(&text);
            (number, text, !nodes.is_empty())
        }
        Val::Num(n) => (*n, num_str(*n), *n != 0.0 && !n.is_nan()),
        Val::Str(s) => (string_to_number(s), s.clone(), !s.is_empty()),
        Val::Bool(b) => (if *b { 1.0 } else { 0.0 }, b.to_string(), *b),
    };
    let len = match &value {
        Val::Nodes(nodes) => nodes.len() as i32,
        _ => 0,
    };
    let single = if let (
        Val::Nodes(nodes),
        ANY_UNORDERED_NODE_TYPE | FIRST_ORDERED_NODE_TYPE,
    ) = (&value, resolved)
    {
        nodes
            .first()
            .map(|n| wrap_xnode(vm, host, n))
            .unwrap_or(Value::NULL)
    } else {
        Value::NULL
    };
    let entries = vec![
        ("resultType", Value::from_i32(resolved)),
        ("snapshotLength", Value::from_i32(len)),
        ("singleNodeValue", single),
        ("numberValue", Value::from_number(number)),
        ("stringValue", str_value(vm, &text)),
        (
            "booleanValue",
            if boolean { Value::TRUE } else { Value::FALSE },
        ),
    ];
    let obj = match reuse {
        Some(existing) => {
            for &(name, val) in &entries {
                set_prop(vm, host, existing, name, val)?;
            }
            existing
        }
        None => {
            let proto = global_proto(vm, host, "XPathResult");
            make_plain_object_with_proto(vm, host, proto, &entries)
        }
    };
    set_internal(vm, host, obj, "__ks_xpath_result", Value::TRUE);
    set_internal(vm, host, obj, "__ks_xpath_type", Value::from_i32(resolved));
    set_internal(
        vm,
        host,
        obj,
        "__ks_xpath_epoch",
        Value::from_number(current_dom_epoch() as f64),
    );
    set_internal(vm, host, obj, "__ks_xpath_idx", Value::from_i32(0));
    if let Val::Nodes(nodes) = &value {
        let items: Vec<Value> = nodes.iter().map(|n| wrap_xnode(vm, host, n)).collect();
        let array = make_js_array(vm, host, &items, None);
        set_internal(vm, host, obj, "__ks_xpath_nodes", array);
        set_internal(vm, host, obj, "__ks_xpath_len", Value::from_i32(len));
    } else {
        set_internal(vm, host, obj, "__ks_xpath_nodes", Value::NULL);
        set_internal(vm, host, obj, "__ks_xpath_len", Value::from_i32(0));
    }
    Ok(obj)
}

fn wrap_xnode(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, n: &XNode) -> Value {
    match n {
        XNode::Node(id) => wrap_node(vm, *id),
        XNode::Attr(a) => {
            let name = if let Some(p) = &a.prefix
                && !p.is_empty()
            {
                format!("{p}:{}", a.local)
            } else {
                a.local.clone()
            };
            let proto = global_proto(vm, host, "Attr");
            let name_v = str_value(vm, &name);
            let local_v = str_value(vm, &a.local);
            let value_v = str_value(vm, &a.value);
            let ns_v = if let Some(s) = &a.ns {
                str_value(vm, s)
            } else {
                Value::NULL
            };
            let prefix_v = if let Some(p) = &a.prefix {
                str_value(vm, p)
            } else {
                Value::NULL
            };
            let owner_v = if let Some(id) = a.owner {
                wrap_node(vm, id)
            } else {
                Value::NULL
            };
            make_plain_object_with_proto(
                vm,
                host,
                proto,
                &[
                    ("name", name_v),
                    ("nodeName", name_v),
                    ("localName", local_v),
                    ("value", value_v),
                    ("nodeValue", value_v),
                    ("textContent", value_v),
                    ("namespaceURI", ns_v),
                    ("prefix", prefix_v),
                    ("ownerElement", owner_v),
                    ("specified", Value::TRUE),
                    ("nodeType", Value::from_i32(2)),
                ],
            )
        }
    }
}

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
