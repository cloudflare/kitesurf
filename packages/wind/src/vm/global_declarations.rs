// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checks what a script or a global eval declares before any of it takes effect.

use alloc::format;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::error::{ErrorKind, JsError};
use crate::host::{HostHooks, PropDesc};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, Value};

use crate::builtins::with_roots;
use crate::vm::{Vm, property, property_cold};

use super::direct_eval::{already_declared, clear_global_identifier, is_lexical_global};

#[derive(Default)]
pub(super) struct Declarations {
    pub lexicals: Vec<Atom>,
    pub functions: Vec<Atom>,
    pub vars: Vec<Atom>,
}

#[optimize(size)]
fn declaration_at(code: &[u32], pc: usize) -> Option<(ExtOp, bool, u16)> {
    let word = *code.get(pc)?;
    if decode_op(word) != Opcode::Ext {
        return None;
    }
    let op = ExtOp::from_byte(decode_a(word))?;
    matches!(op, ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex)
        .then(|| (op, decode_bx(word) == 1, code[pc + 1] as u16))
}

/// Checks all declarations of the running script when `pc` is the first of them.
#[optimize(size)]
pub(super) fn check_script(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    pc: usize,
) -> Result<(), JsError> {
    let (name, names) = {
        let Ok(body) = vm.chunk_body(chunk) else {
            return Ok(());
        };
        if pc >= 2 && declaration_at(&body.code, pc - 2).is_some() {
            return Ok(());
        }
        let mut names = Declarations::default();
        let mut next = pc;
        while let Some((op, function, atom)) = declaration_at(&body.code, next) {
            next += 2;
            let Some(&atom) = body.atoms().get(usize::from(atom)) else {
                continue;
            };
            if op == ExtOp::DeclareGlobalLex {
                names.lexicals.push(atom);
            } else if function {
                names.functions.push(atom);
            } else {
                names.vars.push(atom);
            }
        }
        (body.name, names)
    };
    // Linking has already created the bindings of a module, under names of their own.
    if vm.atoms.resolve(name) == Some("module") {
        return Ok(());
    }
    check(vm, host, &names)
}

#[optimize(size)]
pub(super) fn check(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    names: &Declarations,
) -> Result<(), JsError> {
    let Some(global) = vm.global_object.filter(|_| !vm.installing_builtins) else {
        return Ok(());
    };
    for &atom in &names.lexicals {
        let own = own_descriptor(vm, host, global, atom)?;
        let fixed = own.is_some_and(|desc| desc.configurable == Some(false));
        if fixed || is_lexical_global(vm, atom) {
            return Err(already_declared(vm, atom));
        }
    }
    for &atom in names.functions.iter().chain(&names.vars) {
        if is_lexical_global(vm, atom) {
            return Err(already_declared(vm, atom));
        }
    }
    let extensible = vm.heap.header(global).is_extensible();
    for &atom in &names.functions {
        let allowed = match own_descriptor(vm, host, global, atom)? {
            None => extensible,
            Some(desc) if desc.configurable == Some(true) => true,
            Some(desc) => desc.writable == Some(true) && desc.enumerable == Some(true),
        };
        if !allowed {
            return Err(cannot_declare(vm, "function", atom));
        }
    }
    for &atom in &names.vars {
        if !extensible && own_descriptor(vm, host, global, atom)?.is_none() {
            return Err(cannot_declare(vm, "variable", atom));
        }
    }
    Ok(())
}

/// Creates the property of a global function. It replaces a getter or an attribute of a property
/// that may be redefined, unlike a `var`, which leaves an existing property alone.
#[optimize(size)]
pub(super) fn define_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    global: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
) -> Result<(), JsError> {
    let own = own_descriptor(vm, host, global, atom)?;
    if own.is_none_or(|desc| desc.configurable == Some(true)) {
        let value = Value::UNDEFINED;
        let configurable = flags.contains(PropertyFlags::CONFIGURABLE);
        let desc = PropDesc::data(value, true, true, configurable);
        if define_on_window(vm, host, global, atom, &desc)?.is_none() {
            property_cold::define_data_property(vm, host, global, atom, value, flags)?;
        }
        clear_global_identifier(vm, atom);
    }
    Ok(())
}

