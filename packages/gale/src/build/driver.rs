// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compiles one function after another and puts the module and its link data together.
use super::index::Index;
use super::*;
use wind::atom::Atom;
use wind::vm::gale::access;

/// Work that a compiled function may still do when the stack is nearly full.
pub(super) const REGS_SLACK: usize = 4000;

pub struct Output {
    pub wasm: Vec<u8>,
    pub meta: Vec<u8>,
    pub log: String,
}

pub(super) fn parse_source(vm: &mut Vm, source: &str) -> Result<(), String> {
    engine::compile_source(vm, source)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
}

/// Reads a data property of an object in the fresh realm by path, for example
/// `Object.prototype.hasOwnProperty`.
pub(super) fn native_index(vm: &mut Vm, path: &str) -> Option<u32> {
    let mut parts = path.split('.');
    let first = vm.atoms.intern(parts.next()?);
    let mut at = vm.global_binding(first).map(|b| b.value).or_else(|| {
        vm.global_object
            .and_then(|g| engine::peek_property(vm, Value::from_object(g), first))
    })?;
    for part in parts {
        let atom = vm.atoms.intern(part);
        at = engine::peek_property(vm, at, atom)?;
    }
    match target_of(vm, at) {
        Target::Native(n) => Some(n),
        _ => None,
    }
}

/// Which functions may get a second closure although the recordings saw one. Code for a single
/// closure is better, but useless for any other. So it is for what a script makes itself, or in an
/// unnamed function that ran once, which is how modules look. What a named function makes, it makes
/// again when the page calls it again.
fn made_again(vm: &Vm, profile: &Profile, chunks: &[Option<ChunkId>]) -> Vec<bool> {
    let mut makers = FxHashMap::default();
    for id in (1..=vm.chunks.len() as u32).filter_map(ChunkId::new_checked) {
        let body = vm.chunks.get(id).and_then(|c| c.as_resident());
        for &child in body.iter().flat_map(|b| b.child_chunks()) {
            makers.insert(child, id);
        }
    }
    let known: FxHashMap<ChunkId, &FnProfile> = chunks
        .iter()
        .zip(&profile.fns)
        .filter_map(|(id, p)| Some(((*id)?, p)))
        .collect();
    let once = |id: &ChunkId| {
        !makers.contains_key(id)
            || known.get(id).is_some_and(|p| {
                let unnamed = vm.chunk_script_source(*id).is_some_and(|text| {
                    let text: &str = &text;
                    text.get(p.start as usize..p.end as usize)
                        .is_some_and(|text| !is_named(text))
                });
                p.entries <= profile.visits && !p.multi && unnamed
            })
    };
    let maker = |id: &Option<ChunkId>| id.as_ref().and_then(|id| makers.get(id));
    chunks
        .iter()
        .map(|id| maker(id).is_some_and(|m| !once(m)))
        .collect()
}
/// Whether a function's text starts with a name: `function f(`, `f(` or `get f(`, but not `f =>`,
/// `123(` or `"./f"(`.
fn is_named(text: &str) -> bool {
    let word = |t: &str| {
        t.chars()
            .take_while(|c| c.is_alphanumeric() || "_$".contains(*c))
            .count()
    };
    let mut text = text.strip_prefix("async").map_or(text, str::trim_start);
    let function = text.strip_prefix("function");
    if let Some(rest) = function.filter(|r| word(r) == 0) {
        text = rest.trim_start_matches(|c: char| c == '*' || c.is_whitespace());
    }
    let name = text.get(..word(text)).unwrap_or("x");
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && !text[name.len()..].trim_start().starts_with("=>")
}
/// The function's code in the form that the compiler takes, or why it stays in the interpreter.
fn compilable(body: &ChunkBody, children: &[Vec<UpvalueDesc>]) -> Result<Code, String> {
    for (flag, why) in [
        (ChunkFlags::GENERATOR, "generator"),
        (ChunkFlags::ASYNC, "async"),
        (ChunkFlags::HAS_DYNAMIC_ENV, "direct eval or with"),
        (ChunkFlags::DERIVED_CTOR, "constructor of a derived class"),
    ] {
        if body.flags.has(flag) {
            return Err(why.into());
        }
    }
    if body.max_regs > 256 {
        return Err("too many registers".into());
    }
    let code = code::analyze(body, children)?;
    if let Some(i) = code.ins.values().find(|i| i.flow() == Flow::Unknown) {
        return Err(format!(
            "instruction {:#x} that Gale does not know",
            i.word & 0xFFFF
        ));
    }
    if !code.wide.is_empty() {
        return Err("wide registers".into());
    }
    if code.ins.values().any(|i| i.is(ExtOp::GetNewTarget)) {
        return Err("new.target".into());
    }
    Ok(code)
}
/// Profile-driven opt-out for functions where Wind's interpreter beats compiled Gale.
fn leave_to_interpreter(
    funs: &[Fun],
    idx: usize,
    slow_natives: &FxHashSet<u32>,
) -> Option<&'static str> {
    let f = &funs[idx];
    let code = f.code.as_ref()?;
    let weight = f.profile.weight;
    if weight == 0 {
        return None;
    }
    let site_n = |pc: usize| -> u64 {
        f.profile
            .sites
            .get(&(pc as u32))
            .map_or(0, |s| u64::from(s.n))
    };
    let hot_catch = !code.loops.is_empty()
        && f.body
            .handlers()
            .iter()
            .any(|h| site_n(h.handler_pc as usize).saturating_mul(30) >= weight);
    if hot_catch {
        return Some("hot catch handler");
    }
    let hot_throw = code
        .ins
        .values()
        .any(|ins| ins.is(ExtOp::Throw) && site_n(ins.pc).saturating_mul(30) >= weight);
    if hot_throw {
        return Some("hot throw");
    }
    if calls_generator_for_of(funs, f, code, &site_n, weight) {
        return Some("for...of over generator");
    }
    let hot_derived_new = code.ins.values().any(|ins| {
        ins.op == Opcode::Construct
            && site_n(ins.pc).saturating_mul(12) >= weight
            && targets_derived_ctor(funs, f, ins.pc)
    });
    if hot_derived_new {
        return Some("derived class construct");
    }
    let hot_delete = code.ins.values().any(|ins| {
        (ins.is(ExtOp::DeleteProp) || ins.is(ExtOp::DeleteElem))
            && site_n(ins.pc).saturating_mul(30) >= weight
    });
    if hot_delete {
        return Some("hot delete");
    }
    let bigint_work: u64 = code
        .ins
        .values()
        .filter(|ins| {
            matches!(
                ins.op,
                Opcode::Add
                    | Opcode::Sub
                    | Opcode::Mul
                    | Opcode::Div
                    | Opcode::Mod
                    | Opcode::Neg
                    | Opcode::BitAnd
                    | Opcode::BitOr
                    | Opcode::BitXor
                    | Opcode::Shl
                    | Opcode::Shr
                    | Opcode::Ushr
                    | Opcode::BinaryConst
            )
        })
        .filter_map(|ins| f.profile.sites.get(&(ins.pc as u32)))
        .filter(|s| (s.a | s.b) & T_BIG != 0)
        .map(|s| u64::from(s.n))
        .sum();
    if bigint_work.saturating_mul(10) >= weight {
        return Some("hot bigint");
    }
    let spread_work: u64 = code
        .ins
        .values()
        .filter(|ins| ins.is(ExtOp::CopyDataProps))
        .map(|ins| site_n(ins.pc))
        .sum();
    if spread_work.saturating_mul(12) >= weight {
        return Some("hot object spread");
    }
    let native_work: u64 = code
        .ins
        .values()
        .filter(|ins| {
            matches!(
                ins.op,
                Opcode::Call | Opcode::CallMethodIc | Opcode::Construct
            )
        })
        .filter(|ins| is_slow_native_site(f, ins.pc, slow_natives))
        .map(|ins| site_n(ins.pc))
        .sum();
    if native_work.saturating_mul(20) >= weight {
        return Some("hot engine native call");
    }
    if is_proxy_only(f, code, weight) {
        return Some("proxy accesses");
    }
    None
}
fn calls_generator_for_of(
    funs: &[Fun],
    f: &Fun,
    code: &Code,
    site_n: &impl Fn(usize) -> u64,
    weight: u64,
) -> bool {
    let calls_gen = f.profile.sites.values().any(|s| {
        s.targets.iter().any(|t| {
            t.function()
                .and_then(|g| funs.get(g as usize))
                .is_some_and(|g| g.body.flags.has(ChunkFlags::GENERATOR))
        })
    });
    calls_gen
        && code
            .ins
            .values()
            .any(|ins| ins.is(ExtOp::IterStep) && site_n(ins.pc).saturating_mul(10) >= weight)
}
fn targets_derived_ctor(funs: &[Fun], f: &Fun, pc: usize) -> bool {
    f.profile.sites.get(&(pc as u32)).is_some_and(|s| {
        s.targets.iter().any(|t| {
            t.function()
                .and_then(|g| funs.get(g as usize))
                .is_some_and(|g| g.body.flags.has(ChunkFlags::DERIVED_CTOR))
        })
    })
}
fn is_slow_native_site(f: &Fun, pc: usize, slow_natives: &FxHashSet<u32>) -> bool {
    let Some(site) = f.profile.sites.get(&(pc as u32)) else {
        return false;
    };
    !site.targets.is_empty()
        && site.targets.iter().all(|t| match *t {
            Target::Native(n) => slow_natives.contains(&n),
            _ => false,
        })
}
/// Drops remaining small or `super`-property helpers when no compiled function has a loop
/// (meaning every hot loop was already left to the interpreter).
fn drop_uncompiled_callees(funs: &mut [Fun], lost: &mut Vec<String>) {
    let any_compiled_loop = funs
        .iter()
        .any(|f| f.code.as_ref().is_some_and(|c| !c.loops.is_empty()));
    if any_compiled_loop {
        return;
    }
    let has_uncompiled_hot = funs
        .iter()
        .any(|f| f.code.is_none() && f.profile.weight > 0);
    if !has_uncompiled_hot {
        return;
    }
    for fun in funs.iter_mut() {
        let Some(code) = fun.code.as_ref() else {
            continue;
        };
        let p = &fun.profile;
        let hot_super = p.weight > 0
            && code.ins.values().any(|ins| {
                ins.is(ExtOp::GetSuperProp)
                    && p.sites
                        .get(&(ins.pc as u32))
                        .is_some_and(|s| u64::from(s.n).saturating_mul(12) >= p.weight)
            });
        let has_call = code.ins.values().any(|ins| {
            matches!(
                ins.op,
                Opcode::Call | Opcode::CallMethodIc | Opcode::Construct | Opcode::ApplyArguments
            ) || ins.is(ExtOp::CallSpread)
                || ins.is(ExtOp::ConstructSpread)
                || ins.is(ExtOp::SuperConstruct)
        });
        let tiny_leaf =
            p.entries > 0 && !has_call && p.weight <= u64::from(p.entries).saturating_mul(8);
        if hot_super || tiny_leaf {
            let why = if hot_super {
                "super property"
            } else {
                "called only by interpreter"
            };
            lost.push(format!(
                "left to the interpreter: {} [{}..{}] weight {}: {why}",
                p.name, p.start, p.end, p.weight
            ));
            fun.code = None;
        }
    }
}
/// Collects native functions that re-enter JS/generators/promises or run bulk engine work.
fn collect_slow_natives(vm: &mut Vm) -> FxHashSet<u32> {
    let mut set = FxHashSet::default();
    for path in [
        "Reflect.construct",
        "Reflect.get",
        "Reflect.set",
        "Reflect.apply",
        "Promise.prototype.then",
        "String.prototype.localeCompare",
    ] {
        if let Some(n) = native_index(vm, path) {
            set.insert(n);
        }
    }
    if let Some(next) = vm.intrinsics.generator.next
        && let Target::Native(n) = target_of(vm, Value::from_object(next))
    {
        set.insert(n);
    }
    let set_atom = vm.atoms.intern("set");
    if let Some(proto) = vm.intrinsics.typed_array_proto
        && let Some(func) = engine::peek_property(vm, Value::from_object(proto), set_atom)
        && let Target::Native(n) = target_of(vm, func)
    {
        set.insert(n);
    }
    set
}
fn is_proxy_only(f: &Fun, code: &Code, weight: u64) -> bool {
    let mut proxy_work = 0u64;
    let mut has_plain_prop = false;
    for ins in code.ins.values() {
        if !matches!(ins.op, Opcode::GetPropIc | Opcode::SetPropIc) {
            continue;
        }
        let Some(site) = f.profile.sites.get(&(ins.pc as u32)) else {
            continue;
        };
        if site.maps.is_empty() {
            continue;
        }
        if site.maps.iter().all(|m| m.0 == ShapeId::PROXY.0) {
            proxy_work = proxy_work.saturating_add(u64::from(site.n));
        } else {
            has_plain_prop = true;
        }
    }
    !has_plain_prop && proxy_work.saturating_mul(6) >= weight
}

