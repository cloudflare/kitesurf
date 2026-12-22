// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unusual objects that pages do use, where a shortcut for ordinary ones must not answer. The
//! expected values follow the specification and are what V8 returns.

/// Evaluates each script. In it, `t` calls a function and returns the name of what it throws.
fn check(cases: &[(&str, &str)]) {
    const CATCH: &str = "const t = (f) => { try { return f() } catch (e) { return e.name } };";
    for (source, expected) in cases {
        let result = crate::eval_fresh(&format!("{CATCH} String(eval({source:?}))"));
        assert_eq!(result.as_deref(), Ok(*expected), "{source}");
    }
}

#[test]
fn arrays_that_refuse_changes() {
    check(&[
        (
            r##"const a = Object.freeze([1, 2]); [t(() => a.push()), t(() => a.push(3)), t(() => a.pop()), t(() => a.splice(0, 1)), t(() => a.sort()), t(() => a.reverse()), t(() => a.fill(0)), t(() => { a.length = 0 }), a.join()]"##,
            r##"TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,,1,2"##,
        ),
        (
            r##"const a = Object.seal([1, 2]); [t(() => a.push(3)), t(() => a.pop()), a.length, t(() => a.shift()), t(() => a.fill(7).join()), t(() => a.splice(0, 1)), a.join()]"##,
            r##"TypeError,TypeError,2,TypeError,7,7,TypeError,7,7"##,
        ),
        (
            r##"const a = Object.preventExtensions([1, 2]); [t(() => a.push(3)), a.length, t(() => a.pop()), t(() => a.push(2)), a.join()]"##,
            r##"TypeError,2,2,TypeError,1"##,
        ),
        (
            r##"const a = Object.defineProperty([1, 2, 3], 'length', { writable: false }); [t(() => a.push(4)), t(() => a.pop()), 2 in a, t(() => a.unshift(0)), a.length, a.join()]"##,
            r##"TypeError,TypeError,false,TypeError,3,0,1,2"##,
        ),
        (
            r##"const a = [1, 2, 3]; Object.defineProperty(a, 1, { configurable: false }); a.length = 0; [a.length, a.join(), t(() => { 'use strict'; a.length = 0 }), t(() => a.splice(0, 2)), a.length]"##,
            r##"2,1,2,TypeError,TypeError,2"##,
        ),
        (
            r##"const a = [1, 2, 3]; Object.defineProperty(a, 0, { writable: false }); a[0] = 9; [a[0], t(() => a.reverse()), t(() => a.fill(0)), t(() => a.sort()), t(() => a.shift()), a.join()]"##,
            r##"1,TypeError,TypeError,TypeError,TypeError,1,2,3"##,
        ),
        (
            r##"const a = []; Object.defineProperty(a, 5, { get: () => 'g', enumerable: true, configurable: true }); [a.length, a.join('-'), Object.keys(a).join(), a.indexOf('g'), a.push(1), a.length, JSON.stringify(a)]"##,
            r##"6,-----g,5,5,7,7,[null,null,null,null,null,"g",1]"##,
        ),
    ]);
}

#[test]
fn holes_and_inherited_elements() {
    check(&[
        (
            r##"Array.prototype[1] = 'p'; const a = [0, , 2]; const r = [a.join(), a.indexOf('p'), a.includes('p'), a.slice().hasOwnProperty(1), a.concat().hasOwnProperty(1), [...a].join(), a.map((x) => x).join(), a.reverse().hasOwnProperty(1), a.pop(), JSON.stringify([, , 3])]; delete Array.prototype[1]; r"##,
            r##"0,p,2,1,true,true,true,0,p,2,0,p,2,false,0,[null,"p",3]"##,
        ),
        (
            r##"Array.prototype[2] = 'p'; const a = [1, 2, , 4]; const r = [a.shift(), a.hasOwnProperty(1), a.join(), a.length]; delete Array.prototype[2]; r"##,
            r##"1,true,2,p,4,3"##,
        ),
        (
            r##"Array.prototype[2] = 'p'; const a = [5, 4, , 1]; a.sort(); const r = [a.join(), a.hasOwnProperty(2), a.hasOwnProperty(3), a.length]; delete Array.prototype[2]; r"##,
            r##"1,4,5,p,true,true,4"##,
        ),
        (
            r##"Object.defineProperty(Array.prototype, 0, { get: () => 'g', set(v) { seen += v }, configurable: true }); let seen = ''; const a = []; a[0] = 1; a.push(2); const r = [a.length, a.hasOwnProperty(0), a[0], seen, [3][0], [4].map((x) => x)[0], [5].concat(6)[0], Array.of(7)[0]]; delete Array.prototype[0]; r"##,
            r##"1,false,g,12,3,4,5,7"##,
        ),
        (
            r##"const a = [1, , 3]; [a.findIndex((x) => x === undefined), a.indexOf(undefined), a.includes(undefined), a.forEach.length, Object.keys(a).length, a.flat().length, a.reduce((n) => n + 1, 0), a.lastIndexOf(undefined), a.toSorted().hasOwnProperty(2), a.with(0, 0).hasOwnProperty(1), a.every((x) => x)]"##,
            r##"1,-1,true,1,2,2,2,-1,true,true,true"##,
        ),
        (
            r##"const a = [1, 2, 3]; const seen = []; a.forEach((x, i) => { seen.push(x); if (i === 0) a.length = 1; if (i === 0) a.push('new') }); const b = [1, 2, 3].filter((x, i, l) => { l.pop(); return true }); [seen.join(), b.join()]"##,
            r##"1,new,1,2"##,
        ),
    ]);
}

