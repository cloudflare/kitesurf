// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameter-mapped `arguments` object selection and semantics.

use alloc::vec;
use alloc::string::ToString;
use alloc::vec::Vec;

use super::compile_source;
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_op};
use crate::value::ChunkId;
use crate::vm::arguments::RESTRICTED_CALLEE;

fn bodies(chunks: &ChunkArena) -> Vec<&ChunkBody> {
    let mut out = Vec::new();
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
            out.push(body);
        }
    }
    out
}

fn body_named<'a>(
    chunks: &'a ChunkArena,
    atoms: &crate::atom::AtomTable,
    name: &str,
) -> &'a ChunkBody {
    bodies(chunks)
        .into_iter()
        .find(|body| atoms.resolve(body.name) == Some(name))
        .unwrap_or_else(|| panic!("chunk named {name} not found"))
}

fn create_arguments_payloads(body: &ChunkBody) -> Vec<u32> {
    let mut out = Vec::new();
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::CreateArguments as u8 {
            out.push(*body.code.get(pc + 1).unwrap_or(&0));
        }
        pc += crate::compiler::instruction_words(word);
    }
    out
}

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let got = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, *expected, "{source}");
    }
}

#[test]
fn payload_cases() {
    let cases: &[(&str, &str, &str)] = &[
        ("function f(a){ return a } f", "f", "none"),
        ("function f(a){ return arguments[0] } f", "f", "none"),
        ("function f(a){ return arguments.length } f", "f", "none"),
        (
            "function f(a){ return [].slice.call(arguments) } f",
            "f",
            "0",
        ),
        (
            "function f(a){ return f.apply(null, arguments) } f",
            "f",
            "none",
        ),
        (
            "function f(a){ return arguments[0] + arguments.length } f",
            "f",
            "none",
        ),
        (
            "function f(a){ a = 2; return arguments[0] } f",
            "f",
            "mapped",
        ),
        (
            "function f(a){ arguments[0] = 2; return a } f",
            "f",
            "mapped",
        ),
        (
            "function f(a){ delete arguments[0]; return a } f",
            "f",
            "mapped",
        ),
        ("function f(a){ return arguments } f", "f", "mapped"),
        ("function f(a){ return g(arguments) } f", "f", "mapped"),
        (
            "function f(a){ return arguments[0] + (() => a = 2)() } f",
            "f",
            "mapped",
        ),
        (
            "function f(a){ eval(\"a = 2\"); return arguments[0] } f",
            "f",
            "mapped",
        ),
        (
            "function f(a){ with ({}) {} return arguments[0] } f",
            "f",
            "mapped",
        ),
        (
            "function f(a){ function h(){ a = 2 } return arguments[0] } f",
            "f",
            "mapped",
        ),
        (
            "function f(a){ return arguments[0] + (function(){ a = 2; return 0 })() } f",
            "f",
            "mapped",
        ),
        (
            "function f(a = 1){ return arguments[0] } f",
            "f",
            "restricted",
        ),
        (
            "function f(...r){ return arguments[0] } f",
            "f",
            "restricted",
        ),
        (
            "function f([a]){ return arguments[0] } f",
            "f",
            "restricted",
        ),
        (
            "function f({ a }){ return arguments[0] } f",
            "f",
            "restricted",
        ),
        (
            "function f(a){ \"use strict\"; return arguments[0] } f",
            "f",
            "none",
        ),
        (
            "function f(a){ var b = function inner(){ a = 2; return arguments[0] } } f",
            "f",
            "none",
        ),
        (
            "function f(a){ var b = function inner(){ a = 2; return arguments[0] } } f",
            "inner",
            "none",
        ),
    ];
    for (source, chunk, expected) in cases {
        let (chunks, atoms, _) = compile_source(source).expect("compile");
        let body = body_named(&chunks, &atoms, chunk);
        let payloads = create_arguments_payloads(body);
        match *expected {
            "none" => assert!(payloads.is_empty(), "{source}: {payloads:?}"),
            "0" => assert_eq!(payloads, vec![0], "{source}"),
            "restricted" => assert_eq!(payloads, vec![RESTRICTED_CALLEE], "{source}"),
            "mapped" => {
                assert_eq!(payloads.len(), 1, "{source}: {payloads:?}");
                assert_eq!(payloads[0] & 1, 1, "{source}: {payloads:?}");
            }
            _ => unreachable!(),
        }
    }
}

