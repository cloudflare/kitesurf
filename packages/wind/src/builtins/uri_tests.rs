// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::string::String;
use alloc::vec::Vec;

use super::*;

fn u(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}
fn ok(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}
fn encoded(bytes: Vec<u8>) -> String {
    bytes.into_iter().map(char::from).collect()
}
fn e(text: &str) -> String {
    encoded(encode_uri(&u(text)).expect("encodeURI"))
}
fn ec(text: &str) -> String {
    encoded(encode_uri_component(&u(text)).expect("encodeURIComponent"))
}
fn d(text: &str) -> String {
    ok(&decode_uri(&u(text)).expect("decodeURI"))
}
fn dc(text: &str) -> String {
    ok(&decode_uri_component(&u(text)).expect("decodeURIComponent"))
}
#[test]
fn encode_uri_sets_and_surrogates_are_exact() {
    assert_eq!(e(";é#"), ";%C3%A9#");
    assert_eq!(ec(";/é#"), "%3B%2F%C3%A9%23");
    assert_eq!(e("😀"), "%F0%9F%98%80");
    assert_eq!(ec("AZaz09-_.!~*'()"), "AZaz09-_.!~*'()");
    for units in [vec![0xD800], vec![0xDC00], vec![0xD800, 0x41]] {
        assert!(matches!(encode_uri(&units), Err(err) if err.kind == ErrorKind::UriError));
        assert!(
            matches!(encode_uri_component(&units), Err(err) if err.kind == ErrorKind::UriError)
        );
    }
}
#[test]
fn encode_respects_the_string_limit() {
    let units: Vec<u16> = "\u{0800}".repeat(4).encode_utf16().collect();
    let fitted = encode_impl(&units, true, 36).expect("fits");
    assert_eq!(fitted.len(), 36);
    let error = encode_impl(&units, true, 35).expect_err("too long");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let ascii: Vec<u16> = "a".repeat(100).encode_utf16().collect();
    let error = encode_impl(&ascii, false, 10).expect_err("long ascii");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
}
#[test]
fn decode_preserves_reserved_escapes_and_decodes_utf8() {
    assert_eq!(d("%2F%2f%23"), "%2F%2f%23");
    assert_eq!(dc("%2F%2f%23"), "//#");
    assert_eq!(d("/a%20b#c"), "/a b#c");
    assert_eq!(d("%E2%82%AC"), "€");
    assert_eq!(dc("%F0%9F%98%80"), "😀");
    assert_eq!(d("%25"), "%");
    assert_eq!(decode_uri(&[0xD800]), Ok(vec![0xD800]));
}
#[test]
fn decode_rejects_malformed_and_invalid_utf8() {
    let bad = [
        "%",
        "%2",
        "%GG",
        "%80",
        "%C0%AF",
        "%C1%BF",
        "%E0%80%AF",
        "%ED%A0%80",
        "%F0%80%80%AF",
        "%F4%90%80%80",
        "%C2",
        "%C2%41",
        "%E2%82",
        "%F0%9F%98",
    ];
    for input in bad {
        let units = u(input);
        assert!(matches!(decode_uri(&units), Err(err) if err.kind == ErrorKind::UriError));
        assert!(
            matches!(decode_uri_component(&units), Err(err) if err.kind == ErrorKind::UriError)
        );
    }
}
#[test]
fn escape_and_unescape_follow_annex_b() {
    let escaped = ok(&escape(&u("abc-_.!~*()+ /@é€😀")).expect("escape"));
    assert_eq!(escaped, "abc-_.%21%7E*%28%29+%20/@%E9%u20AC%uD83D%uDE00");
    assert_eq!(ok(&escape(&[0xD800]).expect("escape")), "%uD800");
    assert_eq!(
        ok(&unescape(&u("%u0041%41%uD83D%uDE00%u00e9%u")).expect("unescape")),
        "AA😀é%u"
    );
    assert_eq!(
        ok(&unescape(&u("%U0041%u0041")).expect("unescape")),
        "%U0041A"
    );
    assert_eq!(ok(&unescape(&u("%u12")).expect("unescape")), "%u12");
    let original = u("a b/é😀");
    assert_eq!(
        unescape(&escape(&original).expect("escape")).expect("unescape"),
        original
    );
}
#[test]
fn decode_uri_short_medium_long_latin1_and_wide() {
    let script = r#"
        const s1 = decodeURIComponent("a%20b%26c%3Dd");
        const s2 = decodeURIComponent("plain_ascii_no_pct");
        const s3 = decodeURIComponent("caf\u00e9");
        const s4 = decodeURIComponent("caf\u00e9%20%C3%A9%C2%A0");
        const s5 = decodeURIComponent("x%E2%82%ACy%F0%9F%98%80z");
        const med = "a".repeat(40) + "%20" + "b".repeat(40) + "%C3%A9";
        const s6 = decodeURIComponent(med);
        const lng = "k".repeat(300) + "%26" + "v".repeat(50);
        const s7 = decodeURIComponent(lng);
        const lngWide = "m".repeat(300) + "%E2%82%AC" + "n".repeat(10);
        const s8 = decodeURIComponent(lngWide);
        const s9 = decodeURI("\uD800").charCodeAt(0);
        [s1, s2, s3, s4, s5, s6.length + ":" + s6.slice(39, 43) + ":" + s6.slice(-2), s7.length + ":" + s7.slice(299, 302), s8.length + ":" + s8.slice(299, 302), s9].join("|")
    "#;
    assert_eq!(
        crate::eval_fresh(script).expect("eval"),
        "a b&c=d|plain_ascii_no_pct|café|café é\u{00A0}|x€y😀z|82:a bb:bé|351:k&v|311:m€n|55296"
    );
}

