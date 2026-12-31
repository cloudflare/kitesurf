// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{error}: {source}"))
}

fn check_cases(cases: &[(&str, &str)]) {
    for &(source, expected) in cases {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn proxy_for_in_yields_invented_keys_and_skips_has_trap() {
    let cases: &[(&str, &str)] = &[
        (
            r#"const log = []; const p = new Proxy({ a: 1 }, {
  ownKeys() { log.push("ownKeys"); return ["a", "b"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  has() { throw new Error("has"); },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "a,b|ownKeys,desc:a,desc:b",
        ),
        (
            r#"const log = []; const p = new Proxy({ b: 1 }, {
  ownKeys() { log.push("ownKeys"); return ["b", "a"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  has() { throw new Error("has"); },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "b,a|ownKeys,desc:b,desc:a",
        ),
        (
            r#"const log = []; const p = new Proxy({}, {
  ownKeys() { log.push("ownKeys"); return ["2", "b", "1", "a"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { log.push("proto"); return null; },
});
const keys = []; for (const k in p) { keys.push(k); log.push("body:" + k); }
keys.join() + "|" + log.join()"#,
            "2,b,1,a|ownKeys,proto,desc:2,body:2,desc:b,body:b,desc:1,body:1,desc:a,body:a",
        ),
        (
            r#"const log = []; const p = new Proxy({ a: 1 }, {
  ownKeys() { log.push("ownKeys"); return ["a"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    return { value: 1, configurable: true }; },
  getPrototypeOf() { log.push("proto"); return null; },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "|ownKeys,proto,desc:a",
        ),
        (
            r#"const log = []; const p = new Proxy({}, {
  ownKeys() { log.push("ownKeys"); return [Symbol("s"), "a"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + String(k));
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { return null; },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "a|ownKeys,desc:a",
        ),
        (
            r#"const log = []; const target = [10, 20]; const p = new Proxy(target, {
  ownKeys() { log.push("ownKeys"); return ["0", "1", "5", "length"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "5") return { value: 99, enumerable: true, configurable: true };
    return Reflect.getOwnPropertyDescriptor(t, k); },
});
const keys = []; for (const k in p) { keys.push(k); log.push("body:" + k); }
keys.join() + "|" + log.join()"#,
            "0,1,5|ownKeys,desc:0,body:0,desc:1,body:1,desc:5,body:5,desc:length",
        ),
    ];
    check_cases(cases);
}

#[test]
fn proxy_for_in_non_enumerable_shadowing_and_prototypes() {
    let cases: &[(&str, &str)] = &[
        (
            r#"const log = []; const proto = { a: 1, c: 2 };
const p = new Proxy(Object.create(proto), {
  ownKeys() { log.push("ownKeys"); return ["a", "b"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "a") return { value: 1, enumerable: false, configurable: true };
    if (k === "b") return { value: 2, enumerable: true, configurable: true };
    return undefined; },
  getPrototypeOf() { log.push("proto"); return proto; },
});
const keys = []; for (const k in p) { keys.push(k); log.push("body:" + k); }
keys.join() + "|" + log.join()"#,
            "b,c|ownKeys,proto,desc:a,desc:b,body:b,desc:c,proto,body:c",
        ),
        (
            r#"const log = []; const proto = { inherited: 1 };
const p = new Proxy(Object.create(proto), {
  ownKeys() { log.push("ownKeys"); return ["x"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "x") return { value: 1, enumerable: true, configurable: true };
    if (k === "inherited") return { value: 1, enumerable: false, configurable: true };
    return undefined; },
  getPrototypeOf() { log.push("proto"); return proto; },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "x|ownKeys,proto,desc:x,desc:inherited",
        ),
        (
            r#"const log = []; const proto = { inherited: 1 };
const p = new Proxy(Object.create(proto), {
  ownKeys() { log.push("ownKeys"); return ["x"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "x") return { value: 1, enumerable: true, configurable: true };
    return undefined; },
  getPrototypeOf() { log.push("proto"); return proto; },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "x,inherited|ownKeys,proto,desc:x,desc:inherited,proto",
        ),
        (
            r#"const log = []; const protos = [{ p: 1 }, { q: 2 }, { r: 3 }]; let i = 0;
const p = new Proxy({}, {
  ownKeys() { log.push("ownKeys"); return ["a"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k); return undefined; },
  getPrototypeOf() { log.push("proto" + (++i)); return protos[i - 1]; },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "|ownKeys,proto1,desc:a,proto2,desc:p,proto3",
        ),
        (
            r#"const log = []; const P2 = new Proxy({ x: 1, y: 2 }, {
  ownKeys() { log.push("P2.ownKeys"); return ["x", "y"]; },
  getOwnPropertyDescriptor(t, k) { log.push("P2.desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { log.push("P2.proto"); return null; },
});
const P1 = new Proxy({}, {
  ownKeys() { log.push("P1.ownKeys"); return ["a", "x"]; },
  getOwnPropertyDescriptor(t, k) { log.push("P1.desc:" + k);
    if (k === "a") return { value: 1, enumerable: true, configurable: true };
    if (k === "x") return { value: 1, enumerable: false, configurable: true };
    return undefined; },
  getPrototypeOf() { log.push("P1.proto"); return P2; },
});
const keys = []; for (const k in P1) { keys.push(k); log.push("body:" + k); }
keys.join() + "|" + log.join()"#,
            concat!(
                "a,y|P1.ownKeys,P1.proto,P2.ownKeys,P2.proto,P1.desc:a,body:a,",
                "P1.desc:x,P1.desc:y,P1.proto,P2.desc:y,body:y"
            ),
        ),
        (
            r#"const log = []; const P = new Proxy({ b: 1 }, {
  ownKeys() { log.push("P.ownKeys"); return ["b", "inv"]; },
  getOwnPropertyDescriptor(t, k) { log.push("P.desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { log.push("P.proto"); return null; },
});
const o = Object.create(P); o.m = 1;
const keys = []; for (const k in o) keys.push(k); keys.join() + "|" + log.join()"#,
            "m,b,inv|P.ownKeys,P.proto,P.desc:b,P.desc:inv",
        ),
        (
            r#"const log = []; const P = new Proxy({}, {
  ownKeys() { log.push("P.own"); return ["a", "x"]; },
  getOwnPropertyDescriptor(t, k) { log.push("P.desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { return null; },
});
const o = Object.create(P);
Object.defineProperty(o, "x", { value: 1, enumerable: false, configurable: true });
o.first = 1;
const keys = []; for (const k in o) { keys.push(k);
  if (k === "first") { log.push("body:first"); delete o.x; }
  else log.push("body:" + k); }
keys.join() + "|" + log.join()"#,
            "first,a|P.own,body:first,P.desc:a,body:a",
        ),
        (
            r#"const log = []; const P = new Proxy({}, {
  ownKeys() { log.push("P.own"); return ["b"]; },
  getOwnPropertyDescriptor(t, k) { log.push("P.desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { log.push("P.proto"); return null; },
});
const o = Object.create(P); o.a = 1; o.b = 2;
const keys = []; for (const k in o) { keys.push(k);
  log.push("body:" + k);
  if (k === "a") delete o.b; }
keys.join() + "|" + log.join()"#,
            "a,b|P.own,P.proto,body:a,P.desc:b,body:b",
        ),
    ];
    check_cases(cases);
}

#[test]
fn proxy_for_in_mutations_during_iteration() {
    let cases: &[(&str, &str)] = &[
        (
            r#"const log = []; const target = { a: 1, b: 2, c: 3 };
const p = new Proxy(target, {
  ownKeys() { log.push("ownKeys"); return ["a", "b", "c"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    return Reflect.getOwnPropertyDescriptor(t, k); },
  getPrototypeOf() { log.push("proto"); return null; },
});
const keys = []; for (const k in p) { keys.push(k); log.push("body:" + k);
  if (k === "a") {
    Object.defineProperty(target, "b", { enumerable: false });
    delete target.c; }
}
keys.join() + "|" + log.join()"#,
            "a|ownKeys,proto,desc:a,body:a,desc:b,desc:c,proto",
        ),
        (
            r#"const log = []; const target = { a: 1, b: 2, c: 3 };
const p = new Proxy(target, {
  ownKeys() { log.push("ownKeys"); return ["a", "b", "c"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "a") delete t.b;
    return Reflect.getOwnPropertyDescriptor(t, k); },
  getPrototypeOf() { log.push("proto"); return null; },
});
const keys = []; for (const k in p) keys.push(k); keys.join() + "|" + log.join()"#,
            "a,c|ownKeys,proto,desc:a,desc:b,proto,desc:c",
        ),
        (
            r#"const log = []; const proto = { p: 1, q: 2 };
const target = Object.create(proto);
const p = new Proxy(target, {
  ownKeys() { log.push("own"); return ["a"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "a") return { value: 1, enumerable: true, configurable: true };
    return undefined; },
  getPrototypeOf() { log.push("proto"); return proto; },
});
const keys = []; for (const k in p) { keys.push(k); log.push("body:" + k);
  if (k === "a") delete proto.p; }
keys.join() + "|" + log.join()"#,
            "a,q|own,proto,desc:a,body:a,desc:p,proto,desc:q,proto,body:q",
        ),
        (
            r#"const log = []; const p = new Proxy({ a: 1, b: 2 }, {
  ownKeys() { log.push("ownKeys"); return ["a", "b"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { log.push("proto"); return null; },
});
function* g() { for (const k in p) yield k; }
const it = g(); const first = it.next(); const log1 = log.join();
const second = it.next(); const log2 = log.join();
first.value + "|" + log1 + "|" + second.value + "|" + log2"#,
            "a|ownKeys,proto,desc:a|b|ownKeys,proto,desc:a,desc:b",
        ),
    ];
    check_cases(cases);
}

#[test]
fn proxy_for_in_errors_revocation_and_invariants() {
    let cases: &[(&str, &str)] = &[
        (
            r#"const log = []; const out = []; const p = new Proxy({ a: 1, b: 2 }, {
  ownKeys() { log.push("ownKeys"); return ["a", "b"]; },
  getPrototypeOf() { log.push("proto"); return null; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "b") throw new RangeError("boom");
    return { value: 1, enumerable: true, configurable: true }; },
});
let caught; try { for (const k in p) out.push(k); } catch (e) { caught = e.name + ":" + e.message; }
out.join() + "|" + caught + "|" + log.join()"#,
            "a|RangeError:boom|ownKeys,proto,desc:a,desc:b",
        ),
        (
            r#"const out = []; const p = new Proxy({ a: 1 }, {
  ownKeys() { throw new RangeError("own"); },
  getOwnPropertyDescriptor() { return undefined; },
});
let caught; try { for (const k in p) out.push(k); } catch (e) { caught = e.name + ":" + e.message; }
out.join() + "|" + caught"#,
            "|RangeError:own",
        ),
        (
            r#"const out = []; const p = new Proxy({ a: 1 }, {
  ownKeys() { return ["a"]; },
  getPrototypeOf() { throw new RangeError("proto"); },
});
let caught; try { for (const k in p) out.push(k); } catch (e) { caught = e.name + ":" + e.message; }
out.join() + "|" + caught"#,
            "|RangeError:proto",
        ),
        (
            r#"const out = []; const p = new Proxy({ a: 1 }, {
  ownKeys() { return ["a"]; },
  getOwnPropertyDescriptor() { return undefined; },
  getPrototypeOf() { throw new RangeError("proto"); },
});
let caught; try { for (const k in p) out.push(k); } catch (e) { caught = e.name + ":" + e.message; }
out.join() + "|" + caught"#,
            "|RangeError:proto",
        ),
        (
            r#"const out = []; const { proxy, revoke } = Proxy.revocable({ a: 1 }, {
  ownKeys() { return ["a"]; },
  getOwnPropertyDescriptor() {
    return { value: 1, enumerable: true, configurable: true }; },
});
revoke();
let caught = ""; try { for (const k in proxy) out.push(k); } catch (e) { caught = e.name; }
out.join() + "|" + caught"#,
            "|TypeError",
        ),
        (
            r#"const log = []; const out = [];
const { proxy, revoke } = Proxy.revocable({ a: 1, b: 2 }, {
  ownKeys() { return ["a", "b"]; },
  getOwnPropertyDescriptor() {
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { return null; },
});
let caught = ""; try {
  for (const k in proxy) {
    out.push(k); log.push("body:" + k);
    if (k === "a") revoke();
  }
} catch (e) { caught = e.name; }
out.join() + "|" + caught + "|" + log.join()"#,
            "a|TypeError|body:a",
        ),
        (
            r#"const out = []; const log = [];
const { proxy, revoke } = Proxy.revocable({ a: 1, b: 2 }, {
  ownKeys() { log.push("ownKeys"); return ["a", "b"]; },
  getOwnPropertyDescriptor(t, k) { log.push("desc:" + k);
    if (k === "b") revoke();
    return { value: 1, enumerable: true, configurable: true }; },
  getPrototypeOf() { log.push("proto"); return null; },
});
for (const k in proxy) out.push(k);
out.join() + "|" + log.join()"#,
            "a,b|ownKeys,proto,desc:a,desc:b",
        ),
        (
            r#"let caught = ""; try {
  const p = new Proxy({ a: 1 }, {
    ownKeys() { return ["a", "a"]; },
    getOwnPropertyDescriptor() {
      return { value: 1, enumerable: true, configurable: true };
    },
  });
  for (const k in p) {}
} catch (e) { caught = e.name; } caught"#,
            "TypeError",
        ),
        (
            r#"let caught = ""; try {
  const t = {};
  Object.defineProperty(t, "x", { value: 1, enumerable: true, configurable: false });
  const p = new Proxy(t, { ownKeys() { return []; } });
  for (const k in p) {}
} catch (e) { caught = e.name; } caught"#,
            "TypeError",
        ),
        (
            r#"let caught = ""; try {
  const p = new Proxy({}, {
    ownKeys() { return ["a"]; },
    getPrototypeOf() { return 5; },
  });
  for (const k in p) {}
} catch (e) { caught = e.name; } caught"#,
            "TypeError",
        ),
        (
            r#"let p;
p = new Proxy({}, {
  ownKeys() { return ["a"]; },
  getOwnPropertyDescriptor() { return undefined; },
  getPrototypeOf() { return p; },
});
const out = [];
for (const k in p) out.push(k);
out.join()"#,
            "",
        ),
    ];
    check_cases(cases);
}