/// Compiles the hot functions of `sources`, as `profile` describes them. The realm must be fresh:
/// nothing ran in it.
pub fn compile(
    vm: &mut Vm,
    sources: &[&str],
    profile: &str,
    opt: Options,
) -> Result<Output, String> {
    let profile = Profile::parse(profile).ok_or("unreadable profile")?;
    compile_profile(vm, sources, profile, None, opt)
}

/// Compiles the hot functions of a realm that already ran, from its live profile. The result
/// links with `Vm::gale_link_live`, into a copy of this realm's heap.
pub fn compile_live(vm: &mut Vm, opt: Options) -> Result<Output, String> {
    if !vm.frames.is_empty() {
        return Err("cannot compile live with active frames".into());
    }
    let text = vm.gale_profile();
    if text.trim().is_empty() {
        return Ok(Output {
            wasm: Vec::new(),
            meta: Meta::default().to_bytes(),
            log: String::new(),
        });
    }
    let profile = Profile::parse(&text).ok_or("unreadable profile")?;
    compile_profile_inner(vm, &[], profile, None, opt, true)
}

/// Compiles `sources` from a parsed `Profile` and optional static soundness `hints`.
pub fn compile_profile(
    vm: &mut Vm,
    sources: &[&str],
    profile: Profile,
    hints: Option<&Hints>,
    opt: Options,
) -> Result<Output, String> {
    compile_profile_inner(vm, sources, profile, hints, opt, false)
}

/// Adds the loop-presence counter to a compiled function and shifts its hints.
fn mark_loop(f: &mut Func) {
    let mut code = Vec::with_capacity(f.code.len() + 5);
    code.extend_from_slice(&[0x41, 0x00, 0xFB, 0x1C, 0x1A]);
    code.extend_from_slice(&f.code);
    f.code = code;
    for hint in &mut f.hints {
        hint.0 += 5;
    }
}

