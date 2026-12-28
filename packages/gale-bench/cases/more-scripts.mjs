// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// More scripts for the correctness checks: comparisons that jump, iteration without iterator
// objects, instance sizes, calls through `call`, `apply` and `bind`, functions compiled at their
// first call, and collections at awkward moments.

const VALUES = `const d={valueOf(){n++;return 2},toString(){return '9'}};var n=0;
  const vs=[0,-0,1,2,1.5,NaN,'2','a','',null,undefined,true,false,2n,3n,d,[2],{},Infinity,65535,65536,-1];`;

export const newCases = {
  "compare and jump": `
    function f(a,b){let r='';if(a<b)r+='l';if(a<=b)r+='L';if(a>b)r+='g';if(a>=b)r+='G';if(a==b)r+='e';if(a===b)r+='E';
      if(!(a<b))r+='1';if(!(a>=b))r+='2';if(a!=b)r+='3';if(a!==b)r+='4';if(a<b||a>b)r+='5';if(a<=b&&a>=b)r+='6';return r+'.'}
    var o='';for(let i=0;i<300;i++)o=f(i%5,2);${VALUES}for(const a of vs)for(const b of vs)o+=f(a,b);o+n`,
  "compare with constants and jump": `
    function f(a){let r='';if(a===65535)r+='a';if(a===65536)r+='b';if(a===-1)r+='c';if(a>=0)r+='d';if(a<2)r+='e';if(2>a)r+='f';if(a==2)r+='g';if(a!=0)r+='h';
      if(a===null)r+='n';if(a===undefined)r+='u';if(a==null)r+='N';if(a!=null)r+='M';if(a===true)r+='t';if(a===false)r+='F';if(a!==false)r+='G';if(a==true)r+='T';if(a!==void 0)r+='v';return r+'.'}
    var o='';for(let i=0;i<300;i++)o=f([i,null,undefined,true][i%4]);${VALUES}for(const a of vs)o+=f(a);o+n`,
  "compare and jump in loops": `
    function up(n){let s=0;for(let i=0;i<n;i++){if(i>n-3)continue;s+=i}return s} function down(n){let s=0;for(let i=n;i>=0;i--)s+=i;return s}
    function until(a,x){let i=0;while(a[i]!==x&&i!=a.length)i++;return i} function walk(o){let c=0;while(o!=null){c++;o=o.next}return c}
    function same(a){let i=a.length;do{i--}while(i>0&&a[i]===a[0]);return i}
    var t=0;for(let i=0;i<300;i++)t+=up(i)+down(i)+until([1,2,3],i%5)+walk({next:{next:i%2?null:undefined}})+same([1,1,i%2]);
    t+','+up(2.5)+down('3')+until(['1',NaN],NaN)+up({valueOf(){return 4}})`,
  "comparison throws": `
    function f(a,b){try{if(a<b)return 'less';return 'not'}catch(e){return e.name||e}finally{log.push(1)}} function g(a){if(a>1)return 1;return 2}
    var log=[];var o='';for(let i=0;i<300;i++)o=f(i,7)+g(i);o+=f({valueOf(){throw 'v'}},1)+f(Symbol(),1)+f(1n,1);
    for(const x of [{valueOf(){throw 'w'}},Symbol()]){try{o+=g(x)}catch(e){o+=e.name||e}} o+log.length`,
  // An object that only one side of the comparison needs must survive a collection in it. The
  // comparison must have met such operands while it learned.
  "collection in a comparison": `
    function mk(i){return {i,s:'s'+i}} function f(a,b,i){const o=mk(i),p=[i,'p'+i];if(a<b)return o.s;return p[1]+o.i}
    function g(a,b,i){const o=mk(i);if(a>=b)return 1;return o.s} function h(a,b,i){const o=mk(i);if(a==b)return o.s+'!';return o.i}
    const junk=(v)=>({valueOf(){let k=null;for(let i=0;i<200000;i++)k={i:-i,s:'junk'};return v+(k.i>0)}});
    var o='';for(let i=0;i<200;i++){const a=i%50===9?junk(i%4*3):i%9;o+=f(a,4,i)+g(a,4,i)+h(a,4,i)}o`,
  "for of over everything": `
    function s(a){let t='';for(const x of a)t+=x+';';return t} function two(a){let t='';for(const [k,v] of a)t+=k+v;return t}
    var o='';for(let i=0;i<300;i++)o=s([i,'a',null])+two([[1,i]]);
    o+=s('héy😀')+s(new Set([3,1]))+two(new Map([['k',1],['l',2]]))+s(new Uint8Array([1,2]))+s([])+s([,2,,])+s((function(){return arguments})(1,2));
    o+=s({*[Symbol.iterator](){yield 1;yield 2}})+s(new Map([[1,2]]).keys())+s([5,6].entries())+s([7][Symbol.iterator]());
    for(const bad of [1,null,{},{[Symbol.iterator]:1},{[Symbol.iterator](){return 1}}]){try{s(bad)}catch(e){o+=e.name}} o`,
  "for of while the array changes": `
    function f(a,m){let t='';for(const x of a){t+=x;if(m===1&&a.length<9)a.push(x+1);if(m===2)a.length=1;if(m===3&&x===1)a[1]='z';if(m===4)delete a[2];if(m===5&&x===2)break;if(m===6&&x===2)return t+'r';if(m===7&&x===2)throw t}return t}
    var o='';for(let i=0;i<300;i++)o=f([1,2,3],0);for(let m=1;m<8;m++){try{o+='|'+f([1,2,3],m)}catch(e){o+='!'+e}}
    Object.defineProperty(Array.prototype,2,{get(){return 'proto'},configurable:true});o+=f([1,2,,4],0);delete Array.prototype[2];o`,
  "for of with replaced iteration": `
    function s(a){let t='';for(const x of a){t+=x;if(x===2)break}return t}
    var log='',o='';for(let i=0;i<300;i++)o=s([1,2,3]);const proto=Object.getPrototypeOf([][Symbol.iterator]()),next=proto.next;
    proto.return=function(){log+='r';return {}};o+=s([1,2,3])+log;delete proto.return;
    proto.next=function(){log+='n';return next.call(this)};o+=s([1,2,3])+log;proto.next=next;o+=s([1,2,3]);
    const own=[1,2];own[Symbol.iterator]=function*(){yield 'own'};o+=s(own);const values=Array.prototype[Symbol.iterator];
    Array.prototype[Symbol.iterator]=function*(){yield 'all'};o+=s([1]);Array.prototype[Symbol.iterator]=values;o+s([4])+log`,
  "return method that appears in the loop": `
    const proto=Object.getPrototypeOf([][Symbol.iterator]());var log='';
    function f(a,m){let t='';for(const x of a){t+=x;if(m&&x===1)proto.return=function(){log+='r'+[...{[Symbol.iterator]:()=>this}];return {}};if(m&&x===2)break}return t}
    var o='';for(let i=0;i<300;i++)o=f([1,2,3,4],0);o+=f([1,2,3,4],1)+log;delete proto.return;o+f([1,2,3],0)`,
  "patterns over arrays": `
    function f([a,,b=5,...r],{x:[y]=[7]}){return a+','+b+r+y} function g(v){let a,b;[a,b]=v;[b,a]=[a,b];return a+''+b} function h(it){const [p]=it;return p}
    var o='';for(let i=0;i<300;i++)o=f([i,1,undefined,3,4],{})+g([i,2]);o+=f('abcd',{x:'q'})+g(new Set([1,2]));
    var closed=0;const it={[Symbol.iterator](){return {next(){return {value:'v',done:false}},return(){closed++;return {}}}}};
    o+=h(it)+closed;for(const bad of [null,1]){try{g(bad)}catch(e){o+=e.name}} o`,
  "iteration that collects": `
    function f(a){let t='';for(const x of a){let k=null;for(let i=0;i<9000;i++)k={i,x};t+=k.x.v+k.i%7}return t}
    var o='';for(let i=0;i<40;i++)o=f([{v:i},{v:'b'},{v:{}}]);const m=new Map([[{v:1},1],[{v:2},2]]);o+f(m.keys())+f(new Set([{v:3}]))`,
  "instances of every size": `
    function A(){} function B(x){this.a=x} function C(x){this.a=x;this.b=1;this.c='c'} function D(x){for(let i=0;i<12;i++)this['p'+i]=x+i}
    class E{x=1;constructor(v){this.v=v}get sum(){return this.x+this.v}} class F extends E{y=2;constructor(v){super(v);this.z=v}}
    function use(i){const a=new A,b=new B(i),c=new C(i),d=new D(i),e=new E(i),f=new F(i);a.later=i;b.b=1;b.c=2;b.d=3;c.q=i;c.r=i;e.w=1;f.more=2;f.even=3;
      return [a.later,b.a+b.d,c.c+c.r,d.p11,e.sum+e.w,f.sum+f.z+f.even,Object.keys(f).join('')].join()}
    var o='';for(let i=0;i<400;i++)o=use(i);o+use(1.5)+use('s')+(new F(1) instanceof E)`,
  "instances that outgrow their room": `
    function P(x){this.x=x} P.prototype.get=function(){return this.x+(this.y||0)+(this.z||0)+(this.w||0)};function mk(i,n){const p=new P(i);if(n>0)p.y=1;if(n>1)p.z=2;if(n>2)p.w=3;return p}
    var t=0,keep=[];for(let i=0;i<500;i++){const p=mk(i,i<100?0:i%4);t+=p.get();if(i%50===0)keep.push(p)} P.prototype={get(){return 'new'}};t+','+keep.map(p=>p.get()+Object.keys(p).length)+new P(1).get()`,
  "constructors that collect": `
    function N(v,n){this.v=v;let k=null;for(let i=0;i<50;i++)k={i,k:null};this.n=n;this.k=k} function list(n){let h=null;for(let i=0;i<n;i++)h=new N({i},h);return h}
    function sum(h){let t=0;while(h){t+=h.v.i+h.k.i;h=h.n}return t} var t=0;for(let i=0;i<30;i++)t+=sum(list(400));t`,
  "call, apply and bind": `
    function f(a,b){return [this&&this.k,a,b,arguments.length].join('/')} function s(a,b){'use strict';return String(this)+a+b} const o={k:'k'};
    function c(i){return f.call(o,i)+f.call(o,i,2,3)+f.apply(o,[i,4])+f.apply(o)+s.call(null,i)+s.apply(undefined,[i])}
    const g=f.bind(o,1),h=g.bind(null,2),k=f.call.bind(f);function b(i){return g(i)+h(i)+k(o,i)}
    var r='';for(let i=0;i<300;i++)r=c(i)+b(i);r+=f.apply(o,{length:2,0:'x',1:'y'})+f.apply(o,Array(200).fill(1)).length+(new g).constructor.name;
    for(const bad of [()=>f.apply(o,1),()=>f.call.call(1),()=>g.call.apply({})]){try{bad()}catch(e){r+=e.name}} r`,
  "functions first called late": `
    function mk(n){const base=n*10;let count=0;function inner(x){count++;function deep(y){return y+x+base+count}return deep(1)}
      const arrow=(x)=>x>2?inner(x):arrow(x+1);return {inner,arrow,get count(){return count},set count(v){count=v}}}
    function late(x){const k='text '+x,big=12345678901234567890n;return typeof k+k.length+String(big+BigInt(x))+/a+/g.test('caa')+\`\${x}é\`+[1.5,-0][1]}
    var o='';for(let i=0;i<300;i++){const m=mk(i);o=m.inner(1)+','+m.arrow(0)+','+m.count;m.count=5;o+=m.count}
    for(let i=0;i<300;i++)late(i);o+late(3)+late.name+mk(1).inner.toString().length`,
  "late functions that throw": `
    function a(x){if(x===7){const e=new TypeError('seven');e.x=x;throw e}return x} function b(x){try{return a(x)+1}catch(e){return e.name+e.x+(e.stack.length>10)}finally{n++}}
    function c(x){return b(x)+a(x)} var n=0,o='';for(let i=0;i<300;i++){if(i%8!==7)o=c(i%8)} for(const x of [7,1]){try{o+=c(x)}catch(e){o+=e.message}} o+n`,
  "late functions of which only one is unique": `
    const make=(k)=>{let own=k;return {bump(d){own+=d;return own},read(){return own}}};const list=[make(1),make(2)];
    function run(i){return list[i&1].bump(i)+list[0].read()} var t=0;for(let i=0;i<400;i++)t+=run(i);list.push(make('x'));t+','+list[2].bump(1)+list[2].read()+run(3)`,
  "same words, other meaning": `
    var x='global';function f(){let x='outer';function g(){return x}return g} function h(){function g(){return x}return g}
    function k(){'use strict';return function(){return this}} function l(){return function(){return this}}
    var o='';for(let i=0;i<300;i++)o=f()()+h()()+(k()()===undefined)+(l()()===globalThis);o`,
  "strings that are not text": `
    function f(x){return x==='\\ud800'?1:x==='\\ud801'?2:x==='\\ufffd'?3:x==='é'?4:0} function g(){return '\\ud800'==='\\ud801'} 
    var o='';for(let i=0;i<300;i++)o+=f(['\\ud800','\\ud801','\\ufffd','é','z'][i%5]);o.slice(0,9)+g()+f(String.fromCharCode(0xd800))`,
  "names that are not text": `
    function h(o){return o['\\ud800']} for(let i=0;i<300;i++)h({a:i}); h({['\\ud800']:5,['\\ufffd']:6})`,
  "computed and odd names": `
    const y=Symbol('y');class K{#p=1;[y]=2;static #s=3;p(){return this.#p++}has(o){return #p in o}#m(){return this.#p}m(){return this.#m()}static s(){return K.#s}get [String(y)](){return 1}}
    function f(k){return k.p()+k[y]+k.m()+K.s()+k.has(k)+k.has({})} var o='';const k=new K;for(let i=0;i<300;i++)o=f(k);try{K.prototype.p.call({})}catch(e){o+=e.name} o`,
  "variables of async functions": [
    `var out=[];async function f(n){let c=0;const add=(x)=>{c+=x;return c};for(let i=0;i<n;i++){add(i);await null;add(1)}out.push(c);return add}
     async function g(){for(let i=0;i<40;i++){const add=await f(i%6);out.push(add(100))}for await(const x of [1,Promise.resolve(2)])out.push(x);try{await Promise.reject(new Error('no'))}catch(e){out.push(e.message)}finally{out.push('f')}}
     function count(a){let t=0;for(const x of a)t+=typeof x==='number'?x:x.length;return t} for(let i=0;i<200;i++)count([i,'a']);g().then(()=>out.push('done'));0`,
    "out.length+':'+out.slice(-12).join()+count(out)",
  ],
  "promises between calls": [
    `var log='';const p=(i)=>new Promise((yes,no)=>i%3?yes(i):no(new Error('e'+i)));function step(i){return p(i).then(v=>v*2,e=>e.message.length).finally(()=>{n++})}var n=0;
     for(let i=0;i<300;i++)step(i).then(v=>{t+=v});var t=0;Promise.all([1,p(2)]).then(v=>log+=v);Promise.allSettled([p(3)]).then(([r])=>log+=r.status);Promise.resolve().then(()=>log+='m');0`,
    "log+t+','+n",
  ],
  "generators that keep variables": `
    function* g(n){let c=0;const inc=()=>++c;for(let i=0;i<n;i++){inc();const got=yield [c,inc];if(got)c+=got}try{yield 'last'}finally{log+=c}}
    var log='';function run(n){let t=0;const it=g(n);let r=it.next();while(!r.done){if(typeof r.value==='string'){it.return();break}t+=r.value[0]+r.value[1]();r=it.next(2)}return t}
    var o=0;for(let i=0;i<200;i++)o+=run(i%7);o+log.slice(-20)`,
  // Three calls in a row use the same registers in memory, and the second has a loop.
  "registers of inlined loops": `
    class P{init(n,k){n.k=k;n.id=this.next();return n} next(){try{return ++this.count}catch(e){return e}} constructor(){this.count=0}
      list(all,k){let t=0;for(let i=0;i<all.length;i++){const e=all[i];if(e&&e.type==='cast')all[i]=this.convert(e);t+=this.next()}return this.inner(all,k,t)} convert(e){return e.of} inner(all,k,t){all.t=t;return all}
      body(n,k){n.body=this.next();for(const p of n.params)n.sum=(n.sum||0)+p.v;return n}
      arrow(n,all,k){this.init(n,k);n.params=this.list(all,true);this.body(n,true);return this.end(n,'arrow')} end(n,type){n.type=type;return n}}
    var o='',bad=0;const p=new P;for(let i=0;i<6000;i++){const n=p.arrow({k:0,id:0},[{type:'a',v:1},{type:'b',v:i&7},{type:'c',v:2}].slice(0,1+i%3),false);if(n.type!=='arrow'||!Array.isArray(n.params)||n.sum!==[1,1+(i&7),3+(i&7)][i%3])bad++}
    bad+':'+p.count`,
  // The cache of a site with several classes, before and after something changes a prototype.
  "methods of several classes": `
    class A{constructor(v){this.v=v} f(x){return this.v+x} g(){return 'a'}} class B{constructor(v){this.v=v} f(x){return this.v*x} g(){return 'b'}}
    class C{constructor(v){this.w=0;this.v=v} f(x){return x-this.v} g(){return 'c'}} class D extends A{constructor(v){super(v);this.d=1} g(){return 'd'}}
    const make=[(v)=>new A(v),(v)=>new B(v),(v)=>new C(v),(v)=>new D(v)],all=[];for(let i=0;i<64;i++)all.push(make[i%4](i));
    function two(o,x){return o.f(x)} function four(o){return o.g()} var t=0,s='';
    for(let r=0;r<40;r++){for(let i=0;i<64;i++){t+=two(all[i%4<2?i:i&~3],r);const l=four(all[i]);if(i<4&&r%13===0)s+=l}
      if(r>6&&r<16)for(let k=0;k<3;k++){Object.prototype['p'+r+k]=1;s+=four(all[k])[0];t+=two(all[1],1);delete Object.prototype['p'+r+k]}if(r===20)A.prototype.g=function(){return 'A'};if(r===26)Object.prototype.other=r;if(r===30){B.prototype.f=function(x){return x};delete Object.prototype.other}
      if(r===33){all[5]=Object.create({f(x){return 1},g(){return 'n'}});all[6]={f(x){return 2},g(){return 'o'}}}}
    s+=all.map(four).slice(0,8).join('');t+s`,
  // Compiled code has copies of variables that the recording saw written once. These writes are not
  // in the recording, or it cannot name them.
  "top-level variables that change": `
    var a=1,f=(x)=>x+1,n=0;let c=10;const k={v:3};globalThis.b=2;b=2;
    function ra(){return a+a} function rb(){return b+1} function rc(){let t=0;for(let i=0;i<3;i++)t+=c;return t} function rf(x){return f(x)} function rk(){return k.v+a} function rn(){n++;return n} function wa(v){globalThis.a=v;return a}
    var out='',t=0;const all=()=>{let s=0;for(const g of [ra,rb,rc,()=>rf(1),rk,rn])try{s+=g()}catch(e){out+=e.name[0]}return s};
    for(let i=0;i<900;i++){t+=all();if(i===200)globalThis.a=5;if(i===250)(0,eval)('a=7');if(i===300)(0,eval)('c=20');if(i===350)globalThis['f']=(x)=>x*2;if(i===400)delete globalThis.b;if(i===404)globalThis.b=8;
      if(i===450)Object.defineProperty(globalThis,'b',{get(){return 50},configurable:true});if(i===500)Object.defineProperty(globalThis,'b',{value:1,writable:true,configurable:true});if(i===550)Function('v','a=v')(9);if(i===600)k.v=4;if(i>650&&i<670)t+=wa(i);
      if(i===700)Object.assign(globalThis,{a:1,c:99,f:(x)=>-x});if(i===750)Reflect.set(globalThis,'a',2);if(i%100===0)out+=t+','}
    out+[a,b,c,n].join()`,
  "loose equality of objects": `
    const a={v:1},b={v:1},n=null,u=undefined,five={valueOf(){return 5}};
    function eq(x,y){return x==y} function ne(x,y){if(x!=y)return 1;return 0} function same(x,y){return x==y?'s':'d'}
    var o='',t=0;const plain=[a,b,n,u],odd=[a,five,5,'5',0,'',false,true,n,u,NaN,'[object Object]',Symbol.iterator,5n];
    for(let i=0;i<400;i++){const x=plain[i&3],y=plain[(i>>2)&3];t+=eq(x,y)+2*ne(x,y);if(i<16)o+=same(x,y)}
    for(const x of odd)for(const y of odd)o+=+eq(x,y)+ne(x,y);for(let i=0;i<40;i++)t+=ne(plain[i&3],a);o+t`,
  "arrays of a length": `
    function make(n){return new Array(n)} function none(){return new Array()} function plain(n){return Array(n)} function fill(n){const a=new Array(n);for(let i=0;i<n;i++)a[i]={i};return a}
    var o='',t=0;for(let i=0;i<300;i++){const a=make(i%7),b=none(),c=plain(i%5);b.push(i);a[2]=i;t+=a.length*100+b.length*10+c.length+(0 in a)+(2 in a)+fill(i%6).length}
    for(const n of [1.5,-1,4294967296,'3',null,undefined,true,4294967295,70000,{a:1}])for(const f of [make,plain])try{const a=f(n);o+=a.length+':'+typeof a[0]+','}catch(e){o+=e.name+','}
    class L extends Array{} const l=new L(3);o+=l.length+(l instanceof L)+Array.isArray(make(2))+Object.getPrototypeOf(make(1)).constructor.name;
    const real=Array;globalThis.Array=function(n){return {length:'mine'+n}};o+=make(3).length+none().length;globalThis.Array=real;o+=make(3).length;o+t`,
  // What compiled code found on a prototype, for each way in which it looks there.
  "prototypes that change later": `
    class P{get size(){return this.n} plus(x){return this.n+x}} class Q extends P{constructor(n){super();this.n=n}} class R extends P{constructor(n){super();this.k=0;this.n=n}}
    function Made(v){this.v=v;this.w=v+1} const objs=[];for(let i=0;i<8;i++)objs.push(i&1?new Q(i):new R(i));
    function get(o){return o.size} function call(o){return o.plus(1)} function has(o){return 'extra' in o} function text(s){return s.concat('!')} function make(v){return new Made(v)} function sum(o){return o.v+(o.w===undefined?1000:o.w)}
    var t=0,o='';const all=()=>{let s=0;for(const x of objs)s+=get(x)+call(x)+(has(x)?100:0);const m=make(3);s+=sum(m)+text('ab').length;return s};
    for(let i=0;i<900;i++){t+=all();if(i%60===0)o+=all()+',';
      if(i===200)Object.defineProperty(P.prototype,'size',{get(){return 7},configurable:true});if(i===250)P.prototype.plus=function(x){return x*2};if(i===300)Object.prototype.extra=1;if(i===350)delete Object.prototype.extra;
      if(i===400)String.prototype.concat=function(){return 'four'};if(i===450)Object.defineProperty(Made.prototype,'w',{set(v){this.seen=v},get(){return this.seen*10},configurable:true});if(i===550)delete Made.prototype.w;
      if(i===600)Q.prototype.plus=function(){return -5};if(i===650)Object.setPrototypeOf(Q.prototype,{get size(){return 70}});if(i===700)Object.setPrototypeOf(objs[0],{size:1,plus(){return 2}});if(i===750)Object.defineProperty(Object.prototype,'v',{set(){},configurable:true});if(i===800)delete Object.prototype.v}
    o+t`,
  // For BITS with 0xFFC or 0xFFD at the top: half of the functions only hand on their calls.
  "captured parameters of refused functions": `
    function f(a,b){const g=()=>a+b,h=(v)=>{a=v};let s=g();h(5);return s+g()+a}
    function pick(o,k,d){const has=()=>k in o;return has()?o[k]:d()} function each(l,fn){for(let i=0;i<l.length;i++)fn(l[i],i,l)}
    function copy(to,from,self){each(Object.keys(from),(k)=>{to[k]=self?self+from[k]:from[k]});return to}
    function run(n){let t=0;for(let i=0;i<n;i++)t+=f(i,2)+f(i*2,3)+pick({a:i},i&1?'a':'b',()=>7);return t}
    let o='';for(let k=0;k<6;k++)o+=run(k*9)+JSON.stringify(copy({z:k},{a:k,b:2},k&1&&'s'))+',';o`,
  "sums and shifts of doubles": `
    const odd=[0,-0,1,-1,.5,-1.5,2147483647,2147483648,4294967295,4294967296,-2147483648,-2147483649,9007199254740991,9007199254740993,-9007199254740992,9223372036854775807,9223372036854775808,-9223372036854775808,-9223372036854777856,1e19,-1e25,1.7e308,-1.7e308,NaN,Infinity,-Infinity,5e-324,6442450944.75];
    function add(a,b){return a+b|0} function sub(a,b){return a-b|0} function low(a,b){return (a+b)&65535} function plus(a){return a+4294967290|0}
    function and(a,b){return a&b} function xor(a){return a^-1} function shl(a,b){return a<<b} function sar(a,b){return a>>b}
    function shr(a,b){return a>>>b} function shr0(a){return a>>>0} function shr1(a){return a>>>1} function next(s){return (s*1103515245+12345>>>0)} function xorshift(x){x^=x<<13;x^=x>>>17;x^=x<<5;return x>>>0}
    let o='',t=0;for(let i=0;i<300;i++){const a=odd[i%7+5],b=odd[i%5];t+=add(a,b)+sub(a,b)+low(a,b)+plus(b)+and(a,b)+xor(a)+shl(a,i)+sar(a,i)+shr(a,i)+shr0(b)+shr1(a)}
    let s=1,x=7;for(let i=0;i<200;i++){s=next(s);x=xorshift(x);t+=s%1000+x%1000}
    for(const a of odd)for(const b of odd){const r=[add(a,b),sub(a,b),low(a,b),plus(a),and(a,b),xor(a),shl(a,b),sar(a,b),shr(a,b),shr0(a),shr1(a),next(a),xorshift(a)];t=(t*31+r.reduce((p,q)=>p*7%1000003+q%1000003,1))%1000000007;if(a===odd[8])o+=r.join(' ')+';'}o+t`,
  "a property that only some have": `
    class A{constructor(v){this.v=v}} class B{constructor(v){this.v=v;this.mark=0}} class C{constructor(v){this.a=1;this.b=2;this.c=3;this.d=4;this.e=5;this.f=6;this.g=7;this.h=8;this.v=v}} class D{constructor(v){this.x=v;this.mark=-1;this.v=v}}
    function set(o,m){o.mark=m;return o.mark+o.v} const make=[(v)=>new A(v),(v)=>new B(v),(v)=>new C(v),(v)=>new D(v)];let t=0,o='';const kept=[];
    for(let i=0;i<600;i++){const x=make[i&3](i);t+=set(x,i)+set(x,{valueOf(){return i}});if(i%97===0)kept.push(x)}
    for(const odd of [Object.freeze(new A(1)),Object.freeze(new B(2)),Object.preventExtensions(new A(3)),Object.create({set mark(v){this.seen=v},get mark(){return 'g'+this.seen},v:1}),Object.defineProperty(new A(5),'mark',{value:9}),{v:6},[7]]){let r;try{r=set(odd,3)}catch(e){r=e.name}o+=r+Object.keys(odd).join()+';'}
    Object.defineProperty(A.prototype,'mark',{set(v){this.hidden=v},get(){return 1000},configurable:true});const late=new A(1);o+=set(late,5)+Object.keys(late).join();delete A.prototype.mark;o+=set(new A(1),5);
    o+kept.map((k)=>Object.keys(k).join()+k.mark).join('|')+t`,
  "one constructor for many classes": `
    function Node(type){this.type=type;this.start=1;this.extra=null} function klass(name,mark){function K(v){Node.call(this,name);this.v=v} K.prototype=Object.create(Node.prototype);K.prototype.constructor=K;K.prototype.name=name+mark;return K}
    const all=[];for(let i=0;i<11;i++)all.push(klass('k'+i,i));let t=0,o='';const run=(n)=>{for(let i=0;i<n;i++){const x=new all[i%all.length](i);t+=x.start+x.v+x.type.length+x.name.length+Object.keys(x).length}};run(700);
    Object.defineProperty(all[4].prototype,'extra',{set(v){this.caught=v},get(){return 'mine'},configurable:true});Object.defineProperty(all[7].prototype,'start',{value:50,writable:false,configurable:true});run(110);o+=Object.keys(new all[4](1)).join()+new all[4](1).extra+new all[7](1).start+Object.keys(new all[7](1)).join();
    delete all[4].prototype.extra;delete all[7].prototype.start;run(110);o+Object.keys(new all[4](1)).join()+new all[7](1).start+t`,
  "places in stack traces": `
    function a(o){return 1+b(o)} function b(o){const x=o.v;return x+c(o)} function c(o){if(o.bad)return o.none.gone;return o.v}
    var t=0;for(let i=0;i<300;i++)t+=a({v:i,bad:false});
    try{a({v:1,bad:true})}catch(e){t+=[...e.stack.matchAll(/at (\\w+) \\([^)]*?:(\\d+:\\d+)\\)/g)].slice(0,3).map(m=>m[1]+m[2]).join()} t`,
  "places of errors with a text": `
    function a(x){return b(x)+1} function b(x){try{if(x<0)throw 1}catch{throw new Error('neg '+x)}return x} function c(x){let e;try{a(x)}catch(f){e=f}return e}
    var t=0;for(let i=0;i<300;i++)t+=a(i);const e=c(-1);
    t+=[...e.stack.matchAll(/at (\\w+) \\([^)]*?:(\\d+:\\d+)\\)/g)].slice(0,3).map(m=>m[1]+m[2]).join()+e.message;t`,
  "values that built-ins pass on when page code throws them": `
    const bad={toJSON(){throw 7},toString(){throw 8}}, exec=Function.prototype.call.bind(RegExp.prototype.exec);
    function json(v){try{return JSON.stringify(v)}catch(e){return e}} function inner(v){return JSON.stringify(v).length} function outer(v){try{return inner(v)}catch(e){return e}}
    function bound(v){try{return exec(/x/,v)===null}catch(e){return e}} function last(v){let n=0;try{n=[v].map(String)}catch(e){n=e}finally{n+='!'}return n}
    let o='';for(let i=0;i<200;i++)o=json(i)+outer('a')+bound('y')+last(i);for(const v of [bad,1])o+=','+[json(v),outer(v),bound(v),last(v)];o`,
  // Vue's `defineReactive` is like `two`. `big` is too long to be inlined, and `rec` calls itself.
  "number of arguments": `
    function two(a,b){a=a||1;return arguments.length===2?a+b:arguments.length} const none=function(){return arguments.length};
    function rec(n){if(arguments.length>1)return arguments.length*100+n;return n>0?rec(n-1)+rec(n,n,n):0}
    function big(a,b){let s=arguments.length,i=0;try{for(;i<3;i++){switch(i){case 0:s+=a|0;break;case 1:s+=b|0;break;default:s*=2}if(s>1e6)throw s;if(s<0)s=-s;s=s*3+i;s^=5;s=(s<<1)-(s>>1)}}catch(e){s=0}return s+arguments.length}
    class P{constructor(x){this.n=arguments.length;this.x=x} m(){return arguments.length*10} get g(){return arguments.length} set g(v){this.n+=arguments.length} static s(){return arguments.length}}
    const o={f(a){return arguments.length},h:none,k:big}, bound=two.bind(null,5), list=[1,2,3], ways=[none,two,big,(a)=>7,P.s];
    function run(i){let t=two()+two(i)+two(i,3)+two(i,3,4)+two(i,3,4,5,6,7,8,9,10,11,12);t+=none()+none(1)+none(1,2,3)+rec(i%4)+big()+big(i)+big(i,2)+big(i,2,3,4);
      t+=o.f()+o.f(1,2)+o.h(1,2,3)+o.k(i,1,2)+bound()+bound(1)+bound(1,2)+two.call(null,1)+two.apply(null,[1,2])+big.call(o,i,1,2)+big.apply(o,[i,1,2,3]);
      const p=new P(i),q=new P,r=new P(1,2,3);p.g=4;t+=p.n+q.n+r.n+p.m()+p.m(1,2)+p.g+P.s(1,i);t+=ways[i%5](1,2,i)+ways[(i>>2)%5](i);
      for(const x of list.map(none).concat(list.map(big),list.filter(none)))t+=x;list.forEach(two);t+=[3,1,2].sort(function(a,b){return arguments.length-2+a-b})[0];return t}
    let t=0;for(let i=0;i<400;i++)t+=run(i%7);t+','+run(1)+run('b'.length)+none(...Array(300))+big(...Array(40))`,
  "arguments by position": `
    function at(){return arguments[0]} function second(a){return arguments[1]} function pick(i){return arguments[i+1]} const cap=function(a,b){return [1].map(()=>a+arguments0)[0]};var arguments0=1;
    function sum(){let s=0;for(let i=0;i<arguments.length;i++)s+=arguments[i];return s} function join(sep){let s='';for(let i=1;i<arguments.length;i++)s+=(i>1?sep:'')+arguments[i];return s}
    function make(a,b){const get=()=>a+':'+b;return get()+arguments[0]+arguments[1]+arguments[2]+arguments.length}
    function first(){for(let i=0;i<arguments.length;i++){const x=arguments[i];if(x!==undefined&&x!==null)return {x,n:arguments.length}}return null}
    function objs(a){const k=[];for(let i=0;i<30;i++)k.push({i});let s=0;for(let i=arguments.length-1;i>=0;i--)s=s*7+arguments[i].v;return s+k.length+arguments[0].v}
    function long(a,b){let s=0;try{for(let k=0;k<arguments.length;k++){let v=arguments[k];if(typeof v==='string')s+=v.length;else if(v>100)s-=v;else if(v<0)s+=1;else s+=v*k;s=s*2%1000003}s+=arguments[1]|0;s+=arguments[3]|0}catch(e){s=-1}return s}
    class Q{constructor(){this.s=0;for(let i=0;i<arguments.length;i++)this.s+=arguments[i]} add(x){for(let i=0;i<arguments.length;i++)this.s+=arguments[i]*x;return this}}
    const m={sum,join,long}, bound=sum.bind(null,1,2);
    function run(i){let o=[at(),at(i),at(i,2),second(1),second(1,i),second(1,i,3),pick(0),pick(0,i),pick(1,2,i),pick(2,i),pick(-1,i),sum(),sum(i),sum(1,2,3,4,5,6,7,i),sum(1,2,3,4,5,6,7,8,9,i),
        join('-'),join('-',i),join('-',1,i,'x'),make(i),make(i,2),make(i,2,3),make(1,2,3,4,5,6,7,8,9),first(null,undefined,i).x,first(null),objs({v:i}),objs({v:1},{v:i},{v:3})].join();
      o+=[long(i),long(i,2),long(i,200,'abc',-4,5),long(...Array(20).fill(i)),new Q(1,i,3).add(2,i).s,new Q().add(i).s,bound(),bound(i),bound(i,4,5),m.sum(i,i),m.long(1,2,i),sum.call(null,i,1),sum.apply(m,[i,2,3]),join.call(m,'+',i,2),long.call(0,1,i,3,4)].join();
      o+=[3,4].map(sum)+[5].map(second)+[6].map(at);return o}
    let n=0,o='';for(let i=0;i<300;i++){o=run(i%5);n=(n*31+o.length)|0} o+=n+run(9);
    function odd(k){return arguments[k]} let z='';for(let i=0;i<300;i++)z=odd(0)+odd(1,i);for(const k of ['length','0',1.5,-1,'x',5,null,undefined])z+=','+odd(k,2);
    Object.prototype[4]='four';z+=odd(4)+odd(4,1,2,3,'own')+sum(1,2)+second(1);function far(){return arguments[4]}for(let i=0;i<300;i++)far(1);z+=far(1)+far(1,2,3,4,5);delete Object.prototype[4];z+=odd(4)+far(1);
    Object.defineProperty(Object.prototype,'6',{get(){this[0]='changed';return 'six'},configurable:true});function twice(){return arguments[6]+arguments[0]}for(let i=0;i<300;i++)twice(1,2,3,4,5,6,7);z+=twice(1,2)+twice(1,2,3,4,5,6,7);delete Object.prototype[6];o+z`,
  "arguments and what comes after a fallback": `
    function f(a){const n=arguments.length;let s=0;for(let i=0;i<n;i++){const v=arguments[i];s+=typeof v==='object'?v.x:v}return s+'/'+arguments.length+(a===undefined?'u':'')}
    function g(){const o={};for(let i=0;i<arguments.length;i+=2)o[arguments[i]]=arguments[i+1];return o} function h(a,b){if(a>b)return h(b,a,arguments[0]);if(arguments.length===3&&arguments[2].bad)throw arguments;return arguments[arguments.length-1]}
    function outer(x){return f(x,x)+f(x)+f()+f(1,2,3,x)} let t='';
    for(let i=0;i<300;i++)t=outer(i)+JSON.stringify(g('a',i,'b',2))+h(i,5)+h(5,i);
    t+=outer({x:1})+outer('s')+outer(1.5)+outer(null===0)+JSON.stringify(g('a',1,'b',g('c',2),'d'))+h('b','a');for(let i=0;i<100;i++)t+=f({x:i,y:1})+f({z:1},i,{x:{}});t`,
  "arguments passed on": `
    function target(a,b,c){return [this&&this.n,a,b,c,arguments.length].join('/')} function plain(a,b){return a+'+'+b} const strict=function(a){'use strict';return (this===undefined)+':'+a};
    function wrap(f,self){return function(){return f.apply(self,arguments)}} function two(f){return function(a,b){return f.apply(this,arguments)+a}}
    const o={n:7,m:two(target),p:two(plain),s:wrap(strict),t(...r){return plain.apply(this,r)}}; const w=wrap(target,o), wp=wrap(plain,null), wm=wrap(Math.max,null), ws=wrap(strict), wj=wrap([].concat,[0]);
    function rec(n){if(n<=0)return arguments.length;return rec.apply(null,[n-1,...arguments].slice(0,6))+n}
    function twice(){return plain.apply(1,arguments)+'|'+target.apply(o,arguments)}
    function poly(f){return f.apply(o,arguments)} const fs=[target,plain,strict,Math.min,wm];
    function caught(){try{return bad.apply(this,arguments)}catch(e){return e.name||e}} let bad=function(x){if(x>5)throw x;return x};
    function own(x){return x.apply(o,arguments)}
    function objs(){return hold.apply(null,arguments)} function hold(a,b){const k=[];for(let i=0;i<20;i++)k.push({i});return a.v+b.v+k.length}
    class K{constructor(){this.a=init.apply(this,arguments)}} function init(a,b){this.b=b;return a}
    class B{constructor(...a){this.a=a.length+a.join()}} class D extends B{constructor(){super(...arguments);this.d=arguments.length}}
    let out='',h=0; function run(i){let r=[w(),w(i),w(i,2),w(i,2,3),w(1,2,3,4,i),wp(i),wp(i,1),wp(i,1,2),wm(i),wm(i,5,2),wm(),ws(i),wj(i,[1]).join(),o.m(i,2,3),o.m(i),o.p(i,1),o.s(i),o.t(i,4),rec(i%4),twice(i,2,3),caught(i),objs({v:i},{v:1}),new K(i,2).a+new K(i,2).b,new D(1,i).a+new D(i).d].join(';'); r+=fs.map(f=>{try{return poly(f,i)}catch(e){return e.name}}).join();return r}
    for(let i=0;i<400;i++){out=run(i%9);h=(h*31+out.length)|0}
    out+=h+run(3); bad=null;out+=caught(1);bad={apply(t,a){return a.length+':'+Array.isArray(a)+a[0]}};out+=caught(4,5);bad=function(){return arguments.length};out+=caught(1,2,3)+wm(...Array(40).fill(3))+w(...Array(20).fill(1))+twice(...Array(12).fill('x'));
    function gone(){const a=[];a.push(noapply.apply(0,arguments));a.push(noapply.apply(0,arguments));return a.join()} let noapply=plain;for(let i=0;i<300;i++)gone(i,1);
    noapply={apply(t,a){this.last??=a;a[0]=(a[0]|0)+1;return a[0]+(this.last===a)}};out+=gone(5,6)+gone(1);const save=Function.prototype.apply;Function.prototype.apply=function(t,a){return 'mine'+a.length};out+=wp(1,2)+o.m(1,2,3)+gone(1);Function.prototype.apply=save;out+=wp(1,2);
    class C{} noapply=C;try{gone(1)}catch(e){out+=e.name} out`,
  "arguments in an object or an array": `
    function slice(){return Array.prototype.slice.call(arguments,1).join()} function pass(){return last(arguments)} function last(a){return a.length?a[a.length-1]:'none'}
    function rest(...r){return r.length+r.join()} function rest2(a,b,...r){r.push(a);return r.length+':'+r.join()+b} const arrow=(a,...r)=>[a,r.length,...r].join('.');
    function mapped(a,b){arguments[0]=a+1;b=9;return a+'/'+arguments[1]+'/'+arguments.length+last(arguments)} function strict(a,b){'use strict';arguments[0]=5;b=8;return a+'/'+arguments[1]+last(arguments)}
    function inner(a){const f=()=>arguments[0]+arguments.length;a=a+1;return f()} function loop(){let s='';for(const x of arguments)s+=x+',';return s} function keys(){return Object.keys(arguments).join()+[...arguments].length}
    function both(a,...r){return arguments.length+':'+r.length+a+arguments[r.length]} function deflt(a=4,b=a+1,...r){return a+b+r.length} function des({x},[y],...r){return x+y+r.join()}
    function big(a){let k=[];for(let i=0;i<30;i++)k.push({i});let s=0;for(let i=0;i<arguments.length;i++)s+=arguments[i].v;return s+k.length+Array.from(arguments).length}
    function capt(a,...r){return [1,2].map(x=>x+r.length+a).join()} function mix(){const n=arguments.length;return n>1?rest.apply(null,arguments):rest(...arguments)}
    function deep(n,...r){return n>0?deep(n-1,n,...r)+r.length:r.join()} class Q{constructor(...a){this.a=a} add(...b){this.a=this.a.concat(b);return this} static of(){return new Q(...arguments)}}
    function hot(a,b){let s=0;try{for(let k=0;k<4;k++){switch(k){case 0:s+=a|0;break;case 1:s+=b|0;break;default:s*=2}if(s<0)s=-s;s=s*3+k;s^=5}}catch(e){s=0}return s+[].slice.call(arguments).length}
    let out='',h=0;function run(i){return [slice(),slice(i),slice(i,2,3),pass(),pass(i),pass(1,2,3,4,5,6,7,8,9,10,11,i),rest(),rest(i),rest(1,i,3),rest2(),rest2(i),rest2(i,1,2,3),arrow(i),arrow(1,2,i),mapped(i,2),mapped(i),mapped(i,2,3),strict(i,2),strict(i),inner(i),inner(i,1),loop(i,1,'x'),loop(),keys(i,1),both(i,1,2),both(i),
     deflt(),deflt(i),deflt(i,2,3,4),des({x:i},[2],3,4),big({v:i},{v:2}),big({v:i}),capt(i,1,2),mix(i),mix(i,1,2),deep(i%5),Q.of(i,2).add(3,i).a.join(),new Q().add(i).a.length,hot(i),hot(i,2,3),[5,6].map(slice).join('-'),[5,6].map((...a)=>a.length).join(),rest.call(1,2,i),rest.apply(1,[i,2]),pass.bind(1,2)(i)].join(';')}
    for(let i=0;i<400;i++){out=run(i%9);h=(h*31+out.length)|0} out+=h+run('s')+run(1.5)+rest(...Array(60).fill(1)).length+pass(...Array(300).fill(2))+mapped({valueOf(){return 3}},1);out`,
  "spread, super and private names": `
    function sum(...a){let s=0;for(const x of a)s+=x;return s+':'+a.length} function two(a,b){return this?this.v+a+b:a+'-'+b} const o={v:5,two,get m(){return this.two}};
    function calls(i,a){const k={i};return [sum(...a),sum(i,...a,...'12'),two.call(o,...a),o.two(...a),o.m(...a),o?.two(...a),Math.max(...a,i),k.i].join()}
    function lists(i,a){const k=[i];return [...a].length+[i,...a,...new Set([i,i])].join('')+[...'hé'].length+[...a,...a].length+k[0]} function gen(i){return [...(function*(){yield i;yield i+1})()].join()}
    class A{constructor(...a){this.a=a.length;this.s=a.join('')} name(x){return 'A'+x+this.a} get g(){return this.s} static of(...a){return new this(...a)} static n(){return 'n'}}
    class B extends A{#p=1;#q;static #c=0;name(x){return super.name(x)+'B'} get g(){return super.g+'g'} key(k){return super[k](k)} put(v){super.z=v;super['y'+v]=v;return this.z+this['y'+v]} static n(){return super.n()+'b'}
      up(){this.#p++;this.#q=this.#p*2;B.#c++;return this.#p+this.#q+this.#m()} #m(){return this.#p&1?'odd':'even'} get #h(){return this.#q} set #h(v){this.#q=v+1} acc(v){this.#h=v;return this.#h} static has(x){return #p in x} late(){return ()=>super.name('l')}}
    const made=new B(1,2); function supers(i){const b=i&1?B.of(i,2,3):made;return [b.name(i),b.g,b.key('name'),b.put(i),B.n(),b.up(),b.acc(i),B.has(b),B.has(o),b.late()()].join()}
    function mixin(P,i){return class extends P{f(){return i+(super.name?super.name(1):'')} static k=i;w=i}} function mixes(i){const M=mixin(i&1?A:Object,i),m=new M(i);return m.f()+M.k+m.w}
    const lit={__proto__:{hi(){return 'hi'+this.t}},t:3,hi(){return super.hi()+'!'}}; function tag(t,...v){return t.raw.length+v.join()+(tag.last===(tag.last=t))} function tags(i){return tag\`a\${i}b\${i}\`}
    function pattern(v,i){const {a=i,...r}=v;return a+Object.keys(r).join()} function obj(v){let {x}=v;return x} class T{constructor(v){this.v=v} m(f,...a){return f.apply(this,[...a,this.v])}}
    function caught(f){try{return f()}catch(e){return e.name}} const no=null,bad={*[Symbol.iterator](){yield 1;throw new RangeError}};
    let out='',h=0;function run(i){const a=[i,i+1];return [calls(i,a),lists(i,a),gen(i),supers(i),mixes(i),lit.hi(),tags(i),pattern({a:i&1?i:undefined,b:1,c:2},i),obj({x:i}),new T(i).m(sum,1,2),new Date(...[2020,i,3]).getMonth(),new A(...a,...a).s].join(';')}
    for(let i=0;i<400;i++){out=run(i%9);h=(h*31+out.length)|0} for(let i=0;i<300;i++)h+=caught(()=>sum(...[i])).length;
    out+=h+run(3)+[()=>sum(...no),()=>sum(...bad),()=>no(...[1]),()=>[...5],()=>obj(null),()=>B.prototype.up.call({}),()=>B.has(1),()=>new no(...[1]),()=>new sum.call(...[1])].map(caught).join();
    out+=sum(...Array(300).fill(1))+[...Array(300).keys()].length+calls(1,[,2]);A.prototype.name=function(){return 'new'};out+=supers(1)+supers(2);Array.prototype[Symbol.iterator]=function*(){yield 7};out+=calls(1,[1,2])+lists(1,[1]);out`,
  // The empty name on an object without properties once was the key of an empty place in a cache.
  "own property with an empty name": `
    var o={},name='',bare=Object.create(null); function has(x,n){return x.hasOwnProperty(n)} function own(x,n){return Object.hasOwn(x,n)} function read(x){return x['']} function get(x,n){return x[n]} function is(x,n){return n in x}
    const many=[{},bare,{a:1},{b:1},{c:1},{d:1},{e:1},{f:1},{'':2},{a:1,'':3},[],Object.create({'':4})];
    var s='';for(let i=0;i<400;i++){s=[has(o,name),own(o,name),read(o),get(o,name),is(o,name),own(bare,name),read(bare),get(bare,name)].join();const x=many[i%12];s+=[read(x),get(x,''),own(x,''),is(x,'')]}
    for(const x of many)s+=[read(x),get(x,name),own(x,name),is(x,name)]+'.';s`,
  "fallback in a constructor that has read this": `
    function Big(n){var x=this;if(!(x instanceof Big))return new Big();n&&0;x.constructor=Big} const P=Big.prototype={};
    P.div=function(y){var B=this.constructor,b=new B(y);return b}; function Early(n){this.n=n;if(n&1)return;for(let i=0;i<2;i++)n+=i;n>5?0:1;Early.last=n}
    function Two(n){const t=this;t.a=n?1:2;const f=new Early(n);if(n>3){t.b=f.n}else{t.c=f}return n===7?f:n}
    var o='';for(let i=0;i<400;i++){const r=Big().div(i%9),e=new Early(i%8),t=new Two(i%8);if(!(r instanceof Big)||e.n!==i%8)o+=i+typeof r+typeof e;if(!(t instanceof (i%8===7?Early:Two)))o+=i+typeof t} o+Object.keys(new Two(5))+Object.keys(new Big().div(1))`,
  // Each store has its own value, or the next object in a cell that was freed too early would pass.
  "new values in old objects": `
    function inline(o,v){o.a={v}} function outside(o,v){o.k9={v}} function element(a,i,v){a[i]={v}} function named(o,k,v){o[k]={v}} function add(o,v){o.extra={v}}
    const variable=()=>{let x={v:-1};return {set(v){x={v}},get(){return x}}}; const one=(()=>{let x={v:-1};return {set(v){x={v}},get(){return x}}})(), some=[1,2,3].map(variable);
    function wide(){return {k0:0,k1:1,k2:2,k3:3,k4:4,k5:5,k6:6,k7:7,k8:8,k9:9,k10:10}}
    function junk(n){let k=null;for(let i=0;i<n;i++)k={v:-2,i,k:null};return k.i}
    const old=[];for(let i=0;i<40;i++)old.push({o:{a:null},w:wide(),l:['a',null,'b'],n:{x:0,y:0},p:{q:i}});
    const bad=[0,0,0,0,0,0,0];for(let r=0;r<80;r++){junk(400);const t=old[r%40],k=r&2?'x':'y',v=r*10;
      switch(r%4){case 0:inline(t.o,v);junk(9);break;case 1:outside(t.w,v+1);junk(9);break;case 2:element(t.l,1,v+2);junk(9);break;default:named(t.n,k,v+3);junk(9)}
      inline(t.o,v);outside(t.w,v+1);element(t.l,1,v+2);named(t.n,k,v+3);if(r<40)add(t.p,v+4);one.set(v+5);some[r%3].set(v+6);
      junk(400+r*61);
      [t.o.a,t.w.k9,t.l[1],t.n[k],t.p.extra,one.get(),some[r%3].get()].forEach((x,i)=>{if(!x||x.v!==(i===4?r%40*10:v)+i)bad[i]++})}
    bad.join()`,
  // More targets than a site remembers, so compiled code finds the function when it gets there.
  "sites with many targets": `
    const seen=[];function note(x){seen.push(typeof x==='object'&&x?'o':String(x));return seen.length%7}
    function sloppy(a){return (this===globalThis?'g':typeof this)+a} function strict(a){'use strict';return (this===undefined?'u':this===null?'n':typeof this)+a}
    const maker=(k)=>function(a,b){return k+a+(b===undefined?'-':b)}, many=[1,2,3].map(maker), arrow=(a,b,c)=>[a,b,c].join('/');
    function count(a){return arguments.length+':'+a} function third(){return arguments[2]} function none(){return 'none'} function deep(n){return n?1+go(deep,n-1):0}
    function thrower(a){if(a===13)throw {a};return a} function junk(a){let k=null;for(let i=0;i<40;i++)k={i,k:k&&k.i};return k.i+a} class C{constructor(){this.c=1}} function* gen(a){yield a;yield a+1}
    async function later(a){return a} function opt(a={x:3},...r){return a.x+r.length} function news(a){return new.target===undefined?'plain'+a:0}
    const list=[sloppy,strict,...many,arrow,count,third,none,junk,note,Math.abs,String,maker(9),sloppy.bind(5,1),news,opt,(x)=>x&&x.v,{f(a){return 'm'+a}}.f];
    function go(f,...a){return f(...a)} function one(f,a){return f(a)} function two(f,a,b){return f(a,b)} function five(f){return f(1,2,3,4,5)} function zero(f){return f()}
    function on(o,a){return o.m(a)} function fresh(f,a){const o={v:a},r=f(o),s=o.v;return s===a&&r!==undefined} function via(f,t,a){return f.call(t,a)} function bare(f){return f.call()} function apply(f,a){return f.apply(a,[a])}
    const objects=list.map((m,i)=>({m,i})).concat(list.map((m)=>{const o={x:1,m};return o})), show=(v)=>typeof v==='object'?JSON.stringify(v):String(v); let o='';
    for(let r=0;r<120;r++){o='';for(let i=0;i<list.length;i++){const f=list[i];o+=[one(f,r%5),two(f,r%3,'b'),five(f),zero(f),on(objects[i],r),on(objects[i+list.length],r),fresh(f,r),via(f,null,1),via(f,r&1?'s':undefined,2),via(f,{},3),via(f,7,4),bare(f),apply(f,1)].map(show).join()+';'}seen.length=0}
    const tries=[C,gen,later,null,undefined,1,'x',{},new Proxy(sloppy,{}),new Proxy(sloppy,{apply(){return 'trap'}}),async()=>1,/x/,Symbol.iterator,thrower];
    for(const t of tries)for(const f of [one,two,via,(g)=>g()])try{const r=f(t,13,14);o+=(r&&typeof r.next==='function'?r.next().value:r&&r.then?'promise':show(r))+' '}catch(e){o+=(e instanceof TypeError?e.message:show(e))+' '}
    for(let i=0;i<200;i++)o+=one(deep,i%9);o+one(deep,400)`,
  "exceptions and traces through sites with many targets": `
    function a1(x){return x.p.q} function a2(x){if(x.bad)throw new Error('two');return 2} function a3(x){try{return x.bad?run(a2,x):3}catch(e){return e.message+x.n}finally{x.n++}} function a4(x){return x.n} function a5(x){let k;for(let i=0;i<9;i++)k={i};return k.i}
    function a6(x){return run(a1,x)+1} const list=[a1,a2,a3,a4,a5,a6];function run(f,x){return f(x)} function outer(f,x){try{return run(f,x)}catch(e){return e.message}} function line(f,x){try{run(f,x)}catch(e){return [...e.stack.matchAll(/at (\\w+) \\([^)]*?:(\\d+:\\d+)\\)/g)].slice(0,3).map(m=>m[1]+m[2]).join()}}
    let s='';for(let i=0;i<600;i++){const x={n:i,bad:i>500&&i%5===0,p:{q:i%3}};s+=outer(list[i%6],x)+x.n}
    for(const f of list)s+=outer(f,{n:1,bad:true})+outer(f,{n:1,bad:true,p:{q:1}})+line(f,{bad:true});s`,
  "compound element updates": `
    function inc(a,i){return a[i]++} function add(a,i,v){return a[i]+=v} function pre(a,i){return ++a[i]}
    const ints=[1,2,3,4], floats=[1.5,2.5,3.5], boxed=[1,'x',3,{}], u16=new Uint16Array(4), obj={a:1,b:2}, dict=Object.create(null); dict.a=5; dict.b=6;
    let out=''; for(let i=0;i<300;i++){const k=i&3; out=[inc(ints,k),add(ints,k,2),pre(floats,i%3),inc(boxed,k&2),add(u16,k,3),inc(obj,k&1?'a':'b'),add(dict,k&1?'a':'b',1)].join()}
    const key={toString(){return 'a'}};
    const o2={a:10,b:20}; for(let i=0;i<10;i++)out+=','+add(o2,key,5);
    let nulls=0; try{inc(null,{toString(){nulls++;return 'a'}})}catch(e){out+='|'+e.name+nulls}
    const hole=[1,,3]; out+='|'+inc(hole,1)+','+hole[1]+','+add(ints,9,2);
    const log=[]; const p=new Proxy({a:7},{get(t,k){log.push('g:'+String(k));return t[k]},set(t,k,v){log.push('s:'+String(k)+'='+v);t[k]=v;return true}});
    out+='|'+add(p,key,3)+':'+log.join(); out+='|'+ints.join()+':'+u16.join()+':'+o2.a+','+o2.b`,
  "packed integer and double arrays": `
    function sumI(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s}
    function sumF(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s}
    function sumPoly(a){let s=0;for(let i=0;i<a.length;i++)s+=a[i];return s}
    function sumAny(a){let s='';for(let i=0;i<a.length;i++)s+=a[i];return s}
    function writeI(a,i,v){a[i]=v} function writeF(a,i,v){a[i]=v}
    function readOut(a,i){return a[i]}
    const ai=[1,2,3,4,5,6,7,8], af=[1.5,-0.5,2.25,4.0,0.0,-0.0,3.5,8.5], av=[1,'a',true,null];
    let o=''; for(let r=0;r<200;r++){
      writeI(ai,r&7,(r*3)|0); writeF(af,r&7,(r&1)?(r+0.5):-0);
      o=[sumI(ai),sumF(af),sumPoly(r&1?ai:af),sumAny(r%3===0?ai:r%3===1?af:av),readOut(ai,r%10),readOut(af,r%10)].join(',');
    }
    const nz=[0.5,1.5]; writeF(nz,0,-0); writeF(nz,1,NaN);
    o+='|'+Object.is(nz[0],-0)+','+Number.isNaN(nz[1]);
    const promo=[1,2,3]; writeI(promo,1,1.5); writeI(promo,2,'s');
    const promoF=[1.5,2.5]; writeF(promoF,1,'z');
    const sp=[]; sp[20000]=7;
    const pushed=[]; for(let i=0;i<30;i++)pushed.push(i); const popped=[pushed.pop(),pushed.pop()];
    const pushedF=[]; for(let i=0;i<20;i++)pushedF.push(i+0.5); popped.push(pushedF.pop());
    o+='|'+promo.join()+';'+promoF.join()+';'+sumPoly(sp)+';'+sumI([])+';'+readOut([],0)+';'+sumI(pushed)+';'+sumF(pushedF)+';'+popped.join(); o`,
  "typed array reads writes and lengths": `
    const sumI8 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-3;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumU8 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-3;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumUC = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-3;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumI16 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-3;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumU16 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-3;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumI32 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-3;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumU32 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=0x7ffffffd+i*m;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumF32 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-1.5;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const sumF64 = (a,m)=>{let s=0;for(let i=0;i<a.length;i++)a[i]=i*m-0.5;for(let i=0;i<a.length;i++)s+=a[i];return s};
    const readOut = (a,i) => a[i];
    const writeOut = (a,i,v) => { a[i] = v; return a[i]; };
    const getLen = (a) => a.length;
    const aliasStep = (a8, a32, r) => { a32[0] = 0x12345678 + r; a8[1] = 0xAB; return a32[0]; };
    const i8 = new Int8Array(8), u8 = new Uint8Array(8), uc = new Uint8ClampedArray(8);
    const i16 = new Int16Array(8), u16 = new Uint16Array(8), i32 = new Int32Array(8);
    const u32 = new Uint32Array(8), f32 = new Float32Array(8), f64 = new Float64Array(8);
    const sub = u16.subarray(2, 6);
    const aliasBuf = new ArrayBuffer(16), a8 = new Uint8Array(aliasBuf), a32 = new Uint32Array(aliasBuf);
    let o = '';
    for (let r = 0; r < 150; r++) {
      o = [
        sumI8(i8, 37), sumU8(u8, 41), sumUC(uc, 50),
        sumI16(i16, 5000), sumU16(u16, 9000), sumI32(i32, 100000),
        sumU32(u32, 2), sumF32(f32, 0.25), sumF64(f64, 0.125),
        sumU16(sub, 7),
        readOut(u8, r % 12 - 2), writeOut(i16, r % 12 - 2, r),
        getLen(u8) + getLen([1, 2, 3]) + getLen({ length: 4 }),
        aliasStep(a8, a32, r),
      ].join(',');
    }
    const rb = new ArrayBuffer(16, { maxByteLength: 32 }), rv = new Uint16Array(rb), rf = new Uint16Array(rb, 4, 4);
    rv[1] = 42; rf[0] = 99;
    rb.resize(6);
    const afterShrink = [rv.length, rv[1], rf.length, rf[0], writeOut(rf, 0, 7)];
    rb.resize(24);
    const afterGrow = [rv.length, rf.length, rf[0]];
    const det = new ArrayBuffer(8), dv = new Uint8Array(det); dv[0] = 5;
    const tr = det.transfer();
    const afterDet = [dv.length, readOut(dv, 0), writeOut(dv, 0, 9), new Uint8Array(tr)[0]];
    const dataView = new DataView(tr);
    o + '|' + afterShrink.join() + '|' + afterGrow.join() + '|' + afterDet.join() + '|' + getLen(dataView) + '|' + uc.join()`,
  "inline string length and charCodeAt": `
    function scan(s) {
      let sum = s.length * 1000;
      for (let i = 0; i < s.length; i++) sum += s.charCodeAt(i);
      return sum + ':' + Number.isNaN(s.charCodeAt(-1)) + ':' + Number.isNaN(s.charCodeAt(s.length));
    }
    const empty = '';
    const one = 'Z';
    const shortA = 'hello world';
    const longA = 'abcdefghijklmnopqrstuvwxyz0123456789';
    const latin1 = 'caf\\u00e9\\u00ff\\u00e0\\u00f1-long-latin1-string-012345';
    const utf16 = 'a\\u03b1\\u03b2\\ud83d\\ude80z-utf16-string-012345';
    const sliced = longA.slice(4, 24);
    let rope = 'part0';
    for (let i = 1; i < 12; i++) rope = rope + '-part' + i;
    const all = [empty, one, shortA, longA, latin1, utf16, sliced, rope];
    let o = '';
    for (let r = 0; r < 150; r++) o = all.map(scan).join('|');
    o`,
  "multi closure open and closed upvalues": `
    function makePair(start) {
      let x = start, obj = { v: start };
      function get() { return x + obj.v; }
      function bump(d) { x += d; obj = { v: x * 2 }; return x; }
      return [get, bump, () => { let s = 0; for (let i = 0; i < 4; i++) { bump(1); s += get(); } return s; }];
    }
    let watched = 10;
    function singleReader() { return watched + 1; }
    function makeWriter(step) { return () => { watched += step; return watched; }; }
    const w1 = makeWriter(2), w2 = makeWriter(3);
    const pairs = [makePair(1), makePair(5), makePair(9)];
    let o = '';
    for (let r = 0; r < 120; r++) {
      const p = pairs[r % 3];
      o = [p[2](), p[1](r & 3), p[0](), singleReader(), (r & 1 ? w1 : w2)(), singleReader()].join(',');
    }
    function openLoop(n) {
      let acc = 0;
      const inc = (k) => { acc += k; };
      const read = () => acc;
      for (let i = 0; i < n; i++) { inc(i); acc += read(); }
      return acc;
    }
    let openOut = 0;
    for (let r = 0; r < 120; r++) openOut = openLoop(12);
    o + '|' + openOut`,
  "dict getter methods hasOwn fromCodePoint and neg zero": `
    const ns = Object.create(null);
    let mul = (a, b) => a * b;
    let add = (a, b) => a + b;
    Object.defineProperty(ns, 'mul', { get: () => mul, enumerable: true, configurable: true });
    Object.defineProperty(ns, 'add', { get: () => add, enumerable: true, configurable: true });
    function callNs(n, x, y) { return n.add(n.mul(x, y), 1); }
    const has = Object.prototype.hasOwnProperty;
    function checkOwn(o, k) { return has.call(o, k); }
    function neg(x) { return -x; }
    function cp(n) { return String.fromCodePoint(n); }
    const sym = Symbol('s');
    const dict = { a: 1, b: 2 }; delete dict.a; dict[sym] = 3;
    Object.defineProperty(dict, 'g', { get() { return 9; } });
    const arr = [10, , 30];
    const acc = { x: 1 }; Object.defineProperty(acc, 'g', { get() { return 5; } });
    let o = '';
    for (let r = 0; r < 150; r++) {
      o = [
        callNs(ns, r & 7, 3),
        checkOwn(arr, '0'), checkOwn(arr, '1'), checkOwn(arr, '2'), checkOwn(arr, 'length'), checkOwn(arr, '01'), checkOwn(arr, sym),
        checkOwn(dict, 'b'), checkOwn(dict, 'a'), checkOwn(dict, 'g'), checkOwn(dict, sym),
        checkOwn(acc, 'g'), checkOwn(acc, 'y'),
        Object.is(neg(r & 3), -0), neg(-2147483648),
        cp(65 + (r & 15)) + cp(0x03B1) + cp(0x1F680),
        arr.slice(0, 2).length,
      ].join(',');
    }
    mul = (a, b) => a * b + 100;
    let bad = ''; try { cp(-1); } catch (e) { bad = e.name; }
    o + '|' + callNs(ns, 2, 3) + '|' + bad + '|' + String.fromCodePoint(65, 66)`,
  "typed length keyed string length array string index negative index and backward fill": `
    function taSum(d) { let s = 0; for (let i = 0; i < d.length; i++) s += d[i]; return s; }
    function getKey(o, k) { return o[k]; }
    function setKey(o, k, v) { o[k] = v; }
    function backMap(a) { const r = []; let i = a.length; while (i--) r[i] = a[i] * 2; return r; }
    function emptyOr(a, i, v) { a[i] |= v; return a[i]; }
    const u8 = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
    const ownTa = Object.defineProperty(new Uint8Array(3), 'length', { value: 42 });
    const dv = new DataView(u8.buffer);
    const empty = [];
    let o = '';
    for (let r = 0; r < 150; r++) {
      const a = [1, 2, 3];
      setKey(a, '0', r);
      setKey(a, '3', r + 1);
      const w = [];
      const wv = emptyOr(w, 0, r & 15);
      const wv2 = emptyOr(w, 0, 16);
      const bm = backMap([1, 2, 3, 4]);
      o = [
        taSum(u8), ownTa.length, dv.length,
        getKey('hello', 'length'), getKey('hello', 1),
        getKey(empty, -1), getKey(a, -1),
        a.join(':'), wv, wv2, bm.join(':'),
      ].join(',');
    }
    Array.prototype['-1'] = 77;
    const negHit = getKey(empty, -1) + ',' + getKey([1], -1);
    delete Array.prototype['-1'];
    o + '|' + negHit`,
  "wave4 inline builtins h_quiet def_keys poly_store and toString": `
    function maybeFlush(x, n) { return n > 50 ? String(x) : n; }
    function keysAcrossInline(e, n) {
      const k = Object.keys(e);
      const len = k.length;
      const side = maybeFlush(e, n);
      let s = len + ':' + side + ':';
      k.forEach((p) => { s += p + '=' + e[p] + ';'; });
      return s;
    }
    function writePoly(a, i, v) { a[i] = v; return a[i]; }
    function offRead(a, pos) { return a[pos + 1]; }
    function charScan(s, i) { return s.charAt(i) + ':' + s[i]; }
    function checks(x) {
      return [
        Array.isArray(x), Number.isFinite(x), Number.isNaN(x),
        isFinite(x), isNaN(x), Object.prototype.toString.call(x),
      ].join('/');
    }
    function quietWork(s, rx) {
      return [
        s.slice(1, 5), s.indexOf('cd'), s.startsWith('ab'), s.toLowerCase(),
        s.replace('cd', 'XY'), s.split('-').length, parseInt('42', 10),
        rx.test(s), (rx.lastIndex = 0, rx.exec(s)?.[0] ?? 'none'),
      ].join('|');
    }
    const mi = [1, 2, 3, 4], mf = [1.5, 2.5, 3.5, 4.5];
    const rx = /cd/g;
    const rev = Proxy.revocable([], {});
    const vals = [1, 2.5, NaN, Infinity, '12', 'ab', null, undefined, true, {}, [1], new Proxy([], {}), new Date(0), /a/];
    let o = '';
    for (let r = 0; r < 120; r++) {
      const s = r & 1 ? 'ab-cd-ef-gh' : 'AB-CD-\\u00e9\\u03b1';
      o = [
        keysAcrossInline({ a: r, b: r + 1 }, r & 63),
        writePoly(r & 1 ? mi : mf, r & 3, r & 2 ? r : r + 0.5),
        offRead(mi, (r % 5) - 1),
        charScan(s, (r % 16) - 2),
        checks(vals[r % vals.length]),
        quietWork('ab-cd-ef-gh', rx),
        (42)['noSuchProp'],
        'abc'.hashCode,
      ].join('||');
    }
    rev.revoke();
    let revErr = ''; try { Array.isArray(rev.proxy); } catch (e) { revErr = e.name; }
    const tagged = { [Symbol.toStringTag]: 'Custom' };
    Boolean.prototype[Symbol.toStringTag] = 'BoolTag';
    const bTag = Object.prototype.toString.call(true);
    delete Boolean.prototype[Symbol.toStringTag];
    o + '|' + revErr + '|' + Object.prototype.toString.call(tagged) + '|' + bTag + '|' + typeof Number(5) + ',' + typeof new Number(5)`,
  "wave5 opt rel-bounds for-of instanceof in hasOwn each mod quiet-rx": `
    function pairSum(a) {
      let s = 0;
      for (let i = 0; i < a.length - 1; i++) s += a[i] + a[i + 1];
      return s;
    }
    function matMul(a, b, n) {
      let total = 0;
      for (let i = 0; i < n; i++) {
        let row = 0;
        for (let j = 0; j < n; j++) row += a[i * n + j] * b[j];
        total += row;
      }
      return total;
    }
    function strPair(s) {
      let h = 0;
      for (let i = 0; i < s.length - 1; i++) h = (h * 31 + s.charCodeAt(i) + s.charCodeAt(i + 1)) | 0;
      return h;
    }
    function forOfAll(a) {
      let s = 0;
      for (const x of a) s += x === undefined ? 100 : x;
      return s;
    }
    function forOfBreak(a, lim) {
      let s = 0;
      for (const x of a) { if (x > lim) break; s += x; }
      return s;
    }
    function destruct(a) { const [x, y] = a; return (x ?? -1) + ':' + (y ?? -1); }
    function inCheck(k, o) { return k in o; }
    function hasOwnCheck(o, k) { return o.hasOwnProperty(k); }
    function instCheck(x, C) { return x instanceof C; }
    function looseStr(a, b) { return (a == b) + ':' + (a != b); }
    function bigMod(x, d) { return x % d; }
    function polyLen(x) { return x.length; }
    function rxWork(s) {
      return [
        s.replace(/[0-9]+/g, '#'),
        s.split(/[-:]/).join(','),
        (s.match(/[a-z]+/g) || []).join('.'),
        Math.round(Math.sin(0.5) * 1000),
        Math.pow(2, 10),
        Object.prototype.toString.call(s),
        Object.prototype.toString.call(123),
        typeof Object,
        typeof __gale_wave5_missing_global__,
      ].join('|');
    }
    function sloppySum(a) {
      let t = 0;
      a.forEach(function (v) { t += v + (this === globalThis ? 1 : 0); });
      return t;
    }
    class Base {}
    class Sub extends Base {}
    const sub = new Sub();
    const Custom = { [Symbol.hasInstance](x) { return x === 42; } };
    const u8 = new Uint8Array([3, 5, 7, 11, 13, 17, 19, 23, 29]);
    const f64 = new Float64Array([1.5, 2.5, 3.5]);
    const pi = [1, 2, 3, 4, 5], pf = [1.5, 2.5, 3.5], pv = [1, 'x', 3];
    const holey = [1, , 3];
    const dictNum = { 0: 'a', 65: 'A', undefined: 'U' };
    const sparse = {}; sparse[100000] = 7;
    const sym = Symbol('k');
    const withSym = { [sym]: 9, 1: 'one' };
    let out = '';
    for (let r = 0; r < 120; r++) {
      const a = r & 1 ? pi : pf;
      const d = r % 3 === 0 ? pi : r % 3 === 1 ? pf : pv;
      const mapped = a.map(function (v) { return v * 2; });
      const filt = a.filter(function (v) { return v > 2; });
      out = [
        pairSum(u8),
        matMul(u8, f64, 3),
        strPair('abcdef123456'),
        forOfAll(a),
        forOfAll([]),
        forOfAll(holey),
        forOfBreak(pi, 3),
        destruct(d),
        inCheck(1, withSym), inCheck(2, withSym), inCheck(sym, withSym), inCheck(100000, sparse),
        hasOwnCheck(dictNum, 65), hasOwnCheck(dictNum, 66), hasOwnCheck(sparse, 100000), hasOwnCheck(sparse, 99999),
        dictNum[undefined], dictNum[null], dictNum[true],
        instCheck(sub, Base), instCheck(sub, Sub), instCheck(123, Base), instCheck(42, Custom),
        looseStr(r & 1 ? 'abc' : 'ab' + 'c', 'abc'),
        bigMod(4503599627370494, 3), bigMod(4503599627370495, 3), bigMod(1e14 + r, 10000000),
        Object.is(bigMod(-0, 5), -0), bigMod(-7, 4), bigMod(3.5, 2),
        polyLen(r & 1 ? 'hello' : pi),
        sloppySum(pi), mapped.length, filt.length,
        rxWork('a12-b34:c56'),
      ].join(';');
    }
    const fakeRx = /a/g;
    fakeRx[Symbol.replace] = () => 'CUSTOM';
    const customRep = 'aaa'.replace(fakeRx, 'b');
    let retCalled = 0;
    const arrIterProto = Object.getPrototypeOf([][Symbol.iterator]());
    arrIterProto.return = function () { retCalled++; return { done: true }; };
    forOfBreak([1, 2, 3, 4, 5], 2);
    delete arrIterProto.return;
    out + '|' + customRep + '|' + retCalled`,
  "wave6 closures regexps private-fields math ordinary-elems bit-undef h_array set_named": `
    function makeAdder(a) {
      let b = a + 1;
      return (c) => a + b + c;
    }
    function matchLoop(s) {
      const rx = /[a-z]+([0-9]+)/gi;
      const m = rx.exec(s);
      return m ? m[1] : '';
    }
    class Box {
      #secret;
      constructor(x, y) { this.#secret = x; this.y = y; }
      sum(n) {
        let s = 0;
        for (let i = 0; i < n; i++) s += this.#secret + this.y + i;
        return s;
      }
    }
    function mathAll(x) {
      return [
        Object.is(Math.round(x), -0) ? '-0' : Math.round(x),
        Math.fround(x),
        Math.clz32(x),
        Object.is(Math.sign(x), -0) ? '-0' : Math.sign(x),
      ].join(',');
    }
    function posOp(x) { return +x; }
    function bitUndef(a, b) { return ((a << 1) | 1) & b; }
    function nullStrEq(a, b) { return (a == b) + ':' + (a != b); }
    function ordRead(o, i) { return o[i]; }
    function dynSet(o, k, v) { o[k] = v; return o[k]; }
    const box = new Box(7, 3);
    const ord = { 0: 10, 1: 20, 2: 30 };
    const accOrd = { 0: 10, 1: 20 };
    Object.defineProperty(accOrd, '2', { get() { return 99; } });
    const target = { a: 1, b: 2 };
    const frozen = Object.freeze({ a: 1 });
    const roundVals = [0.49999999999999994, 0.5, -0.5, -0.5000000000000001, -0, 0, NaN, Infinity, -Infinity, 4503599627370497, 3.7, -3.7];
    let out = '';
    for (let r = 0; r < 120; r++) {
      const fn = makeAdder(r & 7);
      const arr0 = [];
      const arrI = [1, 2, r];
      const arrF = [1.5, -0, r + 0.5];
      const arrM = [1, 'a', true];
      out = [
        fn(5),
        matchLoop('abc' + (r % 10)),
        box.sum(4),
        mathAll(roundVals[r % roundVals.length]),
        posOp(r & 3 ? (r & 1 ? true : null) : (r & 4 ? undefined : 2.5)),
        bitUndef(r, r & 1 ? 15 : undefined),
        nullStrEq(r % 3 === 0 ? null : r % 3 === 1 ? undefined : 'ok', 'ok'),
        ordRead(ord, r % 5 - 1),
        ordRead(accOrd, 2),
        dynSet(target, r & 1 ? 'a' : 'b', r),
        arr0.length, arrI[2], Object.is(arrF[1], -0), arrM[1],
      ].join('|');
    }
    try { frozen['a'] = 2; } catch (_) {}
    out + '|' + frozen.a`,
  "wave7 inline-push template-concat pos-str private-rw define-idx obj-quiet": `
    function pushLoop(n) {
      const pi = [1, 2], pf = [1.5, 2.5], pv = ['a'];
      for (let i = 0; i < n; i++) {
        pi.push(i);
        pf.push(i + 0.25);
        pv.push(i & 1 ? 'x' : { i });
      }
      pi.push(3.5);
      pf.push('s');
      return pi.length + ':' + pi[pi.length - 1] + ':' + pf.length + ':' + pf[pf.length - 1] + ':' + pv.length;
    }
    function tpl(a, b, c) { return \`k=\${a}-\${b}-\${c}-\${null}-\${undefined}-\${true}\`; }
    function plusStr(x) { return +x; }
    class BigPriv {
      #a = 1;
      #b = 2;
      get #g() { return this.#a + this.#b; }
      step(n) {
        for (let i = 0; i < n; i++) { this.#a = this.#a + 1; this.#b = this.#b + 2; }
        return this.#a + ':' + this.#b + ':' + this.#g;
      }
    }
    function numLit(k) {
      return ({ 809: 'aa', 838: 'bb', 923: 'cc', 939: 'dd' })[k] || 'none';
    }
    function addProps(k1, k2, v) {
      const o = {};
      o[k1] = v;
      o[k2] = v + 1;
      return o[k1] + o[k2];
    }
    function objOps(o) {
      return Object.values(o).join(',') + '/' + Object.entries(o).length + '/' + (Object.getPrototypeOf(o) === Object.prototype);
    }
    const bp = new BigPriv();
    const bigDict = new BigPriv();
    for (let i = 0; i < 80; i++) bigDict['p' + i] = i;
    const withGetter = { a: 1, get b() { return 9; } };
    let out = '';
    for (let r = 0; r < 100; r++) {
      out = [
        pushLoop(10),
        tpl(r, r + 0.5, r & 1 ? 'hi' : '\\u00e9'),
        plusStr(r & 1 ? ' 42.5 ' : r & 2 ? '0x10' : ''),
        bp.step(2),
        bigDict.step(1),
        numLit(r & 1 ? 809 : 923),
        addProps('x', 'y', r),
        objOps({ a: r, b: r + 1 }),
        Object.getPrototypeOf('abc') === String.prototype,
        Object.getPrototypeOf(Object.create(null)) === null,
      ].join('|');
    }
    const objTpl = tpl({ toString() { return 'OBJ'; } }, 1, 'z');
    const objPos = plusStr({ valueOf() { return 77; } });
    const gVals = Object.values(withGetter).join(',');
    let brandErr = '';
    try { BigPriv.prototype.step.call({}, 1); } catch (e) { brandErr = e.name; }
    Object.prototype.__w7_trap__ = 1;
    Object.defineProperty(Object.prototype, '__w7_set__', { set(v) { this.__hit__ = v; }, configurable: true });
    const trapObj = {};
    const trapKey = '__w7_set__';
    trapObj[trapKey] = 55;
    delete Object.prototype.__w7_set__;
    delete Object.prototype.__w7_trap__;
    out + '|' + objTpl + '|' + objPos + '|' + gVals + '|' + brandErr + '|' + trapObj.__hit__`,
  "wave8 gale-callbacks string-builtins inline-pop math-abs poly-str-obj": `
    function sortNums(a) { return a.slice().sort((x, y) => x - y); }
    function reduceSum(a) { return a.reduce((acc, x) => acc + x, 0); }
    function replFn(s) { return s.replace(/[a-z]+/g, (m, off) => m.toUpperCase() + off); }
    function mapForEach(m) { let t = 0; m.forEach((v, k) => { t += v + k; }); return t; }
    function strOps(s) {
      return [
        s.split('-').length,
        s.split('z').length,
        s.split('-', 2).join(':'),
        s.indexOf('cd'),
        s.indexOf('cd', 4),
        s.includes('ef'),
        s.startsWith('ab'),
        s.endsWith('gh'),
        s.slice(1, -1),
        s.slice(0),
        s.toUpperCase(),
        s.toLowerCase(),
      ].join('/');
    }
    function popAll(a) {
      let s = 0;
      while (a.length) s += a.pop();
      return s + ':' + a.pop();
    }
    function absInt(x) { return Math.abs(x); }
    function polySlice(x) { return x.slice(1, 3); }
    const m = new Map([[1, 10], [2, 20], [3, 30]]);
    let out = '';
    for (let r = 0; r < 100; r++) {
      const pi = [5, 1, 4, 2, 3];
      const pf = [1.5, 2.5, 3.5];
      const pv = [1, 2, 3];
      out = [
        sortNums(pi).join(','),
        reduceSum(pi),
        replFn('ab1cd2ef'),
        mapForEach(m),
        strOps(r & 1 ? 'ab-cd-ef-gh' : 'AB-CD-EF-GH'),
        popAll(pi.slice()),
        popAll(pf.slice()),
        popAll(pv.slice()),
        absInt((r & 1 ? -1 : 1) * (r + 1)),
        polySlice(r & 1 ? 'hello' : [10, 20, 30, 40]).length,
        pi.indexOf(4),
        pi.includes(99),
        new Array(0).length,
      ].join('|');
    }
    const hole = [1, ,];
    Array.prototype[1] = 77;
    const hPop = hole.pop();
    delete Array.prototype[1];
    let sortErr = '';
    try { [1, 2].sort(() => { throw new RangeError('boom'); }); } catch (e) { sortErr = e.name; }
    out + '|' + absInt(-2147483648) + '|' + hPop + '|' + sortErr + '|' + 'caf\\u00e9'.toUpperCase()`,
  "wave9 regexp-fast object-builtins hole-write quiet-object": `
    function rxTest(s) {
      return [
        /foo/.test(s),
        /^ab/i.test(s),
        /end$/.test(s),
        /\\s+/.test(s),
        /\\d+/.exec(s)?.[0] ?? '',
        s.match(/[a-z]+/g)?.join(',') ?? '',
        s.replace(/[&<>"']/g, '_'),
        s.replace(/foo|bar|baz/g, 'X'),
        s.search(/[A-Z]+/),
      ].join('/');
    }
    function fillNewArray(n) {
      const a = new Array(n);
      for (let i = 0; i < n; i++) a[i] = i * 2;
      return a[0] + a[n - 1] + a.length;
    }
    function appendByIndex(n) {
      const a = [0];
      for (let i = 1; i < n; i++) a[i] = i;
      return a.length + a[n - 1];
    }
    function dictLookup(d, keys) {
      let s = 0;
      for (let i = 0; i < keys.length; i++) {
        const v = d[keys[i]];
        if (v !== undefined) s += v;
      }
      return s;
    }
    function objOps(o) {
      const c = Object.assign({}, o);
      return Object.keys(c).join(',') + ':' + Object.values(c).join(',') + ':' +
        Object.entries(c).length + ':' + (Object(o) === o) + ':' +
        Object.is(-0, 0) + ':' + Number.isInteger(42) + ':' + Number.isFinite(1.5);
    }
    function makeClosures(n) {
      let sum = 0;
      for (let i = 0; i < n; i++) {
        const fn = (x) => x + i;
        sum += fn(1);
      }
      return sum;
    }
    const d = { a: 1, b: 2, c: 3 };
    delete d.b;
    d.d = 4;
    let out = '';
    for (let r = 0; r < 80; r++) {
      out = [
        rxTest('Ab 123 foo & bar < end'),
        fillNewArray(32),
        appendByIndex(32),
        dictLookup(d, ['a', 'b', 'c', 'd', 'missing']),
        objOps({ x: r, y: r + 1 }),
        makeClosures(10),
        Object.keys(Object()).length,
      ].join('|');
    }
    // Verify Array.prototype setter is still honored on hole writes.
    let trap = 0;
    Object.defineProperty(Array.prototype, 1, {
      configurable: true,
      set(v) { trap = v; },
    });
    const holeArr = new Array(3);
    holeArr[1] = 99;
    delete Array.prototype[1];
    out + '|' + trap + '|' + /[^a]/i.test('A') + '|' + /[a-z]{1,2}$/.exec('123abc')[0]`,
  "wave10 regexp-seq set-global-slot define-length array-quiet": `
    let gSlot = 0;
    let cur = 0;
    function scanCursor(s) {
      cur = 0;
      let sum = 0;
      while (cur < s.length) {
        sum += s.charCodeAt(cur);
        cur = cur + 1;
      }
      return sum + cur;
    }
    function incGlobal(n) {
      for (let i = 0; i < n; i++) {
        try {
          gSlot = gSlot + 1;
        } finally {
          gSlot = gSlot + 1;
        }
      }
      return gSlot;
    }
    function rxSeq(s) {
      return [
        /^\\/\\/[^\\n]*/.exec('// hello\\nworld')?.[0] ?? '',
        /^"[^"\\\\]*"/.exec('"abc"rest')?.[0] ?? '',
        /^0x[0-9a-f]+/i.exec('0x1aF9z')?.[0] ?? '',
        /^(?:true|false|null)/.exec('falsehood')?.[0] ?? '',
        /^foo/m.test('bar\\nfoo'),
        /\\d+\\.\\d+/.exec('v=12.34!')?.[0] ?? '',
        s.split('/').length,
        s.replaceAll('-', '_'),
      ].join('/');
    }
    function defLen(n) {
      const o = { length: n, x: 1 };
      const rx = /abc/g;
      rx.lastIndex = 2;
      return o.length + rx.lastIndex;
    }
    function arrQuiet(a, b) {
      return [
        a.indexOf(3),
        a.lastIndexOf(2),
        a.includes(4),
        b.join('-'),
        Array(4).length,
        Array(1, 2, 3).join(','),
      ].join(':');
    }
    let out = '';
    for (let r = 0; r < 60; r++) {
      const pi = [1, 2, 3, 2, 4];
      const ps = ['a', 'b', 'c'];
      out = [
        incGlobal(3),
        scanCursor('hello world'),
        rxSeq('a/b-c/d-e'),
        defLen(r),
        arrQuiet(pi, ps),
      ].join('|');
    }
    let rangeErr = '';
    try { Array(-1); } catch (e) { rangeErr = e.name; }
    out + '|' + rangeErr`,
  "wave11 regexp-wb-caps apply-fast concat-fast map-ops opt-eqz": `
    function rxWbCaps(s) {
      return [
        /\\b(?:function|return|const|let|var)\\b/.exec(s)?.[0] ?? '',
        /\\b(?:foo|foobar)\\b/.exec('x foobar y')?.[0] ?? '',
        /<([a-zA-Z][\\w:-]*)/.exec('<div-1 class="a">')?.[1] ?? '',
        /([a-z]+)=([0-9]+)/.exec('k=42')?.slice(0, 3).join(':') ?? '',
        /^(\\/?)([^\\/]+)/.exec('/hello/world')?.slice(1, 3).join(':') ?? '',
      ].join('/');
    }
    function add3(a, b, c) { return this.base + a + b + c; }
    function testApply(ctx, args) {
      return add3.apply(ctx, args) + add3.apply(ctx, [1, 2, 3]);
    }
    function testConcat(n) {
      let s = '';
      for (let i = 0; i < n; i++) {
        const k = 'ab' + 'cd';
        const p = 'item_' + i + '_' + (i + 0.5);
        s = \`\${k}:\${p}\`;
      }
      return s;
    }
    function testMap(m) {
      let sum = 0;
      m.forEach((v, k) => { sum += v + (typeof k === 'string' ? k.length : 0); });
      return sum + (m.get('alpha') ?? 0) + (m.has('missing') ? 1 : 0);
    }
    const map = new Map([['alpha', 10], ['beta', 20], ['gamma', 30]]);
    const ctx = { base: 100, '-webkit-x': 7 };
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        rxWbCaps('let returnValue = 1; return 2;'),
        testApply(ctx, [r, r + 1, r + 2]),
        testConcat(6),
        testMap(map),
        ctx['-webkit-x'],
      ].join('|');
    }
    let applyErr = '';
    try { add3.apply(ctx, 42); } catch (e) { applyErr = e.name; }
    let capStatic = /([a-z]+)=([0-9]+)/.test('abc=99') ? RegExp.$1 + ':' + RegExp.$2 : '';
    out + '|' + applyErr + '|' + capStatic`,
  "wave12 num-parse plain-replace str-quiet has-own opt-reassoc": `
    function parseNums(n) {
      let s = 0;
      for (let i = 0; i < n; i++) {
        s += parseInt('42', 10) + parseInt('  -17px', 10) + parseInt('0x1f') +
             parseFloat('3.5em') + parseFloat('12') + Number('123') + Number('-5');
      }
      return s;
    }
    function rxRepl(s) {
      return s.replace(/\\s+/g, '_') + '|' + s.replace(/\\r|\\n/g, '/') + '|' +
             (/\\b(foo|bar|baz)\\b/.exec('xx bar yy')?.[1] ?? '');
    }
    function strFast(s) {
      return [
        s.indexOf('cd'),
        s.includes('ef'),
        s.startsWith('ab'),
        s.endsWith('gh'),
        s.slice(2, 6),
        s.slice(-2),
      ].join(':');
    }
    function hasOwnLoop(o, keys) {
      let c = 0;
      for (let i = 0; i < keys.length; i++) {
        if (Object.prototype.hasOwnProperty.call(o, keys[i])) c++;
      }
      return c;
    }
    function sumShift(a) {
      let s = 0;
      for (let i = 0; i < a.length - 1; i++) s += a[i + 1] - a[i];
      return s;
    }
    const o = { a: 1, b: 2, c: 3 };
    const arr = [1, 4, 9, 16, 25, 36];
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        parseNums(5),
        rxRepl('a  b\\nc\\rd'),
        strFast('abcdefgh'),
        hasOwnLoop(o, ['a', 'b', 'x', 'toString']),
        sumShift(arr),
      ].join('|');
    }
    const edge = [
      Object.is(parseInt('-0'), -0),
      Object.is(parseFloat('-0'), -0),
      Object.is(Number('-0'), -0),
      Number.isNaN(parseInt('12', 1)),
      parseInt('010'),
      parseInt('0x10', 10),
      Number('0x10'),
      Number('  '),
    ].join(',');
    out + '|' + edge`,
  "wave13 split-fast closure-cache to-string-tags sort-session numeric-def": `
    const jsUrl = /^[\\u0000-\\u001F ]*j[\\r\\n\\t]*a[\\r\\n\\t]*v[\\r\\n\\t]*a[\\r\\n\\t]*s[\\r\\n\\t]*c[\\r\\n\\t]*r[\\r\\n\\t]*i[\\r\\n\\t]*p[\\r\\n\\t]*t[\\r\\n\\t]*:/i;
    const nulRx = /^\\0[a-z]+/;
    function splitPath(s) {
      const a = s.split(/\\/+/);
      const b = s.split(/(?=[A-Z])/);
      return a.join(',') + ':' + b.length;
    }
    function checkUrl(s) {
      return (jsUrl.test(s) ? 1 : 0) + (nulRx.test('\\0abc') ? 2 : 0);
    }
    function makeClosures(x) {
      const f0 = () => 7;
      const f1 = (y) => x + y;
      const a = x + 1, b = x + 2, c = x + 3, d = x + 4, e = x + 5, f = x + 6, g = x + 7, h = x + 8, k = x + 9;
      const f9 = () => a + b + c + d + e + f + g + h + k;
      return f0() + f1(3) + f9();
    }
    const ots = Object.prototype.toString;
    function tags(x) {
      return [
        ots.call(undefined), ots.call(null), ots.call({}), ots.call([1]),
        ots.call('a'), ots.call(1), ots.call(true), ots.call(function(){}),
        ots.call(/a/), ots.call(new Date(0)), ots.call(new Error('e')),
        ots.call(arguments), ots.call(async function(){}),
      ].join(',');
    }
    function sortAll(n) {
      const a = [9, 3, 7, 1, 5, 2, 8, 4, 6, 0].sort((p, q) => p - q);
      const b = [1.5, -2.5, 0.5, 3.25].sort((p, q) => q - p);
      const c = ['b', undefined, 'a', 'c'].sort((p, q) => p < q ? -1 : p > q ? 1 : 0);
      return a[0] + a[9] + b[0] + c[0] + c[3];
    }
    function numDef(k) {
      const m = { 0: 'z', 1: 'o', 20: 'tw', 809: 'eh', 972: 'ns' };
      return (k in m ? m[k] : 'miss') + '|' + (1 in m ? m[1] : 'no') + '|' + ('20' in m);
    }
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        splitPath('integer'),
        splitPath('/a//b/c'),
        checkUrl('https://react.dev/learn'),
        checkUrl(' \\tJaVa\\nScRiPt:alert(1)'),
        makeClosures(r),
        tags(r),
        sortAll(r),
        numDef(r % 2 === 0 ? 809 : 1),
      ].join('|');
    }
    let sortErr = '';
    try { [3, 1, 2].sort((a, b) => { if (a === 2 || b === 2) throw new RangeError('boom'); return a - b; }); } catch (e) { sortErr = e.name; }
    const tagged = { [Symbol.toStringTag]: 'Custom' };
    out + '|' + sortErr + '|' + ots.call(tagged)`,
  "wave14 inline-empty-arr str-replace-fast boxed-tostring affix-alt each-fast": `
    const tagRx = /\\[object (Boolean|Number|String|Function|Array|Date|RegExp)\\]/;
    const ncRx = /^pre-(?:alpha|beta|gamma)-end$/;
    function restStyle(a) {
      const n = arguments.length;
      const r = Array(n > 1 ? n - 1 : 0);
      for (let i = 1; i < n; i++) r[i - 1] = arguments[i];
      const e = [];
      e.push(r.length);
      return r.join(',') + ':' + [].join('-') + ':' + e[0];
    }
    function strOps(s) {
      return [
        s.indexOf('#'),
        s.startsWith('http'),
        s.endsWith('org'),
        s.includes('docs'),
        s.replace('rgb(', '').replace('docs', 'DOCS'),
        s.replace('docs', '$&!'),
      ].join('|');
    }
    function boxedTag(v) {
      const s = Object.prototype.toString.call(Object(v));
      const m = tagRx.exec(s);
      return (m ? m[1] : 'other') + ':' + ncRx.test('pre-beta-end') + ':' + ncRx.test('pre-delta-end');
    }
    function eachOps(a) {
      const empty = [].map((x) => x + 1).length + [].filter((x) => x).length + ([].some((x) => x) ? 1 : 0) + ([].every((x) => x) ? 2 : 0);
      const strs = a.map((x) => 'v' + x).filter((s) => s.length > 1).join('/');
      const nums = a.map((x) => x * 2).reduce((acc, v) => acc + v, 0);
      return empty + '|' + strs + '|' + nums;
    }
    const ent = { 2: true, 6: true };
    function missingKey(o, k) {
      return (k in o ? 1 : 0) + ':' + String(o[k]) + ':' + (2 in o ? 1 : 0) + ':' + o[2];
    }
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        restStyle(r),
        restStyle(r, 'x', 'y'),
        strOps('https://docs.example.org'),
        boxedTag('JSON'),
        boxedTag(42),
        boxedTag(true),
        boxedTag({}),
        eachOps([1, 2, 3]),
        missingKey(ent, 3),
      ].join(';');
    }
    let sepRan = 0;
    const emptyJoinSide = [].join({ toString() { sepRan++; return ','; } });
    const boxedCustom = Object('hi');
    boxedCustom[Symbol.toStringTag] = 'CustomStr';
    out + ';' + emptyJoinSide + ':' + sepRan + ';' + Object.prototype.toString.call(boxedCustom)`,
  "wave15 from-char-code arr-indexof iter-term rope-set-named has-own": `
    const arrStr = ['series', 'dataset', 'grid', 'polar', 'calendar'];
    const objA = { x: 1 }, objB = { x: 2 };
    const arrObj = [objA, null, undefined, true, objB];
    function fcc(c) {
      return String.fromCharCode(c) + String.fromCharCode(c + 0x10000) + String.fromCharCode(0xE9) + String.fromCharCode(65, 66);
    }
    function idxOps(s) {
      return [
        arrStr.indexOf(s),
        arrStr.includes(s),
        [].indexOf(s),
        arrObj.indexOf(objB),
        arrObj.includes(null),
        [1, NaN, 2].includes(NaN),
        [1, NaN, 2].indexOf(NaN),
      ].join(':');
    }
    function iterOps(a, ta) {
      let s = '';
      const it = a.values();
      for (;;) {
        const r = it.next();
        if (r.done) break;
        s += r.value;
      }
      const extra = it.next().done;
      let ksum = 0;
      for (const k of a.keys()) ksum += k;
      let tsum = 0;
      for (const v of ta.values()) tsum += v;
      return s + ':' + extra + ':' + ksum + ':' + tsum;
    }
    function ropeSet(b) {
      const c = {};
      for (const d in b) {
        if (b.hasOwnProperty(d)) c['vtp_' + d] = b[d];
      }
      return c.vtp_host + ':' + c.vtp_proto;
    }
    function hasOwnCheck(o) {
      return [
        o.hasOwnProperty('host'),
        o.hasOwnProperty('never_interned_xyz'),
        o.hasOwnProperty(1),
        o.hasOwnProperty(3),
        o.hasOwnProperty(42),
        o.hasOwnProperty(99),
      ].join(',');
    }
    const sample = { host: 'cf', proto: 'https', 1: 'one', 42: 'ft' };
    const ta = new Int32Array([3, 4, 5]);
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        fcc(65 + (r % 26)),
        idxOps(r % 2 === 0 ? 'polar' : 'missing'),
        iterOps(['a', 'b', 'c'], ta),
        ropeSet({ host: 'h' + r, proto: 'p' }),
        hasOwnCheck(sample),
        /^\\s*</.test('<div') ? 1 : 0,
      ].join('|');
    }
    const latin = {};
    latin['\\u00C3' + '\\u00A9'] = 'two';
    latin['\\u00E9'] = 'one';
    out + '|' + latin['\\u00C3\\u00A9'] + ':' + latin['\\u00E9']`,
  "wave16 str-intrinsics keyed-proto-absent canon-mask rx-fast-match split-assign": `
    function strIntr(s, p, from) {
      const rope = s + '-tail';
      const wide = 'caf\\u00e9-\\u2603-end';
      return [
        s.indexOf(p),
        s.indexOf(p, from),
        s.includes(p),
        s.startsWith('https'),
        s.endsWith('org'),
        rope.indexOf('tail'),
        rope.startsWith('http'),
        wide.indexOf('\\u2603'),
        wide.endsWith('end'),
      ].join(':');
    }
    function keyedOps(a, b) {
      const empty = {};
      const m = { series: 1, dataset: 2 };
      const d = {};
      for (let i = 0; i < 20; i++) d['k' + i] = i;
      return [
        empty[a],
        m[b],
        m['series'],
        d['k5'],
        d['missing_never_interned_w16'],
      ].join(',');
    }
    function canonCmp(list) {
      let c = 0;
      for (let i = 0; i < list.length; i++) {
        const x = list[i];
        if (x === '.' || x === '..') c++;
      }
      return c;
    }
    const rxCap = /\\[object (\\w+)\\]/;
    const rxG = /([a-z]+)=(\\d+)/g;
    function rxFast(s) {
      const m = s.match(rxCap);
      rxG.lastIndex = 0;
      const e1 = rxG.exec('a=1 b=2');
      const e2 = rxG.exec('a=1 b=2');
      const e3 = rxG.exec('a=1 b=2');
      return (m ? m[1] : '') + ':' + (e1 ? e1[1] + e1[2] : '') + ':' + (e2 ? e2[1] + e2[2] : '') + ':' + (e3 === null) + ':' + rxG.lastIndex + ':' + RegExp.$2;
    }
    function splitAndAssign(s, src1, src2) {
      const a = s.split('/').join('-');
      const b = 'abcd'.split('').join('.');
      const c = 'a\\u00e9'.split('').length;
      const o1 = Object.assign({}, src1, src2);
      const o2 = Object.assign({}, src1, null);
      return a + '|' + b + '|' + c + '|' + o1.x + ':' + o1.y + ':' + o1.z + '|' + o2.x;
    }
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        strIntr('https://docs.example.org', 'example', 4),
        keyedOps('never_seen_key_w16', 'absent_key'),
        canonCmp(['dashboard', '.', 'documentation', '..', 'avatar-upload']),
        rxFast('[object Array]'),
        splitAndAssign('/learn/react/hooks', { x: 1, y: 2 }, { y: 9, z: 3 }),
      ].join(';');
    }
    let rxErr = '';
    try { 'abc'.startsWith(/a/); } catch (e) { rxErr = e.name; }
    let setterHit = 0;
    const target = { set y(v) { setterHit += v; } };
    Object.assign(target, { x: 1, y: 5, z: 2 });
    const proto = {};
    const child = Object.create(proto);
    const before = child['dyn_w16'];
    proto['dyn_w16'] = 77;
    const after = child['dyn_w16'];
    out + ';' + rxErr + ';' + setterHit + ':' + target.z + ';' + String(before) + ':' + after`,
  "wave17 str-slice-case-split array-reduce join-fast exec-outcome push-slot": `
    function strMore(s) {
      return [
        s.slice(2),
        s.slice(1, 5),
        s.slice(-4, -1),
        s.slice(2, undefined),
        s.toLowerCase(),
        s.toUpperCase(),
        'already'.toLowerCase(),
        'ALREADY'.toUpperCase(),
        s.split('/').join('-'),
        'abc'.split('').join('.'),
        'a/b//c'.split(/\\/+/).join(','),
      ].join('|');
    }
    function reduceOps(nums, strs) {
      const s1 = nums.reduce((acc, v, i) => acc + v * (i + 1), 0);
      const s2 = nums.reduce((acc, v) => acc + v);
      const s3 = [].reduce((acc, v) => acc + v, 42);
      const s4 = [99].reduce((acc, v) => acc + v);
      const s5 = strs.reduce((acc, v) => ({ text: acc.text + ':' + v }), { text: 'init' }).text;
      const hole = [ , 3, , 4].reduce((a, b) => a + b);
      return [s1, s2, s3, s4, s5, hole].join(',');
    }
    function joinOps(a, b, c) {
      const longStrs = [];
      for (let i = 0; i < 20; i++) longStrs.push('segment_' + i);
      return [
        a.join('/'),
        b.join(','),
        c.join(';'),
        ['a', null, undefined, 'b'].join('-'),
        longStrs.join('|').length,
      ].join(':');
    }
    const laRx = /foo(?=bar)/y;
    function rxLa(s) {
      laRx.lastIndex = 0;
      const m1 = laRx.exec(s);
      laRx.lastIndex = 0;
      const m2 = laRx.exec('foobaz');
      return (m1 ? m1[0] : 'no') + ':' + (m2 === null);
    }
    function arrAndPush(x) {
      const a1 = [x];
      const a2 = [x, x + 0.5];
      const a3 = [x, 's', true];
      const o = { p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, p9: 9, p10: x };
      return a1[0] + a2[1] + a3[1] + o.p10;
    }
    const map = new Map();
    const kObj = { id: 1 };
    map.set(kObj, 10);
    map.set('alpha', 20);
    map.set(7, 30);
    let out = '';
    for (let r = 0; r < 60; r++) {
      out = [
        strMore('AbCd/EfGh'),
        reduceOps([1, 2, 3, 4], ['x', 'y']),
        joinOps(['one', 'two', 'three'], [1, 2, 3], [1.5, 2.5]),
        rxLa('foobar'),
        arrAndPush(r),
        map.get(kObj) + map.get('alpha') + map.get(7) + (map.has('missing') ? 1 : 0),
      ].join(';');
    }
    let redErr = '';
    try { [].reduce((a, b) => a + b); } catch (e) { redErr = e.name; }
    out + ';' + redErr + ';' + 'stra\\u00dfe'.toUpperCase()`,
  "wave18 parse-num str-sub-repl private-cache uri-ascii obj-collect": `
    class Box {
      #a; #b;
      constructor(a, b) { this.#a = a; this.#b = b; }
      bump(d) { this.#a = this.#a + d; return this.#a + this.#b; }
    }
    function numParse(i, f) {
      return [
        parseFloat(i),
        parseFloat(f),
        Object.is(parseFloat(-0), 0),
        Number.isNaN(parseFloat(NaN)),
        parseFloat(-Infinity),
        parseInt(i, 10),
        parseInt(i),
        parseInt(i, 0),
        parseInt(i, 16),
      ].join(':');
    }
    function subRepl(s) {
      return [
        s.substring(5, 2),
        s.substring(-3, 4),
        s.substr(-4, 2),
        s.substr(2),
        s.replace('xyz', 'Z'),
        s.replace('bc', 'BC'),
        s.replace('bc', '$&!'),
      ].join('|');
    }
    function uriOps(s) {
      return [
        encodeURIComponent('plain_abc-123.txt'),
        encodeURIComponent(s),
        decodeURIComponent('plain_abc-123.txt'),
        decodeURIComponent(encodeURIComponent(s)),
        encodeURI('https://example.org/a b?c=1&d=é'),
      ].join('|');
    }
    function makeGetter(a, b, d) {
      return function (x) { return a + ':' + b + ':' + d + ':' + x; };
    }
    function objCollect(o) {
      return Object.keys(o).join(',') + '/' + Object.values(o).join(',') + '/' + Object.entries(o).map((p) => p[0] + '=' + p[1]).join(',');
    }
    const box = new Box(10, 20);
    let out = '';
    for (let r = 0; r < 60; r++) {
      const fn = makeGetter('M', r, true);
      out = [
        numParse(16 + (r % 5), 44.5),
        subRepl('abcdefgh'),
        box.bump(1),
        uriOps('a b/c?é'),
        fn(r),
        objCollect({ x: 1, y: 'two', z: r }),
      ].join(';');
    }
    let uriErr = '';
    try { encodeURIComponent('\\uD800'); } catch (e) { uriErr = e.name; }
    const idxObj = { b: 1, 2: 'two', 0: 'zero', a: 2 };
    out + ';' + uriErr + ';' + Object.keys(idxObj).join(',')`,
  "wave19 rx-intrinsics split-rx simd-find powersort": `
    const rePlain = /^[\\u0000-\\u001F ]*javascript:/i;
    const reGlobal = /([a-z]+)=(\\d+)/g;
    const reSticky = /\\d+/y;
    function runRx(s) {
      const t1 = rePlain.test(s);
      reGlobal.lastIndex = 0;
      const m1 = reGlobal.exec(s);
      const m2 = reGlobal.exec(s);
      reSticky.lastIndex = 4;
      const t2 = reSticky.test('abc 1234 xyz');
      const parts = s.split(/\\/+/);
      return [t1, m1 ? m1[1] + ':' + m1[2] : 'none', m2 ? m2[0] : 'none', t2, parts.length, parts[0]].join('|');
    }
    function simdFind(s) {
      return [
        'abc'.indexOf('c'),
        'abcdefghij'.indexOf('j'),
        'abcdefghij'.lastIndexOf('a'),
        '0123456789abcdefX'.indexOf('X'),
        '0123456789abcdefX'.lastIndexOf('0'),
        '0123456789abcdef0123456789abcdefZ'.indexOf('Z'),
        s.indexOf('::'),
        s.lastIndexOf('::'),
      ].join(',');
    }
    function sortCases() {
      const sorted = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20];
      const rev = sorted.slice().reverse();
      const mix = [9, 1, 8, 2, 7, 3, 6, 4, 5, 0, 19, 11, 18, 12, 17, 13, 16, 14, 15, 10];
      sorted.sort((a, b) => a - b);
      rev.sort((a, b) => a - b);
      mix.sort((a, b) => a - b);
      return sorted[0] + ':' + rev[0] + ':' + mix[0] + ':' + mix[19];
    }
    let out = '';
    for (let i = 0; i < 50; i++) {
      const a = runRx('a=1//b=2//c=3');
      const b = runRx('plain_no_slash');
      const c = runRx('  JavaScript:alert(1)');
      const d = simdFind('foo::bar::baz::qux::end');
      const e = sortCases();
      const o = { a: i, b: 'x', c: i + 1 };
      const k = Object.keys(o).join(',') + '/' + Object.values(o).join(',') + '/' + Object.entries(o).length;
      out = [a, b, c, d, e, k].join(';');
    }
    out`,
  "wave20 closed-closure str-replace-rx array-iter-slice": `
    function makeAdder(a, b) {
      return function (c) { return a + b + c; };
    }
    function makeShared(x) {
      const inc = function () { x = x + 1; return x; };
      return function () { return inc() * 10 + x; };
    }
    function iterSum(arr) {
      const it = arr.values();
      let sum = 0, step = it.next();
      while (!step.done) {
        sum += step.value;
        step = it.next();
      }
      const after = it.next();
      return sum + (after.done ? 1000 : 0);
    }
    function sliceOps(arr) {
      const a = arr.slice();
      const b = arr.slice(1);
      const c = arr.slice(1, -1);
      const d = arr.slice(3, 1);
      return a.length + ':' + b.join(',') + ':' + c.join(',') + ':' + d.length;
    }
    function replOps(s, pat) {
      return s.replace(/\\+/g, ' ') + '|' + s.replace(/([a-z]+)=(\\d+)/g, '$1:$2') + '|' + s.replace(pat, '_');
    }
    let out = '';
    for (let i = 0; i < 60; i++) {
      const f = makeAdder(i, 10);
      const g = makeShared(i);
      out = [
        f(5),
        g(),
        iterSum([1, 2, 3, i]),
        sliceOps([10, 20, 30, 40, i]),
        replOps('a+b+c=1+d=2', i % 2 === 0 ? '+' : /\\+/),
      ].join(';');
    }
    const holey = [1, , 3];
    const hs = holey.slice(0, 3);
    out + ';' + (1 in hs)`,
  "wave21 array-indexof uri-direct str-trim-last coll-next join-i32": `
    const words = ['series', 'dataset', 'grid', 'polar', 'radar'];
    const ints = [10, 20, 30, 0, -5];
    const floats = [1.5, NaN, -0, 2.5];
    function arrSearch(w, n) {
      return [
        words.indexOf(w),
        words.indexOf(w, 2),
        words.includes(w),
        ints.indexOf(n),
        ints.indexOf(-0),
        ints.includes(n, -2),
        floats.indexOf(NaN),
        floats.includes(NaN),
        floats.indexOf(0),
      ].join(',');
    }
    function strAndUri(s) {
      return [
        s.trim(),
        s.trimStart(),
        s.trimEnd(),
        'ab_cd_ab_ef'.lastIndexOf('ab'),
        'ab_cd_ab_ef'.lastIndexOf('ab', 5),
        'ab_cd_ab_ef'.lastIndexOf('ab', 0),
        'ab_cd_ab_ef'.lastIndexOf('z'),
        String(s),
        typeof new String(s),
        encodeURIComponent('a b/c?1'),
        decodeURIComponent('a%20b%2Fc%3F1'),
        decodeURI('https://x.io/a%20b%2Fc%3Fd'),
      ].join('|');
    }
    function collIter() {
      const m = new Map([['a', 1], ['b', 2]]);
      const it = m.values();
      const s = new Set([10, 20]);
      const sit = s.values();
      return [it.next().value, it.next().value, it.next().done, sit.next().value, sit.next().value, sit.next().done].join(',');
    }
    function joinCases(i) {
      return [
        [1, 2, 3, i].join('-'),
        ['a', null, i, undefined, 'b'].join(','),
        ['only'].join(','),
        ['foo', 'bar'].join(''),
      ].join('|');
    }
    let out = '';
    for (let i = 0; i < 60; i++) {
      out = [
        arrSearch(i % 2 === 0 ? 'polar' : 'missing', i % 2 === 0 ? 30 : 99),
        strAndUri(' \\u00A0hello\\t '),
        collIter(),
        joinCases(i),
      ].join(';');
    }
    let uriErr = '';
    try { decodeURIComponent('%E0%A4%A'); } catch (e) { uriErr = e.name; }
    const sparse = [1, , 3];
    out + ';' + uriErr + ';' + sparse.indexOf(undefined) + ';' + sparse.includes(undefined)`,
  "wave22 gc-sweep elem-obj codegen-tee rx-64-alts": `
    const kwRe = /\\b(?:as|async|await|break|case|catch|class|const|continue|debugger|default|delete|do|else|enum|export|extends|finally|for|from|function|get|if|implements|import|in|instanceof|interface|let|new|null|of|package|private|protected|public|return|set|static|super|switch|this|throw|try|typeof|undefined|var|void|while|with|yield)\\b/g;
    function countKw(src) {
      kwRe.lastIndex = 0;
      let n = 0, m;
      while ((m = kwRe.exec(src)) !== null) n += m[0].length;
      return n;
    }
    function objElemOps(o, d, k) {
      let s = 0;
      if (!(o[0] === 999)) s += o[0] + o[2];
      s += o[k] + d[k];
      if (o['missing_never_interned'] === undefined) s += 1;
      return s;
    }
    function strLenAll(a, b) {
      const rope = a + b + a + b + a + b;
      const sl = rope.slice(2, 20);
      return [a.length, b.length, 'café'.length, '😀'.length, rope.length, sl.length].join(',');
    }
    const objWithElems = { 0: 10, 2: 20, alpha: 5 };
    const dictObj = { alpha: 7, beta: 8 };
    delete dictObj.beta;
    let out = '';
    for (let i = 0; i < 120; i++) {
      const tmp = { x: i, y: i + 1 };
      const arr = [i, i + 1, i + 2];
      const fn = function (z) { return z + tmp.x; };
      if (i % 30 === 0) { const err = new Error('e' + i); out = err.message; }
      out = [
        countKw('async function foo(x) { if (x) return await yield x; else while (x) break; }'),
        objElemOps(objWithElems, dictObj, 'alpha'),
        strLenAll('short', '0123456789abcdef0123456789'),
        fn(arr.length) + ':' + ('v=' + i + '/' + (i + 0.5) + '/' + true),
      ].join('|');
    }
    out`,
  "wave23 gc-proto-epoch obj-to-string arr-join math-pow concat-typed": `
    const toStr = Object.prototype.toString;
    function typeTag(v) {
      return toStr.call(v);
    }
    function powOps(x) {
      return [
        Math.pow(x, 0),
        Math.pow(NaN, 0),
        Math.pow(x, 1),
        Math.pow(x, 2),
        Math.pow(-0, 2),
        Math.pow(x, 3),
        Object.is(Math.pow(-0, 3), -0),
      ].join(',');
    }
    function concatAndJoin(i) {
      const a = [1, 2, i].concat([3, 4]);
      const b = [1.5, 2.5].concat([3.5, i + 0.5]);
      const c = [].concat([i, i + 1]);
      const d = ['x', 'y'].concat(['z']);
      const m = a.map((v) => v * 2).filter((v) => v > 2).reduce((s, v) => s + v, 0);
      return a.join('-') + '|' + b.join() + '|' + c.join(':') + '|' + d.join('') + '|' + m;
    }
    const tagged = { [Symbol.toStringTag]: 'CustomTag' };
    let out = '';
    for (let i = 0; i < 80; i++) {
      const tmp = { a: i, b: i + 1 };
      out = [
        typeTag(null),
        typeTag(undefined),
        typeTag(42),
        typeTag('hi'),
        typeTag([1]),
        typeTag(tmp),
        typeTag(tagged),
        powOps(i % 4 - 1.5),
        concatAndJoin(i),
      ].join(';');
    }
    out`,
  "wave24 spare-elements map-set-foreach template-fast any-uri-rx": `
    function makeTuples(n) {
      let sum = 0;
      for (let i = 0; i < n; i++) {
        const a = [i, i + 1];
        const b = [i + 0.5, i + 1.5, i + 2.5];
        const c = ['k' + i, a[0], b[1], true];
        const d = Array(3);
        d[1] = i;
        sum += a[1] + b[0] + c.length + (0 in d ? 10 : 1);
      }
      return sum;
    }
    function mapSetForEach() {
      const m = new Map([['a', 1], ['b', 2], ['c', 3]]);
      const s = new Set([10, 20, 30]);
      let acc = 0;
      m.forEach(function (v, k) { acc += v + k.charCodeAt(0); });
      s.forEach(function (v) { acc += v; });
      return acc;
    }
    function tplAndAny(x, y, re) {
      const t1 = \`head:\${x}-\${y}-\${true}\`;
      const t2 = \`uni:\${x}-\${'😀'}\`;
      const u = encodeURIComponent(x);
      const ok = re.test(x);
      const ex = re.exec(x);
      return [t1, t2, u, ok, ex ? ex[0] : ''].join('|');
    }
    const re = /[a-z]+/g;
    let out = '';
    for (let i = 0; i < 60; i++) {
      re.lastIndex = 0;
      const anyStr = i % 2 === 0 ? 'hello world' : 'foo/bar';
      out = [makeTuples(20), mapSetForEach(), tplAndAny(anyStr, i + 0.25, re)].join(';');
    }
    const obj = { toString() { return 'OBJ'; } };
    out + ';' + \`x=\${obj}\``,
  "wave25 rx-raw own-symbols num-to-string obj-collect": `
    const tokRe = /(\\s+)|(\\/\\/[^\\n]*)|("[^"]*")|(\\d+(?:\\.\\d+)?)|([A-Za-z_$][\\w$]*)|([{}()[\\];,.]+)/g;
    function tok(src) {
      tokRe.lastIndex = 0;
      let total = 0, m;
      while ((m = tokRe.exec(src)) !== null) {
        total += m[0].length + m.index;
        for (let g = 1; g <= 6; g++) if (m[g] !== undefined) total += g;
      }
      return total;
    }
    function numStr(n, f) {
      return [
        n.toString(),
        n.toString(10),
        n.toString(16),
        n.toString(2),
        (-2147483648).toString(2),
        f.toString(),
        f.toString(16),
      ].join('|');
    }
    function objOps(o, withSym) {
      const s1 = Object.getOwnPropertySymbols(o).length;
      const s2 = Object.getOwnPropertySymbols([1, 2]).length;
      const s3 = Object.getOwnPropertySymbols(withSym).length;
      const vs = Object.values(o).join(',');
      const es = Object.entries(o).map((p) => p[0] + ':' + p[1]).join(',');
      return [s1, s2, s3, vs, es].join('|');
    }
    const sym = Symbol('s');
    const symObj = { a: 1, [sym]: 2 };
    let out = '';
    for (let i = 0; i < 50; i++) {
      out = [
        tok('let x = 42.5; // hi\\nfoo("bar");'),
        numStr(255 - i, 12.5 + i),
        objOps({ a: i, b: 'ok', c: i * 2 }, symObj),
      ].join(';');
    }
    let badRadix = '';
    try { (10).toString(1); } catch (e) { badRadix = e.name; }
    const namedM = /(?<word>[a-z]+)/d.exec('123abc456');
    out + ';' + badRadix + ';' + namedM.groups.word + ':' + namedM.indices[1].join(',')`,
  "wave26 to-string-tag canon-inline numeric-sort gc-closure dict-set": `
    const toStr = Object.prototype.toString;
    class Custom { get [Symbol.toStringTag]() { return 'CustomGetter'; } }
    class PlainClass {}
    const tagged = { [Symbol.toStringTag]: 'MyTag' };
    const badTag = { [Symbol.toStringTag]: 42 };
    const nullObj = Object.create(null);
    for (let i = 0; i < 40; i++) nullObj['k' + i] = i;
    function checkTags(v) { return toStr.call(v); }
    const tagSamples = [
      new Map(), new Set(), new ArrayBuffer(4), new Uint8Array(2),
      new TypeError('e'), new PlainClass(), new Custom(), tagged, badTag,
      nullObj, Symbol('s'), 12n, null, undefined, 'x', 7, true, [1], () => 1, /a/, new Date(0),
    ];
    let tagOut = '';
    for (let r = 0; r < 20; r++) tagOut = tagSamples.map(checkTags).join(',');
    function cmpStr(s) {
      let c = 0;
      if (s === '') c += 1;
      if (s === 'a') c += 2;
      if (s === 'Identifier') c += 4;
      if (s === 'Literal') c += 8;
      return c;
    }
    let cmpSum = 0;
    for (let i = 0; i < 50; i++) {
      cmpSum += cmpStr('') + cmpStr('a') + cmpStr('Identifier') + cmpStr(('Ident' + 'ifier').slice(0)) + cmpStr('Lit' + 'eral') + cmpStr('other' + i);
    }
    const i32a = [9, -3, 0, 2147483647, -2147483648, 4, 4, -1];
    const i32d = i32a.slice();
    const f64a = [3.5, NaN, -0, 0, Infinity, -Infinity, 1.25, -2.5];
    let sortOut = '';
    for (let i = 0; i < 30; i++) {
      const a = i32a.slice().sort((x, y) => x - y);
      const b = i32d.slice().sort((x, y) => y - x);
      const c = f64a.slice().sort((x, y) => x - y);
      sortOut = a.join(',') + '|' + b.join(',') + '|' + c.map((v) => Object.is(v, -0) ? '-0' : String(v)).join(',');
    }
    const dict = {};
    const fns = [];
    for (let i = 0; i < 80; i++) {
      const rk = 'pre_' + ('key_' + (i % 45));
      dict[rk] = i;
      if (i % 3 === 0) fns.push(() => i);
    }
    const missing = dict['never_seen_key_xyz'];
    tagOut + ';' + cmpSum + ';' + sortOut + ';' + dict['pre_key_10'] + ';' + fns[5]() + ';' + String(missing)`,
  "wave27 sym-keyed-ic memory-effects closure-upval join-iter": `
    const sA = Symbol('a'), sB = Symbol('b'), sMiss = Symbol('miss');
    const proto = { [sB]: 77 };
    const o1 = Object.create(proto); o1[sA] = 11; o1.x = 5;
    const o2 = Object.create(proto); o2.y = 2; o2[sA] = 22;
    const dObj = Object.create(proto);
    for (let i = 0; i < 40; i++) dObj['k' + i] = i;
    dObj[sA] = 33;
    function readSym(o, k) { return o[k]; }
    function readMix(o, k) { return o[k]; }
    let symSum = 0;
    for (let i = 0; i < 60; i++) {
      symSum += readSym(o1, sA) + readSym(o2, sA) + readSym(o1, sB) + (readSym(o1, sMiss) || 0) + readSym(dObj, sA);
      symSum += (readMix(o1, i % 3 === 0 ? sA : i % 3 === 1 ? 'x' : 0) || 0);
    }
    function mkZero() { return (x) => x + 1; }
    function mkDup(v) { return () => v + v; }
    let clSum = 0;
    for (let i = 0; i < 40; i++) { clSum += mkZero()(i) + mkDup(i)(); }
    const re = /[a-z]+/g;
    let licmSum = 0;
    const box = { n: 3 };
    for (let i = 0; i < 30; i++) {
      re.lastIndex = 0;
      if (re.test('abc123')) licmSum += box.n + re.lastIndex;
      const sl = [1, 2, 3, 4].slice(1, 3);
      for (const v of sl.values()) licmSum += v + box.n;
      for (const k of [10.5, 20.5].keys()) licmSum += k;
    }
    const j1 = ['a', 'b', null, undefined, 42, 'é'].join('');
    const j2 = ['foo', 'bar', 'baz'].join(',');
    const j3 = [1, -2, 300, 0].join('-');
    const j4 = [1, , 3].join(':');
    symSum + ';' + clSum + ';' + licmSum + ';' + j1 + '|' + j2 + '|' + j3 + '|' + j4`,
  "wave28 alt-seq sym-set-elem eqz-peephole uri-bulk map-eq": `
    const trimRe = /^\\s+|\\s+$/g;
    const xmlRe = /(\\s+)|(<[^>]+>)|([^<]+)/g;
    const jsRe = /(\\s+)|(\\/\\/[^\\n]*)|("[^"]*")|(\\d+)|([A-Za-z_$][\\w$]*)|([{}()[\\];,.]+)/g;
    const prioRe = /(foo)|(foobar)/;
    const kwRe = /\\b(?:if|else|for|while|return|var|let|const)\\b/g;
    let rxOut = '';
    for (let i = 0; i < 30; i++) {
      const t = '   hello world   '.replace(trimRe, '');
      xmlRe.lastIndex = 0;
      const xmlToks = [];
      let m;
      while ((m = xmlRe.exec('<a> hi </a>')) !== null) {
        xmlToks.push((m[1] ? '1' : m[2] ? '2' : '3') + ':' + m[0]);
      }
      jsRe.lastIndex = 0;
      let jsCnt = 0;
      while ((m = jsRe.exec('let x = 42; // ok\\nreturn "a";')) !== null) {
        for (let g = 1; g <= 6; g++) if (m[g] !== undefined) jsCnt += g;
      }
      const pm = prioRe.exec('foobar');
      const kws = 'if (x) { return const_no; let y; }'.match(kwRe).join(',');
      rxOut = t + '|' + xmlToks.join('/') + '|' + jsCnt + '|' + pm[0] + ':' + pm[2] + '|' + kws;
    }
    const s1 = Symbol('s1'), s2 = Symbol('s2');
    const obj = {};
    const dict = {};
    for (let i = 0; i < 40; i++) dict['k' + i] = i;
    function setSym(o, k, v) { o[k] = v; }
    for (let i = 0; i < 40; i++) {
      setSym(obj, s1, i);
      setSym(obj, s2, i * 2);
      setSym(dict, s1, i + 5);
    }
    const ro = {};
    Object.defineProperty(ro, s1, { value: 99, writable: false });
    setSym(ro, s1, 1);
    const shortU = encodeURIComponent('hello world/a=1&b=é');
    const longU = encodeURIComponent('https://example.com/' + 'abc def/'.repeat(15) + 'é');
    const decU = decodeURIComponent(shortU);
    const map = new Map();
    map.set('hello_world', 1);
    map.set('café', 2);
    map.set(-0, 3);
    map.set(NaN, 4);
    const hit1 = map.get('hello_' + 'world');
    const hit2 = map.get('ca' + 'fé');
    const hit3 = map.get(0) + map.get(NaN);
    rxOut + ';' + obj[s1] + ',' + obj[s2] + ',' + dict[s1] + ',' + ro[s1] + ';' + decU + '|' + longU.length + ';' + hit1 + ',' + hit2 + ',' + hit3`,
  "wave29 parse-int-float find-index replace-session": `
    function pOps(s, f) {
      return [
        parseInt(s, 10),
        parseInt(s),
        parseInt('0xff'),
        parseInt('ff', 16),
        Object.is(parseInt('-0', 10), -0) ? '-0' : '0',
        parseInt(true, 36),
        parseInt(true, 10),
        parseFloat(f),
        parseFloat('120.5px'),
        parseFloat('.25'),
        Object.is(parseFloat('-0.0'), -0) ? '-0' : '0',
        parseFloat('1e3'),
      ].join(',');
    }
    let pOut = '';
    for (let i = 0; i < 40; i++) pOut = pOps('  ' + (100 + i) + 'px', '  ' + i + '.75em');
    const arr = [10, 20, 30, 40, 50];
    const holey = [1, , 3];
    let fiSum = 0;
    for (let i = 0; i < 40; i++) {
      fiSum += arr.findIndex((x) => x === 30);
      fiSum += arr.findIndex((x) => x === 99);
      fiSum += [].findIndex((x) => x > 0);
      fiSum += holey.findIndex((x) => x === undefined);
      fiSum += arr.reduce((a, b) => a + b, 0);
      fiSum += arr.map((x) => x + 1).filter((x) => x > 25).length;
    }
    const esc = { '&': '&amp;', '<': '&lt;', '>': '&gt;' };
    let rOut = '';
    for (let i = 0; i < 40; i++) {
      const r0 = 'a&b<c>d&e'.replace(/[&<>]/g, (m) => esc[m]);
      const r1 = 'foo-bar-baz-qux'.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
      rOut = r0 + '|' + r1;
    }
    pOut + ';' + fiSum + ';' + rOut`,
  "wave30 str-for-of rev-each fn-apply date-fast": `
    let sOut = '';
    for (let r = 0; r < 30; r++) {
      let buf = [];
      for (const ch of 'abc\\uD83D\\uDE00z') buf.push(ch);
      let brk = '';
      for (const ch of 'abcdef') { brk += ch; if (ch === 'c') break; }
      const it = 'xy'[Symbol.iterator]();
      sOut = buf.join(',') + '|' + brk + '|' + it.next().value + it.next().value + it.next().done;
    }
    let closed = 0;
    const sp = Object.getPrototypeOf(''[Symbol.iterator]());
    for (const ch of 'hello') {
      if (ch === 'e') { sp.return = () => { closed++; return { value: undefined, done: true }; }; break; }
    }
    delete sp.return;
    const nums = [1, 2, 3, 2, 5];
    const holey = [10, , 30];
    let revOut = '';
    for (let r = 0; r < 30; r++) {
      const fl = nums.findLast((x) => x < 4);
      const fli = nums.findLastIndex((x) => x === 2);
      const flh = holey.findLastIndex((x) => x === undefined);
      const rr = nums.reduceRight((a, b) => a * 10 + b, 0);
      const rr0 = [2, 3, 4].reduceRight((a, b) => a - b);
      const rrh = holey.reduceRight((a, b) => a + b);
      revOut = [fl, fli, flh, rr, rr0, rrh, [].findLastIndex(() => true)].join(',');
    }
    function sum3(a, b, c) { return (this ? this.base : 0) + (a || 0) + (b || 0) + (c || 0); }
    const ctx = { base: 100 };
    let appSum = 0;
    for (let r = 0; r < 30; r++) {
      appSum += sum3.apply(ctx, [1, 2, 3]) + sum3.apply(ctx, [1.5, 2.5]) + sum3.apply(ctx, null) + sum3.apply(ctx, [1, , 3]);
    }
    let dSum = 0;
    const d1 = new Date(1700000000000);
    for (let r = 0; r < 30; r++) {
      const d2 = new Date(1700000000000 + r * 1000);
      const d3 = new Date(d2);
      dSum += (d3 - d1) + (d2 > d1 ? 1 : 0);
    }
    const dCustom = new Date(100);
    dCustom.valueOf = () => 7;
    sOut + ';' + closed + ';' + revOut + ';' + appSum + ';' + dSum + ';' + (+dCustom)`,
  "wave31 wasm-str-iter set-iter template-ascii assign-frozen": `
    function sumStr(s) {
      let c = 0;
      for (const ch of s) c += ch.codePointAt(0);
      return c;
    }
    function brkStr(s) {
      let out = '';
      for (const ch of s) { out += ch; if (ch === 'c') break; }
      return out;
    }
    let strSum = 0, strBrk = '';
    for (let i = 0; i < 40; i++) {
      strSum += sumStr('hello\\uD83D\\uDE00world') + sumStr('');
      strBrk = brkStr('abcdef');
    }
    const set = new Set([10, 20, 30, 40]);
    let setSum = 0;
    for (let i = 0; i < 40; i++) {
      for (const v of set) { setSum += v; if (v === 30) break; }
    }
    let setClosed = 0;
    const setIterProto = Object.getPrototypeOf(set[Symbol.iterator]());
    for (const v of set) {
      if (v === 20) { setIterProto.return = () => { setClosed++; return { value: undefined, done: true }; }; break; }
    }
    delete setIterProto.return;
    const frozen = Object.freeze({ a: 1, b: 2, c: 3 });
    const withHidden = { x: 10 };
    Object.defineProperty(withHidden, 'secret', { value: 99, enumerable: false });
    let objOut = '';
    for (let i = 0; i < 40; i++) {
      const c1 = Object.assign({}, frozen);
      const c2 = Object.assign({}, {}, withHidden);
      const t = \`v=\${i}:\${c1.a + c1.b + c1.c}:\${c2.x}:\${'secret' in c2}\`;
      const a3 = [i, i + 1, i + 2];
      const f3 = [i + 0.5, i + 1.5, i + 2.5];
      objOut = t + '|' + a3.join(',') + '|' + f3.join(',');
    }
    strSum + ';' + strBrk + ';' + setSum + ';' + setClosed + ';' + objOut`,
  "wave32 str-match-search close-upvals ascii-iter lazy-until forward-bind": `
    var gAcc = 0;
    function incGlobal(x) {
      try { gAcc = gAcc + x; return gAcc; } finally { gAcc = gAcc + 1; }
    }
    let rxOut = '';
    const cmRe = /\\/\\*[\\s\\S]*?\\*\\//g;
    const xmlRe = /(<!--[\\s\\S]*?-->)|(<[^>]+>)|([^<]+)/g;
    const qRe = /".*?"/g;
    for (let i = 0; i < 30; i++) {
      const m1 = '/*a*b*/ x /*c*/'.match(cmRe).join('|');
      const m2 = 'foo123bar'.match(/(\\d+)/)[1];
      const m3 = 'abc'.match(/\\d+/);
      const s1 = 'hello world'.search(/wor/);
      const s2 = 'hello'.search(/xyz/);
      const qm = '"a\\nb" "ok"'.match(qRe).join('|');
      const xm = '<!-- hi --><a>t</a>'.match(xmlRe).join('|');
      rxOut = m1 + ':' + m2 + ':' + String(m3) + ':' + s1 + ':' + s2 + ':' + qm + ':' + xm;
    }
    function loopClosures(n) {
      const fns = [];
      for (let i = 0; i < n; i++) { let v = i * 2; fns.push(() => v); }
      return fns.reduce((a, f) => a + f(), 0);
    }
    let clSum = 0;
    for (let r = 0; r < 30; r++) clSum += loopClosures(6);
    function iterSum(s) { let t = 0; for (const c of s) t += c.codePointAt(0); return t; }
    let itSum = 0;
    const longAscii = 'abcdefghij'.repeat(5);
    for (let r = 0; r < 30; r++) {
      itSum += iterSum('short') + iterSum(longAscii) + iterSum('a') + iterSum('') + iterSum('café\\uD83D\\uDE00');
      incGlobal(r);
    }
    function add4(a, b, c, d) { return (this ? this.k : 0) + a + b + c + d; }
    const b0 = add4.bind({ k: 10 });
    const b2 = add4.bind({ k: 20 }, 1, 2);
    let callSum = 0;
    for (let r = 0; r < 30; r++) {
      const a4 = [1, 2, 3, 4];
      const f4 = [0.5, 1.5, 2.5, 3.5];
      callSum += add4.apply({ k: 5 }, a4) + add4.apply({ k: 5 }, f4) + b0(1, 2, 3, 4) + b2(3, 4);
    }
    rxOut + ';' + clSum + ';' + itSum + ';' + gAcc + ';' + callSum`,
  "wave33 str-order-inline set-named-cell has-own-cell inline-captured apply-direct": `
    function countRanges(s) {
      let d = 0, a = 0;
      for (let i = 0; i < s.length; i++) {
        const c = s[i];
        if (c >= '0' && c <= '9') d++;
        else if (c >= 'a' && c <= 'z') a++;
      }
      return d * 100 + a + ('ab' < 'ac' ? 1 : 0) + ('' < 'a' ? 2 : 0);
    }
    function checkTruthy(v) { return v ? 1 : 0; }
    const trVals = [0, 1, -1, 0.0, 0.5, NaN, '', 'a', 'hello', null, undefined, false, true, {}, Symbol('s'), 0n, 1n];
    let trSum = 0, rngSum = 0;
    for (let i = 0; i < 40; i++) {
      rngSum += countRanges('a1b2c9Z0!');
      for (let j = 0; j < trVals.length; j++) trSum += checkTruthy(trVals[j]);
    }
    function setKey(o, k, v) { o[k] = v; }
    function hasKey(o, k) { return Object.prototype.hasOwnProperty.call(o, k); }
    const box = { a: 1, b: 2, c: 3 };
    const frozen = Object.freeze({ a: 10 });
    let ownSum = 0;
    for (let i = 0; i < 50; i++) {
      setKey(box, 'a', i);
      setKey(box, 'b', i * 2);
      setKey(frozen, 'a', 99);
      ownSum += (hasKey(box, 'a') ? 1 : 0) + (hasKey(box, 'z') ? 2 : 0) + (hasKey(box, 'toString') ? 4 : 0);
    }
    function makeAdder(x) { let y = x + 1; return () => y++; }
    function callCaptured(n) { const fn = makeAdder(n); return fn() + fn(); }
    function capArgs() { var vals = arguments; return () => vals[0] + vals.length; }
    function callCapArgs(n) { return capArgs('t' + n)(); }
    function add3(a, b, c) { return (this ? this.base : 0) + (a || 0) + (b || 0) + (c || 0); }
    const ctx = { base: 10 };
    let capSum = 0, appSum = 0, caOut = '';
    for (let i = 0; i < 40; i++) {
      capSum += callCaptured(i);
      if (i < 4) caOut += callCapArgs(i) + ',';
      appSum += add3.apply(ctx, [1, 2, 3]) + add3.apply(ctx, [1.5, 2.5, 3.5]) + add3.apply(ctx, null) + add3.apply(ctx, [1, , 3]) + add3.apply(ctx, [5]);
    }
    rngSum + ';' + trSum + ';' + box.a + ',' + box.b + ',' + frozen.a + ',' + ownSum + ';' + capSum + ';' + caOut + ';' + appSum`,
  "wave34 each-wasm-loop strict-eq-inline has-own-cache poly-call-ctor": `
    const nums = [1, 2, 3, 4, 5, 6];
    const flts = [1.5, 2.5, 3.5];
    const holey = [10, , 30, 40];
    let feSum = 0, mapSum = 0, redSum = 0, predSum = 0;
    function addOne(x, i) { return x + i + (this ? this.k : 0); }
    function accFn(a, b, i) { return a + b + i; }
    function gt3(x) { return x > 3; }
    function isUndef(x) { return x === undefined; }
    const ctx = { k: 2 };
    for (let t = 0; t < 40; t++) {
      let s = 0;
      nums.forEach((x, i) => { s += x * (i + 1); });
      feSum += s;
      const m1 = nums.map(addOne, ctx);
      const m2 = flts.map(x => x * 2);
      mapSum += m1[0] + m1[5] + m2[1];
      redSum += nums.reduce(accFn, 10) + nums.reduce(accFn) + flts.reduce((a, b) => a + b);
      predSum += (nums.some(gt3) ? 1 : 0) + (nums.every(x => x > 0) ? 2 : 0) + nums.find(gt3) + nums.findIndex(gt3) + (holey.find(isUndef) === undefined ? 10 : 0) + holey.findIndex(isUndef);
    }
    const mutArr = [1, 2, 3, 4];
    let mutSum = 0;
    mutArr.forEach((x, i, a) => { mutSum += x; if (i === 0) a.pop(); });
    function eqCheck(a, b) { return a === b ? 1 : 0; }
    const eqPairs = [[0, -0], [NaN, NaN], [1, 1.0], ['a', 'a'], ['a', 'b'], ['foo' + 'bar', 'foobar'], ['foo' + 'bar', 'foobaz'], [1n, 1n], [1n, 2n], [null, undefined], [1, '1'], [ctx, ctx], [ctx, {}]];
    let eqSum = 0;
    for (let t = 0; t < 40; t++) {
      for (let j = 0; j < eqPairs.length; j++) eqSum += eqCheck(eqPairs[j][0], eqPairs[j][1]) << j;
    }
    const big = { k0:0, k1:1, k2:2, k3:3, k4:4, k5:5, k6:6, k7:7, k8:8, k9:9 };
    let hoSum = 0;
    for (let t = 0; t < 40; t++) {
      for (const k in big) if (Object.prototype.hasOwnProperty.call(big, k)) hoSum++;
      if (Object.prototype.hasOwnProperty.call(big, 'missing')) hoSum += 100;
      if (Object.prototype.hasOwnProperty.call(big, 'toString')) hoSum += 200;
    }
    function fA(x) { return this.k + x; }
    function fB(x) { return this.k - x; }
    function CA(x) { this.v = x + 1; }
    function CB(x) { this.v = x * 2; }
    function z0() { return this.k; }
    let polySum = 0;
    for (let t = 0; t < 40; t++) {
      const f = (t & 1) ? fA : fB;
      const C = (t & 1) ? CA : CB;
      polySum += f.call(ctx, t) + new C(t).v + fA.apply(ctx, [t, 99, 100]) + z0.apply(ctx, [1, 2]);
    }
    feSum + ';' + mapSum + ';' + redSum + ';' + predSum + ';' + mutSum + ';' + eqSum + ';' + hoSum + ';' + polySum`,
  "wave35 filter-empty-each indexof-wasm str-split-rope empty-eq has-own-256": `
    const nums = [1, 2, 3, 4, 5, 6];
    const empty = [];
    const holey = [10, , 30];
    const objs = [{ a: 1 }, { a: 2 }, { a: 3 }];
    const symA = Symbol('a'), symB = Symbol('b');
    const mixed = [objs[0], null, undefined, '', symA, 'foo' + 'bar'];
    let fltSum = 0, empSum = 0, idxSum = 0, strSum = 0;
    for (let t = 0; t < 40; t++) {
      const evens = nums.filter(x => (x & 1) === 0);
      fltSum += evens.length + evens[0] + evens[2];
      const hoFlt = holey.filter(x => x > 15);
      fltSum += hoFlt.length + hoFlt[0];
      let c = 0;
      empty.forEach(() => { c++; });
      empSum += c + (empty.some(() => true) ? 1 : 0) + (empty.every(() => false) ? 2 : 0) + (empty.find(() => true) === undefined ? 4 : 0) + empty.findIndex(() => true) + empty.reduce((a, b) => a + b, 7);
      idxSum += nums.indexOf(4) + (nums.includes(99) ? 10 : 0) + empty.indexOf(1) + mixed.indexOf(objs[0]) + mixed.indexOf(null) + mixed.indexOf(undefined) + mixed.indexOf('') + mixed.indexOf(symA) + mixed.indexOf(symB) + mixed.indexOf('foobar') + (mixed.includes(symA) ? 1 : 0);
      const rope = ('a,b,c,' + 'd,e,f,g').repeat(2);
      const parts = rope.split(',');
      strSum += parts.length + parts[0].length + rope.indexOf('d') + rope.indexOf('') + (parts[0] === '' ? 1 : 0) + ('' === '' ? 2 : 0) + ('x' === '' ? 4 : 0) + ('ab' + 'cd').length;
    }
    const big = {};
    for (let i = 0; i < 80; i++) big['p' + i] = i;
    let ho = 0;
    for (let t = 0; t < 10; t++) {
      for (const k in big) if (Object.prototype.hasOwnProperty.call(big, k)) ho++;
      if (Object.prototype.hasOwnProperty.call({}, 'p0')) ho += 1000;
    }
    fltSum + ';' + empSum + ';' + idxSum + ';' + strSum + ';' + ho`,
  "wave36 spare-elements bound-fast indexof-str-skip obj-hot": `
    let arrSum = 0;
    for (let i = 0; i < 600; i++) {
      const a1 = [i], a2 = [i, i + 1], a3 = [i + 0.5, 1.5, 2.5], a4 = ['x', i, null, true];
      arrSum += a1[0] + a2[1] + a3[0] + a4[1];
    }
    function sum4(a, b, c, d) {
      return (this && this.base ? this.base : 0) + (a || 0) + (b || 0) + (c || 0) + (d || 0);
    }
    const ctx = { base: 10 };
    const b0 = sum4.bind(ctx);
    const b1 = sum4.bind(ctx, 1);
    const b2 = b1.bind({ base: 999 }, 2);
    const bNull = sum4.bind(null, 5);
    const bPrim = sum4.bind(7, 1);
    let bindSum = 0;
    for (let i = 0; i < 50; i++) {
      bindSum += b0() + b0(1, 2) + b1(3, 4) + b2(5, 6) + bNull(2) + bPrim(2);
    }
    const tags = ['div', 'span', 'section', 'article', 'footer'];
    const ids = [10, 20, 30, 40];
    let idxSum = 0;
    for (let i = 0; i < 50; i++) {
      idxSum += tags.indexOf('article') + tags.indexOf('missing') + ids.indexOf(30) + (tags.includes('span') ? 1 : 0);
    }
    const target = { a: 1, b: 2 };
    Object.defineProperty(target, 'c', { value: 3, writable: true, enumerable: true, configurable: true });
    let objSum = 0;
    for (let i = 0; i < 40; i++) {
      const copy = Object.assign({}, target);
      objSum += Object.keys(copy).length + copy.c;
    }
    arrSum + ';' + bindSum + ';' + idxSum + ';' + objSum`,
  "wave37 int-named-cache fast-js-proto-regex opt-unbox-folds dict-elem-read": `
    const blob = { '55': [1, 2], '59': [3, 4], '67': [5, 6], '123': [7, 8] };
    function getBlob(k) { const v = blob[k]; return Array.isArray(v) ? v[0] + v[1] : -1; }
    let blobSum = 0;
    const keys = [55, 59, 67, 123, 99];
    for (let t = 0; t < 40; t++) {
      for (let j = 0; j < keys.length; j++) blobSum += getBlob(keys[j]);
    }
    const jsProto = /^[\\u0000-\\u001F ]*j[\\r\\n\\t]*a[\\r\\n\\t]*v[\\r\\n\\t]*a[\\r\\n\\t]*s[\\r\\n\\t]*c[\\r\\n\\t]*r[\\r\\n\\t]*i[\\r\\n\\t]*p[\\r\\n\\t]*t[\\r\\n\\t]*:/i;
    const btRe = /^[a-z]*abc/;
    const capBt = /^(a*)abc/;
    const urls = ['https://react.dev', 'javascript:void(0)', '  \\x01Ja\\tv\\na\\rscript:1', 'xjavascript:1', '/docs/intro'];
    let rxSum = 0;
    for (let t = 0; t < 40; t++) {
      for (let j = 0; j < urls.length; j++) rxSum += jsProto.test(urls[j]) ? (1 << j) : 0;
      rxSum += (btRe.test('aaabc') ? 32 : 0) + (btRe.test('aaabd') ? 64 : 0) + capBt.exec('aaaaabc')[1].length;
    }
    const dictObj = { a: 1, b: 2 };
    delete dictObj.a;
    dictObj[0] = 11; dictObj[1] = 22; dictObj[2] = 33;
    function readIdx(o, i) { return o[i]; }
    const arr3 = [100, 200, 300];
    let elemSum = 0;
    for (let t = 0; t < 40; t++) {
      elemSum += readIdx(dictObj, t % 3) + readIdx(arr3, t % 3);
    }
    function arith(x) { return (((x | 0) & 255) & 63) + ((x << 1) << 2) + (x & (x | 7)); }
    let optSum = 0;
    for (let t = 0; t < 40; t++) optSum += arith(t);
    blobSum + ';' + rxSum + ';' + elemSum + ';' + optSum`,
  "wave38 int-named-absent fast-regex-simd bool-num-str-ctor mixed-getprop": `
    const nullObj = Object.create(null);
    nullObj['10'] = 100;
    const plainObj = { '20': 200 };
    function readInt(o, k) { return o[k]; }
    let intSum = 0;
    for (let t = 0; t < 40; t++) {
      intSum += (readInt(nullObj, 10) || 0) + (readInt(nullObj, 77) || 1) + (readInt(plainObj, 20) || 0) + (readInt(plainObj, 77) || 2);
    }
    Object.prototype[77] = 500;
    const afterProto = (readInt(plainObj, 77) || 0) + (readInt(nullObj, 77) || 0);
    delete Object.prototype[77];
    const slashRe = /\\/+/g;
    const flagsRe = /[imsuy]*$/;
    const kwRe = /\\b(?:red|green|blue)\\b/g;
    let rxSum = 0;
    for (let t = 0; t < 40; t++) {
      rxSum += 'a///b//c/d'.split(slashRe).length + flagsRe.exec('abcgi')[0].length + ('red greenx blue'.match(kwRe) || []).length;
    }
    function testCtors(v) {
      return (Boolean(v) ? 1 : 0) + (Boolean() ? 2 : 0) + (String(v).length) + String().length;
    }
    function testNum(v) { return Number(v) || 0; }
    const vals = [0, 1, -2.5, '', '42', null, undefined, false, true, { a: 1 }];
    let ctorSum = 0;
    for (let t = 0; t < 40; t++) {
      for (let j = 0; j < vals.length; j++) ctorSum += testCtors(vals[j]) + testNum(vals[j]);
      ctorSum += Number() + Number(10n) + String(Symbol('s')).length + String(12n).length;
    }
    function mixedProp(x) { return x.length || x.foo || 0; }
    const mVals = ['hello', [1, 2, 3], { foo: 9 }, Symbol('k'), 12];
    let mpSum = 0;
    for (let t = 0; t < 40; t++) {
      for (let j = 0; j < mVals.length; j++) mpSum += mixedProp(mVals[j]);
    }
    function mixedKey(o, k) { return o[k]; }
    const mkObj = { a: 5, '0': 7 };
    let mkSum = 0;
    for (let t = 0; t < 40; t++) mkSum += mixedKey(mkObj, t & 1 ? 'a' : 0);
    intSum + ',' + afterProto + ';' + rxSum + ';' + ctorSum + ';' + mpSum + ';' + mkSum`,
  "wave40_41 has-own int-elem keyed-get named-set get-any cache": `
    function hasOwn(o, k) { return o.hasOwnProperty(k); }
    function hasOwnCall(o, k) { return Object.prototype.hasOwnProperty.call(o, k); }
    function readInt(o, i) { return o[i]; }
    function readKey(o, k) { return o[k]; }
    function writeKey(o, k, v) { o[k] = v; }
    function readV(o) { return o.v; }

    const dynInline = {};
    for (let i = 0; i < 4; i++) dynInline['s' + i] = i;
    const dynOverflow = {};
    for (let i = 0; i < 16; i++) dynOverflow['o' + i] = i;
    const empty = {};
    const dict = {};
    for (let i = 0; i < 80; i++) dict['d' + i] = i;
    delete dict.d40;
    const dense = [10, 20, 30, 40];
    const nullProto = Object.create(null);
    nullProto[5] = 555;
    const plain = { 5: 500 };
    const intObj = {};
    intObj[0] = 1; intObj[5] = 2; intObj[15] = 3;

    let hasSum = 0;
    for (let t = 0; t < 30; t++) {
      hasSum += hasOwn(dynInline, 's' + (t % 4)) ? 1 : 0;
      hasSum += hasOwn(dynInline, 's' + (t + 10)) ? 2 : 0;
      hasSum += hasOwn(dynOverflow, 'o' + (t % 16)) ? 4 : 0;
      hasSum += hasOwn(dynOverflow, 'o' + (t + 20)) ? 8 : 0;
      hasSum += hasOwn(empty, 'x' + t) ? 16 : 0;
      hasSum += hasOwn(dict, 'd' + (t % 80)) ? 32 : 0;
      hasSum += hasOwn(dict, 'd40') ? 64 : 0;
      hasSum += hasOwn(dense, t % 4) ? 128 : 0;
      hasSum += hasOwn(dense, '4') ? 256 : 0;
      hasSum += hasOwn(dense, 'length') ? 512 : 0;
    }
    let intHas = 0;
    for (let t = 0; t < 20; t++) {
      intHas += (hasOwn(intObj, 0) ? 1 : 0) + (hasOwn(intObj, 5) ? 2 : 0) + (hasOwn(intObj, 15) ? 4 : 0) + (hasOwn(intObj, -1) ? 8 : 0);
      intHas += (hasOwnCall(nullProto, 0) ? 16 : 0) + (hasOwnCall(nullProto, 5) ? 32 : 0) + (hasOwnCall(nullProto, 15) ? 64 : 0) + (hasOwnCall(nullProto, -1) ? 128 : 0);
      intHas += (hasOwnCall(plain, 0) ? 256 : 0) + (hasOwnCall(plain, 5) ? 512 : 0) + (hasOwnCall(plain, 15) ? 1024 : 0) + (hasOwnCall(plain, -1) ? 2048 : 0);
    }

    const intInline = { 3: 33, 7: 77 };
    const intOverflow = {};
    for (let i = 0; i < 14; i++) intOverflow[i * 2] = i * 100;
    let intRead = 0;
    for (let t = 0; t < 30; t++) {
      intRead += (readInt(intInline, 3) || 0) + (readInt(intInline, 7) || 0) + (readInt(intInline, 42) || 0);
      intRead += (readInt(intOverflow, (t % 14) * 2) || 0) + (readInt(intOverflow, 99) || 0) + (readInt(intOverflow, 42) || 0);
      intRead += (readInt(nullProto, 5) || 0) + (readInt(nullProto, 42) || 0);
      intRead += (readInt(plain, 5) || 0) + (readInt(plain, 42) || 0);
    }

    const litObj = { alpha: 1, beta: 2, gamma: 3, delta: 4 };
    const missingKey = 'wave' + '41' + 'Missing';
    let strRead = 0;
    for (let t = 0; t < 30; t++) {
      strRead += (readKey(litObj, 'alpha') || 0) + (readKey(litObj, 'beta') || 0) + (readKey(litObj, 'gamma') || 0) + (readKey(litObj, 'delta') || 0);
      strRead += (readKey(litObj, 'missing') || 0) + (readKey(litObj, 'k' + t) || 0);
      strRead += (readKey(empty, 'k' + t) || 0) + (readKey(nullProto, 'k' + t) || 0);
    }

    let protoInt = 0;
    let protoStr = 0;
    try {
      Object.prototype[42] = 777;
      protoInt += (readInt(plain, 42) || 0) + (readInt(intInline, 42) || 0) + (readInt(intOverflow, 42) || 0);
      protoInt += readInt(nullProto, 42) === undefined ? 1 : 0;
      delete Object.prototype[42];
      protoInt += (readInt(plain, 42) === undefined ? 10 : 0) + (readInt(intInline, 42) === undefined ? 20 : 0) + (readInt(intOverflow, 42) === undefined ? 40 : 0);
      Object.prototype.wave41Missing = 99;
      protoStr += readKey(litObj, missingKey) + readKey(empty, missingKey) + readKey(litObj, 'wave41Missing');
      protoStr += readKey(nullProto, missingKey) === undefined ? 1 : 0;
      delete Object.prototype.wave41Missing;
      protoStr += (readKey(litObj, missingKey) === undefined ? 10 : 0) + (readKey(empty, 'wave41Missing') === undefined ? 20 : 0);
    } finally {
      delete Object.prototype[42];
      delete Object.prototype.wave41Missing;
    }

    const grow = {};
    let writeSum = 0;
    let writeChecks = 0;
    for (let t = 0; t < 12; t++) {
      for (let i = 0; i < 16; i++) {
        writeKey(grow, 'p' + i, t * 100 + i);
        let junk = null;
        for (let g = 0; g < 300; g++) junk = { a: g, b: 'j' + g, c: [g] };
        if (junk.a < 0) writeChecks++;
      }
      writeKey(grow, 'p3', 5000 + t);
      writeKey(grow, 'p15', 6000 + t);
      for (let i = 0; i < 16; i++) {
        const expected = i === 3 ? 5000 + t : i === 15 ? 6000 + t : t * 100 + i;
        writeChecks += readKey(grow, 'p' + i) === expected ? 1 : -1000;
      }
      writeSum += Object.keys(grow).length;
    }

    const baseProto = { v: 10 };
    const ownInline1 = { v: 1, a: 1 };
    const ownInline2 = { v: 2, a: 2, b: 3 };
    const ownOverflow = {};
    for (let i = 0; i < 14; i++) ownOverflow['f' + i] = i;
    ownOverflow.v = 3;
    const inherited1 = Object.create(baseProto);
    inherited1.x = 1;
    const inherited2 = Object.create(baseProto);
    inherited2.x = 2; inherited2.y = 3;
    const absent1 = { x: 1 };
    const absent2 = { y: 2, z: 3 };
    const shapes = [ownInline1, ownInline2, ownOverflow, inherited1, inherited2, absent1, absent2];
    let polySum = 0;
    for (let t = 0; t < 40; t++) {
      for (let s = 0; s < shapes.length; s++) {
        const v = readV(shapes[s]);
        polySum += v === undefined ? -1 : v;
      }
    }
    baseProto.v = 50;
    let polyAfter = 0;
    for (let t = 0; t < 20; t++) {
      polyAfter += (readV(inherited1) || 0) + (readV(inherited2) || 0) + (readV(ownInline1) || 0) + (readV(absent1) || 0);
    }
    baseProto.v = 77;
    const polyAfter2 = readV(inherited1) + readV(inherited2) + (readV(absent1) === undefined ? 1 : 0);

    hasSum + ',' + intHas + ';' + intRead + ',' + protoInt + ';' + strRead + ',' + protoStr + ';' + writeSum + ',' + writeChecks + ';' + polySum + ',' + polyAfter + ',' + polyAfter2`,
  "wave43_44 tokenizer simd-indexof rx-reject virtual-array": `
    const bs = String.fromCharCode(92);
    const dq = String.fromCharCode(34);
    const sq = String.fromCharCode(39);
    const nl = String.fromCharCode(10);
    const tokSrc = '  // hi' + nl + '/* block */ ' + dq + 'a' + bs + dq + 'b' + bs + bs + 'c' + dq + ' ' + sq + 'x' + bs + sq + 'y' + sq + ' 42 3.14 foo_1 +===;';
    const tokRe = /(\\s+)|(\\/\\/[^\\n]*|\\/\\*[^]*?\\*\\/)|("(?:[^"\\\\]|\\\\.)*"|'(?:[^'\\\\]|\\\\.)*')|(\\d+(?:\\.\\d+)?)|([A-Za-z_$][\\w$]*)|([{}()[\\];,.]|[<>=!+\\-*\\/%&|^?:~]+)/g;
    const tokWant = [
      ['  ', 1],
      ['// hi', 2],
      [nl, 1],
      ['/* block */', 2],
      [' ', 1],
      [dq + 'a' + bs + dq + 'b' + bs + bs + 'c' + dq, 3],
      [' ', 1],
      [sq + 'x' + bs + sq + 'y' + sq, 3],
      [' ', 1],
      ['42', 4],
      [' ', 1],
      ['3.14', 4],
      [' ', 1],
      ['foo_1', 5],
      [' ', 1],
      ['+===', 6],
      [';', 6],
    ];
    let tokCount = 0;
    let tokGood = 0;
    let tokBad = 0;
    const groupHits = [0, 0, 0, 0, 0, 0];
    for (let r = 0; r < 8; r++) {
      tokRe.lastIndex = 0;
      let m;
      let k = 0;
      while ((m = tokRe.exec(tokSrc)) !== null) {
        tokCount++;
        let g = 0;
        for (let j = 1; j <= 6; j++) {
          if (m[j] !== undefined) { g = j; break; }
        }
        if (g >= 1 && g <= 6) groupHits[g - 1]++;
        if (k < tokWant.length && m[0] === tokWant[k][0] && g === tokWant[k][1]) tokGood++;
        else tokBad++;
        k++;
      }
      if (k !== tokWant.length) tokBad += 1000;
    }

    const anchoredRe = /^[\\u0000-\\u001F ]*j[\\r\\n\\t]*a[\\r\\n\\t]*v[\\r\\n\\t]*a[\\r\\n\\t]*s[\\r\\n\\t]*c[\\r\\n\\t]*r[\\r\\n\\t]*i[\\r\\n\\t]*p[\\r\\n\\t]*t[\\r\\n\\t]*:/i;
    const plainRe = /abc/i;
    let reBits = 0;
    let reRej = 0;
    for (let r = 0; r < 8; r++) {
      if (!anchoredRe.test('/learn')) reRej++;
      if (!anchoredRe.test('https://example.com')) reRej++;
      if (!anchoredRe.test('ab')) reRej++;
      if (anchoredRe.test('  JaVaScRiPt:1')) reBits += 1;
      if (anchoredRe.test(String.fromCharCode(1) + String.fromCharCode(9) + 'javascript:void')) reBits += 2;
      if (plainRe.test('ABC')) reBits += 4;
      if (!plainRe.test('xyz')) reRej++;
      if (plainRe.test('abc')) reBits += 8;
    }
    let protoBits = 0;
    const origTest = RegExp.prototype.test;
    const origExec = RegExp.prototype.exec;
    try {
      RegExp.prototype.test = function (s) { return origTest.call(this, s) ? 'T' : 'F'; };
      protoBits += anchoredRe.test('/learn') === 'F' ? 1 : 0;
      protoBits += anchoredRe.test('  JaVaScRiPt:1') === 'T' ? 2 : 0;
      protoBits += plainRe.test('ABC') === 'T' ? 4 : 0;
    } finally {
      RegExp.prototype.test = origTest;
    }
    protoBits += anchoredRe.test('/learn') === false ? 8 : 0;
    protoBits += anchoredRe.test('  JaVaScRiPt:1') === true ? 16 : 0;
    try {
      RegExp.prototype.exec = function (s) { return { 0: 'X', index: 0, input: String(s) }; };
      protoBits += anchoredRe.test('zzz') === true ? 32 : 0;
      protoBits += plainRe.test('zzz') === true ? 64 : 0;
    } finally {
      RegExp.prototype.exec = origExec;
    }
    protoBits += anchoredRe.test('/learn') === false ? 128 : 0;
    protoBits += plainRe.test('abc') === true ? 256 : 0;

    const base128 = 'a'.repeat(128);
    const zOffs = [0, 1, 15, 16, 17, 31, 32, 63, 64, 99];
    let ioSum = 0;
    for (let r = 0; r < 8; r++) {
      for (let k = 0; k < zOffs.length; k++) {
        const off = zOffs[k];
        const s = base128.slice(0, off) + 'Z' + base128.slice(off + 1);
        ioSum += s.indexOf('Z') === off ? 1 : 100000;
        ioSum += s.indexOf('Z', off) === off ? 2 : 100000;
        ioSum += s.indexOf('Z', off + 1) === -1 ? 4 : 100000;
        ioSum += s.indexOf('Z', -7) === off ? 8 : 100000;
        ioSum += s.indexOf('Z', 200) === -1 ? 16 : 100000;
        ioSum += s.indexOf('Z', off - 1) === off ? 32 : 100000;
      }
      ioSum += base128.indexOf('Z') === -1 ? 64 : 100000;
      ioSum += base128.indexOf('Z', 0) === -1 ? 128 : 100000;
      ioSum += base128.indexOf('Z', 100) === -1 ? 256 : 100000;
    }

    const shortM = 'xxabcxx';
    const longM = 'b'.repeat(80) + 'needle' + 'c'.repeat(80);
    const longAbsentM = 'q'.repeat(170);
    let multiSum = 0;
    for (let r = 0; r < 8; r++) {
      multiSum += shortM.indexOf('abc') === 2 ? 1 : 100000;
      multiSum += shortM.indexOf('zz') === -1 ? 2 : 100000;
      multiSum += shortM.indexOf('abc', 3) === -1 ? 4 : 100000;
      multiSum += longM.indexOf('needle') === 80 ? 8 : 100000;
      multiSum += longM.indexOf('needle', 81) === -1 ? 16 : 100000;
      multiSum += longM.indexOf('needle', 70) === 80 ? 32 : 100000;
      multiSum += longAbsentM.indexOf('needle') === -1 ? 64 : 100000;
      multiSum += longM.indexOf('b') === 0 ? 128 : 100000;
      multiSum += longM.indexOf('c') === 86 ? 256 : 100000;
      multiSum += longM.lastIndexOf('needle') === 80 ? 512 : 100000;
      multiSum += longM.indexOf('needl', 80) === 80 ? 1024 : 100000;
    }

    const long173 = 'x'.repeat(170) + 'END';
    const xs170 = 'x'.repeat(170);
    const xs60 = 'x'.repeat(60);
    let seShort = 0;
    let seLong = 0;
    for (let r = 0; r < 8; r++) {
      seShort += 'abc'.startsWith('a') ? 1 : 0;
      seShort += 'abc'.startsWith('b') ? 2 : 0;
      seShort += 'abc'.startsWith('') ? 4 : 0;
      seShort += 'abc'.startsWith('abc') ? 8 : 0;
      seShort += 'abc'.startsWith('abcd') ? 16 : 0;
      seShort += 'abc'.endsWith('c') ? 32 : 0;
      seShort += 'abc'.endsWith('z') ? 64 : 0;
      seShort += 'abc'.endsWith('') ? 128 : 0;
      seShort += 'abc'.endsWith('abc') ? 256 : 0;
      seShort += 'abc'.startsWith('b', 1) ? 512 : 0;
      seShort += 'abc'.startsWith('a', 1) ? 1024 : 0;
      seShort += 'abc'.endsWith('b', 2) ? 2048 : 0;
      seShort += 'abc'.endsWith('c', 2) ? 4096 : 0;
      seShort += ''.startsWith('') ? 8192 : 0;
      seShort += ''.endsWith('') ? 16384 : 0;
      seShort += ''.startsWith('a') ? 32768 : 0;
      seShort += ''.endsWith('a') ? 65536 : 0;
      seShort += 'a'.startsWith('a') ? 131072 : 0;
      seShort += 'a'.endsWith('a') ? 262144 : 0;
      seShort += 'longPrefix'.startsWith('long') ? 524288 : 0;
      seShort += 'longSuffix'.endsWith('fix') ? 1048576 : 0;
      seLong += long173.startsWith(xs170) ? 1 : 0;
      seLong += long173.endsWith('END') ? 2 : 0;
      seLong += long173.endsWith('end') ? 4 : 0;
      seLong += long173.startsWith('') ? 8 : 0;
      seLong += long173.endsWith('') ? 16 : 0;
      seLong += long173.startsWith('x', 3) ? 32 : 0;
      seLong += long173.startsWith(xs60, 110) ? 64 : 0;
      seLong += long173.endsWith(xs60, 170) ? 128 : 0;
      seLong += long173.endsWith('END', 173) ? 256 : 0;
      seLong += long173.endsWith('END', 172) ? 512 : 0;
      seLong += long173.endsWith('END', 999) ? 1024 : 0;
      seLong += long173.startsWith(xs170, 1) ? 2048 : 0;
      seLong += long173.startsWith('x', -5) ? 4096 : 0;
      seLong += long173.endsWith('END', 0) ? 8192 : 0;
    }

    function deadArgs(e) {
      var n = arguments.length, r = Array(n > 1 ? n - 1 : 0);
      for (var i = 1; i < n; i++) r[i - 1] = arguments[i];
      return e;
    }
    function pair(a, b) { return [a, b]; }
    function sum2(a, b) { return a * 10 + b; }
    function make(x) { return [x, x + 1]; }
    function grab(arr) { return arr; }
    function makeAndRead(x) { const arr = make(x); arr[0] *= 2; return arr[0] + arr[1]; }
    function makeGrid(a) { return [[a, a + 1], [a + 2, a + 3]]; }

    let vaSum = 0;
    for (let i = 0; i < 40; i++) {
      vaSum += deadArgs(i);
      vaSum += deadArgs(i, 'a', 'b');
      vaSum += deadArgs(i, 1);
      vaSum += deadArgs(i, 1, 2, 3);
    }

    let txSum = 0;
    let tySum = 0;
    let tidxSum = 0;
    let tflagSum = 0;
    for (let i = 0; i < 40; i++) {
      const [x, y] = pair(i, i + 1);
      const p = pair(i, i + 2);
      txSum += x;
      tySum += y;
      tidxSum += p[0] + p[1] + p.length;
      tflagSum += (Array.isArray(p) ? 1 : 100000) + (p.length === 2 ? 1 : 100000);
    }

    let applySum = 0;
    for (let i = 0; i < 40; i++) {
      applySum += sum2.apply(null, [i, i + 2]);
      applySum += sum2.call(null, i, i + 3);
    }

    const aTop = [1, 2];
    const bTop = aTop;
    const sameTop = (aTop === bTop);
    bTop[0] = 99;
    const aliasTop = (aTop[0] === 99 && sameTop === true) ? 1 : 0;
    let aliasBits = 0;
    for (let t = 0; t < 20; t++) {
      const a = [1, 2];
      const b = a;
      const same = (a === b);
      b[0] = 99;
      aliasBits += a[0] === 99 ? 1 : 100000;
      aliasBits += same === true ? 1 : 100000;
      b.push(7);
      aliasBits += (a.length === 3 && a[2] === 7) ? 1 : 100000;
      const obj = { arr: a };
      aliasBits += (obj.arr === a) ? 1 : 100000;
      obj.arr[1] = 42;
      aliasBits += a[1] === 42 ? 1 : 100000;
      const arrPair = [a, b];
      arrPair[0][0] = 7;
      aliasBits += b[0] === 7 ? 1 : 100000;
      const c = [5];
      const d = c;
      d[0] = 6;
      aliasBits += c[0] === 6 ? 1 : 100000;
    }

    let escBits = 0;
    for (let t = 0; t < 20; t++) {
      const m1 = make(t);
      m1.push(7);
      const m2 = make(t + 10);
      escBits += (m1.length === 3 && m1[0] === t && m1[1] === t + 1 && m1[2] === 7) ? 1 : 100000;
      escBits += (m2.length === 2 && m2[0] === t + 10 && m2[1] === t + 11) ? 1 : 100000;
      escBits += (make(t) !== make(t)) ? 1 : 100000;
      const box = { arr: make(t + 20) };
      box.arr[1] = 50;
      escBits += (box.arr[0] === t + 20 && box.arr[1] === 50 && box.arr.length === 2) ? 1 : 100000;
      const ret = grab(make(t + 30));
      escBits += (ret[0] === t + 30 && ret[1] === t + 31 && ret.length === 2) ? 1 : 100000;
      escBits += (makeAndRead(t) === 3 * t + 1) ? 1 : 100000;
    }

    let nestedBits = 0;
    for (let t = 0; t < 20; t++) {
      const nested = [[1, 2], [3, 4]];
      nestedBits += nested.length === 2 ? 1 : 100000;
      nestedBits += (Array.isArray(nested[0]) && Array.isArray(nested[1])) ? 1 : 100000;
      nestedBits += (nested[0][0] + nested[0][1] + nested[1][0] + nested[1][1] === 10) ? 1 : 100000;
      nested[1][0] = 30 + t;
      nestedBits += (nested[1][0] === 30 + t && nested[1][1] === 4 && nested[0][0] === 1 && nested[0][1] === 2) ? 1 : 100000;
      const [g0, g1] = makeGrid(t);
      const g = g0[0] + g0[1] + g1[0] + g1[1];
      nestedBits += (g === 4 * t + 6) ? 1 : 100000;
      nestedBits += (g0 !== g1 && Array.isArray(g0) && Array.isArray(g1)) ? 1 : 100000;
    }

    tokCount + ',' + tokGood + ',' + tokBad + ':' + groupHits.join('') + ';' +
      reBits + ',' + reRej + ',' + protoBits + ';' +
      ioSum + ',' + multiSum + ',' + seShort + ',' + seLong + ';' +
      vaSum + ',' + txSum + ',' + tySum + ',' + tidxSum + ',' + tflagSum + ';' +
      applySum + ',' + aliasTop + ',' + aliasBits + ';' +
      escBits + ',' + nestedBits`,
  wave45: `
    function divmod(a, b) { return [Math.floor(a / b), a % b]; }
    function swapSum(n) {
      let p = 1, q = 2, acc = 0;
      const pairs = [];
      for (let i = 0; i < 16; i++) pairs.push([i, i + 1]);
      for (let k = 0; k < n; k++) {
        const [a, b] = pairs[k & 15];
        const [d, m] = divmod(k + 7, 5);
        [p, q] = [q, p];
        acc += a + b + d + m + p;
      }
      return acc;
    }
    let s1 = 0;
    for (let i = 0; i < 6; i++) s1 += swapSum(40);

    // w_array_index_of: exact, dynamic Latin-1, negative from, hole, empty, non-string.
    const arr = ['alpha', 'beta', 'gamma', 'delta', 'a', ''];
    let idxSum = 0;
    for (let i = 0; i < 40; i++) {
      const dyn = ('gam' + 'ma');
      const one = String.fromCharCode(97);
      idxSum += arr.indexOf(dyn) + arr.indexOf('beta', -5) + (arr.includes(one) ? 1 : 0);
      idxSum += arr.indexOf('') + arr.indexOf('missing') + arr.indexOf('alpha', 2);
    }
    const holed = ['x', , 'y'];
    const holeRes = [holed.indexOf(undefined), holed.includes(undefined), holed.indexOf('y')].join(',');

    // h_str_split_rx single-byte CharClass + prismjs (^|[^\\\\:])// FastMatcher.
    const rxSlash = /\\/+/;
    const rxComment = /(^|[^\\\\:])\\/\\/.*/g;
    let splitSum = 0, commOut = [];
    for (let i = 0; i < 30; i++) {
      splitSum += 'plain-segment'.split(rxSlash).length;
      splitSum += '/a///b//'.split(rxSlash).length;
      splitSum += '///'.split(rxSlash).length;
      splitSum += ''.split(rxSlash).length;
    }
    for (const s of ['// top', 'x // mid', 'http://no', '\\\\// esc', 'a // 1\\nb // 2']) {
      rxComment.lastIndex = 0;
      const m = rxComment.exec(s);
      commOut.push(m ? (m[0] + '|' + m[1] + '@' + m.index) : 'none');
    }

    // Negative controls: monkey-patch ArrayIterator.prototype.return and Array.prototype[Symbol.iterator].
    let retCalls = 0;
    const iterProto = Object.getPrototypeOf([][Symbol.iterator]());
    iterProto.return = function () { retCalls++; return { done: true }; };
    function earlyDestruct() { const [x] = [10, 20, 30]; return x; }
    let early = 0;
    for (let i = 0; i < 10; i++) early += earlyDestruct();
    delete iterProto.return;

    const origIter = Array.prototype[Symbol.iterator];
    let customCalls = 0;
    Array.prototype[Symbol.iterator] = function () {
      customCalls++;
      return origIter.call(this);
    };
    const [cx, cy] = [4, 5];
    Array.prototype[Symbol.iterator] = origIter;

    s1 + ';' + idxSum + ';' + holeRes + ';' + splitSum + ';' + commOut.join('/') + ';' + early + ',' + retCalls + ',' + (cx + cy) + ',' + customCalls`,
  wave46: `
    // VirtualObj: returned literal, options object with default (absent prop), branch phi merge, aliasing & proto mutation.
    function step(i) { return { value: i * 2, done: i > 1000 }; }
    function draw({ x, y, w = 10, h = 5 }) { return x * y + w * h; }
    function minmax(a, b) { return a < b ? { min: a, max: b } : { min: b, max: a }; }
    function makePair(a, b) { return { first: a, second: b }; }
    let voSum = 0;
    for (let i = 0; i < 60; i++) {
      const r = step(i);
      if (!r.done) voSum += r.value;
      voSum += draw({ x: i & 7, y: 2, w: 3 });
      const mm = minmax(i % 7, 3);
      voSum += mm.min * 3 + mm.max;
    }
    let aliasOk = 0;
    for (let i = 0; i < 20; i++) {
      const o = { a: i, b: i + 1 };
      const p = o;
      p.a = 99;
      if (o.a === 99 && o === p && o.b === i + 1) aliasOk++;
      const esc = makePair(i, i + 2);
      esc.first = 77;
      if (esc.first === 77 && esc.second === i + 2) aliasOk++;
      const nested = { inner: { v: i } };
      nested.inner.v += 5;
      if (nested.inner.v === i + 5) aliasOk++;
    }
    // Negative control: Object.prototype property must be observed on absent VirtualObj field.
    Object.prototype.w46ProtoProp = 1234;
    function readAbsent(x) { const o = { a: x }; return o.a + o.w46ProtoProp; }
    let protoSum = 0;
    for (let i = 0; i < 10; i++) protoSum += readAbsent(i);
    delete Object.prototype.w46ProtoProp;

    // w_canon: non-canonical dynamic strings of lengths 0, 1 (ASCII & Latin-1), matching & non-matching.
    let canonSum = 0;
    const keys = ['alpha', 'beta', 'z', '', 'notCanonicalLength19!'];
    for (let i = 0; i < 40; i++) {
      const dyn = ('al' + 'pha');
      const one = String.fromCharCode(122);
      const miss = ('no' + 'MatchLength17xyz');
      if (dyn === keys[0]) canonSum += 1;
      if (one === keys[2]) canonSum += 2;
      if (miss === keys[0]) canonSum += 100;
      if (('' + '') === keys[3]) canonSum += 4;
    }

    // FastMatcher: SuffixAnchored (lazy vs greedy + captures + /i + newline) and DelimitedTail (Rg).
    const reLazy = /^(.+?)(ed|ing)$/i;
    const reAmbigLazy = /^(.+?)(a|ba)$/;
    const reAmbigGreedy = /^(.+)(a|ba)$/;
    const reRg = /^(?:[a-z_$][a-z-_$0-9]*\\.)*[a-z_$][a-z-_$0-9]*(?:\\.\\*)?$/i;
    const sufOut = ['walked', 'RUNNING', 'ed', 'a\\nwalked', 'plain'].map(s => {
      const m = reLazy.exec(s);
      return m ? (m[1] + '|' + m[2]) : '-';
    });
    const mL = reAmbigLazy.exec('aba');
    const mG = reAmbigGreedy.exec('aba');
    const rgOut = ['event', 'a.b.c', 'a.b.*', 'a.b.', 'a..b', '1abc', 'a.b.*x', ''].map(s => reRg.test(s) ? '1' : '0').join('');

    // h_push / ElementsArena::push_fast: int, double, object, primitive-in-PackedValues & realloc.
    const pi = []; const pf = [1.5]; const pv = [{ k: 0 }];
    for (let i = 0; i < 80; i++) { pi.push(i); pf.push(i + 0.25); pv.push(i % 2 === 0 ? { k: i } : i); }
    const pushCheck = pi.length + ',' + pi[79] + ',' + pf.length + ',' + pf[80] + ',' + pv.length + ',' + pv[80].k;

    voSum + ';' + aliasOk + ';' + protoSum + ';' + canonSum + ';' +
      sufOut.join(',') + ';' + (mL[1] + ':' + mL[2]) + '/' + (mG[1] + ':' + mG[2]) + ';' + rgOut + ';' + pushCheck`,
  wave47: `
    // Def::VirtualRegExp: inline literal .test() (anchored reject + match) & .split(/\\/+/).
    function isMarkup(s) { return /^\\s*</.test(s); }
    function splitPath(s) { return s.split(/\\/+/); }
    let rxTestSum = 0, rxSplitSum = 0;
    const samples = ['$', 'angular', '  <div>', '<span/>', '', 'ngApp', '\\t<p>', 'plain'];
    for (let k = 0; k < 25; k++) {
      for (let i = 0; i < samples.length; i++) rxTestSum += isMarkup(samples[i]) ? (i + 1) : 0;
      rxSplitSum += splitPath('plain').length + splitPath('/a///b/').length + splitPath('').length;
    }

    // Negative controls: monkey-patch RegExp.prototype.exec & RegExp.prototype.test & Symbol.split.
    const origExec = RegExp.prototype.exec;
    let execCalls = 0;
    RegExp.prototype.exec = function (s) { execCalls++; return origExec.call(this, s); };
    const execCheck = isMarkup('plain') ? 1 : 0;
    RegExp.prototype.exec = origExec;

    const origTest = RegExp.prototype.test;
    let testCalls = 0;
    RegExp.prototype.test = function (s) { testCalls++; return true; };
    const testCheck = isMarkup('plain') ? 1 : 0;
    RegExp.prototype.test = origTest;

    const origSplit = RegExp.prototype[Symbol.split];
    let splitCalls = 0;
    RegExp.prototype[Symbol.split] = function (s, lim) { splitCalls++; return origSplit.call(this, s, lim); };
    const splitCheck = splitPath('a/b').length;
    RegExp.prototype[Symbol.split] = origSplit;

    // w_str_case: ASCII no-op, convertible, empty, 1-byte, non-ASCII, and >128 bytes.
    const longLo = 'a'.repeat(140);
    const caseRes = [
      'already-lower-123'.toLowerCase(),
      'ALREADY-UPPER-123'.toUpperCase(),
      'MixedCase'.toLowerCase(),
      'MixedCase'.toUpperCase(),
      ''.toLowerCase(),
      'z'.toLowerCase(),
      'Z'.toLowerCase(),
      'caf\\u00e9'.toUpperCase(),
      longLo.toLowerCase().length,
    ].join(',');

    // Loop with set_elem + spoiled fallback: verifies hoisted reads stay coherent with writes.
    const src = [1, 2, 3, 4, 5, 6, 7, 8];
    const dst = [0, 0, 0, 0, 0, 0, 0, 0];
    let loopSum = 0;
    for (let k = 0; k < 30; k++) {
      for (let i = 0; i < src.length; i++) {
        dst[i] = src[i] + k;
        loopSum += dst[i];
      }
    }

    rxTestSum + ';' + rxSplitSum + ';' + execCheck + ',' + execCalls + ',' +
      testCheck + ',' + testCalls + ',' + splitCheck + ',' + splitCalls + ';' +
      caseRes + ';' + loopSum`,
  wave48: `
    // Inline setter fast path + deopt/mutation negative control + getter-only property.
    class Box {
      constructor() { this._x = 0; this.n = 0; }
      set x(v) { this._x = v; this.n++; }
      get x() { return this._x; }
    }
    const bx = new Box();
    for (let i = 0; i < 60; i++) bx.x = i * 3;
    const set1 = bx.x + ',' + bx.n;
    // Negative control: redefine setter on prototype.
    Object.defineProperty(Box.prototype, 'x', {
      set(v) { this._x = v + 1000; this.n += 10; },
      get() { return this._x; },
      configurable: true,
    });
    bx.x = 7;
    const set2 = bx.x + ',' + bx.n;

    // VirtualObj absent prop (Object.prototype is ShapeId::DICT) + negative control.
    function opts({ a, b = 10, c = 20 }) { return a + b + c; }
    let optSum = 0;
    for (let i = 0; i < 60; i++) optSum += opts({ a: i });
    Object.prototype.c = 500;
    const optProto = opts({ a: 1 });
    delete Object.prototype.c;

    // Empty-array map/filter/join + species negative control + ToString sep side effect.
    let empSum = 0;
    for (let i = 0; i < 40; i++) {
      const m = [].map(x => x + 1);
      const f = [].filter(x => x > 0);
      empSum += m.length + f.length + [].join('&').length + (Array.isArray(m) ? 1 : 0);
    }
    let sepCalls = 0;
    const sepObj = { toString() { sepCalls++; return ','; } };
    const jSide = [].join(sepObj);
    let nonCallableErr = 0;
    try { [].map(123); } catch (e) { nonCallableErr = e instanceof TypeError ? 1 : 0; }

    // PrismJS block comment, BackrefQuote, sourceDecorator tokenizer, and empty split_rx_lit.
    const reBlock = /(^|[^\\\\])\\/\\*[\\s\\S]*?(?:\\*\\/|$)/g;
    const reStr = /(["'])(?:\\\\(?:\\r\\n|[\\s\\S])|(?!\\1)[^\\\\\\r\\n])*\\1/g;
    const reSrc = /(?:\\[(?:[^\\x5C\\x5D]|\\\\[\\s\\S])*\\]|\\\\u[A-Fa-f0-9]{4}|\\\\x[A-Fa-f0-9]{2}|\\\\[0-9]+|\\\\[^ux0-9]|\\(\\?[:!=]|[\\(\\)\\^]|[^\\x5B\\x5C\\(\\)\\^]+)/g;
    const b1 = reBlock.exec('a /* hi */ b');
    const s1 = reStr.exec('x "he\\\\"llo" y');
    const t1 = '[^a-z]\\u0041(?:x)'.match(reSrc);
    const empSplit = ''.split(/%..|./).length + ',' + ''.split(/a?/).length;

    set1 + ';' + set2 + ';' + optSum + ',' + optProto + ';' +
      empSum + ',' + sepCalls + ',' + jSide.length + ',' + nonCallableErr + ';' +
      (b1 ? b1[0] + '|' + b1[1] : '-') + ';' + (s1 ? s1[0] + '|' + s1[1] : '-') + ';' +
      (t1 ? t1.length : 0) + ';' + empSplit`,
  wave49: `
    // peel.rs cold-call diversion + load_el_ptr_len + CharCodeAt spoiled fallback.
    const nums = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    const out = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let loopTot = 0;
    for (let k = 0; k < 50; k++) {
      for (let i = 0; i < nums.length; i++) {
        out[i] = nums[i] + k;
        loopTot += out[i];
      }
    }
    const text = 'hello_world_0123456789_abcdef';
    let ccTot = 0;
    for (let k = 0; k < 20; k++) {
      for (let i = 0; i < text.length; i++) ccTot += text.charCodeAt(i);
    }

    // Array.prototype.push.apply: empty, dense same-kind, null/undefined, holes & frozen.
    const p1 = [1, 2];
    p1.push.apply(p1, []);
    p1.push.apply(p1, [3, 4, 5]);
    p1.push.apply(p1, null);
    p1.push.apply(p1, undefined);
    const pStr = ['a'];
    pStr.push.apply(pStr, ['b', 'c']);
    const pMixed = [1, 2];
    pMixed.push.apply(pMixed, ['x']);
    const pHoles = [];
    Array.prototype[1] = 'protoHole';
    const holed = ['a', , 'c'];
    pHoles.push.apply(pHoles, holed);
    delete Array.prototype[1];

    // Object.keys({}).map/filter/forEach zero-alloc Def::Keys path + Object.getOwnPropertySymbols.
    const sym = Symbol('w49');
    let keysSum = 0;
    const emptyObj = {};
    const nonEmptyObj = { a: 1, b: 2 };
    const symObj = { [sym]: 42 };
    for (let i = 0; i < 40; i++) {
      keysSum += Object.keys(emptyObj).map(x => x.length).filter(n => n > 0).length;
      keysSum += Object.keys(nonEmptyObj).map(x => x.length).length;
      keysSum += Object.getOwnPropertySymbols(emptyObj).length;
      keysSum += Object.getOwnPropertySymbols(symObj).length;
    }

    // FastMatcher: AffixAlt prefix by_first, non-ASCII \\u00a0, LiteralAlt, whole-match capture.
    const reType = /\\[object (Boolean|Number|String|Function|Array|Date|RegExp)\\]/;
    const reNbsp = /\\u00a0/g;
    const reBool = /\\b(?:false|true)\\b/g;
    const mType = reType.exec('[object Array]');
    const nbspRes = 'plain ascii'.replace(reNbsp, ' ') + '|' + 'a\\u00a0b'.replace(reNbsp, '_');
    const boolRes = 'x true y false z'.match(reBool).join(',');

    loopTot + ';' + ccTot + ';' + p1.join(',') + '|' + pStr.join(',') + '|' + pMixed.join(',') +
      '|' + pHoles.join(',') + ';' + keysSum + ';' + (mType ? mType[1] : '-') + ';' + nbspRes + ';' + boolRes`,
  wave50: `
    // All 16 DataView get*/set* methods: big-endian, little-endian, dynamic endian, offset view, OOB & proto mutation.
    const ab = new ArrayBuffer(64);
    const dv = new DataView(ab, 4, 48);
    let dvSum = 0;
    for (let k = 0; k < 25; k++) {
      dv.setInt8(0, -17);
      dv.setUint8(1, 200);
      dv.setInt16(2, -1234, false);
      dv.setUint16(4, 54321, true);
      dv.setInt32(8, -0x1234567, true);
      dv.setUint32(12, 0x9abcdef0, false);
      dv.setFloat32(16, 1.5, false);
      dv.setFloat32(20, -2.25, true);
      dv.setFloat64(24, 3.125, false);
      dv.setFloat64(32, -4.5, true);
      const dynLe = (k & 1) === 1;
      dv.setInt32(40, 0x01020304, dynLe);
      dvSum += dv.getInt8(0) + dv.getUint8(1) + dv.getInt16(2, false) + dv.getUint16(4, true);
      dvSum += dv.getInt32(8, true) + (dv.getUint32(12, false) >>> 0);
      dvSum += dv.getFloat32(16, false) + dv.getFloat32(20, true);
      dvSum += dv.getFloat64(24, false) + dv.getFloat64(32, true) + dv.getInt32(40, dynLe);
    }
    let oobErr = 0;
    try { dv.getInt32(46, true); } catch (e) { oobErr += e instanceof RangeError ? 1 : 0; }
    try { dv.setFloat64(42, 1.0, false); } catch (e) { oobErr += e instanceof RangeError ? 2 : 0; }
    const origSetI32 = DataView.prototype.setInt32;
    let dvPatchCalls = 0;
    DataView.prototype.setInt32 = function (o, v, le) { dvPatchCalls++; return origSetI32.call(this, o, v + 1, le); };
    dv.setInt32(0, 10, true);
    const dvPatched = dv.getInt32(0, true);
    DataView.prototype.setInt32 = origSetI32;

    // Fast BoundFn compiled-target call in h_call: single bind, chained bind, bound this, dynamic bind.
    function sum3(a, b, c) { return this.base + a * 10 + b * 2 + c; }
    const b1 = sum3.bind({ base: 7 }, 3);
    const b2 = b1.bind({ base: 999 }, 4);
    let bindSum = 0;
    for (let i = 0; i < 60; i++) {
      bindSum += b1(i & 7, 1) + b2(i & 3);
    }
    const sloppyBound = (function (x) { return (typeof this) + ':' + x; }).bind(null, 5);
    const sloppyRes = sloppyBound();

    // Array.prototype.map mutation negative control on Def::Keys proto_method path.
    const origMap = Array.prototype.map;
    let mapPatchCalls = 0;
    Array.prototype.map = function (fn) { mapPatchCalls++; return origMap.call(this, fn); };
    const mappedKeys = Object.keys({}).map(x => x).length;
    Array.prototype.map = origMap;

    // h_concat single-digit & empty shortcuts.
    let cStr = '';
    for (let d = 0; d < 10; d++) cStr += ('' + d) + ('x' + d);

    dvSum + ';' + oobErr + ',' + dvPatchCalls + ',' + dvPatched + ';' +
      bindSum + ',' + sloppyRes + ';' + mappedKeys + ',' + mapPatchCalls + ';' + cStr`,
  wave51: `
    // VirtualClosure (non-escaping + escaping + deopt), VirtualBoundFn + pre-bound call,
    // IterStepPair on VirtualArray + dense array, wrapping Add/Sub into | 0, Symbol cache, DICT private cache.
    function later(x, y) { return function (z) { return x + y + z; }; }
    let vcSum = 0;
    for (let i = 0; i < 60; i++) vcSum = (vcSum + later(i, vcSum & 31)(3)) | 0;
    const escFn = later(10, 20);
    const escRes = escFn(5);

    function addB(a, b) { return this.n + a + b; }
    const preBound = addB.bind({ n: 3 }, 4);
    let bSum = 0;
    for (let i = 0; i < 60; i++) bSum = (bSum + preBound(i & 7) + addB.bind({ n: i }, 1)(2)) | 0;
    const escBound = addB.bind({ n: 9 }, 2);
    const escBoundRes = escBound(6);

    const pairs = [];
    for (let i = 0; i < 20; i++) pairs.push([i, i * 2]);
    let p = 1, q = 2, dSum = 0;
    for (let k = 0; k < 10; k++) {
      for (let i = 0; i < 20; i++) {
        const [a, b] = pairs[i];
        dSum = (dSum + a * b) | 0;
        [p, q] = [q, p];
      }
    }

    // Wrapping Add/Sub into | 0 past 2^31 (no integer overflow fallback).
    let wAcc = 0x7fff_ff00;
    for (let i = 0; i < 40; i++) wAcc = (wAcc + 1000 + (i * 17)) | 0;

    // Symbol write/read cache on shaped objects.
    const S1 = Symbol('s1'), S2 = Symbol('s2');
    const symObjs = [];
    for (let i = 0; i < 10; i++) {
      const o = { a: i };
      o[S1] = i;
      o[S2] = 1;
      symObjs.push(o);
    }
    let symSum = 0;
    for (let k = 0; k < 20; k++) {
      for (let i = 0; i < 10; i++) {
        const o = symObjs[i];
        symSum = (symSum + o[S1] + o[S2]) | 0;
        o[S2] = (k + i) & 7;
      }
    }

    // DICT-shaped object private fields (triggers ShapeId::DICT via delete).
    class Box {
      #x;
      #y;
      constructor(x, y) { this.#x = x; this.#y = y; this.tmp = 1; delete this.tmp; }
      step(d) { this.#x = (this.#x + d) | 0; return this.#x + this.#y; }
    }
    const box = new Box(3, 5);
    let privSum = 0;
    for (let i = 0; i < 40; i++) privSum += box.step(i & 3);

    // Inlined virtual closure hitting h_op (non-string key in 'in') must push a valid chunk id.
    function pickIn(o, k) { const has = () => k in o; has(); return 1; }
    let pickSum = 0;
    for (let i = 0; i < 16; i++) pickSum += pickIn({ a: i }, i < 8 ? 'a' : { toString() { return 'a'; } });

    // 0-upvalue virtual closure using string constants (new RegExp(pat, 'g')) must resolve m.consts first.
    function reWrap(s) {
      const mk = (pat) => new RegExp(pat, 'g');
      return s.replace(mk('a+'), 'X');
    }
    let reOut = '';
    for (let i = 0; i < 20; i++) reOut = reWrap('baaab' + i);

    vcSum + ',' + escRes + ';' + bSum + ',' + escBoundRes + ';' + dSum + ',' + p + ',' + q + ';' +
      wAcc + ';' + symSum + ';' + privSum + ';' + pickSum + ';' + reOut`,
  wave52: `
    // Inlined ...rest VirtualArray + dynamic T_INT branchless select indexing + OOB.
    function sumRest(first, ...rest) {
      let t = first;
      for (let i = 0; i < rest.length; i++) t += rest[i];
      return t;
    }
    let restSum = 0;
    for (let i = 0; i < 40; i++) restSum = (restSum + sumRest(i, 1, 2, 3, 4)) | 0;
    const restOob = (function (...r) { return r[5]; })(1, 2);

    // arrays.destructuring dead-VirtualArray backedge + normal swap parity.
    let p = 1, q = 2, swSum = 0;
    for (let k = 0; k < 40; k++) { [p, q] = [q, p]; swSum += p * 3 + q; }

    // Inline writable BARE SetGlobalIc + global accessor negative control.
    let bareG = 0;
    function bumpBare(n) { for (let i = 0; i < n; i++) bareG = (bareG + i) | 0; return bareG; }
    const bareRes = bumpBare(50);

    // each_fast with guard-free 0-upvalue & captured Def::VirtualClosure callbacks.
    const nums = [1, 2, 3, 4, 5, 6];
    let efSum = 0;
    for (let k = 0; k < 20; k++) {
      const m = nums.map(x => x);
      const id = nums.filter(x => x);
      efSum += m[k % 6] + id.length;
    }

    // ConcatProtoCache + negative controls (Symbol.isConcatSpreadable, Array reassignment).
    let ccLen = 0;
    for (let i = 0; i < 30; i++) ccLen += [1, 2].concat([3, 4]).length;
    Array.prototype[Symbol.isConcatSpreadable] = false;
    const noSpreadLen = [1, 2].concat([3, 4]).length;
    delete Array.prototype[Symbol.isConcatSpreadable];
    const origArray = Array;
    let customCtor = 0;
    Array = function () { customCtor++; return []; };
    const afterReassign = [1].concat([2]).length;
    Array = origArray;

    // h_template_concat DIGITS2 (0..99, >99, negative, Latin-1) + FastMatcher SIMD nibble-LUT.
    let tpl = '';
    for (let i = -5; i < 105; i += 17) tpl += \`[\${i}:\${i + 1000}]é\`;
    const bigTxt = '____abcDEF0123456789____hello_world_9999____   \\t\\n   ZZZZ_end';
    const reW = /[a-zA-Z0-9_]+/g;
    const reD = /[0-9]+/g;
    const reS = /[ \\t\\r\\n]+/g;
    const reI = /z/gi;
    const rxRes = [
      (bigTxt.match(reW) || []).join(','),
      (bigTxt.match(reD) || []).join(','),
      (bigTxt.match(reS) || []).length,
      (bigTxt.match(reI) || []).length,
    ].join('|');

    restSum + ',' + restOob + ';' + swSum + ',' + p + ',' + q + ';' + bareRes + ';' + efSum + ';' +
      ccLen + ',' + noSpreadLen + ',' + afterReassign + ',' + customCtor + ';' + tpl.length + ';' + rxRes`,
  wave53: `
    // Zero-trip loop elision (Babel-style Array(t > K ? t - K : 0)) + non-zero trip control.
    function babelRest(e) {
      for (var t = arguments.length, r = Array(t > 1 ? t - 1 : 0), n = 1; n < t; n++) r[n - 1] = arguments[n];
      return r.length ? e + ':' + r.join(',') : e;
    }
    let brOut = '';
    for (let i = 0; i < 40; i++) brOut = babelRest('ok');
    const brMore = babelRest('hi', 1, 2, 3);

    // Guarded hoisted for-of over PackedI32, PackedF64, Boxed, empty, and custom iterable.
    const arrI = [1, 2, 3, 4, 5, 6];
    const arrF = [1.5, 2.5, 3.5];
    const arrB = ['a', 'b', 'c'];
    const arrE = [];
    let foSum = 0;
    for (let k = 0; k < 20; k++) {
      for (const x of arrI) foSum = (foSum + x) | 0;
      for (const x of arrF) foSum += x;
      for (const x of arrB) foSum += x.length;
      for (const x of arrE) foSum += 100;
    }
    const customIt = { [Symbol.iterator]() { let i = 0; return { next() { return i < 3 ? { value: ++i, done: false } : { done: true }; } }; } };
    for (const x of customIt) foSum += x;

    // VirtualRegExp literal match/search/exec + RegExp.$1 legacy static + negative control.
    let rxAcc = '';
    for (let i = 0; i < 20; i++) {
      const m = '[object String]'.match(/\\[object (\\w+)\\]/);
      const ex = /^(\\d+)\\.(\\d+)\\.(\\d+)/.exec('3.7.1');
      const se = 'hello world 42'.search(/\\d+/);
      rxAcc = m[1] + ',' + ex[1] + '.' + ex[2] + '.' + ex[3] + ',' + se + ',' + RegExp.$1;
    }

    // NewArrayWithSpread (Array, Set, Map.keys, String) + CallSpread (closure, builtin, throw).
    const s = new Set([10, 20, 30]);
    const mp = new Map([['x', 1], ['y', 2]]);
    const base = [3, 9, 2];
    function add3(a, b, c) { return a + b * 2 + c * 3; }
    let spSum = 0;
    for (let i = 0; i < 30; i++) {
      const a1 = [...s];
      const a2 = [...mp.keys()];
      const a3 = [...'ab'];
      spSum += a1[1] + a2.length + a3.length + add3(...base) + Math.max(...base, i & 15);
    }
    let caught = 0;
    function boom(x) { if (x === 9) throw new Error('boom'); return x; }
    try { boom(...[9]); } catch (e) { caught = e.message.length; }

    // SIMD h_str_split (short, long >= 32, consecutive seps, no match) + sort tiny arrays.
    const longCsv = 'a,bb,ccc,dddd,eeeee,ffffff,ggggggg,h,ii,jjj,kkkk,l,mm,nnn,oooo,p';
    const sp1 = longCsv.split(',').length;
    const sp2 = 'a,,b,'.split(',').join('|');
    const sp3 = 'no-comma-anywhere-in-this-long-string'.split(',').length;
    const srt = [[2, 1].sort((a, b) => a - b).join(''), [1].sort().join(''), [].sort().join('')].join('/');

    brOut + ',' + brMore + ';' + foSum + ';' + rxAcc + ';' + spSum + ',' + caught + ';' +
      sp1 + ',' + sp2 + ',' + sp3 + ';' + srt`,
  wave54: `
    // Def::VirtualSplit + h_str_split_at (0/1/multi sep, OOB, negative, empty sep, escape).
    function splitPick(s) { const p = s.split('.'); return (p[0] || '') + '|' + (p[1] || '') + '|' + p[5] + '|' + p[-1]; }
    let vsOut = '';
    for (let i = 0; i < 30; i++) vsOut = splitPick(i & 1 ? 'series.line' : 'dataset');
    const vsEmpty = 'abc'.split('')[1] + ',' + ''.split('')[0] + ',' + ''.split(',')[0] + ',' + 'a,'.split(',')[1];
    const vsEsc = 'x-y-z'.split('-').join('/');

    // CompiledRegExp Prefilter parity (prism comment, block comment, angular suffix, sticky, icase).
    const rLine = /(^|[^\\:])\\/\\/.*/g;
    const rBlock = /\\/\\*[\\s\\S]*?\\*\\//g;
    const rSuf = /^(.+?)(ed|ing)$/;
    const rSticky = /\\/\\*[\\s\\S]*?\\*\\//y;
    const lineHits = 'http://x.com\\nlet a = 1; // ok\\nno comment'.match(rLine);
    const blkHits = 'a /* one */ b /* two */ c'.match(rBlock);
    rSticky.lastIndex = 2;
    const stHit = rSticky.exec('  /* ok */');
    rSticky.lastIndex = 0;
    const stMiss = rSticky.exec('  /* ok */');
    const sufOut = [rSuf.test('walked'), rSuf.test('running'), rSuf.test('walk')].join(',');

    // Short-ASCII flat concat (<= 14 B) + concat_prim ASCII + encodeURIComponent table parity.
    let hc = '';
    for (let i = 0; i < 30; i++) hc = 'ab' + 'cd' + (i & 7) + 'ef';
    const uri1 = encodeURIComponent('/images/docs/sharing_data.dark.png?a=1&b=é');
    const uri2 = encodeURI('https://example.com/a b/c?x=1&y=é');

    // 0-upvalue arrow plain_closure + closed multi-capture closure.
    const mk = (a, b, c) => () => a + b + c;
    const idArrow = () => x => x + 1;
    let clSum = 0;
    for (let i = 0; i < 30; i++) clSum += mk(i, 2, 3)() + idArrow()(i);

    vsOut + ';' + vsEmpty + ';' + vsEsc + ';' + (lineHits ? lineHits.length : 0) + ',' +
      (blkHits ? blkHits.length : 0) + ',' + Boolean(stHit) + ',' + stMiss + ',' + sufOut + ';' +
      hc + ';' + uri1 + ';' + uri2 + ';' + clSum`,
  wave55: `
    // Pure global-reading loop (l.effects/l.allocs + preheader hoist) + nested outer-loop peeling.
    const arrG = [3, 1, 4, 1, 5, 9, 2, 6];
    function innerWork(x, m) { let s = 0; for (let j = 0; j < m; j++) s = (s + ((x ^ j) >> 1) + (~j & 7)) | 0; return s; }
    let gSum = 0;
    for (let k = 0; k < 25; k++) {
      for (let i = 0; i < arrG.length; i++) gSum = (gSum + innerWork(arrG[i], 4)) | 0;
    }

    // FirstSet SIMD Prefilter parity (prismjs string with backref, top-level alt, optional prefix, sticky).
    const reStr = /(["'])(?:\\\\(?:\\r\\n|[\\s\\S])|(?!\\1)[^\\\\\\r\\n])*\\1/g;
    const reAlt = /foo\\d+|bar\\d+/g;
    const reOpt = /[+-]?\\d+(?:\\.\\d+)?/g;
    const reSt = /["'][^"']*["']/y;
    const sHits = 'let x = "hi \\"there\\""; let y = \\'ok\\';'.match(reStr);
    const aHits = 'xx foo12 yy bar34 zz'.match(reAlt);
    const oHits = 'a -12.5 b +7 c 42'.match(reOpt);
    reSt.lastIndex = 2;
    const st1 = reSt.exec('  "ab"');
    reSt.lastIndex = 0;
    const st2 = reSt.exec('  "ab"');

    // Zero-copy h_call_spread (dense PackedI32/PackedF64/Boxed + custom iterator fallback + throw).
    function f3(a, b, c) { return a + b * 2 + c * 3; }
    const pI = [1, 2, 3], pF = [1.5, 2.5, 3.5], pB = ['a', 'bb', 'ccc'];
    let csOut = 0;
    for (let i = 0; i < 30; i++) csOut += f3(...pI) + f3(...pF) + ((x, y, z) => x.length + y.length + z.length)(...pB);
    const holes = [1, , 3];
    const holeRes = ((a, b, c) => String(a) + ',' + String(b) + ',' + String(c))(...holes);

    // DICT & non-dense-Array fast_proto_to_string + custom Symbol.toStringTag negative control.
    const dictObj = {};
    for (let i = 0; i < 40; i++) dictObj['k' + i] = i;
    const tagDict = Object.assign({}, dictObj);
    tagDict[Symbol.toStringTag] = 'CustomDict';
    const arrProp = [1, 2];
    arrProp.extra = 9;
    const tagArr = [1, 2];
    tagArr[Symbol.toStringTag] = 'CustomArr';
    const tsOut = [
      Object.prototype.toString.call(dictObj),
      Object.prototype.toString.call(tagDict),
      Object.prototype.toString.call(arrProp),
      Object.prototype.toString.call(tagArr),
    ].join('|');

    // Frozen-capture closure + each_fast GetUpval/Not callback.
    let clAcc = 0;
    for (let k = 0; k < 20; k++) {
      const c = k + 1;
      const fn1 = () => c * 2;
      const m = pI.map(() => c);
      const fl = [0, 1, 0, 2].filter(x => !x);
      clAcc += fn1() + m[0] + fl.length;
    }

    gSum + ';' + (sHits ? sHits.length : 0) + ',' + (aHits ? aHits.length : 0) + ',' +
      (oHits ? oHits.length : 0) + ',' + Boolean(st1) + ',' + st2 + ';' +
      csOut + ',' + holeRes + ';' + tsOut + ';' + clAcc`,
  wave56: `
    // FastMatcher NeverAscii + \\x/\\u classes + EmptyAlways (\\B|\\b) + DualQuotedString.
    const rUni1 = /[\\u200d\\ud800-\\udfff\\u0300-\\u036f\\ufe20-\\ufe2f\\u20d0-\\u20ff\\ufe0e\\ufe0f]/;
    const rUni2 = /[\\xc0-\\xd6\\xd8-\\xf6\\xf8-\\xff\\u0100-\\u017f]/g;
    const rApos = /['\\u2019]/g;
    const rAlnum = /[^\\x00-\\x2f\\x3a-\\x40\\x5b-\\x60\\x7b-\\x7f]+/g;
    const rBnd1 = /\\B|\\b/m;
    const rBnd2 = /(\\B|\\b)/gm;
    const rQ = /(["'])(?:\\\\(?:\\r\\n|[\\s\\S])|(?!\\1)[^\\\\\\r\\n])*\\1/g;
    const rxOut = [
      rUni1.test('plainAscii123'),
      rUni1.test('a\\u0301b'),
      'hello'.match(rUni2),
      'café'.match(rUni2).length,
      "don't stop".replace(rApos, ''),
      'foo_bar-42!baz'.match(rAlnum).join(','),
      rBnd1.exec('abc').index,
      rBnd2.exec('abc')[1],
      'a "hi\\\\"x" \\'ok\\' "unclosed \\'yes\\''.match(rQ).join('|'),
    ].join(';');

    // Global Def::VirtualRegExp for StrReplace/StrMatch/StrSplit + /g RegExp.exec state control.
    let repOut = '', matLen = 0, splLen = 0;
    for (let i = 0; i < 30; i++) {
      repOut = 'the quick brown fox'.replace(/(\\w)(\\w*)/g, '$2$1');
      matLen += 'a1 b22 c333'.match(/\\d+/g).length;
      splLen += 'a  b   c'.split(/\\s+/g).length;
    }
    const gExec = /\\d+/g;
    const gSeq = [gExec.exec('10 20 30')[0], gExec.exec('10 20 30')[0], gExec.lastIndex].join(',');

    // Array.join DIGITS2 + empty-sep + Latin-1 + set_global_at fast primitive path.
    const jNums = [0, 7, 42, 99, 100, -15, 12345];
    const jMix = ['a', 12, null, undefined, 'é', 3.5];
    const jOut = jNums.join(',') + '|' + jNums.join('') + '|' + jMix.join('-');
    var gLog = 0;
    function bumpG(n) { try { gLog += n; return n * 2; } finally { gLog++; } }
    let gTot = 0;
    for (let i = 0; i < 40; i++) gTot += bumpG(i);

    rxOut + '##' + repOut + ',' + matLen + ',' + splLen + ',' + gSeq + '##' + jOut + '##' + gTot + ',' + gLog`,
  wave57: `
    // set_keyed_inline + w_set_keyed (symbol & string keys, primitive & GC values, overflow, proto control).
    const K1 = Symbol('k1'), K2 = Symbol('k2');
    function Box(i) { this[K1] = i; this[K2] = 0; this.a = 1; this.b = 2; this.c = 3; this.d = 4; this.e = 5; }
    const boxes = [];
    for (let i = 0; i < 20; i++) boxes.push(new Box(i));
    let skSum = 0;
    for (let k = 0; k < 40; k++) {
      for (let i = 0; i < 20; i++) {
        const b = boxes[i];
        skSum = (skSum + b[K1] + b[K2]) | 0;
        b[K2] = k & 7;
        b['e'] = k + i;
      }
    }
    const protoObj = { x: 1 };
    const childObj = Object.create(protoObj);
    let roHit = 0;
    Object.defineProperty(protoObj, 'ro', { value: 9, writable: false });
    childObj['ro'] = 42;
    roHit = childObj.ro;

    // FastMatcher PrismLineComment, PrismBlockComment, XmlJsTokenizer, LodashCamelSplit.
    const rLine = /(^|[^\\\\:])\\/\\/.*/g;
    const rBlk = /(^|[^\\\\])\\/\\*[\\s\\S]*?(?:\\*\\/|$)/g;
    const rTok = /(\\s+)|(\\/\\/[^\\n]*|\\/\\*[^]*?\\*\\/)|("(?:[^"\\\\]|\\\\.)*"|'(?:[^'\\\\]|\\\\.)*')|(\\d+(?:\\.\\d+)?)|([A-Za-z_$][\\w$]*)|([{}()[\\];,.]|[<>=!+\\-*\\/%&|^?:~]+)/g;
    const rCam = /[a-z][A-Z]|[A-Z]{2}[a-z]|[0-9][a-zA-Z]|[a-zA-Z][0-9]|[^a-zA-Z0-9 ]/;
    const lineM = '//top\\nhttp://skip\\nx // hit'.match(rLine);
    const blkM = '/*a*/ x \\\\/*no*/ /*unclosed'.match(rBlk);
    const tokSrc = 'let x = 12.5; /* hi */ // c\\n"a\\\\"b" !== y /*open';
    let tokCaps = 0, tm;
    while ((tm = rTok.exec(tokSrc))) {
      for (let g = 1; g <= 6; g++) if (tm[g] !== undefined) { tokCaps += g * tm[g].length; break; }
    }
    const camRes = ['camelCase', 'XMLHttp', 'a2b', 'plain text'].map(s => {
      const m = rCam.exec(s);
      return m ? m[0] + '@' + m.index : 'none';
    }).join(',');

    // Batched canonical 1-byte ASCII Array.join('') + Map/Set forEach.
    const chars = [];
    for (let i = 0; i < 700; i++) chars.push(String.fromCharCode(97 + (i % 26)));
    const joined = chars.join('');
    const mp = new Map([['a', 1], ['b', 2], ['c', 3]]);
    const st = new Set([10, 20, 30]);
    let feSum = 0;
    mp.forEach((v, k) => { feSum += v + k.charCodeAt(0); });
    st.forEach((v, k) => { feSum += v + k; });

    skSum + ',' + roHit + ';' + (lineM ? lineM.length : 0) + ',' + (blkM ? blkM.length : 0) + ',' +
      tokCaps + ',' + camRes + ';' + joined.length + ':' + joined.slice(600, 608) + ';' + feSum`,
  wave58: `
    // Truthiness-only RegExp.exec fast path (non-global, global lastIndex, RegExp.$1, non-bool control).
    const rDg = /^(?:[a-z_$][a-z-_$0-9]*\\.)*[a-z_$][a-z-_$0-9]*(?:\\.\\*)?$/i;
    const rCap = /(\\w+)=(\\d+)/;
    const rGlob = /\\d+/g;
    let exHits = 0, lastCap = '', gIdx = 0;
    for (let i = 0; i < 20; i++) {
      if (rDg.exec('foo.bar_1.*')) exHits++;
      if (!rDg.exec('1bad.name')) exHits++;
      if (rCap.exec('key=42')) lastCap = RegExp.$1 + ':' + RegExp.$2;
      if (rGlob.exec('a1 b2')) gIdx = rGlob.lastIndex;
      rGlob.lastIndex = 0;
    }
    const litBool = !!(/^[a-z]+$/.exec('hello')) + ',' + !(/^[a-z]+$/.exec('123'));
    const fullExec = /a(\\d+)/.exec('xa99')[1];

    // FastMatcher HighlightEsc3 + PrismPropQuote + AnchoredDottedIdent parity.
    const rH1 = /(\\\\[\\s\\S])|(')|(\\n)/gm;
    const rH2 = /(\\\\[\\s\\S])|(\\[)|(\\/[gimuy]*)/gm;
    const rPq = /((?:^|[,{])[ \\t]*)(["'])(?:\\\\(?:\\r\\n|[\\s\\S])|(?!\\2)[^\\\\\\r\\n])*\\2(?=\\s*:)/gm;
    const h1 = "a\\\\'b'c\\nd".match(rH1);
    const h2 = 'a\\\\x[b]/gi'.match(rH2);
    const pq = '{ "a": 1, \\'b\\': 2\\n  "c" : 3, "no" }'.match(rPq);

    // Zero-rescan intern_ascii (>14B) + canonical 1-byte template/concat_prim + effectful outer loop hoist.
    const gList = ['div', 'span', 'section', 'article'];
    const outArr = new Array(4);
    let tplLen = 0;
    for (let k = 0; k < 25; k++) {
      for (let i = 0; i < gList.length; i++) {
        const s = \`<\${gList[i]} class="c\${k & 31}">\${k + 100}</\${gList[i]}>\`;
        outArr[i] = 'p' + (k & 7) + s;
        tplLen += outArr[i].length;
      }
    }

    exHits + ',' + lastCap + ',' + gIdx + ',' + litBool + ',' + fullExec + ';' +
      (h1 ? h1.length : 0) + ',' + (h2 ? h2.length : 0) + ',' + (pq ? pq.length : 0) + ';' + tplLen`,
  wave59: `
    // Compiled Map & Set for-of (IterOpen/IterStepPair/IterStep Set + mutation during iteration + break + proto override).
    const mp = new Map([['a', 10], ['b', 20], ['c', 30]]);
    const st = new Set([1, 2, 3, 4]);
    let mSum = 0, sSum = 0;
    for (let k = 0; k < 20; k++) {
      for (const [key, val] of mp) { mSum += key.charCodeAt(0) + val; if (k === 0 && key === 'b') mp.set('d', 40); }
      for (var [vk, vv] of mp) { mSum += vk.charCodeAt(0) + vv; }
      for (const x of st) { sSum += x; if (x === 3) break; }
    }
    const emptyM = new Map(), emptyS = new Set();
    let eCnt = 0;
    for (const [k, v] of emptyM) eCnt += 10;
    for (const x of emptyS) eCnt += 100;
    const customM = new Map([['z', 9]]);
    customM[Symbol.iterator] = function* () { yield ['override', 77]; };
    let ovOut = '';
    for (const [k, v] of customM) ovOut += k + ':' + v;

    // PrismTemplateString FastMatcher (nested 3-level braces, empty \${}, escapes, unclosed) + AffixAlt inner cap.
    const rTpl = /\`(?:\\\\[\\s\\S]|\\$\\{(?:[^{}]|\\{(?:[^{}]|\\{[^}]*\\})*\\})+\\}|(?!\\$\\{)[^\\\\\`])*\`/g;
    const tplSrc = '\`hi\` \`a\\\\\`b\` \`\${a + b}\` \`\${}\` \`\${{a:{b:1}}}\` \`unclosed \`ok\`';
    const tplHits = tplSrc.match(rTpl);
    const rAb = /\\[object (Boolean|Number|String|Function|Array|Date|RegExp)\\]/;
    const abHit = rAb.exec('[object RegExp]');

    // MaybeUninit h_template_concat (0..9, 10..99, 100..9999, negative, >= 10000) + Object.assign shaped.
    let tcOut = '';
    for (const n of [0, 7, 42, 321, 7999, -15, 123456]) tcOut += \`[\${n}]\`;
    const dst = {};
    Object.assign(dst, { a: 1, b: 2, c: 3 }, { b: 20, d: 4 });

    mSum + ',' + sSum + ',' + eCnt + ',' + ovOut + ';' + (tplHits ? tplHits.length : 0) + ',' +
      (abHit ? abHit[1] : 'none') + ';' + tcOut + ';' + dst.a + ',' + dst.b + ',' + dst.c + ',' + dst.d`,
  wave60: `
    // Inline eq_const_str (1..16B Latin-1 across Short/Long/Latin1/Slice/Rope/UTF-16/non-string) + same_strings.
    const parts = ['.', '..', 'dashboard', 'components', '0123456789abcdef', 'caf\u00e9', 'a\u2603b', 42, null];
    const dynDot = ('x.' + 'y').slice(1, 2);
    const dynDots = 'a..b'.slice(1, 3);
    const dynLong = ('01234567' + '89abcdef');
    const dynLat = ('ca' + 'f\u00e9');
    let eqHits = 0;
    for (let k = 0; k < 20; k++) {
      for (let i = 0; i < parts.length; i++) {
        const s = parts[i];
        if (s === '.') eqHits += 1;
        if (s === '..') eqHits += 2;
        if (s === 'dashboard') eqHits += 4;
        if (s === '0123456789abcdef') eqHits += 8;
        if (s === 'caf\u00e9') eqHits += 16;
      }
      if (dynDot === '.') eqHits += 1;
      if (dynDots === '..') eqHits += 1;
      if (dynLong === '0123456789abcdef') eqHits += 1;
      if (dynLat === 'caf\u00e9') eqHits += 1;
      if (dynDot === dynDots) eqHits += 1000;
      if (dynLong === parts[4]) eqHits += 1;
    }

    // Expanded each_cb_inline_safe (typeof, ===, !==, nullish) + Object(obj) no-op vs Object(prim/null).
    const mix = [1, 'a', null, undefined, { x: 1 }, 'b'];
    const strs = mix.filter(x => typeof x === 'string');
    const nonNull = mix.filter(x => x !== null && x !== undefined);
    const objRef = { z: 9 };
    const objSame = Object(objRef) === objRef;
    const objBox = typeof Object(7) === 'object' && Object(7).valueOf() === 7;
    const objNull = typeof Object(null) === 'object' && Object(null) !== null;

    // FastMatcher SemverPrefix + ClassOrLit + PrismConstant + PowerSort stability + entries/find.
    const rSem = /^(\\d+)\\.(\\d+)\\.(\\d+)/;
    const semM = rSem.exec('12.345.67-beta');
    const rUrl = /[!'()~]|%20/g;
    const urlM = 'a%20b!c(d)~%21'.match(rUrl);
    const rCon = /\\b[A-Z](?:[A-Z_]|\\dx?)*\\b/g;
    const conM = 'foo MAX_2x BAR_1 aB C0x1'.match(rCon);
    const arr = Array.from({ length: 40 }, (_, i) => ({ k: i & 7, id: i }));
    arr.sort((a, b) => a.k - b.k);
    let stable = 1;
    for (let i = 1; i < arr.length; i++) {
      if (arr[i - 1].k === arr[i].k && arr[i - 1].id > arr[i].id) stable = 0;
    }
    let entSum = 0;
    for (const [idx, val] of [10, 20, 30].entries()) entSum += idx * 100 + val;
    const found = arr.find(o => o.id === 37);

    eqHits + ';' + strs.length + ',' + nonNull.length + ',' + objSame + ',' + objBox + ',' + objNull + ';' +
      (semM ? semM.slice(1).join('.') : 'no') + ',' + (urlM ? urlM.length : 0) + ',' +
      (conM ? conM.join('|') : '') + ';' + stable + ',' + entSum + ',' + (found ? found.k : -1)`,
  wave61: `
    // Static 1-byte ASCII invariant (slice/substring/clamped/UTF-16/Short===Short) + single-i64.eq.
    const ws = 'a \\r\\n\\t\\x0b\\u00a0z'.split('');
    const sliced1 = 'hello!'.slice(5, 99);
    const slicedUtf16 = '\\u2603x\\u2603'.slice(1, 2);
    let wsCnt = 0;
    for (let k = 0; k < 20; k++) {
      for (let i = 0; i < ws.length; i++) {
        const c = ws[i];
        if (c === ' ' || c === '\\r' || c === '\\n' || c === '\\t' || c === '\\x0b' || c === '\\u00a0') wsCnt++;
      }
      if (sliced1 === '!') wsCnt++;
      if (slicedUtf16 === 'x') wsCnt++;
      if (('ab' + 'cd') === ('a' + 'bcd')) wsCnt++;
      if (('ab' + 'cd') === ('ab' + 'ce')) wsCnt += 1000;
    }

    // PrettifyCharset + RegexPartsTokenizer FastMatchers.
    const rCh = /\\\\u[0-9A-Fa-f]{4}|\\\\x[0-9A-Fa-f]{2}|\\\\[0-3][0-7]{0,2}|\\\\[0-7]{1,2}|\\\\[\\s\\S]|-|[^-\\\\]/g;
    const chM = 'a-z\\\\u0041\\\\x20\\\\077\\\\47\\\\d'.match(rCh);
    const rPt = /(?:\\[(?:[^\\x5C\\x5D]|\\\\[\\s\\S])*\\]|\\\\u[A-Fa-f0-9]{4}|\\\\x[A-Fa-f0-9]{2}|\\\\[0-9]+|\\\\[^ux0-9]|\\(\\?[:!=]|[\\(\\^]|[^\\x5B\\x5C\\(\\)\\^]+)/g;
    const ptM = '^(?:[a-z\\\\]]+|\\\\u0041\\\\1)foo'.match(rPt);

    // Frameless (a, b) => a.prop - b.prop stable sort + getter fallback + -0/+0 stability.
    const items = [
      { v: 3, id: 0 }, { v: -0, id: 1 }, { v: 1, id: 2 }, { v: 0, id: 3 },
      { v: 3, id: 4 }, { v: 2, id: 5 }, { v: 1, id: 6 },
    ];
    items.sort((a, b) => a.v - b.v);
    const ascIds = items.map(o => o.id).join(',');
    items.sort((a, b) => b.v - a.v);
    const descIds = items.map(o => o.id).join(',');
    let getterHits = 0;
    const withGetter = [
      { v: 2 }, { v: 1 }, { v: 4 },
      { get v() { getterHits++; return 3; } },
    ];
    withGetter.sort((a, b) => a.v - b.v);

    wsCnt + ';' + (chM ? chM.length : 0) + ',' + (ptM ? ptM.length : 0) + ';' +
      ascIds + '|' + descIds + '|' + (getterHits > 0)`,
  wave62: `
    // Chained a+b+c fusion (left-nested, right-nested, numeric-first negative control, 4-way chain) + short ASCII slice copy-out.
    function join3(a, b, c) { return a + b + c; }
    function joinRight(c, a, b) { return c + (a + b); }
    let c3Out = '';
    for (let i = 0; i < 20; i++) {
      c3Out = join3('k', i, ':v') + '|' + joinRight('p:', 'x', i);
    }
    const numFirst = joinRight(1, 2, 'z');
    const numLeft = join3(1, 2, 'z');
    const pref = 'vtp_enableScroll'.substring(0, 4);
    const prefEq = pref === 'vtp_' && pref === ('vt' + 'p_');

    // LodashUnicodeWord + PrismFunction FastMatchers.
    const rPrismFn = /#?(?!\\s)[_$a-zA-Z\\xA0-\\uFFFF](?:(?!\\s)[$\\w\\xA0-\\uFFFF])*(?=\\s*[=:]\\s*(?:async\\s*)?(?:\\bfunction\\b|(?:\\((?:[^()]|\\([^()]*\\))*\\)|(?!\\s)[_$a-zA-Z\\xA0-\\uFFFF](?:(?!\\s)[$\\w\\xA0-\\uFFFF])*)\\s*=>))/g;
    const fnM = 'const a = function(){}; obj = { b: async (x) => x, c: y => y }'.match(rPrismFn);

    // Proxy get/set/has + Object.prototype.toString + Object.keys/values/entries.
    const target = { a: 1, b: 2 };
    let trapHits = 0;
    const p = new Proxy(target, {
      get(t, k, r) { trapHits++; return Reflect.get(t, k, r); },
      set(t, k, v, r) { trapHits++; return Reflect.set(t, k, v, r); },
    });
    let pSum = 0;
    for (let i = 0; i < 15; i++) { p.a = i; pSum += p.a + p.b; }
    const tag = Object.prototype.toString.call(target);
    const kv = Object.entries(target).map(([k, v]) => k + '=' + v).join(',');

    c3Out + ';' + numFirst + ',' + numLeft + ',' + prefEq + ';' +
      (fnM ? fnM.join(',') : '') + ';' + trapHits + ',' + pSum + ',' + tag + ',' + kv`,
  wave63: `
    // PrismJsNumber + PrismJsKeyword + MaybeUninit join_short_latin1 + collect_shaped + collection_for_each + template inline recovery.
    const rNum = /(^|[^\\w$])(?:NaN|Infinity|0[bB][01]+(?:_[01]+)*n?|0[oO][0-7]+(?:_[0-7]+)*n?|0[xX][\\dA-Fa-f]+(?:_[\\dA-Fa-f]+)*n?|\\d+(?:_\\d+)*n|(?:\\d+(?:_\\d+)*(?:\\.(?:\\d+(?:_\\d+)*)?)?|\\.\\d+(?:_\\d+)*)(?:[Ee][+-]?\\d+(?:_\\d+)*)?)(?![\\w$])/g;
    const nums = 'x=0xFF_1n + 3.14e-2 + .5 + NaN + 0b1010 + foo123'.match(rNum);
    const items = ['a', 'b', 'c', 1, 22, 333, 4444];
    const joined = items.join('-');
    const obj = { alpha: 1, beta: 2, gamma: 3, delta: 4 };
    const vals = Object.values(obj).join(',');
    const ents = Object.entries(obj).map(([k, v]) => k + ':' + v).join('|');
    const mp = new Map([['x', 10], ['y', 20], ['z', 30]]);
    let fe = 0;
    mp.forEach((v, k) => { fe += v + k.charCodeAt(0); });
    let tpl = '';
    for (let i = 0; i < 40; i++) tpl = \`<p id="p\${i}">\${i * 3}</p>\`;
    (nums ? nums.length : 0) + ';' + joined + ';' + vals + ';' + ents + ';' + fe + ';' + tpl`,
  wave64: `
    // Inlined arguments[i] (constant, dynamic, OOB) + f.apply(this, arguments) runtime-argc + Symbol keyed read/write + ClosureTemplate fast paths + Prism/XML SIMD.
    function sumArgs() {
      let s = 0;
      for (let i = 0; i < arguments.length; i++) s += arguments[i];
      return s;
    }
    function pickArg(k) { return arguments[k]; }
    function wrapApply(f) { return function () { return f.apply(this, arguments); }; }
    const wrapped = wrapApply(sumArgs);
    let argOut = 0;
    for (let i = 0; i < 30; i++) {
      argOut += sumArgs(i, i + 1, 2) + wrapped(1, 2, i & 7);
      const p = pickArg(1, 10, 20);
      if (p === 10) argOut += 1;
      if (pickArg(5, 10) === undefined) argOut += 2;
    }
    const S1 = Symbol('s1'), S2 = Symbol('s2');
    const objs = Array.from({ length: 12 }, (_, i) => ({ [S1]: i, [S2]: i * 2, n: i }));
    let symSum = 0;
    for (let r = 0; r < 20; r++) {
      for (let i = 0; i < objs.length; i++) {
        const o = objs[i];
        symSum += o[S1] + o[S2];
        o[S2] = (r + i) & 15;
      }
    }
    function mkClosed(a, b, c) { return function (x) { return a + b + c + x; }; }
    let clSum = 0;
    for (let i = 0; i < 20; i++) clSum += mkClosed(i, i + 1, 3)(2);
    const rFv = /#?(?!\\s)[_$a-zA-Z\\xA0-\\uFFFF](?:(?!\\s)[$\\w\\xA0-\\uFFFF])*(?=\\s*[=:]\\s*(?:async\\s*)?(?:\\bfunction\\b|(?:\\((?:[^()]|\\([^()]*\\))*\\)|(?!\\s)[_$a-zA-Z\\xA0-\\uFFFF](?:(?!\\s)[$\\w\\xA0-\\uFFFF])*)\\s*=>))/g;
    const fvM = 'const f = (x) => x; let g = async function() {}'.match(rFv);
    argOut + ';' + symSum + ';' + clSum + ';' + (fvM ? fvM.join(',') : '')`,
  wave65: `
    // Streaming VirtualSplit (.some/.find/.every/.forEach/.findIndex + edge cases) & dynamic T_STR separator multi-read.
    const bad = ['__proto__', 'constructor', 'prototype'];
    let spSum = 0;
    const dynSep = '.';
    for (let i = 0; i < 20; i++) {
      if ('gtm.start'.split('.').some(p => bad.indexOf(p) !== -1)) spSum += 1000;
      if ('a.__proto__.b'.split('.').some(p => bad.indexOf(p) !== -1)) spSum += 1;
      const found = '/learn/react/hooks'.split('/').find(p => p.startsWith('re'));
      if (found === 'react') spSum += 2;
      const idx = 'a..b'.split('.').findIndex(p => p === '');
      if (idx === 1) spSum += 4;
      if ('a.'.split('.').every(p => typeof p === 'string')) spSum += 8;
      let parts = 'series.line'.split(dynSep);
      if (parts[0] === 'series' && parts[1] === 'line') spSum += 16;
      if (''.split('.').some(p => p === '')) spSum += 32;
      // 3-arg callback must still receive real array!
      const len3 = 'x.y.z'.split('.').findIndex((v, idx, arr) => arr.length === 3 && idx === 2);
      if (len3 === 2) spSum += 64;
    }

    // Fast Array/Map/Set/String[Symbol.iterator] + mixed-receiver HasOwn (including null TypeError).
    const itArr = [1, 2][Symbol.iterator]();
    const itMap = new Map([['a', 1]])[Symbol.iterator]();
    const itSet = new Set([9])[Symbol.iterator]();
    const itStr = 'hi'[Symbol.iterator]();
    const hasMixed = [true, 1, 'abc', { callee: 1 }, { x: 2 }];
    let hasCnt = 0;
    for (let i = 0; i < 20; i++) {
      for (const x of hasMixed) {
        if (Object.prototype.hasOwnProperty.call(x, 'callee')) hasCnt++;
      }
      if (Object.prototype.hasOwnProperty.call('abc', 'length')) hasCnt++;
      if (Object.prototype.hasOwnProperty.call('abc', '0')) hasCnt++;
    }
    let nullThrew = 0;
    try { Object.prototype.hasOwnProperty.call(null, 'callee'); } catch { nullThrew = 1; }

    // encodeURIComponent stack buffer + rope + Map static-char keys.
    const enc = encodeURIComponent(('a b/' + 'caf\u00e9?x=1'));
    const chMap = new Map([['a', 1], ['b', 2], ['c', 3]]);
    const chSum = chMap.get('a') + chMap.get('b') + (chMap.get('z') || 0);

    spSum + ';' + itArr.next().value + ',' + itMap.next().value[0] + ',' + itSet.next().value + ',' + itStr.next().value + ';' +
      hasCnt + ',' + nullThrew + ';' + enc + ';' + chSum`,
  wave66: `
    // Chained a.split('.').some(...) & e.split('/').find(...) streaming VirtualSplit + NBSP parseFloat + descriptor fast path + ClassRun/XmlJsTokenizer.
    const deny = ['__proto__', 'constructor', 'prototype'];
    const roots = ['(..)(..)', '(.)', '(..)', '(...)'];
    function ca(a) { return a.split('.').some(function (b) { return deny.indexOf(b) !== -1; }); }
    function ro(e) { return void 0 !== e.split('/').find(seg => roots.find(t => seg.startsWith(t))); }
    let hits = 0;
    for (let i = 0; i < 30; i++) {
      if (ca('gtm.start')) hits += 1000;
      if (ca('a.constructor.b')) hits += 1;
      if (ro('/learn/react')) hits += 1000;
      if (ro('/(..)/next')) hits += 2;
      if ('abc'.split('').some(c => c === 'b')) hits += 4;
      if (('a'.repeat(20) + '.z').split('.').some(p => p === 'z')) hits += 8;
    }
    const mapped = ' a : b '.split(':').map(p => p.trim()).join('|');
    let feStr = '';
    'x:y'.split(':').forEach(p => { feStr += p; });
    const pf = parseFloat('\\u00a03.5px') + parseFloat(' \\u00a0-0.5');
    const obj = {};
    Object.defineProperty(obj, 'x', { value: 42, writable: true, enumerable: true, configurable: true });
    const tag = Object.prototype.toString.call(obj) + ',' + Object.prototype.toString.call(123);
    const ty = /\\[object (\\w+)\\]/.exec(Object.prototype.toString.call([1]));
    hits + ';' + mapped + ',' + feStr + ';' + pf + ';' + obj.x + ';' + tag + ';' + (ty ? ty[1] : 'no')`,
  wave67: `
    // GetGlobalIc/GetGlobalSlot narrowing (mono string sep + polymorphic global negative control).
    var gSep = '.';
    var gPoly = 'abc';
    function splitGlobal(s) { const p = s.split(gSep); return (p[0] || '') + '|' + (p[1] || ''); }
    function readPoly(k) { if (k === 10) gPoly = 99; return typeof gPoly; }
    let gOut = '';
    for (let i = 0; i < 20; i++) gOut = splitGlobal('series.line') + ':' + readPoly(i);

    // Inline int-in-Ordinary-elements & int_named_cache (hits, misses, holes, inherited proto).
    const numObj = { '0': 10, '1': 20, '2': 30 };
    const dense = [5, 6, 7];
    const holey = [1, , 3];
    const proto = { 4: 400 };
    const child = Object.create(proto);
    child[0] = 100;
    let inSum = 0;
    for (let i = 0; i < 25; i++) {
      const k = i & 3;
      if (k in numObj) inSum += numObj[k];
      if (k in dense) inSum += dense[k];
      if (1 in holey) inSum += 1000;
      if (4 in child) inSum += child[4];
      if (-1 in dense) inSum += 10000;
    }

    // Pure inlined call loop (f.apply(this, arguments)) + make_array/join('').
    function addMul(a, b) { return a * 2 + b; }
    function wrap(f) { return function () { return f.apply(this, arguments); }; }
    const w = wrap(addMul);
    let wSum = 0;
    for (let i = 0; i < 200; i++) wSum = (wSum + w(i & 31, 3)) | 0;
    const jArr = Array(10).fill('ab');
    const jStr = jArr.join('') + ',' + Array(1, 2, 3).join('-');

    gOut + ';' + inSum + ';' + wSum + ';' + jStr`,
  wave68: `
    // Zero-dup-slice regex alternation captures + 1-capture patterns.
    const tokRe = /(\\s+)|([A-Za-z_$][\\w$]*)|(\\d+)|([{}()[\\];,.])/g;
    let tokSum = 0, tm;
    while ((tm = tokRe.exec('let x = foo(12, 34);'))) {
      for (let i = 1; i <= 4; i++) if (tm[i] !== undefined) { tokSum += tm[i].length; break; }
    }
    const tagRe = /\\[object (Boolean|Number|String|Function|Array|Date|RegExp)\\]/;
    const tagMatch = '[object Array]'.match(tagRe)[1] + ':' + '[object Object]'.match(/\\[object (\\w+)\\]/)[1];

    // Map/Set forEach, iterator next, SameValueZero (-0/+0, NaN, static vs heap strings).
    const m = new Map([['a', 1], ['ab', 2], ['abcdefghij', 3], [-0, 4], [NaN, 5]]);
    let mSum = m.get(+0) + m.get(NaN) + m.get('a') + m.get('ab') + m.get('abcdefghij');
    m.forEach((v, k) => { if (typeof v === 'number') mSum += v; });
    for (const [k, v] of m.entries()) mSum += v;
    const s = new Set(['x', 'xy', 'z']);
    s.forEach(v => { mSum += v.length; });

    // h_new_closure*, h_str_slice, h_concat short ASCII + pure inlined apply loop (incl 0-trip).
    function mk(a, b) { return function (c) { return a + b + c; }; }
    const fns = [];
    for (let i = 0; i < 30; i++) fns.push(mk('p' + i, 'q'));
    const sl = 'hello-world'.slice(0, 5) + ':' + 'hello-world'.slice(6) + ':' + 'abc'.slice(1, 2);
    function target(a, b) { return a * 2 + b; }
    function wrap(f) { return function () { return f.apply(this, arguments); }; }
    var wrapped = wrap(target);
    function runLoop(n) {
      let t = 0;
      for (let i = 0; i < n; i++) t = (t + wrapped(i & 31, 3)) | 0;
      return t;
    }
    let pSum = 0;
    for (let k = 0; k < 20; k++) pSum = (pSum + runLoop(50) + runLoop(0)) | 0;

    tokSum + ';' + tagMatch + ';' + mSum + ';' + fns[29]('!') + ';' + sl + ';' + pSum`,
  wave69: `
    // VirtualMatchCap (StrMatch[1], RegExpExec + ternary, miss -> null, null[1] TypeError, RegExp.$1).
    const Ab = /\\[object (Boolean|Number|String|Function|Array|Date|RegExp)\\]/;
    function getTypeExec(x) {
      const b = Ab.exec(Object.prototype.toString.call(Object(x)));
      return b ? b[1].toLowerCase() : 'object';
    }
    function getTypeMatch(x) {
      return Object.prototype.toString.call(x).match(/\\[object (\\w+)\\]/)[1].toLowerCase();
    }
    let rxOut = '';
    for (let i = 0; i < 30; i++) {
      rxOut = getTypeExec([1]) + ',' + getTypeExec({}) + ',' + getTypeExec('hi') + ',' + getTypeMatch(42) + ',' + RegExp.$1;
    }
    let nullThrew = false;
    try { 'no-match'.match(/\\[object (\\w+)\\]/)[1]; } catch (e) { nullThrew = e instanceof TypeError; }

    // match_all_fast_no_caps (whole-text match, multi-match, no-match).
    const wordRe = /[^\\x20\\t\\r\\n\\f]+/g;
    let maOut = '';
    for (let i = 0; i < 30; i++) {
      maOut = ('bot-bar'.match(wordRe) || []).join('|') + ':' + ('a  b\\tc'.match(wordRe) || []).join(',') + ':' + ('   '.match(wordRe) === null);
    }

    // Map/Set int32 vs f64 SameValueZero + Object keys + array filter/map/forEach/sort + Object define/assign/desc.
    const km = new Map();
    for (let i = 0; i < 20; i++) km.set(i, i * 2);
    km.set(1.0, 999);
    const kobj = { k: 1 };
    km.set(kobj, 77);
    const kmSum = km.get(1) + km.get(1.0) + km.get(kobj) + km.get(10);
    const arr = [5, 2, 8, 1, 9, 3, 7, 4, 6, 0];
    const filtered = arr.filter(x => x > 3).map(x => x * 2).sort((a, b) => a - b);
    let feSum = 0;
    filtered.forEach(x => { feSum += x; });
    const dst = Object.assign({ a: 1 }, { b: 2, c: 3 });
    Object.defineProperty(dst, 'd', { value: 4, writable: true, enumerable: true, configurable: true });
    const desc = Object.getOwnPropertyDescriptor(dst, 'd');

    rxOut + ';' + nullThrew + ';' + maOut + ';' + kmSum + ';' + feSum + ';' + dst.a + dst.b + dst.c + dst.d + ':' + desc.writable`,
  wave70: `
    // Inline SetGlobalIc (primitive + GC object + try-finally writes) & dynamic non-literal StrMatch cap.
    var gLog = 0;
    var gObj = null;
    function tf(x) {
      try { try { if (x & 1) return x; } finally { gLog++; } return -x; } finally { gLog += 2; }
    }
    let tfSum = 0;
    for (let i = 0; i < 60; i++) { tfSum = (tfSum + tf(i)) | 0; gObj = { i }; }
    const dynRe = /\\[object (\\w+)\\]/;
    const dynGlobalRe = /[a-z]+/g;
    function matchDyn(s, r) { const m = s.match(r); return m ? m[1] : 'none'; }
    let md = '';
    for (let i = 0; i < 25; i++) md = matchDyn('[object Date]', dynRe) + ':' + matchDyn('aa bb cc', dynGlobalRe);

    // Multi-cap adaptive Symbol fields + for-of text with UTF-16 & surrogate pairs + Math/Number fast paths.
    const K1 = Symbol('k1'), K2 = Symbol('k2');
    function Box(v) { this[K1] = v; this[K2] = 1; this.n = v; }
    const boxes = [];
    for (let i = 0; i < 20; i++) boxes.push(new Box(i));
    let symSum = 0;
    for (let r = 0; r < 10; r++) for (let i = 0; i < 20; i++) {
      const b = boxes[i]; symSum = (symSum + b[K1] + b[K2]) | 0; b[K2] = r & 3;
    }
    const text = 'Grüße 你好 😀 plain ';
    let cpSum = 0;
    for (let k = 0; k < 4; k++) for (const ch of text) cpSum = (cpSum * 31 + ch.codePointAt(0)) | 0;
    const mRes = [
      Math.pow(2.5, 2), Math.pow(2, 10), Math.pow(9, 0.5), Math.pow(-Infinity, 0.5),
      Math.pow(4, -1), parseFloat('1.5e-2'), Number('  -42.25  '), Math.hypot(3, 4),
      '  hello  '.trim(), 'abcdef'.slice(1, 4), 'abcdef'.indexOf('de')
    ].join('|');

    tfSum + ':' + gLog + ':' + gObj.i + ';' + md + ';' + symSum + ';' + cpSum + ';' + mRes`,
  wave71: `
    // 8-class megamorphic method dispatch + 3-level class inheritance (direct-mapped placed cache).
    class M0 { constructor(v) { this.v = v; } step(x) { return x + this.v; } }
    class M1 { constructor(v) { this.v = v; } step(x) { return x ^ this.v; } }
    class M2 { constructor(v) { this.v = v; } step(x) { return x - this.v; } }
    class M3 { constructor(v) { this.v = v; } step(x) { return (x * 3 + this.v) | 0; } }
    class M4 { constructor(v) { this.v = v; } step(x) { return x | this.v; } }
    class M5 { constructor(v) { this.v = v; } step(x) { return x + this.v + 5; } }
    class M6 { constructor(v) { this.v = v; } step(x) { return x + this.v + 6; } }
    class M7 { constructor(v) { this.v = v; } step(x) { return x + this.v + 7; } }
    const ctors = [M0, M1, M2, M3, M4, M5, M6, M7];
    const objs = [];
    for (let i = 0; i < 24; i++) objs.push(new ctors[i & 7](i & 15));
    let mSum = 1;
    for (let r = 0; r < 10; r++) for (let i = 0; i < objs.length; i++) mSum = objs[i].step(mSum) & 0xffff;

    // Template concat, sort prop-sub & numeric, iterator result, URI encode/decode, Date math.
    const tags = ['div', 'span', 'a', 'p'];
    let tLen = 0;
    for (let i = 0; i < 40; i++) tLen += \`<\${tags[i & 3]} c="\${i & 15}">\${i}</\${tags[i & 3]}>\`.length;
    const items = [{ k: 3 }, { k: 1 }, { k: 2 }, { k: 1 }].sort((a, b) => a.k - b.k);
    const enc = encodeURIComponent('plain') + ':' + encodeURIComponent('a b/c?d=1&é');
    const dec = decodeURIComponent('plain') + ':' + decodeURIComponent('a%20b%2Fc%3Fd%3D1%26%C3%A9');
    const d = new Date(Date.UTC(2026, 11, 27, 1, 2, 3, 456));
    const dStr = d.getUTCFullYear() + '-' + d.getUTCMonth() + '-' + d.getUTCDate() + ':' + d.getUTCDay() + ':' + d.getUTCHours();

    mSum + ';' + tLen + ';' + items.map(x => x.k).join(',') + ';' + enc + ';' + dec + ';' + dStr`,
  wave72: `
    // Direct Map/Set/ASCII-string h_array_spread + Object.keys(a).filter(b => a[b]).
    const s = new Set([10, 20, 30, 10]);
    const mp = new Map([['a', 1], ['b', 2]]);
    mp.delete('a');
    mp.set('c', 3);
    const sp = [...s].join(',') + '|' + [...mp].map(p => p[0] + p[1]).join(',') + '|' + [...'hi!'].join('-');
    function cls(o) { return Object.keys(o).filter(function (k) { return o[k]; }).join(' '); }
    let cl = '';
    for (let i = 0; i < 30; i++) cl = cls({ a: true, b: false, c: 1, d: 0 });

    // Generator two-way + Promise.resolve.then + RegExp exec cache + GC pressure on closures/overflow objs.
    function* gen(x) { const y = yield x + 1; return y * 2; }
    let gSum = 0;
    for (let i = 0; i < 20; i++) {
      const it = gen(i);
      gSum += it.next().value + it.next(i + 5).value;
    }
    const rx = /([a-z]+)(\\d+)/;
    let rxSum = 0;
    for (let i = 0; i < 25; i++) rxSum += rx.exec('ab' + i)[2].length;
    const keep = [];
    for (let i = 0; i < 60; i++) {
      const o = { a: i, b: i + 1, c: i + 2, d: i + 3, e: i + 4, f: i + 5, g: i + 6, h: i + 7, j: i + 8 };
      const fn = (z) => o.j + z;
      if (i % 5 === 0) keep.push(fn(1));
    }

    sp + ';' + cl + ';' + gSum + ';' + rxSum + ';' + keep.length + ':' + keep[keep.length - 1]`,
  wave73: `
    // ArrayIterator/MapIterator/SetIterator .next() intrinsic dispatch + override negative controls.
    function sumIter(arr) {
      const it = arr[Symbol.iterator]();
      let s = 0, step = it.next();
      while (!step.done) { s += step.value; step = it.next(); }
      return s;
    }
    let itSum = 0;
    for (let i = 0; i < 30; i++) itSum += sumIter([1, 2, 3, 4]);
    const ov = [1][Symbol.iterator]();
    ov.next = () => ({ value: 9, done: false });
    const ovVal = ov.next().value;
    const mp = new Map([['a', 5], ['b', 7]]);
    const mit = mp[Symbol.iterator]();
    const mNext = mit.next().value[1] + mit.next().value[1];

    // AnchoredAltClass & RunTail regexes (angular-docs.xa) + monomorphic In + IsArray + Proxy traps.
    const prefixRe = /^((?:x|data)[:\\-_])/i;
    const camelRe = /[:\\-_]+(.)/g;
    function normAttr(s) {
      return s.replace(prefixRe, '').replace(camelRe, (_, c) => c.toUpperCase());
    }
    let na = '';
    for (let i = 0; i < 30; i++) na = normAttr('data-ng-repeat') + ':' + normAttr('X_my--attr');
    const tbl = { '0': 10, '1': 20 };
    let ySum = 0;
    for (let i = 0; i < 30; i++) {
      const k = i & 1;
      if (k in tbl) ySum += tbl[k];
      if (Array.isArray(i & 1 ? [1] : tbl)) ySum += 1;
    }
    const target = { a: 3, b: 4 };
    const p = new Proxy(target, { get(t, k) { return t[k] * 2; }, has(t, k) { return k in t; } });
    let pSum = 0;
    for (let i = 0; i < 20; i++) pSum += p.a + ('b' in p ? p.b : 0);

    itSum + ':' + ovVal + ':' + mNext + ';' + na + ';' + ySum + ';' + pSum`,
  wave74: `
    // String.replace(rx, fn) intrinsic + throwing callback unwind + literal replace/replaceAll.
    const fmtRe = /\\[([^\\]]+)\\]|Y{2,4}|M{1,2}|D{1,2}/g;
    function fmt(s) {
      return s.replace(fmtRe, (m, esc) => esc || (m === 'YYYY' ? '2026' : m === 'MM' ? '12' : '27'));
    }
    let fOut = '';
    for (let i = 0; i < 30; i++) fOut = fmt('[Year:] YYYY-MM-DD');
    let repThrew = false;
    try { 'abc'.replace(/a/, () => { throw new Error('boom'); }); } catch (e) { repThrew = e.message === 'boom'; }
    const litRep = 'hello'.replace('z', 'x') + '|' + 'hello world'.replace('world', 'gale') + '|' + 'a-b-c'.replaceAll('-', '+');

    // Object.create(proto) + Object.assign(nonEmpty, src) + empty src + pow2 div/rem.
    const proto = { tag: 7 };
    let ocSum = 0;
    for (let i = 0; i < 30; i++) {
      const o = Object.create(proto);
      const a = Object.assign({ x: 1 }, {}, { y: i & 7, z: 2 });
      ocSum += o.tag + a.x + a.y + a.z + (((i + 8) >> 0) % 4);
    }

    fOut + ';' + repThrew + ';' + litRep + ';' + ocSum`,
  wave75: `
    // String.toString/valueOf & Boolean.valueOf intrinsics + boxed/TypeError negative controls.
    function idOps(s, b) { return s.toString() + ':' + s.valueOf() + ':' + b.valueOf(); }
    let idOut = '';
    for (let i = 0; i < 30; i++) idOut = idOps('gale', (i & 1) === 0);
    const boxedOk = new String('box').toString() + ':' + new Boolean(false).valueOf();
    let strThrew = false;
    try { String.prototype.toString.call({}); } catch (e) { strThrew = e instanceof TypeError; }

    // OptClassLit, LookaheadClass, ClassOrLookByte regexes + global/non-global callback replace.
    const rOpt = /\\s*\\}\\}/;
    const rLook = /(?=[{};])/;
    const rPost = /[\\t\\n\\f\\r !"#'():;@[\\\\\\]{}]|\\/(?=\\*)/g;
    let rxRes = '';
    for (let i = 0; i < 20; i++) {
      const m1 = rOpt.exec('  }}x');
      const m2 = rLook.exec('abc;def');
      rPost.lastIndex = 0;
      const m3 = rPost.exec('foo/*bar*/');
      rxRes = (m1 ? m1[0].length : -1) + ':' + (m2 ? m2.index : -1) + ':' + (m3 ? m3.index : -1);
    }
    const cbNone = 'plain'.replace(/[0-9]+/g, (m) => m + '!');
    const cbG0 = 'a1b22c'.replace(/[0-9]+/g, (m, off) => '[' + m + '@' + off + ']');
    const cbG1 = 'a-b_c'.replace(/[-_](.)/g, (_, ch) => ch.toUpperCase());
    const cbOnce = 'x12y34'.replace(/(\\d+)/, (_, d) => '<' + d + '>');

    idOut + ';' + boxedOk + ';' + strThrew + ';' + rxRes + ';' + cbNone + '|' + cbG0 + '|' + cbG1 + '|' + cbOnce`,
  wave76: `
    // Number.prototype.toString primitive method dispatch + Object.create + JSON.parse.
    function fmtNum(n, r) { return n.toString() + '/' + n.toString(r) + '/' + (n + 0.5).toString(); }
    let numOut = '';
    for (let i = 0; i < 30; i++) numOut = fmtNum(200 + i, 16);
    const proto = { k: 7 };
    let ocSum = 0;
    for (let i = 0; i < 30; i++) {
      const a = Object.create(proto);
      const b = Object.create(null);
      b.v = i;
      ocSum += a.k + b.v;
    }
    const ocDesc = Object.create(proto, { z: { value: 11, enumerable: true } });
    let ocThrew = false;
    try { Object.create(42); } catch (e) { ocThrew = e instanceof TypeError; }
    let jpSum = 0;
    for (let i = 0; i < 20; i++) {
      const p = JSON.parse('{"a":' + i + ',"b":[1,2,3]}');
      jpSum += p.a + p.b[2];
    }
    const jpRev = JSON.parse('{"x":4}', (k, v) => (k === 'x' ? v * 3 : v)).x;
    let jpThrew = false;
    try { JSON.parse('{bad'); } catch (e) { jpThrew = e instanceof SyntaxError; }

    // 6-param fn.apply + native apply + Array join/find/some/every/sort.
    function sum6(a, b, c, d, e, f) { return a + b + c + d + e + f; }
    let appSum = 0;
    for (let i = 0; i < 30; i++) {
      appSum += sum6.apply(null, [1, 2, 3, 4, 5, i]) + Math.max.apply(null, [i, 5, 2]);
    }
    const jOut = [].join(',') + '|' + ['only'].join(',') + '|' + [1, 2, 3].join('') + '|' + [1, 2, 3].join('-');
    const arr = [10, 20, 30, 40];
    let fSum = 0;
    for (let i = 0; i < 30; i++) {
      fSum += arr.find((x) => x > 15) + arr.findIndex((x) => x === 30) + (arr.some((x) => x === 40) ? 1 : 0) + (arr.every((x) => x > 0) ? 1 : 0);
    }
    const sLex = [10, 2, 1, 20].sort().join(',');
    const sNum = [10, 2, 1, 20].sort((a, b) => a - b).join(',');

    numOut + ';' + ocSum + ':' + ocDesc.k + ':' + ocDesc.z + ':' + ocThrew + ';' + jpSum + ':' + jpRev + ':' + jpThrew + ';' + appSum + ';' + jOut + ';' + fSum + ';' + sLex + '|' + sNum`,
  wave77: `
    // string_ops 2/3/4/5-byte search + trim with NBSP + URI encode/decode (stack & heap).
    const hay = 'alpha beta gamma delta epsilon zeta eta theta iota kappa lambda';
    let sSum = 0;
    for (let i = 0; i < 30; i++) {
      sSum += hay.indexOf('be') + hay.indexOf('gam') + hay.indexOf('delt') + hay.indexOf('epsilon') + hay.lastIndexOf('ta');
    }
    const trOut = 'plain'.trim() + '|' + ' \\t\\u00a0hi\\u00a0\\n '.trim() + '|' + '  abc  '.trimStart().length;
    const longUri = 'a b/c?d=1&e=2 '.repeat(30);
    const encShort = encodeURIComponent('hello world/a?b=1');
    const decShort = decodeURIComponent(encShort);
    const encLong = encodeURIComponent(longUri);
    const decLong = decodeURIComponent(encLong);
    let uriBad = false;
    try { decodeURIComponent('%ZZ'); } catch (e) { uriBad = e instanceof URIError; }

    // Arrow & regular closures + toLowerCase/toUpperCase + split.
    const fns = [];
    for (let i = 0; i < 20; i++) {
      const k = i * 2;
      fns.push(() => k + 1);
    }
    let clSum = 0;
    for (let i = 0; i < fns.length; i++) clSum += fns[i]();
    const caseOut = 'already'.toLowerCase() + ':' + 'MiXeD'.toLowerCase() + ':' + 'a-b-c'.split('-').join('.');

    // Map/Set forEach with live mutation + Proxy + Object.defineProperty.
    const m = new Map([['a', 1], ['b', 2]]);
    let mSum = 0;
    m.forEach((v, k) => { mSum += v; if (k === 'a') m.set('c', 3); });
    const st = new Set([10, 20]);
    let stSum = 0;
    st.forEach((v) => { stSum += v; if (v === 10) st.add(30); });
    const px = new Proxy({ x: 5 }, { get(t, k) { return t[k] * 2; } });
    const dp = {};
    Object.defineProperty(dp, 'p', { value: 9, enumerable: true, configurable: true });

    sSum + ';' + trOut + ';' + (decShort === 'hello world/a?b=1') + ':' + (decLong === longUri) + ':' + uriBad + ';' + clSum + ';' + caseOut + ';' + mSum + ':' + stSum + ':' + px.x + ':' + dp.p`,
  wave78: `
    // Anchored/multiline/sticky OptClassLit + ignore-case ClassOrLit.
    const rTag = /^\\s*</;
    const rLine = /^\\s*foo/m;
    const rEnd = /\\s*=$/;
    const rCi = /[0-9]|abc/gi;
    let rxOut = 0;
    for (let i = 0; i < 30; i++) {
      rxOut += (rTag.test('  <div>') ? 1 : 0) + (rTag.test('plain') ? 10 : 0);
      rxOut += (rLine.test('x\\n  foo') ? 2 : 0) + (rEnd.test('a  =') ? 4 : 0);
      rxOut += 'xAbC7y'.replace(rCi, '#').length;
    }

    // ExtOp::Pow constant exponents + edge cases + BigInt negative control.
    function powMix(x) {
      return (x ** 0) + (x ** 1) + (x ** 2) + (x ** 3) + (x ** 4) + (x ** -1) + (x ** 0.5);
    }
    let pSum = 0;
    for (let i = 1; i <= 30; i++) pSum += powMix(i);
    const edgePow = ((-Infinity) ** 0.5 === Infinity) + ':' + Object.is((-0) ** 3, -0) + ':' + (2n ** 10n).toString();

    // Object.prototype.toString + tiny prop-sub & boolean Array.sort.
    const tagged = { [Symbol.toStringTag]: 'Gale' };
    const tsOut = [Object.prototype.toString.call({ a: 1 }), Object.prototype.toString.call(tagged), Object.prototype.toString.call([1])].join(',');
    const tiny = [{ k: 3 }, { k: 1 }, { k: 2 }].sort((a, b) => a.k - b.k).map((o) => o.k).join('');
    const boolSort = [3, 1, 2].sort((a, b) => a > b).join('');

    rxOut + ';' + Math.round(pSum) + ';' + edgePow + ';' + tsOut + ';' + tiny + '|' + boolSort`,
  wave79: `
    // Dynamic ExtOp::Pow (**) & Math.pow + BigInt negative control.
    let dp = 0;
    for (let i = 0; i < 40; i++) dp += (2 ** (i & 15)) + Math.pow(i + 1, (i & 3) * 0.5);
    let bigPow = 0n;
    for (let i = 0; i < 10; i++) bigPow += 2n ** BigInt(i & 3);

    // Mixed GetElem (text/object) & mixed GetPropIc (text/num/obj + null TypeError).
    function get0(x, k) { return x[k]; }
    let geOut = '';
    for (let i = 0; i < 30; i++) {
      geOut = String(get0('abcdef', i & 3)) + ':' + String(get0([10, 20, 30, 40], i & 3)) + ':' + String(get0('ab', 9));
    }
    function readProp(x) { return typeof x.toString + ':' + x.foo; }
    let gpOut = '';
    const vals = ['hi', 42, { foo: 7 }, { foo: 8, bar: 1 }];
    for (let i = 0; i < 30; i++) gpOut = readProp(vals[i & 3]);
    let nullThrew = false;
    try { readProp(null); } catch (e) { nullThrew = e instanceof TypeError; }

    // Empty-object h_get_named & dynamic h_set_named.
    const empty = {};
    const np = Object.create(null);
    let nmSum = 0;
    for (let i = 0; i < 30; i++) {
      const k = 'k' + (i & 7);
      if (empty[k] === undefined && np[k] === undefined) nmSum += 1;
      const o = {};
      o[k] = i;
      o['W' + k] = i + 1;
      nmSum += o[k] + o['W' + k];
    }

    Math.round(dp) + ';' + bigPow.toString() + ';' + geOut + ';' + gpOut + ':' + nullThrew + ';' + nmSum`,
  wave80: `
    // Pure F64 MathUnary (19 fns) + Math.atan2 intrinsics + non-numeric arg fallback.
    let mAcc = 0;
    for (let i = 1; i <= 25; i++) {
      const x = i * 0.03;
      mAcc += Math.sin(x) + Math.cos(x) + Math.tan(x) + Math.asin(x) + Math.acos(x) + Math.atan(x);
      mAcc += Math.exp(x) + Math.expm1(x) + Math.log(i) + Math.log10(i) + Math.log2(i) + Math.log1p(x);
      mAcc += Math.cbrt(i) + Math.sinh(x) + Math.cosh(x) + Math.tanh(x) + Math.asinh(x) + Math.acosh(1 + x) + Math.atanh(x);
      mAcc += Math.atan2(x, 1 + x);
    }
    const mStr = Math.sin('0') + ':' + Number.isNaN(Math.sin({}));

    // Non-empty dynamic-shape h_get_named negative cache + mixed GetElem (Array["length"], undef|str, f64).
    const full = { a: 1, b: 2 };
    const fullNull = Object.assign(Object.create(null), { a: 3 });
    let gnSum = 0;
    for (let i = 0; i < 30; i++) {
      const mk = 'miss_' + (i & 7);
      if (full[mk] === undefined && fullNull[mk] === undefined) gnSum += 1;
    }
    function getMix(o, k) { return o[k]; }
    let mxOut = '';
    for (let i = 0; i < 30; i++) {
      mxOut = String(getMix([10, 20, 30], 'length')) + ':' + String(getMix('xyz', i % 3)) + ':' + String(getMix({ '1.5': 9, x: 4 }, (i & 1) ? 1.5 : 'x'));
    }
    function getUndefKey(o, k) { return o[k]; }
    const map = { a: 10, undefined: 99 };
    let ukSum = 0;
    for (let i = 0; i < 30; i++) ukSum += getUndefKey(map, (i & 1) ? 'a' : undefined);

    Math.round(mAcc * 100) + ';' + mStr + ';' + gnSum + ';' + mxOut + ';' + ukSum`,
  wave81: `
    // Object.keys on Arrays, integer-keyed objects, and >65-key DICT objects.
    const kArr = Object.keys([10, , 30]).join(',');
    const kInt = Object.keys({ '115938465': 403, b: 2, '5': 1 }).join(',');
    const big = {};
    for (let i = 0; i < 70; i++) big['k' + i] = i;
    big['0'] = 99;
    const bigCheck = big[0] + ':' + Object.keys(big).length + ':' + Object.keys(big)[0];
    const nullP = Object.create(null);
    nullP['__proto__'] = 7;

    // Unmapped strict CreateArguments vs mapped sloppy arguments negative control.
    function strictArgs() {
      'use strict';
      return arguments.length + ':' + arguments[0] + ':' + arguments[1];
    }
    function sloppyArgs(a) {
      a = 42;
      return arguments[0];
    }
    let argOut = '';
    for (let i = 0; i < 30; i++) argOut = strictArgs(i, i + 1) + '/' + sloppyArgs(i);

    // Polymorphic f.apply(null, [a, b]) and f.apply(null, arguments).
    const fns = [(a, b) => a + b, (a, b) => a * b, (a, b) => a - b];
    function fwd() { return fns[arguments[0] % 3].apply(null, arguments); }
    let apSum = 0;
    for (let i = 1; i <= 30; i++) apSum += fns[i % 3].apply(null, [i, 3]) + fwd(i, 2);

    // Date setters & stack formatters.
    const d = new Date(Date.UTC(2024, 1, 28, 10, 20, 30, 40));
    d.setUTCDate(29);
    d.setUTCHours(23, 59, 58, 500);
    const dIso = d.toISOString() + '|' + d.toUTCString();

    kArr + ';' + kInt + ';' + bigCheck + ':' + nullP['__proto__'] + ';' + argOut + ';' + apSum + ';' + dIso`,
  wave82: `
    // temp_keys ring Object.keys on Arrays/elements/DICT + deep recursion.
    function eq(a, b) {
      if (a === b) return true;
      if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false;
      const ka = Object.keys(a), kb = Object.keys(b);
      if (ka.length !== kb.length) return false;
      for (let i = 0; i < ka.length; i++) if (!eq(a[ka[i]], b[ka[i]])) return false;
      return true;
    }
    const nested = { x: [1, 2, { '10': 3, y: [4, 5] }], z: { '99999': 7 } };
    const nested2 = { x: [1, 2, { '10': 3, y: [4, 5] }], z: { '99999': 7 } };
    let eqCnt = 0;
    for (let i = 0; i < 30; i++) if (eq(nested, nested2)) eqCnt++;

    // arr.length = n shrink + RangeError negative control.
    let lenSum = 0;
    for (let i = 0; i < 30; i++) {
      const a = [1, 2, 3, 4, 5];
      a.length = 2;
      lenSum += a.length + a[1];
      a.length = 0;
      lenSum += a.length;
    }
    let badLen = false;
    try { const a = [1]; a.length = -1; } catch (e) { badLen = e instanceof RangeError; }

    // h_set_named array-index vs non-index digit strings + in on closures + Number/parseInt.
    const idxObj = { a: 1 };
    idxObj['7'] = 13;
    idxObj['01'] = 2;
    const idxOrder = Object.keys(idxObj).join(',') + ':' + idxObj[7];
    function fnTarget() {}
    fnTarget.tag = 5;
    let inCnt = 0;
    for (let i = 0; i < 30; i++) {
      if (('tag' in fnTarget) && !('missing' in fnTarget) && ('length' in fnTarget)) inCnt++;
    }
    const numCheck = Number('123456789012') + ':' + Object.is(Number('-0'), -0) + ':' + parseInt('987654', 10) + ':' + (255.5).toString(16);

    eqCnt + ';' + lenSum + ':' + badLen + ';' + idxOrder + ';' + inCnt + ';' + numCheck`,
  wave83: `
    // h_get_named on Arrays & elements + for...in on Arrays/DICT/proto chains (with non-enum shadowing).
    function getKey(o, k) { return o[k]; }
    let gOut = '';
    const arr3 = [10, 20, 30];
    for (let i = 0; i < 30; i++) gOut = getKey(arr3, '1') + ':' + getKey(arr3, 'length') + ':' + getKey(arr3, '9');
    const base = { inh: 1, shad: 2 };
    const child = Object.create(base);
    child.own = 3;
    Object.defineProperty(child, 'shad', { value: 9, enumerable: false });
    let fiKeys = '';
    for (let i = 0; i < 20; i++) {
      let s = '';
      for (const k in child) s += k + ',';
      fiKeys = s;
    }
    let arrFi = '';
    for (const k in arr3) arrFi += k + ':' + arr3[k] + ',';

    // Direct Object.assign & Array.prototype.splice(start, del) intrinsics + negative controls.
    let oaSum = 0;
    for (let i = 0; i < 30; i++) {
      const dst = { a: 1 };
      Object.assign(dst, { b: i, c: 2 });
      Object.assign(dst, null);
      oaSum += dst.a + dst.b + dst.c;
    }
    const sym = Symbol('s');
    const symDst = Object.assign({}, { [sym]: 7, x: 1 });
    let spSum = 0;
    for (let i = 0; i < 30; i++) {
      const a = [1, 2, 3, 4, 5];
      const rem = a.splice(1, 2);
      const remNeg = a.splice(-1, 1);
      spSum += a.length + rem[0] + rem[1] + remNeg[0];
    }
    class SubArr extends Array {}
    const sub = new SubArr(1, 2, 3);
    const subRem = sub.splice(1, 1);

    gOut + ';' + fiKeys + '|' + arrFi + ';' + oaSum + ':' + symDst[sym] + ';' + spSum + ':' + (subRem instanceof SubArr)`,
  wave85: `
    // Custom iterator fast path: closure next(), normal end and early break with return().
    let ciClosed = 0, ciSum = 0;
    function customIter(n, stop) {
      let k = 0, s = 0;
      const it = {
        [Symbol.iterator]() { return this; },
        next() { return k < n ? { value: k++ * 2 + 1, done: false } : { done: true }; },
        return() { ciClosed++; return { done: true }; },
      };
      for (const x of it) {
        s = s * 5 + x;
        if (x === stop) break;
      }
      return s;
    }
    for (let r = 0; r < 150; r++) ciSum += customIter(4, 99) + customIter(6, 5);
    function customBound(n) {
      let k = 0;
      const next = function () {
        return k < n ? { value: k++, done: false } : { done: true };
      }.bind(null);
      const it = { [Symbol.iterator]() { return { next }; } };
      let s = 0;
      for (const x of it) s += x;
      return s;
    }
    let cbSum = 0;
    for (let r = 0; r < 100; r++) cbSum += customBound(4);

    // Polymorphic for..of: Array, Set, String and custom iterator at one loop site.
    function fold(src) {
      let t = '';
      for (const x of src) t += x + ',';
      return t;
    }
    const customPlain = {
      [Symbol.iterator]() {
        let k = 0;
        return {
          next() {
            return k < 3 ? { value: 'c' + k++, done: false } : { done: true };
          },
        };
      },
    };
    let polyOut = '';
    for (let i = 0; i < 100; i++) {
      polyOut = fold([1, i]) + '|' + fold(new Set(['s', i % 3])) + '|' + fold('ab' + (i % 2)) + '|' + fold(customPlain);
    }
    function foldBreak(src) {
      let t = '';
      let n = 0;
      for (const x of src) {
        t += x + ',';
        if (++n === 1) break;
      }
      return t;
    }
    let breakOut = '';
    for (let i = 0; i < 100; i++) {
      breakOut = foldBreak([1, 2]) + '|' + foldBreak(new Set(['s', i % 3])) + '|' + foldBreak('ab' + (i % 2)) + '|' + foldBreak(customPlain);
    }

    // Array.prototype.shift on packed i32/f64/values, empty, single, holey and prototype getter.
    function shiftKinds(i) {
      const a = [i, i + 1, i + 2];
      const b = [i + 0.5, 2.5];
      const c = ['s', { v: i }, null];
      const d = [];
      const e = [i * 3];
      const h = [, i, i + 1];
      const sp = [i, i + 1, i + 2];
      delete sp[1];
      const r = [
        a.shift(), a.length,
        b.shift(), b.length,
        c.shift(), typeof c.shift(),
        d.shift(), d.length,
        e.shift(), e.length,
        h.shift(), h.length, h.join('+'),
        sp.shift(), sp.length, sp.join('+'),
      ];
      return r.join('|');
    }
    let shOut = '';
    for (let i = 0; i < 120; i++) shOut = shiftKinds(i);
    function shiftObj(i) {
      const o = { '0': 'v' + i, '1': 'w', length: 2, shift: Array.prototype.shift };
      const first = o.shift();
      return first + ':' + o.length + ':' + o[0] + ':' + (1 in o);
    }
    let shObj = '';
    for (let i = 0; i < 80; i++) shObj = shiftObj(i);
    function shiftCall(i) {
      const a = [i, 8, 9];
      return Array.prototype.shift.call(a) + ':' + a.length;
    }
    let shCall = '';
    for (let i = 0; i < 80; i++) shCall = shiftCall(i);
    let protoHits = 0;
    Object.defineProperty(Array.prototype, 0, {
      configurable: true,
      get() { protoHits++; return 'proto'; },
    });
    function shiftProto() {
      const p = [,];
      const first = p.shift();
      const q = [];
      return first + ':' + p.length + ':' + q.shift() + ':' + q.length;
    }
    let shProto = '';
    for (let i = 0; i < 60; i++) shProto = shiftProto();
    delete Array.prototype[0];
    shProto += ':' + protoHits;
    function shiftThrow(i) {
      const o = { length: 1, shift: Array.prototype.shift };
      Object.defineProperty(o, 0, { configurable: true, get() { throw 'boom' + i; } });
      try {
        return 'v' + o.shift();
      } catch (e) {
        return 'e' + e;
      }
    }
    let shThrow = '';
    for (let i = 0; i < 40; i++) shThrow = shiftThrow(i);

    // Map/Set.prototype.forEach: closures, thisArg, mutation, throws and TypeError.
    function eachMap(seed) {
      const m = new Map([['a', seed], ['b', seed + 1]]);
      const seen = [];
      m.forEach((v, k) => {
        seen.push(k + '=' + v);
        if (k === 'a') {
          m.delete('b');
          m.set('c', seed + 2);
        }
      }, null);
      return seen.join(',') + '|' + m.size;
    }
    function eachSet(seed) {
      const s = new Set([seed, seed + 10]);
      const seen = [];
      s.forEach(function (v) {
        seen.push(v + this.base);
        if (v === seed) {
          s.delete(seed + 10);
          s.add(seed + 20);
        }
      }, { base: 100 });
      return seen.join(',') + '|' + s.size;
    }
    function eachMapThis(seed) {
      const m = new Map([['x', seed], ['y', seed + 1]]);
      let out = '';
      m.forEach(function (v, k) { out += k + (v + this.add) + ','; }, { add: 5 });
      return out + m.size;
    }
    let feOut = '';
    for (let i = 0; i < 90; i++) feOut = eachMap(i) + '/' + eachSet(i) + '/' + eachMapThis(i);
    function forEachCatch(m) {
      let r = '';
      try {
        m.forEach((v, k) => {
          if (k === 'b') throw new TypeError('t' + k);
          r += k;
        });
      } catch (e) {
        r += '!' + e.name + e.message;
      }
      return r;
    }
    let feCatch = '';
    for (let i = 0; i < 50; i++) feCatch = forEachCatch(new Map([['a', i], ['b', i]]));
    function forEachBad(m, cb) {
      try {
        m.forEach(cb);
        return 'ok';
      } catch (e) {
        return e.name[0];
      }
    }
    let feBad = '';
    const feMap = new Map([[1, 'a']]);
    const feSet = new Set([1]);
    for (let i = 0; i < 60; i++) {
      feBad = forEachBad(feMap, i % 2 ? 42 : null) + forEachBad(feSet, i % 2 ? null : 7);
    }
    function forEachRecv(o) {
      try {
        o.forEach(() => {});
        return 'ok';
      } catch (e) {
        return e.name[0];
      }
    }
    function forEachCall(m) {
      let n = 0;
      Map.prototype.forEach.call(m, (v, k) => { n += v + k; });
      return n;
    }
    let feExt = '';
    const fakeMap = { forEach: Map.prototype.forEach };
    const fakeSet = { forEach: Set.prototype.forEach };
    for (let i = 0; i < 40; i++) {
      feExt = forEachRecv(fakeMap) + forEachRecv(fakeSet) + ':' + forEachCall(new Map([[1, i], [2, i + 1]]));
    }

    ciSum + ';' + ciClosed + ';' + cbSum + ';' + polyOut + ';' + breakOut + ';' + shOut + ';' +
      shObj + ';' + shCall + ';' + shProto + ';' + shThrow + ';' + feOut + ';' + feCatch + ';' +
      feBad + ';' + feExt`,
  wave86: `
    // Array.prototype.unshift(v): packed i32/f64/values, empty, single, holey, blocked and like.
    function unshiftKinds(i) {
      const a = [i, i + 1, i + 2];
      const ra = a.unshift(9);
      const b = [i + 0.5, 2.5];
      const rb = b.unshift(-1.5);
      const c = ['s', { v: i }, null];
      const rc = c.unshift({ w: i });
      const d = [];
      const rd = d.unshift(i * 2);
      const e = [i * 3];
      const re = e.unshift(i);
      const h = [, i, i + 1];
      const rh = h.unshift(7);
      const sp = [i, i + 1, i + 2];
      delete sp[1];
      const rsp = sp.unshift(8);
      return [
        ra, a.join(','), rb, b.join(','), rc, c.length, typeof c[0].w, c[2].v,
        rd, d.join(','), re, e.join(','), rh, h.length, h.join('+'),
        rsp, sp.length, sp.join('+'),
      ].join('|');
    }
    let unOut = '';
    for (let i = 0; i < 120; i++) unOut = unshiftKinds(i);
    function unshiftBlocked(i) {
      const f = Object.freeze([i, i + 1]);
      const s = Object.seal([i + 2, i + 3]);
      const n = [i + 4, i + 5];
      Object.preventExtensions(n);
      const f0 = Object.freeze([]);
      const s0 = Object.seal([]);
      const n0 = [];
      Object.preventExtensions(n0);
      const out = [];
      for (const arr of [f, s, n, f0, s0, n0]) {
        let r;
        try { r = arr.unshift(0); } catch (e2) { r = e2.name; }
        out.push(r + ':' + arr.length + ':' + arr.join(','));
      }
      return out.join('|');
    }
    let unBlocked = '';
    for (let i = 0; i < 30; i++) unBlocked = unshiftBlocked(i);
    function unshiftLike(i) {
      const o = { '0': 'a' + i, '1': 'b', length: 2, unshift: Array.prototype.unshift };
      const r = o.unshift('z');
      const a = [i, 8, 9];
      const rc = Array.prototype.unshift.call(a, i + 1);
      const w = Object.create(null);
      w[0] = 'q';
      w.length = 1;
      w.unshift = Array.prototype.unshift;
      const rw = w.unshift('p');
      return r + ':' + o.length + ':' + o[0] + ':' + o[1] + ':' + o[2] + ':' + (3 in o)
        + '|' + rc + ':' + a.join(',')
        + '|' + rw + ':' + w.length + ':' + w[0] + ':' + w[1];
    }
    let unLike = '';
    for (let i = 0; i < 40; i++) unLike = unshiftLike(i);
    function unshiftTwo(i) {
      const a = [i];
      const r = a.unshift(i + 1, i + 2);
      const e = [];
      const r2 = e.unshift('x', 'y');
      const b = [i + 0.5];
      const r3 = b.unshift(1.5, 2.5, 3.5);
      return r + ':' + a.join(',') + '|' + r2 + ':' + e.join('/')
        + '|' + r3 + ':' + b.join('/');
    }
    let unTwo = '';
    for (let i = 0; i < 40; i++) unTwo = unshiftTwo(i);
    let unProtoHits = 0;
    Object.defineProperty(Array.prototype, 0, {
      configurable: true,
      get() { unProtoHits++; return 'proto'; },
    });
    function unshiftProto(i) {
      const p = [, i, i + 1];
      let first;
      try { first = p.unshift('u'); } catch (e2) { first = e2.name; }
      const q = [];
      let second;
      try { second = q.unshift('v'); } catch (e2) { second = e2.name; }
      const r = [i, i + 1];
      let third;
      try { third = r.unshift('w'); } catch (e2) { third = e2.name; }
      return first + ':' + p.length + ':' + p[1] + ':' + p[2] + ':' + p[3]
        + '|' + second + ':' + q.length
        + '|' + third + ':' + r.length + ':' + r[0] + ':' + r[1] + ':' + r[2];
    }
    let unProto = '';
    for (let i = 0; i < 30; i++) unProto = unshiftProto(i);
    delete Array.prototype[0];
    unProto += ':' + unProtoHits;

    // Object.assign(dst, s1, s2): shaped, later wins, nullish, dict, getters, symbols, locked.
    function assignShaped(i) {
      const a = { a: i, b: 2 };
      const b = { b: i + 1, c: 3 };
      const dst = { keep: true };
      const r = Object.assign(dst, a, b);
      const two = Object.assign({}, { t: i });
      const d2 = Object.assign({}, { x: i }, null);
      const d3 = Object.assign({}, undefined, { y: i });
      const d4 = Object.assign({ z: 1 }, null, undefined);
      const d5 = Object.assign({}, a, b);
      return (r === dst) + ':' + dst.a + ':' + dst.b + ':' + dst.c + ':' + dst.keep
        + ':' + Object.keys(dst).join('+')
        + '|' + two.t + '|' + d2.x + ':' + Object.keys(d2).length
        + '|' + d3.y + '|' + Object.keys(d4).join('+')
        + '|' + d5.a + ':' + d5.b + ':' + d5.c + ':' + Object.keys(d5).join('+');
    }
    let asShaped = '';
    for (let i = 0; i < 60; i++) asShaped = assignShaped(i);
    function assignDict(i) {
      const big = {};
      for (let k = 0; k < 80; k++) big['k' + k] = k + i;
      const dst = {};
      Object.assign(dst, { z: 0 }, big);
      const dst2 = {};
      Object.assign(dst2, big);
      const dbig = {};
      for (let k = 0; k < 70; k++) dbig['d' + k] = k;
      Object.assign(dbig, { d1: i, extra: 1 });
      return dst.z + ':' + Object.keys(dst).length + ':' + dst.k0 + ':' + dst.k79
        + ':' + dst2.k40 + '|' + dbig.d1 + ':' + dbig.extra + ':' + Object.keys(dbig).length;
    }
    let asDict = '';
    for (let i = 0; i < 15; i++) asDict = assignDict(i);
    const asLog = [];
    function assignGetter(i) {
      const dst = { base: i };
      const s1 = { a: i };
      const s2 = {
        get b() { asLog.push('b' + i); return i + 2; },
        c: i + 3,
      };
      const r = Object.assign(dst, s1, s2);
      const d2 = { x: 0 };
      const s3 = { p: i + 4 };
      const s4 = { get q() { asLog.push('q' + i); throw 'stop' + i; } };
      let caught = 'none';
      try { Object.assign(d2, s3, s4); } catch (e2) { caught = e2; }
      const d3 = {};
      Object.assign(d3, s2, s1);
      const d4 = {};
      try { Object.assign(d4, s4, s1); } catch (e2) { caught += ':' + e2; }
      return (r === dst) + ':' + dst.a + ':' + dst.b + ':' + dst.c + ':' + dst.base
        + ':' + Object.keys(dst).join('+')
        + '|' + caught + ':' + d2.p + ':' + d2.x + ':' + Object.keys(d2).join('+')
        + '|' + d3.a + ':' + d3.b + ':' + d3.c + ':' + Object.keys(d3).join('+')
        + '|' + d4.a + ':' + d4.x + ':' + Object.keys(d4).join('+');
    }
    let asGetter = '';
    for (let i = 0; i < 30; i++) asGetter = assignGetter(i);
    asGetter += ':' + asLog.length + ':' + asLog.slice(0, 6).join(',')
      + ':' + asLog.slice(-2).join(',');
    function assignSym(i) {
      const k1 = Symbol('k1');
      const k2 = Symbol('k2');
      const dst = { s: i };
      const r = Object.assign(dst, { [k1]: i, a: 1 }, { [k1]: i + 1, [k2]: i + 2 });
      const syms = Object.getOwnPropertySymbols(dst);
      const only = Object.assign({}, { [k2]: i });
      return (r === dst) + ':' + dst.s + ':' + dst.a + ':' + dst[k1] + ':' + dst[k2]
        + ':' + syms.length + ':' + syms.includes(k1) + ':' + syms.includes(k2)
        + ':' + Object.keys(dst).join('+') + '|' + only[k2] + ':' + Object.keys(only).length;
    }
    let asSym = '';
    for (let i = 0; i < 30; i++) asSym = assignSym(i);
    function assignLocked(i) {
      const dst = { a: i };
      Object.defineProperty(dst, 'ro', {
        value: i + 1, writable: false, enumerable: true, configurable: true,
      });
      let err = 'none';
      try { Object.assign(dst, { b: i + 2 }, { ro: i + 3 }); } catch (e2) { err = e2.name; }
      const dst2 = {};
      Object.defineProperty(dst2, 'ro', {
        value: i + 1, writable: false, enumerable: true, configurable: true,
      });
      let err2 = 'none';
      try { Object.assign(dst2, { ro: i + 3, after: i }); } catch (e2) { err2 = e2.name; }
      return dst.a + ':' + dst.b + ':' + dst.ro + ':' + err
        + '|' + dst2.ro + ':' + dst2.after + ':' + err2 + ':' + Object.keys(dst2).join('+');
    }
    let asLocked = '';
    for (let i = 0; i < 30; i++) asLocked = assignLocked(i);

    // Object.defineProperty: default flags, updates, rejection, accessors, indexes and symbols.
    function dpBits(d) {
      return [d.writable ? 1 : 0, d.enumerable ? 1 : 0, d.configurable ? 1 : 0].join('');
    }
    function dpFlags(i) {
      const o = { a: i };
      Object.defineProperty(o, 'def', { value: i + 1 });
      Object.defineProperty(o, 'all', {
        value: i + 2, writable: true, enumerable: true, configurable: true,
      });
      Object.defineProperty(o, 'ro', {
        value: i + 3, writable: false, enumerable: true, configurable: false,
      });
      const d1 = Object.getOwnPropertyDescriptor(o, 'def');
      const d2 = Object.getOwnPropertyDescriptor(o, 'all');
      const d3 = Object.getOwnPropertyDescriptor(o, 'ro');
      return o.a + ':' + o.def + ':' + dpBits(d1) + '|' + o.all + ':' + dpBits(d2)
        + '|' + o.ro + ':' + dpBits(d3) + '|' + Object.keys(o).join('+')
        + ':' + ('def' in o) + ':' + ('ro' in o) + ':' + (d3.writable === undefined ? 0 : 1);
    }
    let dpPlain = '';
    for (let i = 0; i < 60; i++) dpPlain = dpFlags(i);
    function dpUpdate(i) {
      const o = { x: i };
      Object.defineProperty(o, 'x', { value: i + 10 });
      const d1 = Object.getOwnPropertyDescriptor(o, 'x');
      const c = { y: i };
      Object.defineProperty(c, 'y', { value: i + 1, enumerable: false });
      Object.defineProperty(c, 'y', {
        value: i + 2, enumerable: true, configurable: false, writable: false,
      });
      let lock = 'none';
      try { Object.defineProperty(c, 'y', { value: i + 3 }); } catch (e2) { lock = e2.name; }
      let wiggle = 'none';
      try { Object.defineProperty(c, 'y', { value: i + 3, configurable: true }); } catch (e2) {
        wiggle = e2.name;
      }
      let widen = 'none';
      try { Object.defineProperty(c, 'y', { value: i + 3, writable: true }); } catch (e2) {
        widen = e2.name;
      }
      const dc = Object.getOwnPropertyDescriptor(c, 'y');
      return o.x + ':' + dpBits(d1) + '|' + c.y + ':' + Object.keys(c).join('+')
        + ':' + dpBits(dc) + ':' + lock + ':' + wiggle + ':' + widen;
    }
    let dpUpd = '';
    for (let i = 0; i < 40; i++) dpUpd = dpUpdate(i);
    function dpAccessor(i) {
      const o = { backing: i };
      Object.defineProperty(o, 'v', {
        get() { return this.backing * 2; },
        set(x) { this.backing = x + 1; },
        enumerable: true,
        configurable: true,
      });
      const before = o.v;
      o.v = i + 5;
      const after = o.v;
      const d = Object.getOwnPropertyDescriptor(o, 'v');
      Object.defineProperty(o, 'g', { get() { return this.backing + 100; } });
      const g = o.g;
      const dg = Object.getOwnPropertyDescriptor(o, 'g');
      let ro = 'none';
      try { Object.defineProperty(o, 'g', { get() { return 0; } }); } catch (e2) { ro = e2.name; }
      const plain = { p: i };
      Object.defineProperty(plain, 'acc', { get() { return 'acc'; }, configurable: true });
      const pv = plain.acc;
      const da = Object.getOwnPropertyDescriptor(plain, 'acc');
      return before + ':' + after + ':' + (typeof d.get) + ':' + (typeof d.set) + ':' + dpBits(d)
        + '|' + g + ':' + (typeof dg.get) + ':' + (typeof dg.set) + ':' + dpBits(dg) + ':' + ro
        + '|' + pv + ':' + dpBits(da) + ':' + (typeof da.get) + ':' + plain.p
        + ':' + Object.keys(plain).join('+') + ':' + Object.keys(o).join('+');
    }
    let dpAcc = '';
    for (let i = 0; i < 30; i++) dpAcc = dpAccessor(i);
    function dpKeys(i) {
      const a = [i, i + 1, i + 2];
      Object.defineProperty(a, 1, {
        value: i + 9, writable: true, enumerable: true, configurable: true,
      });
      Object.defineProperty(a, 5, {
        value: i + 7, writable: true, enumerable: true, configurable: true,
      });
      const d5 = Object.getOwnPropertyDescriptor(a, '5');
      const sym = Symbol('dp');
      const o = { a: i };
      Object.defineProperty(o, sym, {
        value: i + 3, writable: true, enumerable: true, configurable: true,
      });
      Object.defineProperty(o, 'n' + (i % 3), { value: i, enumerable: true });
      const syms = Object.getOwnPropertySymbols(o);
      const ne = Object.preventExtensions({ e: i });
      let addNe = 'none';
      try { Object.defineProperty(ne, 'x', { value: 1 }); } catch (e2) { addNe = e2.name; }
      let updNe = 'none';
      try { Object.defineProperty(ne, 'e', { value: i + 1 }); } catch (e2) { updNe = e2.name; }
      const bad = [];
      const attempts = [
        () => Object.defineProperty(1, 'x', { value: 1 }),
        () => Object.defineProperty(null, 'x', { value: 1 }),
        () => Object.defineProperty(undefined, 'x', { value: 1 }),
        () => Object.defineProperty('s', 'x', { value: 1 }),
        () => Object.defineProperty({}, 'x', 1),
        () => Object.defineProperty({}, 'x', null),
        () => Object.defineProperty({}, 'x', undefined),
        () => Object.defineProperty({}, 'x', 'str'),
      ];
      for (const t of attempts) {
        try { t(); bad.push('ok'); } catch (e2) { bad.push(e2.name); }
      }
      return a.length + ':' + a.join(',') + ':' + (1 in a) + ':' + (3 in a) + ':' + (4 in a)
        + ':' + d5.value + ':' + (d5.enumerable ? 1 : 0)
        + '|' + o[sym] + ':' + syms.length + ':' + (syms[0] === sym) + ':' + Object.keys(o).join('+')
        + '|' + addNe + ':' + updNe + ':' + ne.e + '|' + bad.join(',');
    }
    let dpKeysOut = '';
    for (let i = 0; i < 40; i++) dpKeysOut = dpKeys(i);

    unOut + ';' + unBlocked + ';' + unLike + ';' + unTwo + ';' + unProto
      + ';' + asShaped + ';' + asDict + ';' + asGetter + ';' + asSym + ';' + asLocked
      + ';' + dpPlain + ';' + dpUpd + ';' + dpAcc + ';' + dpKeysOut`,
  wave87: `
    // Multi-arg Math.min/max, two-arg Array.prototype.push and JSON.parse intrinsics.
    function mm3(a, b, c) { return [Math.min(a, b, c), Math.max(a, b, c)].join('/'); }
    function mm4(a, b, c, d) { return [Math.min(a, b, c, d), Math.max(a, b, c, d)].join('/'); }
    function mm5(a, b, c, d, e) { return [Math.min(a, b, c, d, e), Math.max(a, b, c, d, e)].join('/'); }
    function mm6(a, b, c, d, e, f) { return [Math.min(a, b, c, d, e, f), Math.max(a, b, c, d, e, f)].join('/'); }
    let mmInt = '', mmFloat = '', mmMix = '';
    for (let i = 0; i < 100; i++) {
      mmInt = mm3(i % 7, (i * 3) % 11, (i + 5) % 13) + ';'
        + mm4(i % 9, (i + 2) % 7, (i + 4) % 5, -i % 6) + ';'
        + mm5(i, i + 1, i - 2, i * 2, -i) + ';'
        + mm6(i % 3, i % 5, i % 7, i % 11, i % 13, i % 17);
      mmFloat = mm3(i + 0.5, i + 1.5, i - 0.5) + ';'
        + mm4(i + 2.5, i + 0.5, i + 1.5, i - 0.5) + ';'
        + mm5(i + 1.5, i - 0.5, i, i + 2.5, i + 0.5) + ';'
        + mm6(i + 0.5, i + 1.5, i + 2.5, i + 3.5, i + 4.5, i - 0.5);
      mmMix = mm3(i, i + 0.5, i - 1) + ';'
        + mm4(i + 0.5, i, i + 2, i + 1.5) + ';'
        + mm5(i, i + 0.5, i + 1, i + 1.5, i + 2) + ';'
        + mm6(i + 0.5, i, i + 1.5, i + 1, i + 2.5, i + 2);
    }
    function mmNan(i) {
      const n = NaN;
      const a = i + 0.5, b = i - 1.5, c = i + 2.5, d = i - 2, e = i + 3;
      let bad = 0;
      bad += !Object.is(Math.min(n, a, b), n) + !Object.is(Math.max(n, a, b), n);
      bad += !Object.is(Math.min(a, n, b), n) + !Object.is(Math.max(a, n, b), n);
      bad += !Object.is(Math.min(a, b, n), n) + !Object.is(Math.max(a, b, n), n);
      bad += !Object.is(Math.min(n, a, b, c), n) + !Object.is(Math.max(n, a, b, c), n);
      bad += !Object.is(Math.min(a, n, b, c), n) + !Object.is(Math.max(a, n, b, c), n);
      bad += !Object.is(Math.min(a, b, n, c), n) + !Object.is(Math.max(a, b, n, c), n);
      bad += !Object.is(Math.min(a, b, c, n), n) + !Object.is(Math.max(a, b, c, n), n);
      bad += !Object.is(Math.min(n, a, b, c, d), n) + !Object.is(Math.max(n, a, b, c, d), n);
      bad += !Object.is(Math.min(a, n, b, c, d), n) + !Object.is(Math.max(a, n, b, c, d), n);
      bad += !Object.is(Math.min(a, b, n, c, d), n) + !Object.is(Math.max(a, b, n, c, d), n);
      bad += !Object.is(Math.min(a, b, c, n, d), n) + !Object.is(Math.max(a, b, c, n, d), n);
      bad += !Object.is(Math.min(a, b, c, d, n), n) + !Object.is(Math.max(a, b, c, d, n), n);
      bad += !Object.is(Math.min(n, a, b, c, d, e), n) + !Object.is(Math.max(n, a, b, c, d, e), n);
      bad += !Object.is(Math.min(a, n, b, c, d, e), n) + !Object.is(Math.max(a, n, b, c, d, e), n);
      bad += !Object.is(Math.min(a, b, n, c, d, e), n) + !Object.is(Math.max(a, b, n, c, d, e), n);
      bad += !Object.is(Math.min(a, b, c, n, d, e), n) + !Object.is(Math.max(a, b, c, n, d, e), n);
      bad += !Object.is(Math.min(a, b, c, d, n, e), n) + !Object.is(Math.max(a, b, c, d, n, e), n);
      bad += !Object.is(Math.min(a, b, c, d, e, n), n) + !Object.is(Math.max(a, b, c, d, e, n), n);
      return bad + ':' + a + ':' + Math.min(a, b, c);
    }
    let mmNanOut = '';
    for (let i = 0; i < 80; i++) mmNanOut = mmNan(i);
    function mmConst(i) {
      const k = i % 5;
      const r = [
        Math.min(1, 2, 3, 4), Math.max(1, 2, 3, 4),
        Math.min(5, 4, 3), Math.max(5, 4, 3),
        Math.min(10, 20, 30, 40, 50), Math.max(10, 20, 30, 40, 50),
        Math.min(7, 8, 9, 10, 11, 12), Math.max(7, 8, 9, 10, 11, 12),
        Math.min(k, 1, 2, 3, 4, 5), Math.max(k, 1, 2, 3, 4, 5),
      ];
      return r.join(',');
    }
    let mmConstOut = '';
    for (let i = 0; i < 60; i++) mmConstOut = mmConst(i);
    function mmZero(i) {
      const z = i * 0, nz = -z;
      const r = [
        Object.is(Math.min(-0, 0, 1), -0),
        Object.is(Math.max(-0, 0, -1), 0),
        Object.is(Math.min(1, -0, 0), -0),
        Object.is(Math.max(-1, -0, 0), 0),
        Object.is(Math.min(-0, 0, 1, 2, 3), -0),
        Object.is(Math.max(-0, 0, -1, -2, -3), 0),
        Object.is(Math.min(0, -0, 0), -0),
        Object.is(Math.max(-0, -1, -2), -0),
        Object.is(Math.min(-0, 0), -0),
        Object.is(Math.max(-0, 0), 0),
        Object.is(Math.max(-1, nz, z, -2), 0),
      ];
      return r.map(x => x ? 1 : 0).join('');
    }
    let mmZeroOut = '';
    for (let i = 0; i < 60; i++) mmZeroOut = mmZero(i);
    function mmPoly(a, b, c, d) { return Math.min(a, b, c, d) + ':' + Math.max(a, b, c, d); }
    let mmPolyOut = '';
    for (let i = 0; i < 100; i++) mmPolyOut = mmPoly(i, i + 1, i - 1, i + 2);
    const mmLog = [];
    const mmObj = (k, v) => ({ valueOf() { mmLog.push(k); return v; } });
    const mmObjOut = mmPoly(mmObj('a', 5), mmObj('b', 1), mmObj('c', 9), mmObj('d', 3))
      + '|' + Math.min(mmObj('e', 4), mmObj('f', 2), mmObj('g', 6))
      + '|' + Math.max(mmObj('h', 7), mmObj('i', 3), mmObj('j', 8), mmObj('k', 2), mmObj('l', 5))
      + '|' + mmLog.join('');
    const mmThrowLog = [];
    const mmThrow = { valueOf() { mmThrowLog.push('x'); throw 'mmstop'; } };
    const mmLate = { valueOf() { mmThrowLog.push('late'); return 1; } };
    let mmThrown = 'none';
    try { Math.min(1, mmThrow, mmLate, 4); } catch (e) { mmThrown = String(e); }
    const mmThrowOut = mmThrown + ':' + mmThrowLog.join('');
    const mmThrowLog2 = [];
    const mmThrow2 = { valueOf() { mmThrowLog2.push('y'); throw 'polystop'; } };
    const mmLate2 = { valueOf() { mmThrowLog2.push('late'); return 1; } };
    let mmThrown2 = 'none';
    try { mmPoly(1, mmThrow2, mmLate2, 4); } catch (e) { mmThrown2 = String(e); }

    // Array.prototype.push(a, b): dense kinds, widening, locked arrays, array-like and call.
    function push2Kinds(i) {
      const a = [i, i + 1];
      const ra = a.push(i + 2, i + 3);
      const b = [i + 0.5];
      const rb = b.push(i + 1.5, -0.5);
      const c = ['s', { v: i }, null];
      const rc = c.push({ w: i }, i);
      const d = [];
      const rd = d.push(i, i + 1);
      const e = [i];
      const re = e.push(1.5, 2);
      const f = [i];
      const rf = f.push(2, 1.5);
      const g = [i];
      const rg = g.push('x', i);
      const h = [i];
      const rh = h.push(i, 'y');
      const k = [i];
      const rk = k.push(-0, i);
      const sp = [i, , i + 1];
      const rsp = sp.push('h', i + 4);
      return [
        ra, a.join(',') + ':' + a.length,
        rb, b.join(',') + ':' + b.length,
        rc, c.length + ':' + typeof c[3].w + ':' + c[4],
        rd, d.join('+') + ':' + d.length,
        re, e.join('+'), rf, f.join('+'), rg, g.join('+'), rh, h.join('+'), rk, k.join('+'),
        rsp, sp.length + ':' + sp.join('+'),
      ].join('|');
    }
    let pushKindsOut = '';
    for (let i = 0; i < 100; i++) pushKindsOut = push2Kinds(i);
    function push2Locked(i) {
      const f = Object.freeze([i, i + 1]);
      const n = [i + 2, i + 3];
      Object.preventExtensions(n);
      const s = Object.seal([i + 4]);
      const f0 = Object.freeze([]);
      const out = [];
      for (const arr of [f, n, s, f0]) {
        let r;
        try { r = arr.push(i, i + 1); } catch (e) { r = e.name; }
        out.push(r + ':' + arr.length + ':' + arr.join(','));
      }
      return out.join('|');
    }
    let pushLockedOut = '';
    for (let i = 0; i < 30; i++) pushLockedOut = push2Locked(i);
    function push2Like(i) {
      const o = { length: 2, '0': 'a' + (i % 5), '1': 'b', push: Array.prototype.push };
      const r = o.push(i, i + 1);
      const c = [i];
      const rc = Array.prototype.push.call(c, i + 1, i + 2);
      const c2 = [];
      const rc2 = Array.prototype.push.call(c2, i + 3, i + 4);
      const o2 = { length: 0 };
      const ro2 = Array.prototype.push.call(o2, i + 5, i + 6);
      return r + ':' + o.length + ':' + o[2] + ':' + o[3]
        + '|' + rc + ':' + c.length + ':' + c[1] + ':' + c[2]
        + '|' + rc2 + ':' + c2.length + ':' + c2[0] + ':' + c2[1]
        + '|' + ro2 + ':' + o2.length + ':' + o2[0] + ':' + o2[1];
    }
    let pushLikeOut = '';
    for (let i = 0; i < 60; i++) pushLikeOut = push2Like(i);
    function push2Arity(i) {
      const a = [i];
      const ra = a.push(i + 1, i + 2, i + 3);
      const z = [];
      const rz = z.push();
      const one = [];
      const r1 = one.push(i);
      const five = [i];
      const rf = five.push(1, 2, 3, 4, 5);
      return ra + ':' + a.join(',') + '|' + rz + ':' + z.length
        + '|' + r1 + ':' + one[0] + '|' + rf + ':' + five.length + ':' + five[4];
    }
    let pushArityOut = '';
    for (let i = 0; i < 40; i++) pushArityOut = push2Arity(i);

    // JSON.parse: kinds, errors under try, non-string inputs, revivers and detached call.
    function jsonKinds(i) {
      const o = JSON.parse('{"a":' + i + ',"b":[1,2,3],"c":"hi","d":true,"e":null,"f":1.5}');
      const a = JSON.parse('[1,"x",false,null,{"k":' + i + '}]');
      const s = JSON.parse('"str' + i + '"');
      const n = JSON.parse(String(i) + '.5');
      const b = JSON.parse('true');
      const z = JSON.parse('null');
      return o.a + ':' + o.b.join('+') + ':' + o.c + ':' + o.d + ':' + o.e + ':' + o.f
        + '|' + a.length + ':' + a[1] + ':' + a[3] + ':' + a[4].k
        + '|' + s + '|' + n + '|' + b + '|' + z;
    }
    let jsonKindsOut = '';
    for (let i = 0; i < 100; i++) jsonKindsOut = jsonKinds(i);
    function jsonTry(s) {
      try {
        const v = JSON.parse(s);
        const shape = Array.isArray(v) ? 'a' + v.length
          : (v === null ? 'null' : (typeof v === 'object' ? 'o:' + v.v : typeof v + ':' + v));
        return 'ok:' + shape;
      } catch (e) {
        return 'err:' + e.name + ':' + (e.name === 'SyntaxError');
      }
    }
    let jsonTryOut = '';
    for (let i = 0; i < 100; i++) {
      if (i % 3 === 0) jsonTryOut = jsonTry('{"v":' + i + '}');
      else if (i % 3 === 1) jsonTryOut = jsonTry('[1,' + i + ']');
      else jsonTryOut = jsonTry('{bad' + i);
    }
    const jsonTryExtra = [jsonTry('{"v":7}'), jsonTry('[1,2,3]'), jsonTry('nope'),
      jsonTry('{"a":'), jsonTry(''), jsonTry('"s"'), jsonTry('12.5'), jsonTry('false')].join('|');
    function jsonFail(s) { return JSON.parse(s); }
    function jsonWrap(s) {
      try { const o = jsonFail(s); return 'v:' + o.n; } catch (e) { return 'c:' + e.name; }
    }
    let jsonWrapOut = '';
    for (let i = 0; i < 80; i++) {
      jsonWrapOut = jsonWrap(i % 2 ? '{"n":' + i + '}' : '{"n":' + i + ',}');
    }
    function jsonInputs(i) {
      const log = [];
      const obj = { toString() { log.push('t' + (i % 5)); return '{"k":' + i + '}'; } };
      const n123 = JSON.parse(123 + (i % 3));
      const bt = JSON.parse(true);
      const nl = JSON.parse(null);
      const unrepr = JSON.parse({ toString() { log.push('u'); return '[' + i + ']'; } });
      const fromObj = JSON.parse(obj);
      let undef = 'ok';
      try { JSON.parse(undefined); } catch (e) { undef = e.name; }
      let sym = 'ok';
      try { JSON.parse(Symbol('s')); } catch (e) { sym = e.name; }
      let big = 'ok';
      try { big = JSON.parse(1n); } catch (e) { big = e.name; }
      let throwOut = 'ok';
      const bad = { toString() { log.push('x'); throw new Error('bad' + i); } };
      try { JSON.parse(bad); } catch (e) { throwOut = e.message; }
      return n123 + ':' + bt + ':' + nl + ':' + unrepr[0] + ':' + fromObj.k
        + ':' + undef + ':' + sym + ':' + big + ':' + throwOut + ':' + log.join('');
    }
    let jsonInputsOut = '';
    for (let i = 0; i < 80; i++) jsonInputsOut = jsonInputs(i);
    function jsonReviver(k, v) {
      if (typeof v === 'number') return v * 2;
      return v;
    }
    function jsonRevive(i) {
      const o = JSON.parse('{"a":' + i + ',"b":[2,3],"c":"s"}', jsonReviver);
      const a = JSON.parse('{"drop":1,"keep":' + i + '}', function (k, v) {
        return k === 'drop' ? undefined : v;
      });
      const withThis = JSON.parse('{"x":' + i + '}', function (k, v) {
        return k === 'x' ? this.x : v;
      });
      let rvThrow = 'none';
      try {
        JSON.parse('{"q":1}', function () { throw 'rv' + i; });
      } catch (e) { rvThrow = String(e); }
      return o.a + ':' + o.b.join(',') + ':' + o.c
        + '|' + ('drop' in a) + ':' + a.keep
        + '|' + withThis.x + '|' + rvThrow;
    }
    let jsonReviveOut = '';
    for (let i = 0; i < 60; i++) jsonReviveOut = jsonRevive(i);
    var jsonParseFn = JSON.parse;
    function jsonDetached(i) {
      const a = jsonParseFn('{"d":' + i + '}');
      const b = JSON['parse']('[1,' + i + ']');
      return a.d + ':' + b[1] + ':' + b.length;
    }
    let jsonDetachedOut = '';
    for (let i = 0; i < 60; i++) jsonDetachedOut = jsonDetached(i);

    mmInt + ';' + mmFloat + ';' + mmMix + ';' + mmNanOut + ';' + mmConstOut
      + ';' + mmZeroOut + ';' + mmPolyOut
      + ';' + mmObjOut + ';' + mmThrowOut + ';' + mmThrown2 + ':' + mmThrowLog2.join('')
      + ';' + pushKindsOut + ';' + pushLockedOut + ';' + pushLikeOut + ';' + pushArityOut
      + ';' + jsonKindsOut + ';' + jsonTryOut + ':' + jsonTryExtra + ';' + jsonWrapOut
      + ';' + jsonInputsOut + ';' + jsonReviveOut + ';' + jsonDetachedOut`,
  wave88: `
    // Map/Set set/delete/has/add: chainable return, SameValueZero keys, missing args, rejections.
    function mapOps(i) {
      const m = new Map();
      const r1 = m.set('a', i);
      const r2 = m.set(i, 'n' + i);
      const o1 = { k: i };
      const o2 = { k: i };
      const r3 = m.set(o1, 'one');
      const r4 = m.set(o2, 'two');
      m.set(-0, 'zero');
      m.set(NaN, 'nan');
      const chain = (r1 === m) + ':' + (r2 === m) + ':' + (r3 === m) + ':' + (r4 === m);
      const before = [m.size, m.get(0), m.get(-0), m.get(NaN), m.get('a'), m.get(i),
        m.get(o1), m.get(o2)].join(',');
      const del = [m.delete('a'), m.delete('a'), m.delete(-0), m.delete(NaN),
        m.delete(o1), m.delete('missing'), m.delete(o2)].join('');
      const after = [m.size, m.has('a'), m.has(0), m.has(NaN), m.has(o1), m.has(i)].join(',');
      return chain + '|' + before + '|' + del + '|' + after;
    }
    let mapOut = '';
    for (let i = 0; i < 100; i++) mapOut = mapOps(i);
    function mapMissing() {
      const m = new Map();
      m.set();
      const h1 = m.has(undefined);
      const v1 = m.get(undefined);
      m.set('k');
      const h2 = m.has('k') + ':' + (m.get('k') === undefined);
      m.set('k', 5);
      const d1 = m.delete();
      const d2 = m.delete('k');
      const d3 = m.delete('k');
      m.set();
      const d4 = m.delete(undefined);
      return [h1, v1 === undefined, h2, d1, d2, d3, d4, m.size].join(',');
    }
    let mapMissingOut = '';
    for (let i = 0; i < 80; i++) mapMissingOut = mapMissing();
    function mapStrings(i) {
      const m = new Map();
      for (const k of ['x', 'y' + (i % 3), '', '0']) m.set(k, k + ':' + i);
      const del = m.delete(i % 4 === 0 ? 'x' : 'y' + (i % 3));
      m.set('0', m.get('0') + '!');
      return [m.size, m.has('x'), m.get('y' + (i % 3)), m.get(''), m.get('0'), del].join(':');
    }
    let mapStrOut = '';
    for (let i = 0; i < 80; i++) mapStrOut = mapStrings(i);
    function setOps(i) {
      const s = new Set();
      const r1 = s.add(i);
      const r2 = s.add('s' + i);
      const o1 = { k: i };
      const o2 = { k: i };
      const r3 = s.add(o1);
      const r4 = s.add(o2);
      s.add(-0);
      const r5 = s.add(NaN);
      const r6 = s.add(NaN);
      const chain = (r1 === s) + ':' + (r2 === s) + ':' + (r3 === s) + ':' + (r4 === s)
        + ':' + (r5 === s) + ':' + (r6 === s);
      const has = [s.size, s.has(i), s.has(0), s.has(-0), s.has(NaN), s.has(o1), s.has(o2),
        s.has('no')].join(',');
      const del = [s.delete(i), s.delete(i), s.delete(o1), s.delete(NaN), s.delete('no')].join('');
      return chain + '|' + has + '|' + del + '|' + s.size + ':' + s.has(0) + ':' + s.has(NaN);
    }
    let setOut = '';
    for (let i = 0; i < 100; i++) setOut = setOps(i);
    function setMissing(i) {
      const s = new Set();
      s.add();
      const h1 = s.has();
      const d1 = s.delete();
      const d2 = s.delete();
      s.add('a' + i);
      s.add();
      const h2 = s.has(undefined);
      const d3 = s.delete('a' + i);
      return [h1, d1, d2, s.size, h2, d3, s.delete()].join(',');
    }
    let setMissingOut = '';
    for (let i = 0; i < 80; i++) setMissingOut = setMissing(i);
    function collBadRecv(v, i) {
      const out = [];
      let r = 'ok';
      try { Map.prototype.set.call(v, i, 1); } catch (e) { r = e.name; }
      out.push(r);
      r = 'ok';
      try { Map.prototype.delete.call(v, i); } catch (e) { r = e.name; }
      out.push(r);
      r = 'ok';
      try { Set.prototype.has.call(v, i); } catch (e) { r = e.name; }
      out.push(r);
      r = 'ok';
      try { Set.prototype.add.call(v, i); } catch (e) { r = e.name; }
      out.push(r);
      r = 'ok';
      try { Set.prototype.delete.call(v, i); } catch (e) { r = e.name; }
      out.push(r);
      return out.join(',');
    }
    let collBadOut = '', collOk = 0, collErr = 0;
    for (let i = 0; i < 120; i++) {
      const v = i % 4 === 0 ? new Map() : i % 4 === 1 ? new Set() : i % 4 === 2 ? {} : i;
      const r = collBadRecv(v, i);
      collOk += r.split('ok').length - 1;
      collErr += r.split('TypeError').length - 1;
      collBadOut = r;
    }
    function collBadKeep(i) {
      const m = new Map([[1, 'm'], [2, 's']]);
      const s = new Set([3, 4]);
      let r1 = 'ok', r2 = 'ok', r3 = 'ok', r4 = 'ok';
      try { Map.prototype.set.call(s, i, 'x'); } catch (e) { r1 = e.name; }
      try { Map.prototype.delete.call(s, 3); } catch (e) { r2 = e.name; }
      try { Set.prototype.add.call(m, i); } catch (e) { r3 = e.name; }
      try { Set.prototype.delete.call(m, 1); } catch (e) { r4 = e.name; }
      return [r1, r2, r3, r4, m.size, s.size, m.get(1), s.has(3)].join(',');
    }
    let collKeepOut = '';
    for (let i = 0; i < 80; i++) collKeepOut = collBadKeep(i);
    function mapCallBad(v, i) {
      try { Map.prototype.set.call(v, i, 1); return 'ok'; } catch (e) { return e.name; }
    }
    function mapDelBad(v, i) {
      try { Map.prototype.delete.call(v, i); return 'ok'; } catch (e) { return e.name; }
    }
    function setCallBad(v, i) {
      try { Set.prototype.add.call(v, i); return 'ok'; } catch (e) { return e.name; }
    }
    function setDelBad(v, i) {
      try { Set.prototype.delete.call(v, i); return 'ok'; } catch (e) { return e.name; }
    }
    function setHasBad(v, i) {
      try { Set.prototype.has.call(v, i); return 'ok'; } catch (e) { return e.name; }
    }
    let badMixOut = '', mixOk = 0, mixErr = 0;
    for (let i = 0; i < 80; i++) {
      const m = new Map();
      const s = new Set();
      const o = { a: i };
      const r = mapCallBad(i % 2 ? m : o, i) + ':' + mapCallBad(i % 2 ? s : i, i)
        + '|' + mapDelBad(i % 2 ? s : m, i) + '|' + setCallBad(i % 2 ? m : s, i)
        + '|' + setDelBad(i % 2 ? m : s, i) + '|' + setHasBad(i % 2 ? m : o, i)
        + ':' + m.size + ':' + s.size;
      mixOk += r.split('ok').length - 1;
      mixErr += r.split('TypeError').length - 1;
      badMixOut = r;
    }

    // Number.prototype.valueOf and Date.prototype.getTime/valueOf: tags, rejects and setTime.
    function numVal(v) { return v.valueOf(); }
    function numCall(v) { return Number.prototype.valueOf.call(v); }
    function numCallBad(v) {
      try { return 'v:' + Number.prototype.valueOf.call(v); } catch (e) { return 'e:' + e.name; }
    }
    let numOut = '';
    for (let i = 0; i < 100; i++) {
      const f = i + 0.5;
      numOut = numVal(i) + ':' + numVal(f) + ':' + numCall(i) + ':' + numCall(f);
    }
    let numZero = 0, numNan = 0, numSum = 0, numSpecial = '';
    const specials = [-0, NaN, 255, 1.5, 0];
    for (let i = 0; i < 100; i++) {
      const x = specials[i % specials.length];
      const got = numVal(x);
      if (Object.is(got, -0)) numZero++;
      if (Object.is(got, NaN)) numNan++;
      if (got > 0) numSum += got;
      numSpecial = got + ':' + Object.is(got, x) + ':' + numCall(x);
    }
    let boxSum = 0;
    for (let i = 0; i < 80; i++) {
      const b = new Number(i);
      boxSum += b.valueOf() + Number.prototype.valueOf.call(b);
    }
    const boxedNum = new Number(5);
    const numMisc = (boxedNum.valueOf() === 5) + ':' + (Number.prototype.valueOf.call(boxedNum) === 5)
      + ':' + (Number.prototype.valueOf.call(7) === 7);
    let numRejectOut = '';
    for (let i = 0; i < 70; i++) {
      const vals = ['123', true, null, undefined, {}, new Number(i), Symbol('n'), 1n, i, i + 0.5];
      numRejectOut += numCallBad(vals[i % vals.length])[0];
    }
    const baseTime = 1700000000000;
    function dateGet(d) { return d.getTime(); }
    function dateVal(d) { return d.valueOf(); }
    function dateTick(d, step) {
      const a = d.getTime();
      const b = d.valueOf();
      d.setTime(a + step);
      const c = d.getTime();
      d.setTime(a);
      return a + ':' + b + ':' + c;
    }
    let dateOut = '';
    for (let i = 0; i < 100; i++) {
      const d = new Date(baseTime + i * 1000);
      dateOut = dateGet(d) + ':' + dateVal(d) + ':' + dateTick(d, i + 1) + ':' + d.getTime();
    }
    const validDate = new Date(Date.UTC(2024, 1, 28, 10, 20, 30, 40));
    const invalidDate = new Date(NaN);
    const dateMisc = dateGet(validDate) + ':' + dateVal(validDate)
      + ':' + validDate.getTime(1, 2) + ':' + validDate.valueOf(3)
      + ':' + Object.is(invalidDate.getTime(), NaN) + ':' + Object.is(invalidDate.valueOf(), NaN)
      + ':' + (new Date(0).getTime() === 0);
    function dateBad(o) {
      let a = 'ok', b = 'ok';
      try { a = 'v:' + Date.prototype.getTime.call(o); } catch (e) { a = 'e:' + e.name; }
      try { b = 'v:' + Date.prototype.valueOf.call(o); } catch (e) { b = 'e:' + e.name; }
      return a + ':' + b;
    }
    function dateBadObj(o) {
      let a = 'ok', b = 'ok';
      try { a = 'v:' + Date.prototype.getTime.call(o); } catch (e) { a = 'e:' + e.name; }
      try { b = 'v:' + Date.prototype.valueOf.call(o); } catch (e) { b = 'e:' + e.name; }
      return a + ':' + b;
    }
    let dateBadOut = '', dateOk = 0, dateErr = 0;
    for (let i = 0; i < 120; i++) {
      const o = i % 6 === 0 ? new Date(i) : i % 6 === 1 ? {} : i;
      const r = dateBad(o) + '|' + dateBadObj(o);
      if (r.includes('TypeError')) dateErr++;
      else dateOk++;
      dateBadOut = r;
    }

    // Array.prototype.push with 3..8 items: kinds, widening, holes, array-like, locked, virtuals.
    function pushMany(i) {
      const a = [i];
      const ra = a.push(i + 1, i + 2, i + 3);
      const b = [i + 0.5];
      const rb = b.push(-0.5, i + 1.5, 2.5, 3.5);
      const c = ['s'];
      const rc = c.push({ w: i }, 't', i, null, undefined);
      const d = [];
      const rd = d.push(i, i + 1, i + 2);
      const e = [i];
      const re = e.push(1.5, i, 2, 2.5, 3, 3.5);
      const f = [i + 0.5];
      const rf = f.push('x', { y: i }, null);
      const h = [i, , i + 1];
      const rh = h.push('h', i + 2, i + 3);
      const one = [i];
      const r1 = one.push(1, 2, 3, 4, 5, 6, 7);
      const g = [i];
      const r9 = g.push(1, 2, 3, 4, 5, 6, 7, 8, i);
      return [ra, a.join(',') + ':' + a.length,
        rb, b.join(',') + ':' + b.length,
        rc, c.length + ':' + typeof c[1].w + ':' + c[2] + ':' + c[3] + ':' + (c[4] === null)
          + ':' + (c[5] === undefined),
        rd, d.join('+'),
        re, e.join('+'),
        rf, f.length + ':' + f[1] + ':' + f[2].y + ':' + f[3],
        rh, h.length + ':' + h.join('+'),
        r1, one.length + ':' + one[4],
        r9, g.length + ':' + g[8] + ':' + g[9]].join('|');
    }
    let pushManyOut = '';
    for (let i = 0; i < 120; i++) pushManyOut = pushMany(i);
    function pushManyLit(i) {
      const a = [];
      const ra = a.push(1, [2, i], 3, [4, 5, i]);
      const b = [i, i + 1, i + 2];
      const rb = b.push(i + 3, i + 4, i + 5);
      const c = [[i], { v: [i + 1] }];
      const rc = c.push(i, [i + 2]);
      return [ra, a.length, a[0], typeof a[1], a[1][1], a[2], a[3][2],
        rb, b.join(','), rc, c.length, typeof c[1].v, c[1].v[0], c[3][0]].join('|');
    }
    let pushLitOut = '';
    for (let i = 0; i < 100; i++) pushLitOut = pushManyLit(i);
    function pushManyLocked(i) {
      const f = Object.freeze([i, i + 1]);
      const n = [i + 2, i + 3];
      Object.preventExtensions(n);
      const s = Object.seal([i + 4]);
      const f0 = Object.freeze([]);
      const n0 = [];
      Object.preventExtensions(n0);
      const out = [];
      for (const arr of [f, n, s, f0, n0]) {
        let r;
        try { r = arr.push(i, i + 1, i + 2, i + 3); } catch (e) { r = e.name; }
        out.push(r + ':' + arr.length + ':' + arr.join(','));
      }
      return out.join('|');
    }
    let pushLockedOut = '';
    for (let i = 0; i < 80; i++) pushLockedOut = pushManyLocked(i);
    function pushManyLike(i) {
      const o = { length: 2, '0': 'a', '1': 'b', push: Array.prototype.push };
      const r = o.push(i, i + 1, i + 2);
      const c = [i];
      const rc = Array.prototype.push.call(c, i + 1, i + 2, i + 3);
      return [r, o.length, o[2], o[4], rc, c.length, c[3]].join(':');
    }
    let pushLikeOut = '';
    for (let i = 0; i < 80; i++) pushLikeOut = pushManyLike(i);

    // Array.prototype.splice(start, del, item): insert, replace, shrink, bounds, widen and locked.
    function spliceKinds(i) {
      const ins = [1, 2, 3];
      const rIns = ins.splice(1, 0, i);
      const rep = [i, i + 1, i + 2];
      const rRep = rep.splice(1, 1, 'x' + i);
      const shr = [i, i + 1, i + 2, i + 3];
      const rShr = shr.splice(1, 2, 'only');
      const neg = [i, i + 1, i + 2];
      const rNeg = neg.splice(-1, 1, i * 2);
      const oob = [i, i + 1];
      const rOob = oob.splice(10, 1, 'beyond');
      const negOob = [i, i + 1];
      const rNegOob = negOob.splice(-10, 1, 'front');
      const empty = [];
      const rEmpty = empty.splice(0, 0, i + 7);
      return [rIns.length, ins.join(','), rRep.join(','), rep.join(','),
        rShr.join(','), shr.join(','), rNeg.join(','), neg.join(','),
        rOob.length, oob.join(','), rNegOob.join(','), negOob.join(','),
        rEmpty.length, empty.join(',')].join('|');
    }
    let spliceKindsOut = '';
    for (let i = 0; i < 100; i++) spliceKindsOut = spliceKinds(i);
    function spliceWiden(i) {
      const ia = [i, i + 1, i + 2, i + 3];
      const r1 = ia.splice(1, 1, 1.5);
      const fa = [i + 0.5, 2.5, 3.5];
      const r2 = fa.splice(1, 0, 'str' + i);
      const va = ['a', { v: i }, null];
      const r3 = va.splice(2, 1, i);
      const iw = [i, i + 1];
      const r4 = iw.splice(0, 1, 0.25, { z: i });
      return [r1.join(','), ia.join(','), typeof ia[1],
        r2.join('+'), fa.join('+'),
        r3.length + ':' + String(r3[0]), va.length + ':' + va[2] + ':' + typeof va[1],
        r4.length + ':' + r4[0], iw.length + ':' + iw[0] + ':' + iw[1].z + ':' + iw[2]].join('|');
    }
    let spliceWidenOut = '';
    for (let i = 0; i < 80; i++) spliceWidenOut = spliceWiden(i);
    function spliceBlocked(arr, kind, i) {
      let r;
      try {
        r = kind === 0 ? arr.splice(1, 1, i)
          : kind === 1 ? arr.splice(1, 0, i)
          : arr.splice(1, 2, i);
      } catch (e) { r = e.name; }
      return r + ':' + arr.length + ':' + arr.join(',');
    }
    let spliceBlockedOut = '';
    for (let i = 0; i < 60; i++) {
      const fz = Object.freeze([i, i + 1, i + 2]);
      const ne = [i, i + 1];
      Object.preventExtensions(ne);
      const sl = Object.seal([i, i + 1, i + 2]);
      spliceBlockedOut = spliceBlocked(fz, 0, i) + '|' + spliceBlocked(ne, 1, i)
        + '|' + spliceBlocked(sl, 2, i);
    }
    function spliceLike(i) {
      const o = { '0': 'a', '1': 'b', '2': 'c', length: 3, splice: Array.prototype.splice };
      const r = o.splice(1, 1, 'x' + i);
      const c = [i, i + 1, i + 2];
      const rc = Array.prototype.splice.call(c, 1, 0, i + 5);
      return [r.join(','), o.length, o[0], o[1], o[2], 3 in o, rc.length, c.join(',')].join(':');
    }
    let spliceLikeOut = '';
    for (let i = 0; i < 60; i++) spliceLikeOut = spliceLike(i);
    let spliceProtoHits = 0;
    Object.defineProperty(Array.prototype, 0, {
      configurable: true,
      get() { spliceProtoHits++; return 'p0'; },
      set() { spliceProtoHits += 10; },
    });
    Object.defineProperty(Array.prototype, 1, {
      configurable: true,
      get() { spliceProtoHits++; return 'p1'; },
      set() { spliceProtoHits += 10; },
    });
    function spliceProto(i) {
      const a = [, i + 1];
      const r1 = a.splice(0, 1, 'x' + i);
      const b = [, , i];
      const r2 = b.splice(1, 0, 'y' + i);
      return [r1.join(','), a.length, a[0], a[1],
        r2.length, b.length, 0 in b, b[1], b[2], b[3]].join(':');
    }
    let spliceProtoOut = '';
    for (let i = 0; i < 60; i++) spliceProtoOut = spliceProto(i);
    delete Array.prototype[0];
    delete Array.prototype[1];
    spliceProtoOut += ':' + spliceProtoHits;
    class SubArr3 extends Array {}
    function spliceSub(i) {
      const sub = new SubArr3(i, i + 1, i + 2);
      const rem = sub.splice(1, 1, 'x' + i);
      return (rem instanceof SubArr3) + ':' + sub.length + ':' + sub[1] + ':' + rem[0];
    }
    let spliceSubOut = '';
    for (let i = 0; i < 60; i++) spliceSubOut = spliceSub(i);

    mapOut + ';' + mapMissingOut + ';' + mapStrOut + ';' + setOut + ';' + setMissingOut
      + ';' + collOk + ':' + collErr + ':' + collBadOut + ';' + collKeepOut
      + ';' + mixOk + ':' + mixErr + ':' + badMixOut
      + ';' + numOut + ';' + numZero + ':' + numNan + ':' + numSum + ':' + numSpecial
      + ';' + boxSum + ':' + numMisc + ';' + numRejectOut
      + ';' + dateOut + ';' + dateMisc + ';' + dateOk + ':' + dateErr + ':' + dateBadOut
      + ';' + pushManyOut + ';' + pushLitOut + ';' + pushLockedOut + ';' + pushLikeOut
      + ';' + spliceKindsOut + ';' + spliceWidenOut + ';' + spliceBlockedOut
      + ';' + spliceLikeOut + ';' + spliceProtoOut + ';' + spliceSubOut`,
  wave89: `
    // Object.prototype.valueOf, integrity checks (isExtensible/isFrozen/isSealed) and WeakMap.
    function valOf(i) {
      const o = { i };
      const a = [i, i + 1];
      const f = function g() { return i; };
      const d = new Date(i * 1000);
      const p = new Proxy({}, {});
      const same = (o.valueOf() === o) + ':' + (a.valueOf() === a) + ':' + (f.valueOf() === f)
        + ':' + (Object.prototype.valueOf.call(d) === d)
        + ':' + (Object.prototype.valueOf.call(o, 1, 'x') === o)
        + ':' + (p.valueOf() === p);
      const n = Object.prototype.valueOf.call(i);
      const s = Object.prototype.valueOf.call('s' + i);
      const b = Object.prototype.valueOf.call(i % 2 === 0);
      const sym = Symbol('v' + i);
      const w = Object.prototype.valueOf.call(sym);
      const nw = new Number(i);
      const sw = new String('t' + i);
      const boxes = [typeof n, n.valueOf() === i, typeof s, s.valueOf() === 's' + i,
        typeof b, b.valueOf() === (i % 2 === 0), typeof w, w.valueOf() === sym,
        Object.prototype.valueOf.call(nw) === nw,
        Object.prototype.valueOf.call(sw) === sw].join(',');
      return same + '|' + boxes;
    }
    let valOfOut = '';
    for (let i = 0; i < 80; i++) valOfOut = valOf(i);
    function valOfThrows() {
      const out = [];
      for (const v of [null, undefined]) {
        let r = 'ok';
        try { Object.prototype.valueOf.call(v); } catch (e) { r = e.name; }
        out.push(r);
      }
      return out.join(',');
    }
    const valOfThrowOut = valOfThrows();
    function stateBits(v) {
      return (Object.isExtensible(v) ? 1 : 0) + '' + (Object.isFrozen(v) ? 1 : 0)
        + '' + (Object.isSealed(v) ? 1 : 0);
    }
    function stateKinds(i) {
      const plain = { a: i };
      const frozen = Object.freeze({ a: i, b: 'b' + i });
      const frozenEmpty = Object.freeze({});
      const sealed = Object.seal({ a: i });
      const sealedAcc = Object.seal({ get a() { return i; } });
      const prevEmpty = Object.preventExtensions({});
      const prevOne = Object.preventExtensions({ a: i });
      const prevLocked = Object.preventExtensions(
        Object.defineProperty({}, 'a', { value: i, writable: false, configurable: false }));
      const arr = [i];
      const frozenArr = Object.freeze([i, i + 1]);
      const sealedArr = Object.seal([i]);
      const fn = function f() {};
      const frozenFn = Object.freeze(function g() {});
      const date = Object.freeze(new Date(i));
      const re = Object.freeze(new RegExp('a' + (i % 3)));
      const boxed = Object.freeze(new String('bc'));
      const ta = new Int32Array(0);
      Object.preventExtensions(ta);
      const all = [plain, frozen, frozenEmpty, sealed, sealedAcc, prevEmpty, prevOne, prevLocked,
        arr, frozenArr, sealedArr, fn, frozenFn, date, re, boxed, ta];
      let out = '';
      for (let j = 0; j < all.length; j++) out += stateBits(all[j]) + ',';
      return out;
    }
    let stateKindsOut = '';
    for (let i = 0; i < 80; i++) stateKindsOut = stateKinds(i);
    function stateProxy(i) {
      const target = { a: i };
      const px = new Proxy(target, {});
      const frozenProxy = new Proxy(Object.freeze({ b: i }), {});
      const trapTarget = {};
      const trap = new Proxy(trapTarget, { isExtensible(t) { return true; } });
      const out = [stateBits(px), stateBits(frozenProxy), stateBits(trap)];
      Object.preventExtensions(px);
      out.push(stateBits(px));
      let err = 'none';
      try {
        const bad = new Proxy({}, { isExtensible() { throw new RangeError('x'); } });
        Object.isExtensible(bad);
      } catch (e) { err = e.name; }
      out.push(err);
      return out.join('|');
    }
    let stateProxyOut = '';
    for (let i = 0; i < 60; i++) stateProxyOut = stateProxy(i);
    function statePrims() {
      const prims = [null, undefined, 42, -0, 1.5, 's', '', true, false, 7n, Symbol('p')];
      let out = '';
      for (let i = 0; i < prims.length; i++) out += stateBits(prims[i]) + ',';
      return out;
    }
    function stateOdd(i) {
      const o = Object.freeze({ a: i });
      const zero = '' + Object.isExtensible() + ',' + Object.isFrozen() + ',' + Object.isSealed();
      const extra = stateBits(o) + ',' + (Object.isFrozen(o, 1, 2) ? 1 : 0)
        + (Object.isSealed(o, 1, 2) ? 1 : 0) + (Object.isExtensible(o, 1, 2) ? 1 : 0);
      return zero + '|' + extra;
    }
    let stateOddOut = '';
    for (let i = 0; i < 60; i++) stateOddOut = stateOdd(i);
    function weakOps(i) {
      const wm = new WeakMap();
      const k1 = { id: i };
      const k2 = {};
      const k3 = [i];
      const r1 = wm.set(k1, 'a' + i);
      const r2 = wm.set(k2, i);
      const r3 = wm.set(k3, { v: i });
      const chain = (r1 === wm) + ':' + (r2 === wm) + ':' + (r3 === wm);
      const sameKey = wm.set(k1, 'b' + i) === wm;
      const miss = {};
      const values = [wm.get(k1), wm.get(k2), wm.get(k3).v, wm.get(miss) === undefined,
        wm.has(k1), wm.has(miss), wm.has(k2), wm.get('x') === undefined, wm.has('x')].join(',');
      const local = Symbol('local' + i);
      const localOk = (wm.set(local, i) === wm) + ':' + wm.get(local) + ':' + wm.has(local);
      const glob = Symbol.for('g');
      let gget = 'ok', ghas = 'ok', gset = 'ok';
      try { gget = wm.get(glob) === undefined; } catch (e) { gget = e.name; }
      try { ghas = wm.has(glob); } catch (e) { ghas = e.name; }
      try { wm.set(glob, 1); } catch (e) { gset = e.name; }
      const prims = [wm.get(0) === undefined, wm.has(0), wm.get(null) === undefined,
        wm.has(undefined), wm.get() === undefined, wm.has(), wm.get(k1)].join(',');
      return [chain, sameKey, values, localOk, gget, ghas, gset, prims].join('|');
    }
    let weakOpsOut = '';
    for (let i = 0; i < 80; i++) weakOpsOut = weakOps(i);
    function weakBadRecv(i) {
      const wm = new WeakMap();
      const k = { i };
      wm.set(k, i);
      const targets = [{}, new Map(), null, undefined, 1, 's'];
      const out = [];
      for (let j = 0; j < targets.length; j++) {
        const t = targets[j];
        let g = 'ok', h = 'ok', s = 'ok';
        try { WeakMap.prototype.get.call(t, k); } catch (e) { g = e.name; }
        try { WeakMap.prototype.has.call(t, k); } catch (e) { h = e.name; }
        try { WeakMap.prototype.set.call(t, k, j); } catch (e) { s = e.name; }
        out.push(g + h + s);
      }
      let gk = 'ok', hk = 'ok', sk = 'ok';
      try { WeakMap.prototype.get.call(wm, 1); } catch (e) { gk = e.name; }
      try { WeakMap.prototype.has.call(wm, 'p'); } catch (e) { hk = e.name; }
      try { WeakMap.prototype.set.call(wm, 2, 3); } catch (e) { sk = e.name; }
      let nullKey = 'ok';
      try {
        nullKey = WeakMap.prototype.has.call(wm, undefined) + ':' + (wm.get(k) === i);
      } catch (e) { nullKey = e.name; }
      return out.join(',') + '|' + gk + ':' + hk + ':' + sk + ':' + nullKey + ':' + wm.has(k);
    }
    let weakBadOut = '';
    for (let i = 0; i < 60; i++) weakBadOut = weakBadRecv(i);
    function weakGc(i) {
      const wm = new WeakMap();
      const roots = [];
      for (let j = 0; j < 4; j++) {
        const key = { tag: i + ':' + j };
        wm.set(key, { n: j });
        roots.push(key);
      }
      const syms = [];
      for (let j = 0; j < 3; j++) {
        const s = Symbol('s' + i + ':' + j);
        wm.set(s, 'sv' + j);
        syms.push(s);
      }
      let junk = 0;
      for (let j = 0; j < 200; j++) {
        const o = { j: j, text: 'junk' + i + ':' + j };
        junk += o.j;
      }
      let ok = 0;
      for (let j = 0; j < roots.length; j++) {
        const v = wm.get(roots[j]);
        ok += v && v.n === j ? 1 : 0;
        if (wm.get({ tag: i + ':' + j }) === undefined) ok += 2;
      }
      for (let j = 0; j < syms.length; j++) {
        ok += wm.has(syms[j]) && wm.get(syms[j]) === 'sv' + j ? 4 : 0;
      }
      return ok + ':' + (junk === 19900 ? 1 : 0) + ':' + roots.length + ':' + syms.length;
    }
    let weakGcOut = '', statePrimsOut = '';
    for (let i = 0; i < 60; i++) {
      weakGcOut = weakGc(i);
      statePrimsOut = statePrims();
    }
    valOfOut + ';' + valOfThrowOut + ';' + statePrimsOut + ';' + stateKindsOut + ';'
      + stateProxyOut + ';' + stateOddOut + ';' + weakOpsOut + ';' + weakBadOut + ';' + weakGcOut`,
  wave90: `
    // Polymorphic f.apply(thisArg, denseArray): 2, 3, 4 targets inline; 6 use h_apply_args.
    function tA(a, b) {
      return 'A' + a + ':' + b + ':' + typeof this + ':' + (this === globalThis)
        + ':' + (this instanceof Number) + ':' + (this && this.tag);
    }
    function tB(a, b) { return 'B' + (a + b); }
    function tC(a, b, c) { return 'C' + a + ',' + b + ',' + c; }
    function tD(a, b, c, d) { return 'D' + a + '|' + b + '|' + c + '|' + d; }
    function tE(a) { return 'E' + (a * 2); }
    function tF() { return 'F0'; }
    function tStrict(a, b) {
      'use strict';
      return 'S' + a + ':' + b + ':' + typeof this + ':' + (this === null)
        + ':' + (this === undefined) + ':' + (this && this.tag);
    }
    function tCount(a, b) { return 'N' + arguments.length + ':' + a; }
    function tRest(a, ...r) { return 'R' + a + ':' + r.length + ':' + r[0]; }
    function tThrow(a, b) { if (a === 7) throw new Error('boom' + b); return 'T' + a + ':' + b; }
    const ctx = { tag: 'ctx' };
    const bound = tA.bind(ctx, 'x');
    const fns2 = [tA, tB], fns3 = [tC, tE, tF], fns4 = [tA, tC, tD, tStrict];
    const fns6 = [tA, tB, tC, tD, tE, tThrow], fnsN = [tA, tCount, tRest];
    function apply2(f, t, a) { return f.apply(t, a); }
    function apply3(f, t, a) { return f.apply(t, a); }
    function apply4(f, t, a) { return f.apply(t, a); }
    function apply6(f, t, a) { return f.apply(t, a); }
    function applyCount(f, t, a) { return f.apply(t, a); }
    function try6(f, t, a) { try { return apply6(f, t, a); } catch (e) { return 'E:' + e.name; } }
    function applyTry(f, t, a) {
      try { return f.apply(t, a); } catch (e) { return 'E:' + e.name + ':' + e.message; }
    }
    function applyMissing(f, t) { return f.apply(t); }
    function monoA(t, a) { return tA.apply(t, a); }
    function boundApply(t, a) { return bound.apply(t, a); }
    function maxApply(a) { return Math.max.apply(null, a); }
    function maxLit(x) { return Math.max.apply(null, [x, 5, 2]); }
    function viaArgs(x, y, z) { return apply2(tA, ctx, arguments); }
    let out = '', sum = 0;
    for (let i = 0; i < 80; i++) {
      const pi = [i, i + 1, i + 2, i + 3];
      const pf = [i + 0.5, i + 1.5, i + 2.5, i + 3.5];
      const pv = ['s' + (i & 3), true, null, i];
      const holey = [i, , i + 2];
      const hole2 = [i, ,];
      const like = { 0: 'a', 1: 'b', length: 2 };
      const fa = [pi, pf, pv, holey][i & 3];
      out = [
        apply2(fns2[i & 1], ctx, fa),
        apply2(tA, ctx, pi),
        apply2(tA, ctx, pf),
        apply2(tA, ctx, pv),
        apply2(tA, ctx, []),
        apply2(tA, ctx, hole2),
        apply3(fns3[i % 3], ctx, pi),
        apply3(tC, ctx, pf),
        apply3(tE, ctx, like),
        apply3(tF, ctx, []),
        apply4(fns4[i & 3], ctx, fa),
        apply4(tStrict, null, pi),
        apply4(tD, null, []),
        i % 13 === 7 ? try6(tThrow, ctx, [7, 2]) : apply6(fns6[i % 6], ctx, fa),
        applyCount(fnsN[i % 3], ctx, fa),
        applyTry(fns2[i & 1], ctx, pi),
        applyMissing(fns2[i & 1], ctx),
        monoA(ctx, fa),
        monoA(ctx, hole2),
        boundApply(null, pi),
        boundApply(undefined, []),
        maxApply(pi),
        maxApply(pf),
        maxLit(i),
        viaArgs(i, i + 1, 'z'),
      ].join(';');
      if (i % 20 === 0) sum += out.length + i;
    }
    const edge = [
      applyMissing(tA, ctx),
      applyMissing(tC, ctx),
      tA.apply(ctx),
      tA.apply(ctx, undefined),
      tA.apply(ctx, null),
      tC.apply(ctx, undefined),
      tF.apply(ctx),
      tA.apply(null, [1, 2]),
      tA.apply(undefined, [3, 4]),
      tStrict.apply(null, [5, 6]),
      tStrict.apply(undefined, [5, 6]),
      tStrict.apply(7, [5, 6]),
      tA.apply(7, [1, 2]),
      tA.apply(ctx, [1, 2], 'ignored'),
      applyTry(tThrow, ctx, [7, 2]),
      applyTry(tThrow, ctx, [1, 2]),
      try6(tThrow, ctx, [7, 5]),
      try6(tThrow, ctx, [1, 5]),
      maxApply({ 0: 4, 1: 9, length: 2 }),
      maxLit(8),
      boundApply(null, [2]),
    ].join('|');
    let badCall = '', badList = '', badStr = '';
    try { Function.prototype.apply.call(42, null, []); } catch (e) { badCall = e.name; }
    try { tA.apply(null, 42); } catch (e) { badList = e.name; }
    try { tA.apply(null, 'ab'); } catch (e) { badStr = e.name; }
    out.length + '|' + sum + '|' + edge + '|' + badCall + ':' + badList + ':' + badStr`,
  wave92: `
    // All Date getters, setTime, toISOString and Boolean.prototype.toString.
    function isoOf(d) { return d.toISOString(); }
    function isoExtra(d) { return d.toISOString(1, 2); }
    function isoBad(d) {
      try { return 'v:' + d.toISOString(); } catch (e) { return e.name; }
    }
    function tzToken(d) {
      const off = d.getTimezoneOffset();
      const ok = typeof off === 'number' && off === off && off >= -900 && off <= 900;
      return ok ? 'tz' : 'TZ:' + off;
    }
    function utcFields(d) {
      return d.getUTCFullYear() + '-' + d.getUTCMonth() + '-' + d.getUTCDate() + '-'
        + d.getUTCDay() + '-' + d.getUTCHours() + '-' + d.getUTCMinutes() + '-'
        + d.getUTCSeconds() + '-' + d.getUTCMilliseconds() + '@' + tzToken(d);
    }
    function localFields(d) {
      const off = d.getTimezoneOffset();
      const shifted = new Date(d.getTime() - off * 60000);
      const u = [shifted.getUTCFullYear(), shifted.getUTCMonth(), shifted.getUTCDate(),
        shifted.getUTCDay(), shifted.getUTCHours(), shifted.getUTCMinutes(),
        shifted.getUTCSeconds(), shifted.getUTCMilliseconds()];
      const l = [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(),
        d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds()];
      let ok = l.length === 8;
      for (let k = 0; k < 8; k++) if (l[k] !== u[k]) ok = false;
      return ok ? 'L' : 'l' + l.join(',') + ':' + u.join(',') + ':' + off;
    }
    function extraArgs(d) {
      return (d.getFullYear(1, 2) === d.getFullYear() ? 'f' : 'F')
        + (d.getMonth(3) === d.getMonth() ? 'm' : 'M')
        + (d.getDate(true) === d.getDate() ? 'd' : 'D')
        + (d.getDay('x') === d.getDay() ? 'w' : 'W')
        + (d.getHours(null) === d.getHours() ? 'h' : 'H')
        + (d.getMinutes({}) === d.getMinutes() ? 'n' : 'N')
        + (d.getSeconds(9) === d.getSeconds() ? 's' : 'S')
        + (d.getMilliseconds(0) === d.getMilliseconds() ? 'i' : 'I')
        + ':' + d.getUTCFullYear(1) + ':' + d.getUTCMonth(1) + ':' + d.getUTCDate(1) + ':'
        + d.getUTCDay(1) + ':' + d.getUTCHours(1) + ':' + d.getUTCMinutes(1) + ':'
        + d.getUTCSeconds(1) + ':' + d.getUTCMilliseconds(1) + ':'
        + (d.getTimezoneOffset(1) === d.getTimezoneOffset() ? 't' : 'T');
    }
    function callGetters(d) {
      return Date.prototype.getUTCFullYear.call(d) + ':' + Date.prototype.getUTCMonth.call(d)
        + ':' + Date.prototype.getUTCDate.call(d) + ':' + Date.prototype.getUTCDay.call(d)
        + ':' + Date.prototype.getUTCHours.call(d) + ':' + Date.prototype.getUTCMinutes.call(d)
        + ':' + Date.prototype.getUTCSeconds.call(d) + ':'
        + Date.prototype.getUTCMilliseconds.call(d) + ':'
        + Date.prototype.toISOString.call(d) + ':'
        + (Date.prototype.getFullYear.call(d) === d.getFullYear() ? 'c' : 'C')
        + (Date.prototype.getHours.call(d) === d.getHours() ? 'h' : 'H')
        + (Date.prototype.getTimezoneOffset.call(d) === d.getTimezoneOffset() ? 't' : 'T');
    }
    const validDates = [
      new Date(Date.UTC(1969, 6, 20, 20, 17, 40, 123)),
      new Date(0),
      new Date(Date.UTC(2026, 6, 4, 12, 34, 56, 789)),
      new Date(Date.UTC(2024, 1, 29, 23, 59, 59, 999)),
    ];
    let validOut = '';
    for (let i = 0; i < 100; i++) {
      let row = '';
      for (let j = 0; j < validDates.length; j++) {
        const d = validDates[j];
        row += utcFields(d) + '|' + localFields(d) + '|' + extraArgs(d) + '|'
          + callGetters(d) + '|' + isoOf(d) + ';';
      }
      validOut = row;
    }
    function invalidFields(d) {
      const vs = [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(),
        d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds(),
        d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(),
        d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds(),
        d.getTimezoneOffset()];
      let nan = 0;
      for (let k = 0; k < vs.length; k++) if (Object.is(vs[k], NaN)) nan++;
      return 'nan' + vs.length + ':' + nan + ':' + isoBad(d);
    }
    let invalidOut = '';
    for (let i = 0; i < 80; i++) invalidOut = invalidFields(new Date(NaN));
    const isoDates = [
      new Date(0),
      new Date(Date.UTC(2024, 1, 29, 10, 20, 30, 40)),
      new Date(Date.UTC(-1, 0, 1)),
      new Date(Date.UTC(10000, 0, 1)),
      new Date(-8640000000000000),
      new Date(8640000000000000),
    ];
    let isoOut = '';
    for (let i = 0; i < 100; i++) {
      let row = '';
      for (let j = 0; j < isoDates.length; j++) {
        const d = isoDates[j];
        row += isoOf(d) + '|' + isoExtra(d) + '|' + isoOf(d).length + ';';
      }
      isoOut = row;
    }
    function setTimeRun(d, v) {
      const b = d.getTime();
      const r = d.setTime(v);
      const a = d.getTime();
      return b + '>' + r + '>' + a;
    }
    function setTimeMissing(d) {
      const b = d.getTime();
      const r = d.setTime();
      const a = d.getTime();
      return b + '>' + r + '>' + a;
    }
    function setTimeExtra(d, v) {
      const r = d.setTime(v, 99);
      return r + '>' + d.getTime();
    }
    function goodSetCall(d, v) {
      const r = Date.prototype.setTime.call(d, v);
      return r + '>' + d.getTime();
    }
    const setVals = [0, 1.5, 1000, -5000, 1e20, NaN, undefined, '1000',
      { valueOf() { return 2000; } }, { toString() { return '3000'; } }];
    let setOut = '';
    for (let i = 0; i < 100; i++) {
      let row = '';
      for (let j = 0; j < setVals.length; j++) {
        const d = new Date(1700000000000);
        row += setTimeRun(d, setVals[j]) + ',';
      }
      row += setTimeMissing(new Date(1700000000000)) + ',';
      row += setTimeExtra(new Date(1700000000000), i + 7) + ',';
      row += goodSetCall(new Date(1700000000000), i * 10);
      setOut = row;
    }
    function badMethods(o) {
      let r = '';
      try { r += Date.prototype.getFullYear.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getMonth.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getDate.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getDay.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getHours.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getMinutes.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getSeconds.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getMilliseconds.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCFullYear.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCMonth.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCDate.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCDay.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCHours.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCMinutes.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCSeconds.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getUTCMilliseconds.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.getTimezoneOffset.call(o); } catch (e) { r += e.name; }
      try { r += Date.prototype.setTime.call(o, 5); } catch (e) { r += e.name; }
      try { r += Date.prototype.toISOString.call(o); } catch (e) { r += e.name; }
      return r;
    }
    const badRecvs = [{}, [], new Number(3), 42, 'x', null];
    let badOut = '';
    for (let i = 0; i < 60; i++) {
      let row = '';
      for (let j = 0; j < badRecvs.length; j++) row += badMethods(badRecvs[j]) + ';';
      badOut = row;
    }
    function boolStr(b) { return b.toString(); }
    function boolCall(v) { return Boolean.prototype.toString.call(v); }
    function boolFields(b) {
      const box = new Boolean(b);
      const a = boolStr(b) + ':' + boolStr(!b) + ':' + boolCall(b) + ':' + boolCall(!b);
      const c = boolCall(box) + ':' + box.toString() + ':' + (b + '').length;
      const lit = true.toString() + ':' + false.toString() + ':'
        + Boolean.prototype.toString.call(true) + ':'
        + Boolean.prototype.toString.call(false);
      return a + '|' + c + '|' + lit;
    }
    let boolOut = '';
    for (let i = 0; i < 100; i++) {
      boolOut = boolFields(i % 2 === 0) + ';' + boolFields(i % 2 === 1);
    }
    function boolBad(v) {
      try { return 'v:' + Boolean.prototype.toString.call(v); } catch (e) { return e.name; }
    }
    const boolBads = [1, 'true', {}, [], null, undefined, new Number(0), Symbol('b')];
    let boolBadOut = '';
    for (let i = 0; i < 60; i++) {
      let row = '';
      for (let j = 0; j < boolBads.length; j++) row += boolBad(boolBads[j]) + ',';
      boolBadOut = row;
    }
    validOut + ';' + invalidOut + ';' + isoOut + ';' + setOut + ';' + badOut + ';'
      + boolOut + ';' + boolBadOut`,
  wave93: `
    // SetHomeObject, GetSuperProp, GetSuperBase and Array.prototype reverse/fill.
    class Base {
      constructor(v) { this.v = v; this.calls = 0; }
      get val() { return this.v * 2; }
      get who() { return 'w' + this.v + ':' + typeof this; }
      foo(x) { this.calls++; return this.v + x; }
      get tagged() { return this.saved; }
      set tagged(x) { this.saved = 'S' + x; }
      static sf() { return 'bs'; }
    }
    Base.prototype.btag = 'base-tag';
    class Sub extends Base {
      constructor(v) { super(v); this.k = v + 1; }
      foo(x) { return 's' + super.foo(x) + ':' + this.calls; }
      val2() { return super.val + this.k; }
      who2() { return super.who; }
      tag2() { return super.btag; }
      missing() { return super.nope; }
      read(name) { return super[name]; }
      write(name, value) { super[name] = value; return this.tagged; }
      static sf() { return super.sf() + '!'; }
    }
    const litProto = { x: 'px', get ig() { return 'ig:' + this.y; },
      meth() { return 'pm:' + this.y; } };
    function mkLit(i) {
      try { if (i < 0) throw i; } catch (e) { return { y: 'neg', m() { return 'neg'; } }; }
      const o = {
        y: 'y' + i,
        m() { return super.x + ':' + this.y; },
        g() { return super.ig; },
        c() { return super.meth() + ':' + this.y; },
      };
      Object.setPrototypeOf(o, litProto);
      return o;
    }
    const litAlt = { y: 'alt', m() { return 'alt' + this.y; }, g() { return 'ag'; },
      c() { return 'ac'; } };
    const alt = {
      v: 0,
      foo(x) { return 'a' + x; },
      val2() { return -1; },
      who2() { return 'alt'; },
      tag2() { return 'at'; },
      missing() { return 'am'; },
      read(n) { return 'ar:' + n; },
      write(n, v) { return 'aw:' + n + ':' + v; },
    };
    const altSf = function () { return 'asf'; };
    function drive(i) {
      const s = new Sub(i);
      const o = i % 3 === 0 ? alt : s;
      const l = mkLit(i);
      const lo = i % 2 === 0 ? l : litAlt;
      const sf = i % 2 === 0 ? Sub.sf : altSf;
      const parts = [
        o.foo(i & 7), o.val2(), o.who2(), o.tag2(), o.missing(),
        o.read('val'), o.read('btag'), o.read('nope'),
        o.write('tagged', i & 3),
        lo.m(), lo.g(), lo.c(), sf(),
      ];
      return parts.join(';') + '/' + s.k + ':' + (s === o);
    }
    let driveOut = '';
    for (let i = 0; i < 120; i++) driveOut = drive(i);
    const other = { v: 7 };
    const borrowOut = [
      Sub.prototype.who2.call(other),
      Sub.prototype.read.call(other, 'val'),
      Sub.prototype.read.call(other, 'btag'),
      Sub.sf(),
    ].join('|');
    function snap(a) {
      let s = a.length + ':' + a.join(',') + ':';
      for (let k = 0; k < a.length; k++) s += k in a ? '1' : '0';
      return s;
    }
    function revSummary(a) {
      const r = a.reverse();
      return (r === a ? 'o' : 'x') + snap(a);
    }
    function revTry(a) {
      try {
        const r = a.reverse();
        return (r === a ? 'o' : 'x') + snap(a);
      } catch (e) {
        return e.name + ':' + snap(a);
      }
    }
    function revKinds(i) {
      const a = [i, i + 1, i + 2, i + 3];
      const b = [i + 0.25, i + 1.25, i + 2.25];
      const c = ['a' + (i & 3), null, true, i];
      const d = [];
      const e = [i];
      const f = [i, i + 2, i + 4, i + 6, i + 8];
      const g = [i, i + 2, i + 4, i + 6];
      const h = [i, , i + 2];
      const fr = Object.freeze([i, i + 1, i + 2]);
      const sl = Object.seal([i, i + 1, , i + 3]);
      const sh = Object.seal([i, i + 1, i + 2]);
      const nx = Object.preventExtensions([i, i + 1, i + 2]);
      return [revSummary(a), revSummary(b), revSummary(c), revSummary(d),
        revSummary(e), revSummary(f), revSummary(g), revSummary(h),
        revTry(fr), revTry(sl), revTry(sh), revTry(nx)].join('!');
    }
    let revKindsOut = '';
    for (let i = 0; i < 100; i++) revKindsOut = revKinds(i);
    function revEdge() {
      const out = [];
      const frozen = Object.freeze([1, 2, 3]);
      let fe = 'ok';
      try { frozen.reverse(); } catch (e) { fe = e.name; }
      out.push(fe + ':' + snap(frozen));
      const sealed = Object.seal([1, 2, 3]);
      out.push(revSummary(sealed));
      const frozenHoley = Object.freeze([1, , 3]);
      let fhe = 'ok';
      try { frozenHoley.reverse(); } catch (e) { fhe = e.name; }
      out.push(fhe + ':' + snap(frozenHoley));
      const sealedHoley = Object.seal([1, 2, , 4]);
      let she = 'ok';
      try { sealedHoley.reverse(); } catch (e) { she = e.name; }
      out.push(she + ':' + snap(sealedHoley));
      const nonext = Object.preventExtensions([1, 2, 3]);
      out.push(revSummary(nonext));
      const p = [0, , 2];
      const q = [7, , 9, 11];
      let protoOut = '';
      Object.defineProperty(Array.prototype, 1, {
        get() { return 'P'; },
        configurable: true,
      });
      try {
        protoOut = revSummary(p);
        try {
          revSummary(q);
          protoOut += '|ok';
        } catch (e) {
          protoOut += '|' + e.name + ':' + snap(q);
        }
      } finally {
        delete Array.prototype[1];
      }
      out.push(protoOut);
      return out.join(';');
    }
    const revEdgeOut = revEdge();
    function fillKinds(i) {
      const f0 = [1, 2, 3]; const r0 = f0.fill();
      const f1 = [1, 2, 3]; const r1 = f1.fill('v' + (i & 1));
      const f2 = [1, 2, 3, 4]; const r2 = f2.fill(i + 0.5, 1);
      const f3 = [1, 2, 3, 4]; const r3 = f3.fill('x', 1, 3);
      const neg = [0, 1, 2, 3, 4]; const rn = neg.fill(i, -2);
      const neg3 = [0, 1, 2, 3, 4]; const rn3 = neg3.fill('n', -3, -1);
      const oob = [0, 1, 2]; const ro = oob.fill(9, -99, 99);
      const noop = [0, 1, 2]; const rnp = noop.fill(9, 2, 1);
      const same = [0, 1, 2]; const rsm = same.fill(9, 1, 1);
      const wi = [1, 2, 3]; const rwi = wi.fill(i + 0.25);
      const wv = [1, 2, 3]; const rwv = wv.fill('s' + (i & 1));
      const wf = [1.5, 2.5]; const rwf = wf.fill(i);
      const wfv = [1.5, 2.5]; const rwfv = wfv.fill('t');
      const wvi = ['a', 'b']; const rwvi = wvi.fill(i & 7);
      const fb = [0, 1, 2, 3]; const rfb = fb.fill(7, 1.5, 3.5);
      const fs = [0, 1, 2, 3]; const rfs = fs.fill(7, '1', '3');
      const fn = [0, 1, 2, 3]; const rfn = fn.fill(7, NaN, NaN);
      const fu = [0, 1, 2, 3]; const rfu = fu.fill(7, undefined, undefined);
      const fnull = [0, 1, 2, 3]; const rfnl = fnull.fill(7, null, null);
      const na = new Array(5); const rna = na.fill(0);
      const nb = new Array(4); const rnb = nb.fill('h', 1, 3);
      const extra = [1, 2, 3]; const rex = extra.fill(9, 0, 2, 'extra');
      const all = [f0, f1, f2, f3, neg, neg3, oob, noop, same, wi, wv, wf, wfv, wvi,
        fb, fs, fn, fu, fnull, na, nb, extra];
      const rs = [r0, r1, r2, r3, rn, rn3, ro, rnp, rsm, rwi, rwv, rwf, rwfv, rwvi,
        rfb, rfs, rfn, rfu, rfnl, rna, rnb, rex];
      let out = '';
      for (let k = 0; k < all.length; k++) {
        out += (rs[k] === all[k] ? 'o' : 'x') + snap(all[k]) + ',';
      }
      return out + fillTry(Object.freeze([i, i + 1]), 9) + ',' + fillTrySealed(i);
    }
    function fillTry(a, v) {
      try {
        const r = a.fill(v);
        return (r === a ? 'o' : 'x') + snap(a);
      } catch (e) {
        return e.name + ':' + snap(a);
      }
    }
    function fillTrySealed(i) {
      const nz = new Array(3);
      Object.preventExtensions(nz);
      const sl = Object.seal([i, , i + 2]);
      return fillTry(nz, 9) + '|' + fillTry(sl, 'z');
    }
    let fillKindsOut = '';
    for (let i = 0; i < 100; i++) fillKindsOut = fillKinds(i);
    function fillEdge() {
      const out = [];
      const frozen = Object.freeze([1, 2, 3]);
      let fe = 'ok';
      try { frozen.fill(9); } catch (e) { fe = e.name; }
      out.push(fe + ':' + snap(frozen));
      const frozenHoley = Object.freeze([1, , 3]);
      let fhe = 'ok';
      try { frozenHoley.fill(9); } catch (e) { fhe = e.name; }
      out.push(fhe + ':' + snap(frozenHoley));
      const nonext = new Array(3);
      Object.preventExtensions(nonext);
      let ne = 'ok';
      try { nonext.fill(9); } catch (e) { ne = e.name; }
      out.push(ne + ':' + snap(nonext));
      const nonextPacked = Object.preventExtensions([1, 2, 3]);
      out.push(snap(nonextPacked.fill(9)));
      const sealed = Object.seal([1, 2, 3]);
      out.push(snap(sealed.fill(9)));
      const sealedHoley = Object.seal([1, , 3]);
      let she = 'ok';
      try { sealedHoley.fill(9); } catch (e) { she = e.name; }
      out.push(she + ':' + snap(sealedHoley));
      return out.join('|');
    }
    const fillEdgeOut = fillEdge();
    driveOut + '#' + borrowOut + '#' + revKindsOut + '#' + revEdgeOut + '#'
      + fillKindsOut + '#' + fillEdgeOut`,
  wave97: `
    // Inlined super accessors, ToNumber strings, dense push, Symbol.iterator and typeof.
    function makeSubClass() {
      class Base {
        constructor(x) { this.v = x; this.calls = 0; }
        get gg() { return this.v * 3; }
        m(x) { this.calls++; return this.v + x; }
      }
      Base.prototype.pk = 'pk';
      Base.prototype.extra = 'ex';
      class Sub extends Base {
        constructor(x) { super(x); this.k = x + 1; }
        prop() { return 'p' + super.pk; }
        callM(x) { return 'm' + super.m(x) + ':' + this.calls; }
        getter() { return 'g' + super.gg; }
        readKey(k) { return 'k' + super[k]; }
      }
      return Sub;
    }
    const Sub = makeSubClass();
    function makeLit(v) {
      const proto = { tag() { return 'T' + this.v; }, pv: 'pv' };
      const o = { v, m() { return super.pv + ':' + super.tag(); } };
      Object.setPrototypeOf(o, proto);
      return o;
    }
    function hotSuper(i) {
      const s = new Sub(i);
      const o = makeLit(i);
      let t = '';
      for (let j = 0; j < 6; j++) {
        t = [s.prop(), s.callM(j), s.getter(), s.readKey(j % 2 ? 'pk' : 'extra'), o.m()]
          .join('|');
      }
      return t;
    }
    let superOut = '';
    for (let i = 0; i < 100; i++) superOut = hotSuper(i);

    const numInputs = ['0', '07', '123456789', '999999999', '1000000000', '-0',
      ' 42 ', '1.5', '', '0x10', 'abc', null, undefined, true, false];
    function numToken(n) {
      if (n !== n) return 'NaN';
      if (n === 0 && 1 / n < 0) return '-0';
      return String(n);
    }
    function toNumOne(v) {
      return numToken(+v) + '/' + numToken(Number(v));
    }
    let numOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < numInputs.length; j++) out.push(toNumOne(numInputs[j]));
      numOut = out.join(',');
    }

    function push2Pair(a, x, y) { return a.push(x, y); }
    function push2Kinds(i) {
      const a = [i, i + 1];
      const ra = push2Pair(a, i + 2, i + 3);
      const b = [i + 0.5, i + 1.5];
      const rb = push2Pair(b, i, i + 2.25);
      const c = ['a', 'b'];
      const rc = push2Pair(c, i, null);
      const d = ['s' + i, i];
      const rd = push2Pair(d, { k: i }, true);
      const e = [];
      const re = push2Pair(e, i, i + 0.5);
      const f = [i, i + 1, i + 2];
      const rf = push2Pair(f, 'x', i);
      return [ra, a.join(','), rb, b.join(','), rc, c.join(','), rd,
        d.length + ':' + typeof d[2], re, e.join(','), rf, f.join(',')].join('|');
    }
    let pushKindsOut = '';
    for (let i = 0; i < 100; i++) pushKindsOut = push2Kinds(i);
    function push2Grow(kind, i) {
      const a = [];
      let sum = 0;
      for (let j = 0; j < 48; j++) {
        const p = j * 2;
        if (kind === 0) push2Pair(a, p + i, p + 1 + i);
        else if (kind === 1) push2Pair(a, p + 0.5, p + 1.25 + i);
        else push2Pair(a, j % 2 === 0 ? p % 3 : 's' + (p + i),
          j % 2 === 0 ? 't' + j : p + i);
      }
      const n = a.length;
      for (let j = 0; j < n; j++) {
        const v = a[j];
        sum += typeof v === 'number' ? v : v.length;
      }
      return kind + ':' + n + ':' + String(a[0]) + ':' + String(a[n - 1]) + ':' + sum;
    }
    let pushGrowOut = '';
    for (let i = 0; i < 40; i++) {
      pushGrowOut = push2Grow(0, i) + '|' + push2Grow(1, i) + '|' + push2Grow(2, i);
    }
    let pushProtoLog = '';
    Object.defineProperty(Array.prototype, 2, {
      configurable: true,
      get() { return 'G2'; },
      set(v) { pushProtoLog += 'S' + v + ','; },
    });
    function push2Proto(i) {
      const a = [i, i + 1];
      const ra = push2Pair(a, i + 2, i + 3);
      const b = [i];
      const rb = push2Pair(b, i + 1, i + 2);
      const c = [];
      const rc = push2Pair(c, i, i + 5);
      const d = ['x', 'y'];
      const rd = push2Pair(d, 'z', 'w');
      return [
        ra, a.length, Object.prototype.hasOwnProperty.call(a, 2),
        Object.prototype.hasOwnProperty.call(a, 3), a[3], a[2],
        rb, b.length, Object.prototype.hasOwnProperty.call(b, 1),
        Object.prototype.hasOwnProperty.call(b, 2), b[2],
        rc, c.length, Object.prototype.hasOwnProperty.call(c, 0), c[1],
        rd, d.length, Object.prototype.hasOwnProperty.call(d, 2), d[3],
      ].join(':');
    }
    let pushProtoOut = '';
    for (let i = 0; i < 60; i++) pushProtoOut = push2Proto(i);
    delete Array.prototype[2];
    let pushProtoSum = 0;
    for (let i = 0; i < pushProtoLog.length; i++) {
      pushProtoSum = (pushProtoSum * 31 + pushProtoLog.charCodeAt(i)) >>> 0;
    }

    const iterSym = Symbol.iterator;
    function symGet(o) { return o[iterSym]; }
    function symKinds(i) {
      const arr = [i, i + 1];
      const map = new Map([['k', i]]);
      const set = new Set([i]);
      const str = 'hi' + (i & 1);
      const fa = symGet(arr);
      const fm = symGet(map);
      const fs = symGet(set);
      const ft = symGet(str);
      const fhi = 'hi'[Symbol.iterator];
      return [
        typeof fa, fa === Array.prototype[Symbol.iterator],
        typeof fm, fm === Map.prototype[Symbol.iterator],
        typeof fs, fs === Set.prototype[Symbol.iterator],
        typeof ft, ft === String.prototype[Symbol.iterator],
        typeof fhi, fhi === String.prototype[Symbol.iterator],
        arr[Symbol.iterator] === fa, map[Symbol.iterator] === fm,
        set[Symbol.iterator] === fs, str[Symbol.iterator] === ft,
      ].join(':');
    }
    let symOut = '';
    for (let i = 0; i < 120; i++) symOut = symKinds(i);

    function typeTok(v) { return typeof v; }
    const typeVals = [undefined, null, true, false, 0, -0, 1.5, '', 'hi', {}, [], [1, 2],
      function named() {}, () => 1, Math.max, Symbol('t'), 10n,
      new Proxy({}, {}), new Proxy(() => 1, {})];
    let typeOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < typeVals.length; j++) out.push(typeTok(typeVals[j]));
      typeOut = out.join(',');
    }

    superOut + '#' + numOut + '#' + pushKindsOut + '#' + pushGrowOut + '#'
      + pushProtoOut + ':' + pushProtoLog.length + ':' + pushProtoSum + '#'
      + symOut + '#' + typeOut`,
  wave98: `
    // toLowerCase/toUpperCase, parseInt, parseFloat and instanceof fast paths in loops.
    function strCaseTok(s, i) {
      const lo = s.toLowerCase();
      const up = s.toUpperCase();
      const sl = s.slice(i & 7, s.length - (i & 3));
      return lo + '|' + up + '|' + lo.length + '|' + up.length + '|'
        + sl.toLowerCase().slice(0, 12) + '|' + sl.toUpperCase().slice(-12);
    }
    function longCaseTok(s) {
      const lo = s.toLowerCase();
      const up = s.toUpperCase();
      return lo.length + ':' + up.length + ':' + lo.slice(0, 16) + ':' + lo.slice(-16)
        + ':' + up.slice(0, 16) + ':' + up.slice(-16);
    }
    const caseInputs = [
      '', 'a', 'Z', '0', '!', 'div', 'hello-world_123', 'DIV', 'HTTP_200',
      'CamelCase', 'ReactDOM', '\\u00df', '\\u00ff', '\\u00c9', '\\u00b5',
      '\\u00dfx\\u00ff\\u00c9\\u00b5', 'h\\u00e9llo wOrld 123!',
    ];
    const longLower = 'ABCdefGHI'.repeat(30) + 'xyz\\u00df\\u00c9';
    const longUpper = 'abcDEFghi'.repeat(30) + 'XYZ\\u00ff\\u00b5';
    const ropeBase = 'MiXeD-CaSe-Payload-' + '0123456789ABCDEF'.repeat(8);
    let caseOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < caseInputs.length; j++) out.push(strCaseTok(caseInputs[j], i));
      caseOut = out.join(',');
    }
    function sliceCaseTok(sl, su) {
      return sl.toLowerCase().slice(0, 12) + ':' + su.toUpperCase().slice(-12);
    }
    let caseEdgeOut = '';
    for (let i = 0; i < 120; i++) {
      const r = 'aBcD\\u00df' + '_EfGh' + i;
      const sl = longLower.slice(i & 31, longLower.length - (i & 7));
      const su = longUpper.slice(i & 15, longUpper.length - (i & 3));
      caseEdgeOut = [
        strCaseTok(r, i), longCaseTok(longLower), longCaseTok(longUpper),
        longCaseTok(sl), longCaseTok(su), longCaseTok(ropeBase),
        sliceCaseTok(sl, su),
      ].join('|');
    }

    function numTok(n) {
      if (n !== n) return 'NaN';
      if (n === 0 && 1 / n < 0) return '-0';
      if (n === Infinity) return 'Inf';
      if (n === -Infinity) return '-Inf';
      return String(n);
    }
    const intInputs = [
      '0', '9', '42', '07', '00', '123456789', '999999999', '1000000000',
      '12px', '0px', '999999999px', '1000000000px',
      '0x10', '0X10', '0xZZ', '  42', '\\t\\n42', '-42', '+42', '', '-0',
      'abc', '010', 'z', 'zz', '0b11', '0o17', '0x-f', '  -0x1F  ', 'Infinity',
    ];
    function intRow(v) {
      return numTok(parseInt(v)) + '/' + numTok(parseInt(v, 0)) + '/'
        + numTok(parseInt(v, 10)) + '/' + numTok(parseInt(v, 16));
    }
    let intOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < intInputs.length; j++) out.push(intRow(intInputs[j]));
      intOut = out.join(',');
    }
    const radixInputs = [
      ['1011', 2], ['11111111', 2], ['102', 2],
      ['17', 8], ['777', 8], ['778', 8],
      ['ff', 16], ['FF', 16], ['0xff', 16], ['deadbeef', 16], ['g', 16],
      ['z', 36], ['zz', 36], ['Z1', 36], ['10', 36],
    ];
    let radixOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < radixInputs.length; j++) {
        const r = radixInputs[j];
        out.push(numTok(parseInt(r[0], r[1])));
      }
      radixOut = out.join(',');
    }
    const intVals = [42.9, -42.9, -0, 0, 1e3, 0x10, null, undefined, true, false,
      9.99e20, 1e21, -7.5];
    let intValOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < intVals.length; j++) {
        const v = intVals[j];
        out.push(numTok(parseInt(v)) + '/' + numTok(parseInt(v, 10))
          + '/' + numTok(parseInt(v, 16)));
      }
      intValOut = out.join(',');
    }

    const floatInputs = [
      '0', '7', '42', '42px', '999999999', '999999999em', '1000000000',
      '42.5', '42.0', '42e2', '42E-1', '0.125', '.5', '-3.5', ' 12.5 ',
      'Infinity', '-Infinity', 'infinity', 'NaN', '', 'abc', '-0', '+0',
      '1e3', '1e+3', '1e-3', '1.5e2', '.5e2', '.', '-.', '0x10', '12.34.56',
      '  7.25abc', '+42px', '1e', '1e+', '2E10', '00042', '-0.0', '0.0',
    ];
    function floatRow(v) { return numTok(parseFloat(v)); }
    function floatValTok(v) { return numTok(parseFloat(v)) + ':' + Object.is(parseFloat(v), 0); }
    let floatOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < floatInputs.length; j++) out.push(floatRow(floatInputs[j]));
      floatOut = out.join(',');
    }
    const floatVals = [-0, 42, 3.25, 1e3, -2.5, null, undefined, true, false, 0x10];
    let floatValOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < floatVals.length; j++) out.push(floatValTok(floatVals[j]));
      floatValOut = out.join(',');
    }

    class A {}
    class B extends A {}
    class C extends B {}
    class D extends C {}
    class Other {}
    function instChain(i) {
      const a = new A();
      const c = new C(i);
      const d = new D(i);
      const o = new Other();
      return [
        a instanceof A, a instanceof B, a instanceof C,
        c instanceof A, c instanceof B, c instanceof C, c instanceof D,
        d instanceof A, d instanceof B, d instanceof C, d instanceof D,
        o instanceof A, o instanceof Other, d instanceof Other,
      ].join('');
    }
    const primVals = [
      0, -0, 1, 1.5, NaN, Infinity, '', 'x', new String('x'), true, false, null,
      undefined, Symbol('s'), 10n, {}, [], function named() {},
    ];
    function instPrim(v) {
      return (v instanceof A) + ':' + (v instanceof B) + ':' + (v instanceof Object)
        + ':' + (v instanceof String) + ':' + (v instanceof Function);
    }
    const hasInst = {
      [Symbol.hasInstance](v) { return typeof v === 'number' && (v & 1) === 1; },
    };
    class Even {
      static [Symbol.hasInstance](v) { return typeof v === 'number' && v % 2 === 0; }
    }
    class DerivedEven extends Even {}
    function instHas(v, i) {
      return [
        v instanceof hasInst, i instanceof hasInst, (i + 1) instanceof hasInst,
        v instanceof Even, (i * 2) instanceof Even, (i * 2) instanceof DerivedEven,
        (i * 2 + 1) instanceof DerivedEven, 'x' instanceof hasInst, null instanceof Even,
      ].join('');
    }
    let instOut = '';
    let instPrimOut = '';
    let instHasOut = '';
    for (let i = 0; i < 120; i++) {
      instOut = instChain(i);
      const po = [];
      for (let j = 0; j < primVals.length; j++) po.push(instPrim(primVals[j]));
      instPrimOut = po.join(',');
      instHasOut = instHas(primVals[i % primVals.length], i);
    }
    caseOut + '#' + caseEdgeOut + '#' + intOut + '#' + radixOut + '#' + intValOut + '#'
      + floatOut + '#' + floatValOut + '#' + instOut + '#' + instPrimOut + '#' + instHasOut`,
  wave99: `
    // split[at], split for-of, for-in, Object.keys and the in operator fast paths.
    const splitCases = [
      ['a/b/c/d', '/'], ['x.y', '.'], ['1,2,3,4,5', ','], ['', '/'],
      ['nosep', '/'], ['/a//b/', '/'], ['a/b/c', '/'], ['a::b::c', '::'],
      ['a:::b', '::'], ['\\u03b1/\\u03b2/\\u03b3', '/'], ['abc', ''],
      ['ab', ''], ['/', '/'], ['//', '/'],
    ];
    function splitAt(s, sep, idx) { return s.split(sep)[idx]; }
    let splitAtOut = '';
    for (let i = 0; i < 128; i++) {
      const out = [];
      const idx = (i % 9) - 2;
      for (let j = 0; j < splitCases.length; j++) {
        const c = splitCases[j];
        out.push(splitAt(c[0], c[1], idx) + ':' + splitAt(c[0], c[1], i + 1));
      }
      splitAtOut = out.join(',');
    }

    function splitLoop(s, sep) {
      let t = '';
      for (const p of s.split(sep)) t += '<' + p + '>';
      return t + '#' + t.length;
    }
    let splitNextOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let j = 0; j < splitCases.length; j++) {
        const c = splitCases[j];
        out.push(splitLoop(c[0], c[1]));
      }
      splitNextOut = out.join(',');
    }

    function forInKeys(o) {
      let t = '';
      for (const k in o) t += k + '=' + typeof o[k] + ',';
      return t;
    }
    let forInOut = '';
    for (let i = 0; i < 120; i++) {
      const sharedA = { a: i, b: 'b' + i, c: true };
      const sharedB = { a: i + 1, b: 'c' + i, c: false };
      const proto = { p: i, q: 'q' + i };
      const inherited = Object.create(proto);
      inherited.own = i;
      const arr = [i, i + 1, 'x'];
      arr.extra = i;
      const dict = { x: 1, y: 2, z: 3, w: 4 };
      delete dict.y;
      dict.z = i;
      dict.added = i;
      const nullProto = Object.create(null);
      nullProto.n1 = i;
      nullProto.n2 = 's' + i;
      const emptyNull = Object.create(null);
      forInOut = [
        forInKeys(sharedA), forInKeys(sharedB), forInKeys(inherited),
        forInKeys(arr), forInKeys(dict), forInKeys(nullProto), forInKeys(emptyNull),
      ].join('|');
    }

    function keysTok(o) {
      const ks = Object.keys(o);
      return ks.length + ':' + ks.join('+');
    }
    let keysOut = '';
    for (let i = 0; i < 120; i++) {
      const plain = { a: i, b: 'b' + i };
      const nonEnum = { a: i, b: 'b' };
      Object.defineProperty(nonEnum, 'hidden', { value: i, enumerable: false });
      const proto = {};
      Object.defineProperty(proto, 'p', { value: 1, enumerable: false });
      const child = Object.create(proto);
      child.own = i;
      const arr = [i, 'a', i + 2];
      arr[5] = 'gap';
      const dict = { a: 1, b: 2, c: 3 };
      delete dict.b;
      dict.d = i;
      const nullProto = Object.create(null);
      nullProto.n1 = i;
      keysOut = [
        keysTok(plain), keysTok({}), keysTok(nonEnum), keysTok(child),
        keysTok(arr), keysTok(dict), keysTok(nullProto), keysTok([]),
      ].join('|');
    }

    function hasKey(o, k) { return k in o; }
    function intLitTok(o) {
      return [0 in o, 1 in o, 2 in o, 9 in o, 10 in o, 11 in o].join('');
    }
    const symPresent = Symbol('present');
    const symAbsent = Symbol('absent');
    const proxyKeys = ['virtual', 'real', 'missing'];
    let hasOut = '';
    for (let i = 0; i < 120; i++) {
      const dyn = 'k' + (i % 3);
      const o = { k0: 1, k1: 2 };
      const child = Object.create({ protoKey: i });
      const intObj = { 0: i, 2: i, 9: i, 10: i };
      const symObj = { [symPresent]: 1, 0: 'zero', 2: 'two', 9: 'nine', 10: 'ten' };
      const bits = [
        hasKey(o, dyn), hasKey(o, 'k' + (i % 5)), 'toString' in o,
        hasKey(child, 'protoKey'), hasKey(child, 'missing'),
        hasKey(o, 'hasOwnProperty'),
      ];
      let intBits = '';
      for (let n = 0; n <= 10; n++) intBits += hasKey(symObj, n) ? '1' : '0';
      bits.push(intBits, intLitTok(intObj));
      bits.push(symPresent in symObj, symAbsent in symObj);
      let trapLog = '';
      const proxy = new Proxy({ real: i }, {
        has(t, k) { trapLog += String(k) + ';'; return k === 'virtual' || k in t; },
      });
      for (let j = 0; j < proxyKeys.length; j++) bits.push(hasKey(proxy, proxyKeys[j]));
      bits.push(hasKey(proxy, dyn), symPresent in proxy, trapLog);
      hasOut = bits.join(',');
    }
    splitAtOut + '#' + splitNextOut + '#' + forInOut + '#' + keysOut + '#' + hasOut`,
  wave100: `
    // Sliced-string fast paths for case, ToNumber, parseInt/parseFloat and split helpers.
    function numTok(n) {
      if (n !== n) return 'NaN';
      if (n === 0 && 1 / n < 0) return '-0';
      if (n === Infinity) return 'Inf';
      if (n === -Infinity) return '-Inf';
      return String(n);
    }
    function caseSliceTok(s) {
      const lo = s.toLowerCase();
      const up = s.toUpperCase();
      return lo.length + ':' + lo + '|' + up.length + ':' + up;
    }
    const lowBase = 'already-lower-abcdefgh'.repeat(2);
    const upBase = 'ALREADY-UPPER-ABCDEFGH'.repeat(2);
    const mixBase = 'MiXeD-CaSe-Payload-0123456789ABCDEF-tail-9z';
    const longMix = 'MiXeD-CaSe-Payload-0123456789ABCDEF'.repeat(27);
    const latinBase = ('a\\u00dfb\\u00e9c\\u00ffd').repeat(8);
    const latinAsciiLow = '\\u00e9already-lower-abcdefgh\\u00e9';
    const latinAsciiUp = '\\u00e9ALREADY-UPPER-ABCDEFGH\\u00e9';
    const utfBase = ('\\u03a9\\u03b1').repeat(60);
    let caseSliceOut = '';
    for (let i = 0; i < 128; i++) {
      const a = i % 23;
      const b = a + 15 + (i % 21);
      const la = i % 32;
      const lb = la + 18 + (i % 17);
      const lc = (2 * (i % 3) + 1) + 7 * (i % 8);
      const ua = i % 17;
      const ub = ua + 10 + (i % 21);
      caseSliceOut = [
        caseSliceTok(lowBase.slice(a, b)),
        caseSliceTok(upBase.slice(a, b)),
        caseSliceTok(mixBase.slice(i % 19, (i % 19) + 15 + (i % 17))),
        caseSliceTok(longMix.slice(i % 40, (i % 40) + 64 + (i % 25))),
        caseSliceTok(latinBase.slice(la, lb)),
        caseSliceTok(latinAsciiLow.slice(1, 23)),
        caseSliceTok(latinAsciiUp.slice(1, 23)),
        caseSliceTok(utfBase.slice(ua, ub)),
        caseSliceTok(latinBase.slice(lc, lc + 1)),
        caseSliceTok(utfBase.slice(2 * (i % 30), 2 * (i % 30) + 2)),
      ].join('|');
    }

    const numLits = ['0', '07', '123456789', '999999999', '1000000000', '-5',
      '1.5', ' 42 ', '0x10', ''];
    const numBase = '\\u00e9' + numLits.join('\\u00e9');
    const numSpans = [];
    {
      let p = 1;
      for (let k = 0; k < numLits.length; k++) {
        numSpans.push([p, p + numLits[k].length]);
        p += numLits[k].length + 1;
      }
    }
    function numSliceTok(s) {
      const n = +s;
      return numTok(n) + ':' + Object.is(n, -0);
    }
    let numSliceOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let k = 0; k < numSpans.length; k++) {
        const sp = numSpans[k];
        out.push(numSliceTok(numBase.slice(sp[0], sp[1])));
      }
      numSliceOut = out.join(',');
    }

    const intLits = ['42', '12px', '0x10', '0X10', '999999999px', '1000000000'];
    const intBase = '\\u00e9' + intLits.join('\\u00e9');
    const intSpans = [];
    {
      let p = 1;
      for (let k = 0; k < intLits.length; k++) {
        intSpans.push([p, p + intLits[k].length]);
        p += intLits[k].length + 1;
      }
    }
    function intSliceTok(s) {
      return numTok(parseInt(s)) + '/' + numTok(parseInt(s, 0)) + '/'
        + numTok(parseInt(s, 10)) + '/' + numTok(parseInt(s, 16));
    }
    let intSliceOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let k = 0; k < intSpans.length; k++) {
        const sp = intSpans[k];
        out.push(intSliceTok(intBase.slice(sp[0], sp[1])));
      }
      intSliceOut = out.join(',');
    }

    const floatLits = ['42', '42px', '42.5', '42e2', '-3.5', 'Infinity'];
    const floatBase = '\\u00e9' + floatLits.join('\\u00e9');
    const floatSpans = [];
    {
      let p = 1;
      for (let k = 0; k < floatLits.length; k++) {
        floatSpans.push([p, p + floatLits[k].length]);
        p += floatLits[k].length + 1;
      }
    }
    function floatSliceTok(s) {
      const n = parseFloat(s);
      return numTok(n) + ':' + Object.is(n, 0);
    }
    let floatSliceOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let k = 0; k < floatSpans.length; k++) {
        const sp = floatSpans[k];
        out.push(floatSliceTok(floatBase.slice(sp[0], sp[1])));
      }
      floatSliceOut = out.join(',');
    }

    const splitCases = [
      ['a/b/c/d', '/'], ['x.y', '.'], ['1,2,3,4,5', ','], ['/a//b/', '/'],
      ['nosep', '/'], ['a/b/c', '/'], ['///', '/'], ['', '/'], ['/', '/'], ['//', '/'],
      ['a::b::c', '::'], ['a:::b', '::'], ['abc', ''], ['ab', ''],
      ['\\u03b1/\\u03b2/\\u03b3', '/'],
    ];
    const splitSpecs = [];
    const splitPad = '\\u00e9'.repeat(24);
    for (let k = 0; k < splitCases.length; k++) {
      const lit = splitCases[k][0];
      splitSpecs.push([splitPad + lit + splitPad, 24, 24 + lit.length, splitCases[k][1]]);
    }
    const longPath = 'aaaaaaa/bbbbbbb/ccccccc/ddddddd';
    splitSpecs.push(['abcd' + longPath + 'wxyz', 4, 4 + longPath.length, '/']);
    const longDots = 'xxxxxxxxxxxxxxxx.yyyyyyyyyyyyyyyy';
    splitSpecs.push(['amp' + longDots + 'end', 3, 3 + longDots.length, '.']);
    function splitAt(s, sep, idx) { return s.split(sep)[idx]; }
    let splitAtOut = '';
    for (let i = 0; i < 128; i++) {
      const out = [];
      const idx = (i % 9) - 2;
      for (let k = 0; k < splitSpecs.length; k++) {
        const sp = splitSpecs[k];
        const s = sp[0].slice(sp[1], sp[2]);
        out.push(splitAt(s, sp[3], idx) + ':' + splitAt(s, sp[3], i + 1)
          + ':' + splitAt(s, sp[3], -1));
      }
      splitAtOut = out.join(',');
    }

    function splitLoop(s, sep) {
      let t = '';
      for (const p of s.split(sep)) t += '<' + p + '>';
      return t + '#' + t.length;
    }
    let splitNextOut = '';
    for (let i = 0; i < 120; i++) {
      const out = [];
      for (let k = 0; k < splitSpecs.length; k++) {
        const sp = splitSpecs[k];
        const s = sp[0].slice(sp[1], sp[2]);
        out.push(splitLoop(s, sp[3]));
      }
      splitNextOut = out.join(',');
    }
    // Loose equality against constant strings: non-numeric text equals no number.
    const looseVals = [0, 42, 100, NaN, Infinity, true, false, null, undefined,
      'object', '__proto__', 'NaN', '', '0', { toString() { return 'object'; } }];
    const looseExtra = [{ valueOf() { return 'object'; } },
      { toString() { return '42'; } }, 0n, 10n, Symbol('s'), -0, -1.5, 1e21, -0];
    const looseThrower = { toString() { throw new Error('loose-throw'); } };
    function looseOne(x) {
      return (x == 'object' ? '1' : '0') + (x != '__proto__' ? '1' : '0')
        + (x == 'NaN' ? '1' : '0') + (x == '' ? '1' : '0')
        + (x == '0' ? '1' : '0') + (x == ' 42 ' ? '1' : '0')
        + (x == '1e2' ? '1' : '0') + (x == 'Infinity' ? '1' : '0')
        + ('object' == x ? '1' : '0') + ('__proto__' != x ? '1' : '0')
        + (x == 'undefined' ? '1' : '0') + (x == 'length' ? '1' : '0');
    }
    function looseVar(x) {
      const a = 'object';
      const b = '__proto__';
      const c = 'NaN';
      const d = 'div';
      return (x == a ? '1' : '0') + (x != b ? '1' : '0')
        + (x == c ? '1' : '0') + (x == d ? '1' : '0');
    }
    function looseWarm(x) {
      return (x == 'object' ? '1' : '0') + (x != 'object' ? '1' : '0')
        + (x == 'NaN' ? '1' : '0') + (x != 'NaN' ? '1' : '0');
    }
    let looseOut = '';
    for (let i = 0; i < 200; i++) {
      const out = [];
      for (let j = 0; j < looseVals.length; j++) {
        out.push(looseOne(looseVals[j]), looseVar(looseVals[j]));
      }
      for (let j = 0; j < looseExtra.length; j++) {
        out.push(looseOne(looseExtra[j]), looseVar(looseExtra[j]));
      }
      looseOut = out.join(',');
    }
    let looseWarmOut = '';
    for (let i = 0; i < 300; i++) {
      looseWarmOut = looseWarm(i % 5 ? 'object' : i + 1);
    }
    looseWarmOut += ',' + looseWarm({ toString() { return 'object'; } })
      + ',' + looseWarm({ valueOf() { return '__proto__'; } });
    try {
      looseWarmOut += ',' + looseWarm(looseThrower);
    } catch (e) {
      looseWarmOut += ',' + e.message;
    }
    caseSliceOut + '#' + numSliceOut + '#' + intSliceOut + '#' + floatSliceOut + '#'
      + splitAtOut + '#' + splitNextOut + '#' + looseOut + '#' + looseWarmOut`,
};
