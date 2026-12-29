use super::{MagicNativeFnPtr, NativeFnPtr, Vm, get_property};
#[optimize(size)]
    pub magic: u16,
    pub magic_fn: Option<MagicNativeFnPtr>,
    /// Calls the function, using the magic tag when the entry has one.
    #[optimize(size)]
    pub fn invoke(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        match self.magic_fn {
            Some(magic) => magic(vm, host, this, args, self.magic),
            None => (self.func)(vm, host, this, args),
        }
    }

    #[inline(always)]
    #[optimize(size)]
        match self.invoke(vm, host, this, args) {
    #[optimize(size)]
#[optimize(size)]
#[optimize(size)]
#[optimize(size)]
#[optimize(size)]
        proto: Option<ObjectId>,

        fn host_get_own_prop_desc(
            &mut self,
            _vm: &mut Vm,
            _handle: HostHandle,
            _key: Value,
        ) -> Result<Option<crate::host::PropDesc>, JsError> {
            Ok(None)
        }

        fn host_get_proto(
            &mut self,
            _vm: &mut Vm,
            _handle: HostHandle,
        ) -> Result<Option<ObjectId>, JsError> {
            Ok(self.proto)
        }
    #[test]
    fn awaiting_a_host_promise_subscribes_through_the_host() {
        let mut realm = Realm::new().expect("realm");
        let mut host = BuiltinHost::default();
        let promise_atom = realm.vm.atoms.intern("Promise");
        let promise = realm
            .vm
            .global_binding(promise_atom)
            .expect("promise")
            .value;
        let proto_atom = realm.vm.atoms.intern("prototype");
        let promise_proto = get_property(&mut realm.vm, &mut host, promise, proto_atom)
            .expect("prototype")
            .as_object()
            .expect("prototype object");
        host.proto = Some(promise_proto);
        let object = realm.vm.alloc_host_object(HostHandle::new(9), false);
        let atom = realm.vm.atoms.intern("h");
        realm.vm.declare_global(atom, object, true);
        realm
            .eval_value("async function f() { await h; } f();", &mut host)
            .expect("setup");
        assert_eq!(host.calls.len(), 0, "host promise is wrapped before then");
        crate::builtins::promise::drain_microtasks(&mut realm.vm, &mut host, 64).expect("drain");
        assert_eq!(host.calls, ["Promise.then/2"]);
    }

