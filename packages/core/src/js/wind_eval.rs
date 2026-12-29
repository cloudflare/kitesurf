use wind::compiler::bytecode::source_text_from_string;
use wind::vm::{NativeFnPtr, PreparedScript, Vm};

/// Compiles and runs owned classic script `src` on one shared `SourceText` allocation.
/// Keeps `text` alive across the call so both compile and spanned runtime errors can read it.
pub(crate) fn eval_owned_script<H, E>(
    vm: &mut Vm,
    host: &mut H,
    src: String,
    url: Option<&str>,
    drain: impl FnOnce(&mut Vm, &mut H, Value) -> Result<(), JsError>,
    on_error: impl FnOnce(&JsError, Option<&str>) -> E,
) -> Result<Value, E>
where
    H: HostHooks<Vm>,
{
    let text = source_text_from_string(src);
    let prepared = match vm.prepare_script_shared(host, &text, url) {
        Ok(prepared) => prepared,
        Err(error) => return Err(on_error(&error, Some(&text))),
    };
    let chunk = match prepared {
        PreparedScript::Value(value) => {
            drop(text);
            return drain(vm, host, value)
                .map(|()| value)
                .map_err(|error| on_error(&error, None));
        }
        PreparedScript::Chunk(chunk) => chunk,
    };
    let outcome = vm
        .run_script_chunk(chunk, host)
        .and_then(|value| drain(vm, host, value).map(|()| value));
    outcome.map_err(|error| on_error(&error, Some(&text)))
}
pub use wind::vm::FUEL_EXHAUSTED_MESSAGE;
    /// Native operations and backward jumps share one allowance, so calling a
    /// builtin cannot bypass it. Set to `u64::MAX` to disable fuel accounting.
        Ok(Self::from_realm_with_host(Realm::new()?, DefaultHost, kind))
        Ok(Self::from_realm_with_host(Realm::new()?, host, kind))
        Self::from_realm_with_host(snapshot.instantiate(), host, kind)
    }

    /// Creates a realm of `kind` over `host` from an existing realm.
    /// The caller owns the realm and its host hooks for this context.
    pub fn from_realm_with_host(realm: Realm, host: H, kind: RealmKind) -> Self {
            realm,
        let outcome = self.run_with_fuel(|ctx| ctx.drain_microtasks_inner(Value::UNDEFINED));
        let steps = self.drain_microtasks_inner(value)?;
        let first = vm.chunks().mark();
            vm.compile_module(&program)?
            vm.compile_script(&program, false)?
    fn drain_microtasks_inner(&mut self, result: Value) -> Result<usize, JsError> {
        let steps = wind::finish_job(&mut self.realm.vm, &mut self.host, result, limit)?;
    #[test]
    fn finalizers_run_after_microtasks_and_can_queue_more() {
        let mut ctx = WindEvalContext::new().expect("context");
        ctx.eval_script(
            "var log = []; var registry = new FinalizationRegistry(held => { \
                log.push(held); queueMicrotask(() => log.push('after')); \
            }); (function () { registry.register({}, 'cleanup'); })();",
        )
        .expect("register");
        ctx.vm_mut().collect_garbage(&mut DefaultHost);
        ctx.eval_script("queueMicrotask(() => log.push('before'))")
            .expect("checkpoint");
        let value = ctx.eval_script("log.join()").expect("log");
        assert_eq!(
            ctx.value_to_string(value).expect("string"),
            "before,cleanup,after"
        );
    }

    #[test]
    fn native_fuel_is_scoped_to_one_evaluation() {
        let mut ctx = WindEvalContext::new().expect("context");
        ctx.set_budget(EvalBudget::limited(1, DEFAULT_MICROTASK_STEPS));
        for _ in 0..2 {
            ctx.eval_script("'a'.repeat(31)").expect("fresh allowance");
        }
        let err = ctx
            .eval_script("'a'.repeat(16); 'x'.repeat(16)")
            .expect_err("spent");
        assert!(is_budget_exhausted(&err));
        assert_eq!(ctx.stats().fuel_used, 1);
    }


    #[test]
    fn eval_owned_script_formats_spanned_runtime_errors_over_64kib_without_functions() {
        let mut ctx = WindEvalContext::new().expect("context");
        let pad = "// filler line for lone-source threshold\n".repeat(1700);
        let url = "https://example.test/large.js";
        let src = format!("{pad}null.x;");
        let before = ctx.vm().chunks().len();
        let formatted = eval_owned_script(
            ctx.vm_mut(),
            &mut DefaultHost,
            src,
            Some(url),
            |_, _, _| Ok(()),
            |error, source| {
                assert!(error.span.is_some());
                match source {
                    Some(text) => FormattedError::at_source(error, text, url),
                    None => FormattedError::from_js_error(error),
                }
            },
        )
        .expect_err("null dereference");
        assert_eq!(formatted.name, "TypeError");
        assert!(formatted.stack.ends_with(&format!("\n    at {url}:1701:1")));
        assert!(ctx.vm().chunks().len() > before);
        for index in before..ctx.vm().chunks().len() {
            let id = ChunkId::new(std::num::NonZeroU32::new((index + 1) as u32).unwrap());
            assert!(ctx.vm().chunk_script_source(id).is_none());
        }
        let mut src_fn = format!("function keep() {{ return 1; }}\n{pad}null.x;");
        src_fn.shrink_to_fit();
        let ptr = src_fn.as_ptr();
        let before_fn = ctx.vm().chunks().len();
        let formatted = eval_owned_script(
            ctx.vm_mut(),
            &mut DefaultHost,
            src_fn,
            Some(url),
            |_, _, _| Ok(()),
            |error, source| {
                assert!(error.span.is_some());
                match source {
                    Some(text) => FormattedError::at_source(error, text, url),
                    None => FormattedError::from_js_error(error),
                }
            },
        )
        .expect_err("null dereference with function");
        assert_eq!(formatted.name, "TypeError");
        assert!(formatted.stack.ends_with(&format!("\n    at {url}:1702:1")));
        assert!(ctx.vm().chunks().len() > before_fn);
        for index in before_fn..ctx.vm().chunks().len() {
            let id = ChunkId::new(std::num::NonZeroU32::new((index + 1) as u32).unwrap());
            assert!(ctx
                .vm()
                .chunk_script_source(id)
                .is_some_and(|text| text.as_ptr() == ptr));
        }
    }
