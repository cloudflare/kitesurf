// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[cfg(test)]
mod tests {
    use alloc::format;

    struct PanicHost;

    impl crate::host::HostHooks<crate::vm::Vm> for PanicHost {
        fn host_call(
            &mut self,
            _vm: &mut crate::vm::Vm,
            _handle: crate::host::HostHandle,
            _this: crate::value::Value,
            _args: &[crate::value::Value],
        ) -> Result<crate::value::Value, crate::error::JsError> {
            panic!("host callback panic inside generator");
        }
    }

    fn install_host_panic(vm: &mut crate::vm::Vm) {
        let object = vm.alloc_host_object(crate::host::HostHandle::new(1), true);
        let atom = vm.intern("hostPanic");
        vm.declare_global(atom, object, true);
    }

    #[test]
    fn spread_respects_overridden_array_iterator() {
        assert_eq!(
            crate::eval_fresh(
                "const a = [1, 2]; a[Symbol.iterator] = function*() { yield 9; }; [...a].join(',')"
            )
            .expect("own iterator"),
            "9"
        );
        assert_eq!(
            crate::eval_fresh("[...[1, 2]].join(',')").expect("dense array"),
            "1,2"
        );
    }

    #[test]
    fn the_parameters_of_a_generator_are_read_at_the_call() {
        for (head, args, expected) in [
            ("{ a }", "null", "TypeError"),
            ("[a]", "{}", "TypeError"),
            ("{ a = x() }", "{}", "ReferenceError"),
            ("[{ a }] = [null]", "", "TypeError"),
            ("{ a } = null, b = log.push(1)", "", "TypeError"),
            ("...[a = x()]", "", "ReferenceError"),
            (
                "a, { b = log.push(a) }, c = (() => a)()",
                "7, {}",
                "1;7,1,7",
            ),
            (
                "[a, ...b], { c, ...d }",
                "[1, 2, 3], { c: 4, e: 5 }",
                "0;1,2,3,4,5",
            ),
        ] {
            for kind in [
                "function*",
                "async function*",
                "({ async *m",
                "class { static *m",
            ] {
                let body = "{ if (0) yield; return [a, b, c, typeof d === 'object' ? d.e : d] }";
                let (open, close) = match kind {
                    "({ async *m" => ("({ async *m", "}).m"),
                    "class { static *m" => ("(class { static *m", "}).m"),
                    _ => (kind, ""),
                };
                let source = format!(
                    "var log = [], b, c, d; const g = {open}({head}) {body}{close};
                     let it; try {{ it = g({args}) }} catch (e) {{ log = e.name }}
                     typeof log === 'string' ? log : log.length + ';'
                         + ('next' in it && !g.toString().includes('async')
                             ? it.next().value.flat().filter((x) => x !== undefined).join() : '')"
                );
                let result = crate::eval_fresh(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
                let expected = match kind.contains("async") {
                    true => expected.split_inclusive(';').next().unwrap(),
                    false => expected,
                };
                assert_eq!(result, expected, "{source}");
            }
        }
    }

    #[test]
    fn an_endless_iterator_uses_up_the_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let endless = "[...{ [Symbol.iterator]: () => ({ next: () => ({}) }) }]";
        let error = engine.eval_script(endless).expect_err("endless");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spreading_a_large_sparse_array_runs_out_of_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let source = "var a = []; a.length = 5000000; [...a].length";
        let error = engine.eval_script(source).expect_err("sparse spread");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spreading_a_long_string_uses_up_the_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let source = "[...'x'.repeat(5000)].length";
        let error = engine.eval_script(source).expect_err("long string spread");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spread_reads_what_a_hole_inherits() {
        let inherited =
            "Array.prototype[1] = 'p'; const a = [0, , 2]; [...a, Math.max(...[1, , 3])].join()";
        assert_eq!(crate::eval_fresh(inherited).as_deref(), Ok("0,p,2,NaN"));
        let shrinks = "const a = [0, , 2, 3]; Object.defineProperty(Array.prototype, 1,
            { get() { a.length = 3; return 'g' } }); [...a].join()";
        assert_eq!(crate::eval_fresh(shrinks).as_deref(), Ok("0,g,2"));
        let holes = "const seen = []; for (const x of [1, , 3]) seen.push(String(x)); seen.join()";
        assert_eq!(crate::eval_fresh(holes).as_deref(), Ok("1,undefined,3"));
    }