/// Compiles `profile` either from the fresh scripts in `sources`, or from the chunks of `live`.
fn compile_profile_inner(
    vm: &mut Vm,
    sources: &[&str],
    mut profile: Profile,
    hints: Option<&Hints>,
    opt: Options,
    live: bool,
) -> Result<Output, String> {
    let engine = fingerprint(vm);
    let mut index = Index::default();
    let shapes_before = if live {
        index.refresh(vm);
        vm.heap.shapes.len() as u32
    } else {
        let shapes_before = vm.heap.shapes.len() as u32;
        let ran = |text: &&&str| {
            let key = script_key(text);
            profile.fns.iter().any(|f| f.scripts.contains(&key))
        };
        for source in sources {
            parse_source(vm, source)?;
        }
        for source in engine::LATE_SCRIPTS.iter().filter(ran) {
            engine::compile_source_eager(vm, source)
                .map(|_| ())
                .map_err(|e| format!("{e:?}"))?;
        }
        index.refresh(vm);
        shapes_before
    };
    if opt.multi {
        profile.fns.iter_mut().for_each(|f| f.multi = true);
    }
    if !live && vm.heap.shapes.len() as u32 != shapes_before {
        return Err("parsing made shapes".into());
    }
    let mut funs: Vec<Fun> = Vec::new();
    let mut chunks = Vec::new();
    let mut missing = 0;
    let mut lost = Vec::new();
    for p in &profile.fns {
        let found = index.open(vm, p);
        chunks.push(found.map(|(id, _)| id));
        let chunk = found.and_then(|(id, _)| vm.chunks.get(id));
        let Some(body) = chunk.and_then(|c| c.as_resident()).cloned() else {
            missing += 1;
            lost.push(format!(
                "not in the source: {} [{}..{}]",
                p.name, p.start, p.end
            ));
            funs.push(Fun {
                body: ChunkBody::default(),
                code: None,
                profile: p.clone(),
                ic_names: vec![],
                atom_names: vec![],
                strings: FxHashMap::default(),
                by_code: true,
                meta: None,
                index: None,
            });
            continue;
        };
        let children: Vec<Vec<UpvalueDesc>> = body
            .child_chunks()
            .iter()
            .filter_map(|c| engine::chunk_upvalues(vm, *c))
            .collect();
        let name_of = |atom: Atom| vm.atoms.resolve(atom).map(Rc::from);
        let ic_names: Vec<Option<Rc<str>>> = (0..body.ic_len())
            .map(|i| body.ic_atom(i).and_then(&name_of))
            .collect();
        // Only `GetGlobalIc` looks here, and all its names have a text.
        let atom_names = body
            .atoms()
            .iter()
            .map(|&atom| name_of(atom).unwrap_or_default())
            .collect();
        let code = compilable(&body, &children);
        let code = code.map_err(|why| {
            lost.push(format!(
                "left to the interpreter: {} [{}..{}] weight {}: {why}",
                p.name, p.start, p.end, p.weight
            ));
        });
        let code = code.ok().filter(|_| p.entries > 0);
        let strings = body
            .consts
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let text = access::string_text(vm, v.as_string()?);
                (!text.contains(char::REPLACEMENT_CHARACTER)).then(|| (i, text.into()))
            })
            .collect();
        funs.push(Fun {
            body,
            code: code.map(Rc::new),
            profile: p.clone(),
            ic_names,
            atom_names,
            strings,
            by_code: found.is_none_or(|(_, unsure)| unsure),
            meta: None,
            index: None,
        });
    }
    let twice = made_again(vm, &profile, &chunks);
    for (fun, twice) in funs.iter_mut().zip(twice) {
        fun.profile.multi |= twice;
    }
    let mut intrinsics = FxHashMap::default();
    for (path, k) in [
        // Mode 0 is `Object(x)`: an object argument comes back as it is.
        ("Object", Intrinsic::ObjCollect(0)),
        ("Object.is", Intrinsic::ObjectIs),
        ("Object.assign", Intrinsic::ObjectAssign),
        ("Object.defineProperty", Intrinsic::ObjectDefineProperty),
        ("Object.keys", Intrinsic::ObjectKeys),
        ("Object.getOwnPropertySymbols", Intrinsic::OwnSymbols),
        ("Object.values", Intrinsic::ObjCollect(1)),
        ("Object.entries", Intrinsic::ObjCollect(2)),
        ("Object.prototype.hasOwnProperty", Intrinsic::HasOwn),
        ("Object.prototype.toString", Intrinsic::ObjToString),
        ("Object.prototype.valueOf", Intrinsic::ObjValueOf),
        ("Object.isExtensible", Intrinsic::ObjState(0)),
        ("Object.isFrozen", Intrinsic::ObjState(1)),
        ("Object.isSealed", Intrinsic::ObjState(2)),
        ("Function.prototype.call", Intrinsic::Call),
        ("Function.prototype.apply", Intrinsic::Apply),
        ("Function.prototype.bind", Intrinsic::Bind),
        ("Array.isArray", Intrinsic::IsArray),
        ("Number.isFinite", Intrinsic::NumberIsFinite),
        ("Number.isNaN", Intrinsic::NumberIsNaN),
        ("Number.prototype.toString", Intrinsic::NumToString),
        ("Number.prototype.valueOf", Intrinsic::NumIdentity),
        ("Date.prototype.getTime", Intrinsic::DateGetTime),
        ("Date.prototype.valueOf", Intrinsic::DateGetTime),
        ("Date.prototype.getFullYear", Intrinsic::DateGet(0)),
        ("Date.prototype.getMonth", Intrinsic::DateGet(1)),
        ("Date.prototype.getDate", Intrinsic::DateGet(2)),
        ("Date.prototype.getDay", Intrinsic::DateGet(3)),
        ("Date.prototype.getHours", Intrinsic::DateGet(4)),
        ("Date.prototype.getMinutes", Intrinsic::DateGet(5)),
        ("Date.prototype.getSeconds", Intrinsic::DateGet(6)),
        ("Date.prototype.getMilliseconds", Intrinsic::DateGet(7)),
        ("Date.prototype.getUTCFullYear", Intrinsic::DateGet(8)),
        ("Date.prototype.getUTCMonth", Intrinsic::DateGet(9)),
        ("Date.prototype.getUTCDate", Intrinsic::DateGet(10)),
        ("Date.prototype.getUTCDay", Intrinsic::DateGet(11)),
        ("Date.prototype.getUTCHours", Intrinsic::DateGet(12)),
        ("Date.prototype.getUTCMinutes", Intrinsic::DateGet(13)),
        ("Date.prototype.getUTCSeconds", Intrinsic::DateGet(14)),
        ("Date.prototype.getUTCMilliseconds", Intrinsic::DateGet(15)),
        ("Date.prototype.getTimezoneOffset", Intrinsic::DateGet(16)),
        ("Date.prototype.setTime", Intrinsic::DateSetTime),
        ("Date.prototype.toISOString", Intrinsic::DateToIso),
        ("isFinite", Intrinsic::IsFinite),
        ("parseFloat", Intrinsic::ParseFloat),
        ("Number.parseFloat", Intrinsic::ParseFloat),
        ("parseInt", Intrinsic::ParseInt),
        ("Number.parseInt", Intrinsic::ParseInt),
        ("JSON.parse", Intrinsic::JsonParse),
        ("Array", Intrinsic::NewArray),
        ("Array.prototype.push", Intrinsic::Push),
        ("Map.prototype.get", Intrinsic::MapGet),
        ("Map.prototype.has", Intrinsic::MapHas),
        ("Map.prototype.set", Intrinsic::MapSet),
        ("Map.prototype.delete", Intrinsic::MapDelete),
        ("Set.prototype.has", Intrinsic::SetHas),
        ("Set.prototype.add", Intrinsic::SetAdd),
        ("Set.prototype.delete", Intrinsic::SetDelete),
        ("WeakMap.prototype.get", Intrinsic::WeakMapGet),
        ("WeakMap.prototype.has", Intrinsic::WeakMapHas),
        ("WeakMap.prototype.set", Intrinsic::WeakMapSet),
        ("Map.prototype.forEach", Intrinsic::CollForEach(true)),
        ("Set.prototype.forEach", Intrinsic::CollForEach(false)),
        ("Array.prototype.concat", Intrinsic::Concat),
        ("Array.prototype.join", Intrinsic::ArrayJoin),
        ("Array.prototype.pop", Intrinsic::Pop),
        ("Array.prototype.shift", Intrinsic::ArrayShift),
        ("Array.prototype.reverse", Intrinsic::ArrayReverse),
        ("Array.prototype.fill", Intrinsic::ArrayFill),
        ("Array.prototype.unshift", Intrinsic::ArrayUnshift),
        ("String.prototype.charAt", Intrinsic::CharAt),
        ("String.prototype.charCodeAt", Intrinsic::CharCodeAt),
        ("String.prototype.indexOf", Intrinsic::StrIndexOf),
        ("String.prototype.includes", Intrinsic::StrIncludes),
        ("String.prototype.startsWith", Intrinsic::StrStartsWith),
        ("String.prototype.endsWith", Intrinsic::StrEndsWith),
        ("String.prototype.slice", Intrinsic::StrSlice),
        ("String.prototype.substring", Intrinsic::StrSubstring),
        ("String.prototype.substr", Intrinsic::StrSubstr),
        ("String.prototype.replace", Intrinsic::StrReplace),
        ("String.prototype.toLowerCase", Intrinsic::StrToLower),
        ("String.prototype.toUpperCase", Intrinsic::StrToUpper),
        ("String.prototype.split", Intrinsic::StrSplit),
        ("String.prototype.match", Intrinsic::StrMatch),
        ("String.prototype.search", Intrinsic::StrSearch),
        ("String.prototype.toString", Intrinsic::StrIdentity),
        ("String.prototype.valueOf", Intrinsic::StrIdentity),
        ("RegExp.prototype.test", Intrinsic::RegExpTest),
        ("RegExp.prototype.exec", Intrinsic::RegExpExec),
        ("String.fromCharCode", Intrinsic::FromCharCode),
        ("Math.floor", Intrinsic::Math(MathOp::Floor)),
        ("Math.ceil", Intrinsic::Math(MathOp::Ceil)),
        ("Math.trunc", Intrinsic::Math(MathOp::Trunc)),
        ("Math.abs", Intrinsic::Math(MathOp::Abs)),
        ("Math.sqrt", Intrinsic::Math(MathOp::Sqrt)),
        ("Math.pow", Intrinsic::MathPow),
        ("Math.max", Intrinsic::Math(MathOp::Max)),
        ("Math.min", Intrinsic::Math(MathOp::Min)),
        ("Math.imul", Intrinsic::Math(MathOp::Imul)),
        ("isNaN", Intrinsic::Math(MathOp::IsNan)),
        ("Math.round", Intrinsic::Math(MathOp::Round)),
        ("Math.fround", Intrinsic::Math(MathOp::Fround)),
        ("Math.clz32", Intrinsic::Math(MathOp::Clz32)),
        ("Math.sign", Intrinsic::Math(MathOp::Sign)),
        ("Math.sin", Intrinsic::MathUnary(0)),
        ("Math.cos", Intrinsic::MathUnary(1)),
        ("Math.tan", Intrinsic::MathUnary(2)),
        ("Math.asin", Intrinsic::MathUnary(3)),
        ("Math.acos", Intrinsic::MathUnary(4)),
        ("Math.atan", Intrinsic::MathUnary(5)),
        ("Math.exp", Intrinsic::MathUnary(6)),
        ("Math.expm1", Intrinsic::MathUnary(7)),
        ("Math.log", Intrinsic::MathUnary(8)),
        ("Math.log10", Intrinsic::MathUnary(9)),
        ("Math.log2", Intrinsic::MathUnary(10)),
        ("Math.log1p", Intrinsic::MathUnary(11)),
        ("Math.cbrt", Intrinsic::MathUnary(12)),
        ("Math.sinh", Intrinsic::MathUnary(13)),
        ("Math.cosh", Intrinsic::MathUnary(14)),
        ("Math.tanh", Intrinsic::MathUnary(15)),
        ("Math.asinh", Intrinsic::MathUnary(16)),
        ("Math.acosh", Intrinsic::MathUnary(17)),
        ("Math.atanh", Intrinsic::MathUnary(18)),
        ("Math.atan2", Intrinsic::MathAtan2),
        ("Array.prototype.map", Intrinsic::Each(0)),
        ("Array.prototype.filter", Intrinsic::Each(1)),
        ("Array.prototype.forEach", Intrinsic::Each(2)),
        ("Array.prototype.some", Intrinsic::Each(3)),
        ("Array.prototype.every", Intrinsic::Each(4)),
        ("Array.prototype.find", Intrinsic::Each(5)),
        ("Array.prototype.findIndex", Intrinsic::Each(7)),
        ("Array.prototype.findLast", Intrinsic::Each(8)),
        ("Array.prototype.findLastIndex", Intrinsic::Each(9)),
        ("Array.prototype.reduce", Intrinsic::Each(6)),
        ("Array.prototype.reduceRight", Intrinsic::Each(10)),
        ("Array.prototype.keys", Intrinsic::ArrayIter(0)),
        ("Array.prototype.values", Intrinsic::ArrayIter(1)),
        ("Array.prototype.entries", Intrinsic::ArrayIter(2)),
        ("Array.prototype.slice", Intrinsic::ArraySlice),
        ("Array.prototype.splice", Intrinsic::ArraySplice),
        ("Array.prototype.indexOf", Intrinsic::ArrayIndexOf(false)),
        ("Array.prototype.includes", Intrinsic::ArrayIndexOf(true)),
        ("encodeURIComponent", Intrinsic::UriOp(0)),
        ("encodeURI", Intrinsic::UriOp(1)),
        ("decodeURIComponent", Intrinsic::UriOp(2)),
        ("decodeURI", Intrinsic::UriOp(3)),
        ("String.prototype.trim", Intrinsic::StrTrim(0)),
        ("String.prototype.trimStart", Intrinsic::StrTrim(1)),
        ("String.prototype.trimLeft", Intrinsic::StrTrim(1)),
        ("String.prototype.trimEnd", Intrinsic::StrTrim(2)),
        ("String.prototype.trimRight", Intrinsic::StrTrim(2)),
        ("String.prototype.lastIndexOf", Intrinsic::StrLastIndexOf),
        ("Boolean", Intrinsic::BoolCtor),
        ("Boolean.prototype.valueOf", Intrinsic::BoolIdentity),
        ("Boolean.prototype.toString", Intrinsic::BoolToString),
        ("Number", Intrinsic::NumberCtor),
        ("String", Intrinsic::StringCtor),
        (
            "DataView.prototype.getInt8",
            Intrinsic::DataViewGet(DvKind::I8),
        ),
        (
            "DataView.prototype.getUint8",
            Intrinsic::DataViewGet(DvKind::U8),
        ),
        (
            "DataView.prototype.getInt16",
            Intrinsic::DataViewGet(DvKind::I16),
        ),
        (
            "DataView.prototype.getUint16",
            Intrinsic::DataViewGet(DvKind::U16),
        ),
        (
            "DataView.prototype.getInt32",
            Intrinsic::DataViewGet(DvKind::I32),
        ),
        (
            "DataView.prototype.getUint32",
            Intrinsic::DataViewGet(DvKind::U32),
        ),
        (
            "DataView.prototype.getFloat32",
            Intrinsic::DataViewGet(DvKind::F32),
        ),
        (
            "DataView.prototype.getFloat64",
            Intrinsic::DataViewGet(DvKind::F64),
        ),
        (
            "DataView.prototype.setInt8",
            Intrinsic::DataViewSet(DvKind::I8),
        ),
        (
            "DataView.prototype.setUint8",
            Intrinsic::DataViewSet(DvKind::U8),
        ),
        (
            "DataView.prototype.setInt16",
            Intrinsic::DataViewSet(DvKind::I16),
        ),
        (
            "DataView.prototype.setUint16",
            Intrinsic::DataViewSet(DvKind::U16),
        ),
        (
            "DataView.prototype.setInt32",
            Intrinsic::DataViewSet(DvKind::I32),
        ),
        (
            "DataView.prototype.setUint32",
            Intrinsic::DataViewSet(DvKind::U32),
        ),
        (
            "DataView.prototype.setFloat32",
            Intrinsic::DataViewSet(DvKind::F32),
        ),
        (
            "DataView.prototype.setFloat64",
            Intrinsic::DataViewSet(DvKind::F64),
        ),
    ] {
        if let Some(n) = native_index(vm, path) {
            intrinsics.insert(n, k);
        }
    }
    let next_atom = vm.atoms.intern("next");
    if let Some(proto) = vm.intrinsics.array_iterator.proto
        && let Some(next) = engine::peek_property(vm, Value::from_object(proto), next_atom)
        && let Target::Native(n) = target_of(vm, next)
    {
        intrinsics.insert(n, Intrinsic::ArrayIterNext);
    }
    if let Some(proto) = vm.intrinsics.map_iterator.proto
        && let Some(next) = engine::peek_property(vm, Value::from_object(proto), next_atom)
        && let Target::Native(n) = target_of(vm, next)
    {
        intrinsics.insert(n, Intrinsic::CollIterNext(true));
    }
    if let Some(proto) = vm.intrinsics.set_iterator.proto
        && let Some(next) = engine::peek_property(vm, Value::from_object(proto), next_atom)
        && let Target::Native(n) = target_of(vm, next)
    {
        intrinsics.insert(n, Intrinsic::CollIterNext(false));
    }
    let slow_natives = collect_slow_natives(vm);
    let skips: Vec<(usize, &'static str)> = (0..funs.len())
        .filter_map(|i| leave_to_interpreter(&funs, i, &slow_natives).map(|why| (i, why)))
        .collect();
    for (i, why) in skips {
        let p = &funs[i].profile;
        lost.push(format!(
            "left to the interpreter: {} [{}..{}] weight {}: {why}",
            p.name, p.start, p.end, p.weight
        ));
        funs[i].code = None;
    }
    drop_uncompiled_callees(&mut funs, &mut lost);
    // The heaviest functions first, and only those that are worth their size.
    let total: u64 = funs.iter().map(|f| f.profile.weight).sum();
    let mut order: Vec<usize> = (0..funs.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(funs[i].profile.weight));
    let mut chosen = Vec::new();
    let worth = worth(&funs, &opt);
    order.retain(|&i| funs[i].code.is_some() && pays(&worth[i], &opt));
    for i in order.into_iter().skip(opt.only.0).take(if opt.only.1 == 0 {
        usize::MAX
    } else {
        opt.only.1
    }) {
        funs[i].index = Some(chosen.len());
        chosen.push(i);
    }
    let writes = writes_to_globals(&funs);
    let quiet = engine::quiet_natives(vm);
    let abs = wind::vm::gale::rt::abs(vm);
    let apply = native_index(vm, "Function.prototype.apply");
    let mut by_chunk = FxHashMap::default();
    for (i, c) in chunks.iter().enumerate() {
        if let Some(id) = c {
            by_chunk.insert(id.0.get(), i);
        }
    }
    let mut cx = Cx {
        vm,
        abs,
        el: elements_layout(),
        opt,
        hints,
        funs: funs
            .into_iter()
            .map(|f| Rc::new(std::cell::RefCell::new(f)))
            .collect(),
        shape_ids: vec![None; profile.shapes.len()],
        shape_paths: profile.shapes,
        meta: Meta {
            engine,
            shapes_before,
            ..Meta::default()
        },
        area_next: area() + AREA_FREE,
        array_scratch: None,
        dv_scratch: None,
        closure_scratch: None,
        bind_scratch: None,
        by_chunk,
        intrinsics,
        apply,
        descs: FxHashMap::default(),
        guard_ids: FxHashMap::default(),
        names: FxHashMap::default(),
        questions: FxHashMap::default(),
        globals: FxHashMap::default(),
        writes,
        impure: std::collections::HashSet::new(),
        log: Vec::new(),
        quiet,
        call_any: (HELPERS.len() + 2 * chosen.len()) as u32,
    };
    cx.log.push(format!(
        "{} functions in the profile, {missing} not found in the source, {} compiled; {}",
        cx.funs.len(),
        chosen.len(),
        format_args!("intrinsics {}", cx.intrinsics.len())
    ));
    cx.log.extend(lost);
    let mut out: Vec<Func> = Vec::new();
    let mut names: Vec<(u32, String)> = HELPERS
        .iter()
        .enumerate()
        .map(|(i, h)| (i as u32, h.0.to_owned()))
        .collect();
    // Wind asks about these even if they are not compiled.
    for f in (0..cx.funs.len())
        .filter(|&f| cx.fun(f).profile.made_few())
        .collect::<Vec<_>>()
    {
        cx.meta_of(f);
    }
    for (k, &f) in chosen.iter().enumerate() {
        let name = cx.fun(f).profile.name.clone();
        let m = cx.meta_of(f);
        // The coldest functions come last, and stay in the interpreter when the area fills up.
        let full = cx.area_next > area() + AREA_WORDS as u32 * 7;
        let refuse = full || cx.opt.refuse.is_some_and(|from| k % 2 == from);
        let func = match build(&mut cx, f, refuse) {
            Ok((func, note)) => {
                cx.meta.fns[m].entry = k as u32;
                let line = {
                    let p = &cx.fun(f).profile;
                    let share = p.weight * 1000 / total.max(1);
                    let (start, end, bytes) = (p.start, p.end, func.code.len());
                    let hot = p.sites.len();
                    format!(
                        "{name} [{start}..{end}] weight {share} bytes {bytes} {note} hot {hot} calls {} work {}",
                        p.entries, p.weight
                    )
                };
                cx.log.push(line);
                func
            }
            Err(e) => {
                cx.log.push(format!("{name} not compiled: {e}"));
                build(&mut cx, f, true)?.0
            }
        };
        if cx.opt.dump {
            let code = cx.fun(f).code.clone().ok_or("no code")?;
            for i in code.ins.values() {
                let ext = if i.op == Opcode::Ext {
                    format!("{:?}", ExtOp::from_byte(i.ext))
                } else {
                    String::new()
                };
                let site = cx
                    .fun(f)
                    .profile
                    .sites
                    .get(&(i.pc as u32))
                    .map(|s| {
                        format!(
                            "n{} a{} b{} r{} maps{:?} many{} {:?} {:?}",
                            s.n, s.a, s.b, s.r, s.maps, s.many, s.targets, s.inner
                        )
                    })
                    .unwrap_or_default();
                let name = if matches!(
                    i.op,
                    Opcode::GetPropIc
                        | Opcode::SetPropIc
                        | Opcode::DefinePropIc
                        | Opcode::CallMethodIc
                ) {
                    cx.fun(f).ic_names[i.c]
                        .as_deref()
                        .unwrap_or("<non-text>")
                        .to_string()
                } else {
                    String::new()
                };
                let line = format!(
                    "  {:4} {:?}{ext} a{} b{} c{} bx{} p{:#x} {name} -> {} live {:?} {site}",
                    i.pc,
                    i.op,
                    i.a,
                    i.b,
                    i.c,
                    i.bx,
                    i.payload,
                    i.to,
                    code.live_at(i.pc).iter().take(40).collect::<Vec<_>>()
                );
                cx.log.push(line);
            }
        }
        names.push((HELPERS.len() as u32 + k as u32, format!("js:{name}")));
        out.push(func);
    }
    let n = out.len();
    let mut thunks = Vec::new();
    for (k, &f) in chosen.iter().enumerate() {
        thunks.push((HELPERS.len() + n + k) as u32);
        names.push((
            (HELPERS.len() + n + k) as u32,
            format!("enter:{}", cx.fun(f).profile.name),
        ));
        let params = u32::from(cx.fun(f).body.param_count);
        let mut c = vec![0x41, 0, 0x28, 2];
        uleb(&mut c, u64::from(cx.abs.regs_ptr));
        c.extend([
            0x20, 0, 0x41, 3, 0x74, 0x6A, 0x21, 3, 0x20, 0, 0x20, 1, 0x20, 2,
        ]);
        for r in 0..=params {
            c.extend([0x20, 3, 0x29, 3]);
            uleb(&mut c, u64::from(8 * r));
        }
        if cx.fun(f).code.as_ref().is_some_and(|code| code.counts) {
            c.extend([0x41, 0, 0x28, 2]);
            uleb(&mut c, u64::from(area() + AREA_ARGC));
        }
        c.push(0x12);
        uleb(&mut c, (HELPERS.len() + k) as u64);
        out.push(Func {
            params: vec![I32; 3],
            result: I64,
            locals: vec![I32],
            code: c,
            ..Func::default()
        });
    }
    names.push((cx.call_any, "call_any".to_owned()));
    out.push(stubs::call_any(&cx.abs, cx.call_any));
    names.push((cx.call_any + 1, "w_has_own".to_owned()));
    out.push(stubs::w_has_own(&cx.abs));
    names.push((cx.call_any + 2, "w_get_elem".to_owned()));
    out.push(stubs::w_get_elem(&cx.abs));
    names.push((cx.call_any + 3, "w_set_named".to_owned()));
    out.push(stubs::w_set_named(&cx.abs));
    names.push((cx.call_any + 4, "w_get_keyed".to_owned()));
    out.push(stubs::w_get_keyed(&cx.abs));
    names.push((cx.call_any + 5, "w_get_named".to_owned()));
    out.push(stubs::w_get_named(&cx.abs));
    names.push((cx.call_any + 6, "w_get_any".to_owned()));
    out.push(stubs::w_get_any(&cx.abs));
    names.push((cx.call_any + 7, "w_in".to_owned()));
    out.push(stubs::w_in(&cx.abs));
    names.push((cx.call_any + 8, "w_get_private".to_owned()));
    out.push(stubs::w_get_private(&cx.abs));
    names.push((cx.call_any + 9, "w_regexp_test".to_owned()));
    out.push(stubs::w_regexp_test(&cx.abs));
    names.push((cx.call_any + 10, "w_str_affix".to_owned()));
    out.push(stubs::w_str_affix(&cx.abs));
    names.push((cx.call_any + 11, "w_str_index_of".to_owned()));
    out.push(stubs::w_str_index_of(&cx.abs));
    names.push((cx.call_any + 12, "w_array_index_of".to_owned()));
    out.push(stubs::w_array_index_of(&cx.abs, &cx.el));
    names.push((cx.call_any + 13, "w_set_keyed".to_owned()));
    out.push(stubs::w_set_keyed(&cx.abs));
    cx.meta.entries = n as u32;
    if cx.area_next > area() + AREA_WORDS as u32 * 8 {
        return Err("the area is full".into());
    }
    // Every shape made since the realm was, in order, so that the next visit makes the same ones.
    for id in shapes_before..cx.vm.heap.shapes.len() as u32 {
        let s = cx.vm.heap.shapes.shape(ShapeId(id)).ok_or("lost shape")?;
        let (parent, atom, flags) = (
            s.parent().unwrap_or(ShapeId(0)),
            s.last_atom(),
            s.last_slot().flags,
        );
        let name = engine::shared_name(cx.vm, atom).ok_or("shape without a name")?;
        cx.meta.shapes.push((parent.0, name, flags.0));
    }
    let (mut before, mut most) = (0, 0);
    for (k, f) in out.iter_mut().enumerate() {
        let shared = if k < n {
            match crate::locals::share_js(f) {
                Ok((was, is, has_loop)) => {
                    if has_loop {
                        mark_loop(f);
                    }
                    Ok((was, is))
                }
                Err(why) => Err(why),
            }
        } else if k < 2 * n {
            crate::locals::share(f)
        } else {
            crate::locals::share_stub(f)
        };
        match shared {
            Ok((was, is)) => (before, most) = (before.max(was), most.max(is)),
            Err(why) => cx.log.push(format!("locals stay as they are: {why}")),
        }
    }
    cx.log.push(format!(
        "at most {before} locals in a function, {most} after sharing"
    ));
    let mut wasm = crate::emit::module_with_names(&out, &mut thunks, &mut names);
    let bare = wasm.len();
    wasm.extend(name_section(&names));
    cx.log.push(format!(
        "module {bare} bytes, {} with names, {} shapes, {} fallback points, {} bytes of area",
        wasm.len(),
        cx.meta.shapes.len(),
        cx.meta.deopts.len(),
        cx.area_next - area()
    ));
    if live {
        cx.meta.engine = fingerprint(cx.vm);
    }
    Ok(Output {
        wasm,
        meta: cx.meta.to_bytes(),
        log: cx.log.join("\n"),
    })
}

