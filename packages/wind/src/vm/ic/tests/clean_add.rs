// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn eval(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn global_object(vm: &mut Vm, name: &str) -> ObjectId {
    global_value(vm, name).as_object().expect(name)
}

const MECHANISM_TEMPLATE: &str = r#"(() => {
  let log = 0;
  const p = @INIT@;
  function wMono(o, v) { o.t = v; }
  function wPic(o, v) { o.t = v; }
  function wOver(o, v) { o.t = v; }
  function wStrict(o, v) { "use strict"; o.t = v; }
  const makeOver = (proto) => {
    const o = Object.create(proto);
    for (let i = 0; i < 9; i++) o["k" + i] = i;
    return o;
  };
  for (let i = 0; i < 4; i++) {
    wMono(Object.create(p), i);
    wPic(Object.create(p), i);
    wPic({ a: 1 }, i);
    wOver(makeOver(p), i);
    wStrict(Object.create(p), i);
  }
  @MUTATION@
  const o1 = Object.create(p);
  const o2 = Object.create(p);
  const o3 = makeOver(p);
  wMono(o1, 1);
  wPic(o2, 2);
  wOver(o3, 3);
  @STRICT@
  return @RESULT@;
})()"#;

fn mechanism_source(init: &str, mutation: &str, setter: bool) -> String {
    let strict = if setter {
        ""
    } else {
        r#"let strict; try { wStrict(Object.create(p), 4); strict = "ok"; } catch (e) { strict = e.name; }"#
    };
    let result = if setter {
        r#"[log, Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"), Object.hasOwn(o3, "t")].join()"#
    } else {
        r#"[Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"), Object.hasOwn(o3, "t"), o1.t, o2.t, o3.t, strict].join()"#
    };
    MECHANISM_TEMPLATE
        .replace("@INIT@", init)
        .replace("@MUTATION@", mutation)
        .replace("@STRICT@", strict)
        .replace("@RESULT@", result)
}

const T4_TEMPLATE: &str = r#"(() => {
  let log = 0;
  @INIT@
  function wMono(o, v) { o.t = v; }
  function wPic(o, v) { o.t = v; }
  function wOver(o, v) { o.t = v; }
  function wStrict(o, v) { "use strict"; o.t = v; }
  const makeOver = (proto) => {
    const o = Object.create(proto);
    for (let i = 0; i < 9; i++) o["k" + i] = i;
    return o;
  };
  for (let i = 0; i < 4; i++) {
    wMono(Object.create(p), i);
    wPic(Object.create(p), i);
    wPic({ a: 1 }, i);
    wOver(makeOver(p), i);
    @WARM_STRICT@
  }
  const o1 = Object.create(p), o2 = Object.create(p), o3 = makeOver(p);
  @MUTATION@
  wMono(o1, 1);
  wPic(o2, 2);
  wOver(o3, 3);
  @STRICT@
  return @RESULT@;
})()"#;

fn t4_source(init: &str, mutation: &str, warm_strict: &str, strict: &str, result: &str) -> String {
    T4_TEMPLATE
        .replace("@INIT@", init)
        .replace("@MUTATION@", mutation)
        .replace("@WARM_STRICT@", warm_strict)
        .replace("@STRICT@", strict)
        .replace("@RESULT@", result)
}

const LITERALS_SCRIPT: &str = r#"(() => {
  let log = 0;
  const p = {};
  function wMono(o, v) { o.t = v; }
  function wPic(o, v) { o.t = v; }
  function wOver(o, v) { o.t = v; }
  const makeOver = (proto) => {
    const o = Object.create(proto);
    for (let i = 0; i < 9; i++) o["k" + i] = i;
    return o;
  };
  for (let i = 0; i < 4; i++) {
    wMono(Object.create(p), i);
    wPic(Object.create(p), i);
    wPic({ a: 1 }, i);
    wOver(makeOver(p), i);
  }
  const proto = { set t(v) { log += v; } };
  const l1 = { __proto__: proto };
  const l2 = { __proto__: proto };
  const l3 = {
    __proto__: proto, k0: 0, k1: 1, k2: 2, k3: 3, k4: 4,
    k5: 5, k6: 6, k7: 7, k8: 8,
  };
  wMono(l1, 1);
  wPic(l2, 2);
  wOver(l3, 3);
  return [log, Object.hasOwn(l1, "t"), Object.hasOwn(l2, "t"), Object.hasOwn(l3, "t")].join();
})()"#;

