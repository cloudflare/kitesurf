// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deterministic binary codec and eviction/restore for `ChunkBody` code swapping.

use crate::atom::Atom;
use crate::compiler::bytecode::decode::instruction_words;
use crate::compiler::bytecode::*;
use crate::error::{ErrorKind, JsError};
use crate::host::CodeStore;
use crate::vm::{CallFrame, GlobalBinding};

const MAGIC: &[u8; 4] = b"KSJB";
pub(crate) const SWAP_VERSION: u16 = 27;

fn corrupt(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

#[inline(always)]
fn sip_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

fn siphash24(k0: u64, k1: u64, bytes: &[u8]) -> u64 {
    let mut v0 = k0 ^ 0x736f_6d65_7073_6575;
    let mut v1 = k1 ^ 0x646f_7261_6e64_6f6d;
    let mut v2 = k0 ^ 0x6c79_6765_6e65_7261;
    let mut v3 = k1 ^ 0x7465_6462_7974_6573;
    let (blocks, tail) = bytes.as_chunks::<8>();
    for block in blocks {
        let message = u64::from_le_bytes(*block);
        v3 ^= message;
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= message;
    }
    let mut last = (bytes.len() as u64) << 56;
    for (index, &byte) in tail.iter().enumerate() {
        last |= u64::from(byte) << (8 * index);
    }
    v3 ^= last;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= last;
    v2 ^= 0xff;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^ v1 ^ v2 ^ v3
}

/// 128-bit keyed SipHash-2-4 digest of serialized chunk bytes.
#[optimize(size)]
pub(crate) fn chunk_digest(key: [u64; 2], bytes: &[u8]) -> [u8; 16] {
    const DOMAIN: u64 = 0x9e37_79b9_7f4a_7c15;
    let first = siphash24(key[0], key[1], bytes);
    let second = siphash24(key[0] ^ DOMAIN, key[1].rotate_left(32) ^ DOMAIN, bytes);
    let mut digest = [0u8; 16];
    digest[..8].copy_from_slice(&first.to_le_bytes());
    digest[8..].copy_from_slice(&second.to_le_bytes());
    digest
}

fn digest_matches(expected: &[u8; 16], actual: &[u8; 16]) -> bool {
    let mut diff = 0u8;
    let mut index = 0;
    while index < expected.len() {
        diff |= expected[index] ^ actual[index];
        index += 1;
    }
    diff == 0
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

    fn slice(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn u16(&mut self, value: u16) {
        self.slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.slice(&value.to_le_bytes());
    }

    #[optimize(size)]
    fn list<T>(&mut self, items: &[T], write: fn(&mut Self, &T)) {
        self.u32(items.len() as u32);
        for item in items {
            write(self, item);
        }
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

    #[optimize(size)]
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

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], JsError> {
        let mut array = [0u8; N];
        array.copy_from_slice(self.take(N)?);
        Ok(array)
    }

    fn u16(&mut self) -> Result<u16, JsError> {
        Ok(u16::from_le_bytes(self.bytes()?))
    }

    fn u32(&mut self) -> Result<u32, JsError> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }

    fn u64(&mut self) -> Result<u64, JsError> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }

    fn len(&mut self) -> Result<usize, JsError> {
        Ok(self.u32()? as usize)
    }
}

