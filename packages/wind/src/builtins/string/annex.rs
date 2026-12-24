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

const HTML_METHODS: &[(&str, Wrap)] = &[
    ("big", Wrap::Simple(ab::big)),
    ("blink", Wrap::Simple(ab::blink)),
    ("bold", Wrap::Simple(ab::bold)),
    ("fixed", Wrap::Simple(ab::fixed)),
    ("italics", Wrap::Simple(ab::italics)),
    ("small", Wrap::Simple(ab::small)),
    ("strike", Wrap::Simple(ab::strike)),
    ("sub", Wrap::Simple(ab::sub)),
    ("sup", Wrap::Simple(ab::sup)),
    ("anchor", Wrap::Attr(ab::anchor)),
    ("fontcolor", Wrap::Attr(ab::fontcolor)),
    ("fontsize", Wrap::Attr(ab::fontsize)),
    ("link", Wrap::Attr(ab::link)),
];

#[optimize(size)]
fn html_wrapper(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    let Some(&(_, wrap)) = HTML_METHODS.get(magic as usize) else {
        unreachable!("invalid HTML wrapper magic");
    };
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

uri_global!(g_escape, uri::escape_id);
uri_global!(g_unescape, uri::unescape_id);

#[optimize(size)]
pub(super) fn install(vm: &mut Vm, host: Host<'_>, proto: Value) {
    for (magic, &(name, _)) in HTML_METHODS.iter().enumerate() {
        let spec = MethodSpec::magic(name, html_wrapper, magic as u16);
        let _ = meta::install_method_one(vm, host, proto, spec);
    }
    let _ = global_fn(vm, "escape", g_escape);
    let _ = global_fn(vm, "unescape", g_unescape);
}
