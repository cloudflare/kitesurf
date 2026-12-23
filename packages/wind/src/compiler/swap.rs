// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deterministic binary codec and eviction/restore for `ChunkBody` code swapping.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::verify_chunk;
use crate::error::{ErrorKind, JsError};
use crate::host::CodeStore;
use crate::value::{ChunkId, Value};
use crate::vm::CallFrame;

const MAGIC: &[u8; 4] = b"KSJB";
pub(crate) const SWAP_VERSION: u16 = 4;

fn corrupt(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

/// CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
        }
    }

    fn u8(&mut self, value: u8) {
        self.out.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.out.extend_from_slice(&value.to_le_bytes());
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], JsError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| corrupt("chunk length overflow"))?;
        if end > self.bytes.len() {
            return Err(corrupt("truncated swapped chunk payload"));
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

    fn u64(&mut self) -> Result<u64, JsError> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }

    fn len(&mut self) -> Result<usize, JsError> {
        Ok(self.u32()? as usize)
    }
}

fn write_body(body: &ChunkBody, w: &mut Writer) -> Result<(), JsError> {
    w.u32(body.name.0);
    w.u32(body.inferred_name.0);
    w.u16(body.flags.0);
    w.u16(body.param_count);
    w.u16(body.length);
    w.u16(body.max_regs);
    w.u32(body.code.len() as u32);
    for &word in &body.code {
        w.u32(word);
    }
    w.u32(body.consts.len() as u32);
    for value in &body.consts {
        w.u64(value.to_bits());
    }
    write_atoms(&body.atoms, w);
    write_ics(&body.ics, w);
    write_pics(&body.pics, w);
    write_upvalues(&body.upvalues, w);
    write_handlers(&body.handlers, w);
    w.u32(body.child_chunks.len() as u32);
    for chunk in &body.child_chunks {
        w.u32(chunk.0.get());
    }
    write_spans(&body.spans, w);
    w.u32(body.source_span.start);
    w.u32(body.source_span.end);
    w.u32(body.body_start);
    w.u8(body.expected_slots);
    w.u8(body.ctor_samples);
    Ok(())
}

fn write_spans(spans: &SpanTable, w: &mut Writer) {
    w.u32(spans.words);
    w.u32(spans.origin);
    w.u32(spans.runs.len() as u32);
    w.out.extend_from_slice(&spans.runs);
    w.u32(spans.index.len() as u32);
    for checkpoint in &spans.index {
        w.u32(checkpoint.word);
        w.u32(checkpoint.byte);
        w.u32(checkpoint.start);
    }
}

fn write_atoms(atoms: &[Atom], w: &mut Writer) {
    w.u32(atoms.len() as u32);
    for atom in atoms {
        w.u32(atom.0);
    }
}

fn write_ics(ics: &[InlineCache], w: &mut Writer) {
    w.u32(ics.len() as u32);
    for ic in ics {
        w.u32(ic.atom.0);
        w.u32(ic.shape.0);
        w.u32(ic.slot_or_pic);
        w.u32(ic.aux);
    }
}

fn write_pics(pics: &[PicTable], w: &mut Writer) {
    w.u32(pics.len() as u32);
    for pic in pics {
        w.u8(pic.len);
        for entry in &pic.entries {
            w.u32(entry.shape.0);
            w.u32(entry.slot_or_target);
            w.u32(entry.aux);
        }
    }
}

fn write_upvalues(ups: &[UpvalueDesc], w: &mut Writer) {
    w.u32(ups.len() as u32);
    for up in ups {
        w.u8(u8::from(up.is_local));
        w.u16(up.index);
    }
}

fn write_handlers(handlers: &[ExceptionHandler], w: &mut Writer) {
    w.u32(handlers.len() as u32);
    for h in handlers {
        w.u32(h.try_start);
        w.u32(h.try_end);
        w.u32(h.handler_pc);
        w.u8(h.catch_reg);
        w.u8(u8::from(h.is_finally));
    }
}

