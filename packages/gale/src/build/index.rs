// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds the functions of a profile in the scripts again. Wind compiles a function when it is first
//! called, and nothing runs here, so this asks for the bytecode of just those functions.
use super::*;
use wind::vm::gale::access;

type Place = (u64, u32, u32);

#[derive(Default)]
pub(super) struct Index {
    places: FxHashMap<Place, Vec<ChunkId>>,
    scripts: FxHashMap<*const u8, u64>,
    /// How many of the chunks are in here.
    seen: usize,
}
impl Index {
    /// Takes in the chunks that were made since the last time.
    pub(super) fn refresh(&mut self, vm: &Vm) {
        while self.seen < vm.chunks.len() {
            self.seen += 1;
            let Some(id) = ChunkId::new_checked(self.seen as u32) else {
                continue;
            };
            if vm.chunks.get(id).is_none() {
                continue;
            }
            let script = vm.chunk_script_source(id).map_or(0, |text| {
                let ptr = std::sync::Arc::as_ptr(&text) as *const u8;
                *self.scripts.entry(ptr).or_insert_with(|| script_key(&text))
            });
            if let Some((start, end)) = engine::place_of(vm, id) {
                self.places
                    .entry((script, start, end))
                    .or_default()
                    .push(id);
            }
        }
    }
    /// The function's chunk with its bytecode, and whether its place is not enough to know it.
    pub(super) fn open(&mut self, vm: &mut Vm, p: &FnProfile) -> Option<(ChunkId, bool)> {
        for &script in &p.scripts {
            let place = (script, p.start, p.end);
            while !self.places.contains_key(&place)
                && let Some(outer) = self.enclosing_stub(vm, place)
            {
                self.ready(vm, outer)?;
            }
            let here = self.places.get(&place).cloned().unwrap_or_default();
            for &id in &here {
                self.ready(vm, id)?;
                let body = vm.chunks.get(id)?.as_resident()?;
                let hash = access::key_hash(vm, body);
                if hash == p.hash || (p.hash == 0 && script != 0 && here.len() == 1) {
                    return Some((id, script == 0 || here.len() > 1));
                }
            }
        }
        None
    }
    fn ready(&mut self, vm: &mut Vm, id: ChunkId) -> Option<()> {
        engine::compile_stub(vm, id).ok()?;
        self.refresh(vm);
        Some(())
    }
    fn enclosing_stub(&self, vm: &Vm, (script, start, end): Place) -> Option<ChunkId> {
        self.places
            .iter()
            .filter(|((s, from, to), _)| *s == script && *from <= start && end <= *to)
            .flat_map(|((_, from, to), list)| list.iter().map(move |&id| (to - from, id)))
            .filter(|&(_, id)| engine::is_stub(vm, id))
            .min_by_key(|x| x.0)
            .map(|x| x.1)
    }
}
