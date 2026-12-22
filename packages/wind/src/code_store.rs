// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Content-addressed compiled bundles, detached compilation, and bounded LRU caching.

use core::num::NonZeroU32;
use num_bigint::BigInt;
use rustc_hash::FxHashMap;
use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, ChunkFlags, ExceptionHandler, InlineCache, UpvalueDesc,
};
use crate::compiler::{compile_module, compile_script, serialize_chunk, verify_chunk};
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::Heap;
use crate::parser::{parse_module, parse_script};
use crate::value::{ChunkId, ShapeId, Value};
use crate::vm::Vm;

const BUNDLE_MAGIC: &[u8; 4] = b"KSCB";
pub const WIND_BYTECODE_VERSION: u32 = 5;
const S_TAG: u64 = 0xFFF8_0001_0000_0000;
const B_TAG: u64 = 0xFFF8_0002_0000_0000;
const TAG_MASK: u64 = 0xFFFF_FFFF_0000_0000;
const IDX_MASK: u64 = 0x0000_0000_FFFF_FFFF;
fn corrupt(message: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}
fn is_gc(value: Value) -> bool {
    value.is_gc_managed() || value.is_dead_poison()
}
fn nonzero_chunk(raw: u32) -> Result<ChunkId, JsError> {
    match NonZeroU32::new(raw) {
        Some(nz) => Ok(ChunkId::new(nz)),
        None => Err(corrupt("chunk id")),
    }
}
fn literal_index(value: Value) -> Option<(u64, usize)> {
    let bits = value.to_bits();
    let tag = bits & TAG_MASK;
    match tag {
        S_TAG | B_TAG => Some((tag, (bits & IDX_MASK) as usize)),
        _ => None,
    }
}
#[derive(Clone, Debug)]
pub struct CompiledBundle {
    pub root_chunk: u32,
    pub chunks: Vec<ChunkBody>,
    pub atoms: Vec<String>,
    pub literals: Vec<Vec<u16>>,
    pub bigints: Vec<Vec<u8>>,
    pub is_module: bool,
    pub version: u32,
}
pub fn compile_source_detached(source: &str, is_module: bool) -> Result<CompiledBundle, JsError> {
    let mut atoms = AtomTable::new();
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let root = if is_module {
        let program = parse_module(source, &mut atoms)?;
        compile_module(&program, &mut heap, &mut atoms, &mut chunks)?
    } else {
        let program = parse_script(source, &mut atoms, false)?;
        compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)?
    };
    build_bundle(&chunks, &atoms, &heap, root, is_module)
}
fn build_bundle(
    chunks: &ChunkArena,
    atoms: &AtomTable,
    heap: &Heap,
    root: ChunkId,
    is_module: bool,
) -> Result<CompiledBundle, JsError> {
    let mut bundle = CompiledBundle {
        root_chunk: root.0.get() - 1,
        chunks: Vec::with_capacity(chunks.len()),
        atoms: Vec::new(),
        literals: Vec::new(),
        bigints: Vec::new(),
        is_module,
        version: WIND_BYTECODE_VERSION,
    };
    let mut atom_map: FxHashMap<Atom, u32> = FxHashMap::default();
    for index in 1..=chunks.len() {
        let chunk_id = nonzero_chunk(u32::try_from(index).map_err(|_| corrupt("chunks"))?)?;
        let source = chunks
            .get(chunk_id)
            .and_then(|entry| entry.as_resident())
            .ok_or_else(|| corrupt("missing chunk"))?;
        let mut body = source.clone();
        body.name = externalize_atom(source.name, atoms, &mut atom_map, &mut bundle.atoms)?;
        body.atoms = source
            .atoms
            .iter()
            .map(|&atom| externalize_atom(atom, atoms, &mut atom_map, &mut bundle.atoms))
            .collect::<Result<Vec<_>, _>>()?;
        for ic in &mut body.ics {
            ic.atom = externalize_atom(ic.atom, atoms, &mut atom_map, &mut bundle.atoms)?;
        }
        for value in &mut body.consts {
            externalize_const(value, heap, &mut bundle)?;
        }
        bundle.chunks.push(body);
    }
    Ok(bundle)
}
fn externalize_atom(
    atom: Atom,
    atoms: &AtomTable,
    map: &mut FxHashMap<Atom, u32>,
    table: &mut Vec<String>,
) -> Result<Atom, JsError> {
    if atom.is_invalid() {
        return Ok(Atom::INVALID);
    }
    if let Some(&index) = map.get(&atom) {
        return Ok(Atom(index));
    }
    let text = atoms.resolve(atom).ok_or_else(|| corrupt("atom"))?;
    let index = u32::try_from(table.len()).map_err(|_| corrupt("atoms"))?;
    if index == Atom::INVALID.0 {
        return Err(corrupt("atoms"));
    }
    table.push(text.to_owned());
    map.insert(atom, index);
    Ok(Atom(index))
}
fn push_table<T>(table: &mut Vec<T>, value: T) -> Result<u32, JsError> {
    let index = u32::try_from(table.len()).map_err(|_| corrupt("literals"))?;
    table.push(value);
    Ok(index)
}
fn externalize_const(
    value: &mut Value,
    heap: &Heap,
    bundle: &mut CompiledBundle,
) -> Result<(), JsError> {
    if let Some(id) = value.as_string() {
        let units = heap.strings.code_units(id);
        let index = push_table(&mut bundle.literals, units)?;
        *value = Value::from_bits(S_TAG | u64::from(index));
        return Ok(());
    }
    if value.is_bigint() {
        let id = value.as_bigint().ok_or_else(|| corrupt("bigint"))?;
        let big = heap.bigint(id).ok_or_else(|| corrupt("bigint"))?;
        let index = push_table(&mut bundle.bigints, big.to_signed_bytes_le())?;
        *value = Value::from_bits(B_TAG | u64::from(index));
        return Ok(());
    }
    if is_gc(*value) {
        return Err(corrupt("GC const"));
    }
    Ok(())
}
fn validate_bundle_bounds(bundle: &CompiledBundle) -> Result<(), JsError> {
    let count = bundle.chunks.len();
    let bad = bundle.version != WIND_BYTECODE_VERSION
        || bundle.root_chunk as usize >= count
        || bundle.chunks.iter().any(|chunk| {
            let kids = &chunk.child_chunks;
            kids.iter().any(|c| c.0.get() as usize > count)
        });
    if bad {
        return Err(corrupt("bundle"));
    }
    Ok(())
}
fn decode_const(value: Value, bundle: &CompiledBundle, vm: &mut Vm) -> Result<Value, JsError> {
    let Some((tag, index)) = literal_index(value) else {
        return if is_gc(value) {
            Err(corrupt("GC const"))
        } else {
            Ok(value)
        };
    };
    if tag == S_TAG {
        let table = &bundle.literals;
        let units = table.get(index).ok_or_else(|| corrupt("literal"))?;
        let id = vm.heap.strings.intern_utf16(units);
        return Ok(Value::from_string(id));
    }
    let table = &bundle.bigints;
    let bytes = table.get(index).ok_or_else(|| corrupt("literal"))?;
    let id = vm.heap.alloc_bigint(BigInt::from_signed_bytes_le(bytes));
    Ok(Value::from_bigint(id))
}
fn remap_atom(atom: Atom, real: &[Atom]) -> Result<Atom, JsError> {
    match real.get(atom.0 as usize) {
        Some(&mapped) if !atom.is_invalid() => Ok(mapped),
        _ => Err(corrupt("atom")),
    }
}
pub fn load_bundle_into_vm(bundle: &CompiledBundle, vm: &mut Vm) -> Result<ChunkId, JsError> {
    validate_bundle_bounds(bundle)?;
    let base = u32::try_from(vm.chunks.len()).map_err(|_| corrupt("arena"))?;
    let total = u32::try_from(bundle.chunks.len()).map_err(|_| corrupt("arena"))?;
    base.checked_add(total)
        .and_then(|end| end.checked_add(1))
        .ok_or_else(|| corrupt("arena"))?;
    let mut real = Vec::with_capacity(bundle.atoms.len());
    for name in &bundle.atoms {
        real.push(vm.atoms.intern(name));
    }
    let mut bodies = Vec::with_capacity(bundle.chunks.len());
    for chunk in &bundle.chunks {
        let mut body = chunk.clone();
        body.name = if chunk.name.is_invalid() {
            Atom::INVALID
        } else {
            remap_atom(chunk.name, &real)?
        };
        body.atoms = chunk
            .atoms
            .iter()
            .map(|&atom| remap_atom(atom, &real))
            .collect::<Result<Vec<_>, _>>()?;
        for ic in &mut body.ics {
            ic.atom = remap_atom(ic.atom, &real)?;
        }
        for value in &mut body.consts {
            *value = decode_const(*value, bundle, vm)?;
        }
        for child in &mut body.child_chunks {
            let local = child.0.get();
            if local == 0 || local > total {
                return Err(corrupt("child"));
            }
            *child = nonzero_chunk(base.checked_add(local).ok_or_else(|| corrupt("id"))?)?;
        }
        verify_chunk(&body)?;
        bodies.push(body);
    }
    for (offset, body) in bodies.into_iter().enumerate() {
        let id = vm.chunks.push(body);
        if id.0.get() != base + offset as u32 + 1 {
            return Err(corrupt("arena id"));
        }
    }
    let sum = base.checked_add(bundle.root_chunk);
    let raw = sum.ok_or_else(|| corrupt("root"))?;
    nonzero_chunk(raw + 1)
}
struct BundleReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl<'a> BundleReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    fn take(&mut self, len: usize) -> Result<&'a [u8], JsError> {
        let end = self.pos.checked_add(len).ok_or_else(|| corrupt("len"))?;
        if end > self.bytes.len() {
            return Err(corrupt("short"));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, JsError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, JsError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }
    fn u32(&mut self) -> Result<u32, JsError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}