/// Serializes `body` deterministically with header, length, and trailing CRC-32.
pub fn serialize_chunk(body: &ChunkBody) -> Vec<u8> {
    let mut payload = Writer::new(1024);
    let _ = write_body(body, &mut payload);
    let payload_bytes = payload.out;
    let checksum = crc32(&payload_bytes);
    let mut out = Writer::new(payload_bytes.len() + 16);
    out.out.extend_from_slice(MAGIC);
    out.u16(SWAP_VERSION);
    out.u32(payload_bytes.len() as u32);
    out.out.extend_from_slice(&payload_bytes);
    out.u32(checksum);
    out.out
}

fn read_body(body_bytes: &[u8]) -> Result<ChunkBody, JsError> {
    let mut r = Reader::new(body_bytes);
    let name = Atom(r.u32()?);
    let inferred_name = Atom(r.u32()?);
    let flags = ChunkFlags(r.u16()?);
    let param_count = r.u16()?;
    let length = r.u16()?;
    let max_regs = r.u16()?;
    let code = read_code(&mut r)?;
    let consts = read_consts(&mut r)?;
    let atoms = read_atoms(&mut r)?;
    let ics = read_ics(&mut r)?;
    let pics = read_pics(&mut r)?;
    let upvalues = read_upvalues(&mut r)?;
    let handlers = read_handlers(&mut r)?;
    let child_chunks = read_children(&mut r)?;
    let spans = read_spans(&mut r)?;
    let source_span = crate::error::Span::new(r.u32()?, r.u32()?);
    let body_start = r.u32()?;
    let expected_slots = r.u8()?;
    let ctor_samples = r.u8()?;
    if r.pos != body_bytes.len() {
        return Err(corrupt("trailing bytes in swapped chunk"));
    }
    Ok(ChunkBody {
        name,
        inferred_name,
        flags,
        param_count,
        length,
        max_regs,
        code,
        consts,
        atoms,
        ics,
        pics,
        upvalues,
        handlers,
        child_chunks,
        spans,
        source_span,
        text_span: crate::error::Span::default(),
        body_start,
        expected_slots,
        ctor_samples,
    })
}

fn read_code(r: &mut Reader<'_>) -> Result<Vec<u32>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(65_536));
    for _ in 0..len {
        out.push(r.u32()?);
    }
    Ok(out)
}

fn read_consts(r: &mut Reader<'_>) -> Result<Vec<Value>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(65_536));
    for _ in 0..len {
        out.push(Value::from_bits(r.u64()?));
    }
    Ok(out)
}

fn read_atoms(r: &mut Reader<'_>) -> Result<Vec<Atom>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(65_536));
    for _ in 0..len {
        out.push(Atom(r.u32()?));
    }
    Ok(out)
}

fn read_ics(r: &mut Reader<'_>) -> Result<Vec<InlineCache>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(65_536));
    for _ in 0..len {
        out.push(InlineCache {
            atom: Atom(r.u32()?),
            shape: crate::value::ShapeId(r.u32()?),
            slot_or_pic: r.u32()?,
            aux: r.u32()?,
        });
    }
    Ok(out)
}

fn read_pics(r: &mut Reader<'_>) -> Result<Vec<PicTable>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(4096));
    for _ in 0..len {
        let mut pic = PicTable {
            len: r.u8()?,
            ..Default::default()
        };
        for entry in &mut pic.entries {
            entry.shape = crate::value::ShapeId(r.u32()?);
            entry.slot_or_target = r.u32()?;
            entry.aux = r.u32()?;
        }
        out.push(pic);
    }
    Ok(out)
}

fn read_upvalues(r: &mut Reader<'_>) -> Result<Vec<UpvalueDesc>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(4096));
    for _ in 0..len {
        let flag = r.u8()?;
        let index = r.u16()?;
        out.push(UpvalueDesc {
            is_local: flag != 0,
            index,
        });
    }
    Ok(out)
}

fn read_handlers(r: &mut Reader<'_>) -> Result<Vec<ExceptionHandler>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(4096));
    for _ in 0..len {
        out.push(ExceptionHandler {
            try_start: r.u32()?,
            try_end: r.u32()?,
            handler_pc: r.u32()?,
            catch_reg: r.u8()?,
            is_finally: r.u8()? != 0,
        });
    }
    Ok(out)
}

