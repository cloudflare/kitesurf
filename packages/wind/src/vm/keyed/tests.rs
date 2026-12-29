
#[test]
fn symbol_reads_cover_shapes_dicts_arrays_strings_accessors_and_exotics() {
    let source = r#"
        const s1 = Symbol("s1"), s2 = Symbol("s2"), sMiss = Symbol("miss");
        const sGet = Symbol("get"), sMeth = Symbol("meth");
        const proto = { [s2]: "p", [sMeth]() { return this.x; } };
        Object.defineProperty(proto, sGet, {
            get() { return this.x * 10; },
            configurable: true,
        });
        const o = Object.assign(Object.create(proto), { x: 3, [s1]: "own" });
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            [s1]: "wide",
        };
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict[s1] = "dict";
        Object.defineProperty(dict, sGet, { get() { return 99; }, configurable: true });
        const arr = [1, 2, 3];
        const arrOwn = [1, 2];
        arrOwn[s1] = "arr";
        const nul = Object.create(null);
        nul[s1] = "nul";
        const ownGet = { x: 5 };
        Object.defineProperty(ownGet, sGet, {
            get() { return this.x + 1; },
            configurable: true,
        });
        const log = [];
        const px = new Proxy({ [s1]: "px" }, {
            get(t, k) { log.push(String(k)); return t[k]; },
        });
        globalThis[s1] = "glob";
        class Secret { #a = 42; [s1] = "pub"; getA() { return this.#a; } }
        const sec = new Secret();
        const out = [];
        for (let i = 0; i < 3; i++) {
            out.length = 0;
            out.push(
                o[s1], o[s2], String(o[sMiss]), o[sGet], o[sMeth](),
                wide[s1], dict[s1], dict[sGet], String(dict[sMiss]),
                typeof arr[Symbol.iterator], String(arr[sMiss]), arrOwn[s1],
                nul[s1], String(nul[sMiss]), ownGet[sGet],
                px[s1], globalThis[s1],
                typeof "abc"[Symbol.iterator], String("abc"[sMiss]),
                sec[s1], sec.getA(), Object.getOwnPropertySymbols(sec).length,
            );
        }
        delete globalThis[s1];
        out.join("|") + "||" + log.join(",")
    "#;
    assert_eq!(
        eval(source),
        "own|p|undefined|30|3|wide|dict|99|undefined|function|undefined|arr|nul|undefined|6|\
         px|glob|function|undefined|pub|42|1||Symbol(s1),Symbol(s1),Symbol(s1)"
    );
}

#[test]
fn symbol_reads_invalidate_on_prototype_and_string_proto_mutations() {
    let source = r#"
        const s = Symbol("dyn");
        const proto = { [s]: 1 };
        const o = Object.assign(Object.create(proto), { x: 4 });
        const r1 = o[s];
        const r2 = o[s];
        proto[s] = 2;
        const r3 = o[s];
        delete proto[s];
        const r4 = String(o[s]);
        Object.defineProperty(proto, s, {
            get() { return this.x * 5; },
            configurable: true,
        });
        const r5 = o[s];
        const log = [];
        const pxProto = new Proxy({ [s]: 77 }, {
            get(t, k, r) { log.push(String(k) + ":" + (r === o)); return t[k]; },
        });
        Object.setPrototypeOf(o, pxProto);
        const r6 = o[s];
        String.prototype[s] = "str";
        const r7 = "hi"[s];
        Object.defineProperty(String.prototype, s, {
            get() { return "g:" + this; },
            configurable: true,
        });
        const r8 = "hi"[s];
        delete String.prototype[s];
        const r9 = String("hi"[s]);
        [r1, r2, r3, r4, r5, r6, log.join(","), r7, r8, r9].join("|")
    "#;
    assert_eq!(
        eval(source),
        "1|1|2|undefined|20|77|Symbol(dyn):true|str|g:hi|undefined"
    );
}

