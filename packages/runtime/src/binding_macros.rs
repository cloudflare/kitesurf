// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Declarative JS↔Rust binding traits (`FromJs`/`IntoJs`), table-driven `MagicNativeFnPtr`
//! attribute reflections, and the `wind_interface!` macro for exposing Wave/DOM types to Wind.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{MagicNativeFnPtr, Vm};

use crate::state::{WaveWindState, install_data, make_js_array, type_error, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::WaveElement;

// ---------------------------------------------------------------------------
// FromJs / IntoJs conversion traits (analogous to workerd JSG TypeWrapper<T>)
// ---------------------------------------------------------------------------

/// Converts a Wind JS `Value` to a Rust value using WebIDL coercion rules.
pub trait FromJs: Sized {
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError>;
}

/// Converts a Rust return value into a Wind JS `Value`.
pub trait IntoJs {
    fn into_js(self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError>;
}

/// Extracts argument `index` (or `undefined`) and coerces it with `FromJs`.
#[inline]
pub fn from_js_arg<T: FromJs>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<T, JsError> {
    let val = args.get(index).copied().unwrap_or(Value::UNDEFINED);
    T::from_js(vm, host, val)
}

/// Unwraps a DOM `NodeId` receiver (`this`), throwing `TypeError` on illegal invocation.
#[inline]
pub fn unwrap_this_node(vm: &Vm, this: Value) -> Result<NodeId, JsError> {
    WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))
}

/// Converts a JS `Value` to boolean per ECMAScript `ToBoolean`.
#[inline]
pub fn js_to_bool(vm: &Vm, value: Value) -> bool {
    if value.is_nullish() {
        return false;
    }
    if let Some(b) = value.as_bool() {
        return b;
    }
    if let Some(i) = value.as_i32() {
        return i != 0;
    }
    if let Some(n) = value.as_f64() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(sid) = value.as_string() {
        return vm.heap.string_len(sid) != 0;
    }
    true
}

/// Coerces a JS value to a Rust `String` with a zero-copy flat-ASCII fast path.
pub fn js_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<String, JsError> {
    if let Some(sid) = value.as_string() {
        if let Some(s) = vm.heap.string_ascii(sid) {
            return Ok(s.to_owned());
        }
        return Ok(vm.heap.string_lossy(sid).unwrap_or_default());
    }
    if let Some(i) = value.as_i32() {
        return Ok(i.to_string());
    }
    if let Some(n) = value.as_f64() {
        return Ok(wind::builtins::number_ops::number_to_string(n, 10));
    }
    if value.is_undefined() {
        return Ok("undefined".to_owned());
    }
    if value.is_null() {
        return Ok("null".to_owned());
    }
    if let Some(b) = value.as_bool() {
        return Ok(if b { "true" } else { "false" }.to_owned());
    }
    let atom = vm.intern("String");
    if let Some(binding) = vm.global_binding(atom)
        && wind::vm::is_callable(vm, binding.value)
    {
        let res = vm.call_value(binding.value, Value::UNDEFINED, &[value], host)?;
        if let Some(sid) = res.as_string() {
            return Ok(vm.heap.string_lossy(sid).unwrap_or_default());
        }
    }
    Ok(with_js_str(vm, value, |s| s.to_owned()))
}

/// Coerces a JS value to an `f64` number.
pub fn js_to_f64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<f64, JsError> {
    if let Some(i) = value.as_i32() {
        return Ok(f64::from(i));
    }
    if let Some(n) = value.as_f64() {
        return Ok(n);
    }
    if let Some(b) = value.as_bool() {
        return Ok(if b { 1.0 } else { 0.0 });
    }
    if value.is_null() {
        return Ok(0.0);
    }
    if value.is_undefined() {
        return Ok(f64::NAN);
    }
    let text = js_to_string(vm, host, value)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(0.0);
    }
    Ok(trimmed.parse::<f64>().unwrap_or(f64::NAN))
}

impl FromJs for Value {
    #[inline]
    fn from_js(_vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        Ok(value)
    }
}

impl FromJs for String {
    #[inline]
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        js_to_string(vm, host, value)
    }
}

