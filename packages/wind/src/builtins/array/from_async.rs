// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 `Array.fromAsync`: async/sync iteration and array-like conversion
//! driven by promise reaction jobs.

use super::*;
use crate::compiler::bytecode::ChunkFlags;
use crate::heap::ObjectKind;
use crate::builtins::{array_get, install::evaluate_late_builtin};
use crate::vm::{NativeFnPtr, value_is_constructor};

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

const FROM_ASYNC_PRELUDE: &str = r#"(function(
  functionCall, asyncIteratorSymbol, iteratorSymbol, IntrinsicArray, ObjectCtor,
  objectDefineProperty, objectGetOwnPropertyDescriptor, TypeErrorCtor,
  mathFloor, globalObject, isConstructor, isSloppy, constructIntrinsic, promiseIntrinsic
) {
  "use strict";
  function invoke(fn, thisArg, first, second, third) {
    switch (arguments.length) {
      case 2:
        return functionCall.call(fn, thisArg);
      case 3:
        return functionCall.call(fn, thisArg, first);
      case 4:
        return functionCall.call(fn, thisArg, first, second);
      default:
        return functionCall.call(fn, thisArg, first, second, third);
    }
  }
  var intrinsicPromise = null;
  function promiseCtor() {
    if (intrinsicPromise === null) {
      intrinsicPromise = promiseIntrinsic();
    }
    return intrinsicPromise;
  }
  function isObject(value) {
    return value !== null && (typeof value === "object" || typeof value === "function");
  }
  function coerceThisArg(fn, thisArg) {
    if (!isSloppy(fn)) {
      return thisArg;
    }
    if (thisArg === undefined || thisArg === null) {
      return globalObject;
    }
    if (typeof thisArg !== "object" && typeof thisArg !== "function") {
      return ObjectCtor(thisArg);
    }
    return thisArg;
  }
  function getMethod(value, key) {
    if (value === null || value === undefined) {
      throw new TypeErrorCtor("Array.fromAsync cannot convert null or undefined to object");
    }
    var method = value[key];
    if (method === undefined || method === null) {
      return undefined;
    }
    if (typeof method !== "function") {
      throw new TypeErrorCtor("iterator method is not callable");
    }
    return method;
  }
  function toLength(value) {
    var number = +value;
    if (number !== number || number <= 0) {
      return 0;
    }
    if (number === Infinity) {
      return 9007199254740991;
    }
    var integer = mathFloor(number);
    return integer > 9007199254740991 ? 9007199254740991 : integer;
  }
  function arrayLikeLength(value) {
    return toLength(value.length);
  }
  function defineElement(target, index, value) {
    var key = "" + index;
    var existing = invoke(objectGetOwnPropertyDescriptor, ObjectCtor, target, key);
    if (existing !== undefined && existing.configurable === false) {
      throw new TypeErrorCtor("cannot redefine property");
    }
    invoke(objectDefineProperty, ObjectCtor, target, key, {
      value: value,
      writable: true,
      enumerable: true,
      configurable: true
    });
  }
  function fromAsync(asyncItems, mapfn, thisArg) {
    var C = this;
    var PromiseCtor = promiseCtor();
    return new PromiseCtor(function(resolve, reject) {
      var mapping = false;
      if (mapfn !== undefined) {
        if (typeof mapfn !== "function") {
          reject(new TypeErrorCtor("Array.fromAsync mapfn is not callable"));
          return;
        }
        mapping = true;
      }
      var usingAsync = false;
      var usingSync = false;
      var iterator;
      var nextMethod;
      var iteratorDone = false;
      var hasIterator = false;
      var A;
      var k = 0;
      var len = 0;

      function schedule(callback) {
        PromiseCtor.resolve(undefined).then(function() {
          try {
            callback();
          } catch (error) {
            fail(error);
          }
        });
      }

      function fail(error) {
        if (!hasIterator || iteratorDone || iterator === undefined) {
          reject(error);
          return;
        }
        iteratorDone = true;
        var returnMethod;
        try {
          returnMethod = iterator.return;
        } catch (ignored) {
          reject(error);
          return;
        }
        if (returnMethod === undefined || returnMethod === null) {
          reject(error);
          return;
        }
        if (typeof returnMethod !== "function") {
          reject(error);
          return;
        }
        var closeResult;
        try {
          closeResult = invoke(returnMethod, iterator);
        } catch (ignored) {
          reject(error);
          return;
        }
        PromiseCtor.resolve(closeResult).then(function() {
          reject(error);
        }, function() {
          reject(error);
        });
      }

      function awaitValue(value, onFulfilled) {
        var settled = false;
        function succeed(result) {
          if (settled) {
            return;
          }
          settled = true;
          schedule(function() {
            onFulfilled(result);
          });
        }
        function rejectAwait(reason) {
          if (settled) {
            return;
          }
          settled = true;
          schedule(function() {
            fail(reason);
          });
        }
        function resolve(current, depth) {
          if (settled) {
            return;
          }
          if (depth > 1024) {
            rejectAwait(new TypeErrorCtor("too much recursion"));
            return;
          }
          if (current !== null && (typeof current === "object" || typeof current === "function")) {
            var nativePromise = false;
            try {
              nativePromise = current instanceof PromiseCtor;
            } catch (error) {
              rejectAwait(error);
              return;
            }
            var then;
            try {
              then = current.then;
            } catch (error) {
              rejectAwait(error);
              return;
            }
            if (typeof then === "function") {
              if (nativePromise) {
                try {
                  invoke(then, current, function(resolved) {
                    succeed(resolved);
                  }, function(reason) {
                    rejectAwait(reason);
                  });
                } catch (error) {
                  rejectAwait(error);
                }
                return;
              }
              schedule(function() {
                var called = false;
                function onResolved(resolved) {
                  if (called) {
                    return;
                  }
                  called = true;
                  resolve(resolved, depth + 1);
                }
                function onRejected(reason) {
                  if (called) {
                    return;
                  }
                  called = true;
                  rejectAwait(reason);
                }
                try {
                  invoke(then, current, onResolved, onRejected);
                } catch (error) {
                  onRejected(error);
                }
              });
              return;
            }
            succeed(current);
            return;
          }
          succeed(current);
        }
        resolve(value, 0);
      }

      function finish() {
        iteratorDone = true;
        try {
          A.length = k;
        } catch (error) {
          reject(error);
          return;
        }
        resolve(A);
      }

      function storeValue(value) {
        try {
          defineElement(A, k, value);
        } catch (error) {
          fail(error);
          return;
        }
        k += 1;
        nextStep();
      }

      function processIteratorValue(value) {
        if (!mapping) {
          storeValue(value);
          return;
        }
        var mapped;
        try {
          mapped = invoke(mapfn, coerceThisArg(mapfn, thisArg), value, k);
        } catch (error) {
          fail(error);
          return;
        }
        awaitValue(mapped, storeValue);
      }

      function iteratorStep() {
        var result;
        try {
          result = invoke(nextMethod, iterator);
        } catch (error) {
          fail(error);
          return;
        }
        if (usingSync) {
          if (!isObject(result)) {
            fail(new TypeErrorCtor("iterator result is not an object"));
            return;
          }
          var done;
          var value;
          try {
            done = !!result.done;
            value = result.value;
          } catch (error) {
            fail(error);
            return;
          }
          awaitValue(value, function(awaited) {
            if (done) {
              finish();
              return;
            }
            processIteratorValue(awaited);
          });
          return;
        }
        awaitValue(result, function(resolved) {
          if (!isObject(resolved)) {
            fail(new TypeErrorCtor("iterator result is not an object"));
            return;
          }
          var done;
          var value;
          try {
            done = !!resolved.done;
            if (!done) {
              value = resolved.value;
            }
          } catch (error) {
            fail(error);
            return;
          }
          if (done) {
            finish();
            return;
          }
          processIteratorValue(value);
        });
      }

      function arrayLikeStep() {
        if (k >= len) {
          finish();
          return;
        }
        var value;
        try {
          value = asyncItems[k];
        } catch (error) {
          reject(error);
          return;
        }
        awaitValue(value, function(nextValue) {
          if (!mapping) {
            storeValue(nextValue);
            return;
          }
          var mapped;
          try {
            mapped = invoke(mapfn, coerceThisArg(mapfn, thisArg), nextValue, k);
          } catch (error) {
            reject(error);
            return;
          }
          awaitValue(mapped, storeValue);
        });
      }

      function nextStep() {
        if (hasIterator) {
          iteratorStep();
        } else {
          arrayLikeStep();
        }
      }

      var isIterable = false;
      var asyncMethod;
      var syncMethod;
      try {
        asyncMethod = getMethod(asyncItems, asyncIteratorSymbol);
        if (asyncMethod === undefined) {
          syncMethod = getMethod(asyncItems, iteratorSymbol);
          if (syncMethod !== undefined) {
            isIterable = true;
            usingSync = true;
          }
        } else {
          isIterable = true;
          usingAsync = true;
        }
      } catch (error) {
        reject(error);
        return;
      }

      if (isIterable) {
        try {
          if (isConstructor(C)) {
            A = constructIntrinsic(C);
          } else {
            A = new IntrinsicArray(0);
          }
        } catch (error) {
          reject(error);
          return;
        }
        try {
          var iteratorMethod = usingAsync ? asyncMethod : syncMethod;
          iterator = invoke(iteratorMethod, asyncItems);
          if (!isObject(iterator)) {
            reject(new TypeErrorCtor("iterator is not an object"));
            return;
          }
          nextMethod = iterator.next;
          if (typeof nextMethod !== "function") {
            reject(new TypeErrorCtor("iterator next is not callable"));
            return;
          }
        } catch (error) {
          reject(error);
          return;
        }
        hasIterator = true;
        iteratorStep();
        return;
      }

      try {
        len = arrayLikeLength(asyncItems);
        if (isConstructor(C)) {
          A = constructIntrinsic(C, len);
        } else {
          A = new IntrinsicArray(len);
        }
      } catch (error) {
        reject(error);
        return;
      }
      arrayLikeStep();
    });
  }
  return fromAsync;
})"#;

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
            .and_then(|entry| entry.as_resident())
            .is_some_and(|body| !body.flags.has(ChunkFlags::STRICT))
    });
    Ok(if sloppy { TRUE } else { FALSE })
}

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

pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor_value: Value) {
    let base = vm.enter_roots();
    let captured = capture(vm, host).expect("Array.fromAsync intrinsics");
    let captured_atom = vm.atoms.intern(CAPTURED);
    vm.declare_hidden(captured_atom, captured);
    let from_async_atom = vm.atoms.intern("fromAsync");
    method(vm, host, ctor_value, "fromAsync", array_from_async);
    if let Ok(func) = get_property(vm, host, ctor_value, from_async_atom) {
        crate::builtins::object::set_function_meta(vm, func, "fromAsync", 1);
    }
    vm.exit_roots(base);
}

/// Collects the arguments of the prelude into one array, which keeps them alive.
fn capture(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<Value> {
    let natives: [(&str, NativeFnPtr); 4] = [
        ("isConstructor", from_async_is_constructor),
        ("isSloppy", from_async_is_sloppy),
        ("construct", from_async_construct),
        ("intrinsicPromise", from_async_intrinsic_promise),
    ];
    let mut values = Vec::with_capacity(INTRINSICS.len() + natives.len());
    for path in INTRINSICS {
        let global = vm.atoms.intern(path[0]);
        let mut value = vm
            .global_binding(global)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        for name in &path[1..] {
            let atom = vm.atoms.intern(name);
            value = get_property(vm, host, value, atom)?;
        }
        debug_assert!(!value.is_undefined(), "{path:?} is not installed yet");
        vm.root_temp(value);
        values.push(value);
    }
    for (name, native) in natives {
        let atom = vm.atoms.intern(name);
        let value = vm.register_native(atom, native);
        vm.root_temp(value);
        values.push(value);
    }
    make_array_owned(vm, values)
}

/// The prelude is long and few pages call `Array.fromAsync`, so its first call compiles it.
fn implementation(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<Value> {
    let atom = vm.atoms.intern(IMPLEMENTATION);
    if let Some(binding) = vm.global_binding(atom) {
        return Ok(binding.value);
    }
    let captured_atom = vm.atoms.intern(CAPTURED);
    let captured = vm
        .global_binding(captured_atom)
        .and_then(|binding| binding.value.as_object())
        .ok_or_else(|| err(ErrorKind::InternalError, "Array.fromAsync is not installed"))?;
    let values: Vec<Value> = (0..array_len(vm, captured))
        .map(|index| array_get(vm, captured, index))
        .collect();
    let factory = evaluate_late_builtin(vm, host, FROM_ASYNC_PRELUDE)?;
    vm.root_temp(factory);
    let value = vm.call_value(factory, Value::UNDEFINED, &values, host)?;
    vm.declare_hidden(atom, value);
    Ok(value)
}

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
        let implementation = implementation(vm, host)?;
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
        for hidden in ["invoke", "awaitValue", "processIteratorValue", "nextStep"] {
            assert!(!stack.contains(hidden), "{hidden} in {stack}");
        }
        let later = engine
            .eval_script("(function visible() { return new Error('y').stack })()")
            .expect("later page code");
        assert!(later.contains("visible"), "{later}");
    }
}