const CLASSES_SCRIPT: &str = r#"(() => {
  let log = 0;
  class Clean {}
  class WithSetter { set t(v) { log += v; } }
  class WithGetter { get t() { return 7; } }
  class WithComputedSetter { set ["t"](v) { log += v; } }
  class SubOfSetter extends WithSetter {}
  function wMono(o, v) { o.t = v; }
  function wPic(o, v) { o.t = v; }
  function wOver(o, v) { o.t = v; }
  const makeOver = (proto) => {
    const o = Object.create(proto);
    for (let i = 0; i < 9; i++) o["k" + i] = i;
    return o;
  };
  for (let i = 0; i < 4; i++) {
    wMono(Object.create(Clean.prototype), i);
    wPic(Object.create(Clean.prototype), i);
    wPic({ a: 1 }, i);
    wOver(makeOver(Clean.prototype), i);
  }
  const s1 = new WithSetter();
  wMono(s1, 1);
  const g1 = new WithGetter();
  wPic(g1, 2);
  const c1 = new WithComputedSetter();
  wMono(c1, 3);
  const sub = new SubOfSetter();
  wPic(sub, 4);
  const os = makeOver(WithSetter.prototype);
  wOver(os, 5);
  const og = makeOver(WithGetter.prototype);
  wOver(og, 6);
  return [
    log, Object.hasOwn(s1, "t"), Object.hasOwn(g1, "t"), Object.hasOwn(c1, "t"),
    Object.hasOwn(sub, "t"), Object.hasOwn(os, "t"), Object.hasOwn(og, "t"), g1.t, og.t,
  ].join();
})()"#;

const CLEAN_PROTO_SCRIPT: &str = r#"(() => {
  let log = 0;
  class Clean {}
  function wMono(o, v) { o.t = v; }
  function wPic(o, v) { o.t = v; }
  function wOver(o, v) { o.t = v; }
  function wStrict(o, v) { "use strict"; o.t = v; }
  const makeOver = (proto) => {
    const o = Object.create(proto);
    for (let i = 0; i < 9; i++) o["k" + i] = i;
    return o;
  };
  for (let i = 0; i < 4; i++) {
    wMono(new Clean(), i);
    wPic(new Clean(), i);
    wPic({ a: 1 }, i);
    wOver(makeOver(Clean.prototype), i);
    wStrict(new Clean(), i);
  }
  Object.defineProperty(Clean.prototype, "t", {
    set(v) { log += v; },
    configurable: true,
  });
  const o1 = new Clean(), o2 = new Clean(), o3 = makeOver(Clean.prototype);
  wMono(o1, 1);
  wPic(o2, 2);
  wOver(o3, 3);
  return [log, Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"), Object.hasOwn(o3, "t")].join();
})()"#;

const DUNDER_SCRIPT: &str = r#"(() => {
  function setPMono(o, v) { o.__proto__ = v; }
  function setPPic(o, v) { o.__proto__ = v; }
  function add(o, v) { o.t = v; }
  for (let i = 0; i < 4; i++) {
    setPMono(Object.create(null), { tag: i });
    setPPic(Object.create(null), { tag: i });
    setPPic(Object.assign(Object.create(null), { a: 1 }), { tag: i });
    add({}, i);
  }
  const target = { tag: 42 };
  const o1 = {}, o2 = {};
  setPMono(o1, target);
  setPPic(o2, target);
  return [
    Object.getPrototypeOf(o1) === target,
    Object.getPrototypeOf(o2) === target,
    Object.hasOwn(o1, "__proto__"),
    Object.hasOwn(o2, "__proto__"),
    o1.tag,
    o2.tag,
  ].join();
})()"#;

