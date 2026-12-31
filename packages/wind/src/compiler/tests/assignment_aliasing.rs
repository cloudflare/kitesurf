// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Assignment destination aliasing regressions.

use alloc::{format, vec};
use alloc::vec::Vec;

use super::compile_source;
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op,
};
use crate::compiler::instruction_words;
use crate::value::{ChunkId, Value};

fn bodies(chunks: &ChunkArena) -> Vec<&ChunkBody> {
    let mut out = Vec::new();
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
            out.push(body);
        }
    }
    out
}

fn body_named<'a>(
    chunks: &'a ChunkArena,
    atoms: &crate::atom::AtomTable,
    name: &str,
) -> &'a ChunkBody {
    bodies(chunks)
        .into_iter()
        .find(|body| atoms.resolve(body.name) == Some(name))
        .unwrap_or_else(|| panic!("chunk named {name} not found"))
}

fn count_op(body: &ChunkBody, op: Opcode) -> usize {
    let mut count = 0usize;
    let mut pc = 0usize;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == op {
            count += 1;
        }
        pc += instruction_words(word);
    }
    count
}

#[test]
fn assignment_to_local_preserves_old_value() {
    let cases = [
        ("let e=1; const f=()=>null; e = f() || e; return e", "1"),
        ("let e=1; const f=()=>null; e = f() ?? e; return e", "1"),
        ("let e=3,a=0; e = a+0 || e; return e", "3"),
        ("let e=3,a=1,b=2; e = a<b && e; return e", "3"),
        (
            "let e={a:1}; e = {b:2, ...e, c:e.a}; return JSON.stringify(e)",
            "{\"b\":2,\"a\":1,\"c\":1}",
        ),
        (
            "let e={k:1}; e = {k:e.k+1, p:e.k, get z(){return 1}, [e.k]:9}; return JSON.stringify([e.k,e.p,e.z,e[1]])",
            "[2,1,1,9]",
        ),
        (
            "let e={k:{j:null}}; e = e.k?.j?.x ?? e; return JSON.stringify(e)",
            "{\"k\":{\"j\":null}}",
        ),
        (
            "let e=3; const o={get p(){return e}}; e = o?.p; return e",
            "3",
        ),
        ("let e=5; let q; q = e = (()=>null)() || e; return q", "5"),
        ("let e=5; e ||= e; e &&= null || e; return e", "5"),
        (
            "let e=1; const b=()=>{throw 0},n=()=>null; try{ e = n() || b() }catch{} return e",
            "1",
        ),
        (
            "let e=1; const b=()=>{throw 0}; try{ e = {a:b()} }catch{} return e",
            "1",
        ),
        (
            "let e=1; const b=()=>{throw 0}; try{ e = class { static x = b() } }catch{} return e",
            "1",
        ),
        (
            "let e=1; const b=()=>{throw 0}; try{ e = [b()] }catch{} return e",
            "1",
        ),
        (
            "let e=5; e = await0(); function await0(){return null||e} return e",
            "5",
        ),
        ("let s=\"x\"; s = false ? 1 : null || s; return s", "x"),
        ("let x=1,y=2; x = (null || x) || y; return x", "1"),
        ("let x=1,y=2; x = null || (y && x); return x", "1"),
        ("let x=4,y=2; x = (y ? null : x) ?? x; return x", "4"),
        ("let x=4,y=0; x = y ? 1 : (y || x); return x", "4"),
        ("let x=4,y=0; x = y || 7; return x", "7"),
        ("let x=4,y=3; x = x && y; return x", "3"),
        (
            "let x=4; const b=()=>{throw 0}; try{ x = b() || 7 }catch{} return x",
            "4",
        ),
        (
            "let x=4; const b=()=>{throw 0}; try{ x = x ? b() : 7 }catch{} return x",
            "4",
        ),
        (
            "let x=4; try{ x = null || y; let y = 1 }catch(e){ return x+e.name }",
            "4ReferenceError",
        ),
        (
            "const g=function*(){ let e=2; e = (yield 1) || e; return e }; const it=g(); it.next(); return it.next(null).value",
            "2",
        ),
        (
            "class R{closest(){return null} matches(){return false}} const r=n=>{let e=n; e=e.closest(\"b\")||e; if(!e.matches(\"q\")) return \"ok\"; return \"no\"}; return r(new R)",
            "ok",
        ),
    ];
    check_both_compilers(&cases);
}

