// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold Array methods self-hosted in one lazy prelude behind one magic native.

use crate::builtins::meta::{MethodSpec, install_methods};
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeSpec};
use crate::builtins::{FALSE, R, TRUE, arg, err, with_roots};
use crate::compiler::bytecode::ChunkFlags;
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::value::Value;
use crate::vm::Vm;

const CAPTURED: &str = "\0ks_array_cold_captured";
const IMPLEMENTATION: &str = "\0ks_array_cold_impl";
const COLD_OF: u16 = 0;
const COLD_TO_REVERSED: u16 = 1;
const COLD_TO_SPLICED: u16 = 3;
const COLD_WITH: u16 = 4;
const COLD_FLAT: u16 = 5;
const COLD_FROM_ASYNC: u16 = 6;

#[rustfmt::skip]
const INTRINSICS: [&[&str]; 9] = [
    &["Function", "prototype", "call"],
    &["Array"],
    &["RangeError"],
    &["TypeError"],
    &["Math", "floor"],
    &["Symbol", "asyncIterator"],
    &["Symbol", "iterator"],
    &["Object"],
    &["globalThis"],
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
fn cold_is_array(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    Ok(if super::is_array_value(vm, host, arg(args, 0))? { TRUE } else { FALSE })
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_species_create(vm: &mut Vm, host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let source = arg(args, 0);
    let len = super::to_length(vm, host, arg(args, 1))?;
    Ok(super::generic::species_create(vm, host, source, len)?.unwrap_or(Value::UNDEFINED))
}

#[optimize(size)]
fn cold_is_sloppy(
    vm: &mut Vm,
    _host: &mut dyn crate::host::HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = arg(args, 0);
    let sloppy = value.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Closure {
            return false;
        }
        let Some(chunk) = crate::vm::upvalue::closure_chunk(header) else {
            return false;
        };
        vm.chunk_flags(chunk)
            .is_some_and(|flags| !flags.has(ChunkFlags::STRICT))
    });
    Ok(if sloppy { TRUE } else { FALSE })
}

#[rustfmt::skip]
#[optimize(size)]
fn cold_promise_intrinsic(vm: &mut Vm, _host: &mut dyn crate::host::HostHooks<Vm>, _this: Value, _args: &[Value]) -> R<Value> {
    vm.intrinsics.promise.ctor.map(Value::from_object).ok_or_else(|| err(ErrorKind::TypeError, "Promise constructor is missing"))
}

#[rustfmt::skip]
pub(super) const NATIVES: &[PreludeExtra] = &[
    PreludeExtra::Native("isConstructor", cold_is_constructor),
    PreludeExtra::Native("construct", cold_construct),
    PreludeExtra::Native("toObject", cold_to_object),
    PreludeExtra::Native("lengthOf", cold_length_of),
    PreludeExtra::Native("defineElement", cold_define_element),
    PreludeExtra::Native("isArray", cold_is_array),
    PreludeExtra::Native("speciesCreate", cold_species_create),
    PreludeExtra::Native("isSloppy", cold_is_sloppy),
    PreludeExtra::Native("promiseIntrinsic", cold_promise_intrinsic),
];