const WARM_PROTO_TEMPLATE: &str = r#"function wMono@S@(o, v) { o.t = v; }
function wPic@S@(o, v) { o.t = v; }
function wOver@S@(o, v) { o.t = v; }
function makeOver@S@(proto) {
  const o = Object.create(proto);
  for (let i = 0; i < 9; i++) o["k" + i] = i;
  return o;
}
for (let i = 0; i < 4; i++) {
  wMono@S@(Object.create(@P@), i);
  wPic@S@(Object.create(@P@), i);
  wPic@S@(Object.assign(Object.create(@P@), { a: 1 }), i);
  wOver@S@(makeOver@S@(@P@), i);
}"#;

fn warm_proto_sites(engine: &mut Engine, proto: &str, suffix: &str) {
    let source = WARM_PROTO_TEMPLATE
        .replace("@S@", suffix)
        .replace("@P@", proto);
    eval(engine, &source);
}

fn dict_proto(engine: &mut Engine, name: &str) -> ObjectId {
    let source = format!(
        "var {name} = {{}}; for (let i = 0; i < 20; i++) {name}[\"p\" + i] = i; \
         delete {name}.p0;"
    );
    eval(engine, &source);
    let id = global_object(&mut engine.realm_mut().vm, name);
    assert_eq!(engine.realm().vm.heap.shape_of(id), ShapeId::DICT, "{name}");
    id
}

const TEST9_SETUP: &str = r#"var log = 0;
var p = {};
class D {
  constructor(v) { this.a = v; }
  get g() { return 1; }
}
function wMono(o, v) { o.t = v; }
function wPic(o, v) { o.t = v; }
function wOver(o, v) { o.t = v; }
function makeOverflow(proto) {
  const o = Object.create(proto);
  for (let i = 0; i < 9; i++) o["k" + i] = i;
  return o;
}
function warmP() {
  for (let i = 0; i < 4; i++) {
    wMono(Object.create(p), i);
    wPic(Object.create(p), i);
    wPic({ a: 1 }, i);
    wOver(makeOverflow(p), i);
  }
}
warmP();
for (let i = 0; i < 4; i++) new D(i);
var dp = D.prototype;"#;

#[test]
fn clean_add_cache_populates_and_clears_on_object_prototype_mutations() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"function addMono(o, v) { o.x = v; o.y = v; }
        function addPic(o, v) { o.x = v; }
        for (let i = 0; i < 4; i++) {
          addMono({}, i);
          addPic({}, i);
          addPic({ a: 1 }, i);
        }"#,
    );
    let op = engine
        .realm()
        .vm
        .intrinsics
        .object_proto
        .expect("object proto");
    if !cfg!(feature = "gc_zeal") {
        assert!(engine.realm().vm.heap.shapes.is_clean_add_proto(op.raw()));
    }
    eval(
        &mut engine,
        r#"var calls = 0;
        Object.defineProperty(Object.prototype, "x", {
          set(v) { calls += v; },
          configurable: true,
        });"#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(!engine.realm().vm.heap.shapes.is_clean_add_proto(op.raw()));
    }
    let first = eval(
        &mut engine,
        r#"var o1 = {}, o2 = {};
        addMono(o1, 10);
        addPic(o2, 20);
        [calls, Object.hasOwn(o1, "x"), Object.hasOwn(o2, "x"), Object.hasOwn(o1, "y")].join();"#,
    );
    assert_eq!(first, "30,false,false,true");
    let second = eval(
        &mut engine,
        r#"Object.defineProperty(Object.prototype, "y", {
          value: 99,
          writable: false,
          configurable: true,
        });
        var o3 = {};
        addMono(o3, 30);
        let strict;
        try { ((o) => { "use strict"; o.y = 30; })({}); strict = "ok"; }
        catch (e) { strict = e.name; }
        [Object.hasOwn(o3, "y"), o3.y, strict].join();"#,
    );
    assert_eq!(second, "false,99,TypeError");
    eval(
        &mut engine,
        r#"delete Object.prototype.x; delete Object.prototype.y; addMono({}, 1);
        var tmp = {}; tmp.q = 1;"#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(engine.realm().vm.heap.shapes.is_clean_add_proto(op.raw()));
    }
}

