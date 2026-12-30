// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtin function metadata, property attributes, and install-phase helpers.

use core::cmp::Ordering;
use core::cell::Cell;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{FLAG_CTOR, ObjectKind};
use crate::host::HostHooks;
use crate::platform::math;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{MagicNativeFnPtr, NativeFnPtr, Vm};

use super::object::{define_accessor, define_data, own_entry, set_function_meta};
use super::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_HAS_INSTANCE,
    SYMBOL_ITERATOR, SYMBOL_MATCH, SYMBOL_MATCH_ALL, SYMBOL_REPLACE, SYMBOL_SEARCH, SYMBOL_SPLIT,
    SYMBOL_TO_PRIMITIVE,
};
use super::{R, err, sval, with_roots};

/// Header flag: native function is not a constructor.
pub(crate) const FLAG_NON_CONSTRUCTIBLE: u16 = 1 << 8;
const META_FLAGS: PropertyFlags = PropertyFlags::CONFIGURABLE;
const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

crate::platform::wind_local! {
    static INSTALL_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Marks the current thread as installing builtin properties until dropped.
pub(crate) struct InstallScope;

impl InstallScope {
    pub(crate) fn enter() -> Self {
        INSTALL_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self
    }
}

impl Drop for InstallScope {
    fn drop(&mut self) {
        INSTALL_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[optimize(size)]
fn installing() -> bool {
    INSTALL_DEPTH.with(|depth| depth.get() > 0)
}

/// Sets the constructor flags of `value`, replacing both flags.
#[optimize(size)]
pub(crate) fn set_flags(vm: &mut Vm, value: Value, flags: u16) {
    let Some(id) = value.as_object() else {
        return;
    };
    let mut header = vm.heap.header(id);
    header.flags = (header.flags & !(FLAG_CTOR | FLAG_NON_CONSTRUCTIBLE)) | flags;
    vm.heap.set_header(id, &header);
}

#[optimize(size)]
fn set_function_metadata(vm: &mut Vm, func: Value, name: &str, length: u32) {
    let Some(id) = func.as_object() else {
        return;
    };
    let _ = with_roots(vm, |vm| {
        let value = sval(vm, name);
        vm.root_temp(value);
        let _ = define_data(vm, id, Atom::NAME, value, META_FLAGS);
        let _ = define_data(
            vm,
            id,
            Atom::LENGTH,
            Value::from_i32(length as i32),
            META_FLAGS,
        );
        Ok(())
    });
}

/// Defines a property on a builtin object with spec attributes during install.
#[optimize(size)]
pub(crate) fn set_builtin_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    value: Value,
) {
    let atom = vm.atoms.intern(name);
    let Some(id) = target.as_object() else {
        let _ = crate::vm::set_property(vm, host, target, atom, value, false);
        return;
    };
    let header = vm.heap.header(id);
    if !installing() || matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) {
        let _ = crate::vm::set_property(vm, host, target, atom, value, false);
        return;
    }
    let is_function = header.kind == ObjectKind::NativeFn;
    let flags = if name == "name" || name == "length" || (is_function && name == "prototype") {
        META_FLAGS
    } else if value.is_number() {
        PropertyFlags::NONE
    } else {
        METHOD_FLAGS
    };
    let _ = define_data(vm, id, atom, value, flags);
}

#[optimize(size)]
fn new_native(
    vm: &mut Vm,
    atom: Atom,
    name: &str,
    func: NativeFnPtr,
    length: u32,
    flags: u16,
    proto: Option<ObjectId>,
) -> Value {
    let native = vm.register_native(atom, func);
    set_flags(vm, native, flags);
    if let Some(proto_id) = proto
        && let Some(id) = native.as_object()
    {
        let _ = define_data(
            vm,
            id,
            Atom::PROTOTYPE,
            Value::from_object(proto_id),
            METHOD_FLAGS,
        );
    }
    set_function_metadata(vm, native, name, length);
    native
}

/// Registers a non-constructor builtin method and installs its attributes.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_method(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    func: NativeFnPtr,
) {
    let atom = vm.atoms.intern(name);
    let length = method_length(vm, target, name);
    let native = new_native(vm, atom, name, func, length, FLAG_NON_CONSTRUCTIBLE, None);
    if let Some(id) = target.as_object() {
        let _ = define_data(vm, id, atom, native, METHOD_FLAGS);
    }
}