    #[test]
    fn spread_and_from_set_iterators_and_guards() {
        let script = r#"
(() => {
  const out = [];
  const s = new Set(["a", "b", "c"]);
  const values = [...s.values()].join(",");
  const fromValues = Array.from(s.values()).join(",");
  const keys = [...s.keys()].join(",");
  const fromEntries = Array.from(s.entries()).map(([k, v]) => k + ":" + v).join(",");
  const entries = [...s.entries()].map(([k, v]) => k + ":" + v).join(",");
  out.push([values, fromValues, keys, fromEntries, entries].join(";"));
  const s2 = new Set(["a", "b", "c"]);
  s2.delete("b");
  s2.add("d");
  const it = s2.values();
  const first = it.next().value;
  const rest = [...it].join(",");
  const again = [...it].join(",");
  const fromVals = Array.from(s2.values()).join(",");
  const fromEnts = Array.from(s2.entries()).map(([k, v]) => k + "=" + v).join(",");
  out.push([first, rest, again, fromVals, fromEnts].join(";"));
  const empty = new Set();
  const eit = empty.values();
  const drained = Array.from(eit).length;
  empty.add("late");
  const after = [...eit].length;
  const s1 = new Set(["1", "2"]);
  const s2b = new Set(["3"]);
  const multi = [...s1.values(), ...s2b.entries()]
    .map((v) => Array.isArray(v) ? v.join(":") : v).join(",");
  out.push([String(drained), String(after), multi].join(";"));
  const ownIt = new Set(["a"]).values();
  let ownCalls = 0;
  ownIt.next = () => ownCalls++ < 1
    ? { value: "own", done: false }
    : { value: undefined, done: true };
  const own = [...ownIt].join(",");
  const selfIt = new Set(["b"]).values();
  selfIt[Symbol.iterator] = function* () { yield "self"; };
  const self = [...selfIt].join(",");
  out.push(own + ";" + self);
  const arrIterProto = Object.getPrototypeOf([].values());
  const savedArrSelf = arrIterProto[Symbol.iterator];
  arrIterProto[Symbol.iterator] = function () {
    let i = 0;
    return { next() { return i++ < 1
      ? { value: "ai", done: false }
      : { value: undefined, done: true }; } };
  };
  const ai = Array.from([1, 2].values()).join(",");
  arrIterProto[Symbol.iterator] = savedArrSelf;
  const iterProto = Object.getPrototypeOf(Object.getPrototypeOf(new Set().values()));
  const savedIterSelf = iterProto[Symbol.iterator];
  iterProto[Symbol.iterator] = function () {
    let i = 0;
    return { next() { return i++ < 1
      ? { value: "ip", done: false }
      : { value: undefined, done: true }; } };
  };
  const ipSet = [...new Set([1]).values()].join(",");
  const ipMap = [...new Map([[1, 2]]).keys()].join(",");
  iterProto[Symbol.iterator] = savedIterSelf;
  out.push([ai, ipSet, ipMap].join(";"));
  return out.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("set iterator spread and from"),
            "a,b,c;a,b,c;a,b,c;a:a,b:b,c:c;a:a,b:b,c:c | \
             a;c,d;;a,c,d;a=a,c=c,d=d | 0;0;1,2,3:3 | own;self | ai;ip;ip"
        );
    }

    #[test]
    fn from_and_spread_generator_fast_path_and_edge_cases() {
        let script = r#"
(() => {
  const out = [];
  function* nums() { yield 0; yield 1; yield 2; yield 3; }
  out.push(Array.from(nums()).join(",") + ";" + [...nums()].join(","));
  function* objs() { yield { v: 1 }; yield { v: "s" }; yield { v: 3 }; }
  out.push(Array.from(objs()).map((o) => o.v).join(","));
  const g = nums();
  const first = g.next().value;
  const rest = Array.from(g).join(",");
  const done = Array.from(g).length;
  out.push([String(first), rest, String(done)].join(";"));
  function* overArray() { yield* [0, 1, 2, 3]; }
  function* overCustom() {
    yield "a";
    yield* {
      [Symbol.iterator]() {
        let i = 0;
        return { next() { return i < 2
          ? { value: "c" + i++, done: false }
          : { value: undefined, done: true }; } };
      },
    };
    yield "z";
  }
  out.push(Array.from(overArray()).join(",") + ";" + Array.from(overCustom()).join(","));
  function* thrower() { yield 1; throw new RangeError("bad"); }
  let throwOut = "";
  try { Array.from(thrower()); } catch (e) { throwOut = e.name + ":" + e.message; }
  let selfG;
  function* reenter() {
    selfG = Array.from(selfG);
    yield 1;
  }
  selfG = reenter();
  let reenterErr = "";
  try { Array.from(selfG); } catch (e) { reenterErr = e.name; }
  async function* agen() { yield 1; }
  const asyncLen = Array.from(agen()).length;
  out.push([throwOut, reenterErr, String(asyncLen)].join(";"));
  function* one() { yield 1; }
  const ownG = one();
  let ownCalls = 0;
  ownG.next = () => ownCalls++ < 1
    ? { value: 99, done: false }
    : { value: undefined, done: true };
  const own = Array.from(ownG).join(",");
  function* patched() { yield 1; }
  let patchedCalls = 0;
  patched.prototype.next = () => patchedCalls++ < 1
    ? { value: 0, done: false }
    : { value: undefined, done: true };
  const patchedOut = Array.from(patched()).join(",");
  out.push(own + ";" + patchedOut);
  return out.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("generator from and spread"),
            "0,1,2,3;0,1,2,3 | 1,s,3 | 0;1,2,3;0 | \
             0,1,2,3;a,c0,c1,z | RangeError:bad;TypeError;0 | 99;0"
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let endless = "Array.from((function* () { while (true) yield 1; })())";
        let error = engine.eval_script(endless).expect_err("endless generator");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spread_and_from_own_js_iterators_match_v8() {
        let script = r#"
(() => {
  const out = [];
  const o = {
    [Symbol.iterator]() {
      let k = 0;
      return { next: () => ({ value: k, done: k++ >= 4 }) };
    },
  };
  out.push([...o].join(",") + ";" + Array.from(o).join(","));
  const range = {
    [Symbol.iterator]() {
      let k = 0;
      return {
        next() {
          return k < 5
            ? { value: k++, done: false }
            : { value: undefined, done: true };
        },
      };
    },
  };
  out.push(
    [...range].join(",") + ";" + Array.from(range).join(",") + ";" +
      Object.keys(range[Symbol.iterator]().next()).join(",")
  );
  const rev = {
    [Symbol.iterator]() {
      let k = 0;
      return { next() { return { done: k >= 3, value: k++ }; } };
    },
  };
  out.push(
    [...rev].join(",") + ";" + Array.from(rev).join(",") + ";" +
      Object.keys(rev[Symbol.iterator]().next()).join(",")
  );
  const nonBool = {
    [Symbol.iterator]() {
      const steps = [0, "", null, undefined, NaN, "yes"];
      let i = 0;
      return { next() { return { value: i, done: steps[i++] }; } };
    },
  };
  out.push([...nonBool].join(",") + ";" + Array.from(nonBool).join(","));
  const log = [];
  const getterIt = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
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
  out.push([...getterIt].join(",") + ";" + log.join(","));
  const helperIt = {
    [Symbol.iterator]() {
      let k = 0;
      function pair(v, d) { return { value: v, done: d }; }
      return {
        next() {
          if (k > 4) return pair(undefined, true);
          const v = k;
          k += 2;
          return pair(v, false);
        },
      };
    },
  };
  out.push([...helperIt].join(",") + ";" + Array.from(helperIt).join(","));
  const nested = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i >= 2) return { value: undefined, done: true };
          const v = i + ":" + [...o].length;
          i++;
          return { value: v, done: false };
        },
      };
    },
  };
  out.push([...nested].join(",") + ";" + Array.from(nested).join(","));
  const cap = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          let v = i++;
          const f = () => v;
          return { value: f(), done: i > 3 };
        },
      };
    },
  };
  out.push([...cap].join(",") + ";" + Array.from(cap).join(","));
  const withParam = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next(a = 10) {
          return i < 2
            ? { value: a + i++, done: false }
            : { value: undefined, done: true };
        },
      };
    },
  };
  out.push([...withParam].join(",") + ";" + Array.from(withParam).join(","));
  const bad = { [Symbol.iterator]() { return { next() { return 42; } }; } };
  let badSpread = "";
  try { [...bad]; } catch (e) { badSpread = e.name; }
  let badFrom = "";
  try { Array.from(bad); } catch (e) { badFrom = e.name; }
  const throws = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i++ === 1) throw new RangeError("stop");
          return { value: i, done: false };
        },
      };
    },
  };
  let thrown = "";
  try { [...throws]; } catch (e) { thrown = e.name + ":" + e.message; }
  const big = {
    [Symbol.iterator]() {
      let k = 0;
      return {
        next() {
          return k < 5000
            ? { value: k++, done: false }
            : { value: undefined, done: true };
        },
      };
    },
  };
  const spreadBig = [...big];
  const fromBig = Array.from(big);
  out.push([
    badSpread,
    badFrom,
    thrown,
    spreadBig.length,
    spreadBig[4999],
    fromBig.length,
    fromBig[4999],
  ].join(","));
  return out.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("own js iterators"),
            concat!(
                "0,1,2,3;0,1,2,3 | 0,1,2,3,4;0,1,2,3,4;value,done | ",
                "0,1,2;0,1,2;done,value | 0,1,2,3,4;0,1,2,3,4 | ",
                "0,10;d0,v0,d1,v1,d2 | 0,2,4;0,2,4 | 0:4,1:4;0:4,1:4 | ",
                "0,1,2;0,1,2 | 10,11;10,11 | ",
                "TypeError,TypeError,RangeError:stop,5000,4999,5000,4999"
            )
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "const throws = {
                   [Symbol.iterator]() {
                     let i = 0;
                     return { next() { if (i++ === 1) throw new RangeError('stop');
                       return { value: i, done: false }; } };
                   },
                 };
                 try { [...throws]; } catch (e) {}",
            )
            .expect("throwing iterator");
        assert!(engine.realm().vm.handle_stack.is_empty());
        for source in [
            concat!(
                "Array.from({ [Symbol.iterator]() { return { next() { ",
                "return { value: 1, done: false }; } }; } })"
            ),
            concat!(
                "[...{ [Symbol.iterator]() { return { next() { ",
                "return { value: 1, done: false }; } }; } }]"
            ),
        ] {
            let mut engine = crate::Engine::new().expect("engine");
            engine.realm_mut().vm.reset_fuel(1_000);
            let error = engine.eval_script(source).expect_err("infinite iterator");
            assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE, "{source}");
        }
    }

    #[test]
    fn collect_js_iterator_avoids_result_objects_past_tier_up() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "const big = { [Symbol.iterator]() { let i = 0;
                   return { next() {
                     return i < 5000 ? { value: i++, done: false }
                       : { value: undefined, done: true };
                   } };
                 } };",
            )
            .expect("setup");
        assert_eq!(engine.eval_script("[...big].length").expect("warm"), "5000");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let live = engine.realm().vm.heap.live_bytes();
        assert_eq!(
            engine
                .eval_script("Array.from(big).length")
                .expect("collect"),
            "5000"
        );
        assert!(engine.realm().vm.handle_stack.is_empty());
        if !cfg!(feature = "gc_zeal") {
            let grown = engine.realm().vm.heap.live_bytes().saturating_sub(live);
            assert!(grown < 50_000, "allocated {grown} bytes for 5000 steps");
        }
    }

    #[test]
    fn spread_multi_js_iterators_keep_fresh_values_across_gc() {
        let script = r#"
(() => {
  const first = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i >= 4) return { value: undefined, done: true };
          const n = i++;
          return { value: n % 2 === 0 ? "s:" + n : { tag: "o:" + n }, done: false };
        },
      };
    },
  };
  const second = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i >= 4) return { value: undefined, done: true };
          const junk = { a: "alloc:" + i, b: [i, i + 1] };
          return { value: junk.a + ":" + i++, done: false };
        },
      };
    },
  };
  const list = [...first, ...second];
  const fmt = (x) => (typeof x === "object" ? x.tag : x);
  return (
    list.map(fmt).join(",")
    + "|"
    + ((...args) => args.map(fmt).join(","))(...first, ...second)
  );
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("multi spread"),
            "s:0,o:1,s:2,o:3,alloc:0:0,alloc:1:1,alloc:2:2,alloc:3:3|s:0,o:1,s:2,o:3,alloc:0:0,alloc:1:1,alloc:2:2,alloc:3:3"
        );
    }

    #[test]
    fn generator_prologue_panic_unwinds_frames_cleanly() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        install_host_panic(&mut realm.vm);
        realm
            .vm
            .eval_source(
                "function* g(x = hostPanic()) { yield x; } var __g = g; 0",
                &mut crate::DefaultHost,
            )
            .expect("setup");
        let atom = realm.vm.intern("__g");
        let gen_fn = realm.vm.global_binding(atom).expect("__g").value;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm
                .vm
                .call_value(gen_fn, crate::value::Value::UNDEFINED, &[], &mut PanicHost)
        }));
        assert!(outcome.is_err());
        assert!(realm.vm.frames.is_empty());
        assert!(realm.vm.cold_frames.is_empty());
        assert!(realm.vm.regs.is_empty());
        assert!(realm.vm.handle_stack.is_empty());
        assert!(realm.vm.pending_error.is_none());
        assert!(realm.vm.pending_throw.is_none());
        assert!(realm.vm.is_poisoned());
        let script = "function* ok(x = 7) { yield x + 1; } ok().next().value";
        let err = realm
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect_err("poisoned eval");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
        let mut fresh = crate::realm::Realm::new().expect("realm");
        let value = fresh
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect("post-panic eval");
        assert_eq!(value, crate::value::Value::from_i32(8));
    }

    #[test]
    fn generator_body_panic_unwinds_frames_cleanly() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        install_host_panic(&mut realm.vm);
        realm
            .vm
            .eval_source(
                "function* g() { hostPanic(); yield 1; } var __it = g(); var __next = __it.next; 0",
                &mut crate::DefaultHost,
            )
            .expect("setup");
        let it_atom = realm.vm.intern("__it");
        let it = realm.vm.global_binding(it_atom).expect("__it").value;
        let next_atom = realm.vm.intern("__next");
        let next_fn = realm.vm.global_binding(next_atom).expect("__next").value;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm.vm.call_value(next_fn, it, &[], &mut PanicHost)
        }));
        assert!(outcome.is_err());
        assert!(realm.vm.frames.is_empty());
        assert!(realm.vm.cold_frames.is_empty());
        assert!(realm.vm.regs.is_empty());
        assert!(realm.vm.handle_stack.is_empty());
        assert!(realm.vm.pending_error.is_none());
        assert!(realm.vm.pending_throw.is_none());
        assert!(realm.vm.is_poisoned());
        let script = "function* ok() { yield 41; } ok().next().value + 1";
        let err = realm
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect_err("poisoned eval");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
        let mut fresh = crate::realm::Realm::new().expect("realm");
        let value = fresh
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect("post-panic eval");
        assert_eq!(value, crate::value::Value::from_i32(42));
    }

    #[test]
    fn async_generator_body_panic_unwinds_frames_cleanly() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        install_host_panic(&mut realm.vm);
        realm
            .vm
            .eval_source(
                "async function* ag() { hostPanic(); yield 1; } var __ait = ag(); var __anext = __ait.next; 0",
                &mut crate::DefaultHost,
            )
            .expect("setup");
        let ait_atom = realm.vm.intern("__ait");
        let ait = realm.vm.global_binding(ait_atom).expect("__ait").value;
        let anext_atom = realm.vm.intern("__anext");
        let anext_fn = realm.vm.global_binding(anext_atom).expect("__anext").value;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm.vm.call_value(anext_fn, ait, &[], &mut PanicHost)
        }));
        assert!(outcome.is_err());
        assert!(realm.vm.frames.is_empty());
        assert!(realm.vm.cold_frames.is_empty());
        assert!(realm.vm.regs.is_empty());
        assert!(realm.vm.handle_stack.is_empty());
        assert!(realm.vm.pending_error.is_none());
        assert!(realm.vm.pending_throw.is_none());
        assert!(realm.vm.is_poisoned());
        let script = "20 + 22";
        let err = realm
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect_err("poisoned eval");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
        let mut fresh = crate::realm::Realm::new().expect("realm");
        let value = fresh
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect("post-panic eval");
        assert_eq!(value, crate::value::Value::from_i32(42));
    }

    #[test]
    fn direct_spread_and_array_from_sizes_and_types() {
        let script = r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const sizes = [0, 1, 2, 3, 4, 16];
  const ints = (n) => { const out = []; for (let i = 0; i < n; i++) out.push(i - 3); return out; };
  const floats = (n) => {
    const out = [];
    for (let i = 0; i < n; i++) out.push(i === 1 ? -0 : i === 2 ? NaN : i + 0.5);
    return out;
  };
  const strs = (n) => { const out = []; for (let i = 0; i < n; i++) out.push("s" + i); return out; };
  const mixed = (n) => {
    const out = [];
    for (let i = 0; i < n; i++) out.push(i === 0 ? 1 : i === 1 ? 2.5 : i === 2 ? "x" : i === 3 ? -0 : i);
    return out;
  };
  const normalizeSet = (list) => list.map((v) => (Object.is(v, -0) ? 0 : v));
  for (const n of sizes) {
    const ascii = Array.from({ length: n }, (_, i) => String.fromCharCode(97 + i)).join("");
    const asciiList = Array.from({ length: n }, (_, i) => String.fromCharCode(97 + i));
    const variants = [
      ["int", ints(n)],
      ["float", floats(n)],
      ["str", strs(n)],
      ["mixed", mixed(n)],
    ];
    for (const [name, values] of variants) {
      check("spread array " + name + " " + n, [...values], values);
      check("from array " + name + " " + n, Array.from(values), values);
      const set = new Set(values);
      const setExpected = normalizeSet(values);
      check("spread set " + name + " " + n, [...set], setExpected);
      check("from set " + name + " " + n, Array.from(set), setExpected);
      check("spread set.values " + name + " " + n, [...set.values()], setExpected);
      check("from set.values " + name + " " + n, Array.from(set.values()), setExpected);
      const entries = values.map((v, i) => ["k" + i, v]);
      const keys = values.map((_, i) => "k" + i);
      const map = new Map(entries);
      check("spread map " + name + " " + n, [...map], entries);
      check("from map " + name + " " + n, Array.from(map), entries);
      check("spread map.keys " + name + " " + n, [...map.keys()], keys);
      check("from map.keys " + name + " " + n, Array.from(map.keys()), keys);
      check("spread map.values " + name + " " + n, [...map.values()], values);
      check("from map.values " + name + " " + n, Array.from(map.values()), values);
      check("spread map.entries " + name + " " + n, [...map.entries()], entries);
      check("from map.entries " + name + " " + n, Array.from(map.entries()), entries);
      const indices = values.map((_, i) => i);
      check("spread array.keys " + name + " " + n, [...values.keys()], indices);
      check("from array.keys " + name + " " + n, Array.from(values.keys()), indices);
      check("spread array.values " + name + " " + n, [...values.values()], values);
      check("from array.values " + name + " " + n, Array.from(values.values()), values);
      const arrEntries = values.map((v, i) => [i, v]);
      check("spread array.entries " + name + " " + n, [...values.entries()], arrEntries);
      check("from array.entries " + name + " " + n, Array.from(values.entries()), arrEntries);
      const args = (function () { return arguments; })(...values);
      check("spread arguments " + name + " " + n, [...args], values);
      check("from arguments " + name + " " + n, Array.from(args), values);
    }
    check("spread string " + n, [...ascii], asciiList);
    check("from string " + n, Array.from(ascii), asciiList);
  }
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("direct sizes and types"),
            "ok"
        );
    }

    #[test]
    fn direct_array_entries_edge_cases() {
        let script = r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  for (const n of [0, 1, 1023, 1024]) {
    const a = Array.from({ length: n }, (_, i) => i);
    for (const [label, make] of [["spread", () => [...a.entries()]], ["from", () => Array.from(a.entries())]]) {
      const got = make();
      if (got.length !== n) bad.push(label + " len " + n + " got " + got.length);
      if (n > 0) {
        check(label + " first " + n, got[0], [0, 0]);
        check(label + " last " + n, got[n - 1], [n - 1, n - 1]);
      }
    }
  }
  Array.prototype[1] = 99;
  check("spread holed entries", [...[1, , 3].entries()], [[0, 1], [1, 99], [2, 3]]);
  check("from holed entries", Array.from([1, , 3].entries()), [[0, 1], [1, 99], [2, 3]]);
  check("spread new Array entries", [...new Array(3).entries()], [[0, undefined], [1, 99], [2, undefined]]);
  check("from new Array entries", Array.from(new Array(3).entries()), [[0, undefined], [1, 99], [2, undefined]]);
  const deleted = [1, 2, 3];
  delete deleted[1];
  check("spread deleted entries", [...deleted.entries()], [[0, 1], [1, 99], [2, 3]]);
  check("from deleted entries", Array.from(deleted.entries()), [[0, 1], [1, 99], [2, 3]]);
  const extended = [1, 2];
  extended.length = 5;
  check("spread extended entries", [...extended.entries()], [[0, 1], [1, 2], [2, undefined], [3, undefined], [4, undefined]]);
  check("from extended entries", Array.from(extended.entries()), [[0, 1], [1, 2], [2, undefined], [3, undefined], [4, undefined]]);
  delete Array.prototype[1];
  const pa = [10, 20, 30];
  const pit = pa.entries();
  pit.next();
  check("spread partial entries", [...pit], [[1, 20], [2, 30]]);
  const pb = [10, 20, 30];
  const pbit = pb.entries();
  pbit.next();
  check("from partial entries", Array.from(pbit), [[1, 20], [2, 30]]);
  const ea = [1, 2];
  const eait = ea.entries();
  while (!eait.next().done) {}
  ea.push(3);
  check("spread exhausted entries", [...eait], []);
  const eb = [1, 2];
  const ebit = eb.entries();
  while (!ebit.next().done) {}
  eb.push(3);
  check("from exhausted entries", Array.from(ebit), []);
  const ma = [1, 2, 3];
  const mait = ma.entries();
  ma.push(4);
  check("spread mutated before", [...mait], [[0, 1], [1, 2], [2, 3], [3, 4]]);
  const mb = [1, 2, 3];
  const mbit = mb.entries();
  check("spread mutated initial", [...mbit], [[0, 1], [1, 2], [2, 3]]);
  mb.push(5);
  check("spread mutated after", [...mbit], []);
  const mc = [1, 2];
  check("from mapped mutate", Array.from(mc.entries(), ([i, v]) => { if (i === 0) mc.push(9); return v; }), [1, 2, 9]);
  const aip = Object.getPrototypeOf([].entries());
  const origNext = aip.next;
  aip.next = function () {
    const r = origNext.call(this);
    if (!r.done) r.value = ["p" + r.value[0], r.value[1]];
    return r;
  };
  check("spread patched next", [...[1, 2].entries()], [["p0", 1], ["p1", 2]]);
  check("from patched next", Array.from([1, 2].entries()), [["p0", 1], ["p1", 2]]);
  aip.next = origNext;
  const ownIt = [1, 2].entries();
  ownIt.next = function () {
    const r = origNext.call(ownIt);
    if (!r.done) r.value = ["own", r.value[1]];
    return r;
  };
  check("spread own next", [...ownIt], [["own", 1], ["own", 2]]);
  const ownIt2 = [1, 2].entries();
  ownIt2.next = function () {
    const r = origNext.call(ownIt2);
    if (!r.done) r.value = ["own", r.value[1]];
    return r;
  };
  check("from own next", Array.from(ownIt2), [["own", 1], ["own", 2]]);
  const iterProto = Object.getPrototypeOf(Object.getPrototypeOf([].entries()));
  const origSelf = iterProto[Symbol.iterator];
  iterProto[Symbol.iterator] = function () { return ["custom", 1][Symbol.iterator](); };
  check("spread patched self", [...[1, 2].entries()], ["custom", 1]);
  check("from patched self", Array.from([1, 2].entries()), ["custom", 1]);
  iterProto[Symbol.iterator] = origSelf;
  const selfIt = [1, 2].entries();
  selfIt[Symbol.iterator] = function () { return ["ownIter", 2][Symbol.iterator](); };
  check("spread own self", [...selfIt], ["ownIter", 2]);
  const selfIt2 = [1, 2].entries();
  selfIt2[Symbol.iterator] = function () { return ["ownIter", 2][Symbol.iterator](); };
  check("from own self", Array.from(selfIt2), ["ownIter", 2]);
  const arrayLike = { 0: "a", 1: "b", length: 2 };
  check("spread array-like entries", [...Array.prototype.entries.call(arrayLike)], [[0, "a"], [1, "b"]]);
  check("from array-like entries", Array.from(Array.prototype.entries.call(arrayLike)), [[0, "a"], [1, "b"]]);
  check("spread typed entries", [...new Int32Array([10, 20]).entries()], [[0, 10], [1, 20]]);
  check("from typed entries", Array.from(new Int32Array([10, 20]).entries()), [[0, 10], [1, 20]]);
  class SubArray extends Array {}
  const sub = new SubArray(1, 2);
  check("spread subclass entries", [...sub.entries()], [[0, 1], [1, 2]]);
  check("from subclass entries", Array.from(sub.entries()), [[0, 1], [1, 2]]);
  const extra = [1, 2];
  extra.extraProp = 1;
  check("spread extra entries", [...extra.entries()], [[0, 1], [1, 2]]);
  check("from extra entries", Array.from(extra.entries()), [[0, 1], [1, 2]]);
  Object.defineProperty(Array.prototype, 0, {
    set() { throw new Error("setter"); },
    configurable: true,
  });
  check("spread setter entries", [...[1, 2].entries()], [[0, 1], [1, 2]]);
  check("from setter entries", Array.from([1, 2].entries()), [[0, 1], [1, 2]]);
  delete Array.prototype[0];
  Object.freeze(Array.prototype);
  check("spread frozen entries", [...[1, 2].entries()], [[0, 1], [1, 2]]);
  check("from frozen entries", Array.from([1, 2].entries()), [[0, 1], [1, 2]]);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("array entries edge cases"),
            "ok"
        );
    }

    #[test]
    fn direct_match_all_spread_and_array_from() {
        let script = r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const summary = (list) => list.map((m) => m[0] + "@" + m.index + ":" + m.input + ":" + String(m.groups));
  const text = "aa bb ccc 12 dd";
  const expected = ["aa@0:" + text + ":undefined", "bb@3:" + text + ":undefined", "ccc@6:" + text + ":undefined", "dd@13:" + text + ":undefined"];
  for (let i = 0; i < 3; i++) {
    check("spread matchAll " + i, summary([...text.matchAll(/[a-z]+/g)]), expected);
    check("from matchAll " + i, summary(Array.from(text.matchAll(/[a-z]+/g))), expected);
    check("lastMatch " + i, RegExp.lastMatch, "dd");
  }
  const lastBefore = RegExp.lastMatch;
  check("spread zero match", [..."12345".matchAll(/[a-z]+/g)], []);
  check("from zero match", Array.from("12345".matchAll(/[a-z]+/g)), []);
  check("zero match lastMatch", RegExp.lastMatch, lastBefore);
  const ex = "ab cd".matchAll(/[a-z]+/g);
  [...ex];
  check("spread exhausted matchAll", [...ex], []);
  const ex2 = "ab cd".matchAll(/[a-z]+/g);
  Array.from(ex2);
  check("from exhausted matchAll", Array.from(ex2), []);
  const pa = "aa bb cc".matchAll(/[a-z]+/g);
  pa.next();
  check("spread partial matchAll", [...pa].map((m) => m[0]), ["bb", "cc"]);
  const pb = "aa bb cc".matchAll(/[a-z]+/g);
  pb.next();
  check("from partial matchAll", Array.from(pb).map((m) => m[0]), ["bb", "cc"]);
  const cap = "a12 b34";
  const capS = [...cap.matchAll(/([a-z])(\d+)/g)];
  check("spread captures", capS.map((m) => m[0]), ["a12", "b34"]);
  check("captures legacy", [RegExp.$1, RegExp.$2, RegExp.lastMatch], ["b", "34", "b34"]);
  const capF = Array.from(cap.matchAll(/([a-z])(\d+)/g));
  check("from captures", capF.map((m) => m[0]), ["a12", "b34"]);
  check("captures from legacy", [RegExp.$1, RegExp.$2, RegExp.lastMatch], ["b", "34", "b34"]);
  const sticky = /[a-z]+/gy;
  sticky.lastIndex = 0;
  check("spread sticky", [..."ab cd".matchAll(sticky)].map((m) => m[0]), ["ab"]);
  const sticky2 = /[a-z]+/gy;
  sticky2.lastIndex = 0;
  check("from sticky", Array.from("ab cd".matchAll(sticky2)).map((m) => m[0]), ["ab"]);
  check("spread non-global", [.../a/[Symbol.matchAll]("aa")].map((m) => m[0]), ["a"]);
  check("from non-global", Array.from(/a/[Symbol.matchAll]("aa")).map((m) => m[0]), ["a"]);
  const offset = /[a-z]+/g;
  offset.lastIndex = 3;
  check("spread lastIndex", [..."abc def".matchAll(offset)].map((m) => m[0]), ["def"]);
  const offset2 = /[a-z]+/g;
  offset2.lastIndex = 3;
  check("from lastIndex", Array.from("abc def".matchAll(offset2)).map((m) => m[0]), ["def"]);
  const nonAscii = "caf\u00e9 \u00e9t\u00e9";
  check("spread non-ascii", [...nonAscii.matchAll(/[a-z]+/g)].map((m) => m[0]), ["caf", "t"]);
  check("from non-ascii", Array.from(nonAscii.matchAll(/[a-z]+/g)).map((m) => m[0]), ["caf", "t"]);
  const rip = Object.getPrototypeOf("".matchAll(/a/g));
  const protoNext = rip.next;
  rip.next = function () {
    const r = protoNext.call(this);
    if (!r.done) r.value = ["patched", r.value[0]];
    return r;
  };
  check("spread patched next", [..."ab".matchAll(/[a-z]+/g)], [["patched", "ab"]]);
  check("from patched next", Array.from("ab".matchAll(/[a-z]+/g)), [["patched", "ab"]]);
  rip.next = protoNext;
  const ownIt = "ab".matchAll(/[a-z]+/g);
  ownIt.next = function () {
    const r = protoNext.call(ownIt);
    if (!r.done) r.value = ["own", r.value[0]];
    return r;
  };
  check("spread own next", [...ownIt], [["own", "ab"]]);
  const ownIt2 = "ab".matchAll(/[a-z]+/g);
  ownIt2.next = function () {
    const r = protoNext.call(ownIt2);
    if (!r.done) r.value = ["own", r.value[0]];
    return r;
  };
  check("from own next", Array.from(ownIt2), [["own", "ab"]]);
  const savedExec = RegExp.prototype.exec;
  RegExp.prototype.exec = function (s) {
    const r = savedExec.call(this, s);
    if (r) r[0] = "x" + r[0];
    return r;
  };
  check("spread patched exec", [..."ab".matchAll(/[a-z]+/g)].map((m) => m[0]), ["xab"]);
  check("from patched exec", Array.from("ab".matchAll(/[a-z]+/g)).map((m) => m[0]), ["xab"]);
  RegExp.prototype.exec = savedExec;
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("matchAll direct paths"),
            "ok"
        );
    }

    #[test]
    fn direct_entries_and_match_all_use_finite_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var arr = [1, 2, 3, 4]; var text = 'aa bb cc dd';")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        let result = engine
            .eval_script(
                "var out = [\n\
                   [...arr.entries()].map((e) => e.join(':')).join(','),\n\
                   Array.from(arr.entries()).map((e) => e.join(':')).join(','),\n\
                   [...text.matchAll(/[a-z]+/g)].map((m) => m[0]).join(','),\n\
                   Array.from(text.matchAll(/[a-z]+/g)).map((m) => m[0]).join(','),\n\
                 ].join('|'); out",
            )
            .expect("finite fuel entries and matchAll");
        assert_eq!(
            result,
            "0:1,1:2,2:3,3:4|0:1,1:2,2:3,3:4|aa,bb,cc,dd|aa,bb,cc,dd"
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1);
        let error = engine
            .eval_script("[...'a '.repeat(200).matchAll(/[a-z]+/g)]")
            .expect_err("fuel exhaustion");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(
            engine.realm().vm.termination_reason(),
            Some(crate::error::TerminationReason::FuelExhausted)
        );
    }

    #[test]
    fn direct_copy_handles_tombstones_partial_and_exhausted_iterators() {
        let script = r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const keys = Array.from({ length: 16 }, (_, i) => "k" + i);
  const removed = new Set([1, 4, 7, 10, 15]);
  const keptKeys = keys.filter((_, i) => !removed.has(i));
  const map = new Map(keys.map((k, i) => [k, i * 2]));
  for (const i of removed) map.delete(keys[i]);
  const keptValues = keptKeys.map((k) => map.get(k));
  const keptEntries = keptKeys.map((k) => [k, map.get(k)]);
  check("map values", [...map.values()], keptValues);
  check("map keys from", Array.from(map.keys()), keptKeys);
  check("map entries", [...map.entries()], keptEntries);
  check("map from", Array.from(map), keptEntries);
  const set = new Set(keys);
  for (const i of removed) set.delete(keys[i]);
  check("set", [...set], keptKeys);
  check("set values", [...set.values()], keptKeys);
  check("set from", Array.from(set), keptKeys);
  const pv = map.values();
  pv.next();
  check("partial map values spread", [...pv], keptValues.slice(1));
  const pk = map.keys();
  pk.next();
  check("partial map keys from", Array.from(pk), keptKeys.slice(1));
  const pe = map.entries();
  pe.next();
  check("partial map entries spread", [...pe], keptEntries.slice(1));
  const ps = set.values();
  ps.next();
  check("partial set spread", [...ps], keptKeys.slice(1));
  const psv = set.values();
  psv.next();
  check("partial set values from", Array.from(psv), keptKeys.slice(1));
  const ev = map.values();
  while (!ev.next().done) {}
  map.set("late", 99);
  check("exhausted map values spread", [...ev], []);
  check("exhausted map values from", Array.from(ev), []);
  const es = set.values();
  while (!es.next().done) {}
  set.add("late");
  check("exhausted set spread", [...es], []);
  check("exhausted set from", Array.from(es), []);
  const arr = [1, 2, 3];
  const ea = arr.values();
  while (!ea.next().done) {}
  arr.push(4);
  check("exhausted array iter spread", [...ea], []);
  check("exhausted array iter from", Array.from(ea), []);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("tombstones and iterators"),
            "ok"
        );
    }

    #[test]
    fn direct_copy_respects_holes_mutations_and_prototype_patches() {
        let check = |source: &str, expected: &str| {
            assert_eq!(
                crate::eval_fresh(source).as_deref(),
                Ok(expected),
                "{source}"
            );
        };
        check(
            r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  Array.prototype[1] = 99;
  const a = [1, , 3];
  check("spread holed", [...a], [1, 99, 3]);
  check("from holed", Array.from(a), [1, 99, 3]);
  check("max holed", [Math.max(...a)], [99]);
  const it = a[Symbol.iterator]();
  check("next holed", [it.next().value, it.next().value, it.next().value, it.next().done], [1, 99, 3, true]);
  const h = new Array(3);
  check("spread new Array", [...h], [undefined, 99, undefined]);
  check("from new Array", Array.from(h), [undefined, 99, undefined]);
  check("max new Array", [Number.isNaN(Math.max(...h))], [true]);
  delete Array.prototype[1];
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#,
            "ok",
        );
        check(
            r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const set = new Set([1, 2, 3]);
  check("mapped mutate set", Array.from(set, (v) => {
    if (v === 1) { set.delete(2); set.add(4); }
    return v;
  }), [1, 3, 4]);
  const cleared = new Set([1, 2, 3]);
  check("mapped clear set", Array.from(cleared, (v) => { cleared.clear(); return v; }), [1]);
  const map = new Map([["a", 1], ["b", 2]]);
  const it = map.values();
  check("manual map first", [it.next().value], [1]);
  map.delete("b"); map.set("c", 3);
  check("manual map rest", [...it], [3]);
  const set2 = new Set([1, 2, 3]);
  const sit = set2.values();
  check("manual set first", [sit.next().value], [1]);
  set2.delete(2); set2.add(4);
  check("manual set rest", [...sit], [3, 4]);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#,
            "ok",
        );
        check(
            r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const savedArrayIter = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function* () { yield "A"; };
  check("patched Array spread", [...[1, 2]], ["A"]);
  check("patched Array from", Array.from([1, 2]), ["A"]);
  Array.prototype[Symbol.iterator] = savedArrayIter;
  const savedMapIter = Map.prototype[Symbol.iterator];
  Map.prototype[Symbol.iterator] = function* () { yield ["M", 9]; };
  check("patched Map spread", [...new Map([[1, 2]])], [["M", 9]]);
  check("patched Map from", Array.from(new Map([[1, 2]])), [["M", 9]]);
  Map.prototype[Symbol.iterator] = savedMapIter;
  const savedSetIter = Set.prototype[Symbol.iterator];
  Set.prototype[Symbol.iterator] = function* () { yield "S"; };
  check("patched Set spread", [...new Set([1, 2])], ["S"]);
  check("patched Set from", Array.from(new Set([1, 2])), ["S"]);
  Set.prototype[Symbol.iterator] = savedSetIter;
  const savedStrIter = String.prototype[Symbol.iterator];
  String.prototype[Symbol.iterator] = function* () { yield "T"; };
  check("patched String spread", [..."ab"], ["T"]);
  check("patched String from", Array.from("ab"), ["T"]);
  String.prototype[Symbol.iterator] = savedStrIter;
  const iterProto = Object.getPrototypeOf(Object.getPrototypeOf([].values()));
  const savedIterSelf = iterProto[Symbol.iterator];
  iterProto[Symbol.iterator] = function* () { yield "I"; };
  check("patched Iterator self array spread", [...[1, 2].values()], ["I"]);
  check("patched Iterator self array from", Array.from([1, 2].values()), ["I"]);
  check("patched Iterator self map spread", [...new Map([[1, 2]]).values()], ["I"]);
  iterProto[Symbol.iterator] = savedIterSelf;
  const ownArr = [1, 2]; ownArr[Symbol.iterator] = function* () { yield 9; };
  check("own array spread", [...ownArr], [9]);
  check("own array from", Array.from(ownArr), [9]);
  const ownMap = new Map([[1, 2]]); ownMap[Symbol.iterator] = function* () { yield [9, 9]; };
  check("own map spread", [...ownMap], [[9, 9]]);
  check("own map from", Array.from(ownMap), [[9, 9]]);
  const ownSet = new Set([1, 2]); ownSet[Symbol.iterator] = function* () { yield 8; };
  check("own set spread", [...ownSet], [8]);
  check("own set from", Array.from(ownSet), [8]);
  const ownArrIt = [1, 2].values(); ownArrIt[Symbol.iterator] = function* () { yield 7; };
  check("own array iterator spread", [...ownArrIt], [7]);
  check("own array iterator from", Array.from(ownArrIt), [7]);
  const ownMapIt = new Map([[1, 2]]).values(); ownMapIt[Symbol.iterator] = function* () { yield 6; };
  check("own map iterator spread", [...ownMapIt], [6]);
  check("own map iterator from", Array.from(ownMapIt), [6]);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#,
            "ok",
        );
        check(
            r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const arrIterProto = Object.getPrototypeOf([].values());
  const savedArrNext = arrIterProto.next;
  arrIterProto.next = function () { const r = savedArrNext.call(this); if (!r.done) r.value = "x" + r.value; return r; };
  check("patched array next spread", [...[1, 2].values()], ["x1", "x2"]);
  check("patched array next from", Array.from([1, 2].values()), ["x1", "x2"]);
  check("patched array keys next", [...[1, 2].keys()], ["x0", "x1"]);
  arrIterProto.next = savedArrNext;
  const mapIterProto = Object.getPrototypeOf(new Map().values());
  const savedMapNext = mapIterProto.next;
  mapIterProto.next = function () { const r = savedMapNext.call(this); if (!r.done) r.value = r.value * 2; return r; };
  check("patched map next spread", [...new Map([["a", 1], ["b", 2]]).values()], [2, 4]);
  check("patched map next from", Array.from(new Map([["a", 1], ["b", 2]]).values()), [2, 4]);
  mapIterProto.next = savedMapNext;
  const setIterProto = Object.getPrototypeOf(new Set().values());
  const savedSetNext = setIterProto.next;
  setIterProto.next = function () { const r = savedSetNext.call(this); if (!r.done) r.value = r.value * 2; return r; };
  check("patched set next spread", [...new Set([1, 2])], [2, 4]);
  check("patched set next from", Array.from(new Set([1, 2])), [2, 4]);
  setIterProto.next = savedSetNext;
  const ownNext = [1, 2].values();
  let ownCalls = 0;
  ownNext.next = () => ownCalls++ < 1 ? { value: "own", done: false } : { value: undefined, done: true };
  check("own array iterator next spread", [...ownNext], ["own"]);
  const ownNext2 = [1, 2].values();
  let ownCalls2 = 0;
  ownNext2.next = () => ownCalls2++ < 1 ? { value: "own", done: false } : { value: undefined, done: true };
  check("own array iterator next from", Array.from(ownNext2), ["own"]);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#,
            "ok",
        );
        check(
            r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  class SubMap extends Map {}
  check("submap spread", [...new SubMap([[1, 2]])], [[1, 2]]);
  check("submap from", Array.from(new SubMap([[1, 2]])), [[1, 2]]);
  check("submap values spread", [...new SubMap([[1, 2]]).values()], [2]);
  check("submap values from", Array.from(new SubMap([[1, 2]]).values()), [2]);
  class SubMapIter extends Map { *[Symbol.iterator]() { yield "sub"; } }
  check("submapiter spread", [...new SubMapIter([[1, 2]])], ["sub"]);
  check("submapiter from", Array.from(new SubMapIter([[1, 2]])), ["sub"]);
  check("submapiter values", [...new SubMapIter([[1, 2]]).values()], [2]);
  class SubMapValues extends Map {
    values() {
      return { [Symbol.iterator]() { let i = 0; return { next: () => i < 2 ? { value: "c" + i++, done: false } : { value: undefined, done: true } }; } };
    }
  }
  check("submapvalues spread", [...new SubMapValues([[1, 2]]).values()], ["c0", "c1"]);
  check("submapvalues from", Array.from(new SubMapValues([[1, 2]]).values()), ["c0", "c1"]);
  class SubSet extends Set {}
  check("subset spread", [...new SubSet([1, 2])], [1, 2]);
  check("subset from", Array.from(new SubSet([1, 2])), [1, 2]);
  class SubSetIter extends Set { *[Symbol.iterator]() { yield 8; } }
  check("subsetiter spread", [...new SubSetIter([1, 2])], [8]);
  check("subsetiter from", Array.from(new SubSetIter([1, 2])), [8]);
  class SubArray extends Array {}
  const sa = new SubArray(); sa.push(1, 2, 3);
  check("subarray spread", [...sa], [1, 2, 3]);
  check("subarray from", Array.from(sa), [1, 2, 3]);
  class SubArrayIter extends Array { *[Symbol.iterator]() { yield "sa"; } }
  const sai = new SubArrayIter(); sai.push(1, 2, 3);
  check("subarrayiter spread", [...sai], ["sa"]);
  check("subarrayiter from", Array.from(sai), ["sa"]);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#,
            "ok",
        );
        check(
            r#"
(() => {
  Object.freeze(Array.prototype);
  const a = [1, 2, 3];
  const out = [...a, ...Array.from(a), ...new Set([4, 5]), ...new Map([[6, 7]]).values()];
  return out.join(",");
})()
"#,
            "1,2,3,1,2,3,4,5,7",
        );
        check(
            r#"
(() => {
  Object.defineProperty(Array.prototype, 0, { set() { throw new Error("boom"); } });
  const out = [...[1, 2], ...Array.from([1, 2]), ...new Set([3, 4]), ...new Map([[5, 6]]).values()];
  return out.join(",");
})()
"#,
            "1,2,1,2,3,4,6",
        );
    }

    #[test]
    fn arguments_slice_and_spread_edge_cases() {
        let script = r#"
(() => {
  const bad = [];
  const show = (value) => {
    if (!Array.isArray(value)) return String(value);
    return "[" + value.map((item) => {
      if (Object.is(item, -0)) return "-0";
      if (typeof item === "number" && Number.isNaN(item)) return "NaN";
      if (typeof item === "string") return "'" + item + "'";
      if (Array.isArray(item)) return show(item);
      return String(item);
    }).join(",") + "]";
  };
  const check = (label, actual, expected) => {
    const got = show(actual);
    const want = show(expected);
    if (got !== want) bad.push(label + " got " + got + " want " + want);
  };
  const sliceArgs = function () { return Array.prototype.slice.call(arguments, 1); };
  const argsOf = function () { return arguments; };
  const ints = (n) => { const out = []; for (let i = 0; i < n; i++) out.push(i - 2); return out; };
  const strs = (n) => { const out = []; for (let i = 0; i < n; i++) out.push("s" + i); return out; };
  const mixed = (n) => {
    const out = [];
    for (let i = 0; i < n; i++) out.push(i === 0 ? 1 : i === 1 ? "x" : i === 2 ? 2.5 : i === 3 ? -0 : i);
    return out;
  };
  for (const n of [0, 1, 2, 3, 16]) {
    for (const [name, values] of [["int", ints(n)], ["str", strs(n)], ["mixed", mixed(n)]]) {
      check("slice " + name + " " + n, sliceArgs(...values), values.slice(1));
      const args = argsOf(...values);
      check("spread arguments " + name + " " + n, [...args], values);
      check("from arguments " + name + " " + n, Array.from(args), values);
    }
  }
  const mutated = function () {
    arguments.length = 1;
    return [Array.prototype.slice.call(arguments, 0), [...arguments], Array.from(arguments)];
  };
  check("mutated length", mutated(1, 2, 3), [[1], [1], [1]]);
  const deleted = function () {
    delete arguments[1];
    const sliced = Array.prototype.slice.call(arguments, 0);
    return [
      sliced.length === 3 && sliced[0] === 1 && sliced[2] === 3 && !(1 in sliced),
      [...arguments],
      Array.from(arguments),
    ];
  };
  const dr = deleted(1, 2, 3);
  check("deleted slice", [dr[0]], [true]);
  check("deleted spread", dr[1], [1, undefined, 3]);
  check("deleted from", dr[2], [1, undefined, 3]);
  const mapped = function (a) {
    a = 99;
    return [Array.prototype.slice.call(arguments, 0), [...arguments], Array.from(arguments)];
  };
  check("mapped sloppy", mapped(1, 2), [[99, 2], [99, 2], [99, 2]]);
  return bad.length === 0 ? "ok" : bad.join(" | ");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("arguments edge cases"),
            "ok"
        );
    }

    #[test]
    fn math_min_max_spread_edge_cases() {
        let script = r#"
(() => {
  const tag = (v) => Object.is(v, -0) ? "-0" : (typeof v === "number" && Number.isNaN(v) ? "NaN" : String(v));
  const out = [];
  const push = (label, fn) => {
    try { out.push(label + "=" + tag(fn())); }
    catch (e) { out.push(label + "=" + e.name + ":" + e.message); }
  };
  push("maxEmpty", () => Math.max(...[]));
  push("minEmpty", () => Math.min(...[]));
  push("maxNegZero", () => Math.max(...[-0]));
  push("minNegZero", () => Math.min(...[-0]));
  push("maxNegPosZero", () => Math.max(...[-0, 0]));
  push("minNegPosZero", () => Math.min(...[-0, 0]));
  push("maxPosNegZero", () => Math.max(...[0, -0]));
  push("minPosNegZero", () => Math.min(...[0, -0]));
  push("maxSingle", () => Math.max(-0));
  push("maxInts", () => Math.max(...[1, 5, 3, 9]));
  push("minInts", () => Math.min(...[1, 5, 3, 9]));
  push("maxFloats", () => Math.max(...[12.5, 1999.99, 0.1, 1234567.891]));
  push("minFloats", () => Math.min(...[12.5, 1999.99, 0.1, 1234567.891]));
  push("maxNaN", () => Math.max(...[1, NaN, 2]));
  push("minNaN", () => Math.min(...[1, NaN, 2]));
  push("maxString", () => Math.max(...[1, "9", 2]));
  push("minString", () => Math.min(...[1, "9", 2]));
  push("maxSet", () => Math.max(...new Set([1, 5, 3, 9])));
  push("minSet", () => Math.min(...new Set([1, 5, 3, 9])));
  push("maxEmptySet", () => Math.max(...new Set()));
  push("minEmptySet", () => Math.min(...new Set()));
  push("maxPrefix", () => Math.max(100, ...[1, 2, 3]));
  push("minPrefix", () => Math.min(0, ...[1, 2, 3]));
  push("maxPrefixSpread", () => Math.max(1, ...[5, 2]));
  const bad = { valueOf() { throw new Error("boom"); } };
  push("maxBadArray", () => Math.max(...[1, bad]));
  push("maxBadSet", () => Math.max(...new Set([1, bad])));
  push("maxBadPrefix", () => Math.max(bad, ...[1]));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("math spread edge cases"),
            concat!(
                "maxEmpty=-Infinity|minEmpty=Infinity|maxNegZero=-0|minNegZero=-0|",
                "maxNegPosZero=0|minNegPosZero=-0|maxPosNegZero=0|minPosNegZero=-0|",
                "maxSingle=-0|maxInts=9|minInts=1|maxFloats=1234567.891|minFloats=0.1|",
                "maxNaN=NaN|minNaN=NaN|maxString=9|minString=1|maxSet=9|minSet=1|",
                "maxEmptySet=-Infinity|minEmptySet=Infinity|maxPrefix=100|minPrefix=0|",
                "maxPrefixSpread=5|maxBadArray=Error:boom|maxBadSet=Error:boom|",
                "maxBadPrefix=Error:boom"
            )
        );
    }

    #[test]
    fn direct_copy_uses_finite_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var arr = [1, 2, 3, 4]; var set = new Set([1, 2, 3, 4]);\
                 var map = new Map([['a', 1], ['b', 2], ['c', 3]]);",
            )
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        let result = engine
            .eval_script(
                "var out = [\n\
                   [...arr].join(','),\n\
                   Array.from(arr).join(','),\n\
                   [...set].join(','),\n\
                   Array.from(set).join(','),\n\
                   [...map.values()].join(','),\n\
                   Array.from(map.values()).join(','),\n\
                   [...'hello worlds'].join(''),\n\
                   Math.max(...[12.5, 1999.99, 0.1]),\n\
                   Math.max(...new Set([1, 5, 3, 9])),\n\
                 ].join('|'); out",
            )
            .expect("finite fuel direct paths");
        assert_eq!(
            result,
            "1,2,3,4|1,2,3,4|1,2,3,4|1,2,3,4|1,2,3|1,2,3|hello worlds|1999.99|9"
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(10);
        let error = engine
            .eval_script("[...'a'.repeat(200)]")
            .expect_err("fuel exhaustion");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(
            engine.realm().vm.termination_reason(),
            Some(crate::error::TerminationReason::FuelExhausted)
        );
    }

    #[test]
    fn mapped_array_from_without_9c_paths() {
        let script = r#"
(() => {
  const out = [];
  out.push(Array.from({ length: 4 }).map(String).join(","));
  out.push(Array.from({ length: 4 }, (_, i) => i * 2).join(","));
  out.push(Array.from([1, 2, 3], (v, i) => v + i).join(","));
  out.push(Array.from(new Set([2, 4, 6]).values(), (v, i) => v * 10 + i).join(","));
  let closed = false;
  const iterable = {
    [Symbol.iterator]() {
      let n = 0;
      return {
        next() { n += 1; return n <= 3 ? { value: n * 10, done: false } : { done: true }; },
        return() { closed = true; return { done: true }; },
      };
    },
  };
  out.push(Array.from(iterable, (v, i) => v + i).join(","));
  let closedThrow = false;
  const throwing = {
    [Symbol.iterator]() {
      let n = 0;
      return {
        next() { n += 1; return n <= 3 ? { value: n, done: false } : { done: true }; },
        return() { closedThrow = true; return { done: true }; },
      };
    },
  };
  try { Array.from(throwing, (v) => { if (v === 2) throw new Error("stop"); return v; }); }
  catch (e) { out.push(e.message); }
  out.push(String(closedThrow));
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(script).expect("mapped Array.from paths"),
            "undefined,undefined,undefined,undefined|0,2,4,6|1,3,5|20,41,62|10,21,32|stop|true"
        );
    }

    #[test]
    fn generator_spread_and_from_direct_handle_stack_and_yield_star() {
        let mut engine = crate::Engine::new().expect("engine");
        let script = r#"
(() => {
  function* ints(n) { for (let i = 0; i < n; i++) yield i; }
  for (const n of [0, 1, 2, 3, 4, 12]) {
    const a = [...ints(n)], b = Array.from(ints(n));
    if (a.length !== n || b.length !== n) throw new Error("len " + n);
    for (let i = 0; i < n; i++) {
      if (a[i] !== i || b[i] !== i) throw new Error("int " + n + ":" + i);
    }
  }
  function* floats() { yield -0; yield NaN; yield 1.5; }
  const fa = [...floats()], fb = Array.from(floats());
  if (!Object.is(fa[0], -0) || !Number.isNaN(fa[1]) || fa[2] !== 1.5) throw new Error("fa");
  if (!Object.is(fb[0], -0) || !Number.isNaN(fb[1]) || fb[2] !== 1.5) throw new Error("fb");
  function* objs() {
    for (let i = 0; i < 6; i++) yield { id: i, tag: "s" + i };
  }
  const oa = [...objs()], ob = Array.from(objs());
  if (oa.map((o) => o.tag + o.id).join(",") !== "s00,s11,s22,s33,s44,s55") throw new Error("oa");
  if (ob.map((o) => o.tag + o.id).join(",") !== "s00,s11,s22,s33,s44,s55") throw new Error("ob");
  function* mixed() { yield 1; yield "two"; yield { k: 3 }; yield -0; }
  const ma = [...mixed()];
  if (ma[0] !== 1 || ma[1] !== "two" || ma[2].k !== 3 || !Object.is(ma[3], -0)) throw new Error("ma");
  function* outer() {
    yield 1;
    yield [...ints(3)].join("-");
    yield 2;
  }
  if ([...outer()].join("|") !== "1|0-1-2|2") throw new Error("nested");
  const custom = {
    [Symbol.iterator]() {
      let i = 0;
      return { next() { return i < 3 ? { value: "c" + i++, done: false } : { done: true }; } };
    },
  };
  function* delegator() {
    yield* ints(2);
    yield* [10, 20];
    yield* custom;
  }
  if ([...delegator()].join(",") !== "0,1,10,20,c0,c1,c2") throw new Error("yield*");
  if (Array.from(delegator()).join(",") !== "0,1,10,20,c0,c1,c2") throw new Error("from yield*");
  function* boom() { yield 1; yield 2; throw new Error("mid"); }
  let caught = "";
  try { [...boom()]; } catch (e) { caught = e.message; }
  if (caught !== "mid") throw new Error("boom");
  const partial = ints(4);
  if (partial.next().value !== 0) throw new Error("partial0");
  if ([...partial].join(",") !== "1,2,3") throw new Error("partial rest");
  if ([...partial].length !== 0) throw new Error("exhausted");
  const ownNext = ints(3);
  let ownCount = 0;
  ownNext.next = () => ownCount < 2 ? { value: 90 + ownCount++, done: false } : { done: true };
  if ([...ownNext].join(",") !== "90,91") throw new Error("ownNext");
  const ag = (async function* () { yield 1; })();
  if (Array.from(ag).length !== 0) throw new Error("async gen");
  const genProto = Object.getPrototypeOf(ints(0));
  const origNext = genProto.next;
  try {
    let p = 0;
    genProto.next = function () { return p < 1 ? { value: 77 + p++, done: false } : { done: true }; };
    if ([...ints(3)].join(",") !== "77") throw new Error("patched proto");
  } finally {
    genProto.next = origNext;
  }
  return "ok";
})()
"#;
        assert_eq!(engine.eval_script(script).expect("generator tests"), "ok");
        assert!(engine.realm().vm.handle_stack.is_empty());

        let mut fuel_engine = crate::Engine::new().expect("engine");
        fuel_engine.realm_mut().vm.reset_fuel(200);
        let err = fuel_engine
            .eval_script("[...(function* () { while (true) yield 1; })()]")
            .expect_err("generator fuel exhaustion");
        assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert!(fuel_engine.realm().vm.handle_stack.is_empty());
    }

    #[test]
    fn custom_iterable_direct_collect_edge_cases_and_gc() {
        let mut engine = crate::Engine::new().expect("engine");
        let script = r#"
(() => {
  const makeInts = (n) => ({
    [Symbol.iterator]() {
      let i = 0;
      return { next() { return i < n ? { value: i++, done: false } : { done: true }; } };
    },
  });
  for (const n of [0, 1, 2, 3, 4, 12]) {
    const a = [...makeInts(n)], b = Array.from(makeInts(n));
    if (a.length !== n || b.length !== n) throw new Error("len " + n);
    for (let i = 0; i < n; i++) {
      if (a[i] !== i || b[i] !== i) throw new Error("val " + n + ":" + i);
    }
  }
  const special = {
    [Symbol.iterator]() {
      const vals = [-0, NaN, 2.5];
      let i = 0;
      return { next() { return i < vals.length ? { value: vals[i++], done: false } : { done: true }; } };
    },
  };
  const sa = [...special], sb = Array.from(special);
  if (!Object.is(sa[0], -0) || !Number.isNaN(sa[1]) || sa[2] !== 2.5) throw new Error("sa");
  if (!Object.is(sb[0], -0) || !Number.isNaN(sb[1]) || sb[2] !== 2.5) throw new Error("sb");
  const freshObjs = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i >= 6) return { done: true };
          const cur = i++;
          return { value: { n: cur, s: "o" + cur }, done: false };
        },
      };
    },
  };
  if ([...freshObjs].map((x) => x.s + x.n).join(",") !== "o00,o11,o22,o33,o44,o55") throw new Error("objs");
  const proto = {
    [Symbol.iterator]() {
      let i = 0;
      return { next() { return i < 2 ? { value: i++ + 5, done: false } : { done: true }; } };
    },
  };
  if ([...Object.create(proto)].join(",") !== "5,6") throw new Error("inherited");
  const log = [];
  const getterIter = {};
  Object.defineProperty(getterIter, Symbol.iterator, {
    get() {
      log.push("getIter");
      return function () {
        log.push("callIter");
        let i = 0;
        const it = {};
        Object.defineProperty(it, "next", {
          get() {
            log.push("getNext");
            return () => i < 2 ? { value: i++, done: false } : { done: true };
          },
        });
        return it;
      };
    },
  });
  if ([...getterIter].join(",") !== "0,1" || log.join(",") !== "getIter,callIter,getNext") {
    throw new Error("getter order: " + log.join(","));
  }
  if (Array.from({ length: 2 }).length !== 2) throw new Error("array-like");
  const assertTypeError = (fn, tag) => {
    try { fn(); } catch (e) { if (e instanceof TypeError) return; }
    throw new Error("expected TypeError: " + tag);
  };
  assertTypeError(() => [...{}], "plain obj");
  assertTypeError(() => [...{ [Symbol.iterator]: 123 }], "non-callable iter");
  assertTypeError(() => [...{ [Symbol.iterator]() { return 42; } }], "non-obj iterator");
  assertTypeError(() => [...{ [Symbol.iterator]() { return {}; } }], "missing next");
  assertTypeError(() => [...{ [Symbol.iterator]() { return { next: 7 }; } }], "non-callable next");
  assertTypeError(() => [...{ [Symbol.iterator]() { return { next() { return 9; } }; } }], "non-obj step");
  const boundIter = {
    [Symbol.iterator]: (function (tag) {
      let i = 0;
      return { next() { return i < 2 ? { value: tag + i++, done: false } : { done: true }; } };
    }).bind(null, "b"),
  };
  if ([...boundIter].join(",") !== "b0,b1") throw new Error("bound");
  const genIter = { *[Symbol.iterator]() { yield 3; yield 4; } };
  if ([...genIter].join(",") !== "3,4") throw new Error("genIter");
  let paramCalls = 0;
  const paramNext = {
    [Symbol.iterator]() {
      paramCalls++;
      let i = 0;
      return { next(a = 10) { return i < 2 ? { value: a + i++, done: false } : { done: true }; } };
    },
  };
  if ([...paramNext].join(",") !== "10,11" || paramCalls !== 1) throw new Error("paramNext");
  const makeStep = (value, done) => ({ value, done });
  const helperStep = {
    [Symbol.iterator]() {
      let i = 0;
      return { next() { return i < 4 ? makeStep(i++ * 2, false) : makeStep(undefined, true); } };
    },
  };
  if ([...helperStep].join(",") !== "0,2,4,6") throw new Error("helperStep");
  const throwing = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i === 2) throw new Error("next boom");
          return { value: i++, done: false };
        },
      };
    },
  };
  let errMsg = "";
  try { [...throwing]; } catch (e) { errMsg = e.message; }
  if (errMsg !== "next boom") throw new Error("throwing");
  const nested = {
    [Symbol.iterator]() {
      let i = 0;
      return {
        next() {
          if (i >= 2) return { done: true };
          const cur = i++;
          return { value: [...makeInts(cur + 1)].join("-"), done: false };
        },
      };
    },
  };
  if ([...nested].join("|") !== "0|0-1") throw new Error("nested");
  return "ok";
})()
"#;
        assert_eq!(
            engine.eval_script(script).expect("custom iterable tests"),
            "ok"
        );
        assert!(engine.realm().vm.handle_stack.is_empty());

        for expr in [
            "[...{ [Symbol.iterator]() { return { next() { return { value: 1, done: false }; } }; } }]",
            "Array.from({ [Symbol.iterator]() { return { next() { return { value: 1, done: false }; } }; } })",
        ] {
            let mut fuel_engine = crate::Engine::new().expect("engine");
            fuel_engine.realm_mut().vm.reset_fuel(200);
            let err = fuel_engine
                .eval_script(expr)
                .expect_err("custom fuel exhaustion");
            assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
            assert!(fuel_engine.realm().vm.handle_stack.is_empty());
        }
    }
}
