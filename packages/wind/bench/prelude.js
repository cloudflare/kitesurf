// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runs before every workload, on Wind and on V8: the parts of a browser shell that JetStream needs.
/* oxlint-disable no-unused-vars -- The workloads use these names. */

var self = globalThis;
var performance = {
  now: __now,
  mark: function (name) {
    return { name: name };
  },
  measure: function () {},
  timeOrigin: 0,
};
var console = {
  log: function () {},
  debug: function () {},
  info: function () {},
  warn: function () {},
  error: function () {},
  trace: function () {},
  assert: function (condition, message) {
    if (!condition) throw new Error("Assertion failed: " + message);
  },
};
var JetStream = {
  preload: {},
  isInBrowser: false,
  isD8: false,
  getString: async function (path) {
    return __readText(path);
  },
  getBinary: async function (path) {
    var text = __readBytes(path);
    var bytes = new Int8Array(text.length);
    for (var i = 0; i < bytes.length; i++) bytes[i] = text.charCodeAt(i);
    return bytes;
  },
};

// Timers fire in order and never wait: the driver calls __tick until none is left.
var __timers = [];
var __timerId = 0;
var setTimeout = function (callback) {
  var args = Array.prototype.slice.call(arguments, 2);
  __timers.push({ id: ++__timerId, callback: callback, args: args });
  return __timerId;
};
var clearTimeout = function (id) {
  __timers = __timers.filter(function (timer) {
    return timer.id !== id;
  });
};
function __tick() {
  var timer = __timers.shift();
  if (timer) timer.callback.apply(undefined, timer.args);
  __print(JSON.stringify({ timers: __timers.length }));
}
