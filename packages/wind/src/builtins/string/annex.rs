// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B HTML wrapper methods and the `escape`/`unescape` globals.

use super::this_string_id;
use crate::builtins::annex_b_string as ab;
use crate::builtins::uri;
use crate::builtins::{R, arg, global_fn, method, to_str};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

/// How an HTML wrapper turns the receiver and an optional attribute into its tag.
#[derive(Clone, Copy)]
enum Wrap {
    Simple(fn(&[u16]) -> Vec<u16>),
    Attr(fn(&[u16], &[u16]) -> Vec<u16>),
}

fn wrap_html(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    wrap: Wrap,
) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let units = match wrap {
        Wrap::Simple(wrap) => wrap(&vm.heap.strings.code_units(id)),
        Wrap::Attr(wrap) => {
            let attribute_id = to_str(vm, host, arg(args, 0))?;
            let content = vm.heap.strings.code_units(id);
            let attribute = vm.heap.strings.code_units(attribute_id);
            wrap(&content, &attribute)
        }
    };
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}

macro_rules! html_methods {
    ($($js:literal => $name:ident: $kind:ident($wrap:path)),* $(,)?) => {
        $(
            fn $name(
                vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                this: Value,
                args: &[Value],
            ) -> R<Value> {
                wrap_html(vm, host, this, args, Wrap::$kind($wrap))
            }
        )*
        const HTML_METHODS: &[(&str, NativeFnPtr)] = &[$(($js, $name)),*];
    };
}

html_methods! {
    "big" => h_big: Simple(ab::big),
    "blink" => h_blink: Simple(ab::blink),
    "bold" => h_bold: Simple(ab::bold),
    "fixed" => h_fixed: Simple(ab::fixed),
    "italics" => h_italics: Simple(ab::italics),
    "small" => h_small: Simple(ab::small),
    "strike" => h_strike: Simple(ab::strike),
    "sub" => h_sub: Simple(ab::sub),
    "sup" => h_sup: Simple(ab::sup),
    "anchor" => h_anchor: Attr(ab::anchor),
    "fontcolor" => h_fontcolor: Attr(ab::fontcolor),
    "fontsize" => h_fontsize: Attr(ab::fontsize),
    "link" => h_link: Attr(ab::link),
}

macro_rules! uri_global {
    ($name:ident, $func:path) => {
        fn $name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
            let id = to_str(vm, host, arg(args, 0))?;
            let result = $func(&mut vm.heap, id)?;
            Ok(Value::from_string(result))
        }
    };
}

uri_global!(g_escape, uri::escape_id);
uri_global!(g_unescape, uri::unescape_id);

pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
    for &(name, func) in HTML_METHODS {
        method(vm, host, proto, name, func);
    }
    let _ = global_fn(vm, "escape", g_escape);
    let _ = global_fn(vm, "unescape", g_unescape);
}
