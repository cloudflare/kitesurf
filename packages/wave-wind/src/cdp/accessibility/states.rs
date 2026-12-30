// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ARIA state and property computation.

use wave_dom::NodeId;

use crate::traits::{WaveElement, WaveNode};

use super::super::json::{Json, json_obj};
use super::roles::{input_type, takes_disabled};
use super::{Builder, Inherited, attr, parse_number, tag_of};

impl Builder<'_> {
    pub(super) fn value(&self, node: NodeId, tag: &str) -> Option<Json> {
        if tag == "input" {
            let kind = input_type(self.page, node);
            if matches!(kind.as_str(), "range" | "number") {
                let raw = attr(self.page, node, "value").filter(|value| !value.is_empty());
                if let Some(raw) = raw
                    && let Some(number) = parse_number(&raw)
                {
                    return Some(number_value("number", number));
                }
            } else {
                let live = self.page.input_value(node);
                if !live.is_empty() && !matches!(kind.as_str(), "checkbox" | "radio") {
                    return Some(string_value("string", live));
                }
                if let Some(value) = attr(self.page, node, "value") {
                    return Some(string_value("string", value));
                }
            }
        }
        if tag == "textarea" {
            let live = self.page.input_value(node);
            if !live.is_empty() {
                return Some(string_value("string", live));
            }
            let text = self.text_from_subtree(node, None);
            if !text.is_empty() {
                return Some(string_value("string", text));
            }
        }
        if tag == "select"
            && let Some(label) = self.selected_option_label(node)
        {
            return Some(string_value("string", label));
        }
        if attr(self.page, node, "contenteditable")
            .is_some_and(|value| !value.eq_ignore_ascii_case("false"))
        {
            return Some(string_value("string", self.text_from_subtree(node, None)));
        }
        if let Some(value) = attr(self.page, node, "aria-valuenow")
            .as_deref()
            .and_then(parse_number)
        {
            return Some(number_value("number", value));
        }
        attr(self.page, node, "aria-valuetext")
            .filter(|value| !value.is_empty())
            .map(|value| string_value("string", value))
    }

    fn selected_option_label(&self, node: NodeId) -> Option<String> {
        let mut options = Vec::new();
        for child in self.page.child_nodes(node) {
            match tag_of(self.page, child).as_str() {
                "option" => options.push(child),
                "optgroup" => options.extend(
                    self.page
                        .child_nodes(child)
                        .into_iter()
                        .filter(|&id| tag_of(self.page, id) == "option"),
                ),
                _ => {}
            }
        }
        let chosen = options
            .iter()
            .rev()
            .copied()
            .find(|&id| attr(self.page, id, "selected").is_some())
            .or_else(|| options.first().copied())?;
        let label = attr(self.page, chosen, "label")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.text_from_subtree(chosen, None));
        (!label.is_empty()).then_some(label)
    }

    pub(super) fn properties(
        &self,
        node: NodeId,
        tag: &str,
        role: &str,
        inherited: Inherited,
    ) -> Vec<Json> {
        let mut raw: Vec<(String, Json)> = Vec::new();
        self.identity_properties(&mut raw, node, tag, role, inherited);
        self.state_properties(&mut raw, node, tag, inherited);
        self.value_properties(&mut raw, node, tag);
        keep_last_of_each(&mut raw);
        raw.into_iter()
            .map(|(name, value)| ax_property(&name, value))
            .collect()
    }

    fn identity_properties(
        &self,
        out: &mut Vec<(String, Json)>,
        node: NodeId,
        tag: &str,
        role: &str,
        inherited: Inherited,
    ) {
        if tag.len() == 2
            && tag.starts_with('h')
            && let Some(level @ b'1'..=b'6') = tag.as_bytes().get(1).copied()
        {
            out.push((
                "level".to_owned(),
                number_value("integer", f64::from(level - b'0')),
            ));
        }
        let aria_level = attr(self.page, node, "aria-level");
        if let Some(level) = aria_level.as_deref().and_then(parse_number) {
            out.push(("level".to_owned(), number_value("integer", level)));
        }
        if role == "listitem" && aria_level.is_none() && inherited.list_depth > 0 {
            out.push((
                "level".to_owned(),
                number_value("integer", inherited.list_depth as f64),
            ));
        }
        if let Some(raw) = self.url_attribute(node, tag, role) {
            let resolved = resolve_url(&raw, self.url);
            out.push(("url".to_owned(), string_value("string", resolved)));
        }
        if self.is_focusable(node, tag, inherited) {
            out.push((
                "focusable".to_owned(),
                bool_value("booleanOrUndefined", true),
            ));
        }
        if self.active == Some(node) {
            out.push(("focused".to_owned(), bool_value("boolean", true)));
        }
        if let Some(key) = attr(self.page, node, "accesskey").filter(|value| !value.is_empty())
            && attr(self.page, node, "aria-keyshortcuts").is_none_or(|value| value.is_empty())
        {
            out.push((
                "keyshortcuts".to_owned(),
                string_value("string", format!("Ctrl+Alt+{key}")),
            ));
        }
    }

    fn url_attribute(&self, node: NodeId, tag: &str, role: &str) -> Option<String> {
        let attribute = match role {
            "link" => "href",
            _ if tag == "img" => "src",
            _ => return None,
        };
        attr(self.page, node, attribute)
    }

    fn is_focusable(&self, node: NodeId, tag: &str, inherited: Inherited) -> bool {
        if inherited.disabled_fieldsets > 0 || attr(self.page, node, "disabled").is_some() {
            return false;
        }
        if attr(self.page, node, "tabindex").is_some() {
            return true;
        }
        if attr(self.page, node, "contenteditable").is_some_and(|value| value != "false") {
            return true;
        }
        match tag {
            "a" | "area" => attr(self.page, node, "href").is_some(),
            "button" | "input" | "select" | "textarea" | "summary" | "iframe" => true,
            "audio" | "video" => attr(self.page, node, "controls").is_some(),
            _ => false,
        }
    }

    fn state_properties(
        &self,
        out: &mut Vec<(String, Json)>,
        node: NodeId,
        tag: &str,
        inherited: Inherited,
    ) {
        for (property, aria) in [
            ("expanded", "aria-expanded"),
            ("disabled", "aria-disabled"),
            ("required", "aria-required"),
            ("readonly", "aria-readonly"),
            ("selected", "aria-selected"),
            ("modal", "aria-modal"),
            ("multiline", "aria-multiline"),
            ("multiselectable", "aria-multiselectable"),
            ("atomic", "aria-atomic"),
            ("busy", "aria-busy"),
        ] {
            match attr(self.page, node, aria).as_deref() {
                Some("true") => out.push((property.to_owned(), bool_value("boolean", true))),
                Some("false") => out.push((property.to_owned(), bool_value("boolean", false))),
                _ => {}
            }
        }
        for (property, aria) in [("checked", "aria-checked"), ("pressed", "aria-pressed")] {
            if let Some(value @ ("true" | "false" | "mixed")) =
                attr(self.page, node, aria).as_deref()
            {
                out.push((property.to_owned(), string_value("tristate", value)));
            }
        }
        if matches!(tag, "input" | "textarea" | "select" | "button") {
            for property in ["disabled", "required", "readonly"] {
                if attr(self.page, node, property).is_some() {
                    out.push((property.to_owned(), bool_value("boolean", true)));
                }
            }
        }
        let inherited_disabled = inherited.disabled_fieldsets > 0
            || (inherited.disabled_choice && matches!(tag, "option" | "optgroup"))
            || inherited.aria_disabled;
        if inherited_disabled && attr(self.page, node, "disabled").is_none() && takes_disabled(tag)
        {
            out.push(("disabled".to_owned(), bool_value("boolean", true)));
        }
        if tag == "input" && matches!(input_type(self.page, node).as_str(), "checkbox" | "radio") {
            let checked = self.page.input_checked(node);
            out.push((
                "checked".to_owned(),
                string_value("tristate", if checked { "true" } else { "false" }),
            ));
        }
        if tag == "option"
            && attr(self.page, node, "aria-selected").is_none()
            && attr(self.page, node, "selected").is_some()
        {
            out.push(("selected".to_owned(), bool_value("boolean", true)));
        }
        if tag == "details" && attr(self.page, node, "open").is_some() {
            out.push(("expanded".to_owned(), bool_value("boolean", true)));
        }
        if let Some(value) = attr(self.page, node, "aria-haspopup")
            .filter(|value| !value.is_empty() && value != "false")
        {
            let token = if value == "true" {
                "menu"
            } else {
                value.as_str()
            };
            out.push(("hasPopup".to_owned(), string_value("token", token)));
        }
    }

    fn value_properties(&self, out: &mut Vec<(String, Json)>, node: NodeId, tag: &str) {
        for (property, aria) in [
            ("keyshortcuts", "aria-keyshortcuts"),
            ("roledescription", "aria-roledescription"),
            ("autocomplete", "aria-autocomplete"),
            ("orientation", "aria-orientation"),
            ("live", "aria-live"),
            ("relevant", "aria-relevant"),
            ("placeholder", "aria-placeholder"),
            ("valuetext", "aria-valuetext"),
        ] {
            if let Some(value) = attr(self.page, node, aria).filter(|value| !value.is_empty()) {
                out.push((property.to_owned(), string_value("string", value)));
            }
        }
        for (property, aria) in [
            ("valuemin", "aria-valuemin"),
            ("valuemax", "aria-valuemax"),
            ("valuenow", "aria-valuenow"),
            ("setsize", "aria-setsize"),
            ("posinset", "aria-posinset"),
            ("colcount", "aria-colcount"),
            ("rowcount", "aria-rowcount"),
            ("colindex", "aria-colindex"),
            ("rowindex", "aria-rowindex"),
            ("colspan", "aria-colspan"),
            ("rowspan", "aria-rowspan"),
        ] {
            if let Some(value) = attr(self.page, node, aria)
                .as_deref()
                .and_then(parse_number)
            {
                out.push((property.to_owned(), number_value("integer", value)));
            }
        }
        if tag == "input" && matches!(input_type(self.page, node).as_str(), "range" | "number") {
            for (property, attribute, aria) in [
                ("valuemin", "min", "aria-valuemin"),
                ("valuemax", "max", "aria-valuemax"),
                ("valuenow", "value", ""),
            ] {
                if !aria.is_empty() && attr(self.page, node, aria).is_some() {
                    continue;
                }
                if let Some(value) = attr(self.page, node, attribute)
                    .as_deref()
                    .and_then(parse_number)
                {
                    out.push((property.to_owned(), number_value("number", value)));
                }
            }
        }
    }
}

