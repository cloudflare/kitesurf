#[test]
fn stored_characters_reserve_the_dict_exactly() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var s = new String('a'.repeat(100000)); Object.keys(s);")
        .expect("keys");
    let value = engine.eval_value("s").expect("s");
    let id = value.as_object().expect("object");
    let header = engine.realm().vm.heap.header(id);
    let dict = engine
        .realm()
        .vm
        .heap
        .dicts
        .get_raw(header.aux)
        .expect("dict");
    let bytes = crate::heap::BufferBytes::buffer_bytes(dict);
    let expected = crate::shape::DictObject::bytes_for_indexed_capacity(100001);
    assert!(bytes <= expected + 4096, "dict bytes {bytes} > {expected}");
}


/// The expected values are the ones V8 gives.
#[test]
fn writes_refuse_characters_and_keep_other_indices() {
    check(&[
        (
            "s[4] = 4; return [s[4], s['4'], 4 in s, Reflect.get(s, '4'), Object.keys(s)].join('|')",
            "4|4|true|4|0,1,4",
        ),
        (
            "const p = new Proxy(new Proxy(s, {}), {}); return [Reflect.defineProperty(p, '4', { value: 4 }), s[4], p[4], Reflect.defineProperty(p, '0', { value: 'x' }), Reflect.defineProperty(p, '0', { value: 'a' })].join()",
            "true,4,4,false,true",
        ),
        (
            "Object.defineProperty(s, 'x', { value: 1 }); s[5] = 'q'; const k = ['', 5].join(''); return [s[k], s[k + '1'], s.x].join()",
            "q,,1",
        ),
        (
            "String.prototype[7] = 'proto'; try { return [s[7], s['7'], s[1]].join() } finally { delete String.prototype[7] }",
            "proto,proto,b",
        ),
        (
            "s[7] = 'own'; String.prototype[7] = 'proto'; try { return [s[7], s['7']].join() } finally { delete String.prototype[7] }",
            "own,own",
        ),
        (
            "try { return Array.prototype.fill.call(s, 2) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.fill.call(s, 2, 2) } catch (e) { return e.name }",
            "ab",
        ),
        (
            "try { return Array.prototype.reverse.call(s) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.sort.call(s) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.copyWithin.call(s, 0, 1) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.pop.call(s) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.shift.call(s) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.unshift.call(s, 1) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.push.call(s, 1) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.splice.call(s, 0, 1) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return Array.prototype.splice.call(s, 2, 0) } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return (() => { 'use strict'; s[0] = 'z'; return s[0] })() } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return (() => { 'use strict'; delete s[0]; return s[0] })() } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "try { return (() => { 'use strict'; delete s[9]; return 'ok' })() } catch (e) { return e.name }",
            "ok",
        ),
        (
            "const f = Object.freeze(s); return [Object.isFrozen(f), Object.isSealed(f), f[0], Reflect.set(f, 0, 'z'), Reflect.set(f, 5, 'z'), f[5]].join()",
            "true,true,a,false,false,",
        ),
        (
            "s[3] = 'd'; Object.freeze(s); return [Object.isFrozen(s), s[3], Reflect.set(s, 3, 'z'), s[3], Object.keys(s)].join()",
            "true,d,false,d,0,1,3",
        ),
        (
            "try { return Array.prototype.map.call(s, (c) => c + c).join() } catch (e) { return e.name }",
            "aa,bb",
        ),
        (
            "try { return Array.prototype.toSpliced.call(s, 0, 1, 'z').join() } catch (e) { return e.name }",
            "z,b",
        ),
        (
            "try { return Array.prototype.with.call(s, 0, 'z').join() } catch (e) { return e.name }",
            "z,b",
        ),
        (
            "try { return Array.prototype.concat.call(s, 1).length } catch (e) { return e.name }",
            "2",
        ),
        (
            "try { return Array.prototype.flat.call(s).join() } catch (e) { return e.name }",
            "a,b",
        ),
        (
            "try { return Array.from(s).fill(1).join() } catch (e) { return e.name }",
            "1,1",
        ),
    ]);
}
