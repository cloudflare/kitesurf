    // One each for `kind`, `url` and the escaped `esc`, and 40 for `uni`, which is not ASCII.
    assert_eq!(after - before, 43);

fn reference_special(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|&b| b < 0x20 || b == b'"' || b == b'\\' || b >= 0x80)
        .map_or(bytes.len(), |offset| start + offset)
}

#[test]
fn find_json_special_ascii_matches_reference_for_every_byte_and_offset() {
    for value in 0u8..=0xFF {
        for offset in 0..8 {
            let mut buffer = [b'a'; 16];
            buffer[offset] = value;
            for start in 0..=buffer.len() {
                assert_eq!(
                    super::find_json_special_ascii(&buffer, start),
                    reference_special(&buffer, start),
                    "value {value:#04x} offset {offset} start {start}"
                );
            }
        }
    }
}

#[test]
fn find_json_special_ascii_handles_adjacent_boundaries() {
    static CLEAN: [u8; 24] = [b'a'; 24];
    let cases: &[&[u8]] = &[
        &[0x1F, 0x20, b'a', b'a', b'a', b'a', b'a', b'a', b'a'],
        &[b'a', 0x80, 0x1F, b'a', b'a', b'a', b'a', b'a', b'a'],
        &[b'a', b'a', 0x20, 0x21, 0x22, b'a', b'a', b'a', b'a'],
        &[b'a', b'a', b'a', b'a', 0x7F, 0x5C, b'a', b'a', b'a'],
        &[b'a', b'a', b'a', b'a', b'a', b'a', b'a', 0x80, 0x1F],
        &CLEAN,
    ];
    for case in cases {
        for start in 0..=case.len() {
            assert_eq!(
                super::find_json_special_ascii(case, start),
                reference_special(case, start),
                "case {case:?} start {start}"
            );
        }
    }
}

#[test]
fn swar_string_scan_and_escape_round_trip() {
    let long = "abcdefghijklmnopqrstuvwxyz0123456789".repeat(8);
    let json = format!(
        "{{\"long\":\"{long}\",\"esc\":\"a\\n\\t\\\"b\\\\c\\u0001\\u001f\",\"utf\":\"héllo 🌍\"}}"
    );
    let script = format!(
        "var o=JSON.parse({json:?}); var s=JSON.stringify(o); [o.long.length, o.esc.length, o.utf === 'héllo 🌍', s === {json:?}].join('|')"
    );
    assert_eq!(eval(&script), "288|9|true|true");
}

#[test]
fn reviver_sources_and_shared_stringify_stay_correct() {
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('{\"a\":1,\"a\":2}', function(k,v,c){ log.push(k+':'+String(c && c.source)); return v }); log.join(',')"
        ),
        "a:2,:undefined"
    );
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('42', function(k,v,c){ log.push((k||'root')+':'+c.source); return v }); log.join(',')"
        ),
        "root:42"
    );
    assert_eq!(
        eval(
            "var log=[]; JSON.parse('{\"a\":1}', function(k,v,c){ log.push((k||'root')+':'+String(c && c.source)); return v }); log.join(',')"
        ),
        "a:1,root:undefined"
    );
    assert_eq!(
        eval(
            "var shared={x:1}; var a=[]; for(var i=0;i<100;i++) a.push(shared); JSON.stringify(a).length"
        ),
        "801"
    );
    assert_eq!(
        crate::eval_fresh("var o={}; o.self=o; JSON.stringify(o)")
            .expect_err("cycle")
            .kind,
        crate::error::ErrorKind::TypeError
    );
}

fn eval_error_kind(source: &str) -> crate::error::ErrorKind {
    crate::eval_fresh(source).expect_err(source).kind
}

#[test]
fn reviver_order_mutations_deletes_and_freeze() {
    assert_eq!(
        eval(
            r#"var log = []; JSON.parse('{"b":1,"2":2,"0":3,"a":[10,20]}', function(k, v) { log.push(k + ':' + typeof v + ':' + (this[k] === v)); return v; }); log.join(',')"#
        ),
        "0:number:true,2:number:true,b:number:true,0:number:true,1:number:true,a:object:true,:object:true"
    );
    assert_eq!(
        eval(
            r#"var r = []; var o = JSON.parse('{"a":1,"b":2,"c":3}', function(k, v) { r.push(k); if (k === 'a') { delete this.b; this.d = 4; } if (k === 'c') this.c = 99; return v; }); r.join(',') + '|' + JSON.stringify(o)"#
        ),
        r#"a,b,c,|{"a":1,"c":3,"d":4}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') this.b = { x: 5 }; return k === 'x' ? v * 2 : v; }); JSON.stringify(o)"#
        ),
        r#"{"a":1,"b":{"x":10}}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') delete this.a; return v; }); JSON.stringify(o)"#
        ),
        r#"{"b":2,"a":1}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1}', function(k, v) { if (k === 'a') Object.freeze(this); return k === 'a' ? 99 : v; }); JSON.stringify(o)"#
        ),
        r#"{"a":1}"#
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[1,2,3]', (k, v) => k === '1' ? undefined : v); [(1 in a), a.length, JSON.stringify(a)].join('|')"#
        ),
        "false|3|[1,null,3]"
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[1,2,3]', function(k, v) { if (k === '0') this.length = 1; return k === '1' ? 9 : v; }); a.length + ':' + JSON.stringify(a)"#
        ),
        "2:[1,9]"
    );
    assert_eq!(
        eval(r#"JSON.stringify(JSON.parse('{"a":1,"b":[2,3]}', () => 7))"#),
        "7"
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1,"b":[2,3]}', (k) => k === '' ? { done: true } : k))"#
        ),
        r#"{"done":true}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') Object.defineProperty(this, 'b', { get() { return 42; }, enumerable: true, configurable: true }); return v; }); JSON.stringify(o)"#
        ),
        r#"{"a":1,"b":42}"#
    );
    assert_eq!(
        eval_error_kind(
            r#"JSON.parse('{"a":1,"b":2}', function(k, v) { if (k === 'a') this.b = this; return v; })"#
        ),
        crate::error::ErrorKind::RangeError
    );
    assert_eq!(
        eval(
            r#"var msg = ''; try { JSON.parse('{"a":1,"b":2}', (k, v) => { if (k === 'a') throw new Error('stop'); return v; }); } catch (e) { msg = e.message; } msg + '|' + JSON.stringify(JSON.parse('{"x":3}', (k, v) => v))"#
        ),
        r#"stop|{"x":3}"#
    );
}