#[test]
fn decode_uri_preserves_reserved_case_via_shortcut() {
    let script = r#"
        const raw = "%2F%2f%3B%3b%23%2B%24%2C%3F%3A%40%26%3D%20%25";
        decodeURI(raw) + "|" + decodeURIComponent(raw) + "|" + decodeURI("%2F%2f")
    "#;
    assert_eq!(
        crate::eval_fresh(script).expect("eval"),
        "%2F%2f%3B%3b%23%2B%24%2C%3F%3A%40%26%3D %|//;;#+$,?:@&= %|%2F%2f"
    );
}

#[test]
fn decode_uri_malformed_nonstring_proxy_call_and_replaced() {
    let script = r#"
        const bad = ["%", "%2", "%GG", "%80", "%C0%AF", "%ED%A0%80", "%F4%90%80%80", "%E2%82", "%F0%9F%98"];
        const errs = bad.map((s) => { try { decodeURIComponent(s); return "ok"; } catch (e) { return e.name; } });
        const a0 = decodeURIComponent();
        const a1 = decodeURIComponent(null);
        const a2 = decodeURIComponent(42);
        let calls = 0;
        const a3 = decodeURIComponent({ toString() { calls++; return "x%20y"; } });
        const a4 = decodeURIComponent(new Proxy({}, { get(t, k) { return k === "toString" ? () => "p%21q" : undefined; } }));
        let symErr = "no";
        try { decodeURIComponent(Symbol("x")); } catch (e) { symErr = e.name; }
        const a5 = decodeURIComponent.call(null, "hi%20there");
        const orig = globalThis.decodeURIComponent;
        globalThis.decodeURIComponent = () => "REPLACED";
        const a6 = decodeURIComponent("a%20b");
        globalThis.decodeURIComponent = orig;
        const origU = globalThis.decodeURI;
        globalThis.decodeURI = () => "REPLACED_U";
        const a7 = decodeURI("a%20b");
        globalThis.decodeURI = origU;
        [errs.every((e) => e === "URIError"), errs.length, a0, a1, a2, a3, calls, a4, symErr, a5, a6, a7].map((v) => String(v)).join("|")
    "#;
    assert_eq!(
        crate::eval_fresh(script).expect("eval"),
        "true|9|undefined|null|42|x y|1|p!q|TypeError|hi there|REPLACED|REPLACED_U"
    );
}

