    let uncaught = engine
        .expect_err("fuel exhaustion must be uncatchable");
    assert_eq!(uncaught.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(uncaught.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);

#[test]
fn super_use_runs_after_super_call_in_a_loop() {
    check(
        r#"class A { get x() { return 7 } }
           class B extends A { constructor() {
               for (let i = 0; i < 2; i++) { if (i) this.v = super.x; else super(); }
           } }
           class C extends A { constructor() {
               const seen = [];
               for (let i = 0; i < 3; i++) {
                   if (i === 1) { seen.push(super.x); break; }
                   super();
               }
               this.seen = seen.join();
           } }
           return new B().v === 7 && new C().seen === '7'"#,
    );
}

#[test]
fn super_use_before_super_call_throws_before_key() {
    check(
        r#"const out = [];
           const attempt = (f) => { try { f(); return 'none' } catch (e) { return e.name } };
           class A { get x() { return 1 } set x(v) {} }
           let k = 0;
           const key = () => { k++; return 'x' };
           class B extends A { constructor() {
               out.push(attempt(() => super.x));
               const msgOf = (f) => {
                   try { f(); return 'none' } catch (e) { return e.message }
               };
               out.push(msgOf(() => super.x));
               out.push(attempt(() => super[key()]));
               out.push(attempt(() => super.x = 1));
               out.push(attempt(() => super.x++));
               out.push(attempt(() => delete super.x));
               const early = () => super.x;
               out.push(attempt(early));
               super();
               out.push(early());
           } }
           new B();
           const msg = 'Must call super constructor in derived class before accessing ' +
               "'this' or returning from derived constructor";
           return out[0] === 'ReferenceError' && out[1] === msg
               && out.slice(2, 7).every((name) => name === 'ReferenceError')
               && out[7] === 1 && k === 0"#,
    );
}
