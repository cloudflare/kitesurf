// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn eval_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(
            crate::eval_fresh(source).expect(source),
            *expected,
            "{source}"
        );
    }
}

#[test]
fn bigint_fast_arithmetic_identities_carries_and_large_fallback() {
    eval_cases(&[
        (
            r#"(function(){
var p=(1n<<255n)-19n;
return [
0n+p===p,
p+0n===p,
p-0n===p,
0n-p===-p,
0n-0n===0n,
p-p===0n,
(-p)*0n===0n,
0n*(-p)===0n,
1n*(-p)===-p,
(-p)*1n===-p,
(-1n)*p===-p,
p*(-1n)===-p,
(-1n)*(-p)===p
].map(String).join(",")
})()"#,
            "true,true,true,true,true,true,true,true,true,true,true,true,true",
        ),
        (
            r#"(function(){
var max=(1n<<256n)-1n,p=(1n<<255n)-19n,big=(1n<<256n)+1n;
var sq=(1n<<512n)-(1n<<257n)+1n;
return [
max*max===sq,
(-max)*(-max)===sq,
p*2n===(p<<1n),
p*0x100000001n===(p<<32n)+p,
big+p===(1n<<256n)+(p+1n),
big-p===(1n<<256n)-(p-1n),
big*2n===(big<<1n),
big*p===(p<<256n)+p,
max+1n===(1n<<256n),
max+max===(1n<<257n)-2n,
(-max)+max===0n
].map(String).join(",")
})()"#,
            "true,true,true,true,true,true,true,true,true,true,true",
        ),
        (
            r#"(function(){
var a=0n;a++;
var b=0n;b--;
var c=(1n<<256n)-1n;c++;
var d=(1n<<256n)-1n;d--;
var e=-(1n<<64n);e++;
var f=-(1n<<64n);f--;
var g=(1n<<256n)+1n;g++;
return [
a===1n,
b===-1n,
c===(1n<<256n),
d===((1n<<256n)-2n),
e===(-(1n<<64n)+1n),
f===(-(1n<<64n)-1n),
g===((1n<<256n)+2n)
].map(String).join(",")
})()"#,
            "true,true,true,true,true,true,true",
        ),
    ]);
}

#[test]
fn bigint_fast_comparisons_jump_and_expression() {
    eval_cases(&[
        (
            r#"(function(){
var p=(1n<<255n)-19n,max=(1n<<256n)-1n;
function cmpJmp(a,b){
var r=0;
if(a<b)r|=1;
if(a<=b)r|=2;
if(a>b)r|=4;
if(a>=b)r|=8;
if(a===b)r|=16;
if(a==b)r|=32;
return r
}
return [
cmpJmp(0n,0),
cmpJmp(-1n,0),
cmpJmp(1n,0),
cmpJmp(0,0n),
cmpJmp(0,-1n),
cmpJmp(0,1n),
cmpJmp(-2147483648n,-2147483648),
cmpJmp(-2147483649n,-2147483648),
cmpJmp(2147483647n,2147483647),
cmpJmp(2147483648n,2147483647),
cmpJmp(p,0),
cmpJmp(-p,0),
cmpJmp(p,p),
cmpJmp(p,max),
cmpJmp(max,p),
cmpJmp(0n,-0.0),
cmpJmp(1n,1.5),
cmpJmp(1n,NaN),
cmpJmp(1n,Infinity),
cmpJmp(1n,-Infinity),
cmpJmp(10n,"10"),
cmpJmp(10n,"bad")
].join(",")
})()"#,
            "42,3,12,42,12,3,42,3,42,12,12,3,58,3,12,42,3,0,3,12,42,0",
        ),
        (
            r#"(function(){
var p=(1n<<255n)-19n,max=(1n<<256n)-1n;
function cmp(a,b){
return [a<b,a<=b,a>b,a>=b,a===b,a==b].map(Number).join("")
}
return [
cmp(0n,0),
cmp(-1n,0),
cmp(1n,0),
cmp(0,-1n),
cmp(-2147483648n,-2147483648),
cmp(-2147483649n,-2147483648),
cmp(p,max),
cmp(p,p)
].join(",")
})()"#,
            "010101,110000,001100,001100,010101,110000,110000,010111",
        ),
        (
            r#"(function(){
var p=(1n<<255n)-19n,max=(1n<<256n)-1n,c=0;
for(var i=0;i<4;i++){if((BigInt(i)%2n)===0n)c++}
return [
c,
0n===0,
0===0n,
p===(p+1n-1n),
p!==max
].join(",")
})()"#,
            "2,false,false,true,true",
        ),
    ]);
}

