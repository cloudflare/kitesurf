// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interner atom reclamation for an idle VM.

use super::Vm;
use crate::atom::Atom;
use crate::value::ChunkId;

fn mark(live: &mut [bool], atom: Atom) {
    if atom.is_string()
        && let Some(slot) = live.get_mut(atom.0 as usize)
    {
        *slot = true;
    }
}

impl Vm {
    /// Pins the atoms present at bootstrap so later reclaims keep them.
    pub fn pin_bootstrap_atoms(&mut self) {
        self.pinned_atoms_end = self.atoms.len();
        self.atoms_watermark = self.atoms.live_len();
    }

    /// Reclaims unreferenced atoms once no frame runs and growth reaches `min_growth`.
    pub fn reclaim_atoms(&mut self, min_growth: usize) -> usize {
        if !self.frames.is_empty() {
            return 0;
        }
        let live_len = self.atoms.live_len();
        if live_len < self.atoms_watermark.saturating_add(min_growth) {
            return 0;
        }
        let mut live = vec![false; self.atoms.len()];
        let pinned = self.pinned_atoms_end.min(live.len());
        for slot in &mut live[..pinned] {
            *slot = true;
        }
        mark(&mut live, self.atom_prototype);
        for binding in &self.globals {
            mark(&mut live, binding.atom);
        }
        for native in &self.natives {
            mark(&mut live, native.name);
        }
        for entry in &self.proto_cache {
            if entry.valid {
                mark(&mut live, Atom(entry.atom));
            }
        }
        self.heap.shapes.for_each_atom(|atom| mark(&mut live, atom));
        for (_, dict) in self.heap.dicts.iter_live() {
            for entry in dict.iter() {
                mark(&mut live, entry.atom);
            }
        }
        for index in 1..=self.chunks.len() {
            let Some(raw) = core::num::NonZeroU32::new(index as u32) else {
                continue;
            };
            let chunk = ChunkId::new(raw);
            if let Some(body) = self.chunks.get(chunk).and_then(|entry| entry.as_resident()) {
                mark(&mut live, body.name);
                for &atom in &body.atoms {
                    mark(&mut live, atom);
                }
                for ic in &body.ics {
                    mark(&mut live, ic.atom);
                }
            }
        }
        let freed = self.atoms.reclaim(&live);
        if freed == 0 && (min_growth == 0 || live_len != self.atoms_watermark) {
            self.atoms.note_reclaim_pass();
        }
        self.atoms_watermark = self.atoms.live_len();
        freed
    }
}