#[test]
fn left_operand_is_read_before_the_right_side_changes_it() {
    let cases = [
        ("let e=5; return e + (e=2)", "7"),
        ("let e=5; return e < (e=9)", "true"),
        ("let e=5; return e + e++ + e", "16"),
        ("let e=5; return e * ++e", "30"),
        ("let e=5; return e - 1 * --e", "1"),
        ("let e=5,a=[7,8]; return e + a[e=1]", "13"),
        ("let e=5,a=[7,8]; return e + a[e>>=2]", "13"),
        ("let e=5,a=[7,8]; return e + a[e >= 2 ? 1 : 0]", "13"),
        ("let e=5; return e + (() => { return e=1 })()", "6"),
        ("let e=5; return e + `${e=2}`", "52"),
        ("let e=5; return e + [e=2]", "52"),
        (
            "let e=5; class K { constructor(){ e=1 } valueOf(){ return 3 } } return e + new K",
            "8",
        ),
        ("let e=5; if (e === (e=6)) return 'eq'; return 'ne'", "ne"),
        ("let e=5; e -= e = 3; return e", "2"),
        ("let e='a'; e += e += 'b'; return e", "aab"),
        ("let e=5; e += (e=2, 1); return e", "6"),
        (
            "let e=5,y=1; const f=()=>e=9; e += y && f(); return e",
            "14",
        ),
        (
            "let e=5,y=1; const f=()=>e=9; e += y ? f() : 1; return e",
            "14",
        ),
        ("let e=5,y=1; e += y >= 1; return e", "6"),
        (
            "let e=5; const s=()=>{e=100;return 1}; e += s(); return e",
            "6",
        ),
        ("let e=[1,2]; return e[(e=[8,9],1)]", "2"),
        ("let e=[1,2]; return e[e=1]", "2"),
        (
            "let e=[1,2],k=e,i=0; e[(e=[3],i)]=9; return k.join()+e.join()",
            "9,23",
        ),
        (
            "let e=5; const o={get x(){e=1;return 1}}; return e + o.x",
            "6",
        ),
        (
            "let e=5; const o={get x(){e=1;return 1}}; e += o.x; return e",
            "6",
        ),
        (
            "let e=5; const o={valueOf(){e=1;return 1}}; return e + o*2",
            "7",
        ),
        (
            "let e=[7,8]; const o={get x(){e=[0,0];return 1}}; return e[o.x]",
            "8",
        ),
        (
            "let a=1,f=()=>1,r=[]; for(let i=0;i<2;i++){ r.push(a+f()); f=()=>{a=9;return 1} } return r.join()",
            "2,2",
        ),
        (
            "let a=1,f=()=>1,r=[]; for(let i=0;i<3;i++){ a+=f(); r.push(a); f=()=>{a=90;return 1} } return r.join()",
            "2,3,4",
        ),
        ("let e=5; return e + ')('.length / 2 + (e / 5)", "7"),
        ("let e=5; return e + '\\'('.length + e", "12"),
    ];
    check_both_compilers(&cases);
}