#[test]
fn arguments_objects() {
    check(&[
        (
            r##"function f(a, b) { arguments[0] = 'x'; b = 'y'; return [a, arguments[1], arguments.length] } f(1, 2)"##,
            r##"x,y,2"##,
        ),
        (
            r##"function f(a) { arguments[0] = 'x'; a = 'y'; return [a, arguments[0], arguments.length] } f()"##,
            r##"y,x,0"##,
        ),
        (
            r##"function f(a) { delete arguments[0]; arguments[0] = 'x'; return [a, arguments[0], Object.keys(arguments).join()] } f(1)"##,
            r##"1,x,0"##,
        ),
        (
            r##"function f(a) { Object.defineProperty(arguments, 0, { writable: false }); a = 2; return [a, arguments[0]] } f(1)"##,
            r##"2,1"##,
        ),
        (
            r##"function f(a) { Object.freeze(arguments); a = 2; return [a, arguments[0], Object.isFrozen(arguments)] } f(1)"##,
            r##"2,1,true"##,
        ),
        (
            r##"function f(a) { 'use strict'; a = 2; return [arguments[0], t(() => arguments.callee)] } f(1)"##,
            r##"1,TypeError"##,
        ),
        (
            r##"function f(a, b = 1) { a = 2; return [arguments[0], arguments.length] } f(1)"##,
            r##"1,1"##,
        ),
        (
            r##"function f() { arguments.length = 1; return [[...arguments].length, Array.from(arguments).length, Array.prototype.slice.call(arguments).length] } f(1, 2, 3)"##,
            r##"1,1,1"##,
        ),
        (
            r##"function f() { arguments[Symbol.iterator] = function* () { yield 'i' }; return [...arguments] } f(1, 2)"##,
            r##"i"##,
        ),
        (
            r##"function f(a) { [].shift.call(arguments); return [a, arguments[0], arguments.length] } f(1, 2)"##,
            r##"2,2,1"##,
        ),
        (
            r##"function f(a, b) { [].sort.call(arguments); return [a, b] } f(2, 1)"##,
            r##"1,2"##,
        ),
    ]);
}

#[test]
fn functions_with_changed_properties() {
    check(&[
        (
            r##"function f(a, b) {} f.name = 'x'; const n = f.name; Object.defineProperty(f, 'name', { value: 'y' }); Object.defineProperty(f, 'length', { value: 7 }); const g = f.bind(null, 1); [n, f.name, g.name, g.length, delete f.name, f.name, f.hasOwnProperty('name')]"##,
            r##"f,y,bound y,6,true,,false"##,
        ),
        (
            r##"function f() {} const before = new f; f.prototype = { v: 1 }; const after = new f; [before instanceof f, after instanceof f, after.v, before.constructor === f, after.constructor === Object]"##,
            r##"false,true,1,true,true"##,
        ),
        (
            r##"function f() {} f.prototype = 5; const o = new f; [Object.getPrototypeOf(o) === Object.prototype, t(() => o instanceof f)]"##,
            r##"true,TypeError"##,
        ),
        (
            r##"const make = () => { class A { static name = 'own' } return A }; [make().name, (class { static name() {} }).name.length, (() => {}).name, ({ f: () => {} }).f.name, ({ get g() { return 1 } }, Object.getOwnPropertyDescriptor({ get g() { return 1 } }, 'g').get.name)]"##,
            r##"own,0,,f,get g"##,
        ),
        (
            r##"function f() { return new.target === undefined } [f(), Reflect.construct(function () { this.t = new.target }, [], Array).t === Array, t(() => new (() => {})), t(() => new ({ m() {} }).m), t(() => new (async () => {}))]"##,
            r##"true,true,TypeError,TypeError,TypeError"##,
        ),
        (
            r##"class A {} [t(() => A()), t(() => { 'use strict'; A.prototype = 1 }), Object.getOwnPropertyDescriptor(A, 'prototype').writable, Object.keys(A).length]"##,
            r##"TypeError,TypeError,false,0"##,
        ),
        (
            r##"function f() {} f.toString = () => 'mine'; [String(f), f + '', Function.prototype.toString.call(f)]"##,
            r##"mine,mine,function f() {}"##,
        ),
    ]);
}

