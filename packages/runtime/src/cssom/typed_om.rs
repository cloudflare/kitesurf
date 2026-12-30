// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Typed OM (`CSSStyleValue`, `CSSUnitValue`, `CSSKeywordValue`, `CSSMathValue`,
//! `StylePropertyMap`) and the geometry objects that transform values return.

use std::fmt::Write as _;

use cssparser::Parser;
use style::context::QuirksMode;
use style::parser::{Parse, ParserContext};
use style::properties::{PropertyId, parse_style_attribute};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::typed_om::numeric_declaration::NumericDeclaration;
use style::typed_om::{
    MathValue, NumericValue, PerspectiveValue, ToTyped, TransformComponent, TypedValue,
    UnparsedSegment,
};
use style::values::specified::calc::{CalcNode, CalcParseFlags, PercentageContext};
use style_traits::{ParseError, ParsingMode, StyleParseErrorKind, ToCss};
use url::Url;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_own_property_desc, get_property, is_callable};

use crate::state::install_method;
use crate::strings::intern_js_str;

use super::helpers::{arg_str, global_ctor_proto};

const LAZY_SET_BIT: u16 = 0x8000;
const CSS_LAZY_BASE: u16 = 0x1000;
const ELEMENT_ATTR_MAP_CODE: u16 = 0x2000;
const ELEMENT_COMPUTED_MAP_CODE: u16 = 0x2001;
const RULE_STYLE_MAP_CODE: u16 = 0x2002;

const GLOBAL_LAZY_NAMES: &[&str] = &[
    "CSSStyleValue",
    "CSSImageValue",
    "CSSKeywordValue",
    "CSSNumericValue",
    "CSSUnitValue",
    "CSSMathValue",
    "CSSMathSum",
    "CSSMathProduct",
    "CSSMathNegate",
    "CSSMathInvert",
    "CSSMathMin",
    "CSSMathMax",
    "CSSMathClamp",
    "CSSNumericArray",
    "CSSColorValue",
    "CSSRGB",
    "CSSHSL",
    "CSSHWB",
    "CSSLab",
    "CSSLCH",
    "CSSOKLab",
    "CSSOKLCH",
    "CSSColor",
    "CSSUnparsedValue",
    "CSSVariableReferenceValue",
    "StylePropertyMapReadOnly",
    "StylePropertyMap",
    "CSSTransformValue",
    "CSSTransformComponent",
    "CSSTranslate",
    "CSSRotate",
    "CSSScale",
    "CSSSkew",
    "CSSSkewX",
    "CSSSkewY",
    "CSSPerspective",
    "CSSMatrixComponent",
    "DOMMatrixReadOnly",
    "DOMMatrix",
    "DOMPointReadOnly",
    "DOMPoint",
    "SVGMatrix",
    "WebKitCSSMatrix",
    "SVGPoint",
];

const CSS_FACTORY_NAMES: &[&str] = &[
    "number", "percent", "px", "cm", "mm", "Q", "in", "pt", "pc", "em", "ex", "ch", "cap", "ic",
    "rem", "lh", "rlh", "rcap", "rch", "rex", "ric", "vw", "vh", "vi", "vb", "vmin", "vmax", "svw",
    "svh", "svi", "svb", "svmin", "svmax", "lvw", "lvh", "lvi", "lvb", "lvmin", "lvmax", "dvw",
    "dvh", "dvi", "dvb", "dvmin", "dvmax", "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax", "deg",
    "grad", "rad", "turn", "s", "ms", "Hz", "kHz", "dpi", "dpcm", "dppx", "fr",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum LazyKind {
    Global,
    CssFactory,
    ElementAttrMap,
    ElementComputedMap,
    RuleStyleMap,
}

impl LazyKind {
    fn enumerable(self) -> bool {
        !matches!(self, Self::Global)
    }

    fn writable(self) -> bool {
        !matches!(self, Self::ElementAttrMap | Self::RuleStyleMap)
    }
}

fn lazy_spec(code: u16) -> Option<(&'static str, LazyKind)> {
    if let Some(name) = GLOBAL_LAZY_NAMES.get(usize::from(code)) {
        return Some((name, LazyKind::Global));
    }
    if let Some(offset) = code.checked_sub(CSS_LAZY_BASE)
        && let Some(name) = CSS_FACTORY_NAMES.get(usize::from(offset))
    {
        return Some((name, LazyKind::CssFactory));
    }
    match code {
        ELEMENT_ATTR_MAP_CODE => Some(("attributeStyleMap", LazyKind::ElementAttrMap)),
        ELEMENT_COMPUTED_MAP_CODE => Some(("computedStyleMap", LazyKind::ElementComputedMap)),
        RULE_STYLE_MAP_CODE => Some(("styleMap", LazyKind::RuleStyleMap)),
        _ => None,
    }
}

fn typed_om_ready(vm: &mut Vm) -> bool {
    crate::state::private_global(vm, "__ks_typed_om_ready").is_some()
}

fn lazy_meta_scan_active(vm: &mut Vm) -> bool {
    crate::state::private_global(vm, "__ks_lazy_meta_scan")
        .is_some_and(|value| value.as_bool() == Some(true))
}

fn typed_om_placeholder_fn(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(ErrorKind::TypeError, "Illegal constructor"))
}

fn typed_om_placeholder(vm: &mut Vm) -> Value {
    if let Some(value) = crate::state::private_global(vm, "__ks_typed_om_placeholder") {
        return value;
    }
    let atom = vm.intern("CSSStyleValue");
    let placeholder = vm.register_native(atom, typed_om_placeholder_fn);
    crate::state::declare_private_global(vm, "__ks_typed_om_placeholder", placeholder);
    placeholder
}

fn ensure_typed_om(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    if typed_om_ready(vm) {
        return Ok(());
    }
    let Some(global) = vm.global_object else {
        return Ok(());
    };
    let style_atom = vm.intern("parseStyle");
    let parse_style = vm.register_native(style_atom, js_parse_style);
    crate::state::hooks_set(vm, host, "parseStyle", parse_style);
    let numeric_atom = vm.intern("parseNumeric");
    let parse_numeric = vm.register_native(numeric_atom, js_parse_numeric);
    crate::state::hooks_set(vm, host, "parseNumeric", parse_numeric);
    let canon_atom = vm.intern("canonicalize");
    let canonicalize = vm.register_native(canon_atom, js_canonicalize);
    crate::state::hooks_set(vm, host, "canonicalize", canonicalize);
    let hooks = crate::state::hooks_object(vm);
    let func = vm.eval_source(TYPED_OM_JS, host)?;
    vm.call_value(
        func,
        Value::UNDEFINED,
        &[Value::from_object(global), hooks],
        host,
    )?;
    crate::state::declare_private_global(vm, "__ks_typed_om_ready", Value::TRUE);
    crate::state::declare_private_global(vm, "__ks_lazy_meta_scan", Value::TRUE);
    crate::idl::apply_webidl_metadata(vm, host);
    crate::state::declare_private_global(vm, "__ks_lazy_meta_scan", Value::FALSE);
    Ok(())
}

fn install_lazy_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    code: u16,
    kind: LazyKind,
) {
    let atom = vm.intern(name);
    let getter = vm.register_magic_native(atom, typed_om_lazy, code);
    let setter = kind
        .writable()
        .then(|| vm.register_magic_native(atom, typed_om_lazy, code | LAZY_SET_BIT));
    let descriptor = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: setter,
        enumerable: Some(kind.enumerable()),
        configurable: Some(true),
    };
    let key = intern_js_str(vm, name);
    let _ = define_own_property(vm, host, Value::from_object(target), key, &descriptor);
}

fn lazy_target(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, kind: LazyKind) -> Option<ObjectId> {
    match kind {
        LazyKind::Global => vm.global_object,
        LazyKind::CssFactory => {
            let global = vm.global_object?;
            let atom = vm.intern("CSS");
            get_property(vm, host, Value::from_object(global), atom)
                .ok()?
                .as_object()
        }
        LazyKind::ElementAttrMap | LazyKind::ElementComputedMap => {
            global_ctor_proto(vm, host, "Element")
        }
        LazyKind::RuleStyleMap => global_ctor_proto(vm, host, "CSSStyleRule"),
    }
}

fn read_installed_typed_om_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    kind: LazyKind,
    receiver: Value,
) -> Result<Value, JsError> {
    let key = intern_js_str(vm, name);
    if let Some(target) = lazy_target(vm, host, kind)
        && let Some(descriptor) = get_own_property_desc(vm, host, Value::from_object(target), key)?
    {
        if let Some(value) = descriptor.value {
            return Ok(value);
        }
        if let Some(getter) = descriptor.get
            && is_callable(vm, getter)
        {
            return vm.call_value(getter, receiver, &[], host);
        }
    }
    let fallback = if receiver.is_object() {
        receiver
    } else {
        vm.global_object
            .map(Value::from_object)
            .unwrap_or(Value::UNDEFINED)
    };
    let atom = vm.intern(name);
    get_property(vm, host, fallback, atom)
}

fn define_typed_om_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    kind: LazyKind,
    receiver: Value,
    value: Value,
) -> Result<Value, JsError> {
    let target = if receiver.is_object() {
        receiver
    } else if let Some(global) = vm.global_object {
        Value::from_object(global)
    } else {
        return Ok(value);
    };
    let key = intern_js_str(vm, name);
    let descriptor = PropDesc::data(value, true, kind.enumerable(), true);
    let _ = define_own_property(vm, host, target, key, &descriptor)?;
    Ok(value)
}

fn typed_om_lazy(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let is_setter = magic & LAZY_SET_BIT != 0;
    let code = magic & !LAZY_SET_BIT;
    let Some((name, kind)) = lazy_spec(code) else {
        return Ok(Value::UNDEFINED);
    };
    if is_setter {
        ensure_typed_om(vm, host)?;
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        return define_typed_om_override(vm, host, name, kind, this, value);
    }
    if kind == LazyKind::Global
        && !typed_om_ready(vm)
        && (!vm.has_active_frames() || lazy_meta_scan_active(vm))
    {
        return Ok(typed_om_placeholder(vm));
    }
    ensure_typed_om(vm, host)?;
    read_installed_typed_om_property(vm, host, name, kind, this)
}

pub(super) fn install_typed_om(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if typed_om_ready(vm) {
        return;
    }
    let Some(global) = vm.global_object else {
        return;
    };
    for (index, name) in GLOBAL_LAZY_NAMES.iter().enumerate() {
        install_lazy_property(vm, host, global, name, index as u16, LazyKind::Global);
    }
    if let Some(css) = lazy_target(vm, host, LazyKind::CssFactory) {
        for (index, name) in CSS_FACTORY_NAMES.iter().enumerate() {
            let code = CSS_LAZY_BASE + index as u16;
            install_lazy_property(vm, host, css, name, code, LazyKind::CssFactory);
        }
    }
    if let Some(element) = global_ctor_proto(vm, host, "Element") {
        install_lazy_property(
            vm,
            host,
            element,
            "attributeStyleMap",
            ELEMENT_ATTR_MAP_CODE,
            LazyKind::ElementAttrMap,
        );
        install_lazy_property(
            vm,
            host,
            element,
            "computedStyleMap",
            ELEMENT_COMPUTED_MAP_CODE,
            LazyKind::ElementComputedMap,
        );
    }
    if let Some(rule) = global_ctor_proto(vm, host, "CSSStyleRule") {
        install_lazy_property(
            vm,
            host,
            rule,
            "styleMap",
            RULE_STYLE_MAP_CODE,
            LazyKind::RuleStyleMap,
        );
    }
}

fn js_parse_style(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let property = arg_str(vm, args, 0);
    let text = arg_str(vm, args, 1);
    match parse_typed_style_value_json(&property, &text) {
        Ok(json) => Ok(intern_js_str(vm, &json)),
        Err(_) => Ok(Value::NULL),
    }
}

fn js_parse_numeric(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_str(vm, args, 0);
    match parse_typed_numeric_value_json(&text) {
        Some(json) => Ok(intern_js_str(vm, &json)),
        None => Ok(Value::NULL),
    }
}

fn js_canonicalize(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let css = arg_str(vm, args, 0);
    let count = canonicalize_inline_style_count(&css).min(i32::MAX as usize);
    Ok(Value::from_i32(count as i32))
}

fn json_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_f32(out: &mut String, value: f32) {
    if value.is_finite() {
        let _ = write!(out, "{value}");
    } else {
        out.push_str("null");
    }
}

fn push_bool(out: &mut String, value: bool) {
    out.push_str(if value { "true" } else { "false" });
}

fn push_unparsed_segments(out: &mut String, segments: &[UnparsedSegment]) {
    out.push('[');
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        match segment {
            UnparsedSegment::String(value) => {
                out.push_str("{\"type\":\"string\",\"value\":");
                json_string(out, &value.to_string());
                out.push('}');
            }
            UnparsedSegment::VariableReference(reference) => {
                out.push_str("{\"type\":\"variable\",\"name\":");
                json_string(out, &reference.variable.to_string());
                if reference.has_fallback {
                    out.push_str(",\"fallback\":");
                    push_unparsed_segments(out, &reference.fallback);
                }
                out.push('}');
            }
        }
    }
    out.push(']');
}

fn push_numeric_list(out: &mut String, kind: &str, values: &[NumericValue]) {
    out.push_str("{\"type\":\"");
    out.push_str(kind);
    out.push_str("\",\"values\":[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_numeric(out, value);
    }
    out.push_str("]}");
}

fn push_math(out: &mut String, value: &MathValue) {
    match value {
        MathValue::Sum(value) => push_numeric_list(out, "sum", &value.values),
        MathValue::Product(value) => push_numeric_list(out, "product", &value.values),
        MathValue::Min(value) => push_numeric_list(out, "min", &value.values),
        MathValue::Max(value) => push_numeric_list(out, "max", &value.values),
        MathValue::Negate(value) => {
            out.push_str("{\"type\":\"negate\",\"value\":");
            push_numeric(out, &value.value);
            out.push('}');
        }
        MathValue::Invert(value) => {
            out.push_str("{\"type\":\"invert\",\"value\":");
            push_numeric(out, &value.value);
            out.push('}');
        }
        MathValue::Clamp(value) => {
            out.push_str("{\"type\":\"clamp\",\"lower\":");
            push_numeric(out, &value.values[0]);
            out.push_str(",\"value\":");
            push_numeric(out, &value.values[1]);
            out.push_str(",\"upper\":");
            push_numeric(out, &value.values[2]);
            out.push('}');
        }
    }
}

fn push_numeric(out: &mut String, value: &NumericValue) {
    match value {
        NumericValue::Unit(unit) => {
            out.push_str("{\"type\":\"unit\",\"value\":");
            push_f32(out, unit.value);
            out.push_str(",\"unit\":");
            json_string(out, unit.unit_str());
            out.push('}');
        }
        NumericValue::Math(math) => push_math(out, math),
    }
}

fn push_perspective(out: &mut String, value: &PerspectiveValue) {
    match value {
        PerspectiveValue::Numeric(numeric) => push_numeric(out, numeric),
        PerspectiveValue::Keyword(keyword) => {
            out.push_str("{\"type\":\"keyword\",\"value\":");
            json_string(out, &keyword.0.to_string());
            out.push('}');
        }
    }
}

fn push_matrix(
    out: &mut String,
    matrix: &style::values::generics::transform::GenericMatrix3D<f32>,
) {
    let values = [
        matrix.m11, matrix.m12, matrix.m13, matrix.m14, matrix.m21, matrix.m22, matrix.m23,
        matrix.m24, matrix.m31, matrix.m32, matrix.m33, matrix.m34, matrix.m41, matrix.m42,
        matrix.m43, matrix.m44,
    ];
    out.push('[');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_f32(out, *value);
    }
    out.push(']');
}

fn push_transform(out: &mut String, value: &TransformComponent) {
    match value {
        TransformComponent::Translate(component) => {
            out.push_str("{\"type\":\"translate\",\"x\":");
            push_numeric(out, &component.x);
            out.push_str(",\"y\":");
            push_numeric(out, &component.y);
            out.push_str(",\"z\":");
            push_numeric(out, &component.z);
            out.push_str(",\"is_2d\":");
            push_bool(out, component.is_2d);
            out.push('}');
        }
        TransformComponent::Rotate(component) => {
            out.push_str("{\"type\":\"rotate\",\"angle\":");
            push_numeric(out, &component.angle);
            out.push_str(",\"x\":");
            push_numeric(out, &component.x);
            out.push_str(",\"y\":");
            push_numeric(out, &component.y);
            out.push_str(",\"z\":");
            push_numeric(out, &component.z);
            out.push_str(",\"is_2d\":");
            push_bool(out, component.is_2d);
            out.push('}');
        }
        TransformComponent::Scale(component) => {
            out.push_str("{\"type\":\"scale\",\"x\":");
            push_numeric(out, &component.x);
            out.push_str(",\"y\":");
            push_numeric(out, &component.y);
            out.push_str(",\"z\":");
            push_numeric(out, &component.z);
            out.push_str(",\"is_2d\":");
            push_bool(out, component.is_2d);
            out.push('}');
        }
        TransformComponent::Skew(component) => {
            out.push_str("{\"type\":\"skew\",\"ax\":");
            push_numeric(out, &component.ax);
            out.push_str(",\"ay\":");
            push_numeric(out, &component.ay);
            out.push('}');
        }
        TransformComponent::SkewX(angle) => {
            out.push_str("{\"type\":\"skew_x\",\"angle\":");
            push_numeric(out, angle);
            out.push('}');
        }
        TransformComponent::SkewY(angle) => {
            out.push_str("{\"type\":\"skew_y\",\"angle\":");
            push_numeric(out, angle);
            out.push('}');
        }
        TransformComponent::Perspective(component) => {
            out.push_str("{\"type\":\"perspective\",\"length\":");
            push_perspective(out, &component.length);
            out.push('}');
        }
        TransformComponent::Matrix(component) => {
            out.push_str("{\"type\":\"matrix\",\"matrix\":");
            push_matrix(out, &component.matrix);
            out.push_str(",\"is_2d\":");
            push_bool(out, component.is_2d);
            out.push('}');
        }
    }
}

