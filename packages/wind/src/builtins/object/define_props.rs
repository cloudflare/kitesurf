// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn create_shortcut_handles_null_proto_descriptors_and_bailouts() {
        let source = r#"(() => {
          const out = [];
          const base = { kind() { return 7; } };
          const n0 = Object.create(null);
          const f0 = Object.create(base);
          const f1 = Object.create(base, undefined);
          const f2 = Object.create(base, {});
          out.push([
            Object.getPrototypeOf(n0) === null,
            Object.getPrototypeOf(f0) === base,
            Object.getPrototypeOf(f1) === base,
            Object.getPrototypeOf(f2) === base,
            f0.kind(),
          ].join(","));

          const d0 = Object.create(base, {
            x: { value: 10, writable: true, enumerable: true, configurable: true },
            y: { get() { return this.x + 1; }, enumerable: true },
          });
          const dx = Object.getOwnPropertyDescriptor(d0, "x");
          const dy = Object.getOwnPropertyDescriptor(d0, "y");
          out.push([
            d0.x, d0.y, d0.kind(), Object.keys(d0).join(""),
            dx.writable, dx.enumerable, dx.configurable,
            typeof dy.get, dy.set === undefined, dy.enumerable, dy.configurable,
          ].join(","));

          const d1 = Object.create(null, {
            a: {},
            b: { get: undefined },
            c: { set: undefined },
            u: { value: 5, get bad() { throw new Error("boom"); } },
          });
          const da = Object.getOwnPropertyDescriptor(d1, "a");
          const db = Object.getOwnPropertyDescriptor(d1, "b");
          const dc = Object.getOwnPropertyDescriptor(d1, "c");
          out.push([
            "value" in da, da.value === undefined, da.writable, da.enumerable, da.configurable,
            "get" in db, db.get === undefined, db.set === undefined,
            "set" in dc, dc.get === undefined, dc.set === undefined,
            d1.u,
          ].join(","));

          const bag = Object.create({ inh: { value: 1 } });
          Object.defineProperty(bag, "hid", { value: { value: 2 }, enumerable: false });
          bag.own = { value: 3 };
          const fromBag = Object.create(base, bag);
          out.push(["inh" in fromBag, "hid" in fromBag, fromBag.own].join(","));

          Object.defineProperty(
            Object.prototype, "enumerable", { value: true, configurable: true },
          );
          const ep = Object.create(base, { p: { value: 4 } });
          const epEnum = Object.getOwnPropertyDescriptor(ep, "p").enumerable;
          delete Object.prototype.enumerable;
          const ep2 = Object.create(base, { p: { value: 4 } });
          out.push([epEnum, Object.getOwnPropertyDescriptor(ep2, "p").enumerable].join(","));

          const sym = Symbol("k");
          const extra = Object.create(base, {
            s: { get() { return this._s; }, set(v) { this._s = v; }, enumerable: true },
            [sym]: { value: 9 },
            0: { value: 3, enumerable: true },
          });
          extra.s = 12;
          const tenBag = {};
          for (let i = 0; i < 10; i++) tenBag["k" + i] = { value: i + 1 };
          const ten = Object.create(base, tenBag);
          let sum = 0;
          for (let i = 0; i < 10; i++) sum += ten["k" + i];
          out.push([extra.s, extra[sym], extra[0], sum].join(","));

          const errs = [];
          for (const fn of [
            () => Object.create(),
            () => Object.create(42),
            () => Object.create(base, null),
            () => Object.create(base, "ab"),
            () => Object.create(base, { a: { value: 1 }, b: 42 }),
            () => Object.create(base, { a: { get: 5 } }),
            () => Object.create(base, { a: { value: 1, get: undefined } }),
            () => new Object.create(null),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push(errs.join(","));

          return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true,true,true,true,7|\
             10,11,7,xy,true,true,true,function,true,true,false|\
             true,true,false,false,false,true,true,true,true,true,true,5|\
             false,false,3|true,false|12,9,3,55|\
             TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script("var base = { kind() { return 1; } }; 0;")
                .expect("setup");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(() => { let s = 0; \
                     for (let i = 0; i < 32; i++) { \
                       const a = Object.create(null); \
                       const b = Object.create(base); \
                       const c = Object.create(base, {}); \
                       const d = Object.create(base, { \
                         x: { value: i, writable: true, enumerable: true, configurable: true }, \
                         y: { get() { return 1; } }, \
                       }); \
                       s += (a ? 0 : 1) + b.kind() + c.kind() + d.x + d.y; \
                     } return s; })()",
                )
                .expect("shortcut loop");
            assert_eq!(sum, "592");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }

    #[test]
    fn define_properties_shortcut_handles_plain_accessors_proto_cache_and_atomicity() {
        let source = r#"(() => {
          const out = [];
          const t0 = {};
          const ret = Object.defineProperties(t0, {
            a: { value: 7 },
            b: { get() { return 3; }, enumerable: true },
          });
          const da = Object.getOwnPropertyDescriptor(t0, "a");
          const db = Object.getOwnPropertyDescriptor(t0, "b");
          out.push([
            ret === t0, t0.a, t0.b, Object.keys(t0).join(""),
            da.writable, da.enumerable, da.configurable,
            typeof db.get, db.set === undefined, db.enumerable, db.configurable,
          ].join(","));

          const t1 = { first: 1 };
          Object.defineProperties(t1, {
            second: { value: 2, enumerable: true },
            third: { get() { return this.first + this.second; } },
          });
          out.push([t1.first, t1.second, t1.third, Object.keys(t1).join(",")].join(","));

          const a1 = {}, a2 = {};
          let e1 = "", e2 = "";
          try { Object.defineProperties(a1, { ok: { value: 1 }, bad: 99 }); }
          catch (e) { e1 = e.name; }
          try { Object.defineProperties(a2, { ok: { value: 1 }, bad: { value: 2, get: undefined } }); }
          catch (e) { e2 = e.name; }
          out.push([e1, "ok" in a1, e2, "ok" in a2].join(","));

          const r = { a: 1 };
          Object.defineProperties(r, { a: { value: 2, writable: false }, b: { value: 3 } });
          const self = { a: { value: 9 } };
          Object.defineProperties(self, self);
          out.push([r.a, Object.getOwnPropertyDescriptor(r, "a").writable, r.b, self.a].join(","));

          const p = {};
          const c = Object.create(p);
          let before;
          for (let i = 0; i < 4; i++) before = c.x;
          Object.defineProperties(p, { x: { value: 42 }, y: { get() { return 7; } } });
          let afterX, afterY;
          for (let i = 0; i < 4; i++) { afterX = c.x; afterY = c.y; }
          out.push([String(before), afterX, afterY].join(","));

          const frz = Object.freeze({});
          const frzOk = Object.defineProperties(frz, {}) === frz;
          const primOk = Object.defineProperties({}, 42);
          const errs = [];
          for (const fn of [
            () => Object.defineProperties(Object.preventExtensions({}), { a: { value: 1 } }),
            () => Object.defineProperties({}, "ab"),
            () => Object.defineProperties(1, {}),
            () => Object.defineProperties({}, null),
            () => Object.defineProperties({}),
            () => new Object.defineProperties({}, {}),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push([frzOk, typeof primOk, errs.join(",")].join(":"));

          const log = [];
          const gProps = {
            get a() { log.push("a"); return { value: 1 }; },
            get b() { log.push("b"); return { value: 2 }; },
          };
          const go = Object.defineProperties({}, gProps);
          out.push([go.a, go.b, log.join("")].join(","));

          const traps = [];
          const pr = new Proxy(
            {}, { defineProperty(t, k, d) { traps.push(k + "=" + d.value); return true; } },
          );
          Object.defineProperties(pr, { p: { value: 5 }, q: { value: 6 } });
          Object.defineProperties(globalThis, { __dp_multi: { value: 88, configurable: true } });
          const gv = [globalThis.__dp_multi, __dp_multi].join(",");
          delete globalThis.__dp_multi;
          out.push([traps.join(","), gv].join(":"));

          return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true,7,3,b,false,false,false,function,true,true,false|\
             1,2,3,first,second|TypeError,false,TypeError,false|2,false,3,9|\
             undefined,42,7|\
             true:object:TypeError,TypeError,TypeError,TypeError,TypeError,TypeError|\
             1,2,ab|p=5,q=6:88,88",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let sum = engine
                .eval_script(
                    "(() => { let s = 0; \
                     for (let i = 0; i < 32; i++) { \
                       const o = Object.defineProperties({}, { \
                         a: { value: i }, \
                         b: { get() { return 1; } }, \
                       }); \
                       Object.defineProperties(o, {}); \
                       s += o.a + o.b; \
                     } return s; })()",
                )
                .expect("shortcut loop");
            assert_eq!(sum, "528");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }
}
