
#[test]
fn anonymous_classes_close_captured_locals() {
    check(
        "function make(x) { const C = class { m() { return x; } }; return C; }
         [new (make(42))().m(), (() => { const kept = [];
         for (let i = 0; i < 4; i++) kept.push(make(i * 10));
         return kept.map((C) => new C().m()).join(','); })()].join('|')",
        "42|0,10,20,30",
    );
}
