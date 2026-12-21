// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 `Array.fromAsync`: async/sync iteration and array-like conversion
//! driven by promise reaction jobs.

use super::generic::is_constructor;
use super::*;
use crate::compiler::bytecode::ChunkFlags;
use crate::heap::ObjectKind;

const FROM_ASYNC_PRELUDE: &str = r#"(function() {
  "use strict";
  var functionCall = Function.prototype.call;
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
  var asyncIteratorSymbol = Symbol.asyncIterator;
  var iteratorSymbol = Symbol.iterator;
  var IntrinsicArray = Array;
  var constructIntrinsic = __ks_array_from_async_construct;
  var intrinsicPromise = null;
  function promiseCtor() {
    if (intrinsicPromise === null) {
      intrinsicPromise = __ks_array_from_async_intrinsic_promise();
    }
    return intrinsicPromise;
  }
  var ObjectCtor = Object;
  var objectDefineProperty = Object.defineProperty;
  var objectGetOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  var TypeErrorCtor = TypeError;
  var isConstructor = __ks_array_from_async_is_constructor;
  var isSloppy = __ks_array_from_async_is_sloppy;
  var functionLength = __ks_array_from_async_function_length;
  function isObject(value) {
    return value !== null && (typeof value === "object" || typeof value === "function");
  }
  function coerceThisArg(fn, thisArg) {
    if (!isSloppy(fn)) {
      return thisArg;
    }
    if (thisArg === undefined || thisArg === null) {
      return globalThis;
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
    var integer = Math.floor(number);
    return integer > 9007199254740991 ? 9007199254740991 : integer;
  }
  function arrayLikeLength(value) {
    if (typeof value === "function") {
      var descriptor = invoke(objectGetOwnPropertyDescriptor, ObjectCtor, value, "length");
      if (descriptor === undefined) {
        var count = functionLength(value);
        if (count >= 0) {
          return count;
        }
      }
    }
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
})()"#;

fn from_async_is_constructor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    Ok(if is_constructor(vm, arg(args, 0)) {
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

fn from_async_function_length(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let count = super::function_param_count(vm, arg(args, 0)).map_or(-1, |count| count as i32);
    Ok(Value::from_i32(count))
}

fn from_async_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(Value::UNDEFINED)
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
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    let init_atom = vm.atoms.intern("\0ks_promise_ctor_impl");
    let init = vm
        .global_binding(init_atom)
        .filter(|binding| binding.defined)
        .map_or(Value::UNDEFINED, |binding| binding.value);
    let noop_atom = vm.atoms.intern("__ks_array_from_async_noop");
    let noop = vm
        .global_binding(noop_atom)
        .map_or(Value::UNDEFINED, |binding| binding.value);
    if init.as_object().is_none() || noop.as_object().is_none() {
        return Err(err(ErrorKind::TypeError, "Promise constructor is missing"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(init);
        vm.root_temp(noop);
        let promise = vm.call_value(init, Value::UNDEFINED, &[noop], host)?;
        vm.root_temp(promise);
        let Some(promise_id) = promise.as_object() else {
            return Err(err(ErrorKind::TypeError, "Promise constructor is missing"));
        };
        let constructor_atom = vm.atoms.intern("constructor");
        let Some(proto) = vm.heap.header(promise_id).proto else {
            return Err(err(ErrorKind::TypeError, "Promise constructor is missing"));
        };
        let ctor = get_property(vm, host, Value::from_object(proto), constructor_atom)?;
        if ctor.as_object().is_none() {
            return Err(err(ErrorKind::TypeError, "Promise constructor is missing"));
        }
        Ok(ctor)
    })
}

pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor_value: Value) {
    let base = vm.enter_roots();
    let helper_atom = vm.atoms.intern("__ks_array_from_async_is_constructor");
    let helper = vm.register_native(helper_atom, from_async_is_constructor);
    vm.declare_global(helper_atom, helper, true);
    let sloppy_atom = vm.atoms.intern("__ks_array_from_async_is_sloppy");
    let sloppy_helper = vm.register_native(sloppy_atom, from_async_is_sloppy);
    vm.declare_global(sloppy_atom, sloppy_helper, true);
    let length_atom = vm.atoms.intern("__ks_array_from_async_function_length");
    let length_helper = vm.register_native(length_atom, from_async_function_length);
    vm.declare_global(length_atom, length_helper, true);
    let noop_atom = vm.atoms.intern("__ks_array_from_async_noop");
    let noop = vm.register_native(noop_atom, from_async_noop);
    vm.declare_global(noop_atom, noop, true);
    let construct_atom = vm.atoms.intern("__ks_array_from_async_construct");
    let construct = vm.register_native(construct_atom, from_async_construct);
    vm.declare_global(construct_atom, construct, true);
    let promise_atom = vm.atoms.intern("__ks_array_from_async_intrinsic_promise");
    let promise = vm.register_native(promise_atom, from_async_intrinsic_promise);
    vm.declare_global(promise_atom, promise, true);
    let impl_fn = vm
        .eval_source(FROM_ASYNC_PRELUDE, host)
        .expect("Array.fromAsync prelude compiles");
    vm.root_temp(impl_fn);
    let impl_atom = vm.atoms.intern("__ks_array_from_async_impl");
    vm.declare_global(impl_atom, impl_fn, true);
    let from_async_atom = vm.atoms.intern("fromAsync");
    method(vm, host, ctor_value, "fromAsync", array_from_async);
    if let Ok(func) = get_property(vm, host, ctor_value, from_async_atom) {
        crate::builtins::object::set_function_meta(vm, func, "fromAsync", 1);
    }
    vm.exit_roots(base);
}

fn array_from_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let atom = vm.atoms.intern("__ks_array_from_async_impl");
    let Some(impl_fn) = vm.global_binding(atom).map(|binding| binding.value) else {
        return Err(err(
            ErrorKind::TypeError,
            "Array.fromAsync is not available",
        ));
    };
    with_roots(vm, |vm| {
        vm.root_temp(impl_fn);
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        vm.call_value(impl_fn, this, args, host)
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
}
