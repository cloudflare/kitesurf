// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Result objects of iterators. Every call of `next` creates one, and it often lives only until
//! the caller has read its two properties.

use super::*;
use crate::shape::PropertyFlags;

/// Returns the shape of `{ value, done }`. The realm remembers it, because looking up a property
/// of the empty object takes a hash table with every name that any object started with.
pub(crate) fn iter_result_shape(vm: &mut Vm) -> ShapeId {
    let shapes = &mut vm.heap.shapes;
    let shape = shapes.transition_engine(ShapeId::EMPTY, Atom::VALUE, PropertyFlags::DEFAULT);
    shapes.transition_engine(shape, Atom::DONE, PropertyFlags::DEFAULT)
}

/// Creates the result object `{ value, done }` from raw values without write barriers.
/// It cannot fail, but most callers pass it on where an error of the page could be as well.
#[inline(never)]
pub(crate) fn make_iter_result_raw(vm: &mut Vm, value: Value, done: Value) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    header.shape = match vm.intrinsics.iter_result_shape {
        Some(shape) => shape,
        None => iter_result_shape(vm),
    };
    #[cfg(feature = "gc_zeal")]
    let id = {
        let base = vm.enter_roots();
        if let Some(proto) = header.proto {
            vm.root_temp(Value::from_object(proto));
        }
        vm.root_temp(value);
        vm.root_temp(done);
        let id = vm.heap.alloc_pair_object(header, value, done);
        vm.exit_roots(base);
        id
    };
    #[cfg(not(feature = "gc_zeal"))]
    let id = vm.heap.alloc_pair_object(header, value, done);
    Value::from_object(id)
}

/// Builds `{ value, done }` via the pre-packed Class1 fast path when intrinsics are ready.
/// Falls back to `make_iter_result_raw` under `gc_zeal` or before `iter_result_shape` exists.
#[inline(always)]
pub(crate) fn make_iter_result_fast(vm: &mut Vm, value: Value, done: Value) -> Value {
    #[cfg(not(feature = "gc_zeal"))]
    if let (Some(shape), Some(proto)) =
        (vm.intrinsics.iter_result_shape, vm.intrinsics.object_proto)
    {
        let word0 = u64::from(shape.0) | (u64::from(proto.raw()) << 32);
        return vm.heap.alloc_iter_result(word0, value, done);
    }
    make_iter_result_raw(vm, value, done)
}