fn push_typed(out: &mut String, value: &TypedValue) {
    match value {
        TypedValue::Unparsed(segments) => {
            out.push_str("{\"type\":\"unparsed\",\"segments\":");
            push_unparsed_segments(out, segments);
            out.push('}');
        }
        TypedValue::Keyword(keyword) => {
            out.push_str("{\"type\":\"keyword\",\"value\":");
            json_string(out, &keyword.0.to_string());
            out.push('}');
        }
        TypedValue::Numeric(numeric) => push_numeric(out, numeric),
        TypedValue::Transform(components) => {
            out.push_str("{\"type\":\"transform\",\"components\":[");
            for (index, component) in components.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_transform(out, component);
            }
            out.push_str("]}");
        }
        TypedValue::Image(image) => {
            out.push_str("{\"type\":\"generic\",\"css_text\":");
            json_string(out, &image.to_css_string());
            out.push('}');
        }
    }
}

fn parse_typed_style_value_json(property_name: &str, css_text: &str) -> Result<String, String> {
    let property = PropertyId::parse_enabled_for_all_content(property_name)
        .map_err(|_| "unknown CSS property".to_owned())?;
    let name = property.to_css_string();
    let url = Url::parse("about:kitesurf-inline-style").map_err(|_| "bad URL".to_owned())?;
    let url_data = UrlExtraData::from(url);
    let block = parse_style_attribute(
        &format!("{name}: {css_text}"),
        &url_data,
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    );
    if block
        .declaration_importance_iter()
        .any(|(_, importance)| importance.important())
    {
        return Err("property values cannot include !important".to_owned());
    }
    let mut canonical = String::new();
    block
        .property_value_to_css(&property, &mut canonical)
        .map_err(|_| "invalid CSS property value".to_owned())?;
    let mut out = String::from("{\"values\":[");
    match block.property_value_to_typed_value_list(&property) {
        Ok(Some(values)) => {
            for (index, value) in values.values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_typed(&mut out, value);
            }
        }
        Ok(None) => {
            out.push_str("{\"type\":\"generic\",\"css_text\":");
            json_string(&mut out, &canonical);
            out.push('}');
        }
        Err(()) => return Err("invalid CSS property value".to_owned()),
    }
    out.push_str("]}");
    Ok(out)
}

fn parse_typed_math_function(
    context: &ParserContext,
    input: &mut Parser,
) -> Result<CalcNode, ParseError> {
    let name = input.expect_function()?.clone();
    let function = CalcNode::math_function(context, &name)?;
    let node = CalcNode::parse(
        context,
        input,
        function,
        CalcParseFlags::new(PercentageContext::allowed()),
    )?;
    let mut simplified = node.clone();
    simplified.simplify_and_sort();
    simplified
        .numeric_type_as_calc_type()
        .map_err(|()| ParseError::custom(StyleParseErrorKind::UnspecifiedError))?;
    Ok(node)
}

fn parse_typed_numeric_value_json(css_text: &str) -> Option<String> {
    let url = Url::parse("about:kitesurf-typed-numeric").ok()?;
    let url_data = UrlExtraData::from(url);
    let context = ParserContext::new(
        Origin::Author,
        &url_data,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let parsed =
        Parser::new(css_text).parse_entirely(|input| NumericDeclaration::parse(&context, input));
    let typed = match parsed {
        Ok(declaration) => declaration.to_typed_value(),
        Err(_) => {
            let node = Parser::new(css_text)
                .parse_entirely(|input| parse_typed_math_function(&context, input))
                .ok()?;
            node.to_typed_value()
        }
    };
    match typed {
        Some(TypedValue::Numeric(value)) => {
            let mut out = String::new();
            push_numeric(&mut out, &value);
            Some(out)
        }
        _ => None,
    }
}

fn canonicalize_inline_style_count(css: &str) -> usize {
    let Ok(url) = Url::parse("about:kitesurf-inline-style") else {
        return 0;
    };
    let url_data = UrlExtraData::from(url);
    let block = parse_style_attribute(
        css,
        &url_data,
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    );
    let mut count = 0usize;
    for (declaration, _importance) in block.declaration_importance_iter() {
        let mut value = String::new();
        if declaration.to_css(&mut value).is_ok() {
            count += 1;
        }
    }
    count
}

const TYPED_OM_JS: &str = r##"(function(g, ks){
"use strict";
var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas, slotDelete = ks.slotDelete;
function slotMap(name) {
  return {
    get: function(o) { return slotGet(o, name); },
    set: function(o, v) { slotSet(o, name, v); },
    has: function(o) { return slotHas(o, name); },
    "delete": function(o) { return slotDelete(o, name); }
  };
}
var objectCreate = g.Object.create, objectKeys = g.Object.keys, arraySort = g.Array.prototype.sort;
function stringSet(values) {
  var o = objectCreate(null);
  for (var i = 0; i < values.length; i++) o["$" + values[i]] = true;
  return { has: function(v) { return o["$" + v] === true; } };
}
var isProtoOf = Object.prototype.isPrototypeOf;
var NUMERIC_TYPES = ["length", "angle", "time", "frequency", "resolution", "flex", "percent"];
var UNIT_TYPES = {
  "number": null,
  "percent": "percent",
  "em": "length", "ex": "length", "ch": "length", "cap": "length", "ic": "length",
  "rem": "length", "rcap": "length", "rch": "length", "rex": "length", "ric": "length",
  "lh": "length", "rlh": "length",
  "vw": "length", "vh": "length", "vi": "length", "vb": "length", "vmin": "length",
  "vmax": "length", "cm": "length", "mm": "length",
  "svw": "length", "svh": "length", "svi": "length", "svb": "length",
  "svmin": "length", "svmax": "length",
  "lvw": "length", "lvh": "length", "lvi": "length", "lvb": "length",
  "lvmin": "length", "lvmax": "length",
  "dvw": "length", "dvh": "length", "dvi": "length", "dvb": "length",
  "dvmin": "length", "dvmax": "length",
  "cqw": "length", "cqh": "length", "cqi": "length", "cqb": "length",
  "cqmin": "length", "cqmax": "length",
  "q": "length", "in": "length", "pt": "length", "pc": "length", "px": "length",
  "deg": "angle", "grad": "angle", "rad": "angle", "turn": "angle",
  "s": "time", "ms": "time",
  "hz": "frequency", "khz": "frequency",
  "dpi": "resolution", "dpcm": "resolution", "dppx": "resolution",
  "fr": "flex"
};
var UNIT_FACTORS = {
  "px": 1,
  "cm": 96 / 2.54,
  "mm": 96 / 25.4,
  "q": 96 / 101.6,
  "in": 96,
  "pt": 96 / 72,
  "pc": 16,
  "deg": 1,
  "grad": 0.9,
  "rad": 180 / Math.PI,
  "turn": 360,
  "s": 1,
  "ms": 0.001,
  "hz": 1,
  "khz": 1000,
  "dppx": 1,
  "dpi": 1 / 96,
  "dpcm": 2.54 / 96
};

function numericType(unit) {
  var type = UNIT_TYPES[String(unit).toLowerCase()];
  var out = {};
  if (type) out[type] = 1;
  return out;
}
function cloneType(type) {
  return Object.assign({}, type);
}
function typeEquals(a, b) {
  for (var i = 0; i < NUMERIC_TYPES.length; i++) {
    var type = NUMERIC_TYPES[i];
    if (a[type] !== b[type]) return false;
  }
  return a.percentHint === b.percentHint;
}
function applyPercentHint(type, hint) {
  var out = cloneType(type);
  var percent = out.percent || 0;
  delete out.percent;
  if (percent) out[hint] = (out[hint] || 0) + percent;
  out.percentHint = hint;
  return out;
}
function addTypes(a, b) {
  if (a.percentHint && b.percentHint && a.percentHint !== b.percentHint) {
    throw new TypeError("Incompatible numeric types");
  }
  var existingHint = a.percentHint || b.percentHint;
  if (existingHint) {
    var left = applyPercentHint(a, existingHint);
    var right = applyPercentHint(b, existingHint);
    if (typeEquals(left, right)) return left;
    throw new TypeError("Incompatible numeric types");
  }
  if (typeEquals(a, b)) return cloneType(a);
  for (var i = 0; i < NUMERIC_TYPES.length; i++) {
    var hint = NUMERIC_TYPES[i];
    if (hint === "percent") continue;
    var hintedLeft = applyPercentHint(a, hint);
    var hintedRight = applyPercentHint(b, hint);
    if (typeEquals(hintedLeft, hintedRight)) return hintedLeft;
  }
  throw new TypeError("Incompatible numeric types");
}
function multiplyTypes(a, b) {
  if (a.percentHint && b.percentHint && a.percentHint !== b.percentHint) {
    throw new TypeError("Incompatible numeric types");
  }
  var hint = a.percentHint || b.percentHint;
  var left = hint ? applyPercentHint(a, hint) : a;
  var right = hint ? applyPercentHint(b, hint) : b;
  var out = hint ? { percentHint: hint } : {};
  for (var i = 0; i < NUMERIC_TYPES.length; i++) {
    var type = NUMERIC_TYPES[i];
    var exponent = (left[type] || 0) + (right[type] || 0);
    if (exponent) out[type] = exponent;
  }
  return out;
}
function invertType(type) {
  var out = type.percentHint ? { percentHint: type.percentHint } : {};
  for (var i = 0; i < NUMERIC_TYPES.length; i++) {
    var base = NUMERIC_TYPES[i];
    if (type[base]) out[base] = -type[base];
  }
  return out;
}
function formatNumber(value) {
  if (Object.is(value, -0)) return "0";
  return String(value);
}
function normalizeUnit(value, invalidUnitIsTypeError) {
  var unit = String(value).toLowerCase();
  if (!(unit in UNIT_TYPES)) {
    if (invalidUnitIsTypeError) throw new TypeError("Invalid unit: " + String(value));
    throw new DOMException("Invalid unit: " + String(value), "SyntaxError");
  }
  return unit;
}

class CSSStyleValue {
  constructor(cssText, associatedProperty) {
    if (cssText === undefined) cssText = "";
    if (associatedProperty === undefined) associatedProperty = null;
    this._cssText = String(cssText);
    this._associatedProperty = associatedProperty;
  }
  static parse(propertyName, cssText) {
    return CSSStyleValue.parseAll(propertyName, cssText)[0];
  }
  static parseAll(propertyName, cssText) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    var text = String(cssText);
    if (!text || hasTopLevelSemicolon(text) || hasTopLevelImportant(text)) {
      throw new TypeError("Invalid value for " + property);
    }
    if (!property.startsWith("--")) {
      if (canonicalizeInlineStyle(property + ": " + text).length === 0) {
        throw new TypeError("Invalid value for " + property);
      }
    }
    var typed = reifyTypedList(property, text);
    if (typed) return typed;
    var parts = LIST_VALUED_PROPERTIES.has(property) ? splitTopLevelCommas(text) : [text];
    return parts.map(function (part) {
      return reify(property, part) || new CSSStyleValue(part, property);
    });
  }
  toString() {
    return this._cssText;
  }
}

class CSSImageValue extends CSSStyleValue {}

class CSSKeywordValue extends CSSStyleValue {
  constructor(value) {
    var text = String(value);
    if (!text) throw new TypeError("CSS keyword must not be empty");
    super(text);
    this._value = text;
  }
  get value() {
    return this._value;
  }
  set value(value) {
    var text = String(value);
    if (!text) throw new TypeError("CSS keyword must not be empty");
    this._value = text;
    this._cssText = text;
  }
}

class CSSNumericValue extends CSSStyleValue {
  static parse(cssText) {
    var text = String(cssText);
    var parsed = typedValueFromDto(callTypedParser("parseTypedNumericValue", text));
    if (!(parsed instanceof CSSNumericValue)) {
      throw new DOMException("Invalid CSS numeric value", "SyntaxError");
    }
    return parsed;
  }
  type() {
    return numericType("number");
  }
  add() {
    var values = Array.prototype.slice.call(arguments);
    if (!values.length) return this;
    return simplifyAddLike([this].concat(values.map(toNumericValue)), "sum");
  }
  sub() {
    var values = Array.prototype.slice.call(arguments);
    if (!values.length) return this;
    return simplifyAddLike(
      [this].concat(values.map(function (value) {
        return negateForArithmetic(toNumericValue(value));
      })),
      "sum"
    );
  }
  mul() {
    var values = Array.prototype.slice.call(arguments);
    if (!values.length) return this;
    return simplifyProduct([this].concat(values.map(toNumericValue)));
  }
  div() {
    var values = Array.prototype.slice.call(arguments);
    if (!values.length) return this;
    return simplifyProduct(
      [this].concat(values.map(function (value) {
        return invertForArithmetic(toNumericValue(value));
      }))
    );
  }
  min() {
    var values = Array.prototype.slice.call(arguments);
    if (!values.length) return this;
    return simplifyAddLike([this].concat(values.map(toNumericValue)), "min");
  }
  max() {
    var values = Array.prototype.slice.call(arguments);
    if (!values.length) return this;
    return simplifyAddLike([this].concat(values.map(toNumericValue)), "max");
  }
  equals() {
    var values = Array.prototype.slice.call(arguments);
    for (var i = 0; i < values.length; i++) {
      if (!numericEquals(this, toNumericValue(values[i]))) return false;
    }
    return true;
  }
  to(unitValue) {
    var unit = normalizeUnit(unitValue);
    var value = evaluateNumeric(this);
    var target = evaluateNumeric(new CSSUnitValue(1, unit));
    if (!typeEquals(value.type, target.type) || !atomsEqual(value.atoms, target.atoms)) {
      throw new TypeError("Incompatible units");
    }
    return new CSSUnitValue(value.value / target.value, unit);
  }
  toSum() {
    var unitValues = Array.prototype.slice.call(arguments);
    var units = unitValues.map(function (value) { return normalizeUnit(value); });
    for (var ui = 0; ui < units.length; ui++) {
      for (var uj = ui + 1; uj < units.length; uj++) {
        if (units[ui] === units[uj]) throw new DOMException("Duplicate units", "SyntaxError");
      }
    }
    var terms = sumTerms(this);
    if (!units.length) {
      var totals = objectCreate(null), totalKeys = [];
      for (var i = 0; i < terms.length; i++) {
        var term = terms[i];
        var unit = canonicalUnit(term.unit);
        var value = unit === term.unit ? term.value : term.to(unit).value;
        if (totals["$" + unit] === undefined) totalKeys[totalKeys.length] = unit;
        totals["$" + unit] = (totals["$" + unit] || 0) + value;
      }
      var entries = [];
      for (var ti = 0; ti < totalKeys.length; ti++) entries[entries.length] = [totalKeys[ti], totals["$" + totalKeys[ti]]];
      entries.sort(function (a, b) { return a[0].localeCompare(b[0]); });
      return new CSSMathSum(...entries.map(function (entry) {
        return new CSSUnitValue(entry[1], entry[0]);
      }));
    }
    units.slice(1).reduce(function (type, unit) {
      return addTypes(type, numericType(unit));
    }, numericType(units[0]));
    var totalsByUnit = units.map(function () { return 0; });
    for (var t = 0; t < terms.length; t++) {
      var converted = false;
      for (var u = 0; u < units.length; u++) {
        try {
          totalsByUnit[u] += terms[t].to(units[u]).value;
          converted = true;
          break;
        } catch (e) {}
      }
      if (!converted) throw new TypeError("Value has units not present in the sum");
    }
    return new CSSMathSum(...units.map(function (unit, index) {
      return new CSSUnitValue(totalsByUnit[index], unit);
    }));
  }
}

function canonicalUnit(unit) {
  var type = UNIT_TYPES[unit];
  if (UNIT_FACTORS[unit] == null) return unit;
  if (type === "length") return "px";
  if (type === "angle") return "deg";
  if (type === "time") return "s";
  if (type === "frequency") return "hz";
  if (type === "resolution") return "dppx";
  return unit;
}

class CSSUnitValue extends CSSNumericValue {
  constructor(value, unitValue) {
    var number = Number(value);
    if (!Number.isFinite(number)) throw new TypeError("CSS unit value must be finite");
    var unit = normalizeUnit(unitValue, true);
    super();
    this._value = number;
    this._unit = unit;
    this._cssText = this.toString();
  }
  get value() {
    return this._value;
  }
  set value(value) {
    var number = Number(value);
    if (!Number.isFinite(number)) throw new TypeError("CSS unit value must be finite");
    this._value = number;
    this._cssText = this.toString();
  }
  get unit() {
    return this._unit;
  }
  type() {
    return numericType(this._unit);
  }
  toString() {
    var suffix = this._unit === "number" ? "" : this._unit === "percent" ? "%" : this._unit;
    return formatNumber(this._value) + suffix;
  }
}

