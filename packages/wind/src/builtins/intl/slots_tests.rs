// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
use alloc::format;

use crate::eval_fresh;
#[test]
fn intl_internal_slots_are_invisible_to_reflection() {
    let ctors = ["Intl.NumberFormat", "Intl.DateTimeFormat", "Intl.Locale"];
    for ctor in ctors {
        let symbols = format!("Object.getOwnPropertySymbols(new {ctor}('en')).length");
        assert_eq!(eval_fresh(&symbols).expect(&symbols), "0");
        let keys = format!("Reflect.ownKeys(new {ctor}('en')).length");
        assert_eq!(eval_fresh(&keys).expect(&keys), "0");
    }
    let forged = "(function(){try{Intl.NumberFormat.prototype.format.call({});return 'none'}catch(e){return e.name}})()";
    assert_eq!(eval_fresh(forged).expect(forged), "TypeError");
}
#[test]
fn symbol_locale_inputs_do_not_grow_natives() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = "typeof new Intl.NumberFormat(Symbol('x')).format(1)";
    assert_eq!(engine.eval_script(source).expect("warm up"), "string");
    let before = engine.realm_mut().vm.natives.len();
    for _ in 0..20 {
        assert_eq!(engine.eval_script(source).expect("symbol"), "string");
    }
    assert_eq!(engine.realm_mut().vm.natives.len(), before);
}