fn read_children(r: &mut Reader<'_>) -> Result<Vec<ChunkId>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(4096));
    for _ in 0..len {
        let raw = r.u32()?;
        let nz = core::num::NonZeroU32::new(raw)
            .ok_or_else(|| corrupt("child chunk id must be nonzero"))?;
        out.push(ChunkId::new(nz));
    }
    Ok(out)
}

fn read_spans(r: &mut Reader<'_>) -> Result<SpanTable, JsError> {
    let words = r.u32()?;
    let origin = r.u32()?;
    let len = r.len()?;
    let runs = r.take(len)?.into();
    let len = r.len()?;
    let mut index = Vec::with_capacity(len.min(4096));
    for _ in 0..len {
        index.push(Checkpoint {
            word: r.u32()?,
            byte: r.u32()?,
            start: r.u32()?,
        });
    }
    Ok(SpanTable {
        words,
        origin,
        runs,
        index: index.into(),
    })
}

/// Deserializes a chunk serialized by [`serialize_chunk`], validating CRC and bounds.
pub fn deserialize_chunk(bytes: &[u8]) -> Result<ChunkBody, JsError> {
    if bytes.len() < 14 {
        return Err(corrupt("swapped chunk is shorter than header"));
    }
    let mut r = Reader::new(bytes);
    if r.take(4)? != MAGIC {
        return Err(corrupt("invalid swapped chunk magic"));
    }
    let version = r.u16()?;
    if version != SWAP_VERSION {
        return Err(corrupt("unsupported swapped chunk version"));
    }
    let payload_len = r.len()?;
    let payload_start = r.pos;
    let payload_end = payload_start
        .checked_add(payload_len)
        .ok_or_else(|| corrupt("swapped chunk length overflow"))?;
    let total = payload_end
        .checked_add(4)
        .ok_or_else(|| corrupt("swapped chunk payload overflow"))?;
    if total > bytes.len() {
        return Err(corrupt("truncated swapped chunk payload"));
    }
    let payload = &bytes[payload_start..payload_end];
    let stored_crc = {
        let mut crc_bytes = [0u8; 4];
        crc_bytes.copy_from_slice(&bytes[payload_end..total]);
        u32::from_le_bytes(crc_bytes)
    };
    if crc32(payload) != stored_crc {
        return Err(corrupt("swapped chunk CRC mismatch"));
    }
    if total != bytes.len() {
        return Err(corrupt("trailing bytes after swapped chunk"));
    }
    read_body(payload)
}

/// Evicts a resident chunk into `store` when it is large enough and none of `frames` runs it.
/// Those hold addresses into its code, and they are the only record of what is running.
pub fn evict_chunk(
    chunks: &mut ChunkArena,
    frames: &[CallFrame],
    id: ChunkId,
    store: &dyn CodeStore,
) -> Result<bool, JsError> {
    chunks.drop_unwanted(store);
    let Some(chunk) = chunks.get_mut(id) else {
        return Err(corrupt("unknown chunk id for eviction"));
    };
    if frames.iter().any(|frame| frame.chunk == id) {
        return Ok(false);
    }
    let ChunkStorage::Resident(body) = &mut chunk.storage else {
        return Ok(false);
    };
    if body
        .code
        .first()
        .is_some_and(|word| decode_op(*word) == Opcode::CompileLazy)
    {
        return Ok(false);
    }
    clear_swap_caches(body);
    let bytes = serialize_chunk(body);
    if bytes.len() < store.min_bytes() {
        return Ok(false);
    }
    let Some(key) = store.put(&bytes) else {
        return Ok(false);
    };
    let checksum = crc32(&bytes);
    let byte_len = bytes.len() as u32;
    chunk.storage = ChunkStorage::Swapped(Box::new(SwappedChunk {
        key: u64::from(key),
        byte_len,
        crc32: checksum,
        roots: body
            .consts
            .iter()
            .copied()
            .filter(|v| v.is_gc_managed())
            .collect(),
        atoms: body.referenced_atoms().collect(),
        children: body.child_chunks.as_slice().into(),
        name: body.name,
        inferred_name: body.inferred_name,
        length: body.length,
        flags: body.flags.0,
    }));
    chunks.note_eviction();
    Ok(true)
}

