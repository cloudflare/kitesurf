// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What holds at one point of the code: what branches proved, and what memory contains.
use std::collections::BTreeMap;

use super::ir::*;
use super::memory::*;

/// What is known of values. A value never changes, so this holds wherever the point is passed.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Another name of the same value: a constant, or one that is older.
    pub is: BTreeMap<Id, Id>,
    /// The value is one of these.
    pub among: BTreeMap<Id, Vec<u64>>,
    /// Limits of a 32-bit integer, both included.
    pub limits: BTreeMap<Id, (i64, i64)>,
    /// Signed `a - b <= k` for two 32-bit values.
    pub rel: BTreeMap<(Id, Id), i64>,
}
#[derive(Clone, Debug, Default)]
pub struct State {
    pub facts: Facts,
    /// What a load would give, and how many bytes that covers.
    pub memory: BTreeMap<Place, (Id, u32)>,
    /// Loads of an object's flags, and which bits can have changed since each.
    pub flags: BTreeMap<Id, Vec<(Id, u32)>>,
}
impl Facts {
    pub fn find(&self, mut v: Id) -> Id {
        while let Some(&w) = self.is.get(&v) {
            v = w;
        }
        v
    }
    /// Keeps what holds on every way.
    pub fn join(all: &[&Facts]) -> Facts {
        let (first, others) = all.split_first().expect("a way");
        let mut out = Facts::default();
        for &v in first.is.keys() {
            let to = first.find(v);
            if others.iter().all(|f| f.find(v) == to) {
                out.is.insert(v, to);
            }
        }
        for (&v, set) in &first.among {
            let mut set = set.clone();
            let known = others.iter().all(|f| {
                f.among.get(&v).is_some_and(|more| {
                    set.extend(
                        more.iter()
                            .filter(|x| !set.contains(x))
                            .copied()
                            .collect::<Vec<_>>(),
                    );
                    true
                })
            });
            if known && set.len() <= 8 {
                out.among.insert(v, set);
            }
        }
        for (&v, &(mut low, mut high)) in &first.limits {
            let known = others.iter().all(|f| {
                f.limits.get(&v).is_some_and(|&(l, h)| {
                    (low, high) = (low.min(l), high.max(h));
                    true
                })
            });
            if known {
                out.limits.insert(v, (low, high));
            }
        }
        for (&key, &k) in &first.rel {
            if out.rel.len() >= 64 {
                break;
            }
            let mut k = k;
            let known = others.iter().all(|f| {
                f.rel.get(&key).is_some_and(|&m| {
                    k = k.max(m);
                    true
                })
            });
            if known {
                out.rel.insert(key, k);
            }
        }
        out
    }
    pub fn limit(&mut self, v: Id, low: i64, high: i64) {
        let at = self.limits.entry(v).or_insert((low, high));
        *at = (at.0.max(low), at.1.min(high));
    }
    /// Records the signed bound `a - b <= k`, with one step of transitivity.
    pub fn record_rel(&mut self, a: Id, b: Id, k: i64) {
        let (a, b) = (self.find(a), self.find(b));
        if a == b {
            return;
        }
        if self.rel.get(&(a, b)).is_some_and(|&old| old <= k) {
            return;
        }
        if self.rel.len() >= 64 && !self.rel.contains_key(&(a, b)) {
            return;
        }
        self.rel.insert((a, b), k);
        let mut more: Vec<((Id, Id), i64)> = Vec::new();
        for (&(w, u), &k1) in &self.rel {
            if u == a && w != b {
                more.push(((w, b), k1.saturating_add(k)));
            }
        }
        for (&(v, w), &k2) in &self.rel {
            if v == b && w != a {
                more.push(((a, w), k.saturating_add(k2)));
            }
        }
        for ((x, y), kk) in more {
            if x == y {
                continue;
            }
            if self.rel.len() >= 64 && !self.rel.contains_key(&(x, y)) {
                continue;
            }
            let entry = self.rel.entry((x, y)).or_insert(kk);
            if kk < *entry {
                *entry = kk;
            }
        }
    }
}
impl State {
    /// Forgets what a store of `width` bytes there can change. `distinct` tells whether two objects
    /// are different ones for sure.
    pub fn stored(&mut self, at: Place, width: u32, distinct: impl Fn(&State, Id, Id) -> bool) {
        let end = at.offset + width;
        let overlaps = |k: &Place, w: u32| k.offset < end && at.offset < k.offset + w;
        let mut gone = Vec::new();
        for (k, &(_, w)) in &self.memory {
            let hit = match (at.kind, k.kind) {
                (_, Kind::Noted) => false,
                (a, Kind::Listed) => matches!(a, Kind::Record | Kind::Other),
                (Kind::Other, _) | (_, Kind::Other) => true,
                (Kind::Data, Kind::Record) => k.offset + w > 4,
                (Kind::Record, Kind::Data) => at.offset + width > 4,
                (Kind::CellSlot, Kind::Cell) => {
                    k.offset >= 32 && (k.base == at.base || !distinct(self, k.base, at.base))
                }
                (Kind::Cell, Kind::CellSlot) => {
                    at.offset >= 32 && (k.base == at.base || !distinct(self, k.base, at.base))
                }
                (Kind::OverDyn, Kind::Over) | (Kind::Over, Kind::OverDyn) => true,
                (a, b) if a != b => false,
                (Kind::Cell, _) => {
                    overlaps(k, w) && (k.base == at.base || !distinct(self, k.base, at.base))
                }
                (Kind::Regs, _) => at.base != NONE || k.base != NONE || overlaps(k, w),
                (Kind::Fixed | Kind::Frames | Kind::Over | Kind::Record, _) => overlaps(k, w),
                _ => true,
            };
            if hit {
                gone.push(*k);
            }
        }
        for k in gone {
            self.memory.remove(&k);
        }
        let flags = Place {
            kind: Kind::Cell,
            offset: FLAGS,
            base: NONE,
        };
        if at.kind == Kind::Other || (at.kind == Kind::Cell && overlaps(&flags, 4)) {
            let objects: Vec<Id> = self.flags.keys().copied().collect();
            for o in objects {
                if at.kind == Kind::Other || o == at.base || !distinct(self, o, at.base) {
                    self.flags.remove(&o);
                }
            }
        }
    }
    /// Forgets what a call can change.
    pub fn called(&mut self, world: &World, effect: Effect, first: Option<u64>, ways: u32) {
        let area = |k: &Place| world.area.contains(&k.offset);
        let fixed = |k: &Place| k.kind == Kind::Fixed;
        let within = |k: &Place, w: u32, from: u32, to: u32| k.offset < to && from < k.offset + w;
        let near = |k: &Place, w: u32, bytes: u32| match first {
            Some(at) => fixed(k) && within(k, w, at as u32, at as u32 + bytes),
            None => fixed(k),
        };
        self.memory.retain(|k, &mut (_, w)| match effect {
            Effect::Everything => false,
            Effect::All(Kind::Record) => {
                !matches!(k.kind, Kind::Record | Kind::Listed | Kind::Other)
            }
            Effect::All(kind) => k.kind != kind && k.kind != Kind::Other,
            Effect::Cells(from, to) => k.kind != Kind::Cell || !within(k, w, from, to),
            Effect::Counters => {
                (!fixed(k) || area(k) || !world.is_counter(k.offset)) && k.kind != Kind::String
            }
            Effect::Engine => !fixed(k) || area(k),
            Effect::Area => !fixed(k) || !area(k),
            Effect::Site(bytes, each) => !near(k, w, bytes + each * ways),
            Effect::Variable => {
                let at = first.and_then(|n| world.globals.get(n as usize));
                !fixed(k) || at.is_some_and(|&at| !within(k, w, at, at + 16))
            }
            Effect::Flags(_) => true,
        });
        match effect {
            Effect::Everything | Effect::All(Kind::Cell) => self.flags.clear(),
            Effect::Flags(bits) => {
                let known = self.flags.values_mut().flatten();
                known.for_each(|x| x.1 |= bits);
            }
            _ => {}
        }
    }
}