class CSSMathValue extends CSSNumericValue {
  constructor() {
    super();
    this._operator = "sum";
    return new Proxy(this, {
      set: function (target, property, value, receiver) {
        if (property === "operator") throw new TypeError("operator is readonly");
        return Reflect.set(target, property, value, receiver);
      }
    });
  }
  get operator() {
    return this._operator;
  }
}

function setMathOperator(value, operator) {
  Object.defineProperty(value, "_operator", {
    value: operator,
    writable: false,
    enumerable: false,
    configurable: false
  });
}
function lockSlot(value, name) {
  Object.defineProperty(value, name, {
    value: value[name],
    writable: false,
    enumerable: false,
    configurable: false
  });
}

class CSSNumericArray {
  constructor(values) {
    this._values = Object.freeze(values.slice());
    lockSlot(this, "_values");
    for (var i = 0; i < this._values.length; i++) {
      Object.defineProperty(this, i, {
        value: this._values[i],
        writable: false,
        enumerable: true,
        configurable: false
      });
    }
  }
  get length() {
    return this._values.length;
  }
}

function initializeVariadic(self, operator, values) {
  if (!values.length) throw new DOMException("At least one value is required", "SyntaxError");
  setMathOperator(self, operator);
  var numeric = values.map(toNumericValue);
  numeric.slice(1).reduce(function (type, value) {
    return addTypes(type, value.type());
  }, numeric[0].type());
  self._values = new CSSNumericArray(numeric);
  lockSlot(self, "_values");
}
function variadicType(values) {
  return values._values.slice(1).reduce(function (type, value) {
    return addTypes(type, value.type());
  }, values._values[0].type());
}

class CSSMathSum extends CSSMathValue {
  constructor() {
    var values = Array.prototype.slice.call(arguments);
    super();
    initializeVariadic(this, "sum", values);
    this._cssText = this.toString();
  }
  get values() {
    return this._values;
  }
  type() {
    return variadicType(this._values);
  }
  toString() {
    var values = this._values._values;
    var text = String(values[0]);
    for (var i = 1; i < values.length; i++) {
      text += values[i] instanceof CSSMathNegate ? " - " + values[i].value : " + " + values[i];
    }
    return "calc(" + text + ")";
  }
}

class CSSMathProduct extends CSSMathValue {
  constructor() {
    var values = Array.prototype.slice.call(arguments);
    super();
    if (!values.length) throw new DOMException("At least one value is required", "SyntaxError");
    setMathOperator(this, "product");
    this._values = new CSSNumericArray(values.map(toNumericValue));
    lockSlot(this, "_values");
    this.type();
    this._cssText = this.toString();
  }
  get values() {
    return this._values;
  }
  type() {
    return this._values._values.slice(1).reduce(function (type, value) {
      return multiplyTypes(type, value.type());
    }, this._values._values[0].type());
  }
  toString() {
    return "calc(" + this._values._values.map(String).join(" * ") + ")";
  }
}

class CSSMathNegate extends CSSMathValue {
  constructor(value) {
    super();
    setMathOperator(this, "negate");
    this._value = toNumericValue(value);
    lockSlot(this, "_value");
    this._cssText = this.toString();
  }
  get value() {
    return this._value;
  }
  type() {
    return cloneType(this._value.type());
  }
  toString() {
    return "calc(-1 * " + this._value + ")";
  }
}

class CSSMathInvert extends CSSMathValue {
  constructor(value) {
    super();
    setMathOperator(this, "invert");
    this._value = toNumericValue(value);
    lockSlot(this, "_value");
    this._cssText = this.toString();
  }
  get value() {
    return this._value;
  }
  type() {
    return invertType(this._value.type());
  }
  toString() {
    return "calc(1 / " + this._value + ")";
  }
}

class CSSMathMin extends CSSMathValue {
  constructor() {
    var values = Array.prototype.slice.call(arguments);
    super();
    initializeVariadic(this, "min", values);
    this._cssText = this.toString();
  }
  get values() {
    return this._values;
  }
  type() {
    return variadicType(this._values);
  }
  toString() {
    return "min(" + this._values._values.join(", ") + ")";
  }
}

class CSSMathMax extends CSSMathValue {
  constructor() {
    var values = Array.prototype.slice.call(arguments);
    super();
    initializeVariadic(this, "max", values);
    this._cssText = this.toString();
  }
  get values() {
    return this._values;
  }
  type() {
    return variadicType(this._values);
  }
  toString() {
    return "max(" + this._values._values.join(", ") + ")";
  }
}

class CSSMathClamp extends CSSMathValue {
  constructor(lower, value, upper) {
    super();
    setMathOperator(this, "clamp");
    this._lower = toNumericValue(lower);
    this._value = toNumericValue(value);
    this._upper = toNumericValue(upper);
    lockSlot(this, "_lower");
    lockSlot(this, "_value");
    lockSlot(this, "_upper");
    addTypes(addTypes(this._lower.type(), this._value.type()), this._upper.type());
    this._cssText = this.toString();
  }
  get lower() {
    return this._lower;
  }
  get value() {
    return this._value;
  }
  get upper() {
    return this._upper;
  }
  type() {
    return addTypes(addTypes(this._lower.type(), this._value.type()), this._upper.type());
  }
  toString() {
    return "clamp(" + this._lower + ", " + this._value + ", " + this._upper + ")";
  }
}

function toNumericValue(value) {
  if (value instanceof CSSNumericValue) return value;
  return new CSSUnitValue(value, "number");
}
function negateForArithmetic(value) {
  if (value instanceof CSSUnitValue) return new CSSUnitValue(-value.value, value.unit);
  if (value instanceof CSSMathNegate) return value.value;
  return new CSSMathNegate(value);
}
function invertForArithmetic(value) {
  if (value instanceof CSSUnitValue && value.unit === "number") {
    if (value.value === 0) throw new RangeError("Division by zero");
    return new CSSUnitValue(1 / value.value, "number");
  }
  if (value instanceof CSSMathInvert) return value.value;
  return new CSSMathInvert(value);
}
function representativeUnit(value) {
  if (value instanceof CSSUnitValue) return value.unit;
  if (value instanceof CSSMathNegate || value instanceof CSSMathInvert) {
    return representativeUnit(value.value);
  }
  if (value instanceof CSSMathSum || value instanceof CSSMathMin || value instanceof CSSMathMax) {
    return representativeUnit(value.values._values[0]);
  }
  if (value instanceof CSSMathProduct) return representativeUnit(value.values._values[0]);
  if (value instanceof CSSMathClamp) return representativeUnit(value.lower);
  return null;
}
function simplifyAddLike(values, operator) {
  var flat = [];
  for (var i = 0; i < values.length; i++) {
    var value = values[i];
    if (
      (operator === "sum" && value instanceof CSSMathSum) ||
      (operator === "min" && value instanceof CSSMathMin) ||
      (operator === "max" && value instanceof CSSMathMax)
    ) {
      flat.push.apply(flat, value.values._values);
    } else {
      flat.push(value);
    }
  }
  var result =
    operator === "sum"
      ? new CSSMathSum(...flat)
      : operator === "min"
        ? new CSSMathMin(...flat)
        : new CSSMathMax(...flat);
  for (var j = 0; j < flat.length; j++) {
    if (!(flat[j] instanceof CSSUnitValue)) return result;
  }
  var units = flat;
  for (var k = 0; k < units.length; k++) {
    if (units[k].unit !== units[0].unit) return result;
  }
  var numbers = units.map(function (value) { return value.value; });
  var simplified =
    operator === "sum"
      ? numbers.reduce(function (a, b) { return a + b; }, 0)
      : operator === "min"
        ? Math.min.apply(Math, numbers)
        : Math.max.apply(Math, numbers);
  return new CSSUnitValue(simplified, units[0].unit);
}
function simplifyProduct(values) {
  var flat = [];
  for (var i = 0; i < values.length; i++) {
    var value = values[i];
    if (value instanceof CSSMathProduct) flat.push.apply(flat, value.values._values);
    else flat.push(value);
  }
  var result = new CSSMathProduct(...flat);
  for (var j = 0; j < flat.length; j++) {
    if (!(flat[j] instanceof CSSUnitValue)) return result;
  }
  var units = flat;
  var dimensional = units.filter(function (value) { return value.unit !== "number"; });
  if (dimensional.length > 1) return result;
  return new CSSUnitValue(
    units.reduce(function (product, value) { return product * value.value; }, 1),
    dimensional[0] ? dimensional[0].unit : "number"
  );
}
function numericEquals(a, b) {
  if (a.constructor !== b.constructor) return false;
  if (a instanceof CSSUnitValue && b instanceof CSSUnitValue) {
    return a.value === b.value && a.unit === b.unit;
  }
  if (
    (a instanceof CSSMathSum && b instanceof CSSMathSum) ||
    (a instanceof CSSMathMin && b instanceof CSSMathMin) ||
    (a instanceof CSSMathMax && b instanceof CSSMathMax) ||
    (a instanceof CSSMathProduct && b instanceof CSSMathProduct)
  ) {
    var left = a.values._values;
    var right = b.values._values;
    if (left.length !== right.length) return false;
    for (var i = 0; i < left.length; i++) {
      if (!numericEquals(left[i], right[i])) return false;
    }
    return true;
  }
  if (
    (a instanceof CSSMathNegate && b instanceof CSSMathNegate) ||
    (a instanceof CSSMathInvert && b instanceof CSSMathInvert)
  ) {
    return numericEquals(a.value, b.value);
  }
  if (a instanceof CSSMathClamp && b instanceof CSSMathClamp) {
    return (
      numericEquals(a.lower, b.lower) &&
      numericEquals(a.value, b.value) &&
      numericEquals(a.upper, b.upper)
    );
  }
  return a === b;
}
function atomsEqual(a, b) {
  var keys = objectKeys(a).concat(objectKeys(b));
  var all = true;
  for (var i = 0; i < keys.length; i++) {
    var key = keys[i];
    if ((a[key] || 0) !== (b[key] || 0)) all = false;
  }
  return all;
}
function evaluateNumeric(value) {
  if (value instanceof CSSUnitValue) {
    var factor =
      value.unit === "number" || value.unit === "percent" || value.unit === "fr"
        ? 1
        : UNIT_FACTORS[value.unit];
    var atoms = {};
    if (factor == null) atoms[value.unit] = 1;
    return {
      value: value.value * (factor == null ? 1 : factor),
      type: value.type(),
      atoms: atoms
    };
  }
  if (value instanceof CSSMathNegate) {
    var negated = evaluateNumeric(value.value);
    return { value: -negated.value, type: negated.type, atoms: negated.atoms };
  }
  if (value instanceof CSSMathInvert) {
    var inverted = evaluateNumeric(value.value);
    var invertedAtoms = {};
    var keys = Object.keys(inverted.atoms);
    for (var i = 0; i < keys.length; i++) invertedAtoms[keys[i]] = -inverted.atoms[keys[i]];
    return { value: 1 / inverted.value, type: invertType(inverted.type), atoms: invertedAtoms };
  }
  if (value instanceof CSSMathProduct) {
    return value.values._values.map(evaluateNumeric).reduce(function (left, right) {
      var atoms = Object.assign({}, left.atoms);
      var rightKeys = Object.keys(right.atoms);
      for (var k = 0; k < rightKeys.length; k++) {
        var unit = rightKeys[k];
        var exponent = (atoms[unit] || 0) + right.atoms[unit];
        if (exponent) atoms[unit] = exponent;
        else delete atoms[unit];
      }
      return {
        value: left.value * right.value,
        type: multiplyTypes(left.type, right.type),
        atoms: atoms
      };
    });
  }
  if (value instanceof CSSMathClamp) {
    var lower = evaluateNumeric(value.lower);
    var middle = evaluateNumeric(value.value);
    var upper = evaluateNumeric(value.upper);
    if (
      !typeEquals(lower.type, middle.type) ||
      !typeEquals(lower.type, upper.type) ||
      !atomsEqual(lower.atoms, middle.atoms) ||
      !atomsEqual(lower.atoms, upper.atoms)
    ) {
      throw new TypeError("Value cannot be converted to a unit");
    }
    return {
      value: Math.max(lower.value, Math.min(middle.value, upper.value)),
      type: middle.type,
      atoms: middle.atoms
    };
  }
  if (value instanceof CSSMathSum || value instanceof CSSMathMin || value instanceof CSSMathMax) {
    var evaluated = value.values._values.map(evaluateNumeric);
    var first = evaluated[0];
    for (var index = 0; index < evaluated.length; index++) {
      if (
        !typeEquals(first.type, evaluated[index].type) ||
        !atomsEqual(first.atoms, evaluated[index].atoms)
      ) {
        throw new TypeError("Value cannot be converted to a unit");
      }
    }
    var numbers = evaluated.map(function (part) { return part.value; });
    var result =
      value instanceof CSSMathSum
        ? numbers.reduce(function (a, b) { return a + b; }, 0)
        : value instanceof CSSMathMin
          ? Math.min.apply(Math, numbers)
          : Math.max.apply(Math, numbers);
    return { value: result, type: first.type, atoms: first.atoms };
  }
  throw new TypeError("Value cannot be converted to a unit");
}
function sumTerms(value) {
  if (value instanceof CSSUnitValue) return [new CSSUnitValue(value.value, value.unit)];
  if (value instanceof CSSMathSum) return value.values._values.flatMap(sumTerms);
  if (value instanceof CSSMathNegate) {
    return sumTerms(value.value).map(function (term) {
      return new CSSUnitValue(-term.value, term.unit);
    });
  }
  var unit = representativeUnit(value);
  if (!unit) throw new TypeError("Value cannot be represented as a sum");
  return [value.to(unit)];
}
function colorSyntaxError(description) {
  throw new DOMException(description, "SyntaxError");
}
function colorKeyword(value) {
  if (value instanceof CSSKeywordValue && value.value.toLowerCase() === "none") return value;
  if (typeof value === "string" && value.toLowerCase() === "none") return new CSSKeywordValue(value);
  return null;
}
function colorPercent(value, description) {
  var keyword = colorKeyword(value);
  if (keyword) return keyword;
  if (typeof value === "number") return new CSSUnitValue(value * 100, "percent");
  if (value instanceof CSSNumericValue && hasNumericType(value, { percent: 1 })) return value;
  return colorSyntaxError(description + " must be a percentage or none");
}
function colorNumber(value, description) {
  var keyword = colorKeyword(value);
  if (keyword) return keyword;
  if (typeof value === "number") return new CSSUnitValue(value, "number");
  if (value instanceof CSSNumericValue && hasNumericType(value, {})) return value;
  return colorSyntaxError(description + " must be a number or none");
}
function colorRgbComponent(value, description) {
  var keyword = colorKeyword(value);
  if (keyword) return keyword;
  if (typeof value === "number") return new CSSUnitValue(value * 100, "percent");
  if (
    value instanceof CSSNumericValue &&
    (hasNumericType(value, {}) || hasNumericType(value, { percent: 1 }))
  ) {
    return value;
  }
  return colorSyntaxError(description + " must be a number, percentage, or none");
}
function colorAngle(value, description, allowUndefined) {
  var keyword = colorKeyword(value);
  if (keyword) return keyword;
  if (allowUndefined && value === undefined) return new CSSKeywordValue("undefined");
  if (typeof value === "number") return new CSSUnitValue(value, "deg");
  if (value instanceof CSSNumericValue && hasNumericType(value, { angle: 1 })) return value;
  return colorSyntaxError(description + " must be an angle or none");
}
function serializeColorFunction(name, channels, alpha) {
  var alphaText =
    alpha instanceof CSSUnitValue && alpha.unit === "percent" && alpha.value === 100
      ? ""
      : " / " + alpha;
  return name + "(" + channels.join(" ") + alphaText + ")";
}
function simpleColorNumeric(token, kind) {
  var text = token.trim();
  if (text.toLowerCase() === "none") return new CSSKeywordValue("none");
  var match = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%|deg|grad|rad|turn)?$/i.exec(text);
  if (!match) return null;
  var value = Number(match[1]);
  var unit = match[2] ? match[2].toLowerCase() : undefined;
  if (unit === "%") return new CSSUnitValue(value, "percent");
  if (unit) return kind === "angle" ? new CSSUnitValue(value, unit) : null;
  if (kind === "percent") return new CSSUnitValue(value * 100, "percent");
  if (kind === "angle") return new CSSUnitValue(value, "deg");
  return new CSSUnitValue(value, "number");
}
function splitColorFunction(body) {
  var slash = body.split("/");
  if (slash.length > 2) return { channels: [] };
  var commaSyntax = slash[0].indexOf(",") >= 0;
  var channels = commaSyntax ? slash[0].split(",") : slash[0].trim().split(/\s+/);
  var alpha = slash[1] ? slash[1].trim() : undefined;
  if (commaSyntax && !alpha && channels.length === 4) alpha = channels.pop().trim();
  channels = channels.map(function (value) { return value.trim(); }).filter(function (value) {
    return value;
  });
  var out = { channels: channels };
  if (alpha) out.alpha = alpha;
  return out;
}
var PINNED_NAMED_COLORS = {
  black: [0, 0, 0],
  blue: [0, 0, 255],
  red: [255, 0, 0],
  transparent: [0, 0, 0, 0],
  white: [255, 255, 255]
};
var CSS_COLOR_KEYWORDS = stringSet(
  ("aliceblue antiquewhite aqua aquamarine azure beige bisque blanchedalmond blueviolet brown " +
    "burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue " +
    "darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen " +
    "darkorange darkorchid darkred darksalmon darkseagreen darkslateblue darkslategray " +
    "darkslategrey darkturquoise darkviolet deeppink deepskyblue dimgray dimgrey dodgerblue " +
    "firebrick floralwhite forestgreen fuchsia gainsboro ghostwhite gold goldenrod gray green " +
    "greenyellow grey honeydew hotpink indianred indigo ivory khaki lavender lavenderblush " +
    "lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow lightgray " +
    "lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray " +
    "lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon " +
    "mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue " +
    "mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream mistyrose " +
    "moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid palegoldenrod " +
    "palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum powderblue purple " +
    "rebeccapurple rosybrown royalblue saddlebrown salmon sandybrown seagreen seashell sienna " +
    "silver skyblue slateblue slategray slategrey snow springgreen steelblue tan teal thistle " +
    "tomato turquoise violet wheat whitesmoke yellow yellowgreen").split(/\s+/)
);
var CSS_SYSTEM_COLOR_KEYWORDS = stringSet(
  ("accentcolor accentcolortext activetext buttonborder buttonface buttontext canvas canvastext " +
    "field fieldtext graytext highlight highlighttext linktext mark marktext selecteditem " +
    "selecteditemtext visitedtext").split(/\s+/)
);
function parseColorValue(cssText) {
  var text = String(cssText).trim();
  var lower = text.toLowerCase();
  if (CSS_SYSTEM_COLOR_KEYWORDS.has(lower)) return new CSSKeywordValue(lower);
  var named = PINNED_NAMED_COLORS[lower];
  if (named) {
    return new CSSRGB(
      new CSSUnitValue(named[0], "number"),
      new CSSUnitValue(named[1], "number"),
      new CSSUnitValue(named[2], "number"),
      new CSSUnitValue(named[3] === undefined ? 100 : named[3], "percent")
    );
  }
  if (CSS_COLOR_KEYWORDS.has(lower)) return new CSSKeywordValue(lower);
  var hex = /^#([\da-f]{3,4}|[\da-f]{6}|[\da-f]{8})$/i.exec(text);
  if (hex) {
    var expanded =
      hex[1].length <= 4
        ? hex[1].split("").map(function (digit) { return digit + digit; }).join("")
        : hex[1];
    var channels = [0, 2, 4].map(function (index) {
      return parseInt(expanded.slice(index, index + 2), 16);
    });
    var alpha = expanded.length === 8 ? (parseInt(expanded.slice(6), 16) / 255) * 100 : 100;
    return new CSSRGB(
      new CSSUnitValue(channels[0], "number"),
      new CSSUnitValue(channels[1], "number"),
      new CSSUnitValue(channels[2], "number"),
      new CSSUnitValue(alpha, "percent")
    );
  }
  var fn = /^([a-z]+)\((.*)\)$/i.exec(text);
  if (!fn) return colorSyntaxError("Invalid color");
  var name = fn[1].toLowerCase();
  var parts = splitColorFunction(fn[2]);
  var alphaChannel =
    parts.alpha === undefined
      ? new CSSUnitValue(100, "percent")
      : simpleColorNumeric(parts.alpha, "percent");
  if (!alphaChannel || parts.channels.length !== 3) return colorSyntaxError("Invalid color");
  var parsed = function (kinds) {
    return parts.channels.map(function (channel, index) {
      return simpleColorNumeric(channel, kinds[index]);
    });
  };
  if (name === "rgb" || name === "rgba") {
    var rgbChannels = parsed(["rgb", "rgb", "rgb"]);
    if (rgbChannels.every(Boolean)) {
      return new CSSRGB(rgbChannels[0], rgbChannels[1], rgbChannels[2], alphaChannel);
    }
  } else if (name === "hsl" || name === "hsla") {
    var hslChannels = parsed(["angle", "percent", "percent"]);
    if (hslChannels.every(Boolean)) {
      return new CSSHSL(hslChannels[0], hslChannels[1], hslChannels[2], alphaChannel);
    }
  } else if (name === "hwb") {
    var hwbChannels = parsed(["angle", "percent", "percent"]);
    if (hwbChannels.every(Boolean)) {
      return new CSSHWB(hwbChannels[0], hwbChannels[1], hwbChannels[2], alphaChannel);
    }
  } else if (name === "lab" || name === "oklab") {
    var labChannels = parsed(["percent", "number", "number"]);
    if (labChannels.every(Boolean)) {
      return name === "lab"
        ? new CSSLab(labChannels[0], labChannels[1], labChannels[2], alphaChannel)
        : new CSSOKLab(labChannels[0], labChannels[1], labChannels[2], alphaChannel);
    }
  } else if (name === "lch" || name === "oklch") {
    var lchChannels = parsed(["percent", "percent", "angle"]);
    if (lchChannels.every(Boolean)) {
      return name === "lch"
        ? new CSSLCH(lchChannels[0], lchChannels[1], lchChannels[2], alphaChannel)
        : new CSSOKLCH(lchChannels[0], lchChannels[1], lchChannels[2], alphaChannel);
    }
  }
  return colorSyntaxError("Invalid color");
}

