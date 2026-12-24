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
    r#"(function(functionCall,asyncIteratorSymbol,iteratorSymbol,IntrinsicArray,ObjectCtor,obje"#,
    r#"ctDefineProperty,objectGetOwnPropertyDescriptor,TypeErrorCtor,mathFloor,globalObjec"#,
    r#"t,isConstructor,isSloppy,con"#,
    r#"structIntrinsic,promiseIntrinsic){"use strict";function invoke(fn,thisArg,a,b,c){switch("#,
    r#"arguments.length){case 2:return functionCall.call(fn,thisArg);case 3:return functionCall"#,
    r#".call(fn,thisArg,a);case 4:return functionCall.call(fn,thisArg,a,b);default:return funct"#,
    r#"ionCall.call(fn,thisArg,a,b,c);}}var intrinsicPromise=null;function promiseCtor(){return"#,
    r#" intrinsicPromise===null?(intrinsicPromise=promiseIntrinsic()):intrinsicPromise;}functio"#,
    r#"n isObject(value){return value!==null&&(typeof value==="object"||typeof value==="functio"#,
    r#"n");}function coerceThisArg(fn,thisArg){if(!isSloppy(fn))return thisArg;if(thisArg===und"#,
    r#"efined||thisArg===null)return globalObject;if(typeof thisArg!=="object"&&typeof thisArg!=="#,
    r#""function")return ObjectCtor(thisArg);return thisArg;}function getMethod(value,key){if(v"#,
    r#"alue===null||value===undefined)throw new TypeErrorCtor("Array.fromAsync cannot convert n"#,
    r#"ull or undefined to object");var method=value[key];if(method===undefined||method===null)"#,
    r#"return undefined;if(typeof method!=="function")throw new TypeErrorCtor("iterator method "#,
    r#"is not callable");return method;}function toLength(value){var number=+value;if(number!=="#,
    r#"number||number<=0)return 0;if(number===Infinity)return 9007199254740991;var integer=math"#,
    r#"Floor(number);return integer>9007199254740991?9007199254740991:integer;}function define"#,
    r#"Element(target,index,value){var key=""+index,existing=invoke(objectGetOwnPropertyDescrip"#,
    r#"tor,ObjectCtor,target,key);if(existing!==undefined&&existing.configurable===false)throw "#,
    r#"new TypeErrorCtor("cannot redefine property");invoke(objectDefineProperty,ObjectCtor,tar"#,
    r#"get,key,{value:value,writable:true,enumerable:true,configurable:true});}function fromAsy"#,
    r#"nc(asyncItems,mapfn,thisArg){var C=this;var PromiseCtor=promiseCtor();return new Promise"#,
    r#"Ctor(function(resolve,reject){var mapping=false;if(mapfn!==undefined){if(typeof mapfn!=="#,
    r#""function"){reject(new TypeErrorCtor("Array.fromAsync mapfn is not callable"));return;}m"#,
    r#"apping=true;}var iterator,nextMethod,A;var iteratorDone=false,hasIterator=false;var k=0,"#,
    r#"len=0,usingSync=false;function schedule(callback){PromiseCtor.resolve(undefined).then(fu"#,
    r#"nction(){try{callback();}catch(error){fail(error);}});}function fail(error){if(!hasItera"#,
    r#"tor||iteratorDone||iterator===undefined){reject(error);return;}var close;iteratorDone=tr"#,
    r#"ue;try{close=iterator.return;if(typeof close!=="function"){reject(error);return;}close=i"#,
    r#"nvoke(close,iterator);}catch(ignored){reject(error);return;}PromiseCtor.resolve(close).t"#,
    r#"hen(function(){reject(error);},function(){reject(error);});}function awaitValue(value,on"#,
    r#"Fulfilled){var settled=false;function succeed(result){if(settled)return;settled=true;sch"#,
    r#"edule(function(){onFulfilled(result);});}function rejectAwait(reason){if(settled)return;"#,
    r#"settled=true;schedule(function(){fail(reason);});}function resolve(current,depth){if(set"#,
    r#"tled)return;if(depth>1024){rejectAwait(new TypeErrorCtor("too much recursion"));return;}"#,
    r#"if(!isObject(current)){succeed(current);return;}var nativePromise=false,then;try{nativeP"#,
    r#"romise=current instanceof PromiseCtor;then=current.then;}catch(error){rejectAwait(error)"#,
    r#";return;}if(typeof then!=="function"){succeed(current);return;}if(nativePromise){try{inv"#,
    r#"oke(then,current,function(resolved){succeed(resolved);},function(reason){rejectAwait(rea"#,
    r#"son);});}catch(error){rejectAwait(error);}return;}schedule(function(){var called=false;f"#,
    r#"unction onResolved(resolved){if(called)return;called=true;resolve(resolved,depth+1);}fun"#,
    r#"ction onRejected(reason){if(called)return;called=true;rejectAwait(reason);}try{invoke(th"#,
    r#"en,current,onResolved,onRejected);}catch(error){onRejected(error);}});}resolve(value,0);"#,
    r#"}function finish(){iteratorDone=true;try{A.length=k;}catch(error){reject(error);return;}"#,
    r#"resolve(A);}function nextStep(){if(hasIterator)iteratorStep();else arrayLikeStep();}func"#,
    r#"tion storeValue(value){try{defineElement(A,k,value);}catch(error){fail(error);return;}k+"#,
    r#"=1;nextStep();}function processValue(value){if(!mapping){storeValue(value);return;}var m"#,
    r#"apped;try{mapped=invoke(mapfn,coerceThisArg(mapfn,thisArg),value,k);}catch(error){fail(e"#,
    r#"rror);return;}awaitValue(mapped,storeValue);}function iteratorStep(){var result;try{resu"#,
    r#"lt=invoke(nextMethod,iterator);}catch(error){fail(error);return;}if(usingSync){if(!isObj"#,
    r#"ect(result)){fail(new TypeErrorCtor("iterator result is not an object"));return;}var don"#,
    r#"e,value;try{done=!!result.done;value=result.value;}catch(error){fail(error);return;}awai"#,
    r#"tValue(value,function(awaited){if(done){finish();return;}processValue(awaited);});return"#,
    r#";}awaitValue(result,function(resolved){if(!isObject(resolved)){fail(new TypeErrorCtor("i"#,
    r#"terator result is not an object"));return;}var done,value;try{done=!!resolved.done;if(!d"#,
    r#"one)value=resolved.value;}catch(error){fail(error);return;}if(done){finish();return;}pro"#,
    r#"cessValue(value);});}function arrayLikeStep(){if(k>=len){finish();return;}var value;try{"#,
    r#"value=asyncItems[k];}catch(error){reject(error);return;}awaitValue(value,processValue);}"#,
    r#"var asyncMethod,syncMethod;try{asyncMethod=getMethod(asyncItems,asyncIteratorSymbol);if("#,
    r#"asyncMethod===undefined)syncMethod=getMethod(asyncItems,iteratorSymbol);}catch(error){re"#,
    r#"ject(error);return;}var isIterable=asyncMethod!==undefined||syncMethod!==undefined;using"#,
    r#"Sync=asyncMethod===undefined&&isIterable;if(isIterable){try{A=isConstructor(C)?construct"#,
    r#"Intrinsic(C):new IntrinsicArray(0);}catch(error){reject(error);return;}try{var iteratorM"#,
    r#"ethod=asyncMethod!==undefined?asyncMethod:syncMethod;iterator=invoke(iteratorMethod,asyn"#,
    r#"cItems);if(!isObject(iterator)){reject(new TypeErrorCtor("iterator is not an object"));r"#,
    r#"eturn;}nextMethod=iterator.next;if(typeof nextMethod!=="function"){reject(new TypeErrorC"#,
    r#"tor("iterator next is not callable"));return;}}catch(error){reject(error);return;}hasIte"#,
    r#"rator=true;iteratorStep();return;}try{len=toLength(asyncItems.length);A=isConstructor(C)"#,
    r#"?constructIntrinsic(C,len):new IntrinsicArray(len);}catch(error){reject(error);return;}a"#,
    r#"rrayLikeStep();});}return fromAsync;})"#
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