#[test]
fn symbol_writes_cover_shapes_overflow_dicts_adds_and_bailouts() {
    let source = r#"
        const s1 = Symbol("s1"), s2 = Symbol("s2"), sSet = Symbol("set");
        const sRo = Symbol("ro"), sNew = Symbol("new");
        const proto = { [s1]: 1 };
        let pSetVal = 0;
        Object.defineProperty(proto, sSet, {
            set(v) { pSetVal = v + this.x; },
            configurable: true,
        });
        Object.defineProperty(proto, sRo, { value: 5, writable: false, configurable: true });
        const o = Object.assign(Object.create(proto), { x: 10, [s1]: 2 });
        for (let i = 0; i < 4; i++) o[s1] = i;
        const c = Object.assign(Object.create(proto), { x: 10 });
        const cBefore = c[s1];
        proto[s1] = 99;
        const cAfter = c[s1];
        c[sSet] = 7;
        let roErr = "";
        try { (function() { "use strict"; c[sRo] = 8; })(); } catch (e) { roErr = e.name; }
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            [s1]: 1,
        };
        wide[s1] = "w2";
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict[s1] = "d1";
        dict[s1] = "d2";
        dict[s2] = "dnew";
        const fresh = { b: 1 };
        fresh[s2] = 20;
        fresh.a = 2;
        fresh[s1] = 10;
        const keyOrder = Reflect.ownKeys(fresh).map(String).join(",");
        const ownRo = {};
        Object.defineProperty(ownRo, sRo, { value: 3, writable: false });
        let ownRoErr = "";
        try {
            (function() { "use strict"; ownRo[sRo] = 4; })();
        } catch (e) { ownRoErr = e.name; }
        let ownSetVal = 0;
        const ownSet = {};
        Object.defineProperty(ownSet, sSet, { set(v) { ownSetVal = v; } });
        ownSet[sSet] = 44;
        const sealed = Object.preventExtensions({});
        let extErr = "";
        try {
            (function() { "use strict"; sealed[sNew] = 1; })();
        } catch (e) { extErr = e.name; }
        const log = [];
        const px = new Proxy({}, {
            set(t, k, v) { log.push(String(k) + "=" + v); t[k] = v; return true; },
        });
        px[s1] = 55;
        globalThis[s1] = 123;
        const gVal = globalThis[s1];
        delete globalThis[s1];
        [
            o[s1], cBefore, cAfter, pSetVal, roErr, wide[s1], dict[s1], dict[s2],
            keyOrder, ownRo[sRo], ownRoErr, ownSetVal, extErr, px[s1], log.join(","), gVal,
        ].join("|")
    "#;
    assert_eq!(
        eval(source),
        "3|1|99|17|TypeError|w2|d2|dnew|b,a,Symbol(s2),Symbol(s1)|3|TypeError|44|TypeError|\
         55|Symbol(s1)=55|123"
    );
}

#[test]
fn symbol_in_operator_covers_own_proto_undefined_getters_and_exotics() {
    let source = r#"
        const s1 = Symbol("s1"), s2 = Symbol("s2"), sUndef = Symbol("undef");
        const sMiss = Symbol("miss"), sGet = Symbol("get"), sDyn = Symbol("dyn");
        let getCalls = 0;
        const proto = { [s2]: 42, [sUndef]: undefined };
        Object.defineProperty(proto, sGet, {
            get() { getCalls++; return 1; },
            configurable: true,
        });
        const o = Object.assign(Object.create(proto), { [s1]: 1 });
        const wide = {
            a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10, k: 11, l: 12,
            [s1]: 1,
        };
        const dict = {};
        for (let i = 0; i < 80; i++) dict["k" + i] = i;
        dict[s1] = 1;
        const arr = [1, 2];
        arr[s1] = 1;
        const nul = Object.create(null);
        nul[s1] = 1;
        const ownGet = {};
        Object.defineProperty(ownGet, sGet, { get() { getCalls++; return 2; } });
        const out = [];
        for (let i = 0; i < 3; i++) {
            out.length = 0;
            out.push(
                s1 in o, s2 in o, sUndef in o, sMiss in o, sGet in o, sGet in ownGet,
                s1 in wide, s1 in dict, sMiss in dict, s1 in arr, Symbol.iterator in arr,
                s1 in nul, sMiss in nul, sDyn in o,
            );
        }
        proto[sDyn] = 1;
        const d1 = sDyn in o;
        proto[sDyn] = undefined;
        const d2 = sDyn in o;
        delete proto[sDyn];
        const d3 = sDyn in o;
        const log = [];
        const px = new Proxy({ [s1]: 1 }, {
            has(t, k) { log.push("t:" + String(k)); return k in t; },
        });
        const pxHit = s1 in px;
        const pxProto = new Proxy({ [sDyn]: 1 }, {
            has(t, k) { log.push("p:" + String(k)); return k in t; },
        });
        Object.setPrototypeOf(o, pxProto);
        const pxProtoHit = sDyn in o;
        const errs = [];
        for (const bad of [42, null, "str"]) {
            try { s1 in bad; errs.push("no"); } catch (e) { errs.push(e.name); }
        }
        out.join(",") + "|" + [
            d1, d2, d3, getCalls, pxHit, pxProtoHit, log.join(","), errs.join(","),
        ].join("|")
    "#;
    assert_eq!(
        eval(source),
        "true,true,true,false,true,true,true,true,false,true,true,true,false,false|\
         true|true|false|0|true|true|t:Symbol(s1),p:Symbol(dyn)|TypeError,TypeError,TypeError"
    );
}
