// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  var __extends = function (d, b) {
    for (var p in b) if (Object.prototype.hasOwnProperty.call(b, p)) d[p] = b[p];
    function T() {
      this.constructor = d;
    }
    T.prototype = b.prototype;
    d.prototype = new T();
  };
  var _assign = function (t) {
    for (var i = 1, n = arguments.length; i < n; i++) {
      var s = arguments[i];
      for (var p in s) if (Object.prototype.hasOwnProperty.call(s, p)) t[p] = s[p];
    }
    return t;
  };
  function _defineProperties(t, props) {
    for (var i = 0; i < props.length; i++) {
      var d = props[i];
      d.enumerable = d.enumerable || false;
      d.configurable = true;
      if ("value" in d) d.writable = true;
      Object.defineProperty(t, d.key, d);
    }
  }
  function _createClass(C, protoProps) {
    _defineProperties(C.prototype, protoProps);
    return C;
  }
  function _classCallCheck(o, C) {
    if (!(o instanceof C)) throw new TypeError("Cannot call a class as a function");
  }
  function _rest(s, e) {
    var t = {};
    for (var p in s)
      if (Object.prototype.hasOwnProperty.call(s, p) && e.indexOf(p) < 0) t[p] = s[p];
    return t;
  }
  function _toArray(a) {
    if (Array.isArray(a)) {
      for (var i = 0, b = new Array(a.length); i < a.length; i++) b[i] = a[i];
      return b;
    }
    return Array.from(a);
  }
  var Point = (function () {
    function Point(x) {
      _classCallCheck(this, Point);
      this.x = x;
    }
    return _createClass(Point, [
      {
        key: "get",
        value: function () {
          return this.x;
        },
      },
    ]);
  })();
  var list = [1, 2, 3, 4, 5, 6],
    user = { id: 1, name: "Ann", email: "a@b.c", age: 4 };
  function gen(body) {
    var s = { label: 0, sent: undefined };
    return {
      next: function (v) {
        s.sent = v;
        var op = body(s);
        return { value: op[1], done: op[0] === 2 };
      },
    };
  }
  var modules = {
    1: function (m, e, req) {
      req.d(e, {
        a: function () {
          return x;
        },
      });
      var x = req(2).b + 1;
    },
    2: function (m, e, req) {
      req.r(e);
      e.b = 41;
    },
  };
  return {
    compiled__assign_helper: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = _assign({}, user, { age: i });
        }
        return r;
      };
    })(),
    compiled__rest_helper: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = _rest(user, ["id"]);
        }
        return r;
      };
    })(),
    compiled__to_array_helper: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = _toArray(list).concat([i]);
        }
        return r;
      };
    })(),
    compiled__new_checked_class: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Point(i);
        }
        return r;
      };
    })(),
    compiled__checked_class_method: (() => {
      let r;
      var p = new Point(3);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = p.get();
        }
        return r;
      };
    })(),
    compiled__create_class: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = _createClass(function X() {}, [
            { key: "a", value: function () {} },
            {
              key: "b",
              get: function () {
                return 1;
              },
            },
          ]);
        }
        return r;
      };
    })(),
    compiled__extends_helper: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          function D() {}
          __extends(D, Point);
          r = D;
        }
        return r;
      };
    })(),
    compiled__void_0_default: (() => {
      let r;
      function f(a, b) {
        if (b === void 0) {
          b = 2;
        }
        return a + b;
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f(i);
        }
        return r;
      };
    })(),
    compiled__optional_chain: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          var _a, _b;
          r =
            (_b = (_a = user) === null || _a === void 0 ? void 0 : _a.name) !== null &&
            _b !== void 0
              ? _b
              : "x";
        }
        return r;
      };
    })(),
    compiled__apply_arguments: (() => {
      let r;
      function g(a, b) {
        return a + b;
      }
      function f() {
        return g.apply(this, arguments);
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f(1, i);
        }
        return r;
      };
    })(),
    compiled__comma_and_short_circuit: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          var m = i & 3,
            t;
          (m && ((t = 1), (t += m)), (r = !m ? 0 : t));
        }
        return r;
      };
    })(),
    compiled__indexed_for_loop: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          for (var k = 0, l = list.length, s = 0; k < l; k++) {
            var x = list[k];
            s += x;
          }
          r = s;
        }
        return r;
      };
    })(),
    compiled__for_of_helper: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          for (var _i = 0, _l = list, s = 0; _i < _l.length; _i++) {
            var x = _l[_i];
            s += x;
          }
          r = s;
        }
        return r;
      };
    })(),
    compiled__generator_state_machine: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          var it = gen(function (s) {
            switch (s.label) {
              case 0:
                s.label = 1;
                return [4, i];
              case 1:
                s.label = 2;
                return [4, 2];
              default:
                return [2, 3];
            }
          });
          while (!(r = it.next()).done);
        }
        return r;
      };
    })(),
    compiled__enum: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          var E;
          (function (E) {
            E[(E["A"] = 0)] = "A";
            E[(E["B"] = 1)] = "B";
          })(E || (E = {}));
          r = E;
        }
        return r;
      };
    })(),
    compiled__module_runtime: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          var cache = {};
          function req(id) {
            if (cache[id]) return cache[id].exports;
            var m = (cache[id] = { exports: {} });
            modules[id](m, m.exports, req);
            return m.exports;
          }
          req.d = function (e, d) {
            for (var k in d) Object.defineProperty(e, k, { enumerable: true, get: d[k] });
          };
          req.r = function (e) {
            Object.defineProperty(e, "__esModule", { value: true });
          };
          r = req(1).a;
        }
        return r;
      };
    })(),
    compiled__indirect_import_call: (() => {
      let r;
      var lib = {
        add: function (a, b) {
          return a + b;
        },
      };
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = (0, lib.add)(i, 1);
        }
        return r;
      };
    })(),
    compiled__concat_class_string: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = "btn " + (i & 1 ? "on " : "") + "btn-" + (i & 7);
        }
        return r;
      };
    })(),
  };
})();