#[optimize(size)]
fn read_vec<T>(
    r: &mut Reader<'_>,
    cap: usize,
    read: fn(&mut Reader<'_>) -> Result<T, JsError>,
) -> Result<Vec<T>, JsError> {
    let len = r.len()?;
    let mut out = Vec::with_capacity(len.min(cap).min(r.remaining()));
    for _ in 0..len {
        out.push(read(r)?);
    }
    Ok(out)
}

#[optimize(size)]
fn write_body_head(body: &ChunkBody, w: &mut Writer) {
    w.u32(body.name.0);
    w.u16(body.flags.0 & !ChunkFlags::SCAN_MASK);
    w.u16(body.param_count);
    w.u16(body.max_regs);
}

#[optimize(size)]
fn write_body_tail(body: &ChunkBody, w: &mut Writer, stored: bool) {
    w.list(&body.consts, |w, value| w.u64(value.to_bits()));
    if stored {
        w.list(&body.ics, |w, ic| {
            let cache = InlineCache::new(ic.atom);
            w.u32(cache.atom.0);
            w.u32(cache.shape.0);
            w.u32(cache.slot_or_pic());
            w.u32(cache.aux());
        });
    } else {
        w.list(&body.ics, |w, ic| {
            w.u32(ic.atom.0);
            w.u32(ic.shape.0);
            w.u32(ic.slot_or_pic());
            w.u32(ic.aux());
        });
    }
    if stored {
        w.u32(0);
    } else {
        w.list(&body.pics, |w, pic| {
            w.u8(pic.len() as u8);
            for index in 0..8 {
                let entry = pic.entry(index);
                if entry.is_empty() {
                    w.u32(0);
                    w.u32(0);
                    w.u32(0);
                } else {
                    w.u32(entry.shape().0);
                    w.u32(entry.slot_or_target);
                    w.u32(entry.aux());
                }
        });
    }
    w.list(&body.upvalues, |w, up| {
        w.u8(u8::from(up.is_local));
        w.u16(up.index);
    });
        w.u32(h.try_start);
        w.u32(h.try_end);
        w.u32(h.handler_pc);
        w.u8(h.catch_reg);
        w.u8(u8::from(h.is_finally));
    });
    w.u32(body.source_span.start);
    w.u32(body.source_span.end);
    w.u8(body.expected_slots);
    w.u8(body.ctor_samples);
}

#[optimize(size)]
fn write_stored_code(
    body: &ChunkBody,
    w: &mut Writer,
    globals: Option<&[GlobalBinding]>,
) -> Result<(), JsError> {
    let Some(globals) = globals else {
        w.list(&body.code, |w, word| w.u32(*word));
        return Ok(());
    };
    let code_len = u32::try_from(body.code.len()).map_err(|_| corrupt("chunk code too long"))?;
    w.u32(code_len);
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        let words = instruction_words(word);
        w.u32(try_stored_word(body, word, globals)?);
        for extra in 1..words {
            if let Some(&tail) = body.code.get(pc + extra) {
                w.u32(tail);
            }
        }
        pc += words;
    }
    Ok(())
}

/// The word that name_globals leaves for word, without mutating body.
pub(crate) fn stored_word(body: &ChunkBody, word: u32, globals: &[GlobalBinding]) -> u32 {
    try_stored_word(body, word, globals).unwrap_or(word)
}

/// Fallible form of `stored_word` that never rewrites a global to atom zero.
pub(crate) fn try_stored_word(
    body: &ChunkBody,
    word: u32,
    globals: &[GlobalBinding],
) -> Result<u32, JsError> {
    let (op, reg) = (decode_op(word), decode_a(word));
    if op == Opcode::SetGlobalSlot {
        Ok(encode_abx(
            Opcode::Ext,
            ExtOp::SetGlobalIc as u8,
            u16::from(reg),
        ))
    } else if op == Opcode::GetGlobalSlot {
        let binding = globals
            .get(usize::from(decode_bx(word)))
            .ok_or_else(|| corrupt("global slot out of range"))?;
        let index = body
            .atoms()
            .iter()
            .position(|&atom| atom == binding.atom)
            .ok_or_else(|| corrupt("global atom missing from chunk"))?;
        let index = u16::try_from(index).map_err(|_| corrupt("global atom index out of range"))?;
        Ok(encode_abx(Opcode::GetGlobalIc, reg, index))
    } else {
        Ok(word)
    }
}

    read_vec(r, 4096, read_const_array_max)
}

fn read_const_array_max(r: &mut Reader<'_>) -> Result<ConstArray, JsError> {
    read_const_array(r, crate::builtins::MAX_DENSE_ARRAY_LEN as usize)
#[optimize(size)]
    w.u32(spans.origin);
    w.u32(spans.runs.len() as u32);
    w.slice(&spans.runs);
        w.u32(checkpoint.word);
        w.u32(checkpoint.byte);
        w.u32(checkpoint.start);
    });
}