#[test]
fn clean_add_cache_invalidates_across_all_property_install_paths() {
    let mut engine = Engine::new().expect("engine");
    let cases = [
        (
            "{}",
            r#"Object.defineProperty(p, "t", { set(v) { log += v; }, configurable: true });"#,
            true,
            "6,false,false,false",
        ),
        (
            "{}",
            r#"Object.defineProperty(p, "t", { value: 7, writable: false, configurable: true });"#,
            false,
            "false,false,false,7,7,7,TypeError",
        ),
        (
            "{}",
            r#"Object.defineProperty(p, "t", { get() { return 5; }, configurable: true });"#,
            false,
            "false,false,false,5,5,5,TypeError",
        ),
        (
            "{}",
            r#"Object.defineProperties(p, {
              u: { value: 1, writable: true },
              t: { value: 8, writable: false },
            });"#,
            false,
            "false,false,false,8,8,8,TypeError",
        ),
        (
            "{}",
            r#"Object.defineProperties(p, { t: { get() { return 6; } } });"#,
            false,
            "false,false,false,6,6,6,TypeError",
        ),
        (
            "{}",
            r#"Reflect.defineProperty(p, "t", { set(v) { log += v; }, configurable: true });"#,
            true,
            "6,false,false,false",
        ),
        (
            "{}",
            r#"p.__defineSetter__("t", function (v) { log += v; });"#,
            true,
            "6,false,false,false",
        ),
        (
            "{}",
            r#"p.__defineGetter__("t", function () { return 4; });"#,
            false,
            "false,false,false,4,4,4,TypeError",
        ),
        (
            "{ t: 1 }",
            r#"Object.defineProperty(p, "t", { writable: false });"#,
            false,
            "false,false,false,1,1,1,TypeError",
        ),
        (
            "{ t: 2 }",
            "Object.freeze(p);",
            false,
            "false,false,false,2,2,2,TypeError",
        ),
    ];
    for (init, mutation, setter, expected) in cases {
        let source = mechanism_source(init, mutation, setter);
        assert_eq!(eval(&mut engine, &source), expected, "{mutation}");
    }
}

#[test]
fn clean_add_cache_invalidates_on_proto_relink_literals_classes_and_ancestors() {
    let mut engine = Engine::new().expect("engine");
    let strict = r#"let strict;
        try { wStrict(Object.create(p), 4); strict = "ok"; }
        catch (e) { strict = e.name; }"#;
    let log_result = r#"[log, Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"),
        Object.hasOwn(o3, "t")].join()"#;
    let cases = [
        (
            "const p = {};",
            "Object.setPrototypeOf(p, { set t(v) { log += v; } });",
            "",
            "",
            log_result,
            "6,false,false,false",
        ),
        (
            "const p = {};",
            "Reflect.setPrototypeOf(p, Object.freeze({ t: 9 }));",
            "wStrict(Object.create(p), i);",
            strict,
            r#"[Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"), Object.hasOwn(o3, "t"),
                o1.t, o2.t, o3.t, strict].join()"#,
            "false,false,false,9,9,9,TypeError",
        ),
        (
            "const p = {};",
            "p.__proto__ = { set t(v) { log += v; } };",
            "",
            "",
            log_result,
            "6,false,false,false",
        ),
        (
            "const p = {};",
            r#"Object.setPrototypeOf(p, new Proxy({}, {
              set(tgt, k, v) { log += v; return true; }
            }));"#,
            "",
            "",
            log_result,
            "6,false,false,false",
        ),
        (
            "const base = {}; const p = { __proto__: base };",
            r#"Object.defineProperty(base, "t", {
              set(v) { log += v; },
              configurable: true,
            });"#,
            "",
            "",
            log_result,
            "6,false,false,false",
        ),
    ];
    for (init, mutation, warm_strict, strict_check, result, expected) in cases {
        let source = t4_source(init, mutation, warm_strict, strict_check, result);
        assert_eq!(eval(&mut engine, &source), expected, "{mutation}");
    }
    assert_eq!(eval(&mut engine, LITERALS_SCRIPT), "6,false,false,false");
    assert_eq!(
        eval(&mut engine, CLASSES_SCRIPT),
        "13,false,false,false,false,false,false,7,7"
    );
    assert_eq!(eval(&mut engine, CLEAN_PROTO_SCRIPT), "6,false,false,false");
}

