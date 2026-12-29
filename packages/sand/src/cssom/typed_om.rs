// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed OM reification of CSS property and numeric values.

use crate::cascade::apply::longhand_accepts;
use crate::cascade::rule_index::contains_substitution;
use crate::computed::shapes::{split_tokens, Sep};
use crate::cssom::specified_text::specified_text;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{declaration_value, Component, ComponentKind, Input};
use crate::properties::{lookup_property, parse_css_wide, property_meta, PropertyId, ValueGrammar};
use crate::syntax::tokenizer::unescape_css;
use crate::values::calc::{eval_angle, eval_time, parse_length_or_pct_tree, EvalContext};

#[derive(Clone, Debug, PartialEq)]
pub struct TypedStyleValueList(pub Vec<TypedValue>);
#[derive(Clone, Debug, PartialEq)]
pub enum TypedValue {
    Unit(f32, String),
    Sum(Vec<TypedValue>),
    Product(Vec<TypedValue>),
    Negate(Box<TypedValue>),
    Invert(Box<TypedValue>),
    Min(Vec<TypedValue>),
    Max(Vec<TypedValue>),
    Clamp(Box<TypedValue>, Box<TypedValue>, Box<TypedValue>),
    Keyword(String),
    Unparsed(Vec<UnparsedSegment>),
    Transform(Vec<TransformComponent>),
    Generic(String),
}
#[derive(Clone, Debug, PartialEq)]
pub enum UnparsedSegment {
    String(String),
    Variable(String, Option<Vec<UnparsedSegment>>),
}
#[derive(Clone, Debug, PartialEq)]
pub struct TransformComponent(pub String, pub String);
pub fn parse_typed_style_value(
    property: &str,
    css_text: &str,
    limits: &StyleLimits,
) -> Option<TypedStyleValueList> {
    let property = lookup_property(property)?;
    let raw = declaration_value(css_text, limits)?;
    let text = raw.trim_ascii();
    (!text.is_empty() && longhand_accepts(property, text, limits)).then_some(())?;
    let generic = || TypedValue::Generic(specified_text(property, text, limits));
    let values = if contains_substitution(text) {
        vec![TypedValue::Unparsed(unparsed_segments(text, limits))]
    } else if property == PropertyId::Transform {
        vec![reify_transform(text, limits).map_or_else(|| generic(), TypedValue::Transform)]
    } else if single_ident(text, limits)
        && (parse_css_wide(text).is_some()
            || !matches!(
                property_meta(property).grammar,
                ValueGrammar::Color | ValueGrammar::Raw | ValueGrammar::FontFamily
            ))
    {
        vec![TypedValue::Keyword(specified_text(property, text, limits))]
    } else {
        split_tokens(text, Sep::Comma, limits, true)
            .and_then(|parts| {
                parts
                    .iter()
                    .map(|p| parse_typed_numeric_value(p.trim_ascii(), limits))
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|values| !values.is_empty())
            .unwrap_or_else(|| vec![generic()])
    };
    Some(TypedStyleValueList(values))
}
pub fn parse_typed_numeric_value(css_text: &str, limits: &StyleLimits) -> Option<TypedValue> {
    let text = css_text.trim_ascii();
    let mut parser = MathParser(Input::new(text, limits)?, limits);
    if parser.0.peek()?.kind() == ComponentKind::Function {
        return parse_typed_math_function(text, limits);
    }
    let value = parser.factor()?;
    parser.0.is_empty().then_some(())?;
    numeric_dim(&value)?;
    Some(value)
}
pub fn parse_typed_math_function(css_text: &str, limits: &StyleLimits) -> Option<TypedValue> {
    let text = css_text.trim_ascii();
    let mut parser = MathParser(Input::new(text, limits)?, limits);
    (parser.0.peek()?.kind() == ComponentKind::Function).then_some(())?;
    let value = parser.factor()?;
    parser.0.is_empty().then_some(())?;
    let simplified = simplify(value);
    numeric_dim(&simplified)?;
    Some(match simplified {
        value @ TypedValue::Unit(..) => TypedValue::Sum(vec![value]),
        other => other,
    })
}
fn one_or(mut items: Vec<TypedValue>, make: fn(Vec<TypedValue>) -> TypedValue) -> TypedValue {
    if items.len() == 1 {
        items.remove(0)
    } else {
        make(items)
    }
}
fn single_ident(text: &str, limits: &StyleLimits) -> bool {
    Input::new(text, limits).is_some_and(|mut input| {
        input
            .next_component()
            .is_some_and(|c| c.kind() == ComponentKind::Ident)
            && input.is_empty()
    })
}
fn unparsed_segments(text: &str, limits: &StyleLimits) -> Vec<UnparsedSegment> {
    let Some(mut input) = Input::new(text, limits) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while let Some(c) = input.next_component() {
        let is_var = c.kind() == ComponentKind::Function
            && unescape_css(c.name()).eq_ignore_ascii_case("var");
        if !is_var {
            out.push(UnparsedSegment::String(c.text().to_owned()));
            continue;
        }
        let (name, rest) = c
            .inner()
            .split_once(',')
            .map_or((c.inner(), None), |(n, r)| (n, Some(r)));
        let fallback = rest.map(|r| unparsed_segments(r.trim_ascii(), limits));
        let name = unescape_css(name.trim_ascii()).into_owned();
        out.push(UnparsedSegment::Variable(name, fallback));
    }
    out
}
fn reify_transform(text: &str, limits: &StyleLimits) -> Option<Vec<TransformComponent>> {
    let mut input = Input::new(text, limits)?;
    let mut out = Vec::new();
    while let Some(c) = input.next_component() {
        let name = unescape_css(c.name()).to_ascii_lowercase();
        out.push(TransformComponent(name, c.inner().to_owned()));
    }
    Some(out)
}
fn unit(value: f32, unit: &str) -> TypedValue {
    TypedValue::Unit(value, unit.into())
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dim {
    Number,
    Length,
    Percent,
    Angle,
    Time,
}
fn unit_dim(unit: &str) -> Option<Dim> {
    let (eval, limits) = (EvalContext::default(), StyleLimits::default());
    let probe = format!("1{unit}");
    match unit {
        "number" => Some(Dim::Number),
        "%" => Some(Dim::Percent),
        _ if parse_length_or_pct_tree(&probe, &eval, &limits).is_some() => Some(Dim::Length),
        _ if eval_angle(&probe, &eval, &limits).is_some() => Some(Dim::Angle),
        _ if eval_time(&probe, &eval, &limits).is_some() => Some(Dim::Time),
        _ => None,
    }
}
fn add_dim(a: Dim, b: Dim) -> Option<Dim> {
    match (a, b) {
        (a, b) if a == b => Some(a),
        (Dim::Length, Dim::Percent) | (Dim::Percent, Dim::Length) => Some(Dim::Length),
        _ => None,
    }
}
fn mul_dim(a: Dim, b: Dim) -> Option<Dim> {
    match (a, b) {
        (Dim::Number, value) | (value, Dim::Number) => Some(value),
        _ => None,
    }
}
fn numeric_dim(value: &TypedValue) -> Option<Dim> {
    match value {
        TypedValue::Unit(_, unit) => unit_dim(unit),
        TypedValue::Sum(items) | TypedValue::Min(items) | TypedValue::Max(items) => {
            let (first, rest) = items.split_first()?;
            rest.iter()
                .try_fold(numeric_dim(first)?, |a, v| add_dim(a, numeric_dim(v)?))
        }
        TypedValue::Product(items) => {
            let (first, rest) = items.split_first()?;
            rest.iter()
                .try_fold(numeric_dim(first)?, |a, v| mul_dim(a, numeric_dim(v)?))
        }
        TypedValue::Negate(inner) => numeric_dim(inner),
        TypedValue::Invert(inner) => {
            matches!(numeric_dim(inner)?, Dim::Number).then_some(Dim::Number)
        }
        TypedValue::Clamp(a, b, c) => {
            add_dim(add_dim(numeric_dim(a)?, numeric_dim(b)?)?, numeric_dim(c)?)
        }
        _ => None,
    }
}
struct MathParser<'a>(Input<'a>, &'a StyleLimits);
impl<'a> MathParser<'a> {
    fn sum(&mut self) -> Option<TypedValue> {
        let mut items = vec![self.product()?];
        while let Some(kind) = self.0.peek().map(Component::kind) {
            let minus = kind == ComponentKind::Delim('-');
            if !minus && kind != ComponentKind::Delim('+') {
                break;
            }
            self.0.next_component();
            let rhs = self.product()?;
            items.push(if minus {
                TypedValue::Negate(Box::new(rhs))
            } else {
                rhs
            });
        }
        let value = one_or(items, TypedValue::Sum);
        numeric_dim(&value)?;
        Some(value)
    }
    fn product(&mut self) -> Option<TypedValue> {
        let mut items = vec![self.factor()?];
        while let Some(kind) = self.0.peek().map(Component::kind) {
            let divide = kind == ComponentKind::Delim('/');
            if !divide && kind != ComponentKind::Delim('*') {
                break;
            }
            self.0.next_component();
            let rhs = self.factor()?;
            items.push(if divide {
                TypedValue::Invert(Box::new(rhs))
            } else {
                rhs
            });
        }
        let value = one_or(items, TypedValue::Product);
        numeric_dim(&value)?;
        Some(value)
    }
    fn factor(&mut self) -> Option<TypedValue> {
        let component = self.0.peek()?;
        self.0.next_component()?;
        match component.kind() {
            ComponentKind::Number => Some(unit(component.number(), "number")),
            ComponentKind::Percentage => Some(unit(component.number(), "%")),
            ComponentKind::Dimension => {
                let name = unescape_css(component.unit()).to_ascii_lowercase();
                (name != "number" && unit_dim(&name).is_some())
                    .then(|| unit(component.number(), &name))
            }
            ComponentKind::Block if component.text().starts_with('(') => {
                let mut inner = MathParser(self.0.enter(component)?, self.1);
                let value = inner.sum()?;
                inner.0.is_empty().then_some(value)
            }
            ComponentKind::Function => self.function(component),
            _ => None,
        }
    }
    fn function(&mut self, component: Component<'a>) -> Option<TypedValue> {
        let name = unescape_css(component.name()).to_ascii_lowercase();
        let mut parser = MathParser(self.0.enter(component)?, self.1);
        let value = match name.as_str() {
            "calc" => parser.sum()?,
            "min" | "max" => {
                let items = parser.arguments()?;
                let value = if name == "min" {
                    TypedValue::Min(items)
                } else {
                    TypedValue::Max(items)
                };
                numeric_dim(&value)?;
                value
            }
            "clamp" => {
                let [a, b, c]: [TypedValue; 3] = parser.arguments()?.try_into().ok()?;
                let value = TypedValue::Clamp(Box::new(a), Box::new(b), Box::new(c));
                numeric_dim(&value)?;
                value
            }
            _ => return None,
        };
        parser.0.is_empty().then_some(value)
    }
    fn arguments(&mut self) -> Option<Vec<TypedValue>> {
        let mut items = vec![self.sum()?];
        while self
            .0
            .peek()
            .is_some_and(|c| c.kind() == ComponentKind::Delim(','))
        {
            self.0.next_component();
            items.push(self.sum()?);
        }
        Some(items)
    }
}
fn simplify(value: TypedValue) -> TypedValue {
    match value {
        TypedValue::Sum(items) => simplify_sum(items),
        TypedValue::Product(items) => simplify_product(items),
        other => other,
    }
}
fn simplify_sum(items: Vec<TypedValue>) -> TypedValue {
    let mut out: Vec<TypedValue> = Vec::new();
    for item in items {
        let item = simplify(item);
        if let TypedValue::Unit(value, unit) = &item {
            let found = out.iter_mut().find_map(|stored| match stored {
                TypedValue::Unit(prev, prev_unit) if *prev_unit == *unit => Some(prev),
                _ => None,
            });
            if let Some(prev) = found {
                *prev += *value;
                continue;
            }
        }
        out.push(item);
    }
    one_or(out, TypedValue::Sum)
}
fn simplify_product(items: Vec<TypedValue>) -> TypedValue {
    let (mut scalar, mut rest) = (1.0f32, Vec::new());
    for item in items {
        match simplify(item) {
            TypedValue::Unit(value, unit) if unit == "number" => scalar *= value,
            other => rest.push(other),
        }
    }
    match rest.as_slice() {
        [] => unit(scalar, "number"),
        [TypedValue::Unit(value, unit)] => TypedValue::Unit(value * scalar, unit.clone()),
        _ => {
            let mut out = Vec::with_capacity(rest.len() + 1);
            if scalar != 1.0 {
                out.push(unit(scalar, "number"));
            }
            out.extend(rest);
            TypedValue::Product(out)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn limits() -> StyleLimits {
        StyleLimits::default()
    }
    fn style(property: &str, css: &str) -> TypedStyleValueList {
        parse_typed_style_value(property, css, &limits()).unwrap()
    }
    fn numeric(css: &str) -> TypedValue {
        parse_typed_numeric_value(css, &limits()).unwrap()
    }
    fn unit(value: f32, unit: &str) -> TypedValue {
        TypedValue::Unit(value, unit.to_string())
    }
    #[test]
    fn reifies_keyword_unit_and_math_values() {
        assert_eq!(
            style("display", "block").0,
            vec![TypedValue::Keyword("block".into())]
        );
        assert_eq!(style("margin-left", "12px").0, vec![unit(12.0, "px")]);
        let sum = style("width", "calc(10px + 2em)");
        let TypedValue::Sum(values) = &sum.0[0] else {
            panic!("expected sum")
        };
        assert!(values.contains(&unit(10.0, "px")));
        assert!(values.contains(&unit(2.0, "em")));
        assert!(matches!(
            &style("width", "min(10px, 20%)").0[0],
            TypedValue::Min(_)
        ));
        assert!(matches!(
            &style("width", "max(10px, 20%)").0[0],
            TypedValue::Max(_)
        ));
        assert!(matches!(
            &style("width", "clamp(10px, 20%, 30px)").0[0],
            TypedValue::Clamp(..)
        ));
    }
    #[test]
    fn reifies_unparsed_and_transform_values() {
        let unparsed = style("width", "var(--base, 10px)");
        let TypedValue::Unparsed(segments) = &unparsed.0[0] else {
            panic!("expected unparsed")
        };
        assert!(matches!(&segments[0], UnparsedSegment::Variable(name, _) if name == "--base"));
        let transform = style("transform", "translate(10px, 20%) rotate(30deg)");
        let TypedValue::Transform(components) = &transform.0[0] else {
            panic!("expected transform")
        };
        assert_eq!(components[0].0, "translate");
        assert_eq!(components[1].0, "rotate");
    }
    #[test]
    fn uses_generic_fallback_and_rejects_invalid_input() {
        assert_eq!(
            style("color", "rgb(1 2 3)").0,
            vec![TypedValue::Generic("rgb(1, 2, 3)".into())]
        );
        assert!(parse_typed_style_value("not-a-property", "1px", &limits()).is_none());
        assert!(parse_typed_style_value("width", "not-a-width", &limits()).is_none());
        assert!(parse_typed_style_value("width", "1px !important", &limits()).is_none());
    }
    #[test]
    fn parses_standalone_typed_numeric_values() {
        assert_eq!(numeric("12px"), unit(12.0, "px"));
        assert!(matches!(numeric("calc(10px + 2em)"), TypedValue::Sum(_)));
        let TypedValue::Sum(product) = numeric("calc(10px * 2)") else {
            panic!("expected sum")
        };
        assert_eq!(product[0], unit(20.0, "px"));
        assert!(matches!(numeric("min(10px, 20%)"), TypedValue::Min(_)));
        assert!(matches!(numeric("max(10px, 20%)"), TypedValue::Max(_)));
        assert!(matches!(
            numeric("clamp(10px, 20%, 30px)"),
            TypedValue::Clamp(..)
        ));
        assert!(parse_typed_numeric_value("red", &limits()).is_none());
        assert!(parse_typed_numeric_value("12px trailing", &limits()).is_none());
    }
    #[test]
    fn parses_typed_numeric_math_functions_of_any_type() {
        let TypedValue::Sum(number) = numeric("calc(1 + 4)") else {
            panic!("expected sum")
        };
        assert_eq!(number[0], unit(5.0, "number"));
        assert!(matches!(
            numeric("calc(2 * min(10px, 20%))"),
            TypedValue::Product(_)
        ));
        assert!(parse_typed_numeric_value("calc(calc(1px * 2s) + 3%)", &limits()).is_none());
        assert!(parse_typed_numeric_value("calc(sign(10em - 10rem))", &limits()).is_none());
        assert!(parse_typed_numeric_value("calc(1 / sign(10em - 10rem))", &limits()).is_none());
    }
}
