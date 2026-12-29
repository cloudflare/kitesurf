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
fn bigint_div_rem_and_pow2_fast_paths_exact() {
    eval_cases(&[
        (
            r#"(function(){
function checkDivRem(){
var n=0;
function t(v){if(!v)throw new Error("divrem "+n);n++;}
var a=(1n<<383n)+(1n<<190n)+123456789n;
var b=(1n<<382n)+(1n<<191n)+987654321n;
t((a+b)-a===b);
t((a-b)+b===a);
t((a*b)%b===0n);
t((a*b)/b===a);
t(5n/7n===0n);
t((-5n)/7n===0n);
t(5n/-7n===0n);
t((-5n)/-7n===0n);
t(5n%7n===5n);
t((-5n)%7n===-5n);
t(5n%-7n===5n);
t((-5n)%-7n===-5n);
t(a/1n===a && (-a)/1n===-a);
t(a/-1n===-a && (-a)/-1n===a);
t(a%1n===0n && (-a)%1n===0n);
t(a%-1n===0n && (-a)%-1n===0n);
t((1n<<64n)/2n===(1n<<63n));
t((-(1n<<64n))/2n===-(1n<<63n));
var x9=(1n<<575n)+(1n<<320n)+0x123456789abcde3n;
var x17=(1n<<1087n)+(1n<<700n)+0x123456789abcde3n;
t(x9%2n===1n && x9/2n===x9>>1n);
t(x9%-2n===1n && x9/-2n===-(x9>>1n));
t(x9%4n===3n && x9/4n===x9>>2n);
t(x9%(1n<<63n)===0x123456789abcde3n && x9/(1n<<63n)===x9>>63n);
t(x17%2n===1n && x17/2n===x17>>1n);
t(x17%-2n===1n && x17/-2n===-(x17>>1n));
t(x17%4n===3n && x17/4n===x17>>2n);
t(x17%(1n<<63n)===0x123456789abcde3n && x17/(1n<<63n)===x17>>63n);
var p255=(1n<<255n)-19n;
var p256=(1n<<256n)-(1n<<32n)-977n;
t((p255*2n+123n)%p255===123n);
t((p256*2n+456n)%p256===456n);
var o={valueOf:function(){return 10n}};
t(o/3n===3n);
t(o%3n===1n);
return "true:"+n;
}
return checkDivRem();
})()"#,
            "true:30",
        ),
        (
            r#"(function(){
function err(f){try{f();return "none"}catch(e){return e.name+":"+e.message}}
return [
err(function(){return 0n/0n}),
err(function(){return 0n%0n}),
err(function(){return (1n<<256n)/0n}),
err(function(){return (1n<<256n)%0n}),
err(function(){return 10n%3})
].join("|");
})()"#,
            concat!(
                "RangeError:BigInt division by zero|",
                "RangeError:BigInt division by zero|",
                "RangeError:BigInt division by zero|",
                "RangeError:BigInt division by zero|",
                "TypeError:Cannot mix BigInt and other types, use explicit conversions"
            ),
        ),
    ]);
}

#[test]
fn mul_mod_fused_semantics_and_guards() {
    eval_cases(&[(
        r#"(function(){
function checkMulMod(){
var n=0;
function t(v){if(!v)throw new Error("mulmod "+n);n++;}
function name(f){try{f();return "none"}catch(e){return e.name}}
t((7n*6n)%5n===2n);
t((7n**2n)%5n===4n);
var x=7n;x=x**2n%5n;t(x===4n);
var y=5n;y=7n*6n%y;t(y===2n);
var r8=(1n<<500n)-1n;
function modPow(n,e,r){
var i=1n;
for(;e>0n;) e%2n===1n&&(i=i*n%r), e/=2n, n=n**2n%r;
return i;
}
t(modPow(r8-2n,3n,r8)===r8-8n);
t(modPow(3n,5n,r8)===243n);
var m255=(1n<<255n)-19n;
t((m255-2n)*(m255-3n)%m255===6n && (m255-2n)**2n%m255===4n);
var mbig=(1n<<700n)+17n;
var big=mbig-1n;
t(big*big%mbig===1n && big**2n%mbig===1n);
t((7*6)%5===2);
var m=7n;t(((m=5n)*3n)%m===0n);
var m2=7n;t(((m2=5n)**2n)%m2===0n);
var log="";
function obj(tag,val){
return {valueOf:function(){
log+=tag;
var junk={x:1};
if(junk.x===2)log+="!";
return val;
}};
}
var a=obj("a,",2n),b=obj("b,",1n),p=obj("p",5n);
var r1=(a*b)%p;
var l1=log;
log="";
var r2=(a**2n)%p;
var l2=log;
t(r1===2n && l1==="a,b,p");
t(r2===4n && l2==="a,p");
function cap(){
var m=5n;
function read(){return m;}
var o={valueOf:function(){m=3n;return 4n;}};
var r=(o*1n)%m;
return r===1n && read()===3n ? 1n : 0n;
}
t(cap()===1n);
var errs=[
name(function(){return (0n * 5n) % 0n;}),
name(function(){return (0n ** 2n) % 0n;}),
name(function(){return (2 ** 2n) % 3n;}),
name(function(){return (2n * 3) % 4n;}),
name(function(){return (2n * 3n) % m; let m = 5n;})
].join(",");
t(errs==="RangeError,RangeError,TypeError,TypeError,ReferenceError");
t(name(function(){var m=0n;return (0n * 5n) % m;})==="RangeError"
 && name(function(){var m=0n;return (0n ** 2n) % m;})==="RangeError"
 && name(function(){var m=3n;return (2 ** 2n) % m;})==="TypeError"
 && name(function(){var m=4n;return (2n * 3) % m;})==="TypeError");
return "true:"+n;
}
return checkMulMod();
})()"#,
        "true:16",
    )]);
}

