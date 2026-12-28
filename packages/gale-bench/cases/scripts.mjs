// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Scripts for the correctness checks. Each warms its functions up, so that they are compiled, and
// then changes something. A pair is a script and what to read after its microtasks ran.

import { boaCases } from "../../../scripts/hotpath/boa-cases.mjs";
import { newCases } from "./more-scripts.mjs";

/** Cases in which Wind itself differs from V8, and why. Compiled code must do what Wind does. */
export const windDiffers = {};

export const cases = {
  "outer loop trip count":
    "function f(n){let t=0.5;for(let i=0;i<n;i++)t=t+1;return t} f(10); f(200000)",
  "int overflow mid-loop":
    "function s(n){let t=0;for(let i=0;i<n;i++)t+=i;return t} s(10); s(100000)",
  "param type changes":
    "function f(a,n){let t=0;for(let i=0;i<n;i++)t=t+a;return t} f(1,9000); f(0.5,9000)",
  "string argument":
    "function f(a,n){let t=0;for(let i=0;i<n;i++)t=t+a;return t} f(1,9000); f('x',3)",
  "missing argument": "function f(n,a){let t=0;for(let i=0;i<n;i++)t=t+a;return t} f(9000,1); f(5)",
  "negative zero": "function f(a,n){let t=a;for(let i=0;i<n;i++)t=t*1;return t} 1/f(-0,9000)",
  NaN: "function f(a,n){let t=a;for(let i=0;i<n;i++)t=t*2-t*2;return t} f(1e308,9000)",
  "two loops":
    "function f(n){let a=0,b=1.5;for(let i=0;i<n;i++)a+=i;for(let j=n;j>0;j--)b=b/1.0001+j;return a+b} f(9000)",
  "nested, early return":
    "function f(n){for(let i=0;i<n;i++){let k=0;while(k<n){if(i*k>5000)return i*1000+k;k++}}return -1} f(3); f(9000)",
  "nested, continue":
    "function f(n){let t=0;for(let i=0;i<n;i++){for(let j=0;j<50;j++){if(j<i)continue;t+=j}}return t} f(6000)",
  properties:
    "function P(x,y){this.x=x;this.y=y} function sum(p){return p.x+p.y} var t=0; for(let i=0;i<500;i++){t+=sum(new P(i,1))} t+=sum({y:3,x:4}); t+=sum({x:1,get y(){return 100}}); t",
  "add properties":
    "function mk(i){var o={a:i};o.b=i+1;o.c=o.a+o.b;return o} var t=0; for(let i=0;i<500;i++)t+=mk(i).c; Object.defineProperty(Object.prototype,'b',{set(v){this.hidden=v},get(){return 7},configurable:true}); var o=mk(1); var r=[t,o.c,o.hidden,Object.keys(o).join()].join(); delete Object.prototype.b; r+mk(1).c",
  "many properties":
    "function N(i){this.a=i;this.b=1;this.c=2;this.d=3;this.e=4;this.f=5;this.g=6;this.h=7;this.i=8;this.j=9;this.k=10;this.l=11;this.m=null} function s(n){return n.a+n.b+n.c+n.d+n.e+n.f+n.g+n.h+n.i+n.j+n.k+n.l} var t=0; for(let i=0;i<300;i++){var n=new N(i); n.j=n.j+1; t+=s(n)} t+'|'+Object.keys(new N(1)).join()",
  "literal with many":
    "function mk(i){return {a:i,b:1,c:2,d:3,e:4,f:5,g:6,h:7,i:8,j:9,k:i}} var t=0; for(let i=0;i<300;i++){var o=mk(i);t+=o.a+o.i+o.j+o.k} t",
  "prototype methods":
    "function A(){this.n=1} A.prototype.inc=function(d){this.n+=d;return this}; A.prototype.get=function(){return this.n}; var a=new A; for(let i=0;i<500;i++)a.inc(2); var r=a.get(); A.prototype.inc=function(d){this.n-=d;return this}; for(let i=0;i<10;i++)a.inc(1); a.inc=function(){return {get(){return 'own'}}}; r+','+a.get()+','+a.inc().get()",
  polymorphic:
    "function g(o){return o.v} var os=[{v:1},{a:1,v:2},{a:1,b:2,v:3},{z:0}]; var t=''; for(let i=0;i<400;i++)t+=g(os[i%4]); t.length+t.slice(0,40)+g({q:1,v:9})+g(Object.create({v:'p'}))+g('str')+g(5)",
  "polymorphic writes":
    "function s(o,v){o.v=v} var os=[{v:1},{a:1,v:2},{a:1,b:2,v:3}]; for(let i=0;i<400;i++)s(os[i%3],i); s(os[0],'x'); var f=Object.freeze({v:1}); s(f,2); JSON.stringify(os)+f.v",
  closures:
    "function mk(){var c=0;return {inc(){c++;return c},get(){return c}}} var a=mk(),b=mk(); for(let i=0;i<300;i++){a.inc(); if(i%3==0)b.inc()} a.get()+','+b.get()",
  "single closure state":
    "var m=(function(){var c=0,last=null;function bump(x){c+=x;last=x;return c}function peek(){return c+':'+last}return {bump,peek}})(); var t=0; for(let i=0;i<500;i++)t+=m.bump(i&3); t+m.peek()",
  "captured loop variable":
    "function f(n){var fs=[];for(let i=0;i<n;i++){fs.push(()=>i*2)}var t=0;for(let i=0;i<n;i++)t+=fs[i]();return t} var r=0; for(let k=0;k<20;k++)r+=f(20); r",
  "captured parameter":
    "function f(a,b){var g=()=>a+b; a=a+1; return g()} var t=0; for(let i=0;i<300;i++)t+=f(i,2); t",
  "replaced function":
    "function a(x){return x+1} function b(x){return a(x)*2} var t=0; for(let i=0;i<300;i++)t+=b(i); a=function(x){return x+100}; t+','+b(1)",
  "replaced inner function":
    "var api=(function(){let h=(x)=>x+1; function run(x){return h(x)*2} function swap(f){h=f} return {run,swap}})(); var t=0; for(let i=0;i<300;i++)t+=api.run(i); api.swap(x=>-x); t+=api.run(5); api.swap(Math.abs); t+','+api.run(-7)",
  "throw and catch":
    "function t(x){if(x>5)throw new Error('big '+x);return x} function c(x){try{return t(x)}catch(e){return e.message}} var o=[]; for(let i=0;i<300;i++)o.push(c(i%8)); o.slice(0,9).join()+o.length",
  finally:
    "var log=0; function w(f,x){try{return f(x)}finally{log++}} function id(x){if(x===7)throw 'seven';return x} var t=0; for(let i=0;i<300;i++){try{t+=w(id,i%9)}catch(e){t+=e.length}} t+','+log",
  "throw through frames":
    "function a(x){return b(x)+1} function b(x){return c(x)+1} function c(x){if(x%50===49)throw {x};return x} var t=0; for(let i=0;i<300;i++){try{t+=a(i)}catch(e){t-=e.x}} t",
  "type error in callee":
    "function g(o){return o.a.b} function h(o){return g(o)+1} var t=0; for(let i=0;i<200;i++)t+=h({a:{b:i}}); try{h({})}catch(e){t+=e.name} t",
  recursion: "function fib(n){return n<2?n:fib(n-1)+fib(n-2)} fib(20)",
  "deep recursion": "function d(n){return n===0?0:1+d(n-1)} d(10); d(5000)+','+d(200)",
  "deep recursion with catch":
    "function d(n){return 1+d(n+1)} d.x=1; function s(n){return n?s(n-1):0} for(let i=0;i<50;i++)s(20); var r; try{d(0)}catch(e){r=e.name} r+s(100)",
  "mutual recursion":
    "function ev(n){return n===0?true:od(n-1)} function od(n){return n===0?false:ev(n-1)} var t=''; for(let i=0;i<100;i++)t+=ev(i)?1:0; t",
  arrays:
    "function s(a){var t=0;for(var i=0;i<a.length;i++)t+=a[i].v;return t} var a=[]; for(let i=0;i<50;i++)a.push({v:i}); var r=0; for(let k=0;k<50;k++)r+=s(a); a.push({v:0.5}); r+=s(a); delete a[3]; try{s(a)}catch(e){r+=e.name} r",
  "array kinds":
    "function l(a){return a.length} function at(a,i){return a[i]} var as=[[1,2,3],[1.5,2.5],['a',{}],[]]; var o=[]; for(let i=0;i<200;i++){o.push(l(as[i%4]));o.push(at(as[2],i%2)===as[2][i%2])} o.push(at([7,8],1),at([7,8],5),at('xyz',1),l('four'),l({length:9})); o.join()",
  "elements by name":
    "function get(o,k){return o[k]} function set(o,k,v){o[k]=v} var o={}; for(let i=0;i<300;i++){set(o,'k'+i%7,i)} var t=0; for(let i=0;i<300;i++)t+=get(o,'k'+i%7); t+=','+get(o,'none')+get(o,'toString').name+get([1,2],'length')+get([1,2],0); set(o,'0',5); set(o,'__proto__',{z:1}); t+get(o,0)+o.z+Object.keys(o)",
  "for in":
    "function c(o){var t='';for(var k in o){if(Object.prototype.hasOwnProperty.call(o,k))t+=k+o[k]}return t} var r=''; for(let i=0;i<200;i++)r=c({a:i,b:2}); r+c(Object.create({p:1},{q:{value:2,enumerable:true}}))+c([5,6])+c('hi')+c(null)",
  "for of":
    "function s(a){let t=0;for(const x of a)t+=x;return t} let r=0; for(let i=0;i<200;i++)r+=s([1,2,i]); r+s(new Set([1,2]))+s((function*(){yield 5;yield 6})())",
  "for of with break":
    "function f(a,m){for(const [k,v] of a){if(v>m)return k}return null} var a=[['a',1],['b',5],['c',9]]; var o=''; for(let i=0;i<200;i++)o=f(a,i%10); o+f(a,0)+f(a,4)+f(a,99)",
  switch:
    "function k(x){switch(x){case 1:return 'one';case 'a':return 'A';case null:return 'null';case undefined:return 'undef';default:return typeof x}} var o=[]; for(let i=0;i<300;i++)o.push(k([1,'a',null,undefined,2,{}][i%6])); o.push(k(NaN),k(1.5),k(()=>1),k('b'),k(Symbol()),k(5n)); o.slice(0,6).join()+o.slice(-6).join()",
  typeof:
    "function q(x){return typeof x==='function'?1:typeof x==='object'&&x!==null?2:typeof x==='string'?3:typeof x==='number'?4:typeof x} var o=[]; for(let i=0;i<300;i++)o.push(q([q,{},'s',1,null,undefined][i%6])); o.push(q(Math.max),q(class{}),q(true),q(Symbol()),q(1n),q([])); o.slice(0,6).join()+o.slice(-6).join()",
  "typeof kept across calls":
    "var n=0; function f(x){var t=typeof x; other(x); return t+typeof x+t} function other(x){n++; return {x}} var r=''; for(let i=0;i<300;i++)r=f(i%2?'s':{}); r+n",
  comparisons:
    "function c(a,b){return [a===b,a!==b,a==b,a!=b,a<b,a<=b,a>b,a>=b].map(Number).join('')} var vs=[0,-0,1,1.5,NaN,'1','a',null,undefined,true,1n]; var o=[]; for(let i=0;i<40;i++)c(i,i+1); for(const a of vs)for(const b of vs)o.push(c(a,b)); o.join()",
  "string equality":
    "function e(a,b){return a===b} var x='ab',o=0; for(let i=0;i<300;i++){o+=e('a'+(i%2?'b':'c'),x)} o+','+e('ab','a'+'b')+e(x.slice(0,1)+'b',x)+e('',x)+e('é1','é'+1)",
  logic:
    "function l(a,b,c){return a&&b||c} function m(a){return !a} function n(a){return a?.x??'none'} var o=[]; for(let i=0;i<200;i++){l(i,i%2,'z')} for(const v of [0,1,'','a',null,undefined,NaN,{},[],false,true,0n,1n,-0,{x:0},{x:null}])o.push(l(v,1,2),m(v),n(v)); o.join()",
  bits: "function h(a,b){return [(a&b),(a|b),(a^b),(a<<b),(a>>b),(a>>>b),(~a),a&31,a|0,a>>>0,a>>>1,a<<31].join()} var o=[]; for(let i=0;i<200;i++)h(i,3); o.push(h(-1,0),h(1.9,2),h(4294967295,1),h('7',1),h(null,33),h(-5,31)); o.join('|')",
  "bits typed":
    "function h(l){return l&-l} function k(a,b){return (a&b)!==0&&(a|0)===a} var t=0; for(let i=1;i<300;i++){t+=h(i);t+=k(i,4)?1:0} t+','+h(-2147483648)+h(2**31)+k(-1,1)+k(1.5,1)",
  arithmetic:
    "function a(x,y){return x+y} function s(x,y){return x-y} function m(x,y){return x*y} function d(x,y){return x/y} function r(x,y){return x%y} var o=[]; for(let i=1;i<200;i++){a(i,i);s(i,1);m(i,2);d(i,2);r(i,3)} o.push(a(2147483647,1),s(-2147483648,1),m(65536,65536),d(6,3),r(7,3),r(-7,3),r(7,0),m(-1,0),1/m(-1,0),a('a',1),a(1,'b'),a(null,1),a(undefined,1),s('5',2),a({},1),d(1,0),a(0.1,0.2),a(1.5,0.5),r(5.5,2)); o.join()",
  increments:
    "function f(o){o.n++;o.n+=2;--o.n;return o.n} var o={n:0}; for(let i=0;i<300;i++)f(o); var p={n:2147483646}; f(p);f(p); var q={n:'5'}; f(q); var u=1.5; for(let i=0;i<10;i++)u++; o.n+','+p.n+','+q.n+','+u",
  "whole doubles":
    "function h(x){return x/2} function k(x){var y=x/2;return [y,y===3,y|0,{[y]:1}].map(String).join()+JSON.stringify([y])} for(let i=0;i<100;i++){h(i);k(i)} k(6)+k(7)+k(-0)+Object.is(k(6),k(6))",
  "object is":
    "function eq(a,b){return Object.is(a,b)} var o=[]; for(let i=0;i<200;i++)eq({},i); for(const [a,b] of [[0,-0],[NaN,NaN],['a','a'],['ab','a'+'b'.slice(0)],[1,1.0],[null,undefined],[eq,eq],[{}, {}],[1n,1n]])o.push(eq(a,b)); o.join()",
  "shallow equal":
    "function eq(a,b){if(Object.is(a,b))return true;if(typeof a!=='object'||a===null||typeof b!=='object'||b===null)return false;var k=Object.keys(a),l=Object.keys(b);if(k.length!==l.length)return false;for(var i=0;i<k.length;i++){var n=k[i];if(!Object.prototype.hasOwnProperty.call(b,n)||!Object.is(a[n],b[n]))return false}return true} var o=[]; for(let i=0;i<300;i++)o.push(eq({a:1,b:i},{a:1,b:i&~1})); o.push(eq({a:1},{b:1}),eq({},{}),eq({a:NaN},{a:NaN}),eq([1],[1]),eq([1],[2]),eq(null,{}),eq({a:undefined},{b:undefined}),eq({1:2},{1:2})); o.filter(Boolean).length+','+o.slice(-8).join()",
  "has own replaced":
    "var h=Object.prototype.hasOwnProperty; function f(o,k){return h.call(o,k)} var t=0; for(let i=0;i<300;i++)t+=f({a:1},i%2?'a':'b')?1:0; h=function(){return 'mine'}; t+','+f({},'a')",
  "in operator":
    "function i(k,o){return k in o} var t=0; for(let n=0;n<200;n++)t+=i(n%2?'a':'b',{a:1})?1:0; t+','+i('toString',{})+i('0',[1])+i('length',[])+i(1,[1])+i('x',Object.create({x:1}))+i('has',new Proxy({}, {has(){return true}}))",
  "constructor returns object":
    "function C(x){this.x=x;if(x>250)return {x:'other'}} var t=''; for(let i=0;i<300;i++)t=new C(i).x; t+(new C(1) instanceof C)+(new C(1).x)",
  "constructor prototype change":
    "function C(){this.a=1} C.prototype.v='old'; var t=''; for(let i=0;i<300;i++)t=new C().v; var o=new C; C.prototype={v:'new'}; t+new C().v+o.v+(new C instanceof C)+(o instanceof C)",
  class:
    "class A{constructor(x){this.x=x}get(){return this.x}static of(x){return new A(x)}} class B extends A{constructor(x){super(x+1);this.y=1}get(){return super.get()+this.y}} var t=0; for(let i=0;i<300;i++)t+=A.of(i).get()+new B(i).get(); try{A(1)}catch(e){t+=e.name} t",
  "arguments and rest":
    "function a(){return arguments.length+(arguments[0]||0)} function r(x,...y){return x+y.length} function d(x,y=5,{z}={z:1}){return x+y+z} var t=0; for(let i=0;i<200;i++)t+=a(i,1)+r(1,2,3)+d(i); t+d(1,2,{z:3})",
  "extra and missing arguments":
    "function f(a,b,c){var x;return [a,b,c,x].join()} function g(){return f(1)+f(1,2,3,4,5)} var o; for(let i=0;i<200;i++)o=g(); o",
  "sloppy this":
    "function t(){return this===globalThis} function u(){'use strict';return this} function w(){return typeof this} var o=0; for(let i=0;i<200;i++){o+=t()?1:0;o+=u()===undefined?1:0} o+[t.call(null),t.call(5),u.call(5),w.call('s'),w.call({}),w.call(undefined)].join()",
  "this in arrow":
    "function F(){this.v=3;this.g=()=>this.v} var t=0; for(let i=0;i<200;i++)t+=new F().g(); t",
  "getter on prototype":
    "function P(){} Object.defineProperty(P.prototype,'v',{get(){return this.w*2}}); function r(o){return o.v} var t=0; for(let i=0;i<200;i++){var p=new P;p.w=i;t+=r(p)} t+r({v:1})",
  "delete and dictionaries":
    "function r(o){return o.b} var o={a:1,b:2,c:3}; var t=0; for(let i=0;i<200;i++)t+=r(o); delete o.a; t+=r(o); delete o.b; t+=','+r(o); o.b=9; t+r(o)",
  map: "var m=new Map; function g(k){return m.get(k)} function h(k){return m.has(k)} for(let i=0;i<20;i++)m.set(i,i*2); var t=0; for(let i=0;i<300;i++){t+=g(i%20);t+=h(i%25)?1:0} m.set('a',NaN); t+','+g('a')+g('zz')+h(-0)+g.call(null,1.0); ",
  "map get replaced":
    "var m=new Map([[1,2]]); function g(x,k){return x.get(k)} var t=0; for(let i=0;i<200;i++)t+=g(m,1); t+=g({get(){return 'fake'}},1); class M extends Map{get(){return 'sub'}} t+=g(new M,1); t",
  "templates and concat":
    "function f(a,b){return `${a}-${b}`+a+b} var r=''; for(let i=0;i<200;i++)r=f(i,'x'); r+f(null,1.5)+f({toString(){return 'O'}},[1,2])",
  "builtin callbacks":
    "function f(a){return a.map(x=>x*2).filter(x=>x>4).reduce((s,x)=>s+x,0)} var t=0; for(let i=0;i<200;i++)t+=f([1,2,3,i]); t",
  "sort callback throws":
    "function s(a){try{return a.sort((x,y)=>{if(x===9)throw 'nine';return x-y}).join()}catch(e){return e}} var r; for(let i=0;i<100;i++)r=s([3,1,2]); r+s([9,1])",
  "gc while compiled":
    "function mk(i){return {i:i,s:'v'+i,a:[i]}} function run(n){var keep=[];for(var i=0;i<n;i++){var o=mk(i);if(i%100===0)keep.push(o)}var t=0;for(var i=0;i<keep.length;i++)t+=keep[i].i+keep[i].s.length+keep[i].a[0];return t} run(100); run(60000)",
  "gc with nested frames":
    "function leaf(n){var x=null;for(var i=0;i<n;i++)x={p:x&&x.p===undefined?x:null,i};return x.i} function mid(o,n){var h={k:'k'+n};var r=leaf(n);return o.name+h.k+r} var r=''; for(let i=0;i<30;i++)r=mid({name:'n'+i},3000); r",
  "linked list":
    "function N(v,n){this.v=v;this.next=n} function build(n){var h=null;for(var i=0;i<n;i++)h=new N(i,h);return h} function sum(h){for(var t=0;h!==null;h=h.next)t+=h.v;return t} var t=0; for(let i=0;i<30;i++)t+=sum(build(i*10)); t",
  "tree walk":
    "function T(d){this.child=null;this.sibling=null;this.ret=null;this.d=d} function mk(d,w){var t=new T(d);if(d>0){var p=null;for(var i=0;i<w;i++){var c=mk(d-1,w);c.ret=t;if(p)p.sibling=c;else t.child=c;p=c}}return t} function walk(root){var n=root,c=0;for(;;){c+=n.d;if(n.child!==null){n=n.child;continue}while(n.sibling===null){if(n.ret===null||n===root)return c;n=n.ret;if(n===root)return c}n=n.sibling}} var r=0; for(let i=0;i<5;i++)r+=walk(mk(4,3)); r",
  "do while and labels":
    "function f(n){var c=0;outer:for(var i=0;i<n;i++){var j=0;do{if(j===i)continue outer;if(i===7)break outer;c+=j;j++}while(j<5)}return c} var t=0; for(let i=0;i<50;i++)t+=f(i); t",
  "comma in conditions":
    "function f(a){var i=0,s=0;while(i<a.length&&(s+=a[i],s<50))i++;return i+s} var t=0; for(let i=0;i<100;i++)t+=f([i,20,30,40]); t",
  "null checks":
    "function f(o){return o===null?0:o===undefined?1:o.x===null?2:o.x} var t=0; for(let i=0;i<200;i++)t+=f([null,undefined,{x:null},{x:7}][i%4]); t",
  "nullish equality":
    "function f(x){return x==null} function g(x){return x!=null&&x.y!=null} var t=0; for(let i=0;i<200;i++){t+=f([null,undefined,0,''][i%4])?1:0;t+=g([null,{y:0},{y:null}][i%3])?1:0} t",
  "same object under two names":
    "function f(a,b){a.v=1;b.v=2;var r=a.v;b.w=3;return r+a.w} var t=0; for(let i=0;i<200;i++){var o={v:0,w:0};t+=f({v:0,w:0},{v:0,w:0});t+=f(o,o)*1000} t",
  "shape change under alias":
    "function f(a,b){var x=a.v;b.extra=5;a.v=x+1;return a.v+(a.extra||0)} var t=0; for(let i=0;i<200;i++){t+=f({v:1},{v:2});var o={v:3};t+=f(o,o)*1000} t",
  "effect between reads":
    "var o={v:1}; function change(){o.v++} function f(){var a=o.v;change();return a*1000+o.v} var t=0; for(let i=0;i<200;i++)t+=f(); t",
  "getter in the middle":
    "var n=0,o={get v(){n++;return n}}; function f(p){return p.v+p.v*10} for(let i=0;i<200;i++)f({v:1}); f(o)+','+n",
  valueOf:
    "function a(x,y){return x+y} function l(x,y){return x<y} var c=0,o={valueOf(){c++;return 5}}; for(let i=0;i<200;i++){a(i,1);l(i,1)} a(o,1)+','+l(o,6)+','+c",
  "generators and async":
    "function* g(n){for(let i=0;i<n;i++)yield i} function s(n){let t=0;for(const x of g(n))t+=x;return t} var t=0; for(let i=0;i<50;i++)t+=s(i); t",
  "global changes":
    "var G=1; function f(){return G+1} var t=0; for(let i=0;i<200;i++)t+=f(); G='s'; t+f()+(globalThis.G=5,f())",
  undeclared:
    "function f(x){return x?undeclared:1} var t=0; for(let i=0;i<100;i++)t+=f(0); try{f(1)}catch(e){t+=e.name} globalThis.undeclared=4; t+f(1)",
  "let in dead zone":
    "function f(x){if(x)return y;let y=1;return y} var t=0; for(let i=0;i<100;i++)t+=f(0); try{f(1)}catch(e){t+=e.name} t",
  "error stack survives":
    "function a(){return new Error('m')} function b(){return a()} var e; for(let i=0;i<100;i++)e=b(); e.message+(typeof e.stack)",
  "array destructuring":
    "function f([a,b],{c,d=4}){return a+b+c+d} var t=0; for(let i=0;i<200;i++)t+=f([i,1],{c:2}); t+f('xy',{c:1,d:null})",
  spread:
    "function f(a,b){return [...a,...b].length+Math.max(...a)+Object.keys({...a,...b}).length} var t=0; for(let i=0;i<100;i++)t+=f([1,i],[3]); t",
  "keys and has own on odd objects":
    "function ks(o){var k=Object.keys(o),t='';for(var i=0;i<k.length;i++)t+=k[i]+(Object.prototype.hasOwnProperty.call(o,k[i])?1:0)+o[k[i]];return t+k.length} var r=''; for(let i=0;i<200;i++)r=ks({a:i,b:2}); var f=function nm(){}; f.a=1; f.b=2; r+=ks(f)+ks({a:1,b:2,7:3})+ks(Object.assign([4,5],{a:1}))+ks('xy')+ks(Object.create({z:1},{q:{value:1}})); function h(o,k){return Object.prototype.hasOwnProperty.call(o,k)} for(let i=0;i<200;i++)h({a:1,b:2},'name'); r+h(f,'name')+h(f,'a')+h(new Error('m'),'message')+h([],'length')",
  "keys escape":
    "function k(o){var a=Object.keys(o);a.push('more');return a} function l(o){var a=Object.keys(o),b=a;return a===b&&a!==Object.keys(o)&&[a].length+a.length} function m(o,c){var a=Object.keys(o);if(c)a=[1];return a.length+String(a)} function n(o){var a=Object.keys(o);if(a.length>2)throw a;return a.sort().join()} var r=''; for(let i=0;i<200;i++){r=k({a:1,b:2}).join()+l({a:1})+m({x:1},i%2)+n({c:1,b:2})} try{n({a:1,b:1,c:1})}catch(e){r+=e.join('-')} r+k([7])",
  "array callbacks":
    "function f(a,t){return [a.map((x,i,all)=>x.v*2+i+all.length).join(),a.filter(x=>x.v>t).length,a.some(x=>x.v===3),a.every(x=>x.v<100),a.find(x=>x.v>t)?.v].join(':')+a.forEach(x=>{x.n=(x.n||0)+1})} var a=[1,2,3,4].map(v=>({v})); var r=''; for(let i=0;i<200;i++)r=f(a,2); r+a[0].n+[1,,3].map(x=>x+1).join()+[1,2,3].filter(function(){return this.k},{k:1}).length+(()=>{try{[1,2].map(x=>{if(x>1)throw 'stop';return x})}catch(e){return e}})()",
  "array changes under a callback":
    "function g(a,c){return a.map(c).join()} var r; for(let i=0;i<200;i++)r=g([{v:1},{v:2}],o=>o.v); var b=[{v:1},{v:2},{v:3}]; r+=g(b,o=>{b.length=2;return o.v}); b=[{v:1},{v:2}]; r+=g(b,o=>{b.push({v:9});return b.length}); class S extends Array{} r+=(S.from([{v:4}]).map(o=>o) instanceof S)+g([{v:1}],o=>{gc=[];for(let i=0;i<3000;i++)gc.push({i});return gc.length}); var gc; r",
  "callback collects":
    "function g(a){return a.map(o=>{var x=null;for(let i=0;i<4000;i++)x={i,x:null};return {s:'n'+o.v+x.i}}).map(o=>o.s).join()} var r; for(let i=0;i<30;i++)r=g([{v:1},{v:2},{v:3},{v:i}]); r",
  getters:
    "var ns={}; [['a',1],['b',2]].forEach(([k,v])=>Object.defineProperty(ns,k,{get:()=>v,enumerable:true})); function f(){return ns.a+ns.b} var t=0; for(let i=0;i<300;i++)t+=f(); class G{constructor(v){this.v=v}get d(){return this.v*2}get bad(){throw 'bad'+this.v}} function h(g){return g.d} for(let i=0;i<300;i++)t+=h(new G(i)); function b(g){try{return g.bad}catch(e){return e}} var s; for(let i=0;i<300;i++)s=b(new G(i)); Object.defineProperty(G.prototype,'d',{get(){return 'new'}}); t+s+h(new G(1))+h({d:'own'})",
  "several closures":
    "function mk(e){function a(x){return e?x+1:x-1}function b(x){return a(x)*2}function c(xs){let t=0;for(let i=0;i<xs.length;i++)t+=b(xs[i]);return t}return c} var p=mk(true),q=mk(false); var r=0; for(let i=0;i<300;i++)r+=p([1,2,i])-q([1,i]); var z=mk(null); r+','+z([5])",
  "several closures that throw":
    "function mk(e){function a(x){if(x===e)throw 'hit'+e;return x}function b(x){return a(x)+e}return function(x){try{return b(x)}catch(m){return m}}} var p=mk(3),q=mk(4); var r=''; for(let i=0;i<300;i++)r=p(i%5)+','+q(i%5); r+p(3)+q(4)",
  "string characters":
    "function f(s,n){var o='';for(var i=0;i<n;i++)o+=s[i];return o} var r; for(let i=0;i<200;i++)r=f('abc',3); r+f('é😀',3)+f('ab',4)",
  "for in with changes":
    "function f(o,m){var t='';for(var k in o){t+=k;if(m===1&&k==='a'){delete o.b;o.z=1}if(m===2&&k==='b')break;if(m===3&&k==='c')throw t;for(var j in {x:1,y:2})t+=j+o[k]}return t} var r=''; for(let i=0;i<300;i++)r=f({a:i,b:2,c:3},0); for(const m of [1,2,3]){try{r+='|'+f({a:1,b:2,c:3},m)}catch(e){r+='!'+e}} function P(){this.own=1} P.prototype.inh=2; r+f(new P,0)+f([7,8],0)+f({},0)+f(null,0)+f('ab',0)",
  "for in that calls and collects":
    "function g(k,v){var x=null;for(let i=0;i<500;i++)x={k,i,x:null};return k+v+x.i} function f(o){var t='';for(var k in o)t+=g(k,o[k]);return t} var r; for(let i=0;i<100;i++)r=f({a:i,b:{},c:'s'}); r",
  "for in under try":
    "function g(k){if(k==='bad')throw 'no '+k;return k} function f(o){var t='';try{for(var k in o)t+=g(k)}catch(e){t+=e}finally{t+='.'}return t} var r=''; for(let i=0;i<300;i++)r=f({a:1,b:2,c:i}); r+f({a:1,bad:2,c:3})+f({x:1})",
  "string switches":
    "function s(k){switch(k){case 'className':return 1;case 'id':return 2;case 'onClick':case 'onInput':return 3;case 'x':return 4;case '':return 5;case 'é':return 6;case 'ā':return 7;default:return 0}} var ks=['className','id','onClick','onInput','x','','é','ā','none',5,null]; var o=[]; for(let i=0;i<300;i++)o.push(s(ks[i%11])); o=o.slice(0,11); for(const k of ks)o.push(s(typeof k==='string'?k.slice(0,1)+k.slice(1):k),s(('zz'+k).slice(2))); o.join()",
  "string equality with late constants":
    "function a(k){return b(k)} function b(k){return k==='late'?1:0} function c(k,h){var x=k==='early';h&&h();return x+(k==='late2')} var t=0; for(let i=0;i<200;i++){t+=a('la'+(i%2?'te':'x'));t+=c('ear'+'ly'.slice(0),null)} t+=c('la'+'te2',()=>eval(\"var q='late2'\")); t",
  "array concat":
    "function f(a,b){return a.concat(b)} var r; for(let i=0;i<200;i++)r=f([i,'a'],[{}]).length; r+f([1],2).join()+f([],[]).length+f([1,,3],[4]).join('-')+f([1],{length:1,0:9,[Symbol.isConcatSpreadable]:true}).join()+f('s',['t'])+(()=>{class S extends Array{}return f(S.of(1),[2]) instanceof S})()",
  "array stores":
    "function s(a,i,v){a[i]=v;return a} var a=['x',{},null]; for(let i=0;i<300;i++)s(a,i%3,i%2?'q':i); r=a.join(); var r; r+=s([1,2],0,'s').join()+s(['a'],3,'z').length+s(['a',,'c'],1,'b').join()+s({},1,2)[1]; try{(function(){'use strict';s(Object.freeze(['a']),0,'b')})()}catch(e){r+=e.name} r+s(['p'],-1,'neg')[-1]",
  "names on other shapes":
    "function c(a,b){var t='';for(var k in a)t+=k+a[k]+b[k]+b.hasOwnProperty(k);return t} var r; for(let i=0;i<300;i++)r=c({a:1,b:i},{a:2,b:3}); r+c({a:1,b:2},{b:1,a:2})+c({a:1,z:2},{a:1})+c({p:1,q:2,r:3,s:4,t:5,u:6,v:7,w:8,x:9,y:10},{p:0,q:0,r:0,s:0,t:0,u:0,v:0,w:0,x:0,y:'over'})+c({length:1},[7])+c({a:1},Object.create({a:'up',hasOwnProperty:Object.prototype.hasOwnProperty}))",
  "empty string plus":
    "function s(x){return ''+x} function p(x){return x+''} var r=''; for(let i=0;i<300;i++)r=s('k')+p('l'); r+s(5)+p(null)+s({toString(){return 'O'}})+p([1,2])+s(undefined)+p(1.5)",
  "inlined callee under a frame with a handler":
    "function h(e){var r=e.r,o=e.o,c=e.c;for(var a=6;0<a;){var f=31-Math.clz32(a);r[f]=0;o[f]=-1;c[f]!==null&&(c[f]=null);a&=~(1<<f)}return r.join()} function g(x){return x} function f(e,t){var s=h(e),q=0;try{q=g(t)}finally{e.done=1}return s+q+e.done} var z=''; for(let i=0;i<300;i++){z=f({r:['a','b','c'],o:['d','e','f'],c:['g',null,'h']},i)} z",
  "bound and apply":
    "function f(a,b){return this.k+a+b} var g=f.bind({k:1},2); var t=0; for(let i=0;i<200;i++){t+=g(i)+f.call({k:i},1,2)+f.apply({k:1},[2,3])} t",
};
Object.assign(cases, newCases);
for (const c of boaCases) cases["boa " + (c.name ?? c.id ?? Object.keys(cases).length)] = c.source;
// Functions that need more registers than 216 variables leave, and registers that block scopes give
// back.
{
  const n = (k, f) => Array.from({ length: k }, (_, i) => f(i)).join(""),
    args = (k, f) => Array.from({ length: k }, (_, i) => f(i)).join(",");
  cases["many variables, wide call"] =
    `function s(){var t=0;for(var i=0;i<arguments.length;i++)t+=arguments[i]*(i+1);return t} function f(k){${n(300, (i) => `var v${i}=k+${i};`)} return s(${args(60, (i) => `v${i}+s(v${i + 100},v${299 - i})`)})} var z=0;for(let i=0;i<40;i++)z+=f(i);z`;
  cases["many variables, closures"] =
    `function f(k){${n(260, (i) => `let v${i}=k*${i};`)} var fs=[];for(let j=0;j<5;j++){let a=j,b=v3+j;fs.push(()=>a+++b+v255)} v3=1;v255=2;return fs.map(g=>g()+g()).join()+[${args(50, (i) => `v${i * 5}`)}].join("-")} var z="";for(let i=0;i<30;i++)z=f(i);z`;
  cases["many hoisted functions"] =
    `function f(k){${n(240, (i) => `function g${i}(x){return x+${i}+k}`)} return [${args(45, (i) => `g${i * 5}(g${i}(${i}))`)}].join()} var z="";for(let i=0;i<30;i++)z=f(i);z`;
  cases["block registers reused"] =
    `function f(k){var out=[];${n(80, (i) => `{let a=k+${i},b=a*2,c=()=>a+b;const d=[a,b,c()];out.push(d[2]);for(let q of d){let r=q+a;out.push(()=>r)}}`)} return out.map(x=>typeof x==="function"?x():x).join()} var z="";for(let i=0;i<30;i++)z=f(i);z`;
  cases["jump out of captured blocks"] =
    `function f(k){var fs=[];outer:for(let i=0;i<4;i++){let a=i*k;for(let j=0;j<4;j++){let b=a+j;fs.push(()=>a*100+b);if(j===i)continue outer;if(j>2)break outer;try{let c=b;fs.push(()=>c++);if(c%3===1)continue}finally{let e=b;fs.push(()=>-e)}}} switch(k%3){case 0:{let s=k;fs.push(()=>s)}case 1:let t=k+1;fs.push(()=>t);break;default:{class C{[k+"x"](){return k}static y=t2(k)}fs.push(()=>C.y+new C()[k+"x"]())}} return fs.map(g=>g()+"/"+g()).join()} function t2(x){return x*3} var z="";for(let i=0;i<60;i++)z+=f(i).length+f(i%7).slice(0,40);z`;
  cases["generators and blocks"] =
    `function* g(k){${n(230, (i) => `let v${i}=k+${i};`)} for(let i=0;i<3;i++){let x=yield i+v200;{let y=x+1;v${229}=y;yield ()=>y+v229}} return [${args(40, (i) => `v${i}`)}].join()} var z="";for(let i=0;i<20;i++){let it=g(i),r=it.next(),s="";while(!r.done){s+=typeof r.value==="function"?r.value():r.value;r=it.next(i)}z=s+r.value}z`;
  cases["destructuring and catch in blocks"] =
    `function f(o){let r=0;for(const {a,b:[c,d=4],...e} of o){try{if(c>3)throw {m:c};let u=a+c+d;r+=u}catch({m}){let w=m*2;r+=w+Object.keys(e).length}{let u=r;r=(()=>u+1)()}}return r} var z=0;for(let i=0;i<60;i++)z+=f([{a:1,b:[2]},{a:i,b:[i,1],q:1,z:2}]);z`;
}
