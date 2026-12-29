#[test]
fn spread_wide_plain_source_and_accessor_slow_path() {
    let out = run(r#"(() => {
        const src = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6 }, copy = { ...src }, over = { ...src, b: 20, g: 7 };
        let seen = 0; const acc = { a: 1, get b() { seen++; return 2; }, c: 3, d: 4, e: 5, f: 6 }, fallback = { ...acc };
        return [copy.a + copy.f, over.b + over.g + over.c, fallback.b, seen].join(',');
    })()"#);
    assert_eq!(out, "7,30,2,1");
}
#[test]
fn object_rest_plain_excluding_and_elements_slow_path() {
    let out = run(r#"(() => {
        const user = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1] };
        const { id, role = 'guest', ...rest } = user, src = { a: 1, get b() { return 2; }, c: 3 }, { a, ...acc } = src;
        const withSym = { a: 1, [Symbol.for('s')]: 5, b: 2 }, { a: a2, ...symRest } = withSym, idx = { b: 2, 0: 1 }, { ...all } = idx;
        return [Object.keys(rest).join(':'), rest.role, rest.tags[0], a + acc.b + acc.c, symRest[Symbol.for('s')] + symRest.b, Object.keys(all).join(':')].join(',');
    })()"#);
    assert_eq!(out, "name:email:age:admin:tags,,1,6,7,0:b");
}
#[test]
fn from_entries_dense_pairs_and_general_slow_paths() {
    let out = run(r#"(() => {
        const obj = Object.fromEntries([['a', 1], ['b', 2], ['a', 3]]), sym = Symbol('s');
        const mixed = Object.fromEntries([[sym, 4], ['0', 5]]), general = Object.fromEntries([{ 0: 'x', 1: 1, get 2() { return 2; } }, ['y', 2]]);
        let err = ''; try { Object.fromEntries([['k', 1], 'no']); } catch (e) { err = e.name; }
        return [Object.keys(obj).join(':'), obj.a, mixed[sym] + mixed[0], general.x + general.y, err, Object.keys(Object.fromEntries([])).length].join(',');
    })()"#);
    assert_eq!(out, "a:b,3,9,3,TypeError,0");
}
#[test]
fn assign_plain_slots_and_proto_setter_slow_path() {
    let out = run(r#"(() => {
        const defaults = { color: 'red', size: 10, visible: true }, user = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1, 2] };
        const merged = Object.assign({}, defaults, user), overlap = Object.assign({}, { a: 1, b: 2 }, { b: 20, c: 3, d: 4, e: 5, f: 6 });
        let setter = 0, getter = 0; Object.defineProperty(Object.prototype, 'z', { configurable: true, set(v) { setter = v; } });
        const proto = Object.assign({}, { a: 1, z: 9 }); delete Object.prototype.z;
        const copied = Object.assign({}, { a: 1, get b() { getter++; return 2; } });
        return [merged.size, merged.tags[1], Object.keys(overlap).join(':'), overlap.b + overlap.f, setter, 'z' in proto, getter, copied.b].join(',');
    })()"#);
    assert_eq!(out, "10,2,a:b:c:d:e:f,26,9,false,1,2");
}
