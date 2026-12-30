// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Table-driven ARIA IDL reflections installed on Element.prototype.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::helpers::{
    arg, attr_string, get_internal, install_magic_accessor, remove_attr_raw, set_attr_raw,
    set_internal, str_of, str_value, this_node,
};

pub(super) struct AriaSpec {
    idl: &'static str,
    attr: &'static str,
    /// Empty means a plain nullable DOMString reflection.
    keywords: &'static [&'static str],
    invalid_val: Option<&'static str>,
    default_val: Option<&'static str>,
}

pub(super) const ARIA_SPECS: &[AriaSpec] = &[
    AriaSpec {
        idl: "role",
        attr: "role",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaBrailleLabel",
        attr: "aria-braillelabel",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaBrailleRoleDescription",
        attr: "aria-brailleroledescription",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaColCount",
        attr: "aria-colcount",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaColIndex",
        attr: "aria-colindex",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaColIndexText",
        attr: "aria-colindextext",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaColSpan",
        attr: "aria-colspan",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaDescription",
        attr: "aria-description",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaKeyShortcuts",
        attr: "aria-keyshortcuts",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaLabel",
        attr: "aria-label",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaLevel",
        attr: "aria-level",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaPlaceholder",
        attr: "aria-placeholder",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaPosInSet",
        attr: "aria-posinset",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaRelevant",
        attr: "aria-relevant",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaRoleDescription",
        attr: "aria-roledescription",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaRowCount",
        attr: "aria-rowcount",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaRowIndex",
        attr: "aria-rowindex",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaRowIndexText",
        attr: "aria-rowindextext",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaRowSpan",
        attr: "aria-rowspan",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaSetSize",
        attr: "aria-setsize",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaValueMax",
        attr: "aria-valuemax",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaValueMin",
        attr: "aria-valuemin",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaValueNow",
        attr: "aria-valuenow",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaValueText",
        attr: "aria-valuetext",
        keywords: &[],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaAtomic",
        attr: "aria-atomic",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: None,
    },
    AriaSpec {
        idl: "ariaAutoComplete",
        attr: "aria-autocomplete",
        keywords: &["inline", "list", "both", "none"],
        invalid_val: Some("none"),
        default_val: Some("none"),
    },
    AriaSpec {
        idl: "ariaBusy",
        attr: "aria-busy",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaChecked",
        attr: "aria-checked",
        keywords: &["true", "false", "mixed"],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaCurrent",
        attr: "aria-current",
        keywords: &["page", "step", "location", "date", "time", "true", "false"],
        invalid_val: Some("true"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaDisabled",
        attr: "aria-disabled",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaExpanded",
        attr: "aria-expanded",
        keywords: &["true", "false"],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaHasPopup",
        attr: "aria-haspopup",
        keywords: &["true", "false", "menu", "dialog", "listbox", "tree", "grid"],
        invalid_val: Some("false"),
        default_val: None,
    },
    AriaSpec {
        idl: "ariaHidden",
        attr: "aria-hidden",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaInvalid",
        attr: "aria-invalid",
        keywords: &["true", "false", "spelling", "grammar"],
        invalid_val: Some("true"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaLive",
        attr: "aria-live",
        keywords: &["polite", "assertive", "off"],
        invalid_val: Some("off"),
        default_val: Some("off"),
    },
    AriaSpec {
        idl: "ariaModal",
        attr: "aria-modal",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaMultiLine",
        attr: "aria-multiline",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaMultiSelectable",
        attr: "aria-multiselectable",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaOrientation",
        attr: "aria-orientation",
        keywords: &["horizontal", "vertical"],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaPressed",
        attr: "aria-pressed",
        keywords: &["true", "false", "mixed"],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaReadOnly",
        attr: "aria-readonly",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaRequired",
        attr: "aria-required",
        keywords: &["true", "false"],
        invalid_val: Some("false"),
        default_val: Some("false"),
    },
    AriaSpec {
        idl: "ariaSelected",
        attr: "aria-selected",
        keywords: &["true", "false"],
        invalid_val: None,
        default_val: None,
    },
    AriaSpec {
        idl: "ariaSort",
        attr: "aria-sort",
        keywords: &["ascending", "descending", "other", "none"],
        invalid_val: Some("none"),
        default_val: Some("none"),
    },
];

pub(super) fn aria_removed_key(attr: &str) -> String {
    format!("__ks_aria_removed_{attr}")
}

pub(super) fn aria_get_magic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let spec = &ARIA_SPECS[magic as usize];
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, spec.attr);
    if spec.keywords.is_empty() {
        return Ok(match raw {
            Some(text) => str_value(vm, &text),
            None => Value::NULL,
        });
    }
    if let Some(text) = raw {
        let lower = text.to_ascii_lowercase();
        for &kw in spec.keywords {
            if kw == lower.as_str() {
                return Ok(str_value(vm, kw));
            }
        }
        return Ok(match spec.invalid_val {
            Some(v) => str_value(vm, v),
            None => Value::NULL,
        });
    }
    // A missing attribute returns its missing-value default, except after an IDL null setter
    // removed it: nullable ARIA reflections then read as null.
    let key = aria_removed_key(spec.attr);
    if get_internal(vm, host, this, &key).is_some() {
        return Ok(Value::NULL);
    }
    Ok(match spec.default_val {
        Some(v) => str_value(vm, v),
        None => Value::NULL,
    })
}

pub(super) fn aria_set_magic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let spec = &ARIA_SPECS[magic as usize];
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        remove_attr_raw(vm, node, spec.attr);
        if !spec.keywords.is_empty() {
            let key = aria_removed_key(spec.attr);
            set_internal(vm, host, this, &key, Value::TRUE);
        }
    } else {
        let text = str_of(vm, host, value);
        set_attr_raw(vm, node, spec.attr, &text);
        if !spec.keywords.is_empty() {
            let key = aria_removed_key(spec.attr);
            set_internal(vm, host, this, &key, Value::UNDEFINED);
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn install_aria_reflections(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    element: ObjectId,
) {
    for (idx, spec) in ARIA_SPECS.iter().enumerate() {
        let magic = idx as u16;
        install_magic_accessor(
            vm,
            host,
            element,
            spec.idl,
            Some((aria_get_magic, magic)),
            Some((aria_set_magic, magic)),
        );
    }
}
