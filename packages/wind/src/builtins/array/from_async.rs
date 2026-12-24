// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 `Array.fromAsync`: async/sync iteration and array-like conversion
//! driven by promise reaction jobs.

use super::*;
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeSpec};
use crate::compiler::bytecode::ChunkFlags;
use crate::heap::ObjectKind;
use crate::vm::value_is_constructor;

/// Where the values of `INTRINSICS` and the natives wait for the first call.
const CAPTURED: &str = "\0ks_array_from_async_captured";
const IMPLEMENTATION: &str = "\0ks_array_from_async_impl";

/// The first parameters of the prelude, as paths from the global object. They are read while the
/// realm is built, because a page can replace all of them before it calls `Array.fromAsync`.
const INTRINSICS: [&[&str]; 10] = [
    &["Function", "prototype", "call"],
    &["Symbol", "asyncIterator"],
    &["Symbol", "iterator"],
    &["Array"],
    &["Object"],
    &["Object", "defineProperty"],
    &["Object", "getOwnPropertyDescriptor"],
    &["TypeError"],
    &["Math", "floor"],
    &["globalThis"],
];

const FROM_ASYNC_PRELUDE: &str = concat!(
    r#"(function(E,am,an,X,N,ao,ap,i,aq,ar,Y,as,Z,at){"use strict";var h;var v="function";var a"#,
    r#"F="iterator result is not an object";function l(s,f,a,b,c){switch(arguments.length){case"#,
    r#" 2:return E.call(s,f);case 3:return E.call(s,f,a);case 4:return E.call(s,f,a,b);default:"#,
    r#"return E.call(s,f,a,b,c);}}var O=null;function au(){return O===null?(O=at()):O;}function"#,
    r#" F(e){return e!==null&&(typeof e==="object"||typeof e===v);}function av(s,f){if(!as(s))r"#,
    r#"eturn f;if(f===h||f===null)return ar;if(typeof f!=="object"&&typeof f!==v)return N(f);re"#,
    r#"turn f;}function _(e,G){if(e===null||e===h)throw new i("Array.fromAsync cannot convert n"#,
    r#"ull or undefined to object");var H=e[G];if(H===h||H===null)return h;if(typeof H!==v)thro"#,
    r#"w new i("iterator method is not callable");return H;}function aw(e){var w=+e;if(w!==w||w"#,
    r#"<=0)return 0;if(w===Infinity)return 9007199254740991;var $=aq(w);return $>90071992547409"#,
    r#"91?9007199254740991:$;}function ax(aa,ay,e){var G=""+ay,ab=l(ap,N,aa,G);if(ab!==h&&ab.co"#,
    r#"nfigurable===false)throw new i("cannot redefine property");l(ao,N,aa,G,{value:e,writable"#,
    r#":true,enumerable:true,configurable:true});}function fromAsync(x,I,f){var C=this;var J=au"#,
    r#"();return new J(function(t,g){var ac=false;if(I!==h){if(typeof I!==v){g(new i("Array.fro"#,
    r#"mAsync mapfn is not callable"));return;}ac=true;}var n,P,A;var Q=false,R=false;var k=0,K"#,
    r#"=0,ad=false;function S(az){J.resolve(h).then(function(){try{az();}catch(d){j(d);}});}fun"#,
    r#"ction j(d){if(!R||Q||n===h){g(d);return;}var y;Q=true;try{y=n.return;if(typeof y!==v){g("#,
    r#"d);return;}y=l(y,n);}catch(aG){g(d);return;}J.resolve(y).then(function(){g(d);},function"#,
    r#"(){g(d);});}function L(e,aA){var z=false;function T(o){if(z)return;z=true;S(function(){a"#,
    r#"A(o);});}function B(D){if(z)return;z=true;S(function(){j(D);});}function t(p,ae){if(z)re"#,
    r#"turn;if(ae>1024){B(new i("too much recursion"));return;}if(!F(p)){T(p);return;}var af=fa"#,
    r#"lse,q;try{af=p instanceof J;q=p.then;}catch(d){B(d);return;}if(typeof q!==v){T(p);return"#,
    r#";}if(af){try{l(q,p,function(r){T(r);},function(D){B(D);});}catch(d){B(d);}return;}S(func"#,
    r#"tion(){var M=false;function aB(r){if(M)return;M=true;t(r,ae+1);}function ag(D){if(M)retu"#,
    r#"rn;M=true;B(D);}try{l(q,p,aB,ag);}catch(d){ag(d);}});}t(e,0);}function U(){Q=true;try{A."#,
    r#"length=k;}catch(d){g(d);return;}t(A);}function aC(){if(R)aj();else ak();}function ah(e){"#,
    r#"try{ax(A,k,e);}catch(d){j(d);return;}k+=1;aC();}function V(e){if(!ac){ah(e);return;}var "#,
    r#"ai;try{ai=l(I,av(I,f),e,k);}catch(d){j(d);return;}L(ai,ah);}function aj(){var o;try{o=l("#,
    r#"P,n);}catch(d){j(d);return;}if(ad){if(!F(o)){j(new i(aF));return;}var m,e;try{m=!!o.done"#,
    r#";e=o.value;}catch(d){j(d);return;}L(e,function(aD){if(m){U();return;}V(aD);});return;}L("#,
    r#"o,function(r){if(!F(r)){j(new i(aF));return;}var m,e;try{m=!!r.done;if(!m)e=r.value;}cat"#,
    r#"ch(d){j(d);return;}if(m){U();return;}V(e);});}function ak(){if(k>=K){U();return;}var e;t"#,
    r#"ry{e=x[k];}catch(d){g(d);return;}L(e,V);}var u,W;try{u=_(x,am);if(u===h)W=_(x,an);}catch"#,
    r#"(d){g(d);return;}var al=u!==h||W!==h;ad=u===h&&al;if(al){try{A=Y(C)?Z(C):new X(0);}catch"#,
    r#"(d){g(d);return;}try{var aE=u!==h?u:W;n=l(aE,x);if(!F(n)){g(new i("iterator is not an ob"#,
    r#"ject"));return;}P=n.next;if(typeof P!==v){g(new i("iterator next is not callable"));retu"#,
    r#"rn;}}catch(d){g(d);return;}R=true;aj();return;}try{K=aw(x.length);A=Y(C)?Z(C,K):new X(K)"#,
    r#";}catch(d){g(d);return;}ak();});}return fromAsync;})"#
);