/// Creates the result object `{ value, done }`. It cannot fail, but most callers pass it on where
/// an error of the page could be as well.
pub(crate) fn make_iter_result(vm: &mut Vm, value: Value, done: bool) -> Result<Value, JsError> {
    Ok(make_iter_result_raw(vm, value, gen_impl::bool_value(done)))
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use crate::{DefaultHost, Engine, eval_fresh};

    #[test]
    fn custom_iterator_for_of_allocates_no_result_objects() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "const it = { [Symbol.iterator]() { let i = 0; return { next: () => ({ value: i, done: i++ >= 1000 }) } } }; let s = 0; function run() { for (const v of it) s += v }",
            )
            .expect("setup");
        engine.eval_script("run()").expect("warm up");
        let live = engine.realm().vm.heap.live_bytes();
        engine.eval_script("run()").expect("loop");
        if !cfg!(feature = "gc_zeal") {
            let grown = engine.realm().vm.heap.live_bytes().saturating_sub(live);
            assert!(grown < 1000 * 16, "{grown} bytes for 1000 steps");
        }
        assert_eq!(engine.eval_script("s").expect("sum"), "999000");
    }

    #[test]
    fn return_iter_result_semantics_match_v8() {
        let cases = [
            (
                r#"
(() => {
  const it = {
    [Symbol.iterator]() {
      let i = 0;
      return { next: () => ({ value: i, done: i++ >= 3 }) };
    },
  };
  const out = [];
  for (const v of it) out.push(v);
  return out.join(",");
})()
"#,
                "0,1,2",
            ),
            (
                r#"
(() => {
  function makeStep(value, done) { return { value, done }; }
  const r1 = makeStep(7, 0);
  const r2 = makeStep(7, 0);
  return [
    r1 !== r2,
    Object.getPrototypeOf(r1) === Object.prototype,
    Object.keys(r1).join(","),
    r1.value,
    r1.done,
    typeof r1.done,
    JSON.stringify(Object.getOwnPropertyDescriptor(r1, "value")),
  ].join(",");
})()
"#,
                r#"true,true,value,done,7,0,number,{"value":7,"writable":true,"enumerable":true,"configurable":true}"#,
            ),
            (
                r#"
(() => {
  const steps = [[10, 0], [20, ""], [30, null], [40, NaN], [50, 0n], [60, 1]];
  let closes = 0;
  const it = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next: () => {
          const [value, done] = steps[i++];
          return { value, done };
        },
        return: () => { closes++; return { done: true }; },
      };
    },
  };
  const out = [];
  for (const v of it) out.push(v);
  return out.join(",") + "|" + closes;
})()
"#,
                "10,20,30,40,50|0",
            ),
            (
                r#"
(() => {
  let closes = 0;
  const make = (steps) => ({
    [Symbol.iterator]() {
      let i = 0;
      return {
        next: () => steps[i++](),
        return: () => { closes++; return { done: true }; },
      };
    },
  });
  const values = [1, 2, 3, 4].map((v) => () => ({ value: v, done: false }));
  let last = 0;
  for (const v of make(values)) {
    last = v;
    if (v === 3) break;
  }
  const afterBreak = closes;
  const throwing = make([
    () => ({
      value: (() => { throw new Error("boom"); })(),
      done: false,
    }),
  ]);
  let message = "";
  try {
    for (const v of throwing) {}
  } catch (error) {
    message = error.message;
  }
  return [last, afterBreak, message, closes - afterBreak].join("|");
})()
"#,
                "3|1|boom|0",
            ),
            (
                r#"
(() => {
  const log = [];
  const it = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next: () => {
          if (i === 2) {
            return {
              get done() { log.push("d2"); return true; },
              get value() { log.push("v2"); return 99; },
            };
          }
          const n = i++;
          return {
            get done() { log.push("d" + n); return false; },
            get value() { log.push("v" + n); return n === 0 ? 0 : 10; },
          };
        },
      };
    },
  };
  const out = [];
  for (const v of it) out.push(v);
  return out.join(",") + "|" + log.join(",");
})()
"#,
                "0,10|d0,v0,d1,v1,d2",
            ),
            (
                r#"
(() => {
  const named = (() => ({ value: () => 1, done: function () {} }))();
  function fCtor() { return { value: 42, done: false }; }
  const made = new fCtor();
  let directFinally = 0;
  function direct() {
    try {
      return { value: 1, done: false };
    } finally {
      directFinally++;
    }
  }
  direct();
  let log = "";
  const it = {
    [Symbol.iterator]() {
      let i = 0;
      return { next: () => ({ value: i, done: i++ >= 3 }) };
    },
  };
  function loop() {
    try {
      for (const v of it) {
        log += "L";
        if (v === 2) return { value: 0, done: true };
      }
    } finally {
      log += "F";
    }
  }
  loop();
  return [
    named.value.name,
    named.done.name,
    made.value,
    made.done,
    directFinally,
    log,
  ].join(",");
})()
"#,
                "value,done,42,false,1,LLLF",
            ),
            (
                r#"
(() => {
  const fns = [];
  const it = {
    [Symbol.iterator]() {
      let i = 0;
      return { next: () => ({ value: i, done: i++ >= 3 }) };
    },
  };
  for (let x of it) {
    fns.push(() => x);
    if (x === 1) continue;
    if (x === 2) break;
  }
  return fns.map((f) => f()).join(",");
})()
"#,
                "0,1,2",
            ),
            (
                r#"
(() => {
  let touched = false;
  const descriptors = Object.create(null);
  descriptors.value = {
    get() { touched = true; return 100; },
    set(_) { touched = true; },
    configurable: true,
  };
  descriptors.done = {
    get() { touched = true; return true; },
    set(_) { touched = true; },
    configurable: true,
  };
  Object.defineProperties(Object.prototype, descriptors);
  try {
    const good = {
      [Symbol.iterator]() {
        let i = 0;
        return { next: () => ({ value: 6, done: i++ > 0 }) };
      },
    };
    const out = [];
    for (const v of good) out.push(v);
    function direct() { return { value: 9, done: false }; }
    const d = direct();
    let closes = 0;
    const before = closes;
    const bad = {
      [Symbol.iterator]() {
        return {
          next: () => ({ value: 1, done: false }),
          return: () => { closes++; return { done: true }; },
        };
      },
    };
    let errorName = "";
    try {
      for (const [a, b] of bad) {}
    } catch (error) {
      errorName = error.name;
    }
    return [out.join(","), d.value, touched, before, errorName, closes].join(",");
  } finally {
    delete Object.prototype.value;
    delete Object.prototype.done;
  }
})()
"#,
                "6,9,false,0,TypeError,1",
            ),
        ];
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, expected, "{source}");
        }
    }

    #[test]
    fn make_iter_result_survives_young_gc() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("function* g() { yield { tag: 42 }; } var r = g().next();")
            .expect("setup");
        engine.realm_mut().vm.collect_young(&mut DefaultHost);
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
        assert_eq!(
            engine
                .eval_script("r.value.tag + ',' + r.done")
                .expect("survivor"),
            "42,false"
        );
    }
}
