// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Makes the content of the microbenchmark pages. The same seed always gives the same content.

import { crc32, deflateSync } from "node:zlib";

const WORDS =
  "time year people way day thing world life hand part child eye place work week case point company number group problem fact market price order news travel music health design cloud network account product service offer review recipe garden football weather science history culture report".split(
    " ",
  );

/** A generator with a fixed sequence.
 * @returns {{int: (max: number) => number, pick: (list: string[]) => string,
 * words: (count: number) => string}} */
export function random(seed) {
  let state = seed >>> 0 || 1;
  const next = () => {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return (state >>> 0) / 2 ** 32;
  };
  const int = (max) => Math.floor(next() * max);
  const pick = (list) => list[int(list.length)];
  const words = (count) => Array.from({ length: count }, () => pick(WORDS)).join(" ");
  return { int, pick, words };
}

const times = (count, make) => Array.from({ length: count }, (_, i) => make(i)).join("\n");

/** @type {Record<string, (count: number, other?: number) => string>} */
export const html = {
  /** @returns {string} */
  article(count, seed = 1) {
    const r = random(seed);
    return times(
      count,
      (i) => `<article class="post c${i % 40}" id="post-${i}" data-id="${i}">
<h2 class="title"><a href="/post/${i}?ref=home&amp;n=${i}">${r.words(6)}</a></h2>
<p class="lead">${r.words(18)}, <b>${r.words(2)}</b> ${r.words(12)} <em>${r.words(3)}</em>.</p>
<p>${r.words(30)} &mdash; <a href="#n${i}" title="${r.words(3)}">${r.words(2)}</a> ${r.words(20)}</p>
<ul class="tags"><li>${r.words(1)}</li><li class="hot">${r.words(1)}</li><li>${r.words(1)}</li></ul>
</article>`,
    );
  },
  /** @returns {string} */
  cards(count, seed = 2) {
    const r = random(seed);
    return `<div class="grid">${times(
      count,
      (i) => `<div class="card c${i % 40}">
<div class="media"><span class="badge">${i}%</span></div><div class="body"><h3>${r.words(4)}</h3>
<div class="row"><span class="price">${i},99</span><button type="button" class="btn btn-${i % 5}"
aria-label="${r.words(2)}">${r.words(2)}</button></div></div></div>`,
    )}</div>`;
  },
  /** @returns {string} */
  table(rows, columns = 8) {
    const r = random(3);
    const cells = (tag) => times(columns, () => `<${tag}>${r.words(2)}</${tag}>`);
    return `<table><thead><tr>${cells("th")}</tr></thead><tbody>${times(rows, () => `<tr>${cells("td")}</tr>`)}</tbody></table>`;
  },
  /** @returns {string} */
  form(count) {
    const r = random(4);
    return `<form action="/send" method="post">${times(
      count,
      (i) => `<fieldset><legend>${r.words(2)}</legend>
<label for="f${i}">${r.words(2)}</label><input id="f${i}" name="f${i}" value="${r.words(2)}" required>
<input type="checkbox" name="c${i}" checked><input type="radio" name="r${i % 9}" value="${i}">
<select name="s${i}">${times(6, (n) => `<option value="${n}">${r.words(1)}</option>`)}</select>
<textarea name="t${i}" rows="2">${r.words(8)}</textarea><button>${r.words(1)}</button></fieldset>`,
    )}</form>`;
  },
  /** @returns {string} */
  menu(depth, width) {
    const r = random(5);
    const level = (left) =>
      `<ul>${times(width, () => `<li><a href="/${r.words(1)}">${r.words(2)}</a>${left ? level(left - 1) : ""}</li>`)}</ul>`;
    return `<nav>${level(depth)}</nav>`;
  },
  /** @returns {string} */
  messy(count) {
    const r = random(6);
    return times(
      count,
      (i) => `<p>${r.words(4)}<p>${r.words(3)}<b><i>${r.words(2)}</b> x</i>
<!-- ${r.words(8)} --><table><tr><td>${r.words(2)}<td>${i}</table><font color=red>&lt;&nbsp;&copy;&#8364;&hellip;</font>
<li>${r.words(2)}<li>${r.words(2)}<br/><noscript><img src="/t.gif?${i}"></noscript><svg width="9" height="9"><path d="M0 0h9v9z"/></svg>`,
    );
  },
  /** @returns {string} */
  scripts(count) {
    const text =
      "Привет мир новости сегодня|新聞の見出しと天気予報です|أخبار العالم اليوم والطقس|오늘의 뉴스와 날씨|हिन्दी में आज के समाचार|ข่าววันนี้และอากาศ|🙂🎉👍🏽👨‍👩‍👧|Ελληνικά νέα σήμερα|חדשות היום".split(
        "|",
      );
    return times(
      count,
      (i) => `<p lang="xx">${text[i % text.length]} ${i} ${text[(i + 3) % text.length]}</p>`,
    );
  },
  /** @returns {string} */
  icons(count) {
    return times(
      count,
      (
        i,
      ) => `<svg viewBox="0 0 24 24" width="24" height="24" class="icon"><defs><linearGradient id="g${i}"><stop offset="0" stop-color="#f80"/><stop offset="1" stop-color="#08f"/></linearGradient></defs>
<g fill="url(#g${i})" transform="rotate(${i} 12 12)"><path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm-2 15l-5-5 1.41-1.41L10 14.17l7.59-7.59L19 8l-9 9z"/><circle cx="12" cy="12" r="3"/><rect x="2" y="2" width="4" height="4" rx="1"/></g></svg>`,
    );
  },
};