#[rustfmt::skip]
const FROM_ASYNC_NATIVES: [PreludeExtra; 4] = [
    PreludeExtra::Native("isConstructor", from_async_is_constructor),
    PreludeExtra::Native("isSloppy", from_async_is_sloppy),
    PreludeExtra::Native("construct", from_async_construct),
    PreludeExtra::Native("intrinsicPromise", from_async_intrinsic_promise),
];

#[rustfmt::skip]
const FROM_ASYNC_SPEC: PreludeSpec = PreludeSpec {
    source: FROM_ASYNC_PRELUDE,
    capture: CaptureMode::Paths {
        intrinsics: &INTRINSICS,
        extras: &FROM_ASYNC_NATIVES,
    },
    captured: CAPTURED,
    prefix: &[],
    outputs: &[],
    result_name: IMPLEMENTATION,
    result_hidden: true,
};

#[optimize(size)]
fn from_async_is_constructor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    Ok(if value_is_constructor(vm, arg(args, 0)) {
        TRUE
    } else {
        FALSE
    })
}

#[optimize(size)]
fn from_async_is_sloppy(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = arg(args, 0);
    let sloppy = value.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Closure {
            return false;
        }
        let Some(chunk) = vm
            .heap
            .closures
            .get_raw(header.payload as u32)
            .and_then(|data| data.chunk)
        else {
            return false;
        };
        vm.chunks
            .get(chunk)
            .and_then(|entry| entry.flags())
            .is_some_and(|flags| !flags.has(ChunkFlags::STRICT))
    });
    Ok(if sloppy { TRUE } else { FALSE })
}

#[optimize(size)]
fn from_async_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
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

#[optimize(size)]
fn from_async_intrinsic_promise(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    vm.intrinsics
        .promise
        .ctor
        .map(Value::from_object)
        .ok_or_else(|| err(ErrorKind::TypeError, "Promise constructor is missing"))
}

