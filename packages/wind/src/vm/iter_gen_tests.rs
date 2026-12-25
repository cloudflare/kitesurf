// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[cfg(test)]
mod tests {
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
}
