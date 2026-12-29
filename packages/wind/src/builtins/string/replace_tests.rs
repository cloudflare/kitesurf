#[test]
fn empty_pattern_replaces_between_every_unit() {
    cases(&[
        ("'ab'.replaceAll('', '-')", "-a-b-"),
        ("'ab'.replaceAll('', '')", "ab"),
        ("'a'.repeat(5e6).replaceAll('', '').length", "5000000"),
        ("'a'.repeat(1000).replaceAll('', 'ab').length", "3002"),
    ]);
    check(
        "'use strict'; const log = [];
        const text = 'ab'.replaceAll('', function (...args) {
            log.push(args.join('|')); return '-'; });
        return text === '-a-b-' && log.join(';') === '|0|ab;|1|ab;|2|ab'",
    );
}

    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.heap.strings.set_max_string_units(21);
    let caught = engine
        .eval_script(
            "const errors = [];
             for (const run of [() => 'abcdefghijkl'.replace('a', \"$'\"),
                 () => 'abcdefghijkl'.replace('b', () => 'xxxxxxxxxxxx'),
                 () => 'abcdefghijkl'.replaceAll('', \"$'\")])
                 try { run(); errors.push('no error') } catch (e) { errors.push(e instanceof RangeError && e.message === 'Invalid string length') }
             errors.join() === 'true,true,true'",
        )
        .expect("replace limit");
    assert_eq!(caught, "true");
