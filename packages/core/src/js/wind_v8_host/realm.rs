    vm.enable_lazy_compilation(Vm::DEFAULT_LAZY_MIN_BYTES);
pub(crate) fn build_realm(frame: Option<JsValue>) -> Result<RealmHandle, RuntimeError> {
    let is_frame = frame.is_some();
    // Kick interpreter tier-up here because top-level pages pop PREPARED from the
    // build-time realm image without calling RealmSnapshot::build_with.
    realm.vm.prime_interpreter();
    let mut host = WindBridgeHost::new(backend);
    let vm = &mut realm.vm;
    // Host APIs must be inherited, not own properties: polyfills inspect the descriptor
    // before shadowing a platform method, and must not replace the platform's copy.
    let platform = vm
        .alloc_host_object(HostHandle::new(handle), false)
        .as_object()
        .expect("a host wrapper is an object");
    shared.borrow_mut().wind_objs.insert(handle, platform);
    let mut header = vm.heap.header(global);
    header.proto = Some(platform);
    vm.heap.set_header(global, &header);
    if is_frame {
        let value = Value::from_object(global);
        for name in ["window", "self"] {
            let atom = vm.atoms.intern(name);
            wind::vm::set_property(vm, &mut host, value, atom, value, true)
                .map_err(|error| RuntimeError::from_js(&error, None, None))?;
        }
    vm.pin_bootstrap_atoms();
/// Compiles and runs owned classic script `source` in `vm`, dropping it before execution.
/// Drains microtasks afterwards so CDP and call entrypoints see settled synchronous work.
pub(crate) fn eval_source_in_owned(
    source: String,
    let value = vm.eval_source_named_owned(host, source, url)?;
    drain_in(vm, host, value)?;
pub(crate) fn drain_in(
    vm: &mut Vm,
    host: &mut WindBridgeHost<V8Host>,
    result: Value,
) -> Result<usize, JsError> {
    wind::finish_job(vm, host, result, MICROTASK_STEPS)
