// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use super::{run, slow_paths};
use crate::compiler::bytecode::IcKind;
use crate::counters::{Event, total};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn chunk_has_kind(vm: &Vm, name: &str, kind: IcKind) -> bool {
    let Some(atom) = vm.atoms.find(name) else {
        return false;
    };
    let Some(value) = vm.global_binding(atom).map(|binding| binding.value) else {
        return false;
    };
    let Some(id) = value.as_object() else {
        return false;
    };
    let Some((_, chunk, _)) = crate::vm::call::closure_parts(vm, id) else {
        return false;
    };
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| body.ics.iter().any(|cache| cache.kind() == kind))
}

const MAKERS: &str = r#"
    const makers = [
        () => ({}),
        () => ({ a: 1 }),
        () => ({ b: 1, c: 2 }),
        () => ({ d: 1, e: 2, f: 3 }),
        () => {
            const o = {};
            for (let i = 0; i < 11; i++) o['p' + i] = i;
            return o;
        },
        () => {
            const o = {};
            for (let i = 0; i < 12; i++) o['q' + i] = i;
            return o;
        },
        () => Object.create(null),
        () => Object.create(Object.create({ z: 1 })),
        () => ({ ...{ a: 1 } }),
        () => Object.assign({}, { a: 1 }),
        () => ({ g: 1 }),
        () => ({ h: 1, i: 2 }),
    ];
"#;

fn warm_add_sites() -> String {
    format!(
        "{MAKERS}
         function addLoc(o, v) {{ o.loc = v; }}
         function addLocStrict(o, v) {{ 'use strict'; o.loc = v; }}
         for (let r = 0; r < 3; r++) {{
             for (let i = 0; i < makers.length; i++) {{
                 addLoc(makers[i](), r * 100 + i);
                 addLocStrict(makers[i](), r * 100 + i);
             }}
         }}"
    )
}

#[test]
fn megamorphic_additions_stay_fast_for_inline_overflow_null_and_mixed_capacities() {
    let mut engine = Engine::new().expect("engine");
    let setup = format!(
        "{MAKERS}
         function addLoc(o, v) {{ o.loc = v; }}
         for (let r = 0; r < 3; r++) {{
             for (let i = 0; i < makers.length; i++) addLoc(makers[i](), r * 100 + i);
         }}
         function checkLoc() {{
             const bad = [];
             for (let i = 0; i < makers.length; i++) {{
                 const o = makers[i]();
                 addLoc(o, 40 + i);
                 const d = Object.getOwnPropertyDescriptor(o, 'loc');
                 const keys = Object.keys(o);
                 if (o.loc !== 40 + i) bad.push('value' + i);
                 if (!Object.hasOwn(o, 'loc')) bad.push('own' + i);
                 if (keys[keys.length - 1] !== 'loc') bad.push('keys' + i);
                 if (keys.filter((k) => k === 'loc').length !== 1) bad.push('dup' + i);
                 if (!d.writable || !d.enumerable || !d.configurable) bad.push('desc' + i);
             }}
             const empty = makers[0]();
             addLoc(empty, 1);
             if (Object.keys(empty).join() !== 'loc') bad.push('emptykeys');
             const one = makers[1]();
             addLoc(one, 2);
             if (Object.keys(one).join() !== 'a,loc') bad.push('onekeys');
             return bad.join(';');
         }}"
    );
    run(&mut engine, &setup);
    if !cfg!(feature = "gc_zeal") {
        assert!(chunk_has_kind(
            &engine.realm().vm,
            "addLoc",
            IcKind::Megamorphic
        ));
        let paths = slow_paths(
            &mut engine,
            "0",
            "for (let i = 0; i < makers.length; i++) addLoc(makers[i](), i)",
        );
        assert_eq!(paths.writes, 0);
    }
    assert_eq!(run(&mut engine, "checkLoc()"), "");
}