impl FromJs for Option<String> {
    #[inline]
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        if value.is_nullish() {
            return Ok(None);
        }
        Ok(Some(js_to_string(vm, host, value)?))
    }
}

impl FromJs for bool {
    #[inline]
    fn from_js(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        Ok(js_to_bool(vm, value))
    }
}

impl FromJs for f64 {
    #[inline]
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        js_to_f64(vm, host, value)
    }
}

impl FromJs for i32 {
    #[inline]
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        let n = js_to_f64(vm, host, value)?;
        if !n.is_finite() || n == 0.0 {
            return Ok(0);
        }
        Ok(n.trunc() as i64 as i32)
    }
}

impl FromJs for u32 {
    #[inline]
    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        let n = js_to_f64(vm, host, value)?;
        if !n.is_finite() || n == 0.0 {
            return Ok(0);
        }
        Ok(n.trunc() as i64 as u32)
    }
}

impl FromJs for NodeId {
    #[inline]
    fn from_js(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        WaveWindState::unwrap_node(vm, value)
            .ok_or_else(|| type_error("parameter is not of type 'Node'"))
    }
}

impl FromJs for Option<NodeId> {
    #[inline]
    fn from_js(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {
        if value.is_nullish() {
            return Ok(None);
        }
        WaveWindState::unwrap_node(vm, value)
            .map(Some)
            .ok_or_else(|| type_error("parameter is not of type 'Node'"))
    }
}

impl IntoJs for () {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::UNDEFINED)
    }
}

impl IntoJs for Value {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(self)
    }
}

impl IntoJs for bool {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(if self { Value::TRUE } else { Value::FALSE })
    }
}

impl IntoJs for i32 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_i32(self))
    }
}

impl IntoJs for u32 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_u32(self))
    }
}

impl IntoJs for usize {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_number(self as f64))
    }
}

impl IntoJs for f64 {
    #[inline]
    fn into_js(self, _vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(Value::from_number(self))
    }
}

impl IntoJs for String {
    #[inline]
    fn into_js(self, vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(intern_js_str(vm, &self))
    }
}

impl IntoJs for &str {
    #[inline]
    fn into_js(self, vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(intern_js_str(vm, self))
    }
}

impl IntoJs for Option<String> {
    #[inline]
    fn into_js(self, vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(match self {
            Some(s) => intern_js_str(vm, &s),
            None => Value::NULL,
        })
    }
}

impl IntoJs for NodeId {
    #[inline]
    fn into_js(self, vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(with_state_mut(|s| s.wrap_node(vm, self)))
    }
}

impl IntoJs for Option<NodeId> {
    #[inline]
    fn into_js(self, vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        Ok(match self {
            Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
            None => Value::NULL,
        })
    }
}

impl IntoJs for Vec<NodeId> {
    #[inline]
    fn into_js(self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        let items: Vec<Value> = self
            .into_iter()
            .map(|n| with_state_mut(|s| s.wrap_node(vm, n)))
            .collect();
        Ok(make_js_array(vm, host, &items, None))
    }
}

impl<T: IntoJs> IntoJs for Result<T, JsError> {
    #[inline]
    fn into_js(self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
        self?.into_js(vm, host)
    }
}

// ---------------------------------------------------------------------------
// Table-driven MagicNativeFnPtr attribute reflections (0 extra Wasm fns/attr)
// ---------------------------------------------------------------------------

/// How a WebIDL content attribute is reflected on a DOM interface prototype.
#[derive(Clone, Copy)]
pub enum ReflectKind {
    /// Reflects string attribute; missing attribute reads as `""`.
    String,
    /// Reflects boolean presence attribute (`hasAttribute` / set `""` / remove).
    Bool,
    /// Reflects signed 32-bit integer attribute with a default when missing/invalid.
    I32(i32),
    /// Reflects unsigned 32-bit integer attribute with a default when missing/invalid.
    U32(u32),
}

/// One row in a static reflected-attribute descriptor table.
#[derive(Clone, Copy)]
pub struct ReflectSpec {
    pub idl: &'static str,
    pub attr: &'static str,
    pub kind: ReflectKind,
}