#[rustfmt::skip]
const PRELUDE: &str = concat!(
    "(function(functionCall,IntrinsicArray,RangeErrorCtor,TypeErrorCtor,mathFloor,",
    "asyncIteratorSymbol,iteratorSymbol,ObjectCtor,globalObject,isConstructor,construct,toObject,",
    "lengthOf,defineElement,isArray,speciesCreate,isSloppy,promiseIntrinsic){",
    "\"use strict\";",
    "var MAX=1048576;",
    "function toInteger(v){if(v===undefined)return 0;var n=+v;if(n!==n)return 0;",
    "if(n===Infinity||n===-Infinity)return n;return n<0?-mathFloor(-n):mathFloor(n);}",
    r#"function invoke(fn,thisArg,a,b,c){switch("#,
    r#"arguments.length){case 2:return functionCall.call(fn,thisArg);case 3:return functionCall"#,
    r#".call(fn,thisArg,a);case 4:return functionCall.call(fn,thisArg,a,b);default:return funct"#,
    r#"ionCall.call(fn,thisArg,a,b,c);}}var cachedPromise=null;function promiseCtor(){return cach"#,
    r#"edPromise===null?(cachedPromise=promiseIntrinsic()):cachedPromise;}functio"#,
    r#"n isObject(value){return value!==null&&(typeof value==="object"||typeof value==="functio"#,
    r#"n");}function coerceThisArg(fn,thisArg){if(!isSloppy(fn))return thisArg;if(thisArg===und"#,
    r#"efined||thisArg===null)return globalObject;if(typeof thisArg!=="object"&&typeof thisArg!=="#,
    r#""function")return ObjectCtor(thisArg);return thisArg;}function getMethod(value,key){if(v"#,
    r#"alue===null||value===undefined)throw new TypeErrorCtor("Array.fromAsync cannot convert n"#,
    r#"ull or undefined to object");var method=value[key];if(method===undefined||method===null)"#,
    r#"return undefined;if(typeof method!=="function")throw new TypeErrorCtor("iterator method "#,
    r#"is not callable");return method;}function toLength(value){var n=toInteger(value);return n<=0?"#,
    r#"0:n>9007199254740991?9007199254740991:n;}function fromAsy"#,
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
    r#"Sync=asyncMethod===undefined&&isIterable;if(isIterable){try{A=isConstructor(C)?construct(C"#,
    r#"):new IntrinsicArray(0);}catch(error){reject(error);return;}try{var iteratorM"#,
    r#"ethod=asyncMethod!==undefined?asyncMethod:syncMethod;iterator=invoke(iteratorMethod,asyn"#,
    r#"cItems);if(!isObject(iterator)){reject(new TypeErrorCtor("iterator is not an object"));r"#,
    r#"eturn;}nextMethod=iterator.next;if(typeof nextMethod!=="function"){reject(new TypeErrorC"#,
    r#"tor("iterator next is not callable"));return;}}catch(error){reject(error);return;}hasIte"#,
    r#"rator=true;iteratorStep();return;}try{len=toLength(asyncItems.length);A=isConstructor(C)"#,
    r#"?construct(C,len):new IntrinsicArray(len);}catch(error){reject(error);return;}a"#,
    r#"rrayLikeStep();});}"#,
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
    "case 5:{var O=toObject(this);var len=lengthOf(O);",
    "var d=a===undefined?1:toInteger(a);if(d<0)d=0;",
    "var target=speciesCreate(O,0);var out=target===undefined?new IntrinsicArray(0):target;",
    "var count=0;var stack=[[O,len,d,0]];while(stack.length){var top=stack[stack.length-1];",
    "if(top[3]>=top[1]){stack.pop();continue;}var i=top[3]++;var src=top[0],rem=top[2];",
    "if(!(i in src))continue;var el=src[i];if(rem>0&&isArray(el)){stack.push([el,lengthOf(el),",
    "rem-1,0]);}else{defineElement(out,count++,el);}}return out;}",
    "case 6:{return invoke(fromAsync,this,a,b,arguments[3]);}",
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
        MethodSpec::magic_named("fromAsync", cold_method, COLD_FROM_ASYNC, 1),
    ];
    install_methods(vm, host, ctor_value, ctor_methods);
    let proto_methods: &[MethodSpec] = &[
        MethodSpec::magic_named("toReversed", cold_method, COLD_TO_REVERSED, 0),
        MethodSpec::magic_named("toSpliced", cold_method, COLD_TO_SPLICED, 2),
        MethodSpec::magic_named("with", cold_method, COLD_WITH, 2),
        MethodSpec::magic_named("flat", cold_method, COLD_FLAT, 0),
    ];
    install_methods(vm, host, proto_value, proto_methods);
    vm.exit_roots(base);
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
