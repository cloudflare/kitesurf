// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended CSSOM prototypes: CSSRule hierarchy, CSSRuleList, constructable sheets, MediaList.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm};

use crate::state::{
    install_accessor, install_ctor as install_ctor_raw, install_data, install_method, type_error,
};
use crate::strings::intern_js_str;

use super::font_feature_values::{
    js_ffv_annotation_get, js_ffv_character_variant_get, js_ffv_family_get, js_ffv_family_set,
    js_ffv_map_clear, js_ffv_map_delete, js_ffv_map_get, js_ffv_map_has, js_ffv_map_set,
    js_ffv_map_size_get, js_ffv_ornaments_get, js_ffv_styleset_get, js_ffv_stylistic_get,
    js_ffv_swash_get, js_namespace_prefix_get, js_namespace_uri_get,
};
use super::helpers::{
    alloc_ordinary, arg_i32, arg_str, get_prop_named, get_symbol_property, global_ctor_proto,
    hidden_text, install_symbol_data, install_symbol_method, throw_dom_exception,
};
use super::rule_methods::{
    js_condition_text_get, js_condition_text_set, js_container_name_get, js_container_query_get,
    js_grouping_delete_rule, js_grouping_insert_rule, js_grouping_rules_get,
    js_keyframes_append_rule, js_keyframes_delete_rule, js_keyframes_find_rule,
    js_keyframes_name_get, js_keyframes_name_set, js_rule_css_text_get, js_rule_parent_rule_get,
    js_rule_parent_style_sheet_get, js_rule_type_get, js_style_iterator,
    js_style_rule_selector_text_get, js_style_rule_selector_text_set, js_style_rule_style_get,
    js_style_rule_style_set, update_sheet_rule_text,
};
use super::rule_text::{at_keyword, at_rule_prelude, normalize_css_text, rule_body};
use super::rules::is_margin_rule_name;
use super::style_sheet::{
    js_rule_list_item, js_style_sheet_add_rule, js_style_sheet_remove_rule, js_style_sheet_replace,
    js_style_sheet_replace_sync,
};
use super::stylesheet::{
    js_adopted_style_sheets_get, js_adopted_style_sheets_set, js_document_style_sheets,
    js_html_link_sheet_get, js_html_style_sheet_get, js_import_rule_style_sheet_get,
    js_media_list_append_medium, js_media_list_delete_medium, js_media_list_item,
    js_media_list_length_get, js_media_list_text_get, js_media_list_text_set,
    js_media_list_to_string, js_media_rule_media_get, js_media_rule_media_set,
    js_shadow_inner_html_get, js_shadow_inner_html_set, js_shadow_style_sheets,
};

fn js_illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn install_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    proto: ObjectId,
    ctor_fn: NativeFnPtr,
) -> ObjectId {
    let ctor = install_ctor_raw(vm, host, name, proto, ctor_fn);
    let name_val = intern_js_str(vm, name);
    install_data(vm, host, ctor, "name", name_val, false, false, true);
    ctor
}

fn install_array_iteration(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    let Some(array_proto) = vm.intrinsics.array_proto else {
        return;
    };
    for name in ["keys", "values", "entries", "forEach"] {
        let atom = vm.intern(name);
        if let Ok(func) = wind::vm::get_property(vm, host, Value::from_object(array_proto), atom)
            && !func.is_undefined()
        {
            install_data(vm, host, proto, name, func, true, false, true);
        }
    }
    if let Some(iter_func) = get_symbol_property(vm, host, array_proto, "iterator") {
        install_symbol_data(vm, host, proto, "iterator", iter_func, true);
    }
}

fn js_page_rule_selector_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let selector = at_rule_prelude(&text);
    Ok(intern_js_str(vm, &selector))
}

fn js_page_rule_selector_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let selector = arg_str(vm, args, 0);
    let old = hidden_text(vm, host, obj, "__ks_text");
    let body = rule_body(&old);
    let trimmed = selector.trim();
    let raw = if trimmed.is_empty() {
        format!("@page {{ {body} }}")
    } else {
        format!("@page {trimmed} {{ {body} }}")
    };
    let new_text = normalize_css_text(&raw);
    update_sheet_rule_text(vm, host, obj, &new_text)?;
    Ok(Value::UNDEFINED)
}

fn js_page_rule_insert_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rule_text = normalize_css_text(&arg_str(vm, args, 0));
    let valid = at_keyword(&rule_text)
        .as_deref()
        .is_some_and(is_margin_rule_name);
    if !valid {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to parse rule.",
        ));
    }
    js_grouping_insert_rule(vm, host, this, args)
}