/// Writes values to the registers that the interpreter reads them from.
fn spill_all(b: &mut B<'_, '_>, p: u32, spills: Vec<(u32, V)>, c: &mut Vec<u8>) {
    // One array stands for one virtual result, however many registers hold it.
    let mut made: Vec<(V, u32)> = Vec::new();
    for (h, v) in spills {
        if let Def::Keys(_)
        | Def::ForIn { .. }
        | Def::VirtualArray(..)
        | Def::VirtualSplit { .. }
        | Def::VirtualObj { .. }
        | Def::VirtualRegExp { .. }
        | Def::VirtualClosure { .. }
        | Def::VirtualBoundFn { .. } = b.vals[v as usize].def
            && !made.iter().any(|m| m.0 == v)
        {
            let l = b.local(I64);
            push_into(&b.vals, &b.st, v, Rep::Tagged, c);
            c.push(0x21);
            uleb(c, u64::from(l));
            made.push((v, l));
        }
        c.push(0x20);
        uleb(c, u64::from(p));
        if let Some(&(_, l)) = made.iter().find(|m| m.0 == v) {
            c.push(0x20);
            uleb(c, u64::from(l));
        } else {
            push_into(&b.vals, &b.st, v, Rep::Tagged, c);
        }
        c.extend([0x37, 3]);
        uleb(c, u64::from(8 * h));
    }
}