/// The property key of a declarative builtin method.
#[derive(Clone, Copy)]
pub(crate) enum MethodKey {
    Name(&'static str),
    Symbol(SymbolId),
}

impl MethodKey {
    #[optimize(size)]
    fn atom(self, vm: &mut Vm) -> Atom {
        match self {
            Self::Name(name) => vm.atoms.intern(name),
            Self::Symbol(symbol) => Atom::from_symbol(symbol),
        }
    }
}

/// The implementation of a declarative builtin method.
#[derive(Clone, Copy)]
pub(crate) enum MethodImpl {
    Direct(NativeFnPtr),
    Magic(MagicNativeFnPtr, u16),
}

/// How a declarative method gets its spec `length`.
#[derive(Clone, Copy)]
pub(crate) enum MethodLength {
    Named,
    Exact(u32),
}

/// One entry of a builtin method table.
#[derive(Clone, Copy)]
pub(crate) struct MethodSpec {
    key: MethodKey,
    imp: MethodImpl,
    length: MethodLength,
}

impl MethodSpec {
    pub(crate) const fn direct(name: &'static str, func: NativeFnPtr) -> Self {
        Self {
            key: MethodKey::Name(name),
            imp: MethodImpl::Direct(func),
            length: MethodLength::Named,
        }
    }

    pub(crate) const fn named(name: &'static str, func: NativeFnPtr, length: u32) -> Self {
        Self {
            key: MethodKey::Name(name),
            imp: MethodImpl::Direct(func),
            length: MethodLength::Exact(length),
        }
    }

    pub(crate) const fn magic(name: &'static str, magic_fn: MagicNativeFnPtr, magic: u16) -> Self {
        Self {
            key: MethodKey::Name(name),
            imp: MethodImpl::Magic(magic_fn, magic),
            length: MethodLength::Named,
        }
    }

    pub(crate) const fn magic_named(
        name: &'static str,
        magic_fn: MagicNativeFnPtr,
        magic: u16,
        length: u32,
    ) -> Self {
        Self {
            key: MethodKey::Name(name),
            imp: MethodImpl::Magic(magic_fn, magic),
            length: MethodLength::Exact(length),
        }
    }

    pub(crate) const fn symbol(symbol: SymbolId, func: NativeFnPtr) -> Self {
        Self {
            key: MethodKey::Symbol(symbol),
            imp: MethodImpl::Direct(func),
            length: MethodLength::Named,
        }
    }
}

/// Creates a non-constructible builtin function with its name and length metadata.
#[inline(never)]
#[optimize(size)]
pub(crate) fn define_method_native(
    vm: &mut Vm,
    key: Atom,
    name: &str,
    imp: MethodImpl,
    length: u32,
) -> Option<ObjectId> {
    let native = match imp {
        MethodImpl::Direct(func) => vm.register_native(key, func),
        MethodImpl::Magic(magic_fn, magic) => vm.register_magic_native(key, magic_fn, magic),
    };
    set_flags(vm, native, FLAG_NON_CONSTRUCTIBLE);
    set_function_metadata(vm, native, name, length);
    native.as_object()
}

/// Installs one declarative method on `target`.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_method_one(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    target: Value,
    spec: MethodSpec,
) -> R<()> {
    let Some(target_id) = target.as_object() else {
        return Ok(());
    };
    let key = spec.key.atom(vm);
    let name = native_name(vm, key);
    let length = match spec.length {
        MethodLength::Named => method_length(vm, target, &name),
        MethodLength::Exact(length) => length,
    };
    let Some(native_id) = define_method_native(vm, key, &name, spec.imp, length) else {
        return Ok(());
    };
    let native = Value::from_object(native_id);
    let header = vm.heap.header(target_id);
    if header.shape == ShapeId::DICT {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return Err(err(ErrorKind::InternalError, "invalid dictionary object"));
        };
        let replaced = dict.insert(key, METHOD_FLAGS, native, Value::UNDEFINED);
        drop(dict);
        if replaced.is_some_and(|old| old.flags.is_accessor()) {
            vm.heap.shapes.bump_own_accessor_epoch();
        }
        if vm.heap.header(target_id).flags & crate::heap::FLAG_IS_PROTO != 0 {
            vm.heap.shapes.bump_proto_for_object(target_id);
        }
        return Ok(());
    }
    let _ = define_data(vm, target_id, key, native, METHOD_FLAGS)?;
    Ok(())
}

