// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{this_string_id, with_string};
use crate::builtins::annex_b_string as ab;
use crate::builtins::{R, arg, global_fn, method, to_str};
use crate::builtins::uri;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

fn simple(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    wrap: fn(&[u16]) -> Vec<u16>,
) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let content = vm.heap.strings.code_units(id);
    let units = wrap(&content);
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}

fn attr(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    wrap: fn(&[u16], &[u16]) -> Vec<u16>,
) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let attribute_id = to_str(vm, host, arg(args, 0))?;
        let content = vm.heap.strings.code_units(id);
        let attribute = vm.heap.strings.code_units(attribute_id);
        let units = wrap(&content, &attribute);
        Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
    })
}

fn g_escape(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
    let id = to_str(vm, host, arg(args, 0))?;
    let result = uri::escape_id(&mut vm.heap, id)?;
    Ok(Value::from_string(result))
}

fn g_unescape(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
    let id = to_str(vm, host, arg(args, 0))?;
    let result = uri::unescape_id(&mut vm.heap, id)?;
    Ok(Value::from_string(result))
}

pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
    macro_rules! reg_simple {
        ($vm:ident, $host:ident, $proto:ident, $js:literal, $name:ident, $wrap:path) => {
            fn $name(
                $vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                this: Value,
                _a: &[Value],
            ) -> R<Value> {
                simple($vm, host, this, $wrap)
            }
            method($vm, $host, $proto, $js, $name);
        };
    }
    macro_rules! reg_attr {
        ($vm:ident, $host:ident, $proto:ident, $js:literal, $name:ident, $wrap:path) => {
            fn $name(
                $vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                this: Value,
                args: &[Value],
            ) -> R<Value> {
                attr($vm, host, this, args, $wrap)
            }
            method($vm, $host, $proto, $js, $name);
        };
    }
    reg_simple!(vm, host, proto, "big", h_big, ab::big);
    reg_simple!(vm, host, proto, "blink", h_blink, ab::blink);
    reg_simple!(vm, host, proto, "bold", h_bold, ab::bold);
    reg_simple!(vm, host, proto, "fixed", h_fixed, ab::fixed);
    reg_simple!(vm, host, proto, "italics", h_italics, ab::italics);
    reg_simple!(vm, host, proto, "small", h_small, ab::small);
    reg_simple!(vm, host, proto, "strike", h_strike, ab::strike);
    reg_simple!(vm, host, proto, "sub", h_sub, ab::sub);
    reg_simple!(vm, host, proto, "sup", h_sup, ab::sup);
    reg_attr!(vm, host, proto, "anchor", h_anchor, ab::anchor);
    reg_attr!(vm, host, proto, "fontcolor", h_fontcolor, ab::fontcolor);
    reg_attr!(vm, host, proto, "fontsize", h_fontsize, ab::fontsize);
    reg_attr!(vm, host, proto, "link", h_link, ab::link);
    let _ = global_fn(vm, "escape", g_escape);
    let _ = global_fn(vm, "unescape", g_unescape);
}