fn check_both_compilers(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for (body, expected) in cases {
        // The single-pass compiler rejects array spread, which selects the AST compiler.
        for prefix in ["", "[...[]]; "] {
            let source = format!("{prefix}(() => {{ {body} }})()");
            match crate::eval_fresh(&source) {
                Ok(got) if got == *expected => {}
                Ok(got) => failures.push(format!("{source}: got {got:?}, expected {expected:?}")),
                Err(error) => failures.push(format!("{source}: error {error}")),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "wrong values:\n{}",
        failures.join("\n")
    );
}

#[test]
fn unchanged_left_operands_are_not_copied() {
    for prefix in ["", "[...[]]; "] {
        let source = format!(
            "{prefix}function g(x,y,o){{ x += y; x += 3 * y; x ^= (y << 2); return x < y + o.a }}"
        );
        let (chunks, atoms, _) = compile_source(&source).expect("compile");
        let g = body_named(&chunks, &atoms, "g");
        assert_eq!(count_op(g, Opcode::Mov), 0, "{prefix:?}: {:?}", g.code);
    }
}

#[test]
fn element_accesses_name_their_locals() {
    let source = "[...[]]; function g(a,i,j,x){ a[i] = a[j] + x; a[j] = x; a[i] = a[i][j]; \
        if (x) a.p = a[i]; if (!i) return j }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let g = body_named(&chunks, &atoms, "g");
    assert_eq!(count_op(g, Opcode::Mov), 0, "{:?}", g.code);
}

#[test]
fn element_accesses_keep_operands_that_change_before_their_use() {
    check_both_compilers(&[
        ("let a=[1,2],i=0; return a[i] + a[i=1] + a[i]", "5"),
        (
            "let a=[1,2],b=a; a[(a=[9],1)]=7; return b.join()+a.join()",
            "1,79",
        ),
        ("let a=[1,2],i=0; a[i]=i=1; return a.join()+i", "1,21"),
        ("let a=[1,2],i=0; a[i]=(i++,5); return a.join()+i", "5,21"),
        (
            "let a=[1,2],b=a; a[0]=(a=[8],3); return b.join()+a.join()",
            "3,28",
        ),
        (
            "let a=[1,2],i=0; const f=()=>i++; a[i]=f()+5; return a.join()+i",
            "5,21",
        ),
        (
            "let a=[1,2],b=a; const f=()=>{a=[8];return 3}; a[0]=f(); return b.join()+a",
            "3,28",
        ),
        ("let a=[[1],[2]],i=1; return a[i][i=0]+''+i", "20"),
        ("let a={x:1},k='x'; a[k]=a[k]+a[k='x']; return a.x+k", "2x"),
        (
            "let i=0; const a=[5,6]; a[i]+=(i=1); a[i]++; return a.join()",
            "6,7",
        ),
        (
            "let k={toString(){n++;return 'p'}},n=0,o={p:1}; o[k]=o[k]+1; return o.p+','+n",
            "2,2",
        ),
        (
            "let k={toString(){n++;return 'p'}},n=0,o={p:1}; o[k]+=1; return typeof k+n",
            "object1",
        ),
        ("let a=[3]; a=a[0]; return a", "3"),
        ("let i=0; const a=[1,0]; i=a[i]; i=a[i]; return i", "0"),
    ]);
}

#[test]
fn assigned_function_is_named_before_the_local_changes() {
    let source = "[...[]]; (() => { let f=1; f = () => 2; return f.name })()";
    assert_eq!(crate::eval_fresh(source).expect("eval"), "f");
}

#[test]
fn local_assignment_retarget_keeps_bytecode_zero_extra_mov() {
    let source = "[...[]]; function g(x,y,a,i){ x = x + 1; x = y; x = a[i]; x = x * y; return x }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let g = body_named(&chunks, &atoms, "g");
    assert_eq!(
        count_op(g, Opcode::Mov),
        1,
        "expected only the Mov from x = y in {:?}",
        g.code
    );
    let mut words = Vec::new();
    let mut pc = 0usize;
    while pc < g.code.len() {
        words.push(g.code[pc]);
        pc += instruction_words(g.code[pc]);
    }
    let ops: Vec<Opcode> = words.iter().map(|&word| decode_op(word)).collect();
    assert_eq!(
        ops,
        vec![
            Opcode::AddIntImm,
            Opcode::Mov,
            Opcode::GetElem,
            Opcode::Mul,
            Opcode::Return,
        ],
        "unexpected opcode sequence"
    );
    for index in [0usize, 1, 2, 3] {
        assert_eq!(
            decode_a(words[index]),
            1,
            "instruction {index} ({:?}) must target x in r1",
            ops[index]
        );
    }
}

#[test]
fn binary_const_retarget_patches_header_only() {
    let source = "[...[]]; function h(){ let x=1,y=2; x = y * 1000; return x }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let h = body_named(&chunks, &atoms, "h");
    let mut x_reg = None;
    let mut y_reg = None;
    let mut binary_pc = None;
    let mut pc = 0usize;
    while pc < h.code.len() {
        let word = h.code[pc];
        match decode_op(word) {
            Opcode::LoadSmi if decode_bx(word) == 1 => x_reg = Some(decode_a(word)),
            Opcode::LoadSmi if decode_bx(word) == 2 => y_reg = Some(decode_a(word)),
            Opcode::BinaryConst => binary_pc = Some(pc),
            _ => {}
        }
        pc += instruction_words(word);
    }
    let x_reg = x_reg.expect("x register");
    let y_reg = y_reg.expect("y register");
    let pc = binary_pc.expect("BinaryConst");
    let header = h.code[pc];
    let payload = h.code[pc + 1];
    assert_eq!(decode_op(header), Opcode::BinaryConst);
    assert_eq!(decode_a(header), x_reg);
    assert_eq!(decode_b(header), y_reg);
    assert_eq!(
        decode_c(header),
        crate::compiler::bytecode::BinaryConstOp::Mul as u8
    );
    let index = h
        .consts
        .iter()
        .position(|value| value.as_f64() == Some(1000.0))
        .expect("constant 1000");
    assert_eq!(payload, index as u32);
    assert_eq!(
        h.consts[payload as usize],
        Value::from_i32(1000),
        "payload must index the original constant"
    );
    assert_eq!(
        crate::eval_fresh(
            "[...[]]; (() => { function h(){ let x=1,y=2; x = y * 1000; return x } return h() })()"
        )
        .expect("eval"),
        "2000"
    );
}

#[test]
fn changing_another_local_adds_no_copy() {
    for prefix in ["", "[...[]]; "] {
        let source = format!(
            "{prefix}function g(x,y,o){{ return x + o[++y] }} function h(x,y,o){{ return 1 + o[++y] }}"
        );
        let (chunks, atoms, _) = compile_source(&source).expect("compile");
        let movs = |name| count_op(body_named(&chunks, &atoms, name), Opcode::Mov);
        assert_eq!(movs("g"), movs("h"), "{prefix:?}");
    }
}

#[test]
fn declarations_keep_the_old_value_until_initialized() {
    let cases = [
        ("var x=1; var x=(0||null)||x; return x", "1"),
        ("var x={n:1}; var x={p:x}; return x.p.n", "1"),
        (
            "let r=[]; for(let i=0;i<3;i++){ var w=(i==1?5:0)||w; r.push(w) } return r.join()",
            ",5,5",
        ),
        (
            "let r=[]; for(let i=0;i<2;i++){ let x; r.push(x); x=i } return r.join()",
            ",",
        ),
        (
            "try{ var o={a:1,b:(()=>{throw 1})()} }catch{} return typeof o",
            "undefined",
        ),
        (
            "try{ const x=(()=>x)(); return 'no' }catch(e){ return e.name }",
            "ReferenceError",
        ),
        (
            "try{ let x={g:(()=>typeof x)()}; return 'no' }catch(e){ return e.name }",
            "ReferenceError",
        ),
    ];
    check_both_compilers(&cases);
}

#[test]
fn var_is_undefined_until_assigned_and_outlives_its_block() {
    let cases = [
        (
            "let q=[1,2].map(x=>x+1); var b; return typeof b",
            "undefined",
        ),
        ("{ let a=1 } if(0){ var o=1 } return typeof o", "undefined"),
        ("{ let a=1 } if(0) var o=1; return typeof o", "undefined"),
        ("if(1){ var v=4 } var v; return v", "4"),
        ("if(1){ var v=4 } else { var v=5 } return v", "4"),
        ("if(1){ var v=4; v++; } if(0){ var v=6 } return v", "5"),
        ("{ let q=9 } var f=(()=>typeof f)(); return f", "undefined"),
        (
            "var f=function(n){ return n?n*f(n-1):1 }; return f(5)",
            "120",
        ),
        (
            "let r=[]; for(let i=0;i<3;i++){ { let a=i+10 } var b; r.push(b); b=i } return r.join()",
            ",0,1",
        ),
        (
            "let r=[]; for(let i=0;i<3;i++){ let y=i; var x=i; r.push(()=>x+y) } return r.map(f=>f()).join()",
            "2,3,4",
        ),
    ];
    check_both_compilers(&cases);
}

#[test]
fn declared_functions_take_the_variable_name() {
    let cases = [
        ("var f=(a,b=1)=>a; return f.name", "f"),
        (
            "const C=class{}; let g=function(){}; return C.name+g.name",
            "Cg",
        ),
        ("const C=class{ static name='z' }; return C.name", "z"),
        ("let g=(0,()=>1); return g.name", ""),
    ];
    for (body, expected) in cases {
        let source = format!("[...[]]; (() => {{ {body} }})()");
        assert_eq!(
            crate::eval_fresh(&source).expect("eval"),
            expected,
            "{body}"
        );
    }
}

#[test]
fn switch_declarations_throw_when_their_case_was_skipped() {
    let run = |body: &str| {
        let source = format!("((n) => {{ try {{ {body} }} catch (e) {{ return e.name }} }})(1)");
        crate::eval_fresh(&source).expect("eval")
    };
    let cases = [
        (
            "switch(n){ case 0: let q; case 1: q; return 'no' }",
            "ReferenceError",
        ),
        (
            "switch(n){ case 0: let q=1; case 1: q=2; return 'no' }",
            "ReferenceError",
        ),
        (
            "switch(n){ case 0: class K{} case 1: return new K }",
            "ReferenceError",
        ),
        (
            "switch(n){ case 0: let q=1; case 1: return (()=>q)() }",
            "ReferenceError",
        ),
        ("switch(n){ case q: let q=1 } return 'no'", "ReferenceError"),
        ("switch(n){ case 1: let q=3; case 2: return q }", "3"),
        (
            "switch(n){ case 1: let q; case 2: return typeof q }",
            "undefined",
        ),
        (
            "switch(n){ case 0: let q=1; case 1: q: return 'label' }",
            "label",
        ),
        (
            "switch(n){ case 1: let q=4; return q; case 2: return 0 }",
            "4",
        ),
        (
            "switch(n){ case 0: function f(){ return 6 } case 1: return f() }",
            "6",
        ),
    ];
    for (body, expected) in cases {
        assert_eq!(run(body), expected, "{body}");
    }
}

#[test]
fn switch_declarations_used_in_one_case_are_not_checked() {
    let source = "function g(n){ switch(n){ case 0: let q=n+1; return q*q; case 1: return 0 } }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let g = body_named(&chunks, &atoms, "g");
    let checks = g
        .code
        .iter()
        .filter(|&&word| decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::CheckTdz as u8);
    assert_eq!(checks.count(), 0, "{:?}", g.code);
}

#[test]
fn shared_local_left_operand_is_snapshotted_before_side_effects() {
    check_both_compilers(&[
        (
            concat!(
                "let x=1, r=[], o={get p(){ if(this.f) this.f(); return 10 }}; ",
                "for(let i=0;i<2;i++){ x+=o.p; r.push(x); o.f=()=>{x=100} } ",
                "return r.join()"
            ),
            "11,21",
        ),
        (
            concat!(
                "let x=1, r=[], o={get p(){ if(this.f) this.f(); return 10 }}; ",
                "for(let i=0;i<2;i++){ r.push([x+o.p,x-o.p,x*o.p,x<o.p,x===o.p].join(':')); ",
                "o.f=()=>{x=50} } return r.join('|')"
            ),
            "11:-9:10:true:false|11:40:500:false:false",
        ),
        (
            concat!(
                "let x=1, o={get p(){ this.f(); return 10 }}; o.f=mutate; let a=x+o.p; ",
                "function mutate(){ x=100 } return a+','+x"
            ),
            "11,100",
        ),
        (
            concat!(
                "function f(x,o){ o.args=arguments; let a=x+o.p; return a+','+x } ",
                "return f(1,{get p(){ this.args[0]=100; return 10 }})"
            ),
            "11,100",
        ),
        (
            concat!(
                "let x=1, o={get p(){ this.f(); return 10 }}; o.f=eval('()=>{x=100}'); ",
                "let a=x+o.p; return a+','+x"
            ),
            "11,100",
        ),
        (
            concat!(
                "let x=2, r=[], o={valueOf(){ if(this.f) this.f(); return 3 }}; ",
                "for(let i=0;i<2;i++){ r.push([x+o*2,x<o+0].join(':')); x+=+o; ",
                "r.push(x); o.f=()=>{x=100} } return r.join('|')"
            ),
            "8:true|5|11:false|103",
        ),
        (
            concat!(
                "let x=1, fn, r=[]; const p=new Proxy({},{get(){ if(fn) fn(); return 7 }}); ",
                "for(let i=0;i<2;i++){ x+=p.k; r.push(x); fn=()=>{x=40} } return r.join()"
            ),
            "8,15",
        ),
        (
            concat!(
                "let x=1, r=[], o={get p(){ if(this.f) this.f(); return 10 }}; ",
                "for(let i=0;i<2;i++){ r.push(x<o.p?'lt':'ge',x===o.p?'eq':'ne'); ",
                "o.f=()=>{x=10} } return r.join()"
            ),
            "lt,ne,lt,eq",
        ),
        (
            concat!(
                "let a=[1,2], orig=a, i=0, r=[], o={get p(){ if(this.f) this.f(); return 5 }}; ",
                "for(let k=0;k<2;k++){ a[i]=o.p; r.push(orig.join(',')+'/'+a.join(',')); ",
                "o.f=()=>{a=[9,9];i=1} } return r.join('|')"
            ),
            "5,2/5,2|5,2/9,9",
        ),
        (
            concat!(
                "let x=1, r=[], o={get p(){ if(this.f) this.f(); return 10 }}; ",
                "for(let i=0;i<2;i++){ r.push((++x)+o.p,(x=5)+o.p); o.f=()=>{x=100} } ",
                "return r.join()"
            ),
            "12,15,16,15",
        ),
        (
            concat!(
                "let x=2, y=0, z=null, r=[], o={get p(){ if(this.f) this.f(); return 3 }}; ",
                "for(let i=0;i<2;i++){ x**=o.p; y||=o.p; z??=o.p; r.push(x+':'+y+':'+z); ",
                "o.f=()=>{x=9;y=9;z=9} } return r.join('|')"
            ),
            "8:3:3|512:9:9",
        ),
        (
            concat!(
                "let x='a', r=[], o={get p(){ const s=this; return {toString(){ ",
                "if(s.f) s.f(); return 'b' }} }}; for(let i=0;i<2;i++){ x+=o.p+''; ",
                "r.push(x); o.f=()=>{x='Z'} } return r.join()"
            ),
            "ab,abb",
        ),
    ]);
}

#[test]
fn writes_check_that_the_declaration_has_run() {
    let cases = [
        (
            "const f=()=>{x=2}; try{ f() }catch(e){ return e.name } let x=1; return x",
            "ReferenceError",
        ),
        (
            "const f=()=>()=>{x=2}; try{ f()() }catch(e){ return e.name } const x=1; return x",
            "ReferenceError",
        ),
        (
            "function f(){ K=2 } try{ f() }catch(e){ return e.name } class K{} return 'no'",
            "ReferenceError",
        ),
        (
            "try{ let x=(x=1); return x }catch(e){ return e.name }",
            "ReferenceError",
        ),
        ("const f=()=>{x=2}; let x; f(); return x", "2"),
        (
            "let s=0; for(let i=0;i<3;i++){ let y; const f=()=>{y=i}; f(); s+=y } return s",
            "3",
        ),
        // The right side runs first.
        (
            "const l=[]; try{ x=(l.push(1),2) }catch(e){ return e.name+l } let x",
            "ReferenceError1",
        ),
        (
            "const l=[],f=()=>{ x=(l.push(1),2) }; try{ f() }catch(e){ return e.name+l } let x",
            "ReferenceError1",
        ),
        (
            "const l=[],x=1; try{ x=(l.push(1),2) }catch(e){ return e.name+l+x }",
            "TypeError11",
        ),
    ];
    check_both_compilers(&cases);
}