#[test]
fn heap_wrappers_roundtrip_and_report_errors() {
    let mut heap = Heap::new();
    let units = u("a b/é😀");
    let id = heap.strings.intern_utf16(&units);
    let escaped = escape_id(&mut heap, id).expect("escape");
    assert_eq!(
        ok(&heap.strings.code_units(escaped)),
        "a%20b/%E9%uD83D%uDE00"
    );
    let restored = unescape_id(&mut heap, escaped).expect("unescape");
    assert_eq!(heap.strings.code_units(restored), units);
    let source = heap.strings.intern_utf16(&u(";é#"));
    let encoded = encode_uri_id(&mut heap, source).expect("encode");
    assert_eq!(ok(&heap.strings.code_units(encoded)), ";%C3%A9#");
    let decoded = decode_uri_id(&mut heap, encoded).expect("decode");
    assert_eq!(ok(&heap.strings.code_units(decoded)), ";é#");
    let component = encode_uri_component_id(&mut heap, source).expect("component");
    assert_eq!(ok(&heap.strings.code_units(component)), "%3B%C3%A9%23");
    let lone = heap.strings.intern_utf16(&[0xD800]);
    assert!(matches!(encode_uri_id(&mut heap, lone), Err(err) if err.kind == ErrorKind::UriError));
}
#[test]
fn latin1_encoding_matches_the_wide_path_and_checks_the_limit() {
    let mut heap = Heap::new();
    let latin = heap.strings.intern_latin1(b"a b/\xE9\xFF");
    let wide = heap
        .strings
        .intern_utf16(&[0x61, 0x20, 0x62, 0x2F, 0xE9, 0xFF]);
    let narrow = encode_uri_component_id(&mut heap, latin).expect("narrow");
    let wide_id = encode_uri_component_id(&mut heap, wide).expect("wide");
    assert_eq!(ok(&heap.strings.code_units(narrow)), "a%20b%2F%C3%A9%C3%BF");
    assert_eq!(
        heap.strings.code_units(narrow),
        heap.strings.code_units(wide_id)
    );
    assert!(matches!(
        encode_latin1_long(b"abc", 0, &COMP_EXTRA, 2),
        Err(err) if err.kind == ErrorKind::RangeError
    ));
}

#[test]
fn encode_uri_all_ascii_characters_match_spec() {
    let script = r#"
        let unComp = 0, unUri = 0, hexOk = true;
        for (let c = 0; c < 128; c++) {
            const s = String.fromCharCode(c);
            const ec = encodeURIComponent(s);
            const eu = encodeURI(s);
            const want = "%" + c.toString(16).toUpperCase().padStart(2, "0");
            if (ec === s) unComp++;
            else if (ec !== want) hexOk = false;
            if (eu === s) unUri++;
            else if (eu !== want) hexOk = false;
        }
        [unComp, unUri, hexOk].join("|")
    "#;
    assert_eq!(crate::eval_fresh(script).expect("eval"), "71|82|true");
}