#[test]
fn bigint_fast_coercion_order_and_errors() {
    eval_cases(&[(
        r#"(function(){
var log="";
var o1={valueOf:function(){log+="a";return 2n}};
var o2={valueOf:function(){log+="b";return 3n}};
var sum=o1+o2;
function err(f){try{f();return "none"}catch(e){return e.name}}
return [
sum===5n,
log,
err(function(){return (1n>>>0)<2}),
err(function(){return 1n+1}),
err(function(){return 1n<Symbol()})
].join(",")
})()"#,
        "true,ab,TypeError,TypeError,TypeError",
    )]);
}

#[test]
fn wide_384bit_arith_div_rem_and_pow2_exact() {
    eval_cases(&[
        (
            r#"(function(){
var c=1234567890123456789n,a=(1n<<383n)+c,six=(1n<<384n)-1n;
var x=(1n<<575n)+123n,o={valueOf:function(){return 10n}};
var m=(1n<<255n)-19n,z=m*123456789n+42n;
var m2=(1n<<256n)-189n,z2=m2*987654321n+17n;
var r=[];
function ok(v){r.push(v?1:0);}
ok(a+1n===((1n<<383n)+c+1n));
ok(a-1n===((1n<<383n)+c-1n));
ok(a*a===((1n<<766n)+2n*c*(1n<<383n)+c*c));
ok(a+a===((1n<<384n)+2n*c));
ok(six+1n===(1n<<384n));
ok(six*six===((1n<<768n)-(1n<<385n)+1n));
ok(six+1n-1n===six);
ok(5n%7n===5n);
ok(5n/7n===0n);
ok((-5n)%7n===-5n);
ok((-5n)%(-7n)===-5n);
ok((-5n)/7n===0n);
ok(a/1n===a);
ok(a%1n===0n);
ok(a/-1n===-a);
ok(a%-1n===0n);
ok(0n/-1n===0n);
ok(0n/1n===0n);
ok(x%2n===1n);
ok(x/2n===((1n<<574n)+61n));
ok((-x)%2n===-1n);
ok((-x)/2n===(-((1n<<574n)+61n)));
ok(x%(-2n)===1n);
ok((-x)%(-2n)===-1n);
ok(x%(1n<<63n)===123n);
ok(x/(1n<<63n)===(1n<<512n));
ok((-x)/(1n<<63n)===(-(1n<<512n)));
ok(z%m===42n);
ok(z2%m2===17n);
ok(o/3n===3n);
ok(o%3n===1n);
return r.reduce(function(s,v){return s+v},0)+":"+r.length;
})()"#,
            "31:31",
        ),
        (
            r#"(function(){
function msg(f){try{f();return "none"}catch(e){return e.name+":"+e.message}}
function name(f){try{f();return "none"}catch(e){return e.name}}
return [
msg(function(){return 0n/0n}),
msg(function(){return 0n%0n}),
msg(function(){return (1n<<256n)/0n}),
msg(function(){return (1n<<256n)%0n}),
name(function(){return 10n%3})
].join("|");
})()"#,
            "RangeError:BigInt division by zero|RangeError:BigInt division by zero|RangeError:BigInt division by zero|RangeError:BigInt division by zero|TypeError",
        ),
    ]);
}

#[test]
fn wide_bigint_survives_young_and_full_gc() {
    let script = r#"(function(){
var keep=[];
for(var i=0;i<64;i++){
keep.push({v:(1n<<192n)+BigInt(i),w:(1n<<320n)+BigInt(i)});
}
var sink=0n;
for(var round=0;round<40;round++){
for(var j=0;j<64;j++){
var t=(1n<<192n)+BigInt(round*64+j);
var u=(1n<<320n)+BigInt(round*64+j);
sink+=(t-(1n<<192n))+(u-(1n<<320n));
}
}
var sum4=0n,sum6=0n;
for(var i=0;i<keep.length;i++){
sum4+=keep[i].v-(1n<<192n);
sum6+=keep[i].w-(1n<<320n);
}
return [
sink===BigInt(2560)*BigInt(2559),
sum4===BigInt(63*64/2),
sum6===BigInt(63*64/2),
keep.length
].join(",");
})()"#;
    assert_eq!(
        crate::eval_fresh(script).expect(script),
        "true,true,true,64"
    );
}