/// Installs a table of methods, ignoring property definition failures.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_methods(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    specs: &[MethodSpec],
) {
    for &spec in specs {
        let _ = install_method_one(vm, host, target, spec);
    }
}

/// Registers a getter accessor under `atom` on a shaped or dictionary object.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_getter_atom(
    vm: &mut Vm,
    obj: ObjectId,
    atom: Atom,
    display: &str,
    imp: MethodImpl,
) -> Value {
    let native = match imp {
        MethodImpl::Direct(func) => vm.register_native(atom, func),
        MethodImpl::Magic(magic_fn, magic) => vm.register_magic_native(atom, magic_fn, magic),
    };
    set_function_meta(vm, native, display, 0);
    install_accessor_values(vm, obj, atom, native, Value::UNDEFINED);
    native
}

/// Installs a magic getter and optional magic setter under `name`.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_magic_accessor(
    vm: &mut Vm,
    obj: ObjectId,
    name: &str,
    get: Option<(MagicNativeFnPtr, u16)>,
    set: Option<(MagicNativeFnPtr, u16)>,
) -> Value {
    let atom = vm.atoms.intern(name);
    let get_value = match get {
        Some((func, magic)) => {
            let display = format!("get {name}");
            accessor_native(vm, atom, &display, func, magic, 0)
        }
        None => Value::UNDEFINED,
    };
    let set_value = match set {
        Some((func, magic)) => {
            let display = format!("set {name}");
            accessor_native(vm, atom, &display, func, magic, 1)
        }
        None => Value::UNDEFINED,
    };
    install_accessor_values(vm, obj, atom, get_value, set_value);
    get_value
}

#[optimize(size)]
fn accessor_native(
    vm: &mut Vm,
    atom: Atom,
    display: &str,
    func: MagicNativeFnPtr,
    magic: u16,
    length: u32,
) -> Value {
    define_method_native(vm, atom, display, MethodImpl::Magic(func, magic), length)
        .map_or(Value::UNDEFINED, Value::from_object)
}

#[optimize(size)]
fn install_accessor_values(vm: &mut Vm, obj: ObjectId, atom: Atom, get: Value, set: Value) {
    let header = vm.heap.header(obj);
    if header.shape == ShapeId::DICT {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) else {
            return;
        };
        let flags = PropertyFlags::CONFIGURABLE.union(PropertyFlags::ACCESSOR);
        let replaced = dict.insert(atom, flags, get, set);
        drop(dict);
        if replaced.is_some_and(|old| old.flags.is_accessor()) {
            vm.heap.shapes.bump_own_accessor_epoch();
        }
        return;
    }
    let _ = define_accessor(vm, obj, atom, get, set, false, true);
}

/// Installs magic getters from `(name, magic)` entries and returns the last one.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_magic_getters(
    vm: &mut Vm,
    obj: ObjectId,
    func: MagicNativeFnPtr,
    entries: &[(&str, u16)],
) -> Value {
    let mut last = Value::UNDEFINED;
    for &(name, magic) in entries {
        let atom = vm.atoms.intern(name);
        let display = format!("get {name}");
        let imp = MethodImpl::Magic(func, magic);
        last = install_getter_atom(vm, obj, atom, &display, imp);
    }
    last
}

/// Installs getters then methods on `target` from compact name/function tables.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_prop_table(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    methods: &[(&str, NativeFnPtr)],
    getters: &[(&str, NativeFnPtr)],
) {
    if let Some(id) = target.as_object() {
        for &(name, func) in getters {
            let atom = vm.atoms.intern(name);
            let display = format!("get {name}");
            let imp = MethodImpl::Direct(func);
            let _ = install_getter_atom(vm, id, atom, &display, imp);
        }
    }
    for &(name, func) in methods {
        install_method(vm, host, target, name, func);
    }
}

/// Locks a constructor's `prototype` property to `proto` with spec attributes.
#[inline(never)]
#[optimize(size)]
pub(crate) fn lock_ctor_prototype(vm: &mut Vm, ctor: Value, proto: ObjectId) {
    if let Some(id) = ctor.as_object() {
        let _ = define_data(
            vm,
            id,
            Atom::PROTOTYPE,
            Value::from_object(proto),
            PropertyFlags::NONE,
        );
    }
}