pub fn serialize_bundle(bundle: &CompiledBundle) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&bundle.version.to_le_bytes());
    out.push(u8::from(bundle.is_module));
    out.extend_from_slice(&bundle.root_chunk.to_le_bytes());
    out.extend_from_slice(&(bundle.atoms.len() as u32).to_le_bytes());
    for atom in &bundle.atoms {
        out.extend_from_slice(&(atom.len() as u32).to_le_bytes());
        out.extend_from_slice(atom.as_bytes());
    }
    out.extend_from_slice(&(bundle.literals.len() as u32).to_le_bytes());
    for units in &bundle.literals {
        out.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for &unit in units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    out.extend_from_slice(&(bundle.bigints.len() as u32).to_le_bytes());
    for bytes in &bundle.bigints {
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    out.extend_from_slice(&(bundle.chunks.len() as u32).to_le_bytes());
    for chunk in &bundle.chunks {
        let payload = serialize_chunk(chunk);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
    }
    let checksum = hash_words(0x9e37_79b9_7f4a_7c15, &out);
    out.extend_from_slice(&checksum.to_le_bytes());
    out
}
pub fn deserialize_bundle(bytes: &[u8]) -> Result<CompiledBundle, JsError> {
    if bytes.len() < 16 {
        return Err(corrupt("short"));
    }
    let split = bytes.len() - 8;
    let mut sum_bytes = [0u8; 8];
    sum_bytes.copy_from_slice(&bytes[split..]);
    if hash_words(0x9e37_79b9_7f4a_7c15, &bytes[..split]) != u64::from_le_bytes(sum_bytes) {
        return Err(corrupt("checksum"));
    }
    let mut r = BundleReader::new(&bytes[..split]);
    if r.take(4)? != BUNDLE_MAGIC {
        return Err(corrupt("magic"));
    }
    let version = r.u32()?;
    if version != WIND_BYTECODE_VERSION {
        return Err(corrupt("version"));
    }
    let module_flag = r.u8()?;
    if module_flag > 1 {
        return Err(corrupt("module"));
    }
    let root_chunk = r.u32()?;
    let atoms = read_atoms(&mut r)?;
    let literals = read_table(&mut r, read_units)?;
    let bigints = read_table(&mut r, read_blob)?;
    let chunks = read_table(&mut r, read_chunk)?;
    if r.pos != r.bytes.len() {
        return Err(corrupt("trailing"));
    }
    let bundle = CompiledBundle {
        root_chunk,
        chunks,
        atoms,
        literals,
        bigints,
        is_module: module_flag != 0,
        version,
    };
    validate_bundle_bounds(&bundle)?;
    Ok(bundle)
}
fn read_table<T>(
    r: &mut BundleReader<'_>,
    mut read: impl FnMut(&mut BundleReader<'_>) -> Result<T, JsError>,
) -> Result<Vec<T>, JsError> {
    let count = r.u32()?;
    let mut out = Vec::with_capacity(count.min(65_536) as usize);
    for _ in 0..count {
        out.push(read(r)?);
    }
    Ok(out)
}
fn read_blob(r: &mut BundleReader<'_>) -> Result<Vec<u8>, JsError> {
    let len = r.u32()? as usize;
    Ok(r.take(len)?.to_vec())
}
fn read_atoms(r: &mut BundleReader<'_>) -> Result<Vec<String>, JsError> {
    let raw = read_table(r, read_blob)?;
    let mut out = Vec::with_capacity(raw.len());
    for bytes in raw {
        let text = String::from_utf8(bytes).map_err(|_| corrupt("atom UTF-8"))?;
        out.push(text);
    }
    Ok(out)
}
fn read_units(r: &mut BundleReader<'_>) -> Result<Vec<u16>, JsError> {
    let len = r.u32()? as usize;
    let mut units = Vec::with_capacity(len.min(65_536));
    for _ in 0..len {
        units.push(r.u16()?);
    }
    Ok(units)
}
fn read_chunk(r: &mut BundleReader<'_>) -> Result<ChunkBody, JsError> {
    let len = r.u32()? as usize;
    decode_swap_chunk(r.take(len)?)
}
fn read_value(r: &mut BundleReader<'_>) -> Result<Value, JsError> {
    let bytes = r.take(8)?;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(bytes);
    Ok(Value::from_bits(u64::from_le_bytes(buf)))
}
fn read_ic(r: &mut BundleReader<'_>) -> Result<InlineCache, JsError> {
    Ok(InlineCache {
        atom: Atom(r.u32()?),
        shape: ShapeId(r.u32()?),
        slot_or_pic: r.u32()?,
        aux: r.u32()?,
    })
}
fn read_upvalue(r: &mut BundleReader<'_>) -> Result<UpvalueDesc, JsError> {
    let flag = r.u8()?;
    Ok(UpvalueDesc {
        is_local: flag != 0,
        index: r.u16()?,
    })
}
fn read_handler(r: &mut BundleReader<'_>) -> Result<ExceptionHandler, JsError> {
    Ok(ExceptionHandler {
        try_start: r.u32()?,
        try_end: r.u32()?,
        handler_pc: r.u32()?,
        catch_reg: r.u8()?,
        is_finally: r.u8()? != 0,
    })
}
fn decode_swap_chunk(payload: &[u8]) -> Result<ChunkBody, JsError> {
    if payload.len() < 14 || &payload[..4] != b"KSJB" {
        return Err(corrupt("chunk"));
    }
    let version = u16::from_le_bytes([payload[4], payload[5]]);
    if version != crate::compiler::SWAP_VERSION {
        return Err(corrupt("chunk version"));
    }
    let body_len = u32::from_le_bytes([payload[6], payload[7], payload[8], payload[9]]) as usize;
    if 10 + body_len + 4 != payload.len() {
        return Err(corrupt("chunk len"));
    }
    let mut r = BundleReader::new(&payload[10..10 + body_len]);
    let name = Atom(r.u32()?);
    let flags = ChunkFlags(r.u16()?);
    let param_count = r.u16()?;
    let length = r.u16()?;
    let max_regs = r.u16()?;
    let code = read_table(&mut r, |r| r.u32())?;
    let consts = read_table(&mut r, read_value)?;
    let atoms = read_table(&mut r, |r| r.u32().map(Atom))?;
    let ics = read_table(&mut r, read_ic)?;
    if r.u32()? != 0 {
        return Err(corrupt("pics"));
    }
    let upvalues = read_table(&mut r, read_upvalue)?;
    let handlers = read_table(&mut r, read_handler)?;
    let child_chunks = read_table(&mut r, |r| nonzero_chunk(r.u32()?))?;
    let spans = read_table(&mut r, |r| Ok(Span::new(r.u32()?, r.u32()?)))?;
    let source_span = Span::new(r.u32()?, r.u32()?);
    let expected_slots = r.u8()?;
    let ctor_samples = r.u8()?;
    if r.pos != r.bytes.len() {
        return Err(corrupt("chunk trailing"));
    }
    Ok(ChunkBody {
        name,
        flags,
        param_count,
        length,
        max_regs,
        code,
        consts,
        atoms,
        ics,
        pics: Vec::new(),
        upvalues,
        handlers,
        child_chunks,
        spans,
        source_span,
        expected_slots,
        ctor_samples,
    })
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct CacheKey {
    pub source_hash_128: u128,
    pub version: u32,
    pub is_module: bool,
}
impl CacheKey {
    pub fn for_source(source: &str, is_module: bool) -> Self {
        Self {
            source_hash_128: source_hash_128(source),
            version: WIND_BYTECODE_VERSION,
            is_module,
        }
    }
}
struct CacheEntry {
    bytes: Vec<u8>,
    last_used: u64,
}
pub struct CodeStore {
    budget_bytes: usize,
    pub used_bytes: usize,
    entries: FxHashMap<CacheKey, CacheEntry>,
    clock: u64,
    pub hits: u64,
    pub misses: u64,
}
impl Default for CodeStore {
    fn default() -> Self {
        Self::new(Self::DEFAULT_BUDGET_BYTES)
    }
}
impl CodeStore {
    pub const DEFAULT_BUDGET_BYTES: usize = 8 * 1024 * 1024;
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            used_bytes: 0,
            entries: FxHashMap::default(),
            clock: 0,
            hits: 0,
            misses: 0,
        }
    }
    pub fn contains_key(&self, key: &CacheKey) -> bool {
        self.entries.contains_key(key)
    }
    pub fn insert_bytes(&mut self, key: CacheKey, bytes: Vec<u8>) {
        self.clock = self.clock.wrapping_add(1);
        let len = bytes.len();
        let entry = CacheEntry {
            bytes,
            last_used: self.clock,
        };
        if let Some(old) = self.entries.insert(key, entry) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes.len());
        }
        self.used_bytes = self.used_bytes.saturating_add(len);
        self.evict_to_budget();
    }
    pub fn evict_to_budget(&mut self) {
        while self.used_bytes > self.budget_bytes {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key);
            let Some(victim) = victim else {
                self.used_bytes = 0;
                break;
            };
            if let Some(entry) = self.entries.remove(&victim) {
                self.used_bytes = self.used_bytes.saturating_sub(entry.bytes.len());
            }
        }
    }
    pub fn get_or_compile(
        &mut self,
        source: &str,
        is_module: bool,
    ) -> Result<CompiledBundle, JsError> {
        let key = CacheKey::for_source(source, is_module);
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = tick;
            if let Ok(bundle) = deserialize_bundle(&entry.bytes) {
                self.hits += 1;
                return Ok(bundle);
            }
        }
        if let Some(entry) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(entry.bytes.len());
        }
        self.misses += 1;
        let bundle = compile_source_detached(source, is_module)?;
        let bytes = serialize_bundle(&bundle);
        self.insert_bytes(key, bytes);
        Ok(bundle)
    }
}
pub fn source_hash_128(source: &str) -> u128 {
    let bytes = source.as_bytes();
    let lo = hash_words(0x243f_6a88_85a3_08d3, bytes);
    let hi = hash_words(0x1319_8a2e_0370_7344, bytes);
    (u128::from(hi) << 64) | u128::from(lo)
}
fn hash_words(seed: u64, bytes: &[u8]) -> u64 {
    let mut hash = seed ^ (bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        hash = mix_word(hash, u64::from_le_bytes(word));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut word = [0u8; 8];
        word[..rem.len()].copy_from_slice(rem);
        let tail = u64::from_le_bytes(word) ^ ((rem.len() as u64) << 56);
        hash = mix_word(hash, tail);
    }
    hash ^ (hash >> 32)
}
fn mix_word(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;
    const CASES: &str = include_str!("../../../scripts/hotpath/boa-cases.mjs");
    fn eval_loaded(bundle: &CompiledBundle) -> Result<Value, JsError> {
        let mut engine = Engine::new()?;
        let chunk = load_bundle_into_vm(bundle, &mut engine.realm_mut().vm)?;
        let vm = &mut engine.realm_mut().vm;
        let global = vm.global_object;
        let this = global.map_or(Value::UNDEFINED, Value::from_object);
        let value = vm.execute_chunk(chunk, this, &[], &mut crate::DefaultHost)?;
        crate::builtins::promise::drain_microtasks(vm, &mut crate::DefaultHost, 4096)?;
        Ok(value)
    }
    fn eval_source(source: &str) -> Result<Value, JsError> {
        let mut engine = Engine::new()?;
        engine.eval_value(source)
    }
    fn extract<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
        let rest = text.get(text.find(marker)? + marker.len()..)?;
        rest.get(..rest.find('`')?)
    }
    fn compile_case(text: &str) -> Option<String> {
        let chunk = extract(text, "chunks.push(`")?;
        let footer = extract(text, "const footer = `")?;
        let mut out = String::new();
        for i in 0..80usize {
            let piece = chunk.replace("${i + 3}", &(i + 3).to_string());
            out.push_str(&piece.replace("${i}", &i.to_string()));
        }
        let makers = (0..80).map(|i| format!("make{i}")).collect::<Vec<_>>();
        let helpers = (0..80).map(|i| format!("helper{i}")).collect::<Vec<_>>();
        let footer = footer
            .replace("${makers.join(\", \")}", &makers.join(", "))
            .replace("${helpers.join(\", \")}", &helpers.join(", "));
        out.push_str(&footer);
        Some(out)
    }
    #[cfg(not(feature = "gc_zeal"))]
    fn assert_parity(name: &str, source: &str) {
        let expected = eval_source(source).unwrap_or_else(|err| panic!("boa.{name}: {err}"));
        let bundle = compile_source_detached(source, false).expect("compile");
        let decoded = deserialize_bundle(&serialize_bundle(&bundle)).expect("deserialize");
        let got = eval_loaded(&decoded).unwrap_or_else(|err| panic!("run boa.{name}: {err}"));
        assert_eq!(got.to_bits(), expected.to_bits(), "boa.{name}");
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[test]
    fn roundtrip_execution_parity_across_boa_cases() {
        assert_eq!(eval_source("1 + 1").expect("control").as_i32(), Some(2));
        let markers = [
            ("numeric", "const numericSource = `"),
            ("oop", "const oopSource = `"),
            ("splay", "const splaySource = `"),
            ("deltablue", "const deltaBlueSource = `"),
        ];
        for (name, marker) in markers {
            let source = extract(CASES, marker).expect("marker");
            assert_parity(name, source);
        }
        let source = compile_case(CASES).expect("compile case");
        assert_parity("compile", &source);
    }
    #[test]
    fn bundle_roundtrips_literals_and_module_flag() {
        let src = "let s = 'héllo'; let b = 123456789012345678901234567890n; (s + ':' + b).length";
        let expected = eval_source(src).expect("fresh");
        let bundle = compile_source_detached(src, false).expect("compile");
        let decoded = deserialize_bundle(&serialize_bundle(&bundle)).expect("decode");
        assert!(!bundle.literals.is_empty() && !bundle.bigints.is_empty());
        let got = eval_loaded(&decoded).expect("run");
        assert_eq!(got.to_bits(), expected.to_bits());
        let module = compile_source_detached("export const answer = 42;", true);
        let module = module.expect("module");
        assert!(module.is_module && !bundle.is_module);
        let decoded = deserialize_bundle(&serialize_bundle(&module)).expect("decode");
        assert!(load_bundle_into_vm(&decoded, &mut Vm::new()).is_ok());
    }
    fn resign(mut bytes: Vec<u8>) -> Vec<u8> {
        let split = bytes.len() - 8;
        let sum = hash_words(0x9e37_79b9_7f4a_7c15, &bytes[..split]);
        bytes[split..].copy_from_slice(&sum.to_le_bytes());
        bytes
    }
    #[test]
    fn bundle_rejects_corruption_and_wrong_version() {
        let bundle = compile_source_detached("function f(a) { return a * 3 + 1; } f(4);", false);
        let bundle = bundle.expect("compile");
        let bytes = serialize_bundle(&bundle);
        let mut corrupt = bytes.clone();
        let mid = corrupt.len() / 2;
        corrupt[mid] ^= 0x5A;
        assert!(deserialize_bundle(&corrupt).is_err());
        assert!(deserialize_bundle(&bytes[..bytes.len() - 5]).is_err());
        let mut wrong = bytes.clone();
        wrong[4..8].copy_from_slice(&(WIND_BYTECODE_VERSION + 1).to_le_bytes());
        let err = deserialize_bundle(&resign(wrong)).expect_err("version");
        assert_eq!(err.kind, ErrorKind::InternalError);
        let mut bad = bundle;
        bad.root_chunk = 99;
        assert!(load_bundle_into_vm(&bad, &mut Vm::new()).is_err());
    }
    #[test]
    fn code_store_lru_evicts_by_bytes_and_recency() {
        let (a, b, c) = ("1 + 1", "2 + 2", "3 + 3");
        let size =
            |src: &str| serialize_bundle(&compile_source_detached(src, false).unwrap()).len();
        let (sa, sb, sc) = (size(a), size(b), size(c));
        let mut store = CodeStore::new(sa + sb + sc - 1);
        store.get_or_compile(a, false).expect("a");
        store.get_or_compile(b, false).expect("b");
        let stats = (store.hits, store.misses, store.used_bytes);
        assert_eq!(stats, (0, 2, sa + sb));
        store.get_or_compile(a, false).expect("a hit");
        store.get_or_compile(c, false).expect("c");
        let stats = (store.hits, store.misses, store.used_bytes);
        assert_eq!(stats, (1, 3, sa + sc));
        assert!(store.contains_key(&CacheKey::for_source(a, false)));
        assert!(!store.contains_key(&CacheKey::for_source(b, false)));
    }
    #[test]
    fn deserialize_is_faster_than_fresh_compile() {
        let source = compile_case(CASES).expect("compile case");
        let bytes = serialize_bundle(&compile_source_detached(&source, false).expect("compile"));
        let mut compile = Vec::with_capacity(9);
        let mut decode = Vec::with_capacity(9);
        for _ in 0..9 {
            let start = std::time::Instant::now();
            std::hint::black_box(compile_source_detached(&source, false).expect("c"));
            compile.push(start.elapsed().as_nanos());
            let start = std::time::Instant::now();
            std::hint::black_box(deserialize_bundle(&bytes).expect("d"));
            decode.push(start.elapsed().as_nanos());
        }
        compile.sort_unstable();
        decode.sort_unstable();
        let (c, d) = (compile[4], decode[4]);
        eprintln!("deserialize {}us vs compile {}us", d / 1000, c / 1000);
        assert!(d < c, "deserialize {d}ns vs compile {c}ns");
    }
}
