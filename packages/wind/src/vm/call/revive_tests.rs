// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval_err(source: &str) -> crate::error::ErrorKind {
    crate::eval_fresh(source).expect_err(source).kind
}

#[test]
fn reviver_in_loop_order_mutations_deletes_and_freeze() {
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
        eval_err(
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
fn reviver_in_loop_nested_interleaved_and_context() {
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
}