fn resolve_url(raw: &str, base: &str) -> String {
    let parsed = if base.is_empty() {
        url::Url::parse(raw)
    } else {
        url::Url::parse(base).and_then(|url| url.join(raw))
    };
    parsed
        .map(|url| url.to_string())
        .unwrap_or_else(|_| raw.to_owned())
}

pub(super) fn string_value(kind: &str, value: impl Into<String>) -> Json {
    json_obj(vec![
        ("type", Json::String(kind.to_owned())),
        ("value", Json::String(value.into())),
    ])
}

fn number_value(kind: &str, value: f64) -> Json {
    json_obj(vec![
        ("type", Json::String(kind.to_owned())),
        ("value", Json::Number(value)),
    ])
}

pub(super) fn bool_value(kind: &str, value: bool) -> Json {
    json_obj(vec![
        ("type", Json::String(kind.to_owned())),
        ("value", Json::Bool(value)),
    ])
}

pub(super) fn ax_property(name: &str, value: Json) -> Json {
    json_obj(vec![
        ("name", Json::String(name.to_owned())),
        ("value", value),
    ])
}

fn keep_last_of_each(properties: &mut Vec<(String, Json)>) {
    let mut index = 0;
    while index < properties.len() {
        let duplicate = properties[index + 1..]
            .iter()
            .any(|later| later.0 == properties[index].0);
        if duplicate {
            properties.remove(index);
        } else {
            index += 1;
        }
    }
}