#[test]
fn slow_update_keeps_update_controls() {
    eval_cases(&[(
        r#"(function(){
var log = "";
var s = "5", sOld = s++;
var d = "5", dOld = d--;
var o = { valueOf() { log += "v"; return 4; } }, oOld = o++;
var p = { valueOf() { log += "w"; return 4; } }, pOld = p--;
var b = 1n, bOld = b++;
var c = 1n, cOld = c--;
return [sOld, s, dOld, d, oOld, o, pOld, p, log, bOld, b, cOld, c].join(",");
})()"#,
        "5,6,5,4,4,5,4,3,vw,1,2,1,0",
    )]);
}

#[test]
fn bigint_bitwise_shift_and_mixed_type_errors() {
    eval_cases(&[
        (
            r#"(function(){
var live = 1n;
function errName(f) { try { f(); return "none"; } catch (e) { return e.name; } }
return [
errName(function(){ return live & 1; }),
errName(function(){ return 1 & live; }),
errName(function(){ return live | 1; }),
errName(function(){ return live ^ 1; }),
errName(function(){ return live << 1; }),
errName(function(){ return live >> 1; }),
errName(function(){ return live >>> 1; }),
errName(function(){ return live >>> live; })
].join(",");
})()"#,
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        (
            r#"(function(){
return [
(((1n << 256n) + 5n) & 3n) === 1n,
(3n & ((1n << 256n) + 5n)) === 1n,
(((1n << 256n) + 5n) & 0n) === 0n,
(0n & ((1n << 256n) + 5n)) === 0n,
((-(1n << 256n) - 1n) & 3n) === 3n,
(((1n << 2048n) + 1n) & 1n) === 1n
].map(String).join(",");
})()"#,
            "true,true,true,true,true,true",
        ),
        (
            r#"(function(){
return [
-1n >> 1n === -1n,
-1n >> 1000n === -1n,
1n >> 1000n === 0n,
(-(1n << 64n)) >> 1n === -(1n << 63n),
(-((1n << 65n) - 1n)) >> 1n === -(1n << 64n),
(-((1n << 64n) + 1n)) >> 1n === -((1n << 63n) + 1n),
(1n << 255n) << -(1n << 64n) === 0n,
(-1n) << -(1n << 64n) === -1n,
0n << (1n << 100n) === 0n,
0n >> (1n << 100n) === 0n,
((1n << 256n) + 7n) << 0n === (1n << 256n) + 7n,
((1n << 256n) + 7n) >> 0n === (1n << 256n) + 7n
].map(String).join(",");
})()"#,
            "true,true,true,true,true,true,true,true,true,true,true,true",
        ),
        (
            r#"(function(){
try { 1n << (1n << 30n); return "none"; } catch (e) { return e.name; }
})()"#,
            "RangeError",
        ),
    ]);
}

#[test]
fn bigint_large_arith_neg_and_div_neg_one() {
    eval_cases(&[
        (
            r#"(function(){
function mk(n){ return (1n << BigInt(n * 64)) - 1n; }
var a16 = mk(16), a32 = mk(32), a64 = mk(64), a140 = mk(140);
return [
a16 + a16 === (1n << 1025n) - 2n,
a32 - a16 === (1n << 2048n) - (1n << 1024n),
a16 * a16 === (1n << 2048n) - (1n << 1025n) + 1n,
a32 * 0x100000001n === (a32 << 32n) + a32,
a64 + 1n === (1n << 4096n),
a64 - 1n === (1n << 4096n) - 2n,
a64 * 2n === (a64 << 1n),
a140 + 1n === (1n << 8960n),
a140 - 1n === (1n << 8960n) - 2n,
a140 * 2n === (a140 << 1n),
a140 * a140 === (1n << 17920n) - (1n << 8961n) + 1n
].map(String).join(",");
})()"#,
            "true,true,true,true,true,true,true,true,true,true,true",
        ),
        (
            r#"(function(){
function mk(n){ return (1n << BigInt(n * 64)) - 1n; }
var a1 = 1n, a4 = (1n << 255n) + 7n, a32 = mk(32), a64 = mk(64);
var vals = [a1, a4, a32, a64];
return [
-0n === 0n,
vals.every(function(a){ return -a === 0n - a && -(-a) === a; })
].map(String).join(",");
})()"#,
            "true,true",
        ),
        (
            r#"(function(){
var a = (1n << 256n) + 7n, b = (1n << 2048n) + 9n;
return [
a / -1n === -a,
b / -1n === -b
].map(String).join(",");
})()"#,
            "true,true",
        ),
    ]);
}
