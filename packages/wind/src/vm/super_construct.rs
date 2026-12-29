// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `super(...)` in a constructor, and in the arrows and direct evals inside one.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

use super::call::enter_field_init;
use super::call_cold::{fail, rooted_construct};
use super::ext::error_outcome;
use super::frame::{FRAME_HAS_COLD, FRAME_IS_CONSTRUCT};
use super::{ExtOutcome, Vm, property, upvalue};

/// What an arrow with `super()` captured from its constructor, which may have returned by now.
/// Without it, everything is in the frame of the constructor.
#[derive(Clone, Copy)]
pub(crate) struct Captured {
    this: usize,
    new_target: Value,
}

impl Captured {
    /// `this` is the number of the captured variable plus one, or zero outside arrows.
    pub(super) fn new(this: u16, new_target: Value) -> Option<Self> {
        let this = usize::from(this).checked_sub(1)?;
        Some(Self { this, new_target })
    }
}

/// Finds the running constructor that `closure` calls `super()` for.
fn constructor_frame(vm: &Vm, closure: ObjectId) -> Option<usize> {
    let running = vm.frames.len().checked_sub(1)?;
    if vm.frames[running].has_flag(FRAME_IS_CONSTRUCT) {
        return Some(running);
    }
    // An arrow or direct eval shares the home object of the constructor it belongs to.
    let home = upvalue::closure_home(vm, closure);
    (0..running).rev().find(|&index| {
        let candidate = vm.frames[index];
        candidate.has_flag(FRAME_IS_CONSTRUCT)
            && upvalue::closure_home(vm, candidate.closure()) == home
    })
}

/// The constructor of the class that `closure` is in. A page can replace the property, so the
/// function has to share the home object with `closure`.
fn class_constructor(vm: &Vm, closure: ObjectId) -> Option<ObjectId> {
    let home = upvalue::closure_home(vm, closure)?;
    let (_, value, _) = property::own_private(vm, home, Atom::CONSTRUCTOR)?;
    let constructor = value.as_object()?;
    (upvalue::closure_home(vm, constructor) == Some(home)).then_some(constructor)
}

fn already_called() -> JsError {
    JsError::new(
        ErrorKind::ReferenceError,
        "Super constructor may only be called once",
    )
}

pub(crate) fn super_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    args: &[Value],
    captured: Option<Captured>,
) -> Result<Value, JsError> {
    let running = vm.frames.len().saturating_sub(1);
    let frame_index = constructor_frame(vm, closure);
    let constructor = match (frame_index, captured) {
        (Some(index), _) => vm.frames[index].closure(),
        (None, Some(_)) => class_constructor(vm, closure).ok_or_else(already_called)?,
        (None, None) => return Err(already_called()),
    };
    vm.root_temp(Value::from_object(constructor));
    let Some(parent_id) = vm.heap.header(constructor).proto else {
        return fail("no super constructor");
    };
    let frame = frame_index.map(|index| vm.frames[index]);
    let kept = frame
        .filter(|frame| frame.has_flag(FRAME_HAS_COLD))
        .and_then(|frame| vm.cold_frames.get(frame.cold_idx() as usize))
        .map(|cold| cold.new_target);
    let new_target = captured
        .map(|captured| captured.new_target)
        .or(kept)
        .filter(|value| !value.is_undefined())
        .unwrap_or(Value::from_object(constructor));
    let implicit = vm.heap.header(constructor).aux_u32 == 1;
    let forwarded: Vec<Value> = match frame {
        Some(frame) if implicit && args.is_empty() && frame.argc() > 0 => {
            let start = frame.reg_base() as usize + 1;
            let given = vm.regs.get(start..start + usize::from(frame.argc()));
            given.unwrap_or(&[]).to_vec()
        }
        _ => Vec::new(),
    };
    let args = if forwarded.is_empty() {
        args
    } else {
        &forwarded
    };
    let parent = Value::from_object(parent_id);
    let value =
        match super::call::construct_native_with_shim(vm, host, parent_id, args, new_target, 0) {
            Some(result) => result?,
            None => rooted_construct(vm, host, parent, args, new_target, None)?,
        };
    // The parent has run even when this was the second call, and only then is it an error.
    let this = match (captured, frame) {
        (Some(captured), _) => upvalue::read_upval(vm, running, captured.this),
        (None, frame) => frame.and_then(|frame| vm.regs.get(frame.reg_base() as usize).copied()),
    };
    if this.is_some_and(|this| this.is_object()) {
        return Err(already_called());
    }
    if let Some(captured) = captured {
        upvalue::write_upval(vm, running, captured.this, value);
    } else if let Some(slot) = frame.and_then(|f| vm.regs.get_mut(f.reg_base() as usize)) {
        *slot = value;
    }
    // The constructor sets the fields itself after its own `super()`, but not after this one.
    if frame_index != Some(running)
        && let Some(init) = field_init(vm, constructor)
    {
        let root = vm.enter_roots();
        vm.root_temp(value);
        let result = vm.call_value(init, value, &[], host);
        vm.exit_roots(root);
        result?;
    }
    Ok(value)
}

