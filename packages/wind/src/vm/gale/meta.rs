// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The link data that Gale's compiler writes and Wind's runtime reads back.

use super::emit::uleb;
use super::rt::{DeoptFrame, DeoptMeta, Expect, FnMeta, Guard, Meta, UpSlot};
use std::rc::Rc;

struct Writer(Vec<u8>);
impl Writer {
    fn n(&mut self, v: u64) {
        uleb(&mut self.0, v);
    }
    fn s(&mut self, s: &str) {
        self.n(s.len() as u64);
        self.0.extend_from_slice(s.as_bytes());
    }
}
struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn n(&mut self) -> u64 {
        let (mut v, mut shift) = (0u64, 0);
        while let Some((&b, rest)) = self.0.split_first() {
            self.0 = rest;
            v |= u64::from(b & 0x7F) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
        }
        v
    }
    fn u(&mut self) -> u32 {
        self.n() as u32
    }
    fn s(&mut self) -> String {
        let n = (self.n() as usize).min(self.0.len());
        let (a, rest) = self.0.split_at(n);
        self.0 = rest;
        String::from_utf8_lossy(a).into_owned()
    }
}
impl Meta {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer(Vec::new());
        w.n(self.engine);
        w.n(self.shapes_before.into());
        w.n(self.entries.into());
        w.n(self.shapes.len() as u64);
        for (parent, name, flags) in &self.shapes {
            w.n((*parent).into());
            w.s(name);
            w.n((*flags).into());
        }
        w.n(self.names.len() as u64);
        self.names.iter().for_each(|name| w.s(name));
        w.n(self.globals.len() as u64);
        for &(name, at, changes) in &self.globals {
            w.n(name.into());
            w.n(at.into());
            w.n(changes.into());
        }
        w.n(self.places.len() as u64);
        let mut last = 0;
        for &at in &self.places {
            w.n((at - last).into());
            last = at;
        }
        w.n(self.fns.len() as u64);
        for f in &self.fns {
            for v in [
                f.start,
                f.end,
                f.entry,
                f.env,
                u32::from(f.single),
                f.consts,
                f.nconsts,
                f.params.into(),
                f.max_regs.into(),
                f.strict.into(),
                f.arrow.into(),
                f.by_code.into(),
                f.handlers.into(),
                f.counts.into(),
                f.most.into(),
                f.few.into(),
            ] {
                w.n(v.into());
            }
            w.n(f.hash);
            w.s(&f.name);
            w.n(f.scripts.len() as u64);
            f.scripts.iter().for_each(|&script| w.n(script));
            w.n(f.strings.len() as u64);
            for &(index, name) in &f.strings {
                w.n(index.into());
                w.n(name.into());
            }
            w.n(f.numbers.len() as u64);
            for &(index, bits) in &f.numbers {
                w.n(index.into());
                w.n(bits);
            }
            w.n(f.ups.len() as u64);
            for u in &f.ups {
                w.n(u.index.into());
                w.n(u.addr.into());
                w.n(match u.expect {
                    Expect::Any => 0,
                    Expect::Fn(n) => 1 + 2 * u64::from(n),
                    Expect::Native(n) => 2 + 2 * u64::from(n),
                });
            }
        }
        let mut whys: Vec<&str> = self.guards.iter().map(|g| &*g.why).collect();
        whys.sort_unstable();
        whys.dedup();
        w.n(whys.len() as u64);
        for y in &whys {
            w.s(y);
        }
        w.n(self.deopts.len() as u64);
        for d in &self.deopts {
            w.n(d.frames.len() as u64);
            for f in &d.frames {
                for v in [
                    f.f,
                    f.pc,
                    f.win,
                    f.ret.into(),
                    f.argc.into(),
                    f.construct.into(),
                ] {
                    w.n(v.into());
                }
            }
        }
        w.n(self.guards.len() as u64);
        for g in &self.guards {
            w.n(g.f.into());
            w.n(u64::from(g.pc) << 1 | u64::from(g.again));
            w.n(whys.binary_search(&&*g.why).unwrap_or(0) as u64);
        }
        w.0
    }
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut r = Reader(bytes);
        let mut m = Meta {
            engine: r.n(),
            shapes_before: r.u(),
            entries: r.u(),
            ..Meta::default()
        };
        for _ in 0..r.n() {
            m.shapes.push((r.u(), r.s(), r.u() as u8));
        }
        for _ in 0..r.n() {
            m.names.push(r.s());
        }
        for _ in 0..r.n() {
            m.globals.push((r.u(), r.u(), r.n() != 0));
        }
        let mut at = 0;
        for _ in 0..r.n() {
            at += r.u();
            m.places.push(at);
        }
        for _ in 0..r.n() {
            let v: Vec<u32> = (0..16).map(|_| r.u()).collect();
            let mut f = FnMeta {
                start: v[0],
                end: v[1],
                entry: v[2],
                env: v[3],
                single: v[4] != 0,
                consts: v[5],
                nconsts: v[6],
                params: v[7] as u16,
                max_regs: v[8] as u16,
                strict: v[9] != 0,
                arrow: v[10] != 0,
                by_code: v[11] != 0,
                handlers: v[12] != 0,
                counts: v[13] != 0,
                most: v[14] as u16,
                few: v[15] != 0,
                hash: r.n(),
                name: r.s(),
                scripts: (0..r.n()).map(|_| r.n()).collect(),
                strings: (0..r.n()).map(|_| (r.u(), r.u())).collect(),
                numbers: (0..r.n()).map(|_| (r.u(), r.n())).collect(),
                ups: Vec::new(),
            };
            for _ in 0..r.n() {
                f.ups.push(UpSlot {
                    index: r.u() as u16,
                    addr: r.u(),
                    expect: match r.n() {
                        0 => Expect::Any,
                        n if n & 1 != 0 => Expect::Fn((n / 2) as u32),
                        n => Expect::Native((n / 2 - 1) as u32),
                    },
                });
            }
            m.fns.push(f);
        }
        let whys: Vec<Rc<str>> = (0..r.n()).map(|_| r.s().into()).collect();
        for _ in 0..r.n() {
            let frames = (0..r.n())
                .map(|_| DeoptFrame {
                    f: r.u(),
                    pc: r.u(),
                    win: r.u(),
                    ret: r.u() as u16,
                    argc: r.u() as u16,
                    construct: r.u() != 0,
                })
                .collect();
            m.deopts.push(DeoptMeta { frames });
        }
        for _ in 0..r.n() {
            let (f, at) = (r.u(), r.u());
            let why = whys[r.n() as usize].clone();
            m.guards.push(Guard {
                f,
                pc: at >> 1,
                why,
                again: at & 1 != 0,
            });
        }
        m
    }
}
