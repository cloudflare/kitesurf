
#[test]
fn deep_nesting_and_compile_budget_limits() {
    // Depth 100,000 fails with a catchable SyntaxError instead of overflowing the stack.
    check(
        "var ok=true;try{new RegExp('('.repeat(100000)+'a'+')'.repeat(100000));ok=false;}catch(e){ok=e instanceof SyntaxError;}var v=true;try{new RegExp('['.repeat(100000)+'a'+']'.repeat(100000),'v');v=false;}catch(e){v=e instanceof SyntaxError;}[ok,v].join('|')",
        "true|true",
    );
    // Nested counted loops compile within budget (or fail with SyntaxError) without blowing up.
    check(
        "var ok=false;try{var r=new RegExp('((a{100}){100}){100}');ok=r instanceof RegExp;}catch(e){ok=e instanceof SyntaxError;}ok",
        "true",
    );
    // Over-budget pattern fails cleanly with SyntaxError.
    check(
        "var g=[];for(var i=0;i<600;i++)g.push('(?<a>x)');var ok=false;try{new RegExp('(?:'+g.join('|')+')'+'\\\\k<a>'.repeat(1000));}catch(e){ok=e instanceof SyntaxError;}ok",
        "true",
    );
    // Limits: Unicode property intervals, /v string sets, and very long patterns.
    check(
        "var a=true;try{new RegExp('\\\\p{L}'.repeat(20000),'u');a=false;}catch(e){a=e instanceof SyntaxError;}var b=true;try{new RegExp('['+'\\\\p{RGI_Emoji}'.repeat(300)+']','v');b=false;}catch(e){b=e instanceof SyntaxError;}var c=true;try{new RegExp('a'.repeat(2200000));c=false;}catch(e){c=e instanceof SyntaxError;}[a,b,c].join('|')",
        "true|true|true",
    );
    // Negative controls: a{1000}, 10,000 alternatives, and nesting depth 100 still match.
    check(
        "var r1=/a{1000}/;var alts=[];for(var i=0;i<10000;i++)alts.push('a'+i);var r2=new RegExp('^(?:'+alts.join('|')+')$');var r3=new RegExp('('.repeat(100)+'a'+')'.repeat(100));[r1.test('a'.repeat(1000)),r1.test('a'.repeat(999)),r2.test('a9999'),r2.test('a10000'),r3.exec('a')[100]].join('|')",
        "true|false|true|false|a",
    );
}

#[test]
fn realistic_large_patterns_compile_and_match() {
    // 120,000 distinct 8-char words, a large /v class, and counted loops.
    check(
        "var w=[];for(var i=0;i<120000;i++)w.push(('0000000'+i).slice(-8));var r1=new RegExp('^(?:'+w.join('|')+')$');var r2=new RegExp('^(?:abc){1000}$');var r3=new RegExp('^\\\\w{1,5000}$');var r4=new RegExp('['+'\\\\p{L}\\\\p{N}\\\\p{P}\\\\p{S}'.repeat(50)+']','v');var r5=new RegExp('['+'\\\\p{RGI_Emoji}'.repeat(60)+']','v');[r1.test(w[119999]),r1.test('x'),r2.test('abc'.repeat(1000)),r2.test('abc'.repeat(999)),r3.test('a'.repeat(5000)),r3.test('a'.repeat(5001)),r4.test('!'),r5.test('\\u{1F600}'),r5.test('a')].join('|')",
        "true|false|true|false|true|false|true|true|false",
    );
}

#[test]
fn braced_unicode_escapes_skip_leading_zeros() {
    check(
        r#"var z="0".repeat(3000000);var p="\\u{"+z+"61}";var u=new RegExp(p,"u");var v=new RegExp(p,"v");var c=new RegExp("["+p+"]","u");var g=new RegExp("(?<"+p+">a)","u");[u.test("a"),v.test("a"),c.test("a"),g.exec("a").groups.a,u.source===p].join("|")"#,
        "true|true|true|a|true",
    );
    check(
        r#"var z="0".repeat(3000000);var threw=false;try{new RegExp("\\\\u{"+z+"}","u");}catch(e){threw=(e instanceof SyntaxError)&&e.message.indexOf(z)>=0;}threw"#,
        "true",
    );
    check(
        r#"var r=new RegExp("\\u{0061}");[r.test("u".repeat(61)),r.test("u".repeat(60)),new RegExp("\\u{0061}","u").test("u")].join("|")"#,
        "true|false|false",
    );
    check(
        r#"var z="0".repeat(3000000);var a=true;try{new RegExp("\\u{"+z+"110000}","u");a=false;}catch(e){a=(e instanceof SyntaxError)&&e.message.indexOf(z)>=0;}var b=true;try{new RegExp("a".repeat(2097153));b=false;}catch(e){b=e instanceof SyntaxError;}[a,b].join("|")"#,
        "true|true",
    );
}
