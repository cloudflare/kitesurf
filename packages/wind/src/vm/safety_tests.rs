// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

fn boom(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    panic!("boom");
}

fn survive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let call = || vm.call_value(args[0], Value::UNDEFINED, &[], host);
    let result = catch_unwind(AssertUnwindSafe(call));
    Ok(Value::from_i32(i32::from(result.is_err())))
}

/// `small` runs in the registers that `big` uses for its call. When a panic goes no further than
/// `small`, those of `big` that come after it still have to be there.
#[test]
fn a_caught_panic_leaves_all_callers_their_registers() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    for (name, function) in [
        ("boom", boom as crate::vm::NativeFnPtr),
        ("survive", survive),
    ] {
        let atom = vm.intern(name);
        let function = vm.register_native(atom, function);
        vm.declare_global(atom, function, true);
    }
    let items = "n,".repeat(40);
    let source = format!(
        "const small = () => survive(() => boom());
         const big = (n) => {{ const caught = small(); return [caught, [{items}].length].join() }}; big(1)"
    );
    assert_eq!(engine.eval_script(&source).expect("script"), "1,40");
}

#[test]
fn fused_compare_reloads_after_value_of_allocates() {
    // The gc_zeal build collects before each object, so a shorter loop covers the same path.
    let count = if cfg!(feature = "gc_zeal") { 200 } else { 5000 };
    let source = format!(
        r#"
        var count = 0, o;
        var x = {{ valueOf: function () {{
            for (var i = 0; i < {count}; i++) {{ o = {{ v: i }}; }}
            count++;
            return 10;
        }} }};
        var loops = 0;
        while (x < 5) {{ loops++; }}
        [loops, count, o.v].join();
    "#
    );
    assert_eq!(
        crate::eval_fresh(&source).expect("fused compare"),
        format!("0,1,{}", count - 1)
    );
}

#[test]
fn native_call_reentry_hits_the_depth_limit() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = r#"
        var apply = Function.prototype.apply;
        var list = [apply];
        list.push(list);
        apply.apply(apply, list);
    "#;
    let error = engine
        .eval_script(source)
        .expect_err("unbounded native recursion");
    assert_eq!(error.kind, ErrorKind::RangeError, "{}", error.message);
    assert_eq!(error.message, "Maximum call stack size exceeded");
    assert_eq!(engine.eval_script("1 + 1").expect("recovers"), "2");
}

#[test]
fn huge_array_length_does_not_materialize_dense_elements() {
    let source = r#"
        var a = [];
        a.length = 4294967295;
        [a.length, 0 in a, a[0] === undefined].join();
    "#;
    assert_eq!(
        crate::eval_fresh(source).expect("huge array length"),
        "4294967295,false,true"
    );
}

#[test]
fn sloppy_eval_bindings_survive_collection() {
    let value = crate::eval_fresh("eval('var x = 77'); x").expect("sloppy eval");
    assert_eq!(value, "77");
}

#[test]
fn string_doubling_rejects_rope_overflow() {
    let source = r#"
        var s = "aa";
        for (let i = 0; i < 32; i++) s = s + s;
    "#;
    let error = crate::eval_fresh(source).expect_err("rope overflow");
    assert_eq!(error.kind, ErrorKind::RangeError);
}