/// What compiling a function means, with everything that it will inline.
#[derive(Clone, Copy, Default)]
struct Worth {
    /// Instructions of bytecode that get code.
    size: usize,
    /// Those that the recorded visit ran, and the calls that it made.
    work: f64,
    calls: f64,
}
fn worth(funs: &[Fun], opt: &Options) -> Vec<Worth> {
    const DEEPEST: usize = 8;
    let own: Vec<Worth> = funs
        .iter()
        .map(|f| Worth {
            size: f.profile.sites.len(),
            work: f.profile.weight as f64,
            calls: f.profile.entries.into(),
        })
        .collect();
    // For each call of a small function: which one, and its part of all calls of that function.
    let inlined = |f: &Fun| -> Vec<(usize, f64)> {
        let mut calls = Vec::new();
        for site in f.profile.sites.values() {
            let several = site.targets.len() + site.inner.len();
            for t in site.targets.iter().chain(&site.inner) {
                let Some(t) = t.function().map(|t| t as usize) else {
                    continue;
                };
                let Some(to) = own
                    .get(t)
                    .filter(|w| w.size > 0 && w.size <= opt.inline_len)
                else {
                    continue;
                };
                let times = f64::from(site.n) / several as f64;
                if !pays_inlined(&funs[t].profile, times, opt) {
                    continue;
                }
                calls.push((t, (times / to.calls.max(1.0)).min(1.0)));
            }
        }
        calls
    };
    let calls: Vec<Vec<(usize, f64)>> = funs.iter().map(inlined).collect();
    let mut all = own.clone();
    for _ in 1..DEEPEST {
        let next = |f: usize| {
            let mut sum = own[f];
            for &(t, part) in &calls[f] {
                if sum.size + all[t].size <= own[f].size + opt.inline_total {
                    sum.size += all[t].size;
                    sum.work += all[t].work * part;
                    sum.calls += all[t].calls * part;
                }
            }
            sum
        };
        all = (0..funs.len()).map(next).collect();
    }
    all
}
// Machine instructions, measured on programs and pages, and right within a factor of two.
const SAVED_PER_INSTRUCTION: f64 = 25.0;
const SAVED_PER_CALL: f64 = 500.0;
const SAVED_PER_INLINED_CALL: f64 = 225.0;
const SPENT_PER_BYTE: f64 = 300.0;
/// Bytes of Wasm for an instruction of bytecode and for a call that is not inlined.
const BYTES_PER_INSTRUCTION: f64 = 90.0;
const BYTES_PER_CALL: f64 = 600.0;