#[test]
fn encode_uri_tiers_stack_overflow_ropes_and_wide() {
    let script = r#"
        const repE = encodeURIComponent("\u00e9".repeat(30));
        const repS = encodeURIComponent(" ".repeat(50));
        [
            encodeURIComponent(""),
            encodeURIComponent("z"),
            encodeURIComponent(" "),
            encodeURI("/"),
            encodeURIComponent("/"),
            encodeURIComponent("plain_ascii-1.2~3*'()"),
            encodeURIComponent("x y"),
            encodeURIComponent("\u00e9"),
            encodeURIComponent("The quick brown fox jumps over the lazy dog, then rests."),
            encodeURIComponent("caf\u00e9 a b"),
            repE.length + ":" + repE.slice(0, 12),
            repS.length + ":" + repS.slice(0, 6),
            encodeURIComponent("a".repeat(200) + " " + "b".repeat(20)).length,
            encodeURIComponent("a".repeat(20) + "b".repeat(20)).length,
            encodeURIComponent("a".repeat(20) + " " + "b".repeat(20)).slice(18, 25),
            encodeURIComponent("\u20ac\ud83d\ude00\udbff\udfff"),
            encodeURI("https://ex.com/a b?x=1&y=2#\u20ac"),
            encodeURIComponent("a".repeat(3000) + "\u20ac" + "b".repeat(100)).length,
            encodeURIComponent(String.fromCharCode(0x20ac, 65, 66).slice(1)),
        ].join("|")
    "#;
    let expected = concat!(
        "|z|%20|/|%2F|plain_ascii-1.2~3*'()|x%20y|%C3%A9|",
        "The%20quick%20brown%20fox%20jumps%20over%20the%20lazy%20dog%2C%20then%20rests.|",
        "caf%C3%A9%20a%20b|180:%C3%A9%C3%A9|150:%20%20|223|40|aa%20bb|",
        "%E2%82%AC%F0%9F%98%80%F4%8F%BF%BF|https://ex.com/a%20b?x=1&y=2#%E2%82%AC|3109|AB"
    );
    assert_eq!(crate::eval_fresh(script).expect("eval"), expected);
}

#[test]
fn encode_uri_surrogates_coercions_proxy_and_replaced() {
    let script = r#"
        const bad = [
            "\uD800", "\uDC00", "\uD800a", "a\uD800",
            "\uDC00\uD800", "a".repeat(200) + "\uD800",
        ];
        const eComp = bad.map((s) => {
            try { encodeURIComponent(s); return "ok"; } catch (e) { return e.name; }
        });
        const eUri = bad.map((s) => {
            try { encodeURI(s); return "ok"; } catch (e) { return e.name; }
        });
        let c1 = 0, c2 = 0, c3 = 0;
        const o1 = { toString() { c1++; return "a b/c"; } };
        const o2 = { toString() { c2++; return "\uD800"; } };
        let o2Err = "ok";
        try { encodeURIComponent(o2); } catch (e) { o2Err = e.name; }
        const p1 = new Proxy({}, {
            get(t, k) {
                if (k === "toString") return () => { c3++; return "p q"; };
                return undefined;
            },
        });
        let symErr = "no";
        try { encodeURIComponent(Symbol("x")); } catch (e) { symErr = e.name; }
        const origC = globalThis.encodeURIComponent;
        globalThis.encodeURIComponent = () => "REPLACED_C";
        const rC = encodeURIComponent("a b");
        globalThis.encodeURIComponent = origC;
        const origU = globalThis.encodeURI;
        globalThis.encodeURI = () => "REPLACED_U";
        const rU = encodeURI("a b");
        globalThis.encodeURI = origU;
        [
            eComp.every((x) => x === "URIError"),
            eUri.every((x) => x === "URIError"),
            encodeURIComponent(),
            encodeURI(),
            encodeURIComponent(null),
            encodeURIComponent(undefined),
            encodeURIComponent(true),
            encodeURIComponent(false),
            encodeURIComponent(0),
            encodeURIComponent(-0),
            encodeURIComponent(-2147483648),
            encodeURIComponent(1.5),
            encodeURIComponent(NaN),
            encodeURIComponent(Infinity),
            encodeURIComponent(1e21),
            encodeURI(1e21),
            encodeURIComponent(123n),
            encodeURIComponent(o1),
            c1,
            o2Err,
            c2,
            encodeURIComponent(p1),
            c3,
            symErr,
            encodeURIComponent.call(null, "a b"),
            encodeURI.call(null, "a b/c"),
            rC,
            rU,
        ].map(String).join("|")
    "#;
    let expected = concat!(
        "true|true|undefined|undefined|null|undefined|true|false|0|0|-2147483648|",
        "1.5|NaN|Infinity|1e%2B21|1e+21|123|a%20b%2Fc|1|URIError|1|p%20q|1|TypeError|",
        "a%20b|a%20b/c|REPLACED_C|REPLACED_U"
    );
    assert_eq!(crate::eval_fresh(script).expect("eval"), expected);
}

