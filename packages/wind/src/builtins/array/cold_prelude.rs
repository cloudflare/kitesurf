// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold ES2023-2025 `Array` methods (`of`, `toReversed`, `toSorted`, `toSpliced`,
//! `with`) self-hosted in a lazy prelude and dispatched by one magic native.

use crate::builtins::meta::{MethodSpec, install_methods};
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeSpec};
use crate::builtins::{FALSE, R, TRUE, arg, with_roots};
use crate::value::Value;
use crate::vm::Vm;

const CAPTURED: &str = "\0ks_array_cold_captured";
const IMPLEMENTATION: &str = "\0ks_array_cold_impl";
const COLD_OF: u16 = 0;
const COLD_TO_REVERSED: u16 = 1;
const COLD_TO_SPLICED: u16 = 3;
const COLD_WITH: u16 = 4;

#[rustfmt::skip]
const INTRINSICS: [&[&str]; 6] = [
    &["Function", "prototype", "call"],
    &["Array"],
    &["Array", "prototype", "sort"],
    &["RangeError"],
    &["TypeError"],
    &["Math", "floor"],
];

#[rustfmt::skip]
#[optimize(size)]
fn cold_is_constructor(vm: &mut Vm, _host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    Ok(if crate::vm::value_is_constructor(vm, arg(args, 0)) { TRUE } else { FALSE })
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_construct(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(target);
        if args.len() > 1 {
            let len = arg(args, 1);
            vm.root_temp(len);
            crate::vm::construct_value_inner(vm, host, target, &[len])
        } else {
            crate::vm::construct_value_inner(vm, host, target, &[])
        }
    })
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_to_object(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    super::generic::to_object(vm, host, arg(args, 0))
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_length_of(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let len = super::length_of(vm, host, arg(args, 0))?;
    Ok(Value::from_number(len as f64))
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_define_element(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    let index = super::to_length(vm, host, arg(args, 1))?;
    let value = arg(args, 2);
    super::generic::create_data_property_or_throw(vm, host, target, index, value)?;
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_require_comparator(vm: &mut Vm, _host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    super::ops::require_comparator(vm, arg(args, 0))?;
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
pub(super) const NATIVES: &[PreludeExtra] = &[
    PreludeExtra::Native("isConstructor", cold_is_constructor),
    PreludeExtra::Native("construct", cold_construct),
    PreludeExtra::Native("toObject", cold_to_object),
    PreludeExtra::Native("lengthOf", cold_length_of),
    PreludeExtra::Native("defineElement", cold_define_element),
    PreludeExtra::Native("requireComparator", cold_require_comparator),
];

#[rustfmt::skip]
const PRELUDE: &str = concat!(
    "(function(functionCall,IntrinsicArray,arraySort,RangeErrorCtor,TypeErrorCtor,mathFloor,",
    "isConstructor,construct,toObject,lengthOf,defineElement,requireComparator){",
    "\"use strict\";",
    "var MAX=1048576;",
    "function toInteger(v){if(v===undefined)return 0;var n=+v;if(n!==n)return 0;",
    "if(n===Infinity||n===-Infinity)return n;return n<0?-mathFloor(-n):mathFloor(n);}",
    "return function(magic,a,b){switch(magic){",
    "case 0:{var len=arguments.length-1;var out=isConstructor(this)?construct(this,len):",
    "new IntrinsicArray(len);for(var k=0;k<len;k++)defineElement(out,k,arguments[k+1]);",
    "out.length=len;return out;}",
    "case 1:{var O=toObject(this);var len=lengthOf(O);if(len>MAX)throw new RangeErrorCtor(",
    "\"Invalid array length\");var out=new IntrinsicArray(len);for(var k=0;k<len;k++)",
    "defineElement(out,k,O[len-1-k]);return out;}",
    "case 3:{var argc=arguments.length-1;var O=toObject(this);var len=lengthOf(O);",
    "var rel=toInteger(a);var at=rel<0?rel+len:rel;if(at<0)at=0;else if(at>len)at=len;",
    "var del;if(argc===0)del=0;else if(argc<2)del=len-at;else{var dc=toInteger(b);",
    "var rem=len-at;if(dc<0)dc=0;if(dc>rem)dc=rem;del=dc;}",
    "var itemCount=argc>2?argc-2:0;var newLen=len-del+itemCount;",
    "if(newLen>9007199254740991)throw new TypeErrorCtor(\"Invalid array length\");",
    "if(newLen>MAX)throw new RangeErrorCtor(\"Invalid array length\");",
    "var out=new IntrinsicArray(newLen);var idx=0;for(var k=0;k<at;k++)defineElement(out,idx++,O[k]);",
    "for(var k=3;k<arguments.length;k++)defineElement(out,idx++,arguments[k]);",
    "for(var k=at+del;k<len;k++)defineElement(out,idx++,O[k]);return out;}",
    "default:{var O=toObject(this);var len=lengthOf(O);var rel=toInteger(a);",
    "if(rel<0)rel=rel+len;if(rel<0||rel>=len)throw new RangeErrorCtor(\"invalid array index\");",
    "if(len>MAX)throw new RangeErrorCtor(\"Invalid array length\");",
    "var out=new IntrinsicArray(len);for(var k=0;k<len;k++)defineElement(out,k,k===rel?b:O[k]);",
    "return out;}}};})",
);

#[rustfmt::skip]
pub(super) const SPEC: PreludeSpec = PreludeSpec {
    source: PRELUDE,
    capture: CaptureMode::Paths {
        intrinsics: &INTRINSICS,
        extras: &NATIVES,
    },
    captured: CAPTURED,
    prefix: &[],
    outputs: &[],
    result_name: IMPLEMENTATION,
    result_hidden: true,
};

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn cold_method(
    vm: &mut Vm,
    host: &mut dyn crate::host::HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    SPEC.invoke_magic(vm, host, this, args, magic)
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn install(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, ctor_value: Value, proto_value: Value) {
    let base = vm.enter_roots();
    SPEC.capture(vm, host).expect("Array cold intrinsics");
    let ctor_methods: &[MethodSpec] = &[
        MethodSpec::magic_named("of", cold_method, COLD_OF, 0),
    ];
    install_methods(vm, host, ctor_value, ctor_methods);
    let proto_methods: &[MethodSpec] = &[
        MethodSpec::magic_named("toReversed", cold_method, COLD_TO_REVERSED, 0),
        MethodSpec::magic_named("toSpliced", cold_method, COLD_TO_SPLICED, 2),
        MethodSpec::magic_named("with", cold_method, COLD_WITH, 2),
    ];
    install_methods(vm, host, proto_value, proto_methods);
    vm.exit_roots(base);
}