#[test]
fn megamorphic_additions_respect_shape_changes_frozen_and_proto_mutations() {
    let mut engine = Engine::new().expect("engine");
    let setup = warm_add_sites();
    run(&mut engine, &setup);
    if !cfg!(feature = "gc_zeal") {
        assert!(chunk_has_kind(
            &engine.realm().vm,
            "addLoc",
            IcKind::Megamorphic
        ));
        assert!(chunk_has_kind(
            &engine.realm().vm,
            "addLocStrict",
            IcKind::Megamorphic
        ));
    }
    let checks = r#"
        const out = [];
        {
            const o = {};
            addLoc(o, 1);
            delete o.loc;
            addLoc(o, 2);
            out.push('a1=' + o.loc);
            Object.defineProperty(o, 'loc', {
                value: 3, writable: false, enumerable: true, configurable: true,
            });
            addLoc(o, 4);
            out.push('a2=' + o.loc);
            let strictName = 'ok';
            try { addLocStrict(o, 5); } catch (e) { strictName = e.name; }
            out.push('a3=' + strictName);
            let seen = 0;
            Object.defineProperty(o, 'loc', {
                get() { return 9; }, set(v) { seen = v; },
                enumerable: true, configurable: true,
            });
            addLoc(o, 6);
            out.push('a4=' + seen + ':' + o.loc);
        }
        for (const [name, apply] of [
            ['freeze', Object.freeze],
            ['seal', Object.seal],
            ['prevent', Object.preventExtensions],
        ]) {
            for (const [shape, make] of [
                ['empty', () => ({})],
                ['dynamic', () => ({ a: 1 })],
            ]) {
                const o = apply(make());
                addLoc(o, 10);
                let strictName = 'ok';
                try { addLocStrict(o, 11); } catch (e) { strictName = e.name; }
                out.push(name + '-' + shape + '=' + Object.hasOwn(o, 'loc') +
                    ':' + String(o.loc) + ':' + strictName);
            }
        }
        {
            let log = 0;
            const proto = {};
            addLoc(Object.create(proto), 0);
            Object.defineProperty(proto, 'loc', {
                set(v) { log += v; }, configurable: true,
            });
            const child = Object.create(proto);
            addLoc(child, 2);
            out.push('c=' + log + ':' + Object.hasOwn(child, 'loc'));
        }
        {
            const proto = {};
            addLoc(Object.create(proto), 0);
            Object.defineProperty(proto, 'loc', {
                value: 7, writable: false, enumerable: true, configurable: true,
            });
            const child = Object.create(proto);
            addLoc(child, 2);
            let strictName = 'ok';
            try { addLocStrict(child, 3); } catch (e) { strictName = e.name; }
            out.push('d=' + Object.hasOwn(child, 'loc') + ':' + child.loc + ':' +
                strictName);
        }
        {
            const proto = { loc: 7 };
            addLoc(Object.create(proto), 0);
            Object.freeze(proto);
            const child = Object.create(proto);
            addLoc(child, 8);
            let strictName = 'ok';
            try { addLocStrict(child, 9); } catch (e) { strictName = e.name; }
            out.push('e=' + Object.hasOwn(child, 'loc') + ':' + child.loc + ':' +
                strictName);
        }
        {
            let log = 0;
            const proto = {};
            addLoc(Object.create(proto), 0);
            Object.setPrototypeOf(proto, { set loc(v) { log += v; } });
            const child = Object.create(proto);
            addLoc(child, 4);
            out.push('f=' + log + ':' + Object.hasOwn(child, 'loc'));
        }
        {
            let log = 0;
            const base = { set loc(v) { log += v; } };
            const mid = Object.create(base);
            Object.defineProperty(mid, 'loc', {
                value: 0, writable: true, enumerable: true, configurable: true,
            });
            addLoc(Object.create(mid), 1);
            delete mid.loc;
            const child = Object.create(mid);
            addLoc(child, 3);
            out.push('g=' + log + ':' + Object.hasOwn(child, 'loc'));
        }
        {
            let setterLog = 0;
            let results = [];
            try {
                Object.defineProperty(Object.prototype, 'loc', {
                    set(v) { setterLog += v; }, configurable: true,
                });
                const child = {};
                addLoc(child, 11);
                results.push('h1=' + setterLog + ':' + Object.hasOwn(child, 'loc'));
                Object.defineProperty(Object.prototype, 'loc', {
                    value: 5, writable: false, enumerable: true, configurable: true,
                });
                const roChild = {};
                addLoc(roChild, 12);
                let strictName = 'ok';
                try { addLocStrict(roChild, 13); } catch (e) { strictName = e.name; }
                results.push('h2=' + Object.hasOwn(roChild, 'loc') + ':' +
                    roChild.loc + ':' + strictName);
            } finally {
                delete Object.prototype.loc;
            }
            out.push(...results);
        }
        out.join('|');
    "#;
    let expected = "a1=2|a2=3|a3=TypeError|a4=6:9|\
        freeze-empty=false:undefined:TypeError|\
        freeze-dynamic=false:undefined:TypeError|\
        seal-empty=false:undefined:TypeError|\
        seal-dynamic=false:undefined:TypeError|\
        prevent-empty=false:undefined:TypeError|\
        prevent-dynamic=false:undefined:TypeError|\
        c=2:false|d=false:7:TypeError|e=false:7:TypeError|\
        f=4:false|g=3:false|h1=11:false|h2=false:5:TypeError";
    assert_eq!(run(&mut engine, checks), expected);
}