#[test]
fn clean_add_cache_handles_dunder_proto_after_null_proto_warming() {
    assert_eq!(
        crate::eval_fresh(DUNDER_SCRIPT).expect("dunder"),
        "true,true,false,false,42,42"
    );
}

#[test]
fn clean_add_cache_invalidates_dictionary_prototype_and_elements() {
    let mut engine = Engine::new().expect("engine");
    let dp_id = dict_proto(&mut engine, "dp");
    warm_proto_sites(&mut engine, "dp", "Dp");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(dp_id.raw())
        );
    }
    eval(
        &mut engine,
        r#"var logDp = 0;
        Object.defineProperty(dp, "t", {
          set(v) { logDp += v; },
          configurable: true,
        });"#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(
            !engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(dp_id.raw())
        );
    }
    let got = eval(
        &mut engine,
        r#"(() => {
          const o1 = Object.create(dp), o2 = Object.create(dp), o3 = makeOverDp(dp);
          wMonoDp(o1, 1);
          wPicDp(o2, 2);
          wOverDp(o3, 3);
          return [logDp, Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"),
            Object.hasOwn(o3, "t")].join();
        })()"#,
    );
    assert_eq!(got, "6,false,false,false");

    let dp2_id = dict_proto(&mut engine, "dp2");
    warm_proto_sites(&mut engine, "dp2", "Dp2");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(dp2_id.raw())
        );
    }
    eval(
        &mut engine,
        r#"Object.defineProperty(dp2, "t", { value: 3, writable: false });"#,
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(
            !engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(dp2_id.raw())
        );
    }
    let got = eval(
        &mut engine,
        r#"(() => {
          const o1 = Object.create(dp2), o2 = Object.create(dp2), o3 = makeOverDp2(dp2);
          wMonoDp2(o1, 1);
          wPicDp2(o2, 2);
          wOverDp2(o3, 3);
          return [Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"), Object.hasOwn(o3, "t"),
            o1.t, o2.t, o3.t].join();
        })()"#,
    );
    assert_eq!(got, "false,false,false,3,3,3");

    let dp3_id = dict_proto(&mut engine, "dp3");
    warm_proto_sites(&mut engine, "dp3", "Dp3");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(dp3_id.raw())
        );
    }
    eval(&mut engine, "Object.freeze(dp3);");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            !engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(dp3_id.raw())
        );
    }
    let got = eval(
        &mut engine,
        r#"(() => {
          const o1 = Object.create(dp3), o2 = Object.create(dp3), o3 = makeOverDp3(dp3);
          wMonoDp3(o1, 1);
          wPicDp3(o2, 2);
          wOverDp3(o3, 3);
          return [Object.hasOwn(o1, "t"), Object.hasOwn(o2, "t"), Object.hasOwn(o3, "t"),
            o1.t, o2.t, o3.t].join();
        })()"#,
    );
    assert_eq!(got, "true,true,true,1,2,3");

    eval(&mut engine, "var ep = {};");
    let ep_id = global_object(&mut engine.realm_mut().vm, "ep");
    warm_proto_sites(&mut engine, "ep", "Ep");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(ep_id.raw())
        );
    }
    eval(&mut engine, "ep[0] = 1;");
    eval(&mut engine, "wMonoEp(Object.create(ep), 1);");
    if !cfg!(feature = "gc_zeal") {
        assert!(
            !engine
                .realm()
                .vm
                .heap
                .shapes
                .is_clean_add_proto(ep_id.raw())
        );
    }
}

#[test]
fn clean_add_cache_clears_on_gc_before_object_id_reuse() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"var p = {};
        function wMono(o, v) { o.x = v; }
        function wPic(o, v) { o.x = v; }
        for (let i = 0; i < 4; i++) {
          wMono(Object.create(p), i);
          wPic(Object.create(p), i);
          wPic({ a: 1 }, i);
        }"#,
    );
    let p_id = global_object(&mut engine.realm_mut().vm, "p");
    let p_raw = p_id.raw();
    if !cfg!(feature = "gc_zeal") {
        assert!(engine.realm().vm.heap.shapes.is_clean_add_proto(p_raw));
    }
    eval(&mut engine, "p = null;");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(!engine.realm().vm.heap.shapes.is_clean_add_proto(p_raw));
    let got = eval(
        &mut engine,
        r#"(() => {
          var log = 0;
          let own = 0;
          for (let i = 0; i < 24; i++) {
            const d = { set x(v) { log++; } };
            const a = Object.create(d), b = Object.create(d);
            wMono(a, 1);
            wPic(b, 2);
            own += Object.hasOwn(a, "x") + Object.hasOwn(b, "x");
          }
          return [log, own].join();
        })()"#,
    );
    assert_eq!(got, "48,0");
}

