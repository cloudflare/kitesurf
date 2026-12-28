// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which compiled function belongs to a chunk. Wind compiles most functions when they are first
//! called, so a chunk can be a stub that knows only its place in the script. That is enough:
//! compiled code brings its names and strings, and the stub gets its bytecode when the interpreter
//! has to work on the function.
use super::*;

/// Why a stub got its bytecode although compiled code runs the function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Late {
    /// An instruction that the engine does for compiled code, most often making a closure.
    Instruction,
    Fallback,
    Handler,
    /// The function is not known by its place, or has constants that the link data cannot hold.
    Match,
    /// The function is in a stack trace.
    Trace,
}

impl Vm {
    /// Finds the compiled function for a chunk that runs for the first time, and loads its
    /// constants.
    #[cold]
    #[inline(never)]
    pub(super) fn gale_resolve(&mut self, chunk: ChunkId) -> u32 {
        let found = self.gale_match(chunk).unwrap_or(NOT_COMPILED);
        self.gale.set_chunk(chunk, found);
        self.gale_constants(chunk);
        if found == NOT_COMPILED {
            return found;
        }
        let r = rt();
        let f = found as usize - 2;
        let m = &r.meta.fns[f];
        r.fns[f].chunk = chunk.0.get();
        unsafe { poke32(m.env, chunk.0.get()) };
        let stub = vm::is_stub(self, chunk);
        let values: Vec<(u32, Value)> = if stub {
            let texts = m.strings.iter().map(|&(i, name)| {
                let text = &r.meta.names[name as usize];
                (i, Value::from_string(self.heap.strings.intern_str(text)))
            });
            let numbers = m
                .numbers
                .iter()
                .map(|&(i, bits)| (i, Value::from_bits(bits)));
            texts.chain(numbers).collect()
        } else {
            let consts = self.chunks.get(chunk).and_then(|c| c.as_resident());
            let consts = consts.map_or(&[][..], |body| &body.consts);
            (0..m.nconsts).zip(consts.iter().copied()).collect()
        };
        for (i, v) in values {
            let v = self.gale_canonical(v);
            r.rooted.push(v);
            unsafe { poke64(m.consts + 8 * i, v.to_bits()) };
        }
        found
    }

    fn gale_match(&mut self, chunk: ChunkId) -> Option<u32> {
        let r = rt();
        let list = r.by_place.get(&vm::place_of(self, chunk)?)?;
        let script = self.chunk_script_source(chunk).map_or(0, |text| {
            let text: &str = &text;
            let key = script_key(text);
            r.scripts
                .entry(key as u32)
                .or_insert_with(|| {
                    let arc: std::sync::Arc<str> = text.into();
                    (key, arc)
                })
                .0
        });
        let known = list
            .iter()
            .find(|&&f| script != 0 && r.meta.fns[f as usize].scripts.contains(&script));
        if let Some(&f) = known
            && !r.meta.fns[f as usize].by_code
        {
            return Some(f + 2);
        }
        // Another script, but this function can still be the same.
        self.gale_ready(chunk, Late::Match).ok()?;
        let body = self.chunks.get(chunk)?.as_resident()?;
        let hash = key_hash(body, &self.atoms, &self.heap.strings);
        let f = list
            .iter()
            .find(|&&f| r.meta.fns[f as usize].hash == hash)?;
        Some(f + 2)
    }

    /// Makes the strings of a chunk canonical, so that comparisons with compiled code's by id
    /// succeed.
    pub(in crate::vm) fn gale_constants(&mut self, chunk: ChunkId) {
        let mut changed = false;
        let strings: Vec<(usize, Value)> = self
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .map_or(Vec::new(), |b| {
                b.consts
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(_, v)| v.is_string())
                    .collect()
            });
        for (i, v) in strings {
            let canon = self.gale_canonical(v);
            if canon != v
                && let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut())
            {
                body.consts[i] = canon;
                changed = true;
            }
        }
        // Keep `const_arrays` in sync with `consts` so replacing a string in `consts` never
        // drops the last root for a string still held inside a constant array literal.
        let array_strings: Vec<(usize, usize, Value)> = self
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .map_or(Vec::new(), |b| {
                b.const_arrays()
                    .iter()
                    .enumerate()
                    .flat_map(|(ai, arr)| match arr {
                        crate::compiler::bytecode::ConstArray::Values(values) => values
                            .iter()
                            .copied()
                            .enumerate()
                            .filter(|(_, v)| v.is_string())
                            .map(|(vi, v)| (ai, vi, v))
                            .collect::<Vec<_>>(),
                        _ => Vec::new(),
                    })
                    .collect()
            });
        for (ai, vi, v) in array_strings {
            let canon = self.gale_canonical(v);
            if canon != v
                && let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut())
                && let Some(crate::compiler::bytecode::ConstArray::Values(values)) =
                    body.const_arrays_mut().get_mut(ai)
            {
                values[vi] = canon;
                changed = true;
            }
        }
        if changed {
            self.chunks.renew_constants(chunk);
        }
    }

    /// Gives a stub its bytecode before the interpreter looks at it. Costs nothing for others.
    #[inline]
    pub(super) fn gale_ready(&mut self, chunk: ChunkId, why: Late) -> Result<(), JsError> {
        if !vm::is_stub(self, chunk) {
            return Ok(());
        }
        rt().late[why as usize] += 1;
        vm::compile_stub(self, chunk)
    }

    pub(in crate::vm::gale) fn gale_ready_frames(&mut self, limit: usize) {
        let from = self.frames.len().saturating_sub(limit);
        for at in from..self.frames.len() {
            // Without it, the trace just lacks the place.
            let _ = self.gale_ready(self.frames[at].chunk(), Late::Trace);
        }
    }

    pub(in crate::vm::gale) fn gale_ready_handlers(&mut self, chunk: ChunkId) {
        let f = self.gale.chunk(chunk) - 2;
        if rt().meta.fns[f as usize].handlers
            && let Err(error) = self.gale_ready(chunk, Late::Handler)
        {
            self.pending_throw = Some(vm::error_value(self, &error));
        }
    }

    /// Names that only link data mentions must keep their numbers. The tables below hold numbers
    /// of others, so they go.
    pub(in crate::vm::gale) fn gale_visit_atoms(&self, visit: &mut impl FnMut(Atom)) {
        let Some(r) = rt_opt() else { return };
        r.atoms.iter().flatten().copied().for_each(visit);
        caches_clear_on_gc();
        r.getters.fill((0, 0, 0, Value::UNDEFINED));
    }
}

/// The atom of a name in the link data.
#[inline]
pub(super) fn atom_of(name: u32) -> Atom {
    let r = rt();
    let known = &mut r.atoms[name as usize];
    *known.get_or_insert_with(|| vm().atoms.intern(&r.meta.names[name as usize]))
}