class CSSColorValue extends CSSStyleValue {
  static parse(cssText) {
    return parseColorValue(cssText);
  }
}

class CSSRGB extends CSSColorValue {
  constructor(r, g, b, alpha) {
    if (alpha === undefined) alpha = 1;
    super();
    this.r = r;
    this.g = g;
    this.b = b;
    this.alpha = alpha;
  }
  get r() { return this._r; }
  set r(value) { this._r = colorRgbComponent(value, "r"); }
  get g() { return this._g; }
  set g(value) { this._g = colorRgbComponent(value, "g"); }
  get b() { return this._b; }
  set b(value) { this._b = colorRgbComponent(value, "b"); }
  get alpha() { return this._alpha; }
  set alpha(value) { this._alpha = colorPercent(value, "alpha"); }
  toString() {
    return serializeColorFunction("rgb", [this.r, this.g, this.b], this.alpha);
  }
}

class CSSHSL extends CSSColorValue {
  constructor(h, s, l, alpha) {
    if (alpha === undefined) alpha = 1;
    super();
    this.h = h;
    this.s = s;
    this.l = l;
    this.alpha = alpha;
  }
  get h() { return this._h; }
  set h(value) { this._h = colorAngle(value, "h", true); }
  get s() { return this._s; }
  set s(value) { this._s = colorPercent(value, "s"); }
  get l() { return this._l; }
  set l(value) { this._l = colorPercent(value, "l"); }
  get alpha() { return this._alpha; }
  set alpha(value) { this._alpha = colorPercent(value, "alpha"); }
  toString() {
    return serializeColorFunction("hsl", [this.h, this.s, this.l], this.alpha);
  }
}

class CSSHWB extends CSSColorValue {
  constructor(h, w, b, alpha) {
    if (alpha === undefined) alpha = 1;
    super();
    this.h = h;
    this.w = w;
    this.b = b;
    this.alpha = alpha;
  }
  get h() { return this._h; }
  set h(value) {
    if (!(value instanceof CSSNumericValue)) throw new TypeError("h must be a CSSNumericValue");
    this._h = colorAngle(value, "h");
  }
  get w() { return this._w; }
  set w(value) { this._w = colorPercent(value, "w"); }
  get b() { return this._b; }
  set b(value) { this._b = colorPercent(value, "b"); }
  get alpha() { return this._alpha; }
  set alpha(value) { this._alpha = colorPercent(value, "alpha"); }
  toString() {
    return serializeColorFunction("hwb", [this.h, this.w, this.b], this.alpha);
  }
}

class CSSCartesianColor extends CSSColorValue {
  constructor(l, a, b, alpha) {
    if (alpha === undefined) alpha = 1;
    super();
    this._functionName = "lab";
    this.l = l;
    this.a = a;
    this.b = b;
    this.alpha = alpha;
  }
  get l() { return this._l; }
  set l(value) { this._l = colorPercent(value, "l"); }
  get a() { return this._a; }
  set a(value) { this._a = colorNumber(value, "a"); }
  get b() { return this._b; }
  set b(value) { this._b = colorNumber(value, "b"); }
  get alpha() { return this._alpha; }
  set alpha(value) { this._alpha = colorPercent(value, "alpha"); }
  toString() {
    return serializeColorFunction(this._functionName, [this.l, this.a, this.b], this.alpha);
  }
}

class CSSLab extends CSSCartesianColor {}
class CSSOKLab extends CSSCartesianColor {
  constructor(l, a, b, alpha) {
    super(l, a, b, alpha);
    this._functionName = "oklab";
  }
}

class CSSPolarColor extends CSSColorValue {
  constructor(l, c, h, alpha) {
    if (alpha === undefined) alpha = 1;
    super();
    this._functionName = "lch";
    this.l = l;
    this.c = c;
    this.h = h;
    this.alpha = alpha;
  }
  get l() { return this._l; }
  set l(value) { this._l = colorPercent(value, "l"); }
  get c() { return this._c; }
  set c(value) { this._c = colorPercent(value, "c"); }
  get h() { return this._h; }
  set h(value) { this._h = colorAngle(value, "h"); }
  get alpha() { return this._alpha; }
  set alpha(value) { this._alpha = colorPercent(value, "alpha"); }
  toString() {
    return serializeColorFunction(this._functionName, [this.l, this.c, this.h], this.alpha);
  }
}

class CSSLCH extends CSSPolarColor {}
class CSSOKLCH extends CSSPolarColor {
  constructor(l, c, h, alpha) {
    super(l, c, h, alpha);
    this._functionName = "oklch";
  }
}

function colorKeywordish(value) {
  return value instanceof CSSKeywordValue ? value : new CSSKeywordValue(String(value));
}
function colorAlpha(value) {
  var numeric =
    value instanceof CSSNumericValue ? value : new CSSUnitValue(Number(value), "number");
  if (!hasNumericType(numeric, {})) throw new TypeError("alpha must be a number");
  return numeric;
}
function numericIndex(property) {
  if (typeof property !== "string" || !/^(0|[1-9]\d*)$/.test(property)) return null;
  var index = Number(property);
  return Number.isSafeInteger(index) ? index : null;
}
function colorChannels(values) {
  if (values == null || typeof values[Symbol.iterator] !== "function") {
    throw new TypeError("channels must be a sequence");
  }
  return Array.from(values, function (value) { return colorPercent(value, "channel"); });
}
function observableColorChannels(values) {
  return new Proxy(colorChannels(values), {
    set: function (target, property, value) {
      var index = numericIndex(property);
      return Reflect.set(
        target,
        property,
        index === null ? value : colorPercent(value, "channel"),
        target
      );
    },
    defineProperty: function (target, property, descriptor) {
      var index = numericIndex(property);
      if (index !== null) {
        if (!("value" in descriptor)) throw new TypeError("channel must be a value");
        descriptor = Object.assign({}, descriptor, {
          value: colorPercent(descriptor.value, "channel")
        });
      }
      return Reflect.defineProperty(target, property, descriptor);
    }
  });
}

class CSSColor extends CSSColorValue {
  constructor(colorSpace, channels, alpha) {
    if (alpha === undefined) alpha = 1;
    super();
    this._channels = observableColorChannels(channels);
    lockSlot(this, "_channels");
    this.colorSpace = colorSpace;
    this.alpha = alpha;
  }
  get colorSpace() { return this._colorSpace; }
  set colorSpace(value) { this._colorSpace = colorKeywordish(value); }
  get channels() { return this._channels; }
  set channels(value) {
    var channels = colorChannels(value);
    this._channels.splice.apply(this._channels, [0, this._channels.length].concat(channels));
  }
  get alpha() { return this._alpha; }
  set alpha(value) { this._alpha = colorAlpha(value); }
  toString() {
    var alpha =
      this.alpha instanceof CSSUnitValue && this.alpha.unit === "number" && this.alpha.value === 1
        ? ""
        : " / " + this.alpha;
    return "color(" + this.colorSpace + " " + this.channels.join(" ") + alpha + ")";
  }
}

function copyColorInterfaceMembers(source, targets) {
  for (var t = 0; t < targets.length; t++) {
    var target = targets[t];
    var names = Object.getOwnPropertyNames(source);
    for (var i = 0; i < names.length; i++) {
      var name = names[i];
      if (name === "constructor") continue;
      var descriptor = Object.getOwnPropertyDescriptor(source, name);
      if (descriptor) Object.defineProperty(target, name, descriptor);
    }
  }
}
copyColorInterfaceMembers(CSSCartesianColor.prototype, [CSSLab.prototype, CSSOKLab.prototype]);
copyColorInterfaceMembers(CSSPolarColor.prototype, [CSSLCH.prototype, CSSOKLCH.prototype]);
class CSSVariableReferenceValue {
  constructor(variable, fallback) {
    var name = String(variable);
    if (!/^--[^\s]+$/.test(name)) throw new TypeError("Invalid custom property name");
    if (fallback === undefined) fallback = null;
    if (fallback !== null && !(fallback instanceof CSSUnparsedValue)) {
      throw new TypeError("Fallback must be a CSSUnparsedValue");
    }
    this._variable = name;
    this._fallback = fallback;
  }
  get variable() {
    return this._variable;
  }
  set variable(value) {
    var name = String(value);
    if (!/^--[^\s]+$/.test(name)) throw new TypeError("Invalid custom property name");
    this._variable = name;
  }
  get fallback() {
    return this._fallback;
  }
  toString() {
    return "var(" + this._variable + (this.fallback ? ", " + this.fallback : "") + ")";
  }
}

class CSSUnparsedValue extends CSSStyleValue {
  constructor(members) {
    super();
    var values = Array.from(members);
    this._length = values.length;
    for (var i = 0; i < values.length; i++) {
      var value = values[i];
      if (typeof value !== "string" && !(value instanceof CSSVariableReferenceValue)) {
        throw new TypeError("Invalid CSSUnparsedValue member");
      }
      this[i] = value;
    }
    this._cssText = this.toString();
  }
  get length() {
    return this._length;
  }
  toString() {
    return Array.from(this).map(String).join("");
  }
}

function hasNumericType(value, expected) {
  return typeEquals(value.type(), expected);
}
function asNumeric(value, description) {
  if (!(value instanceof CSSNumericValue)) throw new TypeError(description + " must be numeric");
  return value;
}
function asNumberish(value, description) {
  var numeric =
    typeof value === "number" ? new CSSUnitValue(value, "number") : asNumeric(value, description);
  if (!hasNumericType(numeric, {})) throw new TypeError(description + " must be a number");
  return numeric;
}
function asAngle(value, description) {
  var numeric = asNumeric(value, description);
  if (!hasNumericType(numeric, { angle: 1 })) {
    throw new TypeError(description + " must be an angle");
  }
  return numeric;
}
function asLength(value, description) {
  var numeric = asNumeric(value, description);
  if (!hasNumericType(numeric, { length: 1 })) {
    throw new TypeError(description + " must be a length");
  }
  return numeric;
}
function asLengthPercentage(value, description) {
  var numeric = asNumeric(value, description);
  var type = numeric.type();
  if (
    !typeEquals(type, { length: 1 }) &&
    !typeEquals(type, { percent: 1 }) &&
    !typeEquals(type, { length: 1, percentHint: "length" })
  ) {
    throw new TypeError(description + " must be a length or percentage");
  }
  return numeric;
}
function numericIn(value, unit) {
  return value.to(unit).value;
}
function serializeTransformNumeric(value) {
  if (value instanceof CSSUnitValue) {
    var unit = canonicalUnit(value.unit);
    return String(unit === value.unit ? value : value.to(unit));
  }
  if (value instanceof CSSMathSum) {
    var parts = value.values._values.map(function (part, index) {
      return {
        text: serializeTransformNumeric(part),
        unit: representativeUnit(part) || "",
        index: index
      };
    });
    parts.sort(function (a, b) {
      return a.unit.localeCompare(b.unit) || a.index - b.index;
    });
    return "calc(" + parts.map(function (part) { return part.text; }).join(" + ") + ")";
  }
  if (value instanceof CSSMathProduct) {
    var numerator = [];
    var denominator = [];
    var values = value.values._values;
    for (var i = 0; i < values.length; i++) {
      if (values[i] instanceof CSSMathInvert) denominator.push(values[i].value);
      else numerator.push(values[i]);
    }
    numerator.sort(function (a, b) {
      return Number(!hasNumericType(a, {})) - Number(!hasNumericType(b, {}));
    });
    var text = numerator.map(serializeTransformNumeric).join(" * ") || "1";
    for (var j = 0; j < denominator.length; j++) {
      text += " / " + serializeTransformNumeric(denominator[j]);
    }
    return "calc(" + text + ")";
  }
  if (value instanceof CSSMathNegate) {
    return "calc(-1 * " + serializeTransformNumeric(value.value) + ")";
  }
  if (value instanceof CSSMathInvert) {
    return "calc(1 / " + serializeTransformNumeric(value.value) + ")";
  }
  if (value instanceof CSSMathMin) {
    return "min(" + value.values._values.map(serializeTransformNumeric).join(", ") + ")";
  }
  if (value instanceof CSSMathMax) {
    return "max(" + value.values._values.map(serializeTransformNumeric).join(", ") + ")";
  }
  if (value instanceof CSSMathClamp) {
    return (
      "clamp(" +
      serializeTransformNumeric(value.lower) +
      ", " +
      serializeTransformNumeric(value.value) +
      ", " +
      serializeTransformNumeric(value.upper) +
      ")"
    );
  }
  return String(value);
}