/// Records a constructor payload tag on a native constructor object.
#[inline(never)]
#[optimize(size)]
pub(crate) fn tag_ctor(vm: &mut Vm, value: Value, tag: u64) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.payload = tag;
        vm.heap.set_header(id, &header);
    }
}

/// Links a builtin constructor to its prototype with its tag and optional species getter.
#[inline(never)]
#[optimize(size)]
pub(crate) fn link_builtin_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    ctor_value: Value,
    tag: Option<u64>,
    species: bool,
) -> Value {
    lock_ctor_prototype(vm, ctor_value, proto);
    set_builtin_prop(
        vm,
        host,
        Value::from_object(proto),
        "constructor",
        ctor_value,
    );
    if let Some(tag) = tag {
        tag_ctor(vm, ctor_value, tag);
    }
    if species {
        super::array::install_species_getter(vm, host, ctor_value);
    }
    ctor_value
}

/// Creates a builtin constructor and links it to its prototype.
#[inline(never)]
#[optimize(size)]
pub(crate) fn install_builtin_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    func: NativeFnPtr,
    proto: ObjectId,
    tag: Option<u64>,
    species: bool,
) -> Value {
    let value = install_ctor(vm, host, name, func, Some(proto));
    link_builtin_ctor(vm, host, proto, value, tag, species)
}

/// Registers a builtin constructor and declares its global binding.
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    name: &str,
    func: NativeFnPtr,
    proto: Option<ObjectId>,
) -> Value {
    let atom = vm.atoms.intern(name);
    let length = length_by_name(name).unwrap_or(0);
    let native = new_native(vm, atom, name, func, length, FLAG_CTOR, proto);
    vm.declare_global(atom, native, true);
    native
}

/// Registers a non-constructor global function binding.
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_global_fn(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    let length = length_by_name(name).unwrap_or(0);
    let native = new_native(vm, atom, name, func, length, FLAG_NON_CONSTRUCTIBLE, None);
    vm.declare_global(atom, native, true);
    native
}

#[optimize(size)]
fn symbol_name(id: SymbolId) -> Option<&'static str> {
    match id {
        SYMBOL_ITERATOR => Some("iterator"),
        SYMBOL_ASYNC_ITERATOR => Some("asyncIterator"),
        SYMBOL_TO_PRIMITIVE => Some("toPrimitive"),
        SYMBOL_HAS_INSTANCE => Some("hasInstance"),
        SYMBOL_MATCH => Some("match"),
        SYMBOL_MATCH_ALL => Some("matchAll"),
        SYMBOL_REPLACE => Some("replace"),
        SYMBOL_SEARCH => Some("search"),
        SYMBOL_SPLIT => Some("split"),
        SYMBOL_DISPOSE => Some("dispose"),
        SYMBOL_ASYNC_DISPOSE => Some("asyncDispose"),
        _ => None,
    }
}

#[optimize(size)]
fn has_own(vm: &mut Vm, id: ObjectId, name: &str) -> bool {
    let atom = vm.atoms.intern(name);
    own_entry(vm, id, atom).is_some()
}

#[optimize(size)]
fn method_length(vm: &mut Vm, target: Value, name: &str) -> u32 {
    let Some(target_id) = target.as_object() else {
        return length_by_name(name).unwrap_or(0);
    };
    let header = vm.heap.header(target_id);
    let is_proto = header.flags & crate::heap::FLAG_IS_PROTO != 0;
    match name {
        "apply"
            if vm
                .intrinsics
                .function_proto
                .is_none_or(|proto| proto == target_id) =>
        {
            2
        }
        "apply" => 3,
        "get" | "has" => u32::from(!is_proto) + 1,
        "set" if !is_proto => 3,
        "set" if has_own(vm, target_id, "buffer") => 1,
        "set" => 2,
        "parse" if header.kind == ObjectKind::NativeFn => 1,
        "parse" => 2,
        _ => length_by_name(name).unwrap_or(0),
    }
}

const fn row_count() -> usize {
    let bytes = NAME_LENGTHS.as_bytes();
    let mut count = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            count += 1;
        }
        index += 1;
    }
    count
}