#[rustfmt::skip]
#[optimize(size)]
pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor_value: Value) {
    let base = vm.enter_roots();
    FROM_ASYNC_SPEC.capture(vm, host).expect("Array.fromAsync intrinsics");
    let from_async_atom = vm.atoms.intern("fromAsync");
    method(vm, host, ctor_value, "fromAsync", array_from_async);
    if let Ok(func) = get_property(vm, host, ctor_value, from_async_atom) {
        crate::builtins::object::set_function_meta(vm, func, "fromAsync", 1);
    }
    vm.exit_roots(base);
}

#[rustfmt::skip]
#[optimize(size)]
fn array_from_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        let implementation = FROM_ASYNC_SPEC.ensure(vm, host)?;
        vm.root_temp(implementation);
        vm.call_value(implementation, this, args, host)
    })
}

#[cfg(test)]
mod tests {
    use crate::Engine;

    #[test]
    fn from_async_closes_sync_iterator_with_return_and_captures_intrinsics() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                r#"
                var closeCall = "none";
                var iterable = {
                  [Symbol.iterator]: function() {
                    return {
                      next: function() { return { done: false, value: 1 }; },
                      throw: function() { closeCall = "throw"; return {}; },
                      return: function() { closeCall = "return"; return {}; }
                    };
                  }
                };
                var rejectMessage = "";
                Array.fromAsync(iterable, function() { throw new Error("boom"); })
                  .catch(function(error) { rejectMessage = error.message; });
            "#,
            )
            .expect("sync iterator close");
        assert_eq!(
            engine
                .eval_script("closeCall + ':' + rejectMessage")
                .expect("close result"),
            "return:boom"
        );
        let mut poisoned = Engine::new().expect("engine");
        poisoned
            .eval_script(
                r#"
                var promiseResult = "pending";
                globalThis.Promise = function() { throw new Error("poisoned Promise"); };
                Reflect.construct = function() { throw new Error("poisoned Reflect"); };
                class Sub extends Array {}
                Array.fromAsync([1, 2]).then(function(items) {
                  promiseResult = items.join(",");
                });
                Array.fromAsync.call(Sub, [3, 4]).then(function(items) {
                  promiseResult += "|" + items.join(",");
                });
            "#,
            )
            .expect("poisoned intrinsics");
        assert_eq!(
            poisoned
                .eval_script("promiseResult")
                .expect("intrinsic results"),
            "1,2|3,4"
        );
    }

    /// Runs `setup` before the first call, which is when the implementation is compiled.
    fn result_after(setup: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(&format!(
                "var out = 'pending'; {setup}; \
                 Array.fromAsync({{ length: 2, 0: 'a', 1: 'b' }}, function (x) {{ return x + 1; }}) \
                   .then(function (v) {{ out = v.join() + Array.isArray(v); }}, \
                         function (e) {{ out = 'rejected ' + e; }});"
            ))
            .expect("call");
        engine.eval_script("out").expect("result")
    }

    #[test]
    fn the_first_call_uses_the_intrinsics_of_the_fresh_realm() {
        let expected = "a1,b1true";
        assert_eq!(result_after(""), expected);
        for setup in [
            "Object.defineProperty = function () { throw 1 }",
            "Object.getOwnPropertyDescriptor = function () { throw 1 }",
            "globalThis.Object = globalThis.TypeError = null",
            "globalThis.Symbol = {}",
            "globalThis.Function = null",
            "var FA = Array.fromAsync; globalThis.Array = { fromAsync: FA, isArray: Array.isArray }",
        ] {
            assert_eq!(result_after(setup), expected, "{setup}");
        }
    }

    #[test]
    fn late_engine_code_stays_out_of_page_stack_traces() {
        let mut engine = Engine::new().expect("engine");
        let source = "var stack; function mapper() { stack = new Error('x').stack; } \
                      function page() { Array.fromAsync([1], mapper); } page();";
        engine.eval_script(source).expect("call");
        let stack = engine.eval_script("stack").expect("stack");
        assert!(stack.contains("mapper"), "{stack}");
        for hidden in ["invoke", "awaitValue", "processValue", "nextStep"] {
            assert!(!stack.contains(hidden), "{hidden} in {stack}");
        }
        let later = engine
            .eval_script("(function visible() { return new Error('y').stack })()")
            .expect("later page code");
        assert!(later.contains("visible"), "{later}");
    }
}
