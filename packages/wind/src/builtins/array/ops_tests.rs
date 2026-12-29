// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn failure(source: &str) -> ErrorKind {
    crate::eval_fresh(source).expect_err("expected error").kind
}

#[test]
#[rustfmt::skip]
fn index_of_respects_length_change_and_proxy_has() {
    let rows: &[(&str, &str)] = &[
        ("(function(){var log=[];var arr=[1,null,3];Object.setPrototypeOf(arr,new Proxy(Array.prototype,new Proxy({has:function(t,pk){log.push('Has:'+String(pk));return Reflect.has(t,pk)}},{get:function(t,pk,r){if(pk in t)return Reflect.get(t,pk,r);throw new Error('Unexpected trap '+String(pk))}})));Array.prototype.indexOf.call(arr,100,{valueOf:function(){arr.length=0;return 0}});return log.join(',')})()", "Has:0,Has:1,Has:2"),
        ("(function(){var log=[];var arr=[5,undefined,7];Object.setPrototypeOf(arr,new Proxy(Array.prototype,new Proxy({has:function(t,pk){log.push('Has:'+String(pk));return Reflect.has(t,pk)}},{get:function(t,pk,r){if(pk in t)return Reflect.get(t,pk,r);throw new Error('trap')}})));Array.prototype.lastIndexOf.call(arr,100,{valueOf:function(){arr.length=0;return 2}});return log.join(',')})()", "Has:2,Has:1,Has:0"),
        ("[1,2,3].indexOf(2)+'|'+[1,2,3].lastIndexOf(2)+'|'+[1,2,3].includes(2)+'|'+[1,2,3].indexOf(9)", "1|1|true|-1"),
        ("(function(){var a=[1,2,3];var r=a.indexOf(3,{valueOf:function(){a.length=1;return 0}});return r+'|'+a.indexOf(1)})()", "-1|0"),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn array_iterator_next_checks_typed_array_bounds() {
    let throwing = [
        "var rab=new ArrayBuffer(16,{maxByteLength:32});var ta=new Int32Array(rab,0,4);\
         var it=Array.prototype.keys.call(ta);it.next();rab.resize(8);it.next()",
        "var rab=new ArrayBuffer(16,{maxByteLength:32});var ta=new Int32Array(rab,0,4);\
         rab.resize(8);var it=Array.prototype.values.call(ta);it.next()",
        "var b=new ArrayBuffer(8);var ta=new Int32Array(b);\
         var it=Array.prototype.keys.call(ta);b.transfer();it.next()",
    ];
    for src in throwing {
        assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
    }
    let returning = [
        (
            "var rab=new ArrayBuffer(16,{maxByteLength:32});var w=new Int32Array(rab);\
             w.set([0,2,4,6]);var ta=new Int32Array(rab);var out=[];\
             for(var v of Array.prototype.values.call(ta)){out.push(v);\
             if(out.length===2)rab.resize(12);}out.join(',')",
            "0,2,4",
        ),
        (
            "var rab=new ArrayBuffer(16,{maxByteLength:32});var w=new Int32Array(rab);\
             w.set([0,2,4,6]);var ta=new Int32Array(rab);var out=[];\
             for(var p of Array.prototype.entries.call(ta)){out.push(p[0]+':'+p[1]);\
             if(out.length===2)rab.resize(12);}out.join(',')",
            "0:0,1:2,2:4",
        ),
        (
            "var rab=new ArrayBuffer(16,{maxByteLength:32});var ta=new Int32Array(rab,0,4);\
             ta.set([1,2,3,4]);Array.from(Array.prototype.keys.call(ta)).join(',')",
            "0,1,2,3",
        ),
        (
            "Array.from(Array.prototype.keys.call(new DataView(new ArrayBuffer(8)))).length",
            "0",
        ),
        ("[1,2,3].keys().next().value", "0"),
    ];
    for (src, expected) in returning {
        assert_eq!(eval(src), expected, "{src}");
    }
}

#[test]
fn dense_slice_and_splice_keep_results_for_int_double_and_mixed_arrays() {
    let source = "(() => { const kinds = [[1, 2, 3, 4], [1.5, 2.5, 3.5, 4.5], [1, 2.5, 'x', 4]]; \
        return kinds.map((a) => a.slice(1, 3).join() + '|' + a.splice(1, 1, 9).join() + '|' + \
        a.join()).join(';'); })()";
    assert_eq!(
        eval(source),
        "2,3|2|1,9,3,4;2.5,3.5|2.5|1.5,9,3.5,4.5;2.5,x|2.5|1,9,x,4"
    );
}

#[test]
fn splice_and_join_keep_materialization_and_output_bounds() {
    let wide = "var a = []; a.length = 1048577; a.splice(0, 1048577).length";
    assert_eq!(crate::eval_fresh(wide).expect("eval"), "1048577");
    let sliced = "Array.prototype.slice.call({ length: 1048577 }, 0, 1048577).length";
    assert_eq!(crate::eval_fresh(sliced).expect("eval"), "1048577");
    assert_eq!(
        eval("var a = [1, 2, 3, 4]; a.splice(1, 2).join(',') + '|' + a.join(',')"),
        "2,3|1,4"
    );
    assert_eq!(eval("new Uint8Array([1, 2, 3]).join('-')"), "1-2-3");
    assert_eq!(
        eval("['a', 'b', 'c', 'd'].join(',') + '|' + [1, 2, 3].join('')"),
        "a,b,c,d|123"
    );
}

#[test]
fn sparse_hole_probing_does_not_intern_index_atoms() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var sparse = []; sparse.length = 400; sparse[399] = 1; \
             function scan() { Array.prototype.indexOf.call(sparse, 2); \
             Array.prototype.reverse.call(sparse); }",
        )
        .expect("setup");
    let before = engine.realm().vm.atoms.len();
    engine.eval_script("scan()").expect("scan");
    assert_eq!(engine.realm().vm.atoms.len(), before);
    assert_eq!(
        engine
            .eval_script(
                "Array.prototype[7] = 'p'; var hit = Array.prototype.indexOf.call(sparse, 'p'); \
                 delete Array.prototype[7]; hit"
            )
            .expect("prototype"),
        "7"
    );
}

