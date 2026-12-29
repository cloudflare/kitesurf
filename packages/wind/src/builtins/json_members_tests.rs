        (
            "JSON.stringify({ a: 1, b: 2, c: 3 }, ['a', 'a', 'b', 'a'])",
            r#"{"a":1,"b":2}"#,
        ),
        (
            "JSON.stringify({ 'true': 1, a: 2, 'null': 3 }, [true, null, undefined, {}, Symbol('s'), 'a'])",
            r#"{"a":2}"#,
        ),
        (
            "JSON.stringify({ 'true': 1, a: 2, 'null': 3 }, ['true', 'null', 'a'])",
            r#"{"true":1,"null":3,"a":2}"#,
        ),
        (
            "JSON.stringify({ a: Symbol('x'), b: 1, c: undefined }, ['a', 'b', 'c'])",
            r#"{"b":1}"#,
        ),
        (
            "JSON.stringify({ f: Object.assign(function () {}, { toJSON() { return 1; } }), a: 2 }, ['f', 'a'])",
            r#"{"f":1,"a":2}"#,
        ),
        (
            "JSON.stringify({ a: 1, toJSON() { return { a: 2, b: 3 }; } }, ['a', 'b'])",
            r#"{"a":2,"b":3}"#,
        ),
        (
            "JSON.stringify({ a: [{ a: 1, b: 2 }, { b: 3, a: 4 }] }, ['a', 'b'])",
            r#"{"a":[{"a":1,"b":2},{"a":4,"b":3}]}"#,
        ),
        (
            "var o = { a: 1, b: { a: 2, c: 3 } }; JSON.stringify(o, ['b', 'a'])",
            r#"{"b":{"a":2},"a":1}"#,
        ),
