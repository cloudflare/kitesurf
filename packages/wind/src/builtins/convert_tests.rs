    let mut realm = Realm::with_proposals().expect("realm");

#[test]
fn to_text_uses_the_passed_host_for_host_objects() {
    use crate::host::{HostHandle, HostHooks};
    use crate::realm::Realm;
    use crate::value::Value;
    use crate::vm::Vm;
    struct ProbeHost {
        gets: usize,
    }
    impl HostHooks<Vm> for ProbeHost {
        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            self.gets += 1;
            Ok(Value::UNDEFINED)
        }
    }
    let realm = Realm::new().expect("realm");
    let mut vm = realm.vm;
    let object = vm.alloc_host_object(HostHandle::new(1), false);
    let mut host = ProbeHost { gets: 0 };
    let error = crate::builtins::to_text(&mut vm, &mut host, object).expect_err("no primitive");
    assert!(error.message.contains("primitive"), "{}", error.message);
    assert!(host.gets >= 1, "the passed host was consulted");
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
#[derive(Clone, Copy)]
enum ProbeResult {
    Number(i32),
    Float(f64),
    Text(&'static str),
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
struct ConversionHost {
    callable: Value,
    result: Value,
    primitive_gets: usize,
    conversions: usize,
    other_gets: usize,
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
impl HostHooks<Vm> for ConversionHost {
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        if key == Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE) {
            self.primitive_gets += 1;
            Ok(self.callable)
        } else {
            self.other_gets += 1;
            Ok(Value::UNDEFINED)
        }
    }

    fn host_call(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        self.conversions += 1;
        Ok(self.result)
    }
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
fn conversion_result(vm: &mut Vm, result: ProbeResult) -> Value {
    match result {
        ProbeResult::Number(value) => Value::from_i32(value),
        ProbeResult::Float(value) => Value::from_number(value),
        ProbeResult::Text(text) => crate::builtins::sval(vm, text),
    }
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
fn assert_single_conversion(source: &str, result: ProbeResult, expected: &str) {
    let mut realm = Realm::with_proposals().expect("realm");
    let callable = realm.vm.alloc_host_object(HostHandle::new(51), true);
    realm.vm.root_temp(callable);
    realm.vm.root_temp(object);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let result = conversion_result(&mut realm.vm, result);
    realm.vm.root_temp(result);
    let mut host = ConversionHost {
        callable,
        result,
        primitive_gets: 0,
        conversions: 0,
        other_gets: 0,
    };
    let value = realm.vm.eval_source(source, &mut host).expect(source);
    assert_eq!(
        host.primitive_gets, 1,
        "{source}: ToPrimitive looked up once"
    );
    assert_eq!(host.conversions, 1, "{source}: conversion ran once");
    let text = crate::builtins::to_text(&mut realm.vm, &mut crate::DefaultHost, value)
        .expect("result text");
    assert_eq!(text, expected, "{source}");
}

#[cfg(all(feature = "local-date-parse", feature = "local-uri"))]
#[test]
fn every_builtin_group_converts_a_host_object_once() {
    assert_single_conversion("/x/.test(hostObj)", ProbeResult::Text("x"), "true");
    assert_single_conversion(
        "new Error(hostObj).message",
        ProbeResult::Text("boom"),
        "boom",
    );
    assert_single_conversion("Date.parse(hostObj)", ProbeResult::Text("x"), "NaN");
    assert_single_conversion(
        "JSON.isRawJSON(JSON.rawJSON(hostObj))",
        ProbeResult::Text("1"),
        "true",
    );
    assert_single_conversion(
        "Symbol.for(hostObj).description",
        ProbeResult::Text("key"),
        "key",
    );
    assert_single_conversion("\"abc\".includes(hostObj)", ProbeResult::Text("b"), "true");
    assert_single_conversion("Number(hostObj)", ProbeResult::Number(7), "7");
    assert_single_conversion("Math.floor(hostObj)", ProbeResult::Float(7.5), "7");
    assert_single_conversion(
        "Array.from({ length: hostObj }).length",
        ProbeResult::Number(2),
        "2",
    );
    assert_single_conversion("Uint8Array.of(hostObj)[0]", ProbeResult::Number(2), "2");
    #[cfg(feature = "intl")]
    assert_single_conversion(
        "new Intl.NumberFormat(\"en\", { style: hostObj }).format(1)",
        ProbeResult::Text("decimal"),
        "1",
    );
    #[cfg(feature = "temporal")]
    assert_single_conversion(
        "Temporal.Duration.from({ days: hostObj }).days",
        ProbeResult::Number(2),
        "2",
    );
    assert_single_conversion(
        "encodeURIComponent(hostObj)",
        ProbeResult::Text("a b"),
        "a%20b",
    );
}