/// Serializes `body` deterministically with header and length.
#[optimize(size)]
pub fn serialize_chunk(body: &ChunkBody) -> Vec<u8> {
    let mut payload = Writer::new(1024);
    write_body_head(body, &mut payload);
    payload.list(&body.code, |w, word| w.u32(*word));
    write_body_tail(body, &mut payload, false);
    wrap_payload(payload.out)
}

/// Serializes `body` as stored code with cleared caches and optionally named globals.
#[optimize(size)]
fn serialize_store(
    body: &ChunkBody,
    globals: Option<&[GlobalBinding]>,
) -> Result<Vec<u8>, JsError> {
    let mut payload = Writer::new(1024);
    write_body_head(body, &mut payload);
    write_stored_code(body, &mut payload, globals)?;
    write_body_tail(body, &mut payload, true);
    Ok(wrap_payload(payload.out))
}

#[optimize(size)]
fn wrap_payload(payload_bytes: Vec<u8>) -> Vec<u8> {
    let mut out = Writer::new(payload_bytes.len() + 10);
    out.slice(MAGIC);
    out.u32(payload_bytes.len() as u32);
    out.slice(&payload_bytes);
    out.out
}

#[optimize(size)]
fn read_body(body_bytes: &[u8]) -> Result<ChunkBody, JsError> {
    let mut r = Reader::new(body_bytes);
    let name = Atom(r.u32()?);
    let param_count = r.u16()?;
    let max_regs = r.u16()?;
    let consts = read_vec(&mut r, 65_536, |r| Ok(Value::from_bits(r.u64()?)))?;
    let atoms = read_vec(&mut r, 65_536, |r| Ok(Atom(r.u32()?)))?;
    let ics = read_vec(&mut r, 65_536, |r| {
    let pics = read_vec(&mut r, 4096, |r| {
        }
        Ok(pic)
    let upvalues = read_vec(&mut r, 4096, |r| {
        let flag = r.u8()?;
        let index = r.u16()?;
        Ok(UpvalueDesc {
            is_local: flag != 0,
            index,
        })
    })?;
    let handlers = read_vec(&mut r, 4096, |r| {
        Ok(ExceptionHandler {
            try_start: r.u32()?,
            try_end: r.u32()?,
            handler_pc: r.u32()?,
            catch_reg: r.u8()?,
            is_finally: r.u8()? != 0,
        })
    let child_chunks = read_vec(&mut r, 4096, |r| {
        let raw = r.u32()?;
        let nz = core::num::NonZeroU32::new(raw)
            .ok_or_else(|| corrupt("child chunk id must be nonzero"))?;
        Ok(ChunkId::new(nz))
    })?;
    let source_span = crate::error::Span::new(r.u32()?, r.u32()?);
    let body_start = r.u32()?;
    let expected_slots = r.u8()?;
    let ctor_samples = r.u8()?;
    if r.pos != body_bytes.len() {
        return Err(corrupt("trailing bytes in swapped chunk"));
    }
        name,
        flags,
        param_count,
        max_regs,
        code,
        consts,
        ics,
        pics,
        upvalues,
        spans,
        source_span,
        expected_slots,
        ctor_samples,
}

#[optimize(size)]
    let len = r.len()?;
    let index = read_vec(r, 4096, |r| {
        Ok(Checkpoint {
        })
    })?;
}

/// Deserializes a chunk serialized by [`serialize_chunk`], validating header and bounds.
#[optimize(size)]
pub fn deserialize_chunk(bytes: &[u8]) -> Result<ChunkBody, JsError> {
    if bytes.len() < 10 {
        return Err(corrupt("swapped chunk is shorter than header"));
    }
    let mut r = Reader::new(bytes);
    if r.take(4)? != MAGIC {
        return Err(corrupt("invalid swapped chunk magic"));
    }
    let version = r.u16()?;
        return Err(corrupt("unsupported swapped chunk version"));
    }
    let payload_len = r.len()?;
    let payload_start = r.pos;
    let payload_end = payload_start
        .checked_add(payload_len)
        .ok_or_else(|| corrupt("swapped chunk length overflow"))?;
    if payload_end > bytes.len() {
        return Err(corrupt("truncated swapped chunk payload"));
    }
    if payload_end != bytes.len() {
        return Err(corrupt("trailing bytes after swapped chunk"));
    }
    read_body(&bytes[payload_start..payload_end])
}

#[optimize(size)]
    chunks: &mut ChunkArena,
    id: ChunkId,
    store: &dyn CodeStore,
) -> Result<bool, JsError> {
    evict_chunk_named(chunks, frames, id, store, None)
}

/// Evicts a resident chunk, naming globals in the stored bytes when `globals` is given.
#[optimize(size)]
pub(crate) fn evict_chunk_named(
    chunks: &mut ChunkArena,
    frames: &[CallFrame],
    id: ChunkId,
    store: &dyn CodeStore,
    globals: Option<&[GlobalBinding]>,
) -> Result<bool, JsError> {
    let swap_key = chunks.swap_key();
    let Some(chunk) = chunks.get_mut(id) else {
        return Err(corrupt("unknown chunk id for eviction"));
    };
        return Ok(false);
    }
    };
    if body
        .code
        .first()
        .is_some_and(|word| decode_op(*word) == Opcode::CompileLazy)
    {
        return Ok(false);
    }
    let Ok(bytes) = serialize_store(body, globals) else {
        return Ok(false);
    };
    if bytes.len() < store.min_bytes() {
        return Ok(false);
    }
    let Some(key) = store.put(&bytes) else {
        return Ok(false);
    };
    let digest = chunk_digest(swap_key, &bytes);
    let byte_len = bytes.len() as u32;
        key: u64::from(key),
        byte_len,
        digest,
        name: body.name,
        inferred_name: body.inferred_name,
        length: body.length,
        flags: body.flags.0,
    Ok(true)
}