#[test]
fn dirty_prototype_caches_negative_entry_without_rechecking_clean() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        r#"class M {
          constructor(v) { this.a = v; this.b = v; this.c = v; }
          get g() { return 1; }
        }
        for (let i = 0; i < 6; i++) new M(i);
        var mp = M.prototype;"#,
    );
    let mp_id = global_object(&mut engine.realm_mut().vm, "mp");
    if !cfg!(feature = "gc_zeal") {
        let shapes = &engine.realm().vm.heap.shapes;
        assert!(!shapes.is_clean_add_proto(mp_id.raw()));
        assert!(shapes.is_known_add_proto(mp_id.raw()));
    }
}

#[test]
fn clean_add_cache_clears_on_saturated_epoch_reset() {
    let mut engine = Engine::new().expect("engine");
    eval(&mut engine, TEST9_SETUP);
    let (p_id, dp_id) = {
        let vm = &mut engine.realm_mut().vm;
        (global_object(vm, "p"), global_object(vm, "dp"))
    };
    let (p_raw, dp_raw) = (p_id.raw(), dp_id.raw());
    if !cfg!(feature = "gc_zeal") {
        let shapes = &engine.realm().vm.heap.shapes;
        assert!(shapes.is_clean_add_proto(p_raw));
        assert!(shapes.is_known_add_proto(dp_raw));
        assert!(!shapes.is_clean_add_proto(dp_raw));
    }
    {
        let shapes = &mut engine.realm_mut().vm.heap.shapes;
        shapes.set_proto_epoch_for_test(p_id, u32::MAX);
        shapes.set_global_proto_epoch_u32_for_test(u32::MAX);
        shapes.set_proto_write_epoch_for_test(u32::MAX);
        shapes.set_own_accessor_epoch_for_test(u32::MAX);
        shapes.set_gc_object_epoch_for_test(u32::MAX);
    }
    let _ = engine.realm_mut().vm.fresh_global_proto_epoch_u32();
    {
        let shapes = &engine.realm().vm.heap.shapes;
        assert!(!shapes.is_clean_add_proto(p_raw));
        assert!(!shapes.is_known_add_proto(p_raw));
        assert!(!shapes.is_known_add_proto(dp_raw));
        assert!(shapes.global_proto_epoch_u32() < 100);
    }
    eval(&mut engine, "warmP();");
    if !cfg!(feature = "gc_zeal") {
        assert!(engine.realm().vm.heap.shapes.is_clean_add_proto(p_raw));
    }
    {
        let shapes = &mut engine.realm_mut().vm.heap.shapes;
        shapes.set_proto_epoch_for_test(p_id, u32::MAX);
        shapes.set_global_proto_epoch_u32_for_test(u32::MAX);
        shapes.set_proto_write_epoch_for_test(u32::MAX);
        shapes.set_own_accessor_epoch_for_test(u32::MAX);
        shapes.set_gc_object_epoch_for_test(u32::MAX);
    }
    eval(
        &mut engine,
        r#"Object.defineProperty(p, "t", {
          set(v) { log += v; },
          configurable: true,
        });"#,
    );
    let _ = engine.realm_mut().vm.fresh_global_proto_epoch_u32();
    let got = eval(
        &mut engine,
        r#"(() => {
          const a = Object.create(p), b = Object.create(p), c = makeOverflow(p);
          wMono(a, 1);
          wPic(b, 2);
          wOver(c, 3);
          return [log, Object.hasOwn(a, "t"), Object.hasOwn(b, "t"),
            Object.hasOwn(c, "t")].join();
        })()"#,
    );
    assert_eq!(got, "6,false,false,false");
}
