// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fields, methods, an array, a call that is not inlined, and text beyond ASCII: é, 語, 😀.

function Counter(step) {
  this.step = step;
  this.total = 0;
}
Counter.prototype.add = function (value) {
  this.total = (this.total + value * this.step) & 0xffff;
};

var values = [];
for (var i = 0; i < 1000; i++) values.push((i * 7) % 101);
var counters = [new Counter(1), new Counter(3)];

function sum(list) {
  var total = 0;
  for (var i = 0; i < list.length; i++) total += list[i];
  return total;
}

function addAll(list, counter) {
  for (var i = 0; i < list.length; i++) counter.add(list[i]);
  return counter.total;
}

// The comparison calls it.
// oxlint-disable-next-line no-unused-vars
function run() {
  counters[0].total = 0;
  counters[1].total = 0;
  return [sum(values), addAll(values, counters[0]), addAll(values, counters[1])];
}