/// Pressure rounds that spare a chunk after it was restored, so it does not go out again at once.
pub(crate) const SPARE_ROUNDS: u8 = 4;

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
    crate::cold_sort::cold_sort_u64(&mut allowed);
    for &value in &body.consts {
        if value.is_gc_managed() {
            if allowed.binary_search(&value.to_bits()).is_err() {
                return Err(corrupt("swapped chunk constant is not a root"));
            }
        } else if !valid_constant(value) {
            return Err(corrupt("swapped chunk has an invalid constant"));
        }
    }
    for array in body.const_arrays() {
        if let ConstArray::Values(values) = array {
            for &value in values.iter() {
                if value.is_gc_managed() && allowed.binary_search(&value.to_bits()).is_err() {
                    return Err(corrupt("swapped const array value is not a root"));
                }
            }
        }
    }
    Ok(())
}

/// Restores a swapped chunk from `store`, returning `InternalError` on missing or corrupt data.
#[optimize(size)]
    chunks: &mut ChunkArena,
    id: ChunkId,
    store: &dyn CodeStore,
) -> Result<(), JsError> {
    let swap_key = chunks.swap_key();
    let (key, byte_len, digest, roots, source_id) = {
            ChunkStorage::Swapped(meta) => (
                meta.key,
                meta.byte_len,
                meta.digest,
                meta.roots.to_vec(),
                meta.source_id,
            ),
    };
    let key32 = u32::try_from(key).map_err(|_| corrupt("swapped chunk key out of range"))?;
    let mut bytes = Vec::with_capacity(byte_len as usize);
    if !store.read(key32, 0, byte_len as usize, &mut bytes) || bytes.len() != byte_len as usize {
        return Err(corrupt("missing swapped chunk bytes"));
    }
    if !digest_matches(&digest, &chunk_digest(swap_key, &bytes)) {
        return Err(corrupt("swapped chunk digest mismatch"));
    }
    let body = deserialize_chunk(&bytes)?;
    verify_restored_constants(&body, &roots)?;
    chunk.storage = ChunkStorage::Resident(Box::new(body));
    store.release(key32, byte_len as usize);
    Ok(())
}