/// JavaScript language built-ins that Wind installs on its own global. Hiding the host's
/// copies keeps V8's intrinsics off the global prototype that page code can reach.
#[rustfmt::skip]
pub fn is_language_global(name: &str) -> bool {
    matches!(
        name,
        "Object" | "Function" | "Array" | "String" | "Number" | "Boolean" | "Symbol" | "BigInt"
        | "Math" | "JSON" | "Reflect" | "Proxy" | "Promise" | "Date" | "RegExp" | "Map" | "Set"
        | "WeakMap" | "WeakSet" | "WeakRef" | "FinalizationRegistry" | "Iterator"
        | "ArrayBuffer" | "SharedArrayBuffer" | "DataView" | "Atomics" | "Intl"
        | "Int8Array" | "Uint8Array" | "Uint8ClampedArray" | "Int16Array" | "Uint16Array"
        | "Int32Array" | "Uint32Array" | "Float16Array" | "Float32Array" | "Float64Array"
        | "BigInt64Array" | "BigUint64Array"
        | "Error" | "TypeError" | "RangeError" | "ReferenceError" | "SyntaxError" | "EvalError"
        | "URIError" | "AggregateError" | "SuppressedError" | "DisposableStack"
        | "AsyncDisposableStack"
        | "parseInt" | "parseFloat" | "isNaN" | "isFinite"
        | "encodeURI" | "encodeURIComponent" | "decodeURI" | "decodeURIComponent"
        | "escape" | "unescape" | "eval" | "globalThis" | "undefined" | "NaN" | "Infinity"
    )
}

#[optimize(size)]
fn stays_on_wind_global(vm: &Vm, atom: Atom) -> bool {
    vm.atoms.resolve(atom).is_some_and(|name| {
        matches!(name, "window" | "self")
            || crate::module::namespace::is_module_slot(name)
            || is_language_global(name)
    })
}

/// Roots the values a descriptor holds, for the page code that defining it can run.
fn root_desc(vm: &mut Vm, desc: &PropDesc) {
    for field in [desc.value, desc.get, desc.set].into_iter().flatten() {
        vm.root_temp(field);
    }
}

/// Declares a `var` or function on the page's window with script or eval configurability.
/// Returns `false` when the binding stays on Wind's own global object.
#[optimize(size)]
pub(super) fn declare_on_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    function: bool,
    configurable: bool,
) -> Result<bool, JsError> {
    let on_window = vm
        .global_object
        .filter(|&global| property::is_window_backed(vm, global, atom))
        .and_then(|global| vm.heap.header(global).proto);
    // `var self = this` must not replace objects the page runtime reaches by these names.
    // Language globals and module slots also remain owned by Wind's global object.
    let own = stays_on_wind_global(vm, atom);
    let Some(window) = on_window.filter(|_| !own).map(Value::from_object) else {
        return Ok(false);
    };
    with_roots(vm, |vm| -> Result<(), JsError> {
        vm.root_temp(window);
        let key = property::atom_key_value(vm, atom);
        vm.root_temp(key);
        let value = match property::get_own_property_desc(vm, host, window, key)? {
            None => Some(Value::UNDEFINED),
            Some(desc) if function && desc.configurable == Some(true) => Some(Value::UNDEFINED),
            Some(desc) => {
                root_desc(vm, &desc);
                let refuses = match desc.get.or(desc.set) {
                    Some(_) => desc.set.is_none_or(|set| set.is_undefined()),
                    None => desc.writable == Some(false),
                };
                // A page may replace a read-only attribute such as `screen` with its own var.
                // Keep its current value so an uninitialized `var` preserves the getter result.
                if refuses && desc.configurable == Some(true) {
                    Some(property::get_property(vm, host, window, atom)?)
                } else {
                    None
                }
            }
        };
        if let Some(value) = value {
            vm.root_temp(value);
            let desc = PropDesc::data(value, true, true, configurable);
            crate::vm::define_own_property(vm, host, window, key, &desc)?;
        }
        Ok(())
    })?;
    clear_global_identifier(vm, atom);
    Ok(true)
}