/// Evaluates a reflected attribute getter for `spec` on `this`.
pub fn reflect_attr_get(vm: &mut Vm, this: Value, spec: &ReflectSpec) -> Result<Value, JsError> {
    let node = unwrap_this_node(vm, this)?;
    let local = LocalName::from(spec.attr);
    match spec.kind {
        ReflectKind::String => Ok(with_state_mut(|s| {
            if let Some((raw, text)) = s.page.get_attribute(node, &local) {
                s.strings.js_for_wave_interned(vm, raw, text)
            } else {
                s.strings.empty_str
            }
        })),
        ReflectKind::Bool => {
            let on = with_state(|s| s.page.has_attribute(node, &local));
            Ok(if on { Value::TRUE } else { Value::FALSE })
        }
        ReflectKind::I32(default) => {
            let n = with_state(|s| {
                s.page
                    .get_attribute(node, &local)
                    .and_then(|(_, v)| v.trim().parse::<i32>().ok())
            })
            .unwrap_or(default);
            Ok(Value::from_i32(n))
        }
        ReflectKind::U32(default) => {
            let n = with_state(|s| {
                s.page
                    .get_attribute(node, &local)
                    .and_then(|(_, v)| v.trim().parse::<u32>().ok())
            })
            .unwrap_or(default);
            Ok(Value::from_u32(n))
        }
    }
}

/// Evaluates a reflected attribute setter for `spec` on `this`.
pub fn reflect_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    spec: &ReflectSpec,
) -> Result<Value, JsError> {
    let node = unwrap_this_node(vm, this)?;
    let raw = args.first().copied().unwrap_or(Value::UNDEFINED);
    match spec.kind {
        ReflectKind::String => {
            let text = js_to_string(vm, host, raw)?;
            set_attr_notifying(node, spec.attr, &text);
        }
        ReflectKind::Bool => {
            if js_to_bool(vm, raw) {
                set_attr_notifying(node, spec.attr, "");
            } else {
                remove_attr_notifying(node, spec.attr);
            }
        }
        ReflectKind::I32(_) => {
            let n = i32::from_js(vm, host, raw)?;
            set_attr_notifying(node, spec.attr, &n.to_string());
        }
        ReflectKind::U32(_) => {
            let n = u32::from_js(vm, host, raw)?;
            set_attr_notifying(node, spec.attr, &n.to_string());
        }
    }
    Ok(Value::UNDEFINED)
}

fn set_attr_notifying(node: NodeId, attr: &str, value: &str) {
    let local = LocalName::from(attr);
    let old = with_state_mut(|s| {
        let prev = s
            .page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned());
        s.page.set_attribute(node, local, value);
        prev
    });
    crate::dom_bindings::bump_dom_epoch();
    crate::observers::notify_attribute(node, attr, old);
    crate::script_gate::note_meta_attribute_change(node, attr);
}

fn remove_attr_notifying(node: NodeId, attr: &str) {
    let local = LocalName::from(attr);
    let (removed, old) = with_state_mut(|s| {
        let prev = s
            .page
            .get_attribute(node, &local)
            .map(|(_, v)| v.to_owned());
        let ok = s.page.remove_attribute(node, &local);
        (ok, prev)
    });
    if removed {
        crate::dom_bindings::bump_dom_epoch();
        crate::observers::notify_attribute(node, attr, old);
    }
}

/// Installs one magic-tagged getter/setter pair on `target` (fast-path compatible with Wind IC).
pub fn install_magic_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    getter: Option<(MagicNativeFnPtr, u16)>,
    setter: Option<(MagicNativeFnPtr, u16)>,
) {
    let atom = vm.intern(name);
    let get = getter.map(|(f, m)| vm.register_magic_native(atom, f, m));
    let set = setter.map(|(f, m)| vm.register_magic_native(atom, f, m));
    let key = intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get,
        set,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc);
}

/// Installs a static reflected-attribute table using a single pair of magic natives.
pub fn install_reflect_table(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    specs: &'static [ReflectSpec],
    getter: MagicNativeFnPtr,
    setter: MagicNativeFnPtr,
) {
    for (idx, spec) in specs.iter().enumerate() {
        install_magic_prop(
            vm,
            host,
            proto,
            spec.idl,
            Some((getter, idx as u16)),
            Some((setter, idx as u16)),
        );
    }
}