#[test]
fn decode_uri_static_short_long_latin1_and_slice_paths() {
    let script = r#"
        let pctErr = "ok";
        try { decodeURIComponent("%"); } catch (e) { pctErr = e.name; }
        const sliced = "?utm_source=mail&q=red%20shoes".slice(1);
        [
            decodeURIComponent(""),
            decodeURIComponent("q"),
            pctErr,
            decodeURIComponent("utm_source"),
            decodeURIComponent("red%20shoes"),
            decodeURIComponent("a%20b%26c%3Dd"),
            decodeURIComponent("plain_long_no_percent_here"),
            decodeURIComponent("caf\u00e9"),
            decodeURIComponent("caf\u00e9%20x"),
            decodeURIComponent(sliced),
            decodeURI(sliced.slice(0, 15)),
        ].join("|")
    "#;
    let expected = concat!(
        "|q|URIError|utm_source|red shoes|a b&c=d|plain_long_no_percent_here|",
        "café|café x|utm_source=mail&q=red shoes|utm_source=mail"
    );
    assert_eq!(crate::eval_fresh(script).expect("eval"), expected);
}

#[test]
fn clean_uri_inputs_return_same_handle_and_short_output_stays_inline() {
    let mut heap = Heap::new();
    let empty = StringId::EMPTY;
    assert_eq!(encode_uri_component_id(&mut heap, empty), Ok(empty));
    assert_eq!(decode_uri_component_id(&mut heap, empty), Ok(empty));
    let one = heap.strings.intern_ascii(b"z");
    assert_eq!(encode_uri_component_id(&mut heap, one), Ok(one));
    assert_eq!(decode_uri_component_id(&mut heap, one), Ok(one));
    let short = heap.strings.intern_ascii(b"utm_source");
    assert_eq!(encode_uri_component_id(&mut heap, short), Ok(short));
    assert_eq!(decode_uri_component_id(&mut heap, short), Ok(short));
    let long = heap.strings.intern_ascii(b"alpha_beta-123.foo~bar_baz.qux");
    assert_eq!(encode_uri_component_id(&mut heap, long), Ok(long));
    assert_eq!(decode_uri_component_id(&mut heap, long), Ok(long));
    let uri = heap
        .strings
        .intern_ascii(b"https://example.com/a/b?x=1&y=2#f");
    assert_eq!(encode_uri_id(&mut heap, uri), Ok(uri));
    let left = heap.strings.intern_ascii(b"alpha_beta_gamma");
    let right = heap.strings.intern_ascii(b"delta_epsilon_zeta");
    let rope = heap.strings.concat(left, right).expect("rope");
    assert_eq!(encode_uri_component_id(&mut heap, rope), Ok(rope));
    let short_esc = heap.strings.intern_ascii(b"x y");
    let out = encode_uri_component_id(&mut heap, short_esc).expect("short");
    assert!(matches!(
        heap.strings.get(out),
        Some(JsStringData::AsciiShort { .. })
    ));
}

#[test]
fn split_shortcut_handles_uncached_query_limits_spill_and_replaced() {
    let script = r#"
        const pq = (s) => s.replace(/^\?/, "").split("&").reduce((o, p) => {
            const [k, v = ""] = p.split("=");
            o[decodeURIComponent(k)] = decodeURIComponent(v);
            return o;
        }, {});
        const qObj = pq("?utm_source=mail&id=42&q=red%20shoes");
        const long = "a".repeat(30) + "," + "b".repeat(30) + "," + "c".repeat(30);
        const many = "0,1,2,3,4,5,6,7,8,9,10";
        const origSplit = String.prototype.split;
        String.prototype.split = () => ["REPLACED"];
        const rSplit = "a=b".split("=");
        String.prototype.split = origSplit;
        [
            qObj.utm_source + ":" + qObj.id + ":" + qObj.q,
            "".split(",").length + ":" + "".split(",")[0],
            "abc".split(",").join("/"),
            ",a,,b,".split(",").join("/"),
            "a,b,c".split(",", 0).length,
            "a,b,c".split(",", 1).join("/"),
            "a,b,c".split(",", 2).join("/"),
            "a,b,c".split(",", -1).join("/"),
            many.split(",").length + ":" + many.split(",")[10],
            long.split(",").length + ":" + long.split(",", 2).length,
            "caf\u00e9=cr\u00e8me".split("=").join("/"),
            rSplit.join("/"),
        ].join("|")
    "#;
    let expected = concat!(
        "mail:42:red shoes|1:|abc|/a//b/|0|a|a/b|a/b/c|",
        "11:10|3:2|café/crème|REPLACED"
    );
    assert_eq!(crate::eval_fresh(script).expect("eval"), expected);
}