const ROWS: &[(&str, &str)] = &[
    (
        r#"function f(a){ a=2; return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ arguments[0]=2; return a } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ var r=arguments; a=3; return r[0] } String(f(1))"#,
        r#"3"#,
    ),
    (
        r#"function f(a){ function inner(){ return arguments[0] } a=4; return inner(9)+","+arguments[0] } String(f(1))"#,
        r#"9,4"#,
    ),
    (
        r#"function f(a){ var r=arguments; return function(){ a=4; return r[0] } } String(f(1)())"#,
        r#"4"#,
    ),
    (
        r#"function f(a){ return (()=>{ a=5; return arguments[0] })() } String(f(1))"#,
        r#"5"#,
    ),
    (
        r#"function f(a){ return (()=>{ arguments[0]=5; return a })() } String(f(1))"#,
        r#"5"#,
    ),
    (
        r#"function f(a){ function h(){ a=6 } h(); return arguments[0] } String(f(1))"#,
        r#"6"#,
    ),
    (
        r#"function f(a){ var g=function(){ a=6 }; g(); return arguments[0] } String(f(1))"#,
        r#"6"#,
    ),
    (
        r#"function f(a){ return {args:arguments, get:()=>a} } var x=f(1); x.args[0]=5; String([x.get(), x.args[0]].join())"#,
        r#"5,5"#,
    ),
    (
        r#"function f(a){ return {args:arguments, set:v=>{a=v}} } var x=f(1); x.args[0]=6; String(x.args[0])"#,
        r#"6"#,
    ),
    (
        r#"function f(a,a){ a=9; return [arguments[0],arguments[1],arguments.length].join() } String(f(1,2))"#,
        r#"1,9,2"#,
    ),
    (
        r#"function f(a,a){ arguments[0]=7; return a } String(f(1,2))"#,
        r#"2"#,
    ),
    (
        r#"function f(a,a){ arguments[1]=7; return a } String(f(1,2))"#,
        r#"7"#,
    ),
    (
        r#"function f(a,b){ a=7; b=8; return [arguments.length,arguments[0],arguments[1],arguments[2]].join() } String(f(1))"#,
        r#"1,7,,"#,
    ),
    (
        r#"function f(a){ a=8; return arguments[1] } String(f(1,9))"#,
        r#"9"#,
    ),
    (
        r#"function f(a){ a=8; return arguments.length } String(f(1,9,10))"#,
        r#"3"#,
    ),
    (
        r#"function f(a){ arguments[2]=11; return a } String(f(1,9))"#,
        r#"1"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); a=2; return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); arguments[0]=2; return a } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); Object.defineProperty(arguments,"0",{value:2}); return a+","+arguments[0] } String(f(1))"#,
        r#"2,2"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); var d=delete arguments[0]; a=2; return [d,arguments[0]].join() } String(f(1))"#,
        r#"false,2"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{value:"foo",writable:true,enumerable:true,configurable:true}); return a+","+arguments[0] } String(f(0))"#,
        r#"foo,foo"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{value:2}); return a+","+arguments[0] } String(f(1))"#,
        r#"2,2"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{writable:false}); a=2; return a+","+arguments[0] } String(f(1))"#,
        r#"2,1"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); a=2; Object.defineProperty(arguments,"0",{writable:false}); a=3; return a+","+arguments[0] } String(f(1))"#,
        r#"3,2"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); return Object.getOwnPropertyDescriptor(arguments,"0").value } var d; String(f(1))"#,
        r#"1"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); a=2; var d=Object.getOwnPropertyDescriptor(arguments,"0"); return [d.value,d.writable,d.enumerable,d.configurable].join() } String(f(1))"#,
        r#"2,true,true,false"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{enumerable:false}); a=3; var d=Object.getOwnPropertyDescriptor(arguments,"0"); return [d.value,d.enumerable,Object.keys(arguments).join("|")].join() } String(f(1))"#,
        r#"3,false,"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{get(){return 7}}); return arguments[0]+","+a } String(f(1))"#,
        r#"7,1"#,
    ),
    (
        r#"function f(a){ Object.defineProperty(arguments,"0",{configurable:false}); try { Object.defineProperty(arguments,"0",{configurable:true}); return "no" } catch(e){ return e.name } } String(f(1))"#,
        r#"TypeError"#,
    ),
    (
        r#"function f(a){ delete arguments[0]; return [arguments.length,arguments[0],a].join() } String(f(1))"#,
        r#"1,,1"#,
    ),
    (
        r#"function f(a){ Object.freeze(arguments); var r; try { arguments[0]=2; r="no" } catch(e){ r=e.name } return [r,a,arguments[0],Object.isFrozen(arguments),Object.isSealed(arguments)].join() } String(f(1))"#,
        r#"no,1,1,true,true"#,
    ),
    (
        r#"function f(a){ Object.seal(arguments); var ok=delete arguments[0]; a=2; return [ok,arguments[0],a,Object.isSealed(arguments),Object.isFrozen(arguments)].join() } String(f(1))"#,
        r#"false,2,2,true,false"#,
    ),
    (
        r#"function f(a){ Object.preventExtensions(arguments); a=2; return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ a=2; return JSON.stringify(arguments) } String(f(1))"#,
        r#"{"0":2}"#,
    ),
    (
        r#"function f(a){ a=2; return JSON.stringify(Object.assign({},arguments)) } String(f(1))"#,
        r#"{"0":2}"#,
    ),
    (
        r#"function f(a){ a=2; return JSON.stringify({...arguments}) } String(f(1))"#,
        r#"{"0":2}"#,
    ),
    (
        r#"function f(a){ a=2; return Object.keys(arguments).join() } String(f(1))"#,
        r#"0"#,
    ),
    (
        r#"function f(a){ a=2; return Object.values(arguments).join() } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ a=2; return Object.entries(arguments).map(e=>e[0]+":"+e[1]).join() } String(f(1))"#,
        r#"0:2"#,
    ),
    (
        r#"function f(a){ a=2; return Reflect.ownKeys(arguments).filter(k=>typeof k==="string").join() } String(f(1))"#,
        r#"0,length,callee"#,
    ),
    (
        r#"function f(a){ a=2; var out=[]; for (var k in arguments) out.push(k); return out.join() } String(f(1))"#,
        r#"0"#,
    ),
    (
        r#"function f(a){ a=2; return ("0" in arguments)+","+Object.prototype.hasOwnProperty.call(arguments,"0")+","+Object.prototype.propertyIsEnumerable.call(arguments,"0") } String(f(1))"#,
        r#"true,true,true"#,
    ),
    (
        r#"function f(a){ a=2; return [...arguments].join() } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ a=2; return Array.from(arguments).join() } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ a=2; return Array.prototype.slice.call(arguments).join() } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ a=2; return [].slice.call(arguments).join("|") } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a,b){ return (function(x,y){return x+y}).apply(null, arguments) } String(f(3,4))"#,
        r#"7"#,
    ),
    (
        r#"function f(a,b){ return Array.prototype.join.call(arguments, "|") } String(f(3,4))"#,
        r#"3|4"#,
    ),
    (
        r#"function f(a){ a=2; return [].concat([]).length+","+Array.prototype.map.call(arguments, x=>x+1).join() } String(f(1))"#,
        r#"0,3"#,
    ),
    (
        r#"function f(a){ a=2; return Reflect.get(arguments,"0") } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ Reflect.set(arguments,"0",4); return a } String(f(1))"#,
        r#"4"#,
    ),
    (
        r#"function f(a){ a=2; return Reflect.getOwnPropertyDescriptor(arguments,"0").value } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ Reflect.defineProperty(arguments,"0",{value:6,writable:true,enumerable:true,configurable:true}); return a } String(f(1))"#,
        r#"6"#,
    ),
    (
        r#"function f(a){ var r=Reflect.deleteProperty(arguments,"0"); return [r,arguments[0],a].join() } String(f(1))"#,
        r#"true,,1"#,
    ),
    (
        r#"function f(a){ a=2; return Object.prototype.toString.call(arguments) } String(f(1))"#,
        r#"[object Arguments]"#,
    ),
    (
        r#"function f(){ return Object.prototype.toString.call(arguments) } String(f(1))"#,
        r#"[object Arguments]"#,
    ),
    (
        r#"function f(a){ eval("a=2"); return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ eval("arguments[0]=2"); return a } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ with({}) { a=2 } return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ a++; return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a,b){ [a,b]=[2,3]; return arguments[0]+","+arguments[1] } String(f(1,9))"#,
        r#"2,3"#,
    ),
    (
        r#"function f(a){ for (a of [2]) {} return arguments[0] } String(f(1))"#,
        r#"2"#,
    ),
    (
        r#"function f(a){ ({x:a} = {x:4}); return arguments[0] } String(f(1))"#,
        r#"4"#,
    ),
    (
        r#"function f(a){ a += 3; return arguments[0] } String(f(1))"#,
        r#"4"#,
    ),
    (
        r#"function f(a){ "use strict"; a=2; return arguments[0] } String(f(1))"#,
        r#"1"#,
    ),
    (
        r#"function f(a){ "use strict"; arguments[0]=2; return a } String(f(1))"#,
        r#"1"#,
    ),
    (
        r#"function f(a=1){ a=2; return [arguments.length,arguments[0]].join() } String(f(5))"#,
        r#"1,5"#,
    ),
    (
        r#"function f(a=1){ arguments[0]=2; return a } String(f(5))"#,
        r#"5"#,
    ),
    (
        r#"function f(a=1){ return [arguments.length,arguments[0]].join() } String(f())"#,
        r#"0,"#,
    ),
    (
        r#"function f(...r){ r[0]=2; return arguments[0] } String(f(1))"#,
        r#"1"#,
    ),
    (
        r#"function f(...r){ arguments[0]=2; return r[0] } String(f(1))"#,
        r#"1"#,
    ),
    (
        r#"function f(...r){ return Array.isArray(arguments[0])+","+arguments[0]+","+r[0] } String(f(1))"#,
        r#"false,1,1"#,
    ),
    (
        r#"function f(a,...r){ return arguments[0]+","+arguments[1] } String(f(1,2))"#,
        r#"1,2"#,
    ),
    (
        r#"function f({x}){ x=2; return arguments[0].x+","+x } String(f({x:1}))"#,
        r#"1,2"#,
    ),
    (
        r#"function f({x}){ arguments[0].x=2; return x } String(f({x:1}))"#,
        r#"1"#,
    ),
    (
        r#"function f([x]){ x=2; return arguments[0][0]+","+x } String(f([1]))"#,
        r#"1,2"#,
    ),
    (
        r#"function f([x]){ arguments[0][0]=2; return x } String(f([1]))"#,
        r#"1"#,
    ),
    (r#"function f(a){ return a*2 } String(f(5))"#, r#"10"#),
    (
        r#"function* g(a){ yield arguments; return a } var it=g(5); var ar=it.next().value; ar[0]=9; var r=it.next(); String(ar[0]+","+r.value)"#,
        r#"9,9"#,
    ),
    (
        r#"function* g(a){ a=7; yield 1; return arguments[0] } var it=g(5); it.next(); String(it.next().value)"#,
        r#"7"#,
    ),
    (
        r#"function* g(a){ var ar=arguments; var x=yield 1; ar[0]=x; yield 2; return a } var it=g(5); it.next(); it.next(9); String(it.next().value)"#,
        r#"9"#,
    ),
    (
        r#"function* g(a){ yield arguments; a=7; return 1 } var it=g(5); var ar=it.next().value; ar[0]=9; String([ar[0],it.next().value].join())"#,
        r#"9,1"#,
    ),
    (
        r#"var expected=[1,3,1], i=0, out=[]; (function(a,b,c){ for (var value of arguments){ a=b; b=c; c=i; out.push(value); i++; } })(1,2,3); String(out.join())"#,
        r#"1,3,1"#,
    ),
];

#[test]
fn mapped_arguments_rows() {
    check(ROWS);
}

#[test]
fn rest_parameters_do_not_alias_arguments() {
    check(&[
        (
            r#"function f(a,...rest){ arguments[0]=1; var seen=rest.join(","); arguments[1]=2; return [a,seen,rest.join(",")].join("|") } f(3,4,5)"#,
            "3|4,5|4,5",
        ),
        (
            r#"function f(a,...rest){ var x=1; return [a,x,rest.join(",")].join("|") } f(3,4,5,6)"#,
            "3|1|4,5,6",
        ),
        (
            r#"function f(...rest){ return rest.join(",") } f(3,4,5)"#,
            "3,4,5",
        ),
        (
            r#"function linked(a){ arguments[0]=9; return a } linked(1)"#,
            "9",
        ),
        (
            r#"function linked(a){ a=9; return arguments[0] } linked(1)"#,
            "9",
        ),
    ]);
}

#[test]
fn mapped_arguments_mark_their_cells_across_gc_zeal() {
    let source = r#"
        function hold(a) { return arguments; }
        var args = hold({ tag: 7 });
        for (let i = 0; i < 300; i++) ({ pad: i, text: "x" + i });
        String(args[0].tag)
    "#;
    assert_eq!(crate::eval_fresh(source).expect("gc zeal"), "7");
    let written = r#"
        function hold(a) { return arguments; }
        var args = hold(1);
        args[0] = { tag: 9 };
        for (let i = 0; i < 300; i++) [i];
        String(args[0].tag)
    "#;
    assert_eq!(crate::eval_fresh(written).expect("gc zeal write"), "9");
}