/// Evicts a chunk for a pressure round unless a recent restore still spares it.
    chunks: &mut ChunkArena,
    frames: &[CallFrame],
    id: ChunkId,
    store: &dyn CodeStore,
) -> Result<bool, JsError> {
        return Ok(false);
    }
    evict_chunk(chunks, frames, id, store)
}
    struct RefuseStore {
        min: usize,
        put_ok: bool,
    }

    impl CodeStore for RefuseStore {
        fn min_bytes(&self) -> usize {
            self.min
        }

        fn put(&self, _bytes: &[u8]) -> Option<u32> {
            self.put_ok.then_some(1)
        }

        fn read(&self, _key: u32, _offset: usize, _len: usize, _out: &mut Vec<u8>) -> bool {
            false
        }

        fn release(&self, _key: u32, _len: usize) {}
    }

    fn cached_chunk(chunks: &mut ChunkArena) -> ChunkId {
        let mut pic = PicTable::default();
        pic.set_entry(0, PicEntry::new(ShapeId(7), 9, 0));
        let body = ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ics: Box::from([InlineCache::with_fields(Atom(1), ShapeId(7), 3, 0)]),
            pics: Box::from([pic]),
            ..ChunkBody::default()
        };
    }

    #[test]
    fn refused_eviction_keeps_inline_caches() {
        let mut chunks = ChunkArena::new();
        let id = cached_chunk(&mut chunks);
        let below = RefuseStore {
            min: usize::MAX,
            put_ok: true,
        };
        assert!(!evict_chunk(&mut chunks, &[], id, &below).expect("refused below min"));
        let full = RefuseStore {
            min: 0,
            put_ok: false,
        };
        assert!(!evict_chunk(&mut chunks, &[], id, &full).expect("refused by put"));
        let body = chunks
            .get(id)
            .and_then(Chunk::as_resident)
            .expect("still resident");
        assert_eq!(body.ics[0].shape, ShapeId(7));
        assert_eq!(body.ics[0].slot_or_pic(), 3);
        assert_eq!(body.pics.len(), 1);
        assert_eq!(body.pics[0].entry(0).shape(), ShapeId(7));
        assert_eq!(body.pics[0].entry(0).slot_or_target, 9);
    }


    #[test]
    fn large_chunks_round_trip_past_read_vec_caps() {
        let code = vec![encode_abx(Opcode::LoadSmi, 0, 0); 70_000];
        let consts = vec![Value::from_i32(3); 70_000];
        let upvalues = vec![
            UpvalueDesc {
                is_local: true,
                index: 1,
            };
            5_000
        ];
        let body = ChunkBody {
            code: code.into_boxed_slice(),
            consts,
            upvalues,
            ..ChunkBody::default()
        };
        let decoded = deserialize_chunk(&serialize_chunk(&body)).expect("large chunk");
        assert_eq!(decoded.code.len(), 70_000);
        assert_eq!(decoded.consts.len(), 70_000);
        assert_eq!(decoded.upvalues.len(), 5_000);
    }

    #[test]
    fn stored_word_reports_missing_global_atoms_instead_of_zero() {
        let word = encode_abx(Opcode::GetGlobalSlot, 1, 0);
        let globals = [GlobalBinding::new(Atom(9), Value::UNDEFINED, true)];
        let missing = ChunkBody {
            code: Box::from([word]),
            ..ChunkBody::default()
        };
        assert!(try_stored_word(&missing, word, &globals).is_err());
        assert_eq!(stored_word(&missing, word, &globals), word);
        let mut named = ChunkBody {
            code: Box::from([word]),
            ..ChunkBody::default()
        };
        named.cold = ChunkBody::pack_cold(
            vec![Atom(9)],
            Box::default(),
            Vec::new(),
            Box::default(),
            Box::default(),
            0,
        );
        assert_eq!(
            try_stored_word(&named, word, &globals).expect("named global"),
            encode_abx(Opcode::GetGlobalIc, 1, 0)
        );
        assert!(try_stored_word(&named, word, &[]).is_err());
    }