const ROW_COUNT: usize = row_count();

const fn row_offsets() -> [u16; ROW_COUNT] {
    let bytes = NAME_LENGTHS.as_bytes();
    let mut offsets = [0u16; ROW_COUNT];
    let mut row = 0;
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            row += 1;
            if row < ROW_COUNT {
                offsets[row] = (index + 1) as u16;
            }
        }
        index += 1;
    }
    offsets
}

const ROW_OFFSETS: [u16; ROW_COUNT] = row_offsets();

#[optimize(size)]
fn row(index: usize) -> &'static str {
    let start = ROW_OFFSETS[index] as usize;
    let end = if index + 1 < ROW_COUNT {
        ROW_OFFSETS[index + 1] as usize - 1
    } else {
        NAME_LENGTHS.len() - 1
    };
    &NAME_LENGTHS[start..end]
}

#[optimize(size)]
fn length_by_name(name: &str) -> Option<u32> {
    let mut low = 0usize;
    let mut high = ROW_COUNT;
    while low < high {
        let mid = low + (high - low) / 2;
        let (entry, len) = row(mid).split_once('=')?;
        match entry.cmp(name) {
            Ordering::Less => low = mid + 1,
            Ordering::Greater => high = mid,
            Ordering::Equal => return len.parse().ok(),
        }
    }
    None
}

#[optimize(size)]
fn native_name(vm: &Vm, atom: Atom) -> String {
    if let Some(id) = atom.symbol_id() {
        return symbol_name(id)
            .map(|name| format!("[Symbol.{name}]"))
            .unwrap_or_else(|| "[Symbol]".to_owned());
    }
    vm.atoms.resolve(atom).unwrap_or("").to_owned()
}

#[optimize(size)]
fn existing_name(vm: &Vm, id: ObjectId) -> Option<String> {
    let entry = own_entry(vm, id, Atom::NAME)?;
    let string_id = entry.value.as_string()?;
    Some(vm.heap.strings.to_rust_string_lossy(string_id))
}

#[optimize(size)]
fn existing_length(vm: &Vm, id: ObjectId) -> Option<u32> {
    let value = own_entry(vm, id, Atom::LENGTH)?.value;
    if let Some(int) = value.as_i32() {
        return u32::try_from(int).ok();
    }
    let number = value.as_f64()?;
    let valid = number.is_finite() && number >= 0.0 && math::fract(number) == 0.0;
    valid.then_some(number as u32)
}

#[optimize(size)]
fn is_constructible(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    if atom.symbol_id().is_none() {
        match vm.atoms.resolve(atom) {
            Some("Symbol" | "BigInt") => return false,
            Some("Proxy") => return true,
            _ => {}
        }
    }
    own_entry(vm, id, Atom::PROTOTYPE).is_some()
}

#[optimize(size)]
fn normalize_native(vm: &mut Vm, id: ObjectId, atom: Atom) {
    let has_metadata = [Atom::NAME, Atom::LENGTH]
        .iter()
        .all(|&key| own_entry(vm, id, key).is_some_and(|entry| !entry.flags.is_accessor()));
    let flags = if is_constructible(vm, id, atom) {
        FLAG_CTOR
    } else {
        FLAG_NON_CONSTRUCTIBLE
    };
    set_flags(vm, Value::from_object(id), flags);
    if has_metadata {
        return;
    }
    let name = existing_name(vm, id).unwrap_or_else(|| native_name(vm, atom));
    let length = existing_length(vm, id).unwrap_or_else(|| length_by_name(&name).unwrap_or(0));
    set_function_metadata(vm, Value::from_object(id), &name, length);
}

/// Installs own `name`/`length` and constructor flags on every native function.
#[optimize(size)]
pub(crate) fn normalize_native_metadata(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) {
    for index in 0..vm.native_objects.len() {
        let Some(id) = vm
            .native_objects
            .get(index)
            .copied()
            .and_then(Value::as_object)
        else {
            continue;
        };
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::NativeFn {
            continue;
        }
        let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
            continue;
        };
        normalize_native(vm, id, native.name);
    }
}