/// Defines an own property on the page's window for a definition on the Wind global.
/// Returns `None` when the property stays on the Wind global.
#[optimize(size)]
pub(crate) fn define_on_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> Result<Option<bool>, JsError> {
    if vm.global_object != Some(id)
        || !property::is_window_backed(vm, id, atom)
        || stays_on_wind_global(vm, atom)
    {
        return Ok(None);
    }
    let Some(window) = vm.heap.header(id).proto.map(Value::from_object) else {
        return Ok(None);
    };
    let defined = with_roots(vm, |vm| -> Result<bool, JsError> {
        vm.root_temp(window);
        let key = property::atom_key_value(vm, atom);
        vm.root_temp(key);
        root_desc(vm, desc);
        crate::vm::define_own_property(vm, host, window, key, desc)
    })?;
    if defined {
        super::direct_eval::sync_global_definition(vm, id, atom);
    }
    Ok(Some(defined))
}

/// Deletes a window-backed global property directly on the host window prototype.
/// Returns `None` when the property belongs on Wind's own global object.
#[optimize(size)]
pub(crate) fn delete_on_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Result<Option<bool>, JsError> {
    if vm.global_object != Some(id)
        || !property::is_window_backed(vm, id, atom)
        || stays_on_wind_global(vm, atom)
    {
        return Ok(None);
    }
    let Some(proto) = vm.heap.header(id).proto else {
        return Ok(None);
    };
    let handle = vm.heap.header(proto).host_handle();
    let deleted = with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(proto));
        let key = property::atom_key_value(vm, atom);
        vm.root_temp(key);
        host.host_delete_prop(vm, handle, key)
    })?;
    Ok(Some(deleted))
}

#[optimize(size)]
fn own_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    global: ObjectId,
    atom: Atom,
) -> Result<Option<PropDesc>, JsError> {
    let key = property::atom_key_value(vm, atom);
    if let Some(desc) = property::get_own_property_desc(vm, host, Value::from_object(global), key)?
    {
        return Ok(Some(desc));
    }
    if !property::is_window_backed(vm, global, atom) || stays_on_wind_global(vm, atom) {
        return Ok(None);
    }
    let Some(window) = vm.heap.header(global).proto.map(Value::from_object) else {
        return Ok(None);
    };
    with_roots(vm, |vm| {
        vm.root_temp(window);
        let key = property::atom_key_value(vm, atom);
        vm.root_temp(key);
        property::get_own_property_desc(vm, host, window, key)
    })
}