/// Sets the fields of the object that the running constructor works on.
pub(super) fn init_fields(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, instr_pc: u32) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let Some(init) = field_init(vm, frame.closure()) else {
        return ExtOutcome::Unhandled;
    };
    let object = vm.regs[frame.reg_base() as usize];
    if enter_field_init(vm, init, object, instr_pc) {
        return ExtOutcome::Pushed;
    }
    match vm.call_value(init, object, &[], host) {
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

/// The function that sets the fields of instances of the class with this constructor. It belongs
/// to that class alone: a subclass from another script has its own under the same name.
pub(super) fn field_init(vm: &mut Vm, constructor: ObjectId) -> Option<Value> {
    let home = upvalue::closure_home(vm, constructor)?;
    super::instance_of::prototype_field_init(vm, home)
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use crate::compiler::lazy_store::LazyPolicy;
    use crate::realm::RealmOptions;

    fn check(cases: &[(&str, &str)]) {
        let lazy = LazyPolicy {
            min_bytes: 0,
            force: true,
        };
        for (source, expected) in cases {
            for lazy in [LazyPolicy::default(), lazy] {
                let options = RealmOptions {
                    lazy,
                    ..RealmOptions::default()
                };
                let source = format!(
                    "(() => {{ const attempt = (f) => {{ try {{ return f() }} \
                        catch (e) {{ return e.name }} }}; {source} }})()"
                );
                let actual = crate::eval_fresh_with_options(&source, options);
                let actual = actual.unwrap_or_else(|error| error.to_string());
                assert_eq!(actual, *expected, "{source}");
            }
        }
    }

    #[test]
    fn field_init_shapes_and_dict_prototypes() {
        check(&[
            (
                r#"let ok = true;
                   const k = 'dyn';
                   class A {
                     [k] = 1;
                     #p = 2;
                     #m() { return this.#p + 1 }
                     get #g() { return this.#m() + 1 }
                     read() { return this.#g }
                   }
                   class B extends A {
                     [k + '2'] = 3;
                     #q = 4;
                     #n() { return this.#q + 1 }
                     get #h() { return this.#n() + 1 }
                     read2() { return this.#h }
                   }
                   for (let i = 0; i < 12; i++) {
                     const b = new B();
                     ok = ok && b.dyn === 1 && b.dyn2 === 3 && b.read() === 4 &&
                       b.read2() === 6;
                   }
                   return ok"#,
                "true",
            ),
            (
                r#"let ok = true;
                   class A {
                     x = 1;
                     #p = 2;
                     get #g() { return this.#p }
                     get pub() { return this.#g }
                     set pub(v) { this.#p = v }
                   }
                   class B extends A {
                     y = 3;
                     get pub2() { return this.pub + this.y }
                     set pub2(v) { this.x = v }
                   }
                   for (let i = 0; i < 12; i++) {
                     const b = new B();
                     ok = ok && b.x === 1 && b.y === 3 && b.pub === 2 && b.pub2 === 5;
                     b.pub = 7;
                     ok = ok && b.pub === 7;
                     b.pub2 = 9;
                     ok = ok && b.x === 9;
                   }
                   return ok"#,
                "true",
            ),
        ]);
        let classes: Vec<String> = (0..20)
            .map(|i| {
                let methods: Vec<String> =
                    (0..i).map(|j| format!("m{j}() {{ return {j} }}")).collect();
                format!("class C{i} {{ v = {i}; {} }}", methods.join(" "))
            })
            .collect();
        let checks: Vec<String> = (0..20)
            .map(|i| format!("ok = ok && new C{i}().v === {i};"))
            .collect();
        let source = format!(
            "let ok = true; {} for (let i = 0; i < 12; i++) {{ {} }} return ok",
            classes.join(" "),
            checks.join(" ")
        );
        check(&[(&source, "true")]);
    }

    #[test]
    fn an_arrow_calls_the_parent_again_before_it_fails() {
        check(&[
            (
                "let calls = 0; class A { constructor() { calls++ } } \
                 class B extends A { constructor() { super(); this.again = () => super() } } \
                 const b = new B(); return [attempt(b.again), calls].join()",
                "ReferenceError,2",
            ),
            (
                "let calls = 0; class A { constructor() { calls++ } } \
                 class B extends A { constructor() { const init = () => super(); init(); init() } } \
                 return [attempt(() => new B()), calls].join()",
                "ReferenceError,2",
            ),
        ]);
    }

    #[test]
    fn an_arrow_initializes_this_after_the_constructor_has_failed() {
        check(&[
            (
                "let init, read; const made = { name: 'made' }; \
                 class A { constructor() { return made } } \
                 class B extends A { constructor() { init = () => super(); read = () => this } } \
                 const seen = [attempt(() => new B()), attempt(read), init() === made, \
                    attempt(init), read() === made]; return seen.join()",
                "ReferenceError,ReferenceError,true,ReferenceError,true",
            ),
            (
                "let init; class A { constructor(...a) { this.a = a.join('+'); this.t = new.target } } \
                 class B extends A { field = 7; \
                    constructor() { init = (...a) => (() => super(...a))() } } \
                 class C extends B {} attempt(() => new C()); const c = init(1, 2); \
                 return [c.a, c.field, c.t === C, c instanceof C].join()",
                "1+2,7,true,true",
            ),
        ]);
    }

    #[test]
    fn an_arrow_belongs_to_one_call_of_its_constructor() {
        check(&[
            (
                "const inits = []; class A { constructor(n) { this.n = n } } \
                 class B extends A { constructor(n) { inits.push(() => super(n)); \
                    if (n) attempt(() => new B(n - 1)); else inits[0]() } } \
                 const b = new B(1); return [b.n, attempt(inits[0]), inits[1]().n].join()",
                "1,ReferenceError,0",
            ),
            (
                "let init, calls = 0; class A { constructor() { calls++ } } \
                 class B extends A { constructor() { init = () => super() } } \
                 attempt(() => new B()); B.prototype.constructor = A; \
                 return [attempt(init), calls].join()",
                "ReferenceError,0",
            ),
        ]);
    }

    #[test]
    fn init_fields_direct_resume_and_depth_fallback() {
        check(&[(
            r#"class Base {
                 a = 10;
                 #b = this.a + 5;
                 get sum() { return this.a + this.#b; }
               }
               class Sub extends Base {
                 c = this.sum + 1;
                 #d = this.c * 2;
                 total() { return this.c + this.#d; }
               }
               class Boom {
                 x = new Boom();
               }
               const s = new Sub();
               return [s.sum, s.total(), attempt(() => new Boom())].join('|')"#,
            "25|78|RangeError",
        )]);
    }

    #[test]
    fn field_init_target_cache_survives_gc_reuse_eviction_clone_and_collisions() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var Base = class {
                     #p = 10;
                     pub = 20;
                     get val() { return this.#p; }
                     set val(x) { this.#p = x; }
                 };
                 var Sub = class extends Base {
                     #q = 3;
                     extra = 4;
                     sum() { return this.val + this.pub + this.#q + this.extra; }
                 }; 0",
            )
            .expect("setup");
        for _ in 0..10 {
            assert_eq!(engine.eval_script("new Sub().sum()").expect("sub"), "37");
        }
        let sub_id = {
            let vm = &mut engine.realm_mut().vm;
            let atom = vm.atoms.intern("Sub");
            vm.global_binding(atom)
                .expect("Sub")
                .value
                .as_object()
                .expect("Sub object")
        };
        if !cfg!(feature = "gc_zeal") {
            assert!(
                super::super::instance_of::cached_field_init_target(&engine.realm().vm, sub_id)
                    .is_some()
            );
        }
        let mut cloned = engine.realm().vm.clone();
        assert!(super::super::instance_of::cached_field_init_target(&cloned, sub_id).is_none());
        let cloned_val = cloned
            .eval_source("new Sub().sum()", &mut crate::DefaultHost)
            .expect("cloned");
        assert_eq!(cloned_val.as_i32(), Some(37));

        engine.realm_mut().vm.chunks.note_eviction();
        assert!(
            super::super::instance_of::cached_field_init_target(&engine.realm().vm, sub_id)
                .is_none()
        );
        assert_eq!(
            engine
                .eval_script("new Sub().sum()")
                .expect("after eviction"),
            "37"
        );

        assert_eq!(
            engine
                .eval_script(
                    "globalThis.Temp = class { #v = 111; get v() { return this.#v; } };
                      new Temp().v"
                )
                .expect("temp"),
            "111"
        );
        let temp_id = {
            let vm = &mut engine.realm_mut().vm;
            let atom = vm.atoms.intern("Temp");
            vm.global_binding(atom)
                .expect("Temp")
                .value
                .as_object()
                .expect("Temp object")
        };
        engine
            .eval_script("globalThis.Temp = null; 0")
            .expect("drop");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert!(
            super::super::instance_of::cached_field_init_target(&engine.realm().vm, temp_id)
                .is_none()
        );
        assert_eq!(
            engine
                .eval_script(
                    "(() => {
                          const make = (v) => class {
                              #p = v;
                              pub = v + 1;
                              get val() { return this.#p; }
                              set val(x) { this.#p = x; }
                          };
                          let sum = 0;
                          for (let i = 0; i < 40; i++) {
                              const C = make(i);
                              const o = new C();
                              sum += o.val + o.pub;
                          }
                          return sum;
                      })()"
                )
                .expect("gc reuse"),
            "1600"
        );

        check(&[(
            r#"const classes = [];
                for (let i = 0; i < 80; i++) {
                  const C = i % 2 === 0
                    ? class {
                        #v = i;
                        tag = i * 3;
                        get val() { return this.#v; }
                        set val(x) { this.#v = x; }
                      }
                    : class {
                        #v = i + 100;
                        tag = i * 2;
                        read() { return this.#v; }
                      };
                  classes.push(C);
                }
                let ok = true;
                for (let r = 0; r < 12; r++) {
                  for (let i = 0; i < 80; i++) {
                    const o = new classes[i]();
                    if (i % 2 === 0) {
                      ok = ok && o.val === i && o.tag === i * 3;
                    } else {
                      ok = ok && o.read() === i + 100 && o.tag === i * 2;
                    }
                  }
                }
                return ok"#,
            "true",
        )]);
    }
}