/// Whether compiled code saves more than V8 spends to compile it.
fn pays(worth: &Worth, opt: &Options) -> bool {
    let Some(visits) = opt.visits else {
        return worth.calls > 0.0;
    };
    let saved = worth.work * SAVED_PER_INSTRUCTION + worth.calls * SAVED_PER_CALL;
    saved * visits as f64 >= worth.size as f64 * BYTES_PER_INSTRUCTION * SPENT_PER_BYTE
}
/// The same for a copy of a function at a call that ran `times`. Without this, a function that
/// runs once takes in all others, and has no room left for the calls that run often. A function
/// that works long for each call gains nothing from it.
pub(super) fn pays_inlined(p: &FnProfile, times: f64, opt: &Options) -> bool {
    const LONGEST: u64 = 500;
    let Some(visits) = opt.visits else {
        return true;
    };
    let size = p.sites.len();
    if p.weight > LONGEST * u64::from(p.entries.max(1)) {
        return false;
    }
    let bytes = size as f64 * BYTES_PER_INSTRUCTION - BYTES_PER_CALL;
    times * SAVED_PER_INLINED_CALL * visits as f64 >= bytes * SPENT_PER_BYTE
}
/// How many parameters the code of function number `k` of the module has.
fn params_of(cx: &Cx<'_>, k: usize) -> usize {
    let at = k + HELPERS.len();
    if at == cx.call_any as usize {
        return stubs::CALL_ANY_PARAMS;
    }
    if at == cx.call_any as usize + 1 {
        return stubs::W_HAS_OWN_PARAMS;
    }
    if at == cx.call_any as usize + 2 {
        return stubs::W_GET_ELEM_PARAMS;
    }
    if at == cx.call_any as usize + 3 {
        return stubs::W_SET_NAMED_PARAMS;
    }
    if at == cx.call_any as usize + 4 {
        return stubs::W_GET_KEYED_PARAMS;
    }
    if at == cx.call_any as usize + 5 {
        return stubs::W_GET_NAMED_PARAMS;
    }
    if at == cx.call_any as usize + 6 {
        return stubs::W_GET_ANY_PARAMS;
    }
    if at == cx.call_any as usize + 7 {
        return stubs::W_IN_PARAMS;
    }
    if at == cx.call_any as usize + 8 {
        return stubs::W_GET_PRIVATE_PARAMS;
    }
    if at == cx.call_any as usize + 9 {
        return stubs::W_REGEXP_TEST_PARAMS;
    }
    if at == cx.call_any as usize + 10 {
        return stubs::W_STR_AFFIX_PARAMS;
    }
    if at == cx.call_any as usize + 11 {
        return stubs::W_STR_INDEX_OF_PARAMS;
    }
    if at == cx.call_any as usize + 12 {
        return stubs::W_ARRAY_INDEX_OF_PARAMS;
    }
    if at == cx.call_any as usize + 13 {
        return stubs::W_SET_KEYED_PARAMS;
    }
    let of = |f: &&Rc<std::cell::RefCell<Fun>>| f.borrow().index == Some(k);
    cx.funs.iter().find(of).map_or(0, |f| {
        let f = f.borrow();
        let counts = f.code.as_ref().is_some_and(|c| c.counts);
        4 + usize::from(f.body.param_count) + usize::from(counts)
    })
}