#[test]
fn reviver_nested_interleaved_and_context() {
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":"{\\"x\\":1}","b":2}', function(k, v) { if (k === 'a') return JSON.parse(v, (k2, v2) => typeof v2 === 'number' ? v2 + 10 : v2); return v; }); JSON.stringify(o)"#
        ),
        r#"{"a":{"x":11},"b":2}"#
    );
    assert_eq!(
        eval(
            r#"var o = JSON.parse('{"a":[3,1,2],"s":"ab"}', (k, v) => k === 'a' ? v.sort((x, y) => x - y) : k === 's' ? v.replace(/[a-z]/g, (m) => m.toUpperCase()) : v); JSON.stringify(o)"#
        ),
        r#"{"a":[1,2,3],"s":"AB"}"#
    );
    assert_eq!(
        eval(
            r#"var a = ['{"v":2}', '{"v":1}'].sort((x, y) => JSON.parse(x, (k, v) => v).v - JSON.parse(y, (k, v) => v).v); a.join('|')"#
        ),
        r#"{"v":1}|{"v":2}"#
    );
    assert_eq!(
        eval(
            r#"var log = []; JSON.parse('{"a":1,"b":2}', function(k, v, ctx) { log.push(k + ':' + (ctx && ctx.source)); return v; }); log.join('|')"#
        ),
        "a:1|b:2|:undefined"
    );
    assert_eq!(
        eval(
            r#"var log = []; JSON.parse('{"a":1.0}', function() { log.push(arguments[0] + ':' + arguments[2].source); return arguments[1]; }); log.join('|')"#
        ),
        "a:1.0|:undefined"
    );
    assert_eq!(
        eval(
            r#"var fn = function(k, v) { return typeof v === 'number' ? v + this.add : v; }.bind({ add: 5 }); JSON.stringify(JSON.parse('{"a":1}', fn))"#
        ),
        r#"{"a":6}"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1,"b":{"c":2}}', (k, v) => k === 'c' ? undefined : v))"#
        ),
        r#"{"a":1,"b":{}}"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1}', function(k, v) { if (k === 'a') Object.defineProperty(this, 'b', { value: v * 2, enumerable: true }); return v; }))"#
        ),
        r#"{"a":1,"b":2}"#
    );
    assert_eq!(
        eval(
            r#"var a = JSON.parse('[1,2]', function(k, v) { if (k === '0') this[5] = 9; return v; }); [a.length, JSON.stringify(a)].join('|')"#
        ),
        "6|[1,2,null,null,null,9]"
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":1}', new Proxy((k, v) => typeof v === 'number' ? v * 2 : v, {})))"#,
        ),
        r#"{"a":2}"#
    );
    assert_eq!(
        eval(
            r#"JSON.stringify(JSON.parse('{"a":{"b":1}}', function(k, v) { if (k === 'b') Object.setPrototypeOf(this, null); return v; }))"#
        ),
        r#"{"a":{"b":1}}"#
    );
}

#[test]
fn parse_reviver_arities_match_for_deep_and_empty_text() {
    let script = r#"
        function run(s) {
            var plain = JSON.stringify(JSON.parse(s));
            var oneLog = [];
            var one = JSON.stringify(JSON.parse(s, function(k) {
                oneLog.push(k + ':' + (arguments[2] && arguments[2].source));
                return arguments[1];
            }));
            var two = JSON.stringify(JSON.parse(s, function(k, v) { return v; }));
            var log = [];
            var three = JSON.stringify(JSON.parse(s, function(k, v, ctx) {
                log.push(k + ':' + (ctx && ctx.source));
                return v;
            }));
            return [plain, one, two, three,
                oneLog.join('|') === log.join('|'), log.join('|')].join(' ; ');
        }
        run('{"a":{"b":[1,"x",{"c":null}]}}') + ' # ' + run('""')
    "#;
    assert_eq!(
        eval(script),
        r#"{"a":{"b":[1,"x",{"c":null}]}} ; {"a":{"b":[1,"x",{"c":null}]}} ; {"a":{"b":[1,"x",{"c":null}]}} ; {"a":{"b":[1,"x",{"c":null}]}} ; true ; 0:1|1:"x"|c:null|2:undefined|b:undefined|a:undefined|:undefined # "" ; "" ; "" ; "" ; true ; :"""#
    );
}