var matrixStates = slotMap("__ks_matrixStates");
function matrixState(matrix) {
  var state = matrixStates.get(matrix);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}
function parseMatrixString(value) {
  var text = value.trim();
  if (text === "" || text === "none") return [1, 0, 0, 1, 0, 0];
  var match = /^matrix(3d)?\(([^)]*)\)$/i.exec(text);
  if (!match) return null;
  var parts = match[2].split(",").map(function (part) { return Number(part.trim()); });
  for (var i = 0; i < parts.length; i++) {
    if (!Number.isFinite(parts[i])) return null;
  }
  var wanted = match[1] ? 16 : 6;
  return parts.length === wanted ? parts : null;
}
function matrixValues(values) {
  var input;
  if (typeof values === "string") {
    var parsed = parseMatrixString(values);
    if (!parsed) {
      throw new DOMException(
        "Failed to construct 'DOMMatrix': The provided value '" + values + "' is not a valid matrix.",
        "SyntaxError"
      );
    }
    input = parsed;
  } else {
    input = Array.from(values, Number);
  }
  if (input.length === 6) {
    var a = input[0], b = input[1], c = input[2], d = input[3], e = input[4], f = input[5];
    return { values: [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1], is2D: true };
  }
  if (input.length === 16) return { values: input, is2D: false };
  throw new TypeError("Matrix needs 6 or 16 values");
}
function multiplyMatrices(left, right) {
  var result = [];
  for (var i = 0; i < 16; i++) result.push(0);
  for (var column = 0; column < 4; column++) {
    for (var row = 0; row < 4; row++) {
      for (var k = 0; k < 4; k++) {
        result[column * 4 + row] += left[k * 4 + row] * right[column * 4 + k];
      }
    }
  }
  return result;
}
function invert2DMatrix(matrix) {
  var a = matrix[0], b = matrix[1], c = matrix[2];
  var d = matrix[3], e = matrix[4], f = matrix[5];
  var determinant = a * d - b * c;
  if (!Number.isFinite(1 / determinant)) return null;
  var inverse = [d, -b, -c, a, c * f - d * e, b * e - a * f];
  return inverse.map(function (value) { return value / determinant; });
}
function invertMatrix(values) {
  var sides = [0, 1, 2, 3];
  var rows = sides.map(function (row) {
    var out = values.slice(row * 4, row * 4 + 4);
    for (var column = 0; column < 4; column++) out.push(Number(row === column));
    return out;
  });
  for (var i = 0; i < 4; i++) {
    var size = function (row) { return Math.abs(rows[row][i]); };
    var pivot = i;
    for (var candidate = i + 1; candidate < 4; candidate++) {
      if (size(candidate) > size(pivot)) pivot = candidate;
    }
    if (!(size(pivot) > 0)) return null;
    var swap = rows[i];
    rows[i] = rows[pivot];
    rows[pivot] = swap;
    var divisor = rows[i][i];
    rows[i] = rows[i].map(function (value) { return value / divisor; });
    for (var row = 0; row < 4; row++) {
      if (row === i || rows[row][i] === 0) continue;
      var factor = rows[row][i];
      rows[row] = rows[row].map(function (value, column) {
        return value - factor * rows[i][column];
      });
    }
  }
  var result = [];
  for (var r = 0; r < 4; r++) {
    for (var c = 4; c < 8; c++) result.push(rows[r][c]);
  }
  return result;
}
function matrixFrom4x4(values, is2D) {
  var matrix = new DOMMatrix(values);
  matrixState(matrix).is2D = is2D;
  return matrix;
}
function twoDimensionalValues(values) {
  return [values[0], values[1], values[4], values[5], values[12], values[13]];
}

class DOMPointReadOnly {
  constructor(x, y, z, w) {
    if (x === undefined) x = 0;
    if (y === undefined) y = 0;
    if (z === undefined) z = 0;
    if (w === undefined) w = 1;
    this.x = Number(x);
    this.y = Number(y);
    this.z = Number(z);
    this.w = Number(w);
  }
  static fromPoint(point) {
    return new this(point && point.x, point && point.y, point && point.z, point && point.w);
  }
  matrixTransform(matrix) {
    if (matrix instanceof DOMMatrixReadOnly) return matrix.transformPoint(this);
    var init = matrix || {};
    var a = init.a === undefined ? 1 : init.a;
    var b = init.b === undefined ? 0 : init.b;
    var c = init.c === undefined ? 0 : init.c;
    var d = init.d === undefined ? 1 : init.d;
    var e = init.e === undefined ? 0 : init.e;
    var f = init.f === undefined ? 0 : init.f;
    return new DOMMatrix([a, b, c, d, e, f]).transformPoint(this);
  }
  toJSON() {
    return { x: this.x, y: this.y, z: this.z, w: this.w };
  }
}
class DOMPoint extends DOMPointReadOnly {}

class DOMMatrixReadOnly {
  constructor(values) {
    if (values === undefined) values = [1, 0, 0, 1, 0, 0];
    matrixStates.set(this, matrixValues(values));
  }
  get a() { return matrixState(this).values[0]; }
  get b() { return matrixState(this).values[1]; }
  get c() { return matrixState(this).values[4]; }
  get d() { return matrixState(this).values[5]; }
  get e() { return matrixState(this).values[12]; }
  get f() { return matrixState(this).values[13]; }
  get m11() { return matrixState(this).values[0]; }
  get m12() { return matrixState(this).values[1]; }
  get m13() { return matrixState(this).values[2]; }
  get m14() { return matrixState(this).values[3]; }
  get m21() { return matrixState(this).values[4]; }
  get m22() { return matrixState(this).values[5]; }
  get m23() { return matrixState(this).values[6]; }
  get m24() { return matrixState(this).values[7]; }
  get m31() { return matrixState(this).values[8]; }
  get m32() { return matrixState(this).values[9]; }
  get m33() { return matrixState(this).values[10]; }
  get m34() { return matrixState(this).values[11]; }
  get m41() { return matrixState(this).values[12]; }
  get m42() { return matrixState(this).values[13]; }
  get m43() { return matrixState(this).values[14]; }
  get m44() { return matrixState(this).values[15]; }
  get is2D() { return matrixState(this).is2D; }
  get isIdentity() {
    var values = matrixState(this).values;
    var identity = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
    for (var i = 0; i < 16; i++) {
      if (Math.abs(values[i] - identity[i]) > 0) return false;
    }
    return true;
  }
  static fromMatrix(other) {
    var state = matrixState(other);
    return new DOMMatrixReadOnly(state.values.slice());
  }
  static fromFloat32Array(array) {
    return new DOMMatrixReadOnly(Array.from(array, Number));
  }
  static fromFloat64Array(array) {
    return new DOMMatrixReadOnly(Array.from(array, Number));
  }
  multiply(other) {
    if (!(other instanceof DOMMatrixReadOnly)) throw new TypeError("Matrix required");
    return matrixFrom4x4(
      multiplyMatrices(matrixState(this).values, matrixState(other).values),
      this.is2D && other.is2D
    );
  }
  translate(tx, ty, tz) {
    if (tx === undefined) tx = 0;
    if (ty === undefined) ty = 0;
    if (tz === undefined) tz = 0;
    return this.multiply(
      matrixFrom4x4(
        [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, Number(tx), Number(ty), Number(tz), 1],
        Number(tz) === 0
      )
    );
  }
  scale(scaleX, scaleY, scaleZ) {
    if (scaleX === undefined) scaleX = 1;
    if (scaleY === undefined) scaleY = scaleX;
    if (scaleZ === undefined) scaleZ = 1;
    return this.multiply(
      matrixFrom4x4(
        [Number(scaleX), 0, 0, 0, 0, Number(scaleY), 0, 0, 0, 0, Number(scaleZ), 0, 0, 0, 0, 1],
        Number(scaleZ) === 1
      )
    );
  }
  scale3d(scaleX, scaleY, scaleZ) {
    return this.scale(scaleX, scaleY, scaleZ);
  }
  scaleNonUniform(scaleX, scaleY) {
    if (scaleX === undefined) scaleX = 1;
    if (scaleY === undefined) scaleY = 1;
    return this.scale(scaleX, scaleY);
  }
  flipX() {
    return this.multiply(new DOMMatrix([-1, 0, 0, 1, 0, 0]));
  }
  flipY() {
    return this.multiply(new DOMMatrix([1, 0, 0, -1, 0, 0]));
  }
  inverse() {
    var state = matrixState(this);
    var inverse = state.is2D
      ? invert2DMatrix(twoDimensionalValues(state.values))
      : invertMatrix(state.values);
    var filled = inverse || [NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN, NaN];
    return new DOMMatrix(filled);
  }
  transformPoint(point) {
    var init = point || {};
    var x = init.x === undefined ? 0 : init.x;
    var y = init.y === undefined ? 0 : init.y;
    var z = init.z === undefined ? 0 : init.z;
    var w = init.w === undefined ? 1 : init.w;
    var values = matrixState(this).values;
    var side = function (row) {
      return (
        values[row] * x + values[row + 4] * y + values[row + 8] * z + values[row + 12] * w
      );
    };
    return new DOMPoint(side(0), side(1), side(2), side(3));
  }
  rotate(angle) {
    if (angle === undefined) angle = 0;
    return this.rotateAxisAngle(0, 0, 1, angle);
  }
  rotateFromVector(x, y) {
    if (x === undefined) x = 0;
    if (y === undefined) y = 0;
    return this.rotate((Math.atan2(Number(y), Number(x)) * 180) / Math.PI);
  }
  rotateAxisAngle(x, y, z, angle) {
    if (x === undefined) x = 0;
    if (y === undefined) y = 0;
    if (z === undefined) z = 0;
    if (angle === undefined) angle = 0;
    var nx = Number(x), ny = Number(y), nz = Number(z);
    var length = Math.hypot(nx, ny, nz);
    if (!length) return matrixFrom4x4(matrixState(this).values.slice(), this.is2D);
    nx /= length;
    ny /= length;
    nz /= length;
    var radians = (Number(angle) * Math.PI) / 180;
    var c = Math.cos(radians), s = Math.sin(radians), t = 1 - c;
    var rotation = [
      t * nx * nx + c, t * nx * ny + s * nz, t * nx * nz - s * ny, 0,
      t * nx * ny - s * nz, t * ny * ny + c, t * ny * nz + s * nx, 0,
      t * nx * nz + s * ny, t * ny * nz - s * nx, t * nz * nz + c, 0,
      0, 0, 0, 1
    ];
    return this.multiply(matrixFrom4x4(rotation, nx === 0 && ny === 0));
  }
  skewX(angle) {
    if (angle === undefined) angle = 0;
    var tangent = Math.tan((Number(angle) * Math.PI) / 180);
    return this.multiply(new DOMMatrix([1, 0, tangent, 1, 0, 0]));
  }
  skewY(angle) {
    if (angle === undefined) angle = 0;
    var tangent = Math.tan((Number(angle) * Math.PI) / 180);
    return this.multiply(new DOMMatrix([1, tangent, 0, 1, 0, 0]));
  }
  toFloat32Array() {
    return new Float32Array(matrixState(this).values);
  }
  toFloat64Array() {
    return new Float64Array(matrixState(this).values);
  }
  toJSON() {
    var values = matrixState(this).values;
    var out = {
      a: values[0], b: values[1], c: values[4], d: values[5], e: values[12], f: values[13],
      m11: values[0], m12: values[1], m13: values[2], m14: values[3],
      m21: values[4], m22: values[5], m23: values[6], m24: values[7],
      m31: values[8], m32: values[9], m33: values[10], m34: values[11],
      m41: values[12], m42: values[13], m43: values[14], m44: values[15],
      is2D: this.is2D, isIdentity: this.isIdentity
    };
    return out;
  }
  toString() {
    var stored = matrixState(this).values;
    var values = this.is2D ? twoDimensionalValues(stored) : stored;
    return (this.is2D ? "matrix" : "matrix3d") + "(" + values.join(", ") + ")";
  }
}

