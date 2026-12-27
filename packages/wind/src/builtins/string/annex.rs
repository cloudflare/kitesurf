// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B HTML wrapper methods and the `escape`/`unescape` globals.

use super::extra::uri_global;
use super::{this_string_id, with_string};
use crate::builtins::annex_b_string as ab;
use crate::builtins::meta::{self, MethodSpec};
use crate::builtins::uri;
use crate::builtins::{Host, R, arg, global_fn, to_str};
use crate::value::Value;
use crate::vm::Vm;

/// How an HTML wrapper turns the receiver and an optional attribute into its tag.
#[derive(Clone, Copy)]
enum Wrap {
    Simple(fn(&[u16]) -> Vec<u16>),
    Attr(fn(&[u16], &[u16]) -> Vec<u16>),
}

#[optimize(size)]
fn wrap_html(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], wrap: Wrap) -> R<Value> {
    match wrap {
        Wrap::Simple(wrap) => {
            let id = this_string_id(vm, host, this)?;
            let units = wrap(&vm.heap.strings.code_units(id));
            Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
        }
        Wrap::Attr(wrap) => with_string(vm, host, this, true, |vm, host, id| {
            let attribute_id = to_str(vm, host, arg(args, 0))?;
            let content = vm.heap.strings.code_units(id);
            let attribute = vm.heap.strings.code_units(attribute_id);
            let units = wrap(&content, &attribute);
            Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
        }),
    }
}

#[optimize(size)]
fn html_wrapper(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    let wrap = match magic {
        1 => Wrap::Simple(ab::big),
        2 => Wrap::Simple(ab::blink),
        3 => Wrap::Simple(ab::bold),
        4 => Wrap::Simple(ab::fixed),
        5 => Wrap::Simple(ab::italics),
        6 => Wrap::Simple(ab::small),
        7 => Wrap::Simple(ab::strike),
        8 => Wrap::Simple(ab::sub),
        9 => Wrap::Simple(ab::sup),
        10 => Wrap::Attr(ab::anchor),
        11 => Wrap::Attr(ab::fontcolor),
        12 => Wrap::Attr(ab::fontsize),
        13 => Wrap::Attr(ab::link),
        _ => unreachable!("invalid HTML wrapper magic"),
    };
    wrap_html(vm, host, this, args, wrap)
}

const HTML_METHODS: &[MethodSpec] = &[
    MethodSpec::magic("big", html_wrapper, 1),
    MethodSpec::magic("blink", html_wrapper, 2),
    MethodSpec::magic("bold", html_wrapper, 3),
    MethodSpec::magic("fixed", html_wrapper, 4),
    MethodSpec::magic("italics", html_wrapper, 5),
    MethodSpec::magic("small", html_wrapper, 6),
    MethodSpec::magic("strike", html_wrapper, 7),
    MethodSpec::magic("sub", html_wrapper, 8),
    MethodSpec::magic("sup", html_wrapper, 9),
    MethodSpec::magic("anchor", html_wrapper, 10),
    MethodSpec::magic("fontcolor", html_wrapper, 11),
    MethodSpec::magic("fontsize", html_wrapper, 12),
    MethodSpec::magic("link", html_wrapper, 13),
];

uri_global!(g_escape, uri::escape_id, "escape");
uri_global!(g_unescape, uri::unescape_id, "unescape");

#[optimize(size)]
#[inline(never)]
pub(super) fn install(vm: &mut Vm, host: Host<'_>, proto: Value) {
    meta::install_methods(vm, host, proto, HTML_METHODS);
    let _ = global_fn(vm, "escape", g_escape);
    let _ = global_fn(vm, "unescape", g_unescape);
}
