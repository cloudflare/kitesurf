// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand versions of the CSSOM helpers: typed OM, `@counter-style`, `@page` and exports.

use std::borrow::Cow;

use sand::at_rules::counter_style;
use sand::at_rules::descriptors::{DescriptorBlock, DescriptorKind};
use sand::at_rules::page::PageSelectorList;
use sand::cssom::declaration_block::DeclarationBlock;
use sand::cssom::rule_list::{AtRuleKind, CssRule, RuleBlock, RuleList};
use sand::cssom::typed_om::{self, TypedValue, UnparsedSegment};
use sand::limits::StyleLimits;
use sand::properties::{lookup_property, lookup_shorthand};
use sand::selectors::parse_selector_list;
use sand::selectors::serialize::serialize_selector_list;
use serde::Serialize;

#[derive(Serialize)]
pub struct TypedStyleValueListDto {
    values: Vec<TypedStyleValueDto>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TypedStyleValueDto {
    Keyword {
        value: String,
    },
    Unit {
        value: f32,
        unit: String,
    },
    Sum {
        values: Vec<TypedStyleValueDto>,
    },
    Product {
        values: Vec<TypedStyleValueDto>,
    },
    Negate {
        value: Box<TypedStyleValueDto>,
    },
    Invert {
        value: Box<TypedStyleValueDto>,
    },
    Min {
        values: Vec<TypedStyleValueDto>,
    },
    Max {
        values: Vec<TypedStyleValueDto>,
    },
    Clamp {
        lower: Box<TypedStyleValueDto>,
        value: Box<TypedStyleValueDto>,
        upper: Box<TypedStyleValueDto>,
    },
    Unparsed {
        segments: Vec<UnparsedSegmentDto>,
    },
    Generic {
        css_text: String,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum UnparsedSegmentDto {
    String {
        value: String,
    },
    Variable {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fallback: Option<Vec<UnparsedSegmentDto>>,
    },
}

fn numeric_values(values: &[TypedValue]) -> Vec<TypedStyleValueDto> {
    values.iter().map(typed_value_to_dto).collect()
}

fn typed_value_to_dto(value: &TypedValue) -> TypedStyleValueDto {
    match value {
        TypedValue::Keyword(value) => TypedStyleValueDto::Keyword {
            value: value.clone(),
        },
        TypedValue::Unit(value, unit) => TypedStyleValueDto::Unit {
            value: *value,
            unit: unit.clone(),
        },
        TypedValue::Sum(values) => TypedStyleValueDto::Sum {
            values: numeric_values(values),
        },
        TypedValue::Product(values) => TypedStyleValueDto::Product {
            values: numeric_values(values),
        },
        TypedValue::Negate(value) => TypedStyleValueDto::Negate {
            value: Box::new(typed_value_to_dto(value)),
        },
        TypedValue::Invert(value) => TypedStyleValueDto::Invert {
            value: Box::new(typed_value_to_dto(value)),
        },
        TypedValue::Min(values) => TypedStyleValueDto::Min {
            values: numeric_values(values),
        },
        TypedValue::Max(values) => TypedStyleValueDto::Max {
            values: numeric_values(values),
        },
        TypedValue::Clamp(lower, value, upper) => TypedStyleValueDto::Clamp {
            lower: Box::new(typed_value_to_dto(lower)),
            value: Box::new(typed_value_to_dto(value)),
            upper: Box::new(typed_value_to_dto(upper)),
        },
        TypedValue::Unparsed(segments) => TypedStyleValueDto::Unparsed {
            segments: segments.iter().map(unparsed_segment_to_dto).collect(),
        },
        TypedValue::Transform(components) => TypedStyleValueDto::Generic {
            css_text: components
                .iter()
                .map(|component| format!("{}({})", component.0, component.1))
                .collect::<Vec<_>>()
                .join(" "),
        },
        TypedValue::Generic(css_text) => TypedStyleValueDto::Generic {
            css_text: css_text.clone(),
        },
    }
}

fn unparsed_segment_to_dto(segment: &UnparsedSegment) -> UnparsedSegmentDto {
    match segment {
        UnparsedSegment::String(value) => UnparsedSegmentDto::String {
            value: value.clone(),
        },
        UnparsedSegment::Variable(name, fallback) => UnparsedSegmentDto::Variable {
            name: name.clone(),
            fallback: fallback
                .as_ref()
                .map(|segments| segments.iter().map(unparsed_segment_to_dto).collect()),
        },
    }
}

pub fn parse_typed_style_value(
    property: &str,
    css_text: &str,
) -> Result<TypedStyleValueListDto, String> {
    let list = typed_om::parse_typed_style_value(property, css_text, &StyleLimits::default())
        .ok_or_else(|| "invalid CSS property value".to_string())?;
    Ok(TypedStyleValueListDto {
        values: list.0.iter().map(typed_value_to_dto).collect(),
    })
}

pub fn parse_typed_numeric_value(css_text: &str) -> Result<TypedStyleValueDto, String> {
    let value = typed_om::parse_typed_numeric_value(css_text, &StyleLimits::default())
        .ok_or_else(|| "invalid CSS numeric value".to_string())?;
    Ok(typed_value_to_dto(&value))
}

#[derive(Serialize)]
pub struct CounterStyleDescriptorDto {
    name: String,
    value: String,
}

#[derive(Serialize)]
pub struct CounterStyleRuleDto {
    name: String,
    descriptors: Vec<CounterStyleDescriptorDto>,
}

fn counter_style_dto(name: &str, block: &DescriptorBlock) -> CounterStyleRuleDto {
    let descriptors = (0..block.len())
        .filter_map(|index| {
            let name = block.item(index)?;
            let value = block.value(name).unwrap_or_default().to_owned();
            Some(CounterStyleDescriptorDto {
                name: name.to_owned(),
                value,
            })
        })
        .collect();
    CounterStyleRuleDto {
        name: name.to_owned(),
        descriptors,
    }
}

pub fn counter_style_rule(
    css: &str,
    field: &str,
    value: &str,
) -> Result<CounterStyleRuleDto, String> {
    let limits = StyleLimits::default();
    let list = RuleList::parse(css, &limits);
    let Some(CssRule::At {
        kind: AtRuleKind::CounterStyle,
        prelude,
        block: RuleBlock::Text(body),
    }) = list.get(0)
    else {
        return Err("invalid @counter-style rule".to_string());
    };
    let name = counter_style::parse_name(prelude)
        .ok_or_else(|| "invalid @counter-style rule".to_string())?;
    let mut block = DescriptorBlock::parse(DescriptorKind::CounterStyle, body);
    if field.is_empty() {
        return Ok(counter_style_dto(&name, &block));
    }
    if field == "name" {
        let name = counter_style::parse_name(value)
            .ok_or_else(|| "invalid counter style name".to_string())?;
        return Ok(counter_style_dto(&name, &block));
    }
    let descriptor = counter_style::descriptor_name(field)
        .filter(|canonical| *canonical == field)
        .ok_or_else(|| "unknown counter style descriptor".to_string())?;
    if !block.set(descriptor, value) {
        return Err("invalid counter style descriptor".to_string());
    }
    Ok(counter_style_dto(&name, &block))
}

pub fn ks_canonicalize_page_selectors(prelude: &str) -> Option<String> {
    let list = PageSelectorList::parse(prelude)?;
    if list
        .selectors
        .iter()
        .any(|s| s.name.as_deref().is_some_and(|n| n.starts_with("--")))
    {
        return None;
    }
    Some(list.css_text())
}

pub fn ks_get_property_value(css: &str, property: &str) -> String {
    if lookup_property(property).is_none() && lookup_shorthand(property).is_none() {
        return String::new();
    }
    let block = DeclarationBlock::parse(css, &StyleLimits::default());
    block
        .value(property)
        .map(Cow::into_owned)
        .unwrap_or_default()
}

#[derive(Serialize)]
pub struct CdpInlineProp {
    name: String,
    value: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    important: bool,
}

#[derive(Serialize)]
pub struct CdpParsedRule {
    selector_text: String,
    selector_specificities: Vec<u32>,
    declarations: Vec<CdpInlineProp>,
    source_line: u32,
    source_column: u32,
}

#[derive(Default, Serialize)]
pub struct CdpParsedSheet {
    rules: Vec<CdpParsedRule>,
}

pub fn ks_parse_stylesheet_structured(css: &str) -> CdpParsedSheet {
    let list = RuleList::parse(css, &StyleLimits::default());
    let mut rules = Vec::new();
    for index in 0..list.len() {
        let Some(CssRule::Style {
            selector,
            declarations,
            source_line,
            source_column,
            ..
        }) = list.get(index)
        else {
            continue;
        };
        let Ok(parsed) = parse_selector_list(selector, &StyleLimits::default()) else {
            continue;
        };
        let block = DeclarationBlock::parse(declarations, &StyleLimits::default());
        let declarations = (0..block.len())
            .filter_map(|at| {
                let name = block.item(at)?;
                let value = block.value(name)?.into_owned();
                Some(CdpInlineProp {
                    name: name.to_owned(),
                    value,
                    important: block.is_important(name),
                })
            })
            .collect();
        let specificities = parsed
            .selectors
            .iter()
            .map(|selector| selector.specificity.0)
            .collect();
        rules.push(CdpParsedRule {
            selector_text: serialize_selector_list(selector),
            selector_specificities: specificities,
            declarations,
            source_line: *source_line,
            source_column: *source_column,
        });
    }
    CdpParsedSheet { rules }
}

#[cfg(test)]
mod tests;