#[optimize(size)]
fn cannot_declare(vm: &Vm, what: &str, atom: Atom) -> JsError {
    let name = vm.atoms.resolve(atom).unwrap_or_default();
    JsError::new(
        ErrorKind::TypeError,
        format!("Cannot declare global {what} '{name}'"),
    )
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use crate::eval_fresh;

    #[test]
    fn indirect_eval_keeps_its_own_bindings_alive() {
        let source = "var out = [], run = eval, get, get2, bump; \
            out.push(run('let a = 4; (function () { return a; })')()); \
            out.push(run('const b = { v: 1 }; () => b.v')()); \
            out.push(run('\"use strict\"; var c = 5; (function () { return c; })')()); \
            run('let n = 1; bump = () => ++n'); bump(); out.push(bump()); \
            run('let d = 1; get = () => d'); run('let d = 2; get2 = () => d'); \
            out.push(get(), get2(), typeof a, typeof c); \
            run('var e = 1; function f() { return e; }'); e = 3; out.push(f(), delete globalThis.e); \
            out.join()";
        let expected = "4,1,5,3,1,2,undefined,undefined,3,true";
        assert_eq!(eval_fresh(source).expect("eval"), expected);
    }

    #[test]
    fn indirect_eval_sees_the_global_this() {
        let source = "function f() { return [(0, eval)('this;'), (0, eval)('(() => this)()'), \
                (0, eval)('\"use strict\"; let a = 1; this'), eval('this')]; } \
            f.call('own').map((v) => v === globalThis).join()";
        assert_eq!(eval_fresh(source).expect("this"), "true,true,true,false");
    }

    #[test]
    fn conflicting_declarations_change_nothing() {
        let source = "let x = 1; var y = 2; var out = []; \
            for (const code of ['var q; var x;', 'var q; function x() {}']) \
                try { (0, eval)(code); } catch (e) { out.push(e.name, typeof q); } \
            out.push(x); out.join()";
        let expected = "SyntaxError,undefined,SyntaxError,undefined,1";
        assert_eq!(eval_fresh(source).expect("conflict"), expected);
    }

    #[test]
    fn later_scripts_respect_earlier_declarations() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.eval_value("let x = 1; var y = 2; Object.defineProperty(this, 'g', { get() { return 1; }, configurable: true })").expect("first");
        for source in ["var x", "let x", "let y", "function x() {}", "let q = 1, y"] {
            let error = engine.eval_value(source).expect_err(source);
            assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError, "{source}");
        }
        let kinds = engine.eval_value("var y; function g() {} typeof q + typeof g + y");
        let text = kinds.expect("second").as_string().expect("text");
        let text = engine.realm.vm.heap.strings.to_rust_string_lossy(text);
        assert_eq!(text, "undefinedfunction2");
    }

    #[test]
    fn other_scripts_cannot_change_a_constant_or_use_it_too_early() {
        let mut engine = crate::Engine::new().expect("engine");
        for (source, expected) in [
            (
                "const c = 1; let l = 1; class K {} \
                 const attempt = (f) => { try { return f() } catch (e) { return e.name } }; \
                 const early = () => { late = 1; return late }; 0",
                "0",
            ),
            (
                "const set = (v) => { c = v }; [attempt(() => { c = 2 }), attempt(() => set(3)), \
                 attempt(() => set(4)), c].join()",
                "TypeError,TypeError,TypeError,1",
            ),
            (
                "let caught; try { c = 5 } catch (e) { caught = e.name } [caught, c].join()",
                "TypeError,1",
            ),
            (
                "l = 2; K = 3; const up = () => ++l; up(); up(); [l, K].join()",
                "4,3",
            ),
            (
                "const first = attempt(early); let late = 2; [first, late, early()].join()",
                "ReferenceError,2,1",
            ),
            ("Object.preventExtensions(globalThis); 0", "0"),
            (
                "const sealed = 7; [sealed, attempt(() => { sealed = 8 })].join()",
                "7,TypeError",
            ),
        ] {
            assert_eq!(
                engine.eval_script(source).expect(source),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn inherited_setters_do_not_create_globals() {
        let source = "var log = []; \
            Object.defineProperty(Object.prototype, 'p', { set(v) { log.push(v); }, get() { return 7; }, configurable: true }); \
            p = 1; log.push(p, globalThis.hasOwnProperty('p')); log.join()";
        assert_eq!(eval_fresh(source).expect("setter"), "1,7,false");
    }

    #[test]
    fn language_globals_stay_on_the_wind_global() {
        use crate::atom::Atom;
        use crate::host::{HostHandle as H, HostHooks, PropDesc};
        use crate::value::Value;
        use crate::vm::Vm;

        type R<T> = Result<T, crate::error::JsError>;
        struct Window;
        impl HostHooks<Vm> for Window {
            fn host_get_own_prop_desc(
                &mut self,
                _: &mut Vm,
                _: H,
                _: Value,
            ) -> R<Option<PropDesc>> {
                Ok(None)
            }
            fn host_has_prop(&mut self, _: &mut Vm, _: H, _: Value) -> R<bool> {
                Ok(false)
            }
            fn host_set_prop(&mut self, _: &mut Vm, _: H, _: Value, _: Atom, _: Value) -> R<bool> {
                Ok(false)
            }
            fn host_define_own_prop(&mut self, _: &mut Vm, _: H, _: Value, _: PropDesc) -> R<bool> {
                Ok(true)
            }
        }
        fn eval(vm: &mut Vm, host: &mut Window, source: &str) -> String {
            let value = vm.eval_source(source, host).expect(source);
            let id = value.as_string().expect("string result");
            vm.heap.strings.to_rust_string_lossy(id)
        }
        assert!(super::is_language_global("Promise"));
        assert!(!super::is_language_global("WebAssembly"));
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let window = vm.alloc_host_object(H::new(7), false);
        vm.root_temp(window);
        let global = vm.global_object.expect("global");
        let mut header = vm.heap.header(global);
        header.proto = window.as_object();
        vm.heap.set_header(global, &header);
        let mut host = Window;
        let promise = vm.atoms.intern("Promise");
        assert!(super::stays_on_wind_global(vm, promise));
        let page_var = vm.atoms.intern("pageVar");
        assert!(!super::stays_on_wind_global(vm, page_var));
        let deleted = "delete globalThis.Promise; 'ok'";
        eval(vm, &mut host, deleted);
        let data = "delete globalThis.Promise; \
            Object.defineProperty(globalThis, 'Promise', \
            { value: 7, writable: true, configurable: true }); \
            String(globalThis.Promise)";
        assert_eq!(eval(vm, &mut host, data), "7");
        let accessor = "delete globalThis.Promise; \
            Object.defineProperty(globalThis, 'Promise', \
            { get() { return 9; }, configurable: true }); String(Promise)";
        assert_eq!(eval(vm, &mut host, accessor), "9");
        eval(vm, &mut host, deleted);
        let declared = "var Promise = function Polyfill() {}; \
            [Promise === globalThis.Promise, typeof Promise].join()";
        assert_eq!(eval(vm, &mut host, declared), "true,function");
    }

    #[test]
    fn window_backed_global_declarations_and_deletion() {
        use alloc::collections::BTreeMap;
        use alloc::string::String;
        use crate::atom::Atom;
        use crate::builtins::with_roots;
        use crate::error::JsError;
        use crate::host::{HostHandle as H, HostHooks, PropDesc};
        use crate::value::{ObjectId, Value};
        use crate::vm::Vm;

        type R<T> = Result<T, JsError>;
        #[derive(Default)]
        struct Window {
            props: BTreeMap<String, PropDesc>,
        }
        fn key_name(vm: &Vm, key: Value) -> String {
            let id = key.as_string().expect("string key");
            vm.heap.strings.to_rust_string_lossy(id)
        }
        impl HostHooks<Vm> for Window {
            fn host_get_prop(&mut self, vm: &mut Vm, _: H, _: Value, key: Atom) -> R<Value> {
                let name = String::from(vm.atoms.resolve(key).unwrap_or(""));
                let value = self.props.get(&name).and_then(|desc| desc.value);
                Ok(value.unwrap_or(Value::UNDEFINED))
            }
            fn host_set_prop(
                &mut self,
                vm: &mut Vm,
                _: H,
                _: Value,
                key: Atom,
                value: Value,
            ) -> R<bool> {
                let name = String::from(vm.atoms.resolve(key).unwrap_or(""));
                let _ = vm.module_roots.add(value);
                match self.props.get_mut(&name) {
                    Some(desc) => {
                        if desc.writable == Some(false) || desc.get.is_some() || desc.set.is_some()
                        {
                            return Ok(false);
                        }
                        desc.value = Some(value);
                    }
                    None => {
                        self.props
                            .insert(name, PropDesc::data(value, true, true, true));
                    }
                }
                Ok(true)
            }
            fn host_get_own_prop_desc(
                &mut self,
                vm: &mut Vm,
                _: H,
                key: Value,
            ) -> R<Option<PropDesc>> {
                let name = key_name(vm, key);
                Ok(self.props.get(&name).copied())
            }
            fn host_has_prop(&mut self, vm: &mut Vm, _: H, key: Value) -> R<bool> {
                let name = key_name(vm, key);
                Ok(self.props.contains_key(&name))
            }
            fn host_delete_prop(&mut self, vm: &mut Vm, _: H, key: Value) -> R<bool> {
                let name = key_name(vm, key);
                match self.props.get(&name) {
                    Some(desc) if desc.configurable != Some(true) => return Ok(false),
                    Some(_) => {}
                    None => return Ok(true),
                }
                self.props.remove(&name);
                Ok(true)
            }
            fn host_define_own_prop(
                &mut self,
                vm: &mut Vm,
                _: H,
                key: Value,
                desc: PropDesc,
            ) -> R<bool> {
                let name = key_name(vm, key);
                if let Some(old) = self.props.get(&name)
                    && old.configurable != Some(true)
                {
                    return Ok(false);
                }
                for field in [desc.value, desc.get, desc.set].into_iter().flatten() {
                    let _ = vm.module_roots.add(field);
                }
                self.props.insert(name, desc);
                Ok(true)
            }
            fn host_get_proto(&mut self, _: &mut Vm, _: H) -> R<Option<ObjectId>> {
                Ok(None)
            }
        }
        fn eval(vm: &mut Vm, host: &mut Window, source: &str) -> String {
            let value = vm
                .eval_source(source, host)
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            with_roots(vm, |vm| {
                vm.root_temp(value);
                let text = crate::vm::ops::to_string_value_with_host(vm, host, value)
                    .expect("string result");
                let id = text.as_string().expect("string value");
                Ok(vm.heap.strings.to_rust_string_lossy(id))
            })
            .expect("string result")
        }
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let window = vm.alloc_host_object(H::new(7), false);
        vm.root_temp(window);
        let window_id = window.as_object().expect("window object");
        let global = vm.global_object.expect("global");
        let mut header = vm.heap.header(global);
        header.proto = Some(window_id);
        vm.heap.set_header(global, &header);
        let window_atom = vm.atoms.intern("__window");
        vm.declare_global(window_atom, Value::from_object(window_id), true);
        let mut host = Window::default();

        assert_eq!(eval(vm, &mut host, "var a = 1; 0"), "0");
        let check = eval(
            vm,
            &mut host,
            "(() => { const d = Object.getOwnPropertyDescriptor(globalThis, 'a'); \
                const strictDelete = (() => { 'use strict'; try { delete globalThis.a; \
                return 'no' } catch (e) { return e.name } })(); \
                return [d.configurable, delete a, delete globalThis.a, strictDelete, a].join(); })()",
        );
        assert_eq!(check, "false,false,false,TypeError,1");
        let error = vm.eval_source("let a = 2;", &mut host).expect_err("let a");
        assert_eq!(error.kind, crate::error::ErrorKind::SyntaxError);

        assert_eq!(eval(vm, &mut host, "function f() { return 1; } 0"), "0");
        let check = eval(
            vm,
            &mut host,
            "(() => { const d = Object.getOwnPropertyDescriptor(globalThis, 'f'); \
                return [d.configurable, delete f, delete globalThis.f, f()].join(); })()",
        );
        assert_eq!(check, "false,false,false,1");

        let define = "Object.defineProperty(globalThis, 'x1', \
            { value: 1, configurable: true, writable: true, enumerable: false }); 0";
        assert_eq!(eval(vm, &mut host, define), "0");
        assert_eq!(eval(vm, &mut host, "var x1 = 2; 0"), "0");
        let check = eval(
            vm,
            &mut host,
            "(() => { const d = Object.getOwnPropertyDescriptor(globalThis, 'x1'); \
                const before = [x1, d.enumerable, d.configurable].join(); \
                const del = delete globalThis.x1; let read; \
                try { read = x1 } catch (e) { read = e.name } \
                return [before, del, typeof x1, read].join(); })()",
        );
        assert_eq!(check, "2,false,true,true,undefined,ReferenceError");

        assert_eq!(eval(vm, &mut host, "globalThis.f2 = 1; 0"), "0");
        assert_eq!(eval(vm, &mut host, "function f2() { return 2; } 0"), "0");
        let check = eval(
            vm,
            &mut host,
            "(() => { const d = Object.getOwnPropertyDescriptor(globalThis, 'f2'); \
                return [f2(), d.configurable, delete globalThis.f2].join(); })()",
        );
        assert_eq!(check, "2,false,false");

        let evals = "eval('var e = 1'); function re() { return e; } re(); re(); 0";
        assert_eq!(eval(vm, &mut host, evals), "0");
        let ef = "eval('function ef() { return 3; }'); \
            function ref() { return ef(); } ref(); ref(); 0";
        assert_eq!(eval(vm, &mut host, ef), "0");
        let check = eval(
            vm,
            &mut host,
            "(() => { const de = Object.getOwnPropertyDescriptor(globalThis, 'e'); \
                const def = Object.getOwnPropertyDescriptor(globalThis, 'ef'); \
                const delE = delete e; const delEf = delete ef; \
                const call = (f) => { try { return String(f()) } catch (e) { return e.name } }; \
                return [de.configurable, def.configurable, delE, delEf, typeof e, \
                typeof ef, call(re), call(ref)].join(); })()",
        );
        assert_eq!(
            check,
            "true,true,true,true,undefined,undefined,ReferenceError,ReferenceError"
        );

        let setup = "globalThis.g = 1; function rg() { return g; } rg(); rg(); 0";
        assert_eq!(eval(vm, &mut host, setup), "0");
        for delete in [
            "delete globalThis.g",
            "delete globalThis['g']",
            "Reflect.deleteProperty(globalThis, 'g')",
            "delete __window.g",
        ] {
            assert_eq!(eval(vm, &mut host, "globalThis.g = 1; rg(); rg(); 0"), "0");
            eval(vm, &mut host, delete);
            let check = eval(
                vm,
                &mut host,
                "(() => { const call = (f) => { try { return String(f()) } \
                    catch (e) { return e.name } }; return [call(rg), call(() => g)].join(); })()",
            );
            assert_eq!(check, "ReferenceError,ReferenceError", "{delete}");
        }
    }
}