/// How often the recorded visit wrote each top-level variable, also in functions that stay in the
/// interpreter.
fn writes_to_globals(funs: &[Fun]) -> FxHashMap<Rc<str>, u64> {
    let mut writes = FxHashMap::default();
    for fun in funs {
        let code = &fun.body.code;
        let mut pc = 0;
        while pc < code.len() {
            let i = code::decode(code, pc);
            let times = fun.profile.sites.get(&(pc as u32)).map_or(0, |s| s.n);
            if i.is(ExtOp::SetGlobalIc)
                && times > 0
                && let Some(name) = fun.atom_names.get(usize::from(i.payload as u16))
            {
                *writes.entry(name.clone()).or_insert(0) += u64::from(times);
            }
            pc = i.next;
        }
    }
    writes
}

/// Whether an instruction can need memory by itself. Functions with one look at the heap when they
/// start, because recursion has no other place for that.
fn may_allocate(i: &Ins) -> bool {
    match i.op {
        Opcode::NewObject | Opcode::Add | Opcode::BinaryConst | Opcode::Construct => true,
        Opcode::Call | Opcode::CallMethodIc => true,
        Opcode::Ext => !matches!(
            ExtOp::from_byte(i.ext),
            Some(
                ExtOp::Nop
                    | ExtOp::Debugger
                    | ExtOp::TypeOf
                    | ExtOp::StrictNotEq
                    | ExtOp::Eq
                    | ExtOp::NotEq
                    | ExtOp::Gt
                    | ExtOp::Ge
                    | ExtOp::In
                    | ExtOp::CheckTdz
                    | ExtOp::GetArgumentsLength
                    | ExtOp::GetArgument
                    | ExtOp::JmpIfNullish
                    | ExtOp::JmpIfNotNullish
                    | ExtOp::Throw
            )
        ),
        _ => false,
    }
}

/// The code of a function that is not inlined. Its caller left the arguments behind the parameters
/// in their registers, and there they stay, like variables that inner functions share.
fn outermost(code: &Rc<Code>, params: usize) -> Rc<Code> {
    if code.kept <= params {
        return code.clone();
    }
    let mut code = Code::clone(code);
    (params + 1..=code.kept).for_each(|r| code.captured.add(r));
    Rc::new(code)
}