/// Pressure rounds that spare a chunk after it was restored, so it does not go out again at once.
pub(crate) const SPARE_ROUNDS: u8 = 4;

/// Empties everything that a chunk carries from running: inline caches, polymorphic tables and
/// private keys. Stored code must start without them.
fn clear_swap_caches(body: &mut ChunkBody) {
    for cache in &mut body.ics {
        *cache = InlineCache::new(cache.atom);
    }
    body.pics.clear();
}

/// A constant that is not managed by the collector must be a real value with canonical bits.
fn valid_constant(value: Value) -> bool {
    if value.is_dead_poison() {
        return false;
    }
    if value.is_f64() {
        let bits = value.to_bits();
        return !f64::from_bits(bits).is_nan() || bits == crate::value::CANON_NAN;
    }
    if value.is_i32() {
        return true;
    }
    [
        Value::UNDEFINED,
        Value::NULL,
        Value::FALSE,
        Value::TRUE,
        Value::EMPTY,
    ]
    .contains(&value)
}

fn verify_restored_constants(body: &ChunkBody, roots: &[Value]) -> Result<(), JsError> {
    let mut allowed: Vec<u64> = roots.iter().map(|value| value.to_bits()).collect();
    allowed.sort_unstable();
    for &value in &body.consts {
        if value.is_gc_managed() {
            if allowed.binary_search(&value.to_bits()).is_err() {
                return Err(corrupt("swapped chunk constant is not a root"));
            }
        } else if !valid_constant(value) {
            return Err(corrupt("swapped chunk has an invalid constant"));
        }
    }
    Ok(())
}

/// Restores a swapped chunk from `store`, returning `InternalError` on missing or corrupt data.
pub fn restore_chunk(
    chunks: &mut ChunkArena,
    id: ChunkId,
    store: &dyn CodeStore,
) -> Result<(), JsError> {
    chunks.drop_unwanted(store);
    let Some(chunk) = chunks.get_mut(id) else {
        return Err(corrupt("unknown chunk id for restore"));
    };
    let (key, byte_len, expected_crc, roots) = match &chunk.storage {
        ChunkStorage::Resident(_) => return Ok(()),
        ChunkStorage::Swapped(meta) => (meta.key, meta.byte_len, meta.crc32, meta.roots.to_vec()),
        ChunkStorage::Freed(_) => return Err(corrupt("the chunk was freed")),
    };
    let key32 = u32::try_from(key).map_err(|_| corrupt("swapped chunk key out of range"))?;
    let mut bytes = Vec::with_capacity(byte_len as usize);
    if !store.read(key32, 0, byte_len as usize, &mut bytes) || bytes.len() != byte_len as usize {
        return Err(corrupt("missing swapped chunk bytes"));
    }
    if crc32(&bytes) != expected_crc {
        return Err(corrupt("swapped chunk CRC corruption"));
    }
    let body = deserialize_chunk(&bytes)?;
    verify_chunk(&body).map_err(|_| corrupt("swapped chunk failed verification"))?;
    verify_restored_constants(&body, &roots)?;
    chunk.storage = ChunkStorage::Resident(Box::new(body));
    chunk.entry = Entry::default();
    chunk.spare_rounds = SPARE_ROUNDS;
    store.release(key32, byte_len as usize);
    Ok(())
}

/// Evicts a chunk for a pressure round unless a recent restore still spares it.
pub fn evict_chunk_round(
    chunks: &mut ChunkArena,
    frames: &[CallFrame],
    id: ChunkId,
    store: &dyn CodeStore,
) -> Result<bool, JsError> {
    if let Some(chunk) = chunks.get_mut(id) {
        if chunk.spare_rounds > 0 {
            chunk.spare_rounds -= 1;
            return Ok(false);
        }
    }
    evict_chunk(chunks, frames, id, store)
}