#[test]
fn megamorphic_proto_and_exotic_receivers_keep_slow_semantics() {
    let mut engine = Engine::new().expect("engine");
    let setup = format!(
        "{MAKERS}
         function setProto(o, v) {{ o.__proto__ = v; }}
         function addLoc(o, v) {{ o.loc = v; }}
         function addLocStrict(o, v) {{ 'use strict'; o.loc = v; }}
         for (let r = 0; r < 3; r++) {{
             for (let i = 0; i < makers.length; i++) {{
                 setProto(makers[i](), {{ tag: r * 10 + i }});
                 addLoc(makers[i](), r * 100 + i);
                 addLocStrict(makers[i](), r * 100 + i);
             }}
         }}"
    );
    run(&mut engine, &setup);
    if !cfg!(feature = "gc_zeal") {
        for name in ["setProto", "addLoc", "addLocStrict"] {
            assert!(chunk_has_kind(
                &engine.realm().vm,
                name,
                IcKind::Megamorphic
            ));
        }
    }
    let checks = r#"
        const out = [];
        {
            const custom = { tag: 99 };
            const o = {};
            setProto(o, custom);
            out.push('proto=' + (Object.getPrototypeOf(o) === custom) + ':' +
                Object.hasOwn(o, '__proto__'));
        }
        {
            const d = {};
            for (let i = 0; i < 25; i++) d['k' + i] = i;
            delete d.k0;
            addLoc(d, 5);
            out.push('dict=' + d.loc + ':' + Object.hasOwn(d, 'loc'));
        }
        {
            let traps = 0;
            const target = {};
            const proxy = new Proxy(target, {
                set(t, k, v) { traps++; t[k] = v; return true; },
            });
            addLoc(proxy, 10);
            const protoTarget = {};
            const proxyProto = new Proxy(protoTarget, {
                set(t, k, v) { traps++; t[k] = v; return true; },
            });
            const child = Object.create(proxyProto);
            addLoc(child, 20);
            out.push('proxy=' + traps + ':' + target.loc + ':' +
                protoTarget.loc + ':' + Object.hasOwn(child, 'loc'));
        }
        {
            const u = new Uint8Array(2);
            addLoc(u, 30);
            out.push('typed=' + u.loc + ':' + u.length + ':' +
                Object.hasOwn(u, 'loc'));
        }
        {
            let sloppy = 'ok';
            try { addLoc('abc', 1); } catch (e) { sloppy = e.name; }
            let strict = 'ok';
            try { addLocStrict('abc', 1); } catch (e) { strict = e.name; }
            out.push('string=' + sloppy + ':' + strict);
        }
        {
            const s = new String('abc');
            addLoc(s, 40);
            out.push('boxed=' + s.loc + ':' + s.length + ':' +
                Object.hasOwn(s, 'loc'));
        }
        {
            const a = [1, 2];
            addLoc(a, 50);
            out.push('array=' + a.loc + ':' + a.length + ':' +
                Object.hasOwn(a, 'loc'));
        }
        {
            function mapped(a, b) {
                addLoc(arguments, 60);
                arguments[0] = 9;
                return [arguments.length, arguments.loc, a].join(',');
            }
            function unmapped(a, b) {
                'use strict';
                addLoc(arguments, 70);
                arguments[0] = 9;
                return [arguments.length, arguments.loc, a].join(',');
            }
            out.push('args=' + mapped(1, 2) + ':' + unmapped(1, 2));
        }
        {
            addLoc(globalThis, 77);
            out.push('global=' + loc + ':' + Object.hasOwn(globalThis, 'loc'));
        }
        {
            const proto = { loc: 1 };
            const child = Object.create(proto);
            const observed = child.loc;
            addLoc(proto, 88);
            out.push('protoobj=' + observed + ':' + proto.loc + ':' + child.loc);
        }
        out.join('|');
    "#;
    let expected = "proto=true:false|dict=5:true|proxy=2:10:20:false|\
        typed=30:2:true|string=ok:TypeError|boxed=40:3:true|\
        array=50:2:true|args=2,60,9:2,70,1|global=77:true|\
        protoobj=1:88:88";
    assert_eq!(run(&mut engine, checks), expected);
}

#[test]
fn megamorphic_additions_survive_gc_write_barriers_and_churn() {
    let mut engine = Engine::new().expect("engine");
    let setup = format!(
        "{MAKERS}
         function addLoc(o, v) {{ o.loc = v; }}
         for (let r = 0; r < 3; r++) {{
             for (let i = 0; i < makers.length; i++) addLoc(makers[i](), r * 100 + i);
         }}
         const parents = [makers[0](), makers[1](), makers[4](), makers[5]()];"
    );
    run(&mut engine, &setup);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    run(
        &mut engine,
        r#"
        const dyn = (n) => 's' + n;
        const obj = (i) => ({ tag: i, text: 's' + i });
        addLoc(parents[0], obj(10));
        addLoc(parents[1], dyn(11));
        addLoc(parents[2], obj(12));
        addLoc(parents[3], dyn(13));
        for (let i = 0; i < 2000; i++) {
            const x = { i, s: 't' + i };
            if (i % 7 === 0) x.extra = [i];
        }
        "#,
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let checked = run(
        &mut engine,
        "[parents[0].loc.tag, parents[0].loc.text, parents[1].loc, \
         parents[2].loc.tag, parents[2].loc.text, parents[3].loc].join('|')",
    );
    assert_eq!(checked, "10|s10|s11|12|s12|s13");
    let before = total(Event::WriteMiss);
    let result = run(
        &mut engine,
        r#"
        let ok = true;
        for (let i = 0; i < makers.length; i++) {
            const o = makers[i]();
            addLoc(o, 500 + i);
            if (o.loc !== 500 + i || !Object.hasOwn(o, 'loc')) ok = false;
        }
        ok
        "#,
    );
    assert_eq!(result, "true");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::WriteMiss), before);
    }
}