#[test]
fn escape_and_unescape_controls_for_latin1_surrogates_and_percent() {
    let script = r#"
        [escape("caf\u00e9%\uD800"), unescape("%E9%25%uD800").charCodeAt(2), unescape("%")].join("|")
    "#;
    assert_eq!(
        crate::eval_fresh(script).expect("eval"),
        "caf%E9%25%uD800|55296|%"
    );
}

fn reference_encode_latin1_into_slice(
    bytes: &[u8],
    first: usize,
    table: &[u8; 256],
    dst: &mut [u8],
) -> Option<usize> {
    let total = dst.len();
    if first > total {
        return None;
    }
    let (head, mut rest) = dst.split_at_mut(first);
    head.copy_from_slice(&bytes[..first]);
    for &byte in &bytes[first..] {
        let extra = table[usize::from(byte)];
        if extra == 0 {
            let (slot, next) = rest.split_first_mut()?;
            *slot = byte;
            rest = next;
        } else if extra == 2 {
            let (slot, next) = rest.split_first_chunk_mut::<3>()?;
            let [h0, h1] = HEX_PAIR[usize::from(byte)];
            *slot = [b'%', h0, h1];
            rest = next;
        } else {
            let (slot, next) = rest.split_first_chunk_mut::<6>()?;
            let [a0, a1] = HEX_PAIR[usize::from(0xC0 | (byte >> 6))];
            let [b0, b1] = HEX_PAIR[usize::from(0x80 | (byte & 0x3F))];
            *slot = [b'%', a0, a1, b'%', b0, b1];
            rest = next;
        }
    }
    Some(total - rest.len())
}

fn first_escape_index(bytes: &[u8], table: &[u8; 256]) -> usize {
    bytes
        .iter()
        .position(|&b| table[usize::from(b)] != 0)
        .unwrap_or(bytes.len())
}

fn assert_encode_matches_reference(bytes: &[u8], first: usize, include_reserved: bool) {
    let (table, quad) = if include_reserved {
        (&URI_EXTRA, &URI_QUAD)
    } else {
        (&COMP_EXTRA, &COMP_QUAD)
    };
    let mut ref_full = vec![0xAAu8; bytes.len() * 6 + 32];
    let expected_len = reference_encode_latin1_into_slice(bytes, first, table, &mut ref_full)
        .expect("reference fits");
    let expected = &ref_full[..expected_len];
    let caps = [
        expected_len.saturating_sub(1),
        expected_len,
        expected_len + 1,
        15,
        16,
        17,
        ENCODE_STACK_CAP,
        expected_len + 32,
    ];
    for cap in caps {
        let mut ref_buf = vec![0xAAu8; cap];
        let mut got_buf = vec![0xAAu8; cap];
        let ref_res = reference_encode_latin1_into_slice(bytes, first, table, &mut ref_buf);
        let got_res = encode_latin1_into_slice(bytes, first, quad, &mut got_buf);
        assert_eq!(got_res, ref_res, "cap={cap} first={first} bytes={bytes:?}");
        if let Some(n) = got_res {
            assert_eq!(
                &got_buf[..n],
                expected,
                "cap={cap} first={first} bytes={bytes:?}"
            );
        }
    }
}