/// Installs a read-only enumerable numeric constant on `target`.
pub fn install_const_i32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: i32,
) {
    install_data(
        vm,
        host,
        target,
        name,
        Value::from_i32(value),
        false,
        true,
        false,
    );
}

// ---------------------------------------------------------------------------
// Declarative `wind_interface!` macro (JSG-style prototype + reflection sugar)
// ---------------------------------------------------------------------------

/// Declares a WebIDL-style installer for a DOM prototype with table-driven reflected attributes,
/// typed inline methods/getters via `FromJs`/`IntoJs`, existing accessor/method hooks, and consts.
#[macro_export]
macro_rules! wind_interface {
    (
        $(#[$meta:meta])*
        $vis:vis fn $fn_name:ident ($vm:ident, $host:ident, $proto:ident) {
            $( $entry:tt )*
        }
    ) => {
        $(#[$meta])*
        $vis fn $fn_name(
            $vm: &mut ::wind::vm::Vm,
            $host: &mut dyn ::wind::host::HostHooks<::wind::vm::Vm>,
            $proto: ::wind::value::ObjectId,
        ) {
            $crate::wind_interface!(@entries $vm, $host, $proto; $( $entry )*);
        }
    };

    // Base case: no more entries.
    (@entries $vm:ident, $host:ident, $proto:ident; ) => {};

    // Constructor registration + optional Symbol.toStringTag.
    (@entries $vm:ident, $host:ident, $proto:ident;
        ctor $name:literal => $ctor:expr;
        $( $rest:tt )*
    ) => {
        $crate::state::install_ctor($vm, $host, $name, $proto, $ctor);
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    };

    // Table-driven reflected attribute block (0 per-attribute Wasm functions!).
    (@entries $vm:ident, $host:ident, $proto:ident;
        reflect {
            $( $rkind:ident $idl:literal => $attr:literal $(default $def:expr)? );* $(;)?
        }
        $( $rest:tt )*
    ) => {{
        const SPECS: &[$crate::binding_macros::ReflectSpec] = &[
            $(
                $crate::binding_macros::ReflectSpec {
                    idl: $idl,
                    attr: $attr,
                    kind: $crate::wind_interface!(@rkind $rkind $(default $def)?),
                },
            )*
        ];
        fn __reflect_get(
            vm: &mut ::wind::vm::Vm,
            _host: &mut dyn ::wind::host::HostHooks<::wind::vm::Vm>,
            this: ::wind::value::Value,
            _args: &[::wind::value::Value],
            magic: u16,
        ) -> Result<::wind::value::Value, ::wind::error::JsError> {
            $crate::binding_macros::reflect_attr_get(vm, this, &SPECS[magic as usize])
        }
        fn __reflect_set(
            vm: &mut ::wind::vm::Vm,
            host: &mut dyn ::wind::host::HostHooks<::wind::vm::Vm>,
            this: ::wind::value::Value,
            args: &[::wind::value::Value],
            magic: u16,
        ) -> Result<::wind::value::Value, ::wind::error::JsError> {
            $crate::binding_macros::reflect_attr_set(vm, host, this, args, &SPECS[magic as usize])
        }
        $crate::binding_macros::install_reflect_table(
            $vm,
            $host,
            $proto,
            SPECS,
            __reflect_get,
            __reflect_set,
        );
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    }};

    // Existing getter + setter pair.
    (@entries $vm:ident, $host:ident, $proto:ident;
        prop $name:literal => ($get:expr, $set:expr);
        $( $rest:tt )*
    ) => {
        $crate::state::install_accessor($vm, $host, $proto, $name, Some($get), Some($set));
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    };

    // Existing readonly getter.
    (@entries $vm:ident, $host:ident, $proto:ident;
        readonly $name:literal => $get:expr;
        $( $rest:tt )*
    ) => {
        $crate::state::install_accessor($vm, $host, $proto, $name, Some($get), None);
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    };

    // Existing method binding.
    (@entries $vm:ident, $host:ident, $proto:ident;
        method $name:literal => $func:expr;
        $( $rest:tt )*
    ) => {
        $crate::state::install_method($vm, $host, $proto, $name, $func);
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    };

    // Inline typed readonly getter on a Node receiver.
    (@entries $vm:ident, $host:ident, $proto:ident;
        get $name:literal (|$gvm:ident, $ghost:ident, $gnode:ident| $body:block);
        $( $rest:tt )*
    ) => {{
        fn __getter(
            $gvm: &mut ::wind::vm::Vm,
            $ghost: &mut dyn ::wind::host::HostHooks<::wind::vm::Vm>,
            this: ::wind::value::Value,
            _args: &[::wind::value::Value],
        ) -> Result<::wind::value::Value, ::wind::error::JsError> {
            let $gnode: ::wave_dom::NodeId = $crate::binding_macros::unwrap_this_node($gvm, this)?;
            let out = { $body };
            $crate::binding_macros::IntoJs::into_js(out, $gvm, $ghost)
        }
        $crate::state::install_accessor($vm, $host, $proto, $name, Some(__getter), None);
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    }};

    // Inline typed method on a Node receiver with FromJs arg coercion + IntoJs return.
    (@entries $vm:ident, $host:ident, $proto:ident;
        fn $name:literal ( $( $arg:ident : $aty:ty ),* ) (|$mvm:ident, $mhost:ident, $mnode:ident| $body:block);
        $( $rest:tt )*
    ) => {{
        fn __method(
            $mvm: &mut ::wind::vm::Vm,
            $mhost: &mut dyn ::wind::host::HostHooks<::wind::vm::Vm>,
            this: ::wind::value::Value,
            args: &[::wind::value::Value],
        ) -> Result<::wind::value::Value, ::wind::error::JsError> {
            let $mnode: ::wave_dom::NodeId = $crate::binding_macros::unwrap_this_node($mvm, this)?;
            let mut __arg_idx: usize = 0;
            $(
                let $arg: $aty = $crate::binding_macros::from_js_arg($mvm, $mhost, args, __arg_idx)?;
                __arg_idx += 1;
            )*
            let _ = __arg_idx;
            let out = { $body };
            $crate::binding_macros::IntoJs::into_js(out, $mvm, $mhost)
        }
        $crate::state::install_method($vm, $host, $proto, $name, __method);
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    }};

    // Numeric constant on prototype.
    (@entries $vm:ident, $host:ident, $proto:ident;
        const $name:literal = $val:expr;
        $( $rest:tt )*
    ) => {
        $crate::binding_macros::install_const_i32($vm, $host, $proto, $name, $val);
        $crate::wind_interface!(@entries $vm, $host, $proto; $( $rest )*);
    };

    // ReflectKind helpers.
    (@rkind string) => { $crate::binding_macros::ReflectKind::String };
    (@rkind bool) => { $crate::binding_macros::ReflectKind::Bool };
    (@rkind i32 default $d:expr) => { $crate::binding_macros::ReflectKind::I32($d) };
    (@rkind i32) => { $crate::binding_macros::ReflectKind::I32(0) };
    (@rkind u32 default $d:expr) => { $crate::binding_macros::ReflectKind::U32($d) };
    (@rkind u32) => { $crate::binding_macros::ReflectKind::U32(0) };
}

#[cfg(test)]
mod tests {
    use crate::WaveWindEngine;

    #[test]
    fn reflect_table_and_typed_method_work_end_to_end() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body><a id='link' href='https://a.test/x' target='_blank' download='f.txt'>go</a></body></html>",
            &[],
            false,
            false,
        );
        let out = engine
            .eval_js(
                "const a = document.getElementById('link'); \
                 const before = [a.target, a.download, a.rel].join('|'); \
                 a.target = '_self'; a.rel = 'noopener'; \
                 before + '::' + [a.target, a.getAttribute('target'), a.rel].join('|')",
            )
            .expect("eval");
        assert_eq!(out, "_blank|f.txt|::_self|_self|noopener");
    }
}