class DOMMatrix extends DOMMatrixReadOnly {
  _set(index, value, twoDimensionalValue) {
    var state = matrixState(this);
    var number = Number(value);
    state.values[index] = number;
    if (twoDimensionalValue !== undefined && twoDimensionalValue !== null && number !== twoDimensionalValue) {
      state.is2D = false;
    }
  }
  static fromMatrix(other) {
    var state = matrixState(other);
    return matrixFrom4x4(state.values.slice(), state.is2D);
  }
  static fromFloat32Array(array) {
    var values = Array.from(array, Number);
    var matrix = new DOMMatrix(values);
    return matrix;
  }
  static fromFloat64Array(array) {
    return new DOMMatrix(Array.from(array, Number));
  }
  multiplySelf(other) {
    var result = this.multiply(other);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  preMultiplySelf(other) {
    if (!(other instanceof DOMMatrixReadOnly)) throw new TypeError("Matrix required");
    var values = multiplyMatrices(matrixState(other).values, matrixState(this).values);
    matrixStates.set(this, { values: values, is2D: this.is2D && other.is2D });
    return this;
  }
  translateSelf(tx, ty, tz) {
    var result = this.translate(tx, ty, tz);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  scaleSelf(scaleX, scaleY, scaleZ) {
    var result = this.scale(scaleX, scaleY, scaleZ);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  scale3dSelf(scaleX, scaleY, scaleZ) {
    return this.scaleSelf(scaleX, scaleY, scaleZ);
  }
  rotateSelf(angle) {
    var result = this.rotate(angle);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  rotateFromVectorSelf(x, y) {
    var result = this.rotateFromVector(x, y);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  rotateAxisAngleSelf(x, y, z, angle) {
    var result = this.rotateAxisAngle(x, y, z, angle);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  skewXSelf(angle) {
    var result = this.skewX(angle);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  skewYSelf(angle) {
    var result = this.skewY(angle);
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  invertSelf() {
    var result = this.inverse();
    matrixStates.set(this, { values: matrixState(result).values.slice(), is2D: result.is2D });
    return this;
  }
  setMatrixValue(value) {
    var state = matrixValues(value);
    matrixStates.set(this, state);
    return this;
  }
}

var MATRIX_FIELDS = {
  a: [0, null], b: [1, null], c: [4, null], d: [5, null], e: [12, null], f: [13, null],
  m11: [0, null], m12: [1, null], m13: [2, 0], m14: [3, 0],
  m21: [4, null], m22: [5, null], m23: [6, 0], m24: [7, 0],
  m31: [8, 0], m32: [9, 0], m33: [10, 1], m34: [11, 0],
  m41: [12, null], m42: [13, null], m43: [14, 0], m44: [15, 1]
};
Object.keys(MATRIX_FIELDS).forEach(function (name) {
  var field = MATRIX_FIELDS[name];
  Object.defineProperty(DOMMatrix.prototype, name, {
    get: function () {
      return matrixState(this).values[field[0]];
    },
    set: function (value) {
      this._set(field[0], value, field[1]);
    },
    enumerable: true,
    configurable: true
  });
});

class CSSTransformComponent {
  constructor() {
    this._is2D = true;
  }
  get is2D() {
    return this._is2D;
  }
  set is2D(value) {
    this._is2D = Boolean(value);
  }
  toMatrix() {
    return new DOMMatrix();
  }
  toString() {
    return String(this.toMatrix());
  }
}

class CSSTranslate extends CSSTransformComponent {
  constructor(x, y, z) {
    super();
    this.x = x;
    this.y = y;
    this._z = asLength(arguments.length < 3 ? new CSSUnitValue(0, "px") : z, "z");
    this._is2D = arguments.length < 3;
  }
  get x() { return this._x; }
  set x(value) { this._x = asLengthPercentage(value, "x"); }
  get y() { return this._y; }
  set y(value) { this._y = asLengthPercentage(value, "y"); }
  get z() { return this._z; }
  set z(value) { this._z = asLength(value, "z"); }
  toMatrix() {
    var x = numericIn(this.x, "px");
    var y = numericIn(this.y, "px");
    return new DOMMatrix().translate(x, y, this.is2D ? 0 : numericIn(this.z, "px"));
  }
  toString() {
    var x = serializeTransformNumeric(this._x);
    var y = serializeTransformNumeric(this._y);
    return this.is2D
      ? "translate(" + x + ", " + y + ")"
      : "translate3d(" + x + ", " + y + ", " + serializeTransformNumeric(this._z) + ")";
  }
}

class CSSRotate extends CSSTransformComponent {
  constructor(x, y, z, angle) {
    super();
    if (arguments.length === 1) {
      this.x = 0;
      this.y = 0;
      this.z = 1;
      this.angle = x;
    } else {
      this.x = x;
      this._y = asNumberish(y, "y");
      this._z = asNumberish(z, "z");
      this._angle = asAngle(angle, "angle");
      this._is2D = false;
    }
  }
  get x() { return this._x; }
  set x(value) { this._x = asNumberish(value, "x"); }
  get y() { return this._y; }
  set y(value) { this._y = asNumberish(value, "y"); }
  get z() { return this._z; }
  set z(value) { this._z = asNumberish(value, "z"); }
  get angle() { return this._angle; }
  set angle(value) { this._angle = asAngle(value, "angle"); }
  toMatrix() {
    var angle = numericIn(this.angle, "deg");
    if (this.is2D) return new DOMMatrix().rotate(angle);
    return new DOMMatrix().rotateAxisAngle(
      numericIn(this._x, "number"),
      numericIn(this._y, "number"),
      numericIn(this._z, "number"),
      angle
    );
  }
  toString() {
    var angle = serializeTransformNumeric(this._angle);
    return this.is2D
      ? "rotate(" + angle + ")"
      : "rotate3d(" +
          serializeTransformNumeric(this._x) + ", " +
          serializeTransformNumeric(this._y) + ", " +
          serializeTransformNumeric(this._z) + ", " + angle + ")";
  }
}

class CSSScale extends CSSTransformComponent {
  constructor(x, y, z) {
    super();
    this.x = x;
    this.y = y;
    this._z = asNumberish(arguments.length < 3 ? 1 : z, "z");
    this._is2D = arguments.length < 3;
  }
  get x() { return this._x; }
  set x(value) { this._x = asNumberish(value, "x"); }
  get y() { return this._y; }
  set y(value) { this._y = asNumberish(value, "y"); }
  get z() { return this._z; }
  set z(value) { this._z = asNumberish(value, "z"); }
  toMatrix() {
    return new DOMMatrix().scale(
      numericIn(this._x, "number"),
      numericIn(this._y, "number"),
      this.is2D ? 1 : numericIn(this._z, "number")
    );
  }
  toString() {
    var x = serializeTransformNumeric(this._x);
    var y = serializeTransformNumeric(this._y);
    return this.is2D
      ? "scale(" + x + ", " + y + ")"
      : "scale3d(" + x + ", " + y + ", " + serializeTransformNumeric(this._z) + ")";
  }
}

class CSSSkew extends CSSTransformComponent {
  constructor(ax, ay) {
    super();
    this.ax = ax;
    this.ay = ay;
  }
  get ax() { return this._ax; }
  set ax(value) { this._ax = asAngle(value, "ax"); }
  get ay() { return this._ay; }
  set ay(value) { this._ay = asAngle(value, "ay"); }
  get is2D() { return true; }
  set is2D(_value) {}
  toMatrix() {
    var ax = Math.tan(numericIn(this.ax, "rad"));
    var ay = Math.tan(numericIn(this.ay, "rad"));
    return new DOMMatrix([1, ay, ax, 1, 0, 0]);
  }
  toString() {
    var ax = serializeTransformNumeric(this._ax);
    return numericIn(this._ay, "deg") === 0
      ? "skew(" + ax + ")"
      : "skew(" + ax + ", " + serializeTransformNumeric(this._ay) + ")";
  }
}
class CSSSkewX extends CSSTransformComponent {
  constructor(ax) {
    super();
    this.ax = ax;
  }
  get ax() { return this._ax; }
  set ax(value) { this._ax = asAngle(value, "ax"); }
  get is2D() { return true; }
  set is2D(_value) {}
  toMatrix() {
    return new DOMMatrix().skewX(numericIn(this.ax, "deg"));
  }
  toString() {
    return "skewX(" + serializeTransformNumeric(this._ax) + ")";
  }
}
class CSSSkewY extends CSSTransformComponent {
  constructor(ay) {
    super();
    this.ay = ay;
  }
  get ay() { return this._ay; }
  set ay(value) { this._ay = asAngle(value, "ay"); }
  get is2D() { return true; }
  set is2D(_value) {}
  toMatrix() {
    return new DOMMatrix().skewY(numericIn(this.ay, "deg"));
  }
  toString() {
    return "skewY(" + serializeTransformNumeric(this._ay) + ")";
  }
}
class CSSPerspective extends CSSTransformComponent {
  constructor(length) {
    super();
    this.length = length;
    this._is2D = false;
  }
  get length() { return this._length; }
  set length(value) {
    if (value === "none") value = new CSSKeywordValue("none");
    if (value instanceof CSSKeywordValue && value.value === "none") this._length = value;
    else this._length = asLength(value, "length");
  }
  get is2D() { return false; }
  set is2D(_value) {}
  toMatrix() {
    if (this._length instanceof CSSKeywordValue) return new DOMMatrix();
    var length = Math.max(1, numericIn(this._length, "px"));
    return matrixFrom4x4(
      [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -1 / length, 0, 0, 0, 1],
      false
    );
  }
  toString() {
    var value =
      this._length instanceof CSSUnitValue && this._length.value < 0
        ? "calc(" + serializeTransformNumeric(this._length) + ")"
        : this._length instanceof CSSNumericValue
          ? serializeTransformNumeric(this._length)
          : String(this._length);
    return "perspective(" + value + ")";
  }
}
class CSSMatrixComponent extends CSSTransformComponent {
  constructor(matrix, options) {
    super();
    if (!(matrix instanceof DOMMatrixReadOnly)) {
      throw new TypeError("matrix must be a DOMMatrixReadOnly");
    }
    var state = matrixState(matrix);
    this._matrix = matrixFrom4x4(state.values.slice(), state.is2D);
    this._is2D =
      options && typeof options === "object" && "is2D" in options
        ? Boolean(options.is2D)
        : this.matrix.is2D;
  }
  get matrix() { return this._matrix; }
  set matrix(value) {
    if (!(value instanceof DOMMatrix)) throw new TypeError("matrix must be a DOMMatrix");
    this._matrix = value;
  }
  toMatrix() {
    var values = matrixState(this.matrix).values;
    return this.is2D
      ? new DOMMatrix(twoDimensionalValues(values))
      : new DOMMatrix(values);
  }
  toString() {
    return String(this.toMatrix());
  }
}

function transformComponentFromDto(value) {
  var dto = value !== null && typeof value === "object" ? value : null;
  if (!dto || typeof dto.type !== "string") return null;
  var numeric = function (member) { return typedValueFromDto(dto[member]); };
  try {
    var component = null;
    if (dto.type === "translate") {
      component = new CSSTranslate(numeric("x"), numeric("y"), numeric("z"));
    } else if (dto.type === "rotate") {
      component = new CSSRotate(numeric("x"), numeric("y"), numeric("z"), numeric("angle"));
    } else if (dto.type === "scale") {
      component = new CSSScale(numeric("x"), numeric("y"), numeric("z"));
    } else if (dto.type === "skew") {
      component = new CSSSkew(numeric("ax"), numeric("ay"));
    } else if (dto.type === "skew_x") {
      component = new CSSSkewX(numeric("angle"));
    } else if (dto.type === "skew_y") {
      component = new CSSSkewY(numeric("angle"));
    } else if (dto.type === "perspective") {
      component = new CSSPerspective(typedValueFromDto(dto.length));
    } else if (dto.type === "matrix" && Array.isArray(dto.matrix) && dto.matrix.length === 16) {
      component = new CSSMatrixComponent(new DOMMatrix(dto.matrix));
    }
    if (component && typeof dto.is_2d === "boolean") component.is2D = dto.is_2d;
    return component;
  } catch (e) {
    return null;
  }
}

var transformComponents = slotMap("__ks_transformComponents");
function componentsFor(value) {
  var components = transformComponents.get(value);
  if (!components) throw new TypeError("Illegal invocation");
  return components;
}

class CSSTransformValue extends CSSStyleValue {
  constructor(components) {
    super();
    if (components == null) throw new TypeError("Transform components are required");
    var values = Array.from(components);
    if (!values.length || values.some(function (value) {
      return !(value instanceof CSSTransformComponent);
    })) {
      throw new TypeError("CSSTransformValue requires transform components");
    }
    transformComponents.set(this, values);
    var proxy = new Proxy(this, {
      get: function (target, property, receiver) {
        var index = numericIndex(property);
        return index === null
          ? Reflect.get(target, property, receiver)
          : componentsFor(target)[index];
      },
      set: function (target, property, value, receiver) {
        var index = numericIndex(property);
        if (index !== null) {
          if (!(value instanceof CSSTransformComponent)) {
            throw new TypeError("Transform component required");
          }
          var stored = componentsFor(target);
          if (index > stored.length) throw new TypeError("Transform index is out of range");
          stored[index] = value;
          return true;
        }
        if (property === "length" || property === "is2D" || property === "_components") {
          throw new TypeError(String(property) + " is readonly");
        }
        return Reflect.set(target, property, value, receiver);
      },
      defineProperty: function (target, property, descriptor) {
        if (property === "_components") throw new TypeError("_components is private");
        return Reflect.defineProperty(target, property, descriptor);
      },
      deleteProperty: function (target, property) {
        if (numericIndex(property) !== null) return false;
        return Reflect.deleteProperty(target, property);
      },
      has: function (target, property) {
        var index = numericIndex(property);
        return index === null
          ? Reflect.has(target, property)
          : index < componentsFor(target).length;
      },
      ownKeys: function (target) {
        var keys = [];
        var stored = componentsFor(target);
        for (var i = 0; i < stored.length; i++) keys.push(String(i));
        return keys.concat(Reflect.ownKeys(target));
      },
      getOwnPropertyDescriptor: function (target, property) {
        var index = numericIndex(property);
        var stored = componentsFor(target);
        if (index !== null && index < stored.length) {
          return { value: stored[index], writable: true, enumerable: true, configurable: true };
        }
        return Reflect.getOwnPropertyDescriptor(target, property);
      }
    });
    transformComponents.set(proxy, values);
    return proxy;
  }
  get length() {
    return componentsFor(this).length;
  }
  get is2D() {
    return componentsFor(this).every(function (value) { return value.is2D; });
  }
  toMatrix() {
    return componentsFor(this).reduce(function (matrix, component) {
      return matrix.multiply(component.toMatrix());
    }, new DOMMatrix());
  }
  toString() {
    return componentsFor(this).map(String).join(" ");
  }
}

function callTypedParser(name, first, second) {
  try {
    var raw =
      name === "parseTypedNumericValue"
        ? ks.parseNumeric(first)
        : ks.parseStyle(first, second || "");
    if (raw == null) return null;
    return JSON.parse(raw);
  } catch (e) {
    return null;
  }
}
function typedUnparsedSegments(value) {
  if (!Array.isArray(value)) return null;
  var segments = [];
  for (var i = 0; i < value.length; i++) {
    var segment = value[i];
    if (segment && segment.type === "string" && typeof segment.value === "string") {
      segments.push(segment.value);
    } else if (segment && segment.type === "variable" && typeof segment.name === "string") {
      var fallback =
        segment.fallback === undefined ? null : typedUnparsedSegments(segment.fallback);
      if (segment.fallback !== undefined && !fallback) return null;
      segments.push(
        new CSSVariableReferenceValue(
          segment.name,
          fallback ? new CSSUnparsedValue(fallback) : null
        )
      );
    } else {
      return null;
    }
  }
  return segments;
}
function dtoNumericValues(value) {
  if (!Array.isArray(value)) return null;
  var out = [];
  for (var i = 0; i < value.length; i++) {
    var parsed = typedValueFromDto(value[i]);
    if (!(parsed instanceof CSSNumericValue)) return null;
    out.push(parsed);
  }
  return out;
}
function typedValueFromDto(value) {
  var dto = value !== null && typeof value === "object" ? value : null;
  if (!dto || typeof dto.type !== "string") return null;
  if (dto.type === "keyword" && typeof dto.value === "string") {
    return new CSSKeywordValue(dto.value);
  }
  if (dto.type === "unit" && typeof dto.value === "number" && typeof dto.unit === "string") {
    return new CSSUnitValue(dto.value, dto.unit === "%" ? "percent" : dto.unit);
  }
  var values = dtoNumericValues(dto.values);
  if (dto.type === "sum" && values) return new CSSMathSum(...values);
  if (dto.type === "product" && values) return new CSSMathProduct(...values);
  if (dto.type === "min" && values) return new CSSMathMin(...values);
  if (dto.type === "max" && values) return new CSSMathMax(...values);
  var numeric = typedValueFromDto(dto.value);
  if (dto.type === "negate" && numeric instanceof CSSNumericValue) {
    return new CSSMathNegate(numeric);
  }
  if (dto.type === "invert" && numeric instanceof CSSNumericValue) {
    return new CSSMathInvert(numeric);
  }
  if (dto.type === "clamp") {
    var lower = typedValueFromDto(dto.lower);
    var middle = typedValueFromDto(dto.value);
    var upper = typedValueFromDto(dto.upper);
    if (
      lower instanceof CSSNumericValue &&
      middle instanceof CSSNumericValue &&
      upper instanceof CSSNumericValue
    ) {
      return new CSSMathClamp(lower, middle, upper);
    }
  }
  if (dto.type === "transform" && Array.isArray(dto.components)) {
    var components = [];
    for (var c = 0; c < dto.components.length; c++) {
      var parsedComponent = transformComponentFromDto(dto.components[c]);
      if (!parsedComponent) return null;
      components.push(parsedComponent);
    }
    if (components.length) return new CSSTransformValue(components);
  }
  if (dto.type === "unparsed") {
    var segments = typedUnparsedSegments(dto.segments);
    if (segments) return new CSSUnparsedValue(segments);
  }
  if (dto.type === "generic") return null;
  return null;
}
function reifyTypedList(property, cssText) {
  var result = callTypedParser("parseTypedStyleValue", property, cssText);
  if (!result || !Array.isArray(result.values)) return null;
  var values = [];
  for (var i = 0; i < result.values.length; i++) {
    var dto = result.values[i];
    if (dto && (dto.type === "keyword" || dto.type === "generic")) return null;
    var value = typedValueFromDto(dto);
    if (!value) return null;
    value._associatedProperty = property;
    values.push(value);
  }
  return values.length ? values : null;
}
function canonicalizeInlineStyle(css) {
  var count = 0;
  try {
    count = Number(ks.canonicalize(css)) || 0;
  } catch (e) {
    count = 0;
  }
  var out = [];
  for (var i = 0; i < count; i++) out.push({});
  return out;
}
function normalizeProperty(name) {
  var property = String(name);
  return property.startsWith("--") ? property : property.toLowerCase();
}
var supportedPropertyCache = objectCreate(null);
function assertSupportedProperty(property) {
  if (property.startsWith("--")) return;
  var key = "$" + property, supported = supportedPropertyCache[key];
  if (supported === undefined) {
    supported = canonicalizeInlineStyle(property + ": initial").length > 0;
    supportedPropertyCache[key] = supported;
  }
  if (!supported) throw new TypeError("Unsupported property: " + property);
}

var IMAGE_PROPERTIES = stringSet([
  "background-image",
  "border-image-source",
  "list-style-image",
  "mask-image",
  "shape-outside"
]);
var LIST_VALUED_PROPERTIES = stringSet([
  "animation-composition",
  "animation-delay",
  "animation-direction",
  "animation-duration",
  "animation-fill-mode",
  "animation-iteration-count",
  "animation-name",
  "animation-play-state",
  "animation-timeline",
  "animation-timing-function",
  "background-attachment",
  "background-clip",
  "background-image",
  "background-origin",
  "background-position",
  "background-repeat",
  "background-size",
  "mask-clip",
  "mask-composite",
  "mask-image",
  "mask-mode",
  "mask-origin",
  "mask-position",
  "mask-repeat",
  "mask-size",
  "transition-behavior",
  "transition-delay",
  "transition-duration",
  "transition-timing-function"
]);
function isColorProperty(property) {
  return (
    property === "color" ||
    property === "accent-color" ||
    property === "caret-color" ||
    property === "fill" ||
    property === "stroke" ||
    property.endsWith("-color")
  );
}
function splitTopLevelCommas(text) {
  var values = [];
  var start = 0;
  var depth = 0;
  var quote = "";
  for (var i = 0; i < text.length; i++) {
    var ch = text[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === "(") depth++;
    else if (ch === ")") depth--;
    else if (ch === "," && depth === 0) {
      values.push(text.slice(start, i).trim());
      start = i + 1;
    }
  }
  values.push(text.slice(start).trim());
  return values;
}
function isCssWideKeyword(text) {
  return /^\s*(?:initial|inherit|unset|revert|revert-layer)\s*$/i.test(text);
}
function hasTopLevelSemicolon(text) {
  var depth = 0;
  var quote = "";
  for (var i = 0; i < text.length; i++) {
    var ch = text[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === "(") depth++;
    else if (ch === ")") depth--;
    else if (ch === ";" && depth === 0) return true;
  }
  return false;
}
function hasTopLevelImportant(text) {
  var depth = 0;
  var quote = "";
  var bang = -1;
  for (var i = 0; i < text.length; i++) {
    var ch = text[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === "(") depth++;
    else if (ch === ")") depth--;
    else if (ch === "!" && depth === 0) bang = i;
  }
  return bang >= 0 && /^!\s*important\s*$/i.test(text.slice(bang));
}
function reify(property, cssText) {
  var text = String(cssText).trim();
  if (!text) return undefined;
  if (property.startsWith("--")) return new CSSUnparsedValue([text]);
  if (IMAGE_PROPERTIES.has(property) && /^url\(/i.test(text)) {
    return new CSSImageValue(text, property);
  }
  if (/^var\(/i.test(text)) {
    var match = /^var\(\s*(--[^,\s)]+)(?:\s*,\s*(.*))?\)$/i.exec(text);
    if (match) {
      var fallback = match[2] == null ? null : new CSSUnparsedValue([match[2]]);
      return new CSSUnparsedValue([
        new CSSVariableReferenceValue(match[1], fallback)
      ]);
    }
  }
  var typed = reifyTypedList(property, text);
  if (typed && typed.length === 1) return typed[0];
  if (canonicalizeInlineStyle(property + ": " + text).length > 1) {
    return new CSSStyleValue(text, property);
  }
  var calc = /^calc\((.*)\)$/i.exec(text);
  if (calc) {
    var terms = calc[1].split(/\s+\+\s+/).map(reifyNumeric);
    var allNumeric = terms.every(function (term) { return term !== null; });
    if (allNumeric) return new CSSMathSum(...terms);
  }
  var numeric = reifyNumeric(text);
  if (numeric) return numeric;
  var comma = text.indexOf(",");
  if (comma >= 0) {
    var firstNumeric = reifyNumeric(text.slice(0, comma).trim());
    if (firstNumeric) return firstNumeric;
  }
  if (/^[a-zA-Z_-][a-zA-Z0-9_-]*$/.test(text)) {
    if (isColorProperty(property)) {
      var keyword = text.toLowerCase();
      var supported =
        keyword === "currentcolor" ||
        (keyword === "auto" && (property === "accent-color" || property === "caret-color"));
      return supported ? new CSSKeywordValue(text) : new CSSStyleValue(text, property);
    }
    if (property === "font-family") return new CSSStyleValue(text, property);
    if (property === "transition-property" && text.toLowerCase() !== "none") {
      return new CSSStyleValue(text, property);
    }
    if (property === "will-change" && text.toLowerCase() !== "auto") {
      return new CSSStyleValue(text, property);
    }
    return new CSSKeywordValue(text);
  }
  return new CSSStyleValue(text, property);
}
function reifyNumeric(text) {
  var match = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?)(%|[a-zA-Z]+)?$/i.exec(text.trim());
  if (!match) return null;
  var rawUnit = match[2] || "number";
  var unit = rawUnit === "%" ? "percent" : rawUnit;
  try {
    return new CSSUnitValue(Number(match[1]), unit);
  } catch (e) {
    return null;
  }
}

class StylePropertyMapReadOnly {
  constructor(declaration) {
    this._declaration = declaration;
  }
  get(propertyName) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    return this.getAll(property)[0];
  }
  getAll(propertyName) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    var text = this._declaration().getPropertyValue(property);
    if (!text) return [];
    var parts = LIST_VALUED_PROPERTIES.has(property) ? splitTopLevelCommas(text) : [text];
    var values = parts.map(function (part) {
      return reify(property, part);
    }).filter(function (value) { return value !== undefined; });
    for (var i = 0; i < values.length; i++) values[i]._associatedProperty = property;
    return values;
  }
  has(propertyName) {
    return this.get(propertyName) !== undefined;
  }
  _entries() {
    var declaration = this._declaration();
    var entries = [];
    var seen = objectCreate(null);
    if (typeof declaration.item === "function" && typeof declaration.length === "number") {
      for (var i = 0; i < declaration.length; i++) {
        var property = declaration.item(i);
        if (!property || seen["$" + property]) continue;
        seen["$" + property] = true;
        var values = this.getAll(property);
        if (values.length) entries.push([property, values]);
      }
    }
    return entries;
  }
  get size() {
    return this._entries().length;
  }
  entries() {
    return this._entries()[Symbol.iterator]();
  }
  keys() {
    var entries = this._entries();
    return entries.map(function (entry) { return entry[0]; })[Symbol.iterator]();
  }
  values() {
    var entries = this._entries();
    return entries.map(function (entry) { return entry[1]; })[Symbol.iterator]();
  }
  forEach(callback, thisArg) {
    var entries = this._entries();
    for (var i = 0; i < entries.length; i++) {
      callback.call(thisArg, entries[i][1], entries[i][0], this);
    }
  }
}

class StylePropertyMap extends StylePropertyMapReadOnly {
  constructor(declaration) {
    super(declaration);
    this._associatedValues = objectCreate(null);
  }
  get(propertyName) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    var associated = this._associatedValues["$" + property];
    if (
      associated &&
      this._declaration().getPropertyValue(property) === associated.declarationValue
    ) {
      var value = cloneAssociatedValue(associated.value, property);
      value._associatedProperty = property;
      return value;
    }
    delete this._associatedValues["$" + property];
    return super.get(property);
  }
  set(propertyName, ...values) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    if (
      values.length === 0 ||
      (values.length > 1 && !LIST_VALUED_PROPERTIES.has(property)) ||
      values.some(function (value) {
        return typeof value !== "string" && !(value instanceof CSSStyleValue);
      })
    ) {
      throw new TypeError("Expected one CSSStyleValue or string");
    }
    assertAssociatedWith(property, values);
    var value = values.length === 1 ? values[0] : values.map(String).join(", ");
    if (
      values.length > 1 &&
      values.some(function (part) {
        return part instanceof CSSUnparsedValue || /var\(/i.test(String(part));
      })
    ) {
      throw new TypeError("Cannot combine a variable reference with other values");
    }
    var cssText = String(value);
    if (hasTopLevelSemicolon(cssText)) throw new TypeError("Invalid value for " + property);
    var associatedValue = values.length === 1 ? values[0] : value;
    var valid = property.startsWith("--") && cssText !== "";
    var typeAccepted = true;
    try {
      var declarations = canonicalizeInlineStyle(property + ": " + cssText);
      valid = Array.isArray(declarations) && declarations.length > 0;
      var universal =
        value instanceof CSSUnparsedValue ||
        (value instanceof CSSKeywordValue &&
          ["initial", "inherit", "unset", "revert"].indexOf(value.value) >= 0);
      if (
        value instanceof CSSStyleValue &&
        Object.getPrototypeOf(value) !== CSSStyleValue.prototype &&
        !universal &&
        declarations.length > 1
      ) {
        valid = false;
      }
      if (value instanceof CSSUnitValue) {
        var probe = new CSSUnitValue(1, value.unit);
        typeAccepted =
          canonicalizeInlineStyle(property + ": " + probe).length > 0;
        if (valid && !typeAccepted) valid = false;
      }
    } catch (e) {
      valid = false;
    }
    if (!valid && typeAccepted && value instanceof CSSUnitValue) {
      var calcText = "calc(" + cssText + ")";
      try {
        valid = canonicalizeInlineStyle(property + ": " + calcText).length > 0;
      } catch (e) {
        valid = false;
      }
      if (valid) {
        cssText = calcText;
        associatedValue = new CSSMathSum(cloneAssociatedValue(value, property));
      }
    }
    if (!valid) throw new TypeError("Invalid value for " + property);
    var storedAssociated =
      associatedValue instanceof CSSStyleValue
        ? cloneAssociatedValue(associatedValue, property)
        : null;
    var declaration = this._declaration();
    var previous = declaration.getPropertyValue(property);
    if (typeof declaration.setProperty === "function") {
      declaration.setProperty(property, cssText);
    }
    var written = declaration.getPropertyValue(property);
    if (written === previous && written !== cssText) {
      if (typeof declaration.removeProperty === "function") {
        declaration.removeProperty(property);
      }
      if (typeof declaration.setProperty === "function") {
        declaration.setProperty(property, cssText);
      }
      written = declaration.getPropertyValue(property);
      if (!written && previous && typeof declaration.setProperty === "function") {
        declaration.setProperty(property, previous);
      }
    }
    if (!written && value instanceof CSSUnitValue && value.value < 0) {
      var negativeCalcText = "calc(" + String(value) + ")";
      if (typeof declaration.setProperty === "function") {
        declaration.setProperty(property, negativeCalcText);
      }
      written = declaration.getPropertyValue(property);
      if (written) {
        associatedValue = new CSSMathSum(cloneAssociatedValue(value, property));
        storedAssociated = cloneAssociatedValue(associatedValue, property);
      }
    }
    if (!written) throw new TypeError("Invalid value for " + property);
    if (storedAssociated) {
      this._associatedValues["$" + property] = {
        declarationValue: written,
        value: storedAssociated
      };
    } else {
      delete this._associatedValues["$" + property];
    }
  }
  append(propertyName, ...values) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    if (
      !LIST_VALUED_PROPERTIES.has(property) ||
      values.some(function (value) {
        return value instanceof CSSUnparsedValue || /^var\(/i.test(String(value));
      })
    ) {
      throw new TypeError("Property does not accept multiple values");
    }
    assertAssociatedWith(property, values);
    var current = this._declaration().getPropertyValue(property);
    var shorthand = property.startsWith("transition-")
      ? this._declaration().getPropertyValue("transition")
      : "";
    if (/var\(/i.test(current) || /var\(/i.test(shorthand)) {
      throw new TypeError("Cannot append to a variable reference");
    }
    for (var i = 0; i < values.length; i++) {
      var value = values[i];
      if (value instanceof CSSKeywordValue && isCssWideKeyword(value.value)) {
        throw new TypeError("A CSS-wide keyword cannot be appended to a list");
      }
      if (typeof value !== "string") continue;
      if (isCssWideKeyword(value)) {
        throw new TypeError("A CSS-wide keyword cannot be appended to a list");
      }
      var valid = true;
      try {
        valid = canonicalizeInlineStyle(property + ": " + value).length > 0;
      } catch (e) {
        valid = false;
      }
      if (!valid || hasTopLevelSemicolon(value)) {
        throw new TypeError("Invalid value for " + property);
      }
    }
    if (values.length === 0) return;
    var combined = (current ? splitTopLevelCommas(current) : []).concat(values.map(String)).join(", ");
    this.set(property, combined);
  }
  delete(propertyName) {
    var property = normalizeProperty(propertyName);
    assertSupportedProperty(property);
    delete this._associatedValues["$" + property];
    var declaration = this._declaration();
    if (typeof declaration.removeProperty === "function") declaration.removeProperty(property);
  }
  clear() {
    this._associatedValues = objectCreate(null);
    var declaration = this._declaration();
    declaration.cssText = "";
  }
}

function assertAssociatedWith(property, values) {
  for (var i = 0; i < values.length; i++) {
    var value = values[i];
    if (
      value instanceof CSSStyleValue &&
      value._associatedProperty &&
      value._associatedProperty !== property
    ) {
      throw new TypeError("CSSStyleValue is associated with another property");
    }
  }
}

function cloneAssociatedValue(value, property) {
  if (value instanceof CSSTransformValue) {
    return new CSSTransformValue(Array.from(value, cloneTransformComponent));
  }
  if (value instanceof CSSColor) {
    return new CSSColor(
      new CSSKeywordValue(value.colorSpace.value),
      value.channels.map(cloneColorChannel),
      cloneNumericValue(value.alpha)
    );
  }
  if (value instanceof CSSRGB) {
    return new CSSRGB(
      cloneColorChannel(value.r),
      cloneColorChannel(value.g),
      cloneColorChannel(value.b),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSHSL) {
    return new CSSHSL(
      cloneColorChannel(value.h),
      cloneColorChannel(value.s),
      cloneColorChannel(value.l),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSHWB) {
    return new CSSHWB(
      cloneColorChannel(value.h),
      cloneColorChannel(value.w),
      cloneColorChannel(value.b),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSLab) {
    return new CSSLab(
      cloneColorChannel(value.l),
      cloneColorChannel(value.a),
      cloneColorChannel(value.b),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSLCH) {
    return new CSSLCH(
      cloneColorChannel(value.l),
      cloneColorChannel(value.c),
      cloneColorChannel(value.h),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSOKLab) {
    return new CSSOKLab(
      cloneColorChannel(value.l),
      cloneColorChannel(value.a),
      cloneColorChannel(value.b),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSOKLCH) {
    return new CSSOKLCH(
      cloneColorChannel(value.l),
      cloneColorChannel(value.c),
      cloneColorChannel(value.h),
      cloneColorChannel(value.alpha)
    );
  }
  if (value instanceof CSSUnitValue) return new CSSUnitValue(value.value, value.unit);
  if (value instanceof CSSKeywordValue) return new CSSKeywordValue(value.value);
  if (value instanceof CSSMathSum) {
    var parts = Array.from(value.values, cloneNumericValue);
    var first = parts[0];
    if (first instanceof CSSUnitValue) {
      var mapped = parts.map(function (part) {
        try {
          return part.to(first.unit);
        } catch (e) {
          return part;
        }
      });
      return new CSSMathSum(...mapped);
    }
    return new CSSMathSum(...parts);
  }
  if (value instanceof CSSNumericValue) return cloneNumericValue(value);
  if (value instanceof CSSUnparsedValue) {
    return new CSSUnparsedValue(
      Array.from(value, function (part) {
        if (typeof part === "string") return part;
        return new CSSVariableReferenceValue(
          part.variable,
          part.fallback ? cloneAssociatedValue(part.fallback, property) : null
        );
      })
    );
  }
  return new CSSStyleValue(String(value), property);
}

function cloneTransformComponent(value) {
  var clone;
  if (value instanceof CSSTranslate) {
    clone = new CSSTranslate(
      cloneNumericValue(toNumericValue(value.x)),
      cloneNumericValue(toNumericValue(value.y)),
      cloneNumericValue(toNumericValue(value.z))
    );
  } else if (value instanceof CSSRotate) {
    clone = new CSSRotate(
      cloneNumericValue(toNumericValue(value.x)),
      cloneNumericValue(toNumericValue(value.y)),
      cloneNumericValue(toNumericValue(value.z)),
      cloneNumericValue(value.angle)
    );
  } else if (value instanceof CSSScale) {
    clone = new CSSScale(
      cloneNumericValue(toNumericValue(value.x)),
      cloneNumericValue(toNumericValue(value.y)),
      cloneNumericValue(toNumericValue(value.z))
    );
  } else if (value instanceof CSSSkew) {
    clone = new CSSSkew(cloneNumericValue(value.ax), cloneNumericValue(value.ay));
  } else if (value instanceof CSSSkewX) {
    clone = new CSSSkewX(cloneNumericValue(value.ax));
  } else if (value instanceof CSSSkewY) {
    clone = new CSSSkewY(cloneNumericValue(value.ay));
  } else if (value instanceof CSSPerspective) {
    var length = value.length;
    clone = new CSSPerspective(
      typeof length === "string"
        ? length
        : length instanceof CSSKeywordValue
          ? new CSSKeywordValue(length.value)
          : cloneNumericValue(length)
    );
  } else if (value instanceof CSSMatrixComponent) {
    clone = new CSSMatrixComponent(cloneMatrix(value.matrix), { is2D: value.is2D });
  } else {
    throw new TypeError("Unknown CSS transform component");
  }
  clone.is2D = value.is2D;
  return clone;
}

function cloneMatrix(value) {
  var state = matrixState(value);
  var clone = new DOMMatrix(state.values);
  matrixState(clone).is2D = state.is2D;
  return clone;
}
function cloneColorChannel(value) {
  return value instanceof CSSKeywordValue
    ? new CSSKeywordValue(value.value)
    : cloneNumericValue(value);
}
function cloneNumericValue(value) {
  if (value instanceof CSSUnitValue) return new CSSUnitValue(value.value, value.unit);
  if (value instanceof CSSMathSum) {
    return new CSSMathSum(...Array.from(value.values, cloneNumericValue));
  }
  if (value instanceof CSSMathProduct) {
    return new CSSMathProduct(...Array.from(value.values, cloneNumericValue));
  }
  if (value instanceof CSSMathNegate) return new CSSMathNegate(cloneNumericValue(value.value));
  if (value instanceof CSSMathInvert) return new CSSMathInvert(cloneNumericValue(value.value));
  if (value instanceof CSSMathMin) {
    return new CSSMathMin(...Array.from(value.values, cloneNumericValue));
  }
  if (value instanceof CSSMathMax) {
    return new CSSMathMax(...Array.from(value.values, cloneNumericValue));
  }
  if (value instanceof CSSMathClamp) {
    return new CSSMathClamp(
      cloneNumericValue(value.lower),
      cloneNumericValue(value.value),
      cloneNumericValue(value.upper)
    );
  }
  throw new TypeError("Unknown CSS numeric value");
}

function makeAttributeStyleMap(element) {
  return new StylePropertyMap(function () { return element.style; });
}
function makeStylePropertyMap(declaration) {
  return new StylePropertyMap(function () { return declaration; });
}
function makeComputedStyleMap(element, getComputedStyle, specified) {
  var map = new StylePropertyMapReadOnly(function () { return getComputedStyle(element); });
  if (!specified) return map;
  var getAll = map.getAll.bind(map);
  map.getAll = function (propertyName) {
    var property = normalizeProperty(propertyName);
    if (isColorProperty(property)) {
      var value = specified.get(property);
      if (value instanceof CSSKeywordValue) return [cloneAssociatedValue(value, property)];
    }
    return getAll(property);
  };
  return map;
}

var BRAND_WRAPPED = Symbol("ks-brand-wrapped");
function brandWrapOp(fn, key, required, proto) {
  if (fn[BRAND_WRAPPED]) return fn;
  var wrapped = function () {
    if (proto && !(this != null && isProtoOf.call(proto, this))) {
      throw new TypeError("Illegal invocation");
    }
    if (required !== undefined && arguments.length < required) {
      throw new TypeError(
        "Failed to execute '" + fn.name + "': " + required + " argument" +
          (required === 1 ? "" : "s") + " required, but only " + arguments.length + " present."
      );
    }
    return fn.apply(this, arguments);
  };
  Object.defineProperty(wrapped, "name", { value: fn.name, configurable: true });
  Object.defineProperty(wrapped, "length", { value: fn.length, configurable: true });
  Object.defineProperty(wrapped, BRAND_WRAPPED, { value: true });
  return wrapped;
}
function brandWrapAccessor(fn, kind, key, proto) {
  if (fn[BRAND_WRAPPED]) return fn;
  var wrapped = function (v) {
    if (!(this != null && isProtoOf.call(proto, this))) {
      throw new TypeError("Illegal invocation");
    }
    return fn.call(this, v);
  };
  Object.defineProperty(wrapped, "name", { value: kind + " " + key, configurable: true });
  Object.defineProperty(wrapped, "length", { value: fn.length, configurable: true });
  Object.defineProperty(wrapped, BRAND_WRAPPED, { value: true });
  return wrapped;
}
function redefine(obj, key, desc) {
  var current = Object.getOwnPropertyDescriptor(obj, key);
  if (current && !current.configurable) return;
  Object.defineProperty(obj, key, desc);
}

function generatedInterfaceObject(implementation, constructible) {
  var exposed = function () {
    if (!constructible || !new.target) throw new TypeError("Illegal constructor");
    return Reflect.construct(implementation, Array.from(arguments), new.target);
  };
  var keys = Reflect.ownKeys(implementation);
  for (var i = 0; i < keys.length; i++) {
    var key = keys[i];
    if (key === "name" || key === "length" || key === "prototype") continue;
    var descriptor = Object.getOwnPropertyDescriptor(implementation, key);
    if (descriptor) Object.defineProperty(exposed, key, descriptor);
  }
  Object.defineProperty(exposed, "prototype", {
    value: implementation.prototype,
    writable: false,
    enumerable: false,
    configurable: false
  });
  Object.defineProperty(implementation.prototype, "constructor", {
    value: exposed,
    writable: true,
    enumerable: false,
    configurable: true
  });
  return exposed;
}

function finalizeInterface(C, meta) {
  var proto = C.prototype;
  if (meta.parent) {
    Object.setPrototypeOf(C, meta.parent);
    Object.setPrototypeOf(proto, meta.parent.prototype);
    Object.defineProperty(C, Symbol.hasInstance, {
      value: function (v) { return v != null && isProtoOf.call(proto, v); },
      writable: false,
      enumerable: false,
      configurable: true
    });
  }
  redefine(C, "name", { value: meta.name, writable: false, enumerable: false, configurable: true });
  redefine(C, "length", {
    value: meta.length,
    writable: false,
    enumerable: false,
    configurable: true
  });
  var names = Object.getOwnPropertyNames(proto);
  for (var i = 0; i < names.length; i++) {
    var key = names[i];
    if (key === "constructor" || key.startsWith("_")) continue;
    var descriptor = Object.getOwnPropertyDescriptor(proto, key);
    if (!descriptor || !descriptor.configurable) continue;
    var changed = !descriptor.enumerable;
    descriptor.enumerable = true;
    if (typeof descriptor.value === "function") {
      descriptor.value = brandWrapOp(
        descriptor.value,
        key,
        meta.methodLengths ? meta.methodLengths[key] : undefined,
        proto
      );
      changed = true;
    }
    if (descriptor.get) {
      descriptor.get = brandWrapAccessor(descriptor.get, "get", key, proto);
      changed = true;
    }
    if (descriptor.set) {
      descriptor.set = brandWrapAccessor(descriptor.set, "set", key, proto);
      changed = true;
    }
    if (changed) Object.defineProperty(proto, key, descriptor);
  }
  Object.defineProperty(proto, Symbol.toStringTag, {
    value: meta.name,
    writable: false,
    enumerable: false,
    configurable: true
  });
  if (meta.staticMethodLengths) {
    var staticNames = Object.keys(meta.staticMethodLengths);
    for (var s = 0; s < staticNames.length; s++) {
      var name = staticNames[s];
      var staticDescriptor = Object.getOwnPropertyDescriptor(C, name);
      if (!staticDescriptor || typeof staticDescriptor.value !== "function") continue;
      if (!staticDescriptor.configurable) continue;
      staticDescriptor.value = brandWrapOp(
        staticDescriptor.value,
        name,
        meta.staticMethodLengths[name],
        null
      );
      staticDescriptor.enumerable = true;
      Object.defineProperty(C, name, staticDescriptor);
      redefine(staticDescriptor.value, "length", {
        value: meta.staticMethodLengths[name],
        writable: false,
        enumerable: false,
        configurable: true
      });
    }
  }
  if (meta.methodLengths) {
    var methodNames = Object.keys(meta.methodLengths);
    for (var m = 0; m < methodNames.length; m++) {
      var methodName = methodNames[m];
      var methodDescriptor = Object.getOwnPropertyDescriptor(proto, methodName);
      if (methodDescriptor && typeof methodDescriptor.value === "function") {
        redefine(methodDescriptor.value, "length", {
          value: meta.methodLengths[methodName],
          writable: false,
          enumerable: false,
          configurable: true
        });
      }
    }
  }
}

var IDL = [
  ["CSSStyleValue", null, false, 0, { toString: 0 }, { parse: 2, parseAll: 2 }, null],
  ["StylePropertyMapReadOnly", null, false, 0, { entries: 0, keys: 0, values: 0, forEach: 1, get: 1, getAll: 1, has: 1 }, {}, "pair"],
  ["StylePropertyMap", "StylePropertyMapReadOnly", false, 0, { set: 1, append: 1, delete: 1, clear: 0 }, {}, null],
  ["CSSUnparsedValue", "CSSStyleValue", true, 1, { entries: 0, keys: 0, values: 0, forEach: 1 }, {}, "value"],
  ["CSSVariableReferenceValue", null, true, 1, {}, {}, null],
  ["CSSKeywordValue", "CSSStyleValue", true, 1, {}, {}, null],
  ["CSSNumericValue", "CSSStyleValue", false, 0, { add: 0, sub: 0, mul: 0, div: 0, min: 0, max: 0, equals: 0, to: 1, toSum: 0, type: 0 }, { parse: 1 }, null],
  ["CSSUnitValue", "CSSNumericValue", true, 2, {}, {}, null],
  ["CSSMathValue", "CSSNumericValue", false, 0, {}, {}, null],
  ["CSSMathSum", "CSSMathValue", true, 0, {}, {}, null],
  ["CSSMathProduct", "CSSMathValue", true, 0, {}, {}, null],
  ["CSSMathNegate", "CSSMathValue", true, 1, {}, {}, null],
  ["CSSMathInvert", "CSSMathValue", true, 1, {}, {}, null],
  ["CSSMathMin", "CSSMathValue", true, 0, {}, {}, null],
  ["CSSMathMax", "CSSMathValue", true, 0, {}, {}, null],
  ["CSSMathClamp", "CSSMathValue", true, 3, {}, {}, null],
  ["CSSNumericArray", null, false, 0, { entries: 0, keys: 0, values: 0, forEach: 1 }, {}, "value"],
  ["CSSTransformValue", "CSSStyleValue", true, 1, { entries: 0, keys: 0, values: 0, forEach: 1, toMatrix: 0 }, {}, "value"],
  ["CSSTransformComponent", null, false, 0, { toString: 0, toMatrix: 0 }, {}, null],
  ["CSSTranslate", "CSSTransformComponent", true, 2, {}, {}, null],
  ["CSSRotate", "CSSTransformComponent", true, 1, {}, {}, null],
  ["CSSScale", "CSSTransformComponent", true, 2, {}, {}, null],
  ["CSSSkew", "CSSTransformComponent", true, 2, {}, {}, null],
  ["CSSSkewX", "CSSTransformComponent", true, 1, {}, {}, null],
  ["CSSSkewY", "CSSTransformComponent", true, 1, {}, {}, null],
  ["CSSPerspective", "CSSTransformComponent", true, 1, {}, {}, null],
  ["CSSMatrixComponent", "CSSTransformComponent", true, 1, {}, {}, null],
  ["CSSImageValue", "CSSStyleValue", false, 0, {}, {}, null],
  ["CSSColorValue", "CSSStyleValue", false, 0, {}, { parse: 1 }, null],
  ["CSSRGB", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSHSL", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSHWB", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSLab", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSLCH", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSOKLab", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSOKLCH", "CSSColorValue", true, 3, {}, {}, null],
  ["CSSColor", "CSSColorValue", true, 2, {}, {}, null]
];

var GLOBALS = {
  CSSStyleValue: CSSStyleValue,
  CSSImageValue: CSSImageValue,
  CSSKeywordValue: CSSKeywordValue,
  CSSNumericValue: CSSNumericValue,
  CSSUnitValue: CSSUnitValue,
  CSSMathValue: CSSMathValue,
  CSSMathSum: CSSMathSum,
  CSSMathProduct: CSSMathProduct,
  CSSMathNegate: CSSMathNegate,
  CSSMathInvert: CSSMathInvert,
  CSSMathMin: CSSMathMin,
  CSSMathMax: CSSMathMax,
  CSSMathClamp: CSSMathClamp,
  CSSNumericArray: CSSNumericArray,
  CSSColorValue: CSSColorValue,
  CSSRGB: CSSRGB,
  CSSHSL: CSSHSL,
  CSSHWB: CSSHWB,
  CSSLab: CSSLab,
  CSSLCH: CSSLCH,
  CSSOKLab: CSSOKLab,
  CSSOKLCH: CSSOKLCH,
  CSSColor: CSSColor,
  CSSUnparsedValue: CSSUnparsedValue,
  CSSVariableReferenceValue: CSSVariableReferenceValue,
  StylePropertyMapReadOnly: StylePropertyMapReadOnly,
  StylePropertyMap: StylePropertyMap,
  CSSTransformValue: CSSTransformValue,
  CSSTransformComponent: CSSTransformComponent,
  CSSTranslate: CSSTranslate,
  CSSRotate: CSSRotate,
  CSSScale: CSSScale,
  CSSSkew: CSSSkew,
  CSSSkewX: CSSSkewX,
  CSSSkewY: CSSSkewY,
  CSSPerspective: CSSPerspective,
  CSSMatrixComponent: CSSMatrixComponent
};

var BY_NAME = {};
for (var bi = 0; bi < IDL.length; bi++) {
  var entry = IDL[bi];
  BY_NAME[entry[0]] = {
    name: entry[0],
    parentName: entry[1],
    constructible: entry[2],
    length: entry[3],
    methodLengths: entry[4],
    staticMethodLengths: entry[5],
    iterable: entry[6]
  };
}
var finalized = {};
for (var fi = 0; fi < IDL.length; fi++) {
  var implMeta = BY_NAME[IDL[fi][0]];
  finalized[implMeta.name] = generatedInterfaceObject(GLOBALS[implMeta.name], implMeta.constructible);
}
for (var fj = 0; fj < IDL.length; fj++) {
  var fmeta = BY_NAME[IDL[fj][0]];
  var C = finalized[fmeta.name];
  var parent = fmeta.parentName ? finalized[fmeta.parentName] : undefined;
  finalizeInterface(C, {
    name: fmeta.name,
    length: fmeta.length,
    parent: parent,
    methodLengths: fmeta.methodLengths,
    staticMethodLengths: fmeta.staticMethodLengths
  });
}
for (var fk = 0; fk < IDL.length; fk++) {
  var cmeta = BY_NAME[IDL[fk][0]];
  var ctor = finalized[cmeta.name];
  var parentMeta = cmeta.parentName ? BY_NAME[cmeta.parentName] : undefined;
  while (parentMeta) {
    var parentInterface = finalized[parentMeta.name];
    var parentStaticNames = Object.keys(parentMeta.staticMethodLengths);
    for (var pi = 0; pi < parentStaticNames.length; pi++) {
      var staticName = parentStaticNames[pi];
      if (Object.prototype.hasOwnProperty.call(ctor, staticName)) continue;
      var parentDescriptor = Object.getOwnPropertyDescriptor(parentInterface, staticName);
      if (parentDescriptor) Object.defineProperty(ctor, staticName, parentDescriptor);
    }
    parentMeta = parentMeta.parentName ? BY_NAME[parentMeta.parentName] : undefined;
  }
  if (cmeta.iterable === "pair") {
    Object.defineProperty(ctor.prototype, Symbol.iterator, {
      value: ctor.prototype.entries,
      writable: true,
      enumerable: false,
      configurable: true
    });
  } else if (cmeta.iterable === "value") {
    var iterableNames = ["entries", "keys", "values", "forEach"];
    for (var ii = 0; ii < iterableNames.length; ii++) {
      Object.defineProperty(ctor.prototype, iterableNames[ii], {
        value: Array.prototype[iterableNames[ii]],
        writable: true,
        enumerable: true,
        configurable: true
      });
    }
    Object.defineProperty(ctor.prototype, Symbol.iterator, {
      value: Array.prototype[Symbol.iterator],
      writable: true,
      enumerable: false,
      configurable: true
    });
  }
}

function installGlobal(name, value) {
  Object.defineProperty(g, name, {
    value: value,
    writable: true,
    enumerable: false,
    configurable: true
  });
}
for (var gi = 0; gi < IDL.length; gi++) {
  var globalName = IDL[gi][0];
  installGlobal(globalName, finalized[globalName]);
}
installGlobal("DOMMatrixReadOnly", DOMMatrixReadOnly);
installGlobal("DOMMatrix", DOMMatrix);
installGlobal("DOMPointReadOnly", DOMPointReadOnly);
installGlobal("DOMPoint", DOMPoint);
installGlobal("SVGMatrix", DOMMatrix);
installGlobal("WebKitCSSMatrix", DOMMatrix);
installGlobal("SVGPoint", DOMPoint);

var attributeStyleMaps = slotMap("__ks_attributeStyleMaps");
var computedStyleMaps = slotMap("__ks_computedStyleMaps");
var ruleStyleMaps = slotMap("__ks_ruleStyleMaps");
var elementProto = g.Element && g.Element.prototype;
if (elementProto) {
  Object.defineProperty(elementProto, "attributeStyleMap", {
    get: function () {
      if (!(this != null && isProtoOf.call(elementProto, this))) {
        throw new TypeError("Illegal invocation");
      }
      var self = this;
      var map = attributeStyleMaps.get(self);
      if (!map) {
        map = new StylePropertyMap(function () { return self.style; });
        attributeStyleMaps.set(self, map);
      }
      return map;
    },
    enumerable: true,
    configurable: true
  });
  Object.defineProperty(elementProto, "computedStyleMap", {
    value: function computedStyleMap() {
      if (!(this != null && isProtoOf.call(elementProto, this))) {
        throw new TypeError("Illegal invocation");
      }
      var self = this;
      var map = computedStyleMaps.get(self);
      if (!map) {
        map = makeComputedStyleMap(
          self,
          function (element) { return g.getComputedStyle(element); },
          self.attributeStyleMap
        );
        computedStyleMaps.set(self, map);
      }
      return map;
    },
    writable: true,
    enumerable: true,
    configurable: true
  });
}
var styleRuleProto = g.CSSStyleRule && g.CSSStyleRule.prototype;
if (styleRuleProto) {
  Object.defineProperty(styleRuleProto, "styleMap", {
    get: function () {
      if (!(this != null && isProtoOf.call(styleRuleProto, this))) {
        throw new TypeError("Illegal invocation");
      }
      var self = this;
      var map = ruleStyleMaps.get(self);
      if (!map) {
        map = new StylePropertyMap(function () { return self.style; });
        ruleStyleMaps.set(self, map);
      }
      return map;
    },
    enumerable: true,
    configurable: true
  });
}

var cssNamespace = g.CSS;
if (cssNamespace) {
  var factoryUnits = [
    "number", "percent", "px", "cm", "mm", "Q", "in", "pt", "pc", "em", "ex", "ch", "cap",
    "ic", "rem", "lh", "rlh", "rcap", "rch", "rex", "ric", "vw", "vh", "vi", "vb", "vmin",
    "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax", "lvw", "lvh", "lvi", "lvb",
    "lvmin", "lvmax", "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax", "cqw", "cqh", "cqi",
    "cqb", "cqmin", "cqmax", "deg", "grad", "rad", "turn", "s", "ms", "Hz", "kHz", "dpi",
    "dpcm", "dppx", "fr"
  ];
  for (var ui = 0; ui < factoryUnits.length; ui++) {
    (function (unit) {
      var factory = function (value) {
        return new CSSUnitValue(value, unit);
      };
      Object.defineProperty(factory, "name", { value: unit, configurable: true });
      Object.defineProperty(cssNamespace, unit, {
        value: factory,
        writable: true,
        enumerable: true,
        configurable: true
      });
    })(factoryUnits[ui]);
  }
}
})"##;