#[test]
fn species_and_subclasses() {
    check(&[
        (
            r##"class L extends Array { sum() { return this.reduce((a, b) => a + b, 0) } } const l = L.from([1, 2, 3]); [l.map((x) => x * 2).sum(), l.filter((x) => x > 1) instanceof L, l.slice(1).sum(), l.concat([4]).sum(), l.splice(0, 1) instanceof L, l.length, l.flat() instanceof L, l.toSorted() instanceof L, new L(3).length]"##,
            r##"12,true,5,10,true,2,true,false,3"##,
        ),
        (
            r##"class L extends Array { static get [Symbol.species]() { return Array } } const l = new L(1, 2); [l.map((x) => x) instanceof L, l.filter(Boolean).constructor === Array, L.of(7) instanceof L]"##,
            r##"false,true,true"##,
        ),
        (
            r##"class D extends Date { get day() { return this.getUTCDate() } } const d = new D(86400000); [d.day, d instanceof Date, typeof (d + ''), +d, JSON.stringify({ d }), Object.prototype.toString.call(d)]"##,
            r##"2,true,string,86400000,{"d":"1970-01-02T00:00:00.000Z"},[object Date]"##,
        ),
        (
            r##"class R extends RegExp { exec(s) { const m = super.exec(s); if (m) m[0] = m[0].toUpperCase(); return m } } const r = new R('b', 'g'); ['abcb'.replace(r, '[$&]'), 'abc'.match(r).join(), r.test('b'), r.flags, r instanceof R, 'abc'.split(new R('b')).join()]"##,
            r##"a[B]c[B],B,true,g,true,a,c"##,
        ),
        (
            r##"class M extends Map { get(k) { return super.get(k) ?? 'none' } } const m = new M([[1, 2]]); [m.get(1), m.get(3), m.size, m instanceof Map, [...m].join()]"##,
            r##"2,none,1,true,1,2"##,
        ),
        (
            r##"class P extends Promise {} const p = P.resolve(1); [p.then(() => {}) instanceof P, p.catch(() => {}) instanceof P, P.all([]) instanceof P, Promise.resolve(p) === p, P.resolve(p) === p]"##,
            r##"true,true,true,false,true"##,
        ),
        (
            r##"class S extends String { twice() { return this + this } } const s = new S('ab'); [s.twice(), s.length, s[1], s.toUpperCase(), typeof s, s == 'ab']"##,
            r##"abab,2,b,AB,object,true"##,
        ),
        (
            r##"class E extends Error { constructor(m) { super(m); this.name = 'E' } } const e = new E('m'); [String(e), e instanceof E, e.message, Object.keys(e).join(), e.stack.split('\n')[0].includes('m')]"##,
            r##"E: m,true,m,name,true"##,
        ),
    ]);
}