#[test]
fn splice_rejects_a_delete_count_past_the_spec_array_limit() {
    let huge = "var flag=false,o={length:9007199254740991};Object.defineProperty(o,'0',{get:function(){flag=true;return 1}});try{Array.prototype.splice.call(o,0);'none'}catch(e){e.name+'|'+e.message+'|'+flag}";
    assert_eq!(
        crate::eval_fresh(huge).expect("huge splice"),
        "RangeError|Invalid array length|false"
    );
    assert_eq!(
        eval(
            "(function(){var o={0:'a',1:'b',length:2};var r=Array.prototype.splice.call(o,0,1);return r.join()+o[0]+o.length})()"
        ),
        "ab1"
    );
}

fn full_gc(
    vm: &mut crate::vm::Vm,
    host: &mut dyn crate::host::HostHooks<crate::vm::Vm>,
    _this: crate::value::Value,
    _args: &[crate::value::Value],
) -> Result<crate::value::Value, crate::error::JsError> {
    vm.collect_garbage(host);
    Ok(crate::value::Value::UNDEFINED)
}

const REUSE: &str = "function reuse() {
    full();
    const junk = [];
    for (let i = 0; i < 64; i++) junk.push({ junk: i }, () => i, [i]);
    return junk.length;
}";

#[test]
fn splice_keeps_a_species_value_while_the_proxy_trap_getter_runs() {
    // The getter returns the object without storing it, so only splice_generic's local
    // holds it when the species proxy's `get defineProperty` runs reuse().
    let source = r#"
        const src = [0];
        Object.defineProperty(src, 0, { get() { return { tag: 'kept' }; } });
        let leaked;
        src.constructor = {
            [Symbol.species]: function () {
                return new Proxy({}, {
                    get defineProperty() {
                        reuse();
                        return (t, k, d) => { if (k === '0') leaked = d.value; return true; };
                    },
                });
            },
        };
        src.splice(0, 1);
        return String(leaked && leaked.tag);
    "#;
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("full");
    let full = vm.register_native(atom, full_gc as crate::vm::NativeFnPtr);
    vm.declare_global(atom, full, true);
    engine
        .eval_script(&format!("{REUSE}; 0"))
        .expect("reuse helper");
    let wrapped = format!("(() => {{ try {{ {source} }} catch (e) {{ return 'threw ' + e }} }})()");
    assert_eq!(engine.eval_script(&wrapped).expect("eval"), "kept");
}
