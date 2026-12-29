
fn run_injected(mode: &str, body: &str, action: &str, arg: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    let call = format!("it.{action}({arg})");
    let source = match mode {
        "generator" => format!(
            "var out = 'waiting', log = []; \
             function* g() {{ {body} }} \
             try {{ const it = g(); it.next(); const r = {call}; \
             out = String(r.value) + ':' + r.done; }} \
             catch (e) {{ out = 'threw ' + e; }} \
             out += '|' + log.join(','); 0"
        ),
        "async_generator" => format!(
            "var out = 'waiting', log = []; \
             (async function() {{ try {{ const it = (async function*() {{ {body} }})(); \
             await it.next(); const r = await {call}; \
             out = String(r.value) + ':' + r.done; }} \
             catch (e) {{ out = 'threw ' + e; }} \
             out += '|' + log.join(','); }})(); 0"
        ),
        _ => unreachable!(),
    };
    assert_eq!(eval(&mut engine, &source), "0", "{mode} {body}");
    eval(&mut engine, "out")
}

#[test]
fn throw_and_return_at_a_yield_in_try_catch_and_finally() {
    let rows: &[(&str, &str, &str, &str, &str)] = &[
        (
            "throw in try",
            "try { yield 1; log.push('after'); } \
             catch (e) { log.push('catch ' + e); return 'C'; } finally { log.push('fin'); }",
            "throw",
            "'boom'",
            "C:true|catch boom,fin",
        ),
        (
            "return in try",
            "try { yield 1; log.push('after'); } finally { log.push('fin'); } return 'R';",
            "return",
            "'V'",
            "V:true|fin",
        ),
        (
            "return overridden in finally",
            "try { yield 1; } finally { log.push('fin'); return 'F'; }",
            "return",
            "'V'",
            "F:true|fin",
        ),
        (
            "throw in catch",
            "try { throw 'first'; } catch (e) { log.push('catch ' + e); yield 1; \
             log.push('after'); } return 'end';",
            "throw",
            "'boom'",
            "threw boom|catch first",
        ),
        (
            "return in catch",
            "try { throw 'first'; } catch (e) { yield 1; log.push('after'); } \
             finally { log.push('fin'); }",
            "return",
            "'V'",
            "V:true|fin",
        ),
        (
            "throw in finally",
            "try { yield 1; } finally { log.push('fin'); yield 2; }",
            "throw",
            "'boom'",
            "2:false|fin",
        ),
    ];
    let mut failures = Vec::new();
    for &(risk, body, action, arg, expected) in rows {
        for mode in ["generator", "async_generator"] {
            let actual = run_injected(mode, body, action, arg);
            if actual != expected {
                failures.push(format!("{risk} [{mode}]: {actual} != {expected}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