/// One function. With `give_up`, its code only hands the call to the interpreter.
pub(super) fn build(cx: &mut Cx<'_>, f: usize, give_up: bool) -> Res<(Func, String)> {
    let code = cx.fun(f).code.clone().ok_or("no code")?;
    let params = u32::from(cx.fun(f).body.param_count);
    let max_regs = usize::from(cx.fun(f).body.max_regs).max(params as usize + 1);
    let mut improve = !give_up && cx.opt.improves(f);
    let mut why = String::new();
    for _ in 0..12 {
        let mut b = B {
            improve,
            vals: Vec::new(),
            locals: vec![I32; 3],
            nparams: 4 + params + u32::from(code.counts),
            blocks: vec![Block::default()],
            cur: 0,
            nest: 0,
            st: State {
                flen: Some(0),
                ..State::default()
            },
            frames: vec![Frame {
                f,
                code: outermost(&code, params as usize),
                given: None,
                win: 0,
                saved: vec![],
                saved_live: Regs::default(),
                resume: 0,
                ret: 0,
                construct: false,
                closure: None,
                virtual_ups: None,
                rank: 0,
            }],
            stubs: Vec::new(),
            stub_ids: FxHashMap::default(),
            rests_on: FxHashMap::default(),
            pc: 0,
            dead: false,
            inlined: 0,
            undef: 0,
            retry: false,
            slow: None,
            guessed: true,
            made: BTreeMap::new(),
            hint_str: FxHashSet::default(),
            hint_obj: FxHashSet::default(),
            max_reg_written: 0,
            cx: &mut *cx,
        };
        b.undef = b.konst(Value::UNDEFINED.to_bits());
        b.st.regs = vec![b.undef; max_regs];
        for r in 0..=params {
            let proven = b.cx.hints.and_then(|h| h.param_type(f, r as usize));
            let default_ty = if r == 0 { T_ANY } else { T_ANY & !T_EMPTY };
            b.vals.push(Val {
                rep: Rep::Tagged,
                local: 3 + r,
                ty: proven.unwrap_or(default_ty),
                def: Def::Plain,
            });
            b.st.regs[r as usize] = b.vals.len() as V - 1;
        }
        if code.counts {
            b.vals.push(Val {
                rep: Rep::Int,
                local: 4 + params,
                ty: T_INT,
                def: Def::Plain,
            });
            b.frames[0].given = Some(b.vals.len() as V - 1);
        }
        // Inner functions read these from memory, also when the interpreter takes over at once.
        // Variables get their first value from an instruction, and before it can hold arguments.
        let captured: Vec<usize> = code
            .captured
            .iter()
            .filter(|&r| r <= params as usize)
            .collect();
        for r in captured {
            let v = b.st.regs[r];
            b.spill(r as u32, v);
            b.st.homes.remove(&(r as u32));
        }
        if !give_up {
            // Deep recursion continues in the interpreter, which needs no Wasm stack.
            b.get(L_DEPTH);
            b.i32c(DEPTH_LIMIT as i32);
            b.e(&[0x4B]);
            b.get(L_BASE);
            b.i32c((REGS_CAP - REGS_SLACK) as i32);
            b.e(&[0x4B, 0x72]);
            let stub = b.exit("stack nearly full");
            b.leave_if(stub);
            if code.ins.values().any(may_allocate) {
                let start = Ins {
                    pc: 0,
                    next: 0,
                    to: 0,
                    ..code::decode(&[Opcode::Jmp as u32], 0)
                };
                b.look(&start);
            }
        }
        if give_up {
            b.bail("not compiled");
        } else {
            b.run()?;
        }
        if b.retry {
            continue;
        }
        if b.locals.len() > 49_000 {
            return Err("too many locals".into());
        }
        let mut stubs = Vec::new();
        let p = b.nparams + 1;
        // In Wasm a stub can only go on in one that comes later, and it was made after that one.
        let all = std::mem::take(&mut b.stubs);
        let last = all.len().max(1) as u32 - 1;
        for far in b.blocks.iter_mut().flat_map(|block| &mut block.far) {
            far.1 = last - far.1;
        }
        for (at, s) in all.into_iter().enumerate().rev() {
            let mut c = Vec::new();
            match s {
                Stub::Failed { guard, then } => {
                    c.extend([0x41, 0, 0x41]);
                    sleb(&mut c, i64::from(guard) + 1);
                    c.extend([0x36, 2]);
                    uleb(&mut c, u64::from(area() + AREA_WHY));
                    c.push(0x0C);
                    uleb(&mut c, at as u64 - u64::from(then) - 1);
                    stubs.push(c);
                    continue;
                }
                Stub::Unwind => {
                    c.extend([0x20, L_DEPTH as u8, 0x10]);
                    uleb(&mut c, u64::from(helper("h_unwind")));
                }
                Stub::Finished => {
                    c.extend([0x41, 0, 0x29, 3]);
                    uleb(&mut c, u64::from(area() + AREA_RET));
                }
                Stub::Deopt {
                    desc,
                    spills,
                    closures,
                } => {
                    if !spills.is_empty() {
                        c.extend([0x41, 0, 0x28, 2]);
                        uleb(&mut c, u64::from(b.cx.abs.regs_ptr));
                        c.extend([0x20, L_BASE as u8, 0x41, 3, 0x74, 0x6A, 0x21]);
                        uleb(&mut c, u64::from(p));
                    }
                    spill_all(&mut b, p, spills, &mut c);
                    for (k, v) in closures {
                        c.extend([0x41, 0]);
                        push_into(&b.vals, &b.st, v, Rep::Obj, &mut c);
                        c.extend([0x36, 2]);
                        uleb(&mut c, u64::from(area() + AREA_CLOSURES + 4 * k));
                    }
                    if let Some(given) = b.frames[0].given {
                        c.extend([0x41, 0]);
                        push_into(&b.vals, &b.st, given, Rep::Int, &mut c);
                        c.extend([0x36, 2]);
                        uleb(&mut c, u64::from(area() + AREA_ARGC));
                    }
                    c.extend([
                        0x20,
                        L_BASE as u8,
                        0x20,
                        L_DEPTH as u8,
                        0x20,
                        L_CLOSURE as u8,
                        0x41,
                    ]);
                    sleb(&mut c, i64::from(desc));
                    c.push(0x10);
                    uleb(&mut c, u64::from(helper("h_deopt")));
                }
            }
            c.push(0x0F);
            stubs.push(c);
        }
        let n_stubs = stubs.len();
        let mut types = vec![I32; 3];
        types.extend(vec![I64; params as usize + 1]);
        types.extend(code.counts.then_some(I32));
        let mut locals = std::mem::take(&mut b.locals);
        let world = crate::opt::World {
            abs: b.cx.abs,
            data: b.cx.el.ptr,
            length: b.cx.el.len,
            area: area()..area() + AREA_WORDS as u32 * 8,
            globals: b.cx.meta.globals.iter().map(|g| g.1).collect(),
            call_any: b.cx.call_any,
        };
        world.remember();
        let better = improve.then(|| {
            crate::opt::optimize(&crate::opt::Input {
                blocks: &b.blocks,
                stubs: &stubs,
                params: &types,
                locals: &locals,
                inner: &|k| params_of(b.cx, k as usize),
                world: &world,
                peel: b.cx.opt.peel,
                tell: b.cx.opt.dump,
            })
        });
        let bytes = match better {
            Some(Ok(better)) => {
                locals = better.locals;
                why = better.story;
                better.code
            }
            Some(Err(e)) => {
                // Again, without what is only for the optimizer.
                why = format!(", not improved: {e}");
                improve = false;
                continue;
            }
            None => stitch(&b.blocks, &stubs)?,
        };
        let note = format!(
            "blocks {} values {} fallbacks {n_stubs} inlined {}{}{why}",
            b.blocks.len(),
            b.vals.len(),
            b.inlined,
            if b.cx.opt.dump {
                format!("\n   made {:?}", b.made)
            } else {
                String::new()
            }
        );
        let mut prologue = Vec::new();
        if b.max_reg_written > 0 {
            let hi = types.len() as u32 + locals.len() as u32;
            locals.push(I32);
            prologue.extend([0x20, L_BASE as u8, 0x41]);
            sleb(&mut prologue, i64::from(b.max_reg_written));
            prologue.extend([0x6A, 0x22]);
            uleb(&mut prologue, u64::from(hi));
            prologue.extend([0x41, 0, 0x28, 2]);
            uleb(&mut prologue, u64::from(area() + AREA_REGS_HIGH));
            prologue.extend([0x4B, 0x04, VOID, 0x41, 0, 0x20]);
            uleb(&mut prologue, u64::from(hi));
            prologue.extend([0x36, 2]);
            uleb(&mut prologue, u64::from(area() + AREA_REGS_HIGH));
            prologue.push(0x0B);
        }
        // After the last stub returned, nothing follows.
        return Ok((
            Func {
                params: types,
                result: I64,
                locals,
                code: [prologue, bytes, vec![0x00]].concat(),
                ..Func::default()
            },
            note,
        ));
    }
    Err("effects of loops did not settle".into())
}