#[test]
fn conversions_and_symbols() {
    check(&[
        (
            r##"const log = [], o = { valueOf() { log.push('v'); return {} }, toString() { log.push('s'); return '7' } }; [o * 1, o + '', String(o), [1, 2][o - 6], log.join('')]"##,
            r##"7,7,7,2,vsvssvs"##,
        ),
        (
            r##"const log = [], o = { [Symbol.toPrimitive](h) { log.push(h); return 1 } }; o + 1; o * 1; String(o); o == 1; o < 2; ({})[o]; new Date(o); [log.join()]"##,
            r##"default,number,string,default,number,string,default"##,
        ),
        (
            r##"const d = new Date(0); [typeof (d + 1), typeof (d - 1), d == d.toString(), t(() => ({ [Symbol.toPrimitive]: 1 }) + ''), t(() => ({ [Symbol.toPrimitive]: () => ({}) }) + ''), ({ [Symbol.toPrimitive]: null, valueOf: () => 3 }) + 1]"##,
            r##"string,number,true,TypeError,TypeError,4"##,
        ),
        (
            r##"class Even { static [Symbol.hasInstance](n) { return n % 2 === 0 } } [2 instanceof Even, 1 instanceof Even, t(() => 1 instanceof {}), t(() => 1 instanceof 1)]"##,
            r##"true,false,TypeError,TypeError"##,
        ),
        (
            r##"class T { get [Symbol.toStringTag]() { return 'Tag' } } [String(new T), Object.prototype.toString.call(Object.assign([], { [Symbol.toStringTag]: 'X' })), Object.prototype.toString.call(null), Object.prototype.toString.call(function () {})]"##,
            r##"[object Tag],[object X],[object Null],[object Function]"##,
        ),
        (
            r##"const o = { length: 2, 0: 'a', 1: 'b', [Symbol.isConcatSpreadable]: true }; [[].concat(o).join(), [].concat(Object.assign([1, 2], { [Symbol.isConcatSpreadable]: false })).length]"##,
            r##"a,b,1"##,
        ),
        (
            r##"const m = { [Symbol.match]: () => 'm', [Symbol.replace]: (s, r) => s + r, [Symbol.split]: () => 's', [Symbol.search]: () => 9 }; ['x'.match(m), 'x'.replace(m, 'r'), 'x'.split(m), 'x'.search(m), t(() => 'x'.startsWith({ [Symbol.match]: true })), '/a/'.includes(Object.assign(/a/, { [Symbol.match]: false }))]"##,
            r##"m,xr,s,9,TypeError,true"##,
        ),
        (
            r##"const a = [1, 2], o = { get a() { return 1 }, set a(v) { a.push(v) } }; const c = Object.assign({}, o); o.a = 5; [c.a, Object.getOwnPropertyDescriptor(c, 'a').writable, a.join(), ({ ...o }).a, structured(o)]; function structured(x) { return JSON.stringify(x) }"##,
            r##"1,true,1,2,5,1,{"a":1}"##,
        ),
    ]);
}

/// No specification says what `stack` holds or what `captureStackTrace` does. Those values are
/// what V8 returns, and so is the last one of `class E` above.
#[test]
fn errors() {
    check(&[
        (
            r##"const c = new TypeError('in'), e = new Error('out', { cause: c }); [e.cause === c, 'cause' in new Error('x'), 'cause' in new Error('x', { cause: undefined }), 'cause' in new Error('x', 5), Object.getOwnPropertyDescriptor(e, 'cause').enumerable, new AggregateError([1], 'm', { cause: 2 }).cause]"##,
            r##"true,false,true,false,false,2"##,
        ),
        (
            r##"const o = { name: 'N', message: 'M' }; Error.captureStackTrace(o); [o.stack.split('\n')[0], Object.keys(o).join(), typeof o.stack]"##,
            r##"N: M,name,message,string"##,
        ),
        (
            r##"function Mine(m) { this.message = m; Error.captureStackTrace(this, Mine) } Mine.prototype = Object.create(Error.prototype, { name: { value: 'Mine' } }); const e = new Mine('m'); [e.stack.split('\n')[0], /at (new )?Mine/.test(e.stack), String(e), e instanceof Error]"##,
            r##"Mine: m,false,Mine: m,true"##,
        ),
        (
            r##"const e = new Error('a'); e.message = 'b'; e.name = 'N'; [String(e), new Error(undefined).hasOwnProperty('message'), new Error(null).message, new Error('').hasOwnProperty('message'), Error('x') instanceof Error, Error.prototype.message === '', String(Object.assign(new Error, { name: undefined }))]"##,
            r##"N: b,false,null,true,true,true,Error"##,
        ),
        (
            r##"try { null.x } catch (e) { r = [e instanceof TypeError, e.constructor === TypeError] } try { undefinedName } catch (e) { r.push(e.name) } try { [].length = -1 } catch (e) { r.push(e.name) } try { 'x'.repeat(-1) } catch (e) { r.push(e.name) } try { decodeURIComponent('%') } catch (e) { r.push(e.name) } var r; r"##,
            r##"true,true,ReferenceError,RangeError,RangeError,URIError"##,
        ),
    ]);
}