/** @type {{utilities: (count: number) => string} & Record<string, any>} */
export const css = {
  base: `*{box-sizing:border-box}body{margin:0;font:16px/1.5 Arial,sans-serif;color:#222}
a{color:#06c;text-decoration:none}.grid{display:grid;grid-template-columns:repeat(4,1fr);gap:16px}
.card{display:flex;flex-direction:column;border:1px solid #ddd;border-radius:8px;overflow:hidden}
.row{display:flex;justify-content:space-between;align-items:center;flex-wrap:wrap}.media{height:80px;position:relative}
.badge{position:absolute;top:4px;right:4px;padding:2px 6px}.tags{display:flex;list-style:none;padding:0}
.tags li{margin-right:8px}.post{max-width:720px;margin:0 auto 24px}.title:hover a{color:red}`,
  /** @returns {string} */
  utilities(count) {
    const r = random(7);
    const make = [
      (i) => `.m-${i}{margin:${i % 60}px ${r.int(9)}rem auto 0;padding:calc(${i % 9}px + 1em)}`,
      (i) =>
        `.t-${i}{font-size:${10 + (i % 30)}px;line-height:1.${i % 9};letter-spacing:.0${i % 9}em;font-weight:${100 * (1 + (i % 9))}}`,
      (i) =>
        `.b-${i}{background:linear-gradient(${i % 360}deg,rgba(${i % 255},9,80,.5),#0${(i % 90) + 10} 40%) no-repeat 50%/cover;border:${i % 4}px solid hsl(${i % 360} 50% 50%)}`,
      (i) =>
        `.s-${i}:hover>.x-${i}::before{content:"\\201C";box-shadow:0 ${i % 9}px 9px -2px rgb(0 0 0/.${i % 9}),inset 0 0 1px red;transform:translate3d(0,${i % 99}%,0) scale(1.1)}`,
      (i) =>
        `.g-${i}{display:grid;grid-template:auto 1fr/repeat(auto-fill,minmax(${i % 300}px,1fr));gap:${i % 30}px;grid-area:a${i}}`,
      (i) =>
        `.f-${i}{flex:1 0 ${i % 99}%;order:${i % 9};align-self:center;transition:opacity .${i % 9}s ease-in-out,transform 1s cubic-bezier(.2,.8,.2,1)}`,
      (i) =>
        `@media (min-width:${i % 1400}px) and (max-width:9999px){.md-${i}{display:none!important;width:${i % 100}%}}`,
      (i) =>
        `.a-${i} .b:not(.c):nth-child(${1 + (i % 5)}n+1),.d-${i}~input[type="text"]:focus{outline:0;color:var(--c-${i % 50},#fff);filter:blur(${i % 9}px)}`,
      (i) =>
        `@keyframes k-${i}{0%{opacity:0;transform:none}50%{opacity:.5}to{opacity:1;transform:rotate(${i}deg)}}`,
      (i) =>
        `@supports (display:grid){.u-${i}{inset:0 auto auto 0;clip-path:circle(${i % 50}%);mask-size:cover;-webkit-line-clamp:3;aspect-ratio:16/9}}`,
    ];
    return times(count, (i) => make[i % make.length](i));
  },
  matching: `:root{${times(50, (i) => `--c-${i}:#${100 + i}`)}}
${times(
  40,
  (
    i,
  ) => `.c${i}>.body h3,.c${i} p:first-of-type+p a[title]{color:var(--c-${i});padding:${i % 5}px;background:rgba(0,0,0,.0${i % 9})}
.grid .card.c${i}:nth-child(3n+${i % 3}) .btn-${i % 5}:not(:disabled){border-radius:${i}px;margin:${i % 7}px;font-weight:${i % 2 ? 700 : 400}}
article:is(.c${i},.z${i}) li:last-child::after{content:"${i}";opacity:.${i % 9};text-transform:uppercase}`,
)}`,
  visual: `.card{background:linear-gradient(45deg,#fff,#eef 40%,#ddf);box-shadow:0 4px 12px rgba(0,0,0,.2);transform:rotate(.5deg)}
.media{background:radial-gradient(circle at 30% 30%,#f80,#08f)}.badge{border-radius:50%;opacity:.8;background:#fff}
.btn{border:2px dashed #06c;border-radius:16px;text-shadow:1px 1px 2px #999}h3{text-decoration:underline wavy red}
.body{clip-path:inset(1px round 6px);filter:brightness(1.05)}`,
  motion: `@keyframes in{from{opacity:0;transform:translateY(20px)}to{opacity:1;transform:none}}
@keyframes hue{0%{background-color:red;width:50%}to{background-color:#00f;width:90%}}
.card{animation:in .4s ease both}.media{animation:hue 1s linear infinite alternate}
.btn{transition:all .2s ease-in-out;color:red;padding:4px}.on .btn{color:blue;padding:12px;margin-left:8px}`,
  columns: `.post{float:left;width:33%;margin:0 -1px 9px 0}.tags{clear:both;position:sticky;top:0}
.lead{column-count:2;text-align:justify;hyphens:auto}.title{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.post:nth-child(3n){position:relative;left:4px;z-index:2;display:inline-block;vertical-align:middle}`,
};

/** A library as bundlers write them: many small modules, classes, closures and minified names.
 * @returns {string} */
export function library(modules, seed = 8) {
  const r = random(seed);
  const module = (i) => `${i}:function(e,t,n){"use strict";n.r(t);n.d(t,{a:()=>u${i},b:()=>C${i}});
var o=n(${Math.max(0, i - 1)}),s="${r.words(4)}",l=/^(?:\\w+-)?(${r.words(1)}|${r.words(1)})(\\d{2,4})?$/gi;/* ${r.words(6)} */
function u${i}(e,t){if(void 0===t&&(t={}),!e)return null;for(var n=arguments.length,r=new Array(n>2?n-2:0),i=2;i<n;i++)r[i-2]=arguments[i];return e.k?t.x=e.k*${i}+.5:t.y=[e,...r].map((e=>\`\${e}-${i}\`)).join(s),t}
class C${i}{#p=${i};static make(e){return new this(e)}constructor({id:e=${i},...t}={}){this.id=e;this.rest=t}get value(){return this.#p}async load(e){try{const t=await e;return t?.data??[]}catch(e){if(e instanceof TypeError)throw e;return null}finally{this.done=!0}}*[Symbol.iterator](){for(const e of[1,2,3])yield e*this.#p}}
switch(${i % 7}){case 0:case 1:t.kind="${r.words(1)}";break;default:t.kind=typeof o}t.map={"${r.words(1)}-${i}":${i},[s]:!0,fn(){return u${i}(this,{a:1})},esc:"\\u00e9\\n\\"q\\""};var c=function(){return l.test(s)?o:new C${i}}();t.c=c}`;
  const body = Array.from({ length: modules }, (_, i) => module(i)).join(",\n");
  return `/*! library ${seed} */!function(e){var t={};function n(r){var i=t[r];if(i)return i.exports;var o=t[r]={exports:{}};return e[r].call(o.exports,o,o.exports,n),o.exports}n.r=e=>{Object.defineProperty(e,"__esModule",{value:!0})},n.d=(e,t)=>{for(var r in t)Object.defineProperty(e,r,{enumerable:!0,get:t[r]})};for(var r=0;r<${modules};r++)n(r);(self.libs=self.libs||[]).push(n)}({\n${body}\n});\nvar lib${seed}Ready=1,lib${seed}Name="lib";function lib${seed}Get(){return lib${seed}Name}\n`;
}

/** A PNG with a pattern, as large as a photo in an article. @returns {Buffer} */
export function png(width, height) {
  const r = random(9);
  const rows = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0, at = 0; y < height; y++) {
    rows[at++] = 0;
    for (let x = 0; x < width; x++) {
      rows[at++] = (x * 3 + r.int(6)) & 255;
      rows[at++] = (y * 2 + r.int(6)) & 255;
      rows[at++] = (x ^ y) & 255;
      rows[at++] = x > width / 2 ? 255 : 160;
    }
  }
  const chunk = (type, data) => {
    const head = Buffer.alloc(8);
    head.writeUInt32BE(data.length);
    head.write(type, 4, "latin1");
    const tail = Buffer.alloc(4);
    tail.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])));
    return Buffer.concat([head, data, tail]);
  };
  const size = Buffer.alloc(13);
  size.writeUInt32BE(width);
  size.writeUInt32BE(height, 4);
  size.set([8, 6, 0, 0, 0], 8);
  const signature = Buffer.from("\x89PNG\r\n\x1a\n", "latin1");
  const data = [
    chunk("IHDR", size),
    chunk("IDAT", deflateSync(rows)),
    chunk("IEND", Buffer.alloc(0)),
  ];
  return Buffer.concat([signature, ...data]);
}