#[test]
fn encode_latin1_differential_lengths_0_to_17() {
    let latin1 = [
        0x80, 0xA0, 0xBF, 0xC0, 0xDF, 0xE0, 0xE9, 0xFF, b'a', 0x80, b' ', 0xFE, b'z', 0x81, b'/',
        0xC3, 0xFF,
    ];
    let patterns: [&[u8]; 5] = [
        b"AZaz09-_.!~*'()ab",
        b";/?:@&=+$,#-_.!~*",
        b" \x1F<>\"{}|\\^`[]% \x00\x7F",
        b"a b/c?d&e=f+g,h i",
        &latin1,
    ];
    for pattern in patterns {
        for len in 0..=17 {
            let slice = &pattern[..len];
            for include_reserved in [false, true] {
                let table = if include_reserved {
                    &URI_EXTRA
                } else {
                    &COMP_EXTRA
                };
                let first = first_escape_index(slice, table);
                assert_encode_matches_reference(slice, 0, include_reserved);
                assert_encode_matches_reference(slice, first, include_reserved);
            }
        }
    }
}

#[test]
fn encode_latin1_differential_every_byte_and_offset() {
    for byte in 0u8..=255 {
        for pos in 0..17 {
            let mut input = [b'a'; 17];
            input[pos] = byte;
            for include_reserved in [false, true] {
                let (table, quad) = if include_reserved {
                    (&URI_EXTRA, &URI_QUAD)
                } else {
                    (&COMP_EXTRA, &COMP_QUAD)
                };
                let first = first_escape_index(&input, table);
                let mut ref_buf = [0xAAu8; ENCODE_STACK_CAP];
                let mut got_buf = [0xAAu8; ENCODE_STACK_CAP];
                let ref_len =
                    reference_encode_latin1_into_slice(&input, first, table, &mut ref_buf)
                        .expect("ref fits");
                let got_len =
                    encode_latin1_into_slice(&input, first, quad, &mut got_buf).expect("got fits");
                assert_eq!(got_len, ref_len, "byte={byte:#04x} pos={pos}");
                assert_eq!(
                    &got_buf[..got_len],
                    &ref_buf[..ref_len],
                    "byte={byte:#04x} pos={pos}"
                );
            }
        }
    }
}

#[test]
fn encode_latin1_differential_long_and_heap_paths() {
    let clean_long = b"alpha_beta-0123456789.foo~bar!()*'".repeat(6);
    let many_escapes = b"a b c, d%e<f>g[h]i{j}k ".repeat(10);
    let latin1_mixed: Vec<u8> = (0u8..=255).collect();
    let cases: [&[u8]; 6] = [
        b"The quick brown fox jumps over the lazy dog, then rests.",
        &clean_long[..127],
        &clean_long[..128],
        &clean_long[..129],
        &many_escapes,
        &latin1_mixed,
    ];
    let mut heap = Heap::new();
    for case in cases {
        for include_reserved in [false, true] {
            let table = if include_reserved {
                &URI_EXTRA
            } else {
                &COMP_EXTRA
            };
            let first = first_escape_index(case, table);
            assert_encode_matches_reference(case, first, include_reserved);
            let mut expected_buf = vec![0xAAu8; case.len() * 6 + 32];
            let expected_len =
                reference_encode_latin1_into_slice(case, first, table, &mut expected_buf)
                    .expect("reference fits");
            let expected_units: Vec<u16> = expected_buf[..expected_len]
                .iter()
                .map(|&b| u16::from(b))
                .collect();
            let id = heap.strings.intern_latin1(case);
            let out = if include_reserved {
                encode_uri_id(&mut heap, id).expect("encodeURI")
            } else {
                encode_uri_component_id(&mut heap, id).expect("encodeURIComponent")
            };
            if first == case.len() {
                assert_eq!(out, id);
            }
            assert_eq!(heap.strings.code_units(out), expected_units);
        }
    }
}