/// Builtin name to spec `length`, as `name=len` rows in `str::cmp` order.
const NAME_LENGTHS: &str = concat!(
    "AggregateError=2\nArray=1\nArrayBuffer=1\nBigInt=1\nBigInt64Array=3\nBigUint64Array=3\n",
    "Boolean=1\nDataView=1\nDate=7\nError=1\nEvalError=1\nFinalizationRegistry=1\n",
    "Float16Array=3\nFloat32Array=3\nFloat64Array=3\nFunction=1\nInt16Array=3\nInt32Array=3\n",
    "Int8Array=3\nMap=0\nNumber=1\nObject=1\nPromise=1\nProxy=2\nRangeError=1\n",
    "ReferenceError=1\nRegExp=2\nSet=0\nSharedArrayBuffer=1\nString=1\nSuppressedError=3\n",
    "Symbol=0\nSyntaxError=1\nTypeError=1\nURIError=1\nUTC=7\nUint16Array=3\nUint32Array=3\n",
    "Uint8Array=3\nUint8ClampedArray=3\nWeakMap=0\nWeakRef=1\nWeakSet=0\n",
    "[Symbol.asyncDispose]=0\n[Symbol.asyncIterator]=0\n[Symbol.dispose]=0\n",
    "[Symbol.hasInstance]=1\n[Symbol.iterator]=0\n[Symbol.matchAll]=1\n[Symbol.match]=1\n",
    "[Symbol.replace]=2\n[Symbol.search]=1\n[Symbol.split]=2\n[Symbol.toPrimitive]=1\n",
    "__defineGetter__=2\n__defineSetter__=2\n__lookupGetter__=1\n__lookupSetter__=1\nabs=1\n",
    "acos=1\nacosh=1\nadd=1\nall=1\nallSettled=1\nanchor=1\nany=1\napply=2\nasIntN=2\n",
    "asUintN=2\nasin=1\nasinh=1\nassign=2\nat=1\natan=1\natan2=2\natanh=1\nbig=0\nblink=0\n",
    "bold=0\ncatch=1\ncbrt=1\nceil=1\ncharAt=1\ncharCodeAt=1\nclear=0\nclz32=1\n",
    "codePointAt=1\ncompile=2\nconcat=1\nconstruct=2\ncopyWithin=2\ncos=1\ncosh=1\ncreate=2\n",
    "decodeURI=1\ndecodeURIComponent=1\ndefineProperties=2\ndefineProperty=3\ndelete=1\n",
    "deleteProperty=2\nderef=0\ndifference=1\nencodeURI=1\nencodeURIComponent=1\nendsWith=1\n",
    "entries=0\nescape=1\neval=1\nevery=1\nexec=1\nexp=1\nexpm1=1\nf16round=1\nfill=1\n",
    "filter=1\nfinally=1\nfind=1\nfindIndex=1\nfindLast=1\nfindLastIndex=1\nfixed=0\nflat=0\n",
    "flatMap=1\nfloor=1\nfontcolor=1\nfontsize=1\nfor=1\nforEach=1\nfreeze=1\nfrom=1\n",
    "fromBase64=1\nfromCharCode=1\nfromCodePoint=1\nfromEntries=1\nfromHex=1\nfround=1\n",
    "get=1\ngetDate=0\ngetDay=0\ngetFullYear=0\ngetHours=0\ngetMilliseconds=0\ngetMinutes=0\n",
    "getMonth=0\ngetOwnPropertyDescriptor=2\ngetOwnPropertyDescriptors=1\n",
    "getOwnPropertyNames=1\ngetOwnPropertySymbols=1\ngetPrototypeOf=1\ngetSeconds=0\n",
    "getTime=0\ngetTimezoneOffset=0\ngetUTCDate=0\ngetUTCDay=0\ngetUTCFullYear=0\n",
    "getUTCHours=0\ngetUTCMilliseconds=0\ngetUTCMinutes=0\ngetUTCMonth=0\ngetUTCSeconds=0\n",
    "getYear=0\ngroupBy=2\ngrow=1\nhas=1\nhasOwn=2\nhasOwnProperty=1\nhypot=2\nimul=2\n",
    "includes=1\nindexOf=1\nintersection=1\nis=2\nisArray=1\nisDisjointFrom=1\nisError=1\n",
    "isExtensible=1\nisFinite=1\nisFrozen=1\nisInteger=1\nisNaN=1\nisPrototypeOf=1\n",
    "isRawJSON=1\nisSafeInteger=1\nisSealed=1\nisSubsetOf=1\nisSupersetOf=1\nisView=1\n",
    "isWellFormed=0\nitalics=0\njoin=1\nkeyFor=1\nkeys=0\nlastIndexOf=1\nlink=1\n",
    "localeCompare=1\nlog=1\nlog10=1\nlog1p=1\nlog2=1\nmap=1\nmatch=1\nmatchAll=1\nmax=2\n",
    "min=2\nnormalize=0\nnow=0\nof=0\nother=1\nownKeys=1\npadEnd=1\npadStart=1\nparse=1\n",
    "parseFloat=1\nparseInt=2\npop=0\npow=2\npreventExtensions=1\npropertyIsEnumerable=1\n",
    "push=1\nqueueMicrotask=1\nrace=1\nrandom=0\nraw=1\nrawJSON=1\nreduce=1\nreduceRight=1\n",
    "register=2\nreject=1\nrepeat=1\nreplace=2\nreplaceAll=2\nresize=1\nresolve=1\n",
    "reverse=0\nrevocable=2\nround=1\nseal=1\nsearch=1\nset=2\nsetDate=1\nsetFromBase64=1\n",
    "setFromHex=1\nsetFullYear=3\nsetHours=4\nsetMilliseconds=1\nsetMinutes=3\nsetMonth=2\n",
    "setPrototypeOf=2\nsetSeconds=2\nsetTime=1\nsetUTCDate=1\nsetUTCFullYear=3\n",
    "setUTCHours=4\nsetUTCMilliseconds=1\nsetUTCMinutes=3\nsetUTCMonth=2\nsetUTCSeconds=2\n",
    "setYear=1\nshift=0\nsign=1\nsin=1\nsinh=1\nslice=2\nsliceToImmutable=2\n",
    "small=0\nsome=1\nsort=1\nsplice=2\nsplit=2\nsqrt=1\nstartsWith=1\nstrike=0\n",
    "stringify=3\nsub=0\nsubarray=2\nsubstr=2\n",
    "substring=2\nsup=0\nsymmetricDifference=1\ntan=1\ntanh=1\ntest=1\nthen=2\ntoBase64=0\n",
    "toDateString=0\ntoExponential=1\ntoFixed=1\ntoHex=0\ntoISOString=0\ntoJSON=1\n",
    "toLocaleDateString=0\ntoLocaleLowerCase=0\ntoLocaleString=0\ntoLocaleTimeString=0\n",
    "toLocaleUpperCase=0\ntoLowerCase=0\ntoPrecision=1\ntoReversed=0\ntoSorted=1\n",
    "toSpliced=2\ntoString=0\ntoTimeString=0\ntoUTCString=0\ntoUpperCase=0\ntoWellFormed=0\n",
    "transfer=0\ntransferToFixedLength=0\ntrim=0\ntrimEnd=0\ntrimStart=0\ntrunc=1\ntry=1\n",
    "unescape=1\nunion=1\nunregister=1\nunshift=1\nvalueOf=0\nvalues=0\nwith=2\n",
    "withResolvers=0\n",
);

#[cfg(test)]
mod tests {
    #[test]
    fn name_lengths_are_sorted_and_unique() {
        let mut previous = None;
        for index in 0..super::ROW_COUNT {
            let row = super::row(index);
            let (name, len) = row.split_once('=').expect("name=len row");
            assert!(previous.is_none_or(|previous| previous < name), "{row}");
            assert_eq!(super::length_by_name(name), len.parse().ok(), "{row}");
            previous = Some(name);
        }
    }

    #[test]
    fn native_metadata_survives_normalization() {
        let source = r#"
            var name = Object.getOwnPropertyDescriptor(console.log, 'name');
            var length = Object.getOwnPropertyDescriptor(console.log, 'length');
            var ctor = true;
            try { Reflect.construct(function () {}, [], console.log); } catch (e) { ctor = false; }
            [console.log.name, console.log.length, name.writable, name.enumerable,
             name.configurable, length.writable, length.enumerable, length.configurable,
             ctor, Iterator.prototype.map.name, Iterator.prototype.map.length,
             Object.getOwnPropertyDescriptor(Iterator.prototype.map, 'name').configurable].join('|')
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("metadata"),
            "log|0|false|false|true|false|false|true|false|map|1|true"
        );
    }
}