fn js_margin_rule_name_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let name = at_keyword(&text).unwrap_or_default();
    Ok(intern_js_str(vm, &name))
}

fn js_style_rule_insert_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rule_text = normalize_css_text(&arg_str(vm, args, 0));
    let margin_rule = at_keyword(&rule_text)
        .as_deref()
        .is_some_and(is_margin_rule_name);
    if margin_rule {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to parse rule.",
        ));
    }
    js_grouping_insert_rule(vm, host, this, args)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn install_cssom_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object_proto: Option<ObjectId>,
    style_decl_proto: ObjectId,
    token_list_proto: ObjectId,
    style_sheet_proto: ObjectId,
    style_sheet_base_proto: ObjectId,
    css_obj: ObjectId,
) {
    // CSS namespace object @@toStringTag.
    let css_tag = intern_js_str(vm, "CSS");
    install_symbol_data(vm, host, css_obj, "toStringTag", css_tag, false);

    // CSSStyleDeclaration: iterable over property names and @@toStringTag.
    install_symbol_method(vm, host, style_decl_proto, "iterator", js_style_iterator);
    let decl_tag = intern_js_str(vm, "CSSStyleDeclaration");
    install_symbol_data(vm, host, style_decl_proto, "toStringTag", decl_tag, false);

    // DOMTokenList borrows Array.prototype's iteration methods and class string.
    install_array_iteration(vm, host, token_list_proto);
    let token_list_tag = intern_js_str(vm, "DOMTokenList");
    install_symbol_data(
        vm,
        host,
        token_list_proto,
        "toStringTag",
        token_list_tag,
        false,
    );

    // StyleSheet base class; CSSStyleSheet.prototype inherits from its prototype.
    let style_sheet_tag = intern_js_str(vm, "StyleSheet");
    install_symbol_data(
        vm,
        host,
        style_sheet_base_proto,
        "toStringTag",
        style_sheet_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "StyleSheet",
        style_sheet_base_proto,
        js_illegal_constructor,
    );

    // CSSStyleSheet: constructable methods and @@toStringTag.
    install_method(
        vm,
        host,
        style_sheet_proto,
        "replaceSync",
        js_style_sheet_replace_sync,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "replace",
        js_style_sheet_replace,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "addRule",
        js_style_sheet_add_rule,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "removeRule",
        js_style_sheet_remove_rule,
    );
    let sheet_tag = intern_js_str(vm, "CSSStyleSheet");
    install_symbol_data(vm, host, style_sheet_proto, "toStringTag", sheet_tag, false);

    // MediaList.
    let media_list_proto = alloc_ordinary(vm, object_proto);
    install_accessor(
        vm,
        host,
        media_list_proto,
        "length",
        Some(js_media_list_length_get),
        None,
    );
    install_accessor(
        vm,
        host,
        media_list_proto,
        "mediaText",
        Some(js_media_list_text_get),
        Some(js_media_list_text_set),
    );
    install_method(vm, host, media_list_proto, "item", js_media_list_item);
    install_method(
        vm,
        host,
        media_list_proto,
        "appendMedium",
        js_media_list_append_medium,
    );
    install_method(
        vm,
        host,
        media_list_proto,
        "deleteMedium",
        js_media_list_delete_medium,
    );
    install_method(
        vm,
        host,
        media_list_proto,
        "toString",
        js_media_list_to_string,
    );
    let media_list_tag = intern_js_str(vm, "MediaList");
    install_symbol_data(
        vm,
        host,
        media_list_proto,
        "toStringTag",
        media_list_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "MediaList",
        media_list_proto,
        js_illegal_constructor,
    );

    // Document / ShadowRoot style sheet collections and adoptedStyleSheets overrides.
    if let Some(doc_proto) = global_ctor_proto(vm, host, "Document") {
        install_accessor(
            vm,
            host,
            doc_proto,
            "styleSheets",
            Some(js_document_style_sheets),
            None,
        );
        install_accessor(
            vm,
            host,
            doc_proto,
            "adoptedStyleSheets",
            Some(js_adopted_style_sheets_get),
            Some(js_adopted_style_sheets_set),
        );
    }
    if let Some(shadow_proto) = global_ctor_proto(vm, host, "ShadowRoot") {
        install_accessor(
            vm,
            host,
            shadow_proto,
            "styleSheets",
            Some(js_shadow_style_sheets),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "adoptedStyleSheets",
            Some(js_adopted_style_sheets_get),
            Some(js_adopted_style_sheets_set),
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "innerHTML",
            Some(js_shadow_inner_html_get),
            Some(js_shadow_inner_html_set),
        );
    }
    if let Some(style_proto) = global_ctor_proto(vm, host, "HTMLStyleElement") {
        install_accessor(
            vm,
            host,
            style_proto,
            "sheet",
            Some(js_html_style_sheet_get),
            None,
        );
    }
    if let Some(link_proto) = global_ctor_proto(vm, host, "HTMLLinkElement") {
        install_accessor(
            vm,
            host,
            link_proto,
            "sheet",
            Some(js_html_link_sheet_get),
            None,
        );
    }

    // CSSRule and constants.
    let css_rule_proto = alloc_ordinary(vm, object_proto);
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "type",
        Some(js_rule_type_get),
        None,
    );
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "cssText",
        Some(js_rule_css_text_get),
        None,
    );
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "parentRule",
        Some(js_rule_parent_rule_get),
        None,
    );
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "parentStyleSheet",
        Some(js_rule_parent_style_sheet_get),
        None,
    );
    let rule_tag = intern_js_str(vm, "CSSRule");
    install_symbol_data(vm, host, css_rule_proto, "toStringTag", rule_tag, false);
    let css_rule_ctor = install_ctor(vm, host, "CSSRule", css_rule_proto, js_illegal_constructor);
    for (name, value) in [
        ("STYLE_RULE", 1),
        ("CHARSET_RULE", 2),
        ("IMPORT_RULE", 3),
        ("MEDIA_RULE", 4),
        ("FONT_FACE_RULE", 5),
        ("PAGE_RULE", 6),
        ("KEYFRAMES_RULE", 7),
        ("KEYFRAME_RULE", 8),
        ("MARGIN_RULE", 9),
        ("NAMESPACE_RULE", 10),
        ("COUNTER_STYLE_RULE", 11),
        ("SUPPORTS_RULE", 12),
        ("FONT_FEATURE_VALUES_RULE", 14),
        ("VIEWPORT_RULE", 15),
        ("CONTAINER_RULE", 28),
    ] {
        install_data(
            vm,
            host,
            css_rule_proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            css_rule_ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }

    // CSSStyleRule.
    let style_rule_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        style_rule_proto,
        "selectorText",
        Some(js_style_rule_selector_text_get),
        Some(js_style_rule_selector_text_set),
    );
    install_accessor(
        vm,
        host,
        style_rule_proto,
        "style",
        Some(js_style_rule_style_get),
        Some(js_style_rule_style_set),
    );
    install_method(
        vm,
        host,
        style_rule_proto,
        "insertRule",
        js_style_rule_insert_rule,
    );
    install_method(
        vm,
        host,
        style_rule_proto,
        "deleteRule",
        js_grouping_delete_rule,
    );
    let style_rule_tag = intern_js_str(vm, "CSSStyleRule");
    install_symbol_data(
        vm,
        host,
        style_rule_proto,
        "toStringTag",
        style_rule_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSStyleRule",
        style_rule_proto,
        js_illegal_constructor,
    );

    // CSSGroupingRule -> CSSConditionRule -> CSSMediaRule / CSSSupportsRule / CSSContainerRule.
    let grouping_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        grouping_proto,
        "cssRules",
        Some(js_grouping_rules_get),
        None,
    );
    install_method(
        vm,
        host,
        grouping_proto,
        "insertRule",
        js_grouping_insert_rule,
    );
    install_method(
        vm,
        host,
        grouping_proto,
        "deleteRule",
        js_grouping_delete_rule,
    );
    let grouping_tag = intern_js_str(vm, "CSSGroupingRule");
    install_symbol_data(vm, host, grouping_proto, "toStringTag", grouping_tag, false);
    install_ctor(
        vm,
        host,
        "CSSGroupingRule",
        grouping_proto,
        js_illegal_constructor,
    );
    let condition_proto = alloc_ordinary(vm, Some(grouping_proto));
    install_accessor(
        vm,
        host,
        condition_proto,
        "conditionText",
        Some(js_condition_text_get),
        Some(js_condition_text_set),
    );
    let condition_tag = intern_js_str(vm, "CSSConditionRule");
    install_symbol_data(
        vm,
        host,
        condition_proto,
        "toStringTag",
        condition_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSConditionRule",
        condition_proto,
        js_illegal_constructor,
    );
    let media_proto = alloc_ordinary(vm, Some(condition_proto));
    install_accessor(
        vm,
        host,
        media_proto,
        "media",
        Some(js_media_rule_media_get),
        Some(js_media_rule_media_set),
    );
    let media_tag = intern_js_str(vm, "CSSMediaRule");
    install_symbol_data(vm, host, media_proto, "toStringTag", media_tag, false);
    install_ctor(
        vm,
        host,
        "CSSMediaRule",
        media_proto,
        js_illegal_constructor,
    );
    let supports_proto = alloc_ordinary(vm, Some(condition_proto));
    let supports_tag = intern_js_str(vm, "CSSSupportsRule");
    install_symbol_data(vm, host, supports_proto, "toStringTag", supports_tag, false);
    install_ctor(
        vm,
        host,
        "CSSSupportsRule",
        supports_proto,
        js_illegal_constructor,
    );
    let container_proto = alloc_ordinary(vm, Some(condition_proto));
    install_accessor(
        vm,
        host,
        container_proto,
        "containerName",
        Some(js_container_name_get),
        None,
    );
    install_accessor(
        vm,
        host,
        container_proto,
        "containerQuery",
        Some(js_container_query_get),
        None,
    );
    let container_tag = intern_js_str(vm, "CSSContainerRule");
    install_symbol_data(
        vm,
        host,
        container_proto,
        "toStringTag",
        container_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSContainerRule",
        container_proto,
        js_illegal_constructor,
    );

    // CSSKeyframesRule / CSSKeyframeRule.
    let keyframes_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        keyframes_proto,
        "name",
        Some(js_keyframes_name_get),
        Some(js_keyframes_name_set),
    );
    install_accessor(
        vm,
        host,
        keyframes_proto,
        "cssRules",
        Some(js_grouping_rules_get),
        None,
    );
    install_method(
        vm,
        host,
        keyframes_proto,
        "appendRule",
        js_keyframes_append_rule,
    );
    install_method(
        vm,
        host,
        keyframes_proto,
        "findRule",
        js_keyframes_find_rule,
    );
    install_method(
        vm,
        host,
        keyframes_proto,
        "deleteRule",
        js_keyframes_delete_rule,
    );
    let keyframes_tag = intern_js_str(vm, "CSSKeyframesRule");
    install_symbol_data(
        vm,
        host,
        keyframes_proto,
        "toStringTag",
        keyframes_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSKeyframesRule",
        keyframes_proto,
        js_illegal_constructor,
    );
    let keyframe_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        keyframe_proto,
        "style",
        Some(js_style_rule_style_get),
        Some(js_style_rule_style_set),
    );
    let keyframe_tag = intern_js_str(vm, "CSSKeyframeRule");
    install_symbol_data(vm, host, keyframe_proto, "toStringTag", keyframe_tag, false);
    install_ctor(
        vm,
        host,
        "CSSKeyframeRule",
        keyframe_proto,
        js_illegal_constructor,
    );

    // CSSNamespaceRule.
    let namespace_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        namespace_proto,
        "prefix",
        Some(js_namespace_prefix_get),
        None,
    );
    install_accessor(
        vm,
        host,
        namespace_proto,
        "namespaceURI",
        Some(js_namespace_uri_get),
        None,
    );
    let namespace_tag = intern_js_str(vm, "CSSNamespaceRule");
    install_symbol_data(
        vm,
        host,
        namespace_proto,
        "toStringTag",
        namespace_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSNamespaceRule",
        namespace_proto,
        js_illegal_constructor,
    );

    // CSSFontFeatureValuesRule and its per-feature maps.
    let ffv_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        ffv_proto,
        "fontFamily",
        Some(js_ffv_family_get),
        Some(js_ffv_family_set),
    );
    let ffv_getters: [(&str, NativeFnPtr); 6] = [
        ("annotation", js_ffv_annotation_get),
        ("ornaments", js_ffv_ornaments_get),
        ("stylistic", js_ffv_stylistic_get),
        ("styleset", js_ffv_styleset_get),
        ("characterVariant", js_ffv_character_variant_get),
        ("swash", js_ffv_swash_get),
    ];
    for (prop_name, getter) in ffv_getters {
        install_accessor(vm, host, ffv_proto, prop_name, Some(getter), None);
    }
    let ffv_tag = intern_js_str(vm, "CSSFontFeatureValuesRule");
    install_symbol_data(vm, host, ffv_proto, "toStringTag", ffv_tag, false);
    install_ctor(
        vm,
        host,
        "CSSFontFeatureValuesRule",
        ffv_proto,
        js_illegal_constructor,
    );
    let ffv_map_proto = alloc_ordinary(vm, object_proto);
    install_method(vm, host, ffv_map_proto, "get", js_ffv_map_get);
    install_method(vm, host, ffv_map_proto, "set", js_ffv_map_set);
    install_method(vm, host, ffv_map_proto, "has", js_ffv_map_has);
    install_method(vm, host, ffv_map_proto, "delete", js_ffv_map_delete);
    install_method(vm, host, ffv_map_proto, "clear", js_ffv_map_clear);
    install_accessor(
        vm,
        host,
        ffv_map_proto,
        "size",
        Some(js_ffv_map_size_get),
        None,
    );
    let ffv_map_tag = intern_js_str(vm, "CSSFontFeatureValuesMap");
    install_symbol_data(vm, host, ffv_map_proto, "toStringTag", ffv_map_tag, false);
    install_ctor(
        vm,
        host,
        "CSSFontFeatureValuesMap",
        ffv_map_proto,
        js_illegal_constructor,
    );

    // Remaining CSSRule subclasses.
    let rule_classes = [
        ("CSSFontFaceRule", css_rule_proto),
        ("CSSCounterStyleRule", css_rule_proto),
        ("CSSImportRule", css_rule_proto),
        ("CSSPageRule", grouping_proto),
        ("CSSMarginRule", css_rule_proto),
        ("CSSLayerBlockRule", grouping_proto),
        ("CSSLayerStatementRule", css_rule_proto),
        ("CSSFontPaletteValuesRule", css_rule_proto),
    ];
    for (ctor_name, parent_proto) in rule_classes {
        let proto = alloc_ordinary(vm, Some(parent_proto));
        match ctor_name {
            "CSSImportRule" => install_accessor(
                vm,
                host,
                proto,
                "styleSheet",
                Some(js_import_rule_style_sheet_get),
                None,
            ),
            "CSSPageRule" => {
                install_accessor(
                    vm,
                    host,
                    proto,
                    "selectorText",
                    Some(js_page_rule_selector_text_get),
                    Some(js_page_rule_selector_text_set),
                );
                install_accessor(
                    vm,
                    host,
                    proto,
                    "style",
                    Some(js_style_rule_style_get),
                    Some(js_style_rule_style_set),
                );
                install_method(vm, host, proto, "insertRule", js_page_rule_insert_rule);
            }
            "CSSMarginRule" => {
                install_accessor(vm, host, proto, "name", Some(js_margin_rule_name_get), None);
                install_accessor(
                    vm,
                    host,
                    proto,
                    "style",
                    Some(js_style_rule_style_get),
                    Some(js_style_rule_style_set),
                );
            }
            _ => {}
        }
        let ctor_tag = intern_js_str(vm, ctor_name);
        install_symbol_data(vm, host, proto, "toStringTag", ctor_tag, false);
        install_ctor(vm, host, ctor_name, proto, js_illegal_constructor);
    }

    // CSSRuleList.
    let rule_list_proto = alloc_ordinary(vm, object_proto);
    install_method(vm, host, rule_list_proto, "item", js_rule_list_item);
    install_array_iteration(vm, host, rule_list_proto);
    let rule_list_tag = intern_js_str(vm, "CSSRuleList");
    install_symbol_data(
        vm,
        host,
        rule_list_proto,
        "toStringTag",
        rule_list_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSRuleList",
        rule_list_proto,
        js_illegal_constructor,
    );

    // StyleSheetList.
    let sheet_list_proto = alloc_ordinary(vm, object_proto);
    install_method(vm, host, sheet_list_proto, "item", js_style_sheet_list_item);
    install_array_iteration(vm, host, sheet_list_proto);
    let sheet_list_tag = intern_js_str(vm, "StyleSheetList");
    install_symbol_data(
        vm,
        host,
        sheet_list_proto,
        "toStringTag",
        sheet_list_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "StyleSheetList",
        sheet_list_proto,
        js_illegal_constructor,
    );
}

fn js_style_sheet_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    match get_prop_named(vm, host, Value::from_object(obj), &index.to_string()) {
        Ok(value) if !value.is_undefined() => Ok(value),
        _ => Ok(Value::NULL),
    }
}

pub(super) fn create_style_sheet_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: &[Value],
) -> Value {
    let proto = global_ctor_proto(vm, host, "StyleSheetList").or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    for (index, item) in items.iter().enumerate() {
        install_data(vm, host, obj, &index.to_string(), *item, false, true, true);
    }
    install_data(
        vm,
        host,
        obj,
        "length",
        Value::from_i32(items.len() as i32),
        false,
        false,
        true,
    );
    Value::from_object(obj)
}
