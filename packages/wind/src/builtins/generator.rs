// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterator helpers, generator suspension records, and async generator states.

use crate::error::{ErrorKind, JsError};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::Vm;

use super::err;

pub use crate::heap::GeneratorState;

pub(crate) const GENERATOR_PROTO_GLOBAL: &str = "__ksGeneratorProto";

const ITERATOR_PRELUDE: &str = r#"(function() {
  function isObject(v) {
    return v !== null && (typeof v === "object" || typeof v === "function");
  }
  function isCallable(v) {
    return typeof v === "function";
  }
  function Iterator() {
    throw new TypeError("Iterator is an abstract constructor");
  }
  var proto = {};
  Object.defineProperty(proto, "constructor", {
    value: Iterator, writable: true, configurable: true
  });
  Object.defineProperty(proto, Symbol.iterator, {
    value: function() { return this; },
    writable: true, configurable: true
  });
  Iterator.prototype = proto;
  var generatorProto = Object.create(proto);
  function makeIter(nextFn) {
    var it = Object.create(proto);
    it.next = nextFn;
    it.__ks_iter = true;
    return it;
  }
  function receiver(value) {
    if (!isObject(value) || !isCallable(value.next)) {
      throw new TypeError("Iterator helper requires an iterator");
    }
    return value;
  }
  function step(iter) {
    var result = iter.next();
    if (!isObject(result)) {
      throw new TypeError("iterator result is not an object");
    }
    return { value: result.value, done: !!result.done };
  }
  function close(iter) {
    if (isObject(iter) && isCallable(iter.return)) { iter.return(); }
  }
  function doneResult() {
    return { value: undefined, done: true };
  }
  function toLimit(value) {
    var n = typeof value === "number" ? value : Number(value);
    if (n !== n || n <= 0) { return 0; }
    if (n === Infinity) { return 2147483647; }
    return Math.floor(n);
  }
  Iterator.from = function(value) {
    if (isObject(value) && value.__ks_iter) { return value; }
    if (isObject(value) && isCallable(value.next)) {
      var source = value;
      var wrapper = makeIter(function() { return step(source); });
      if (isCallable(source.return)) {
        wrapper.return = function() { return source.return(); };
      }
      return wrapper;
    }
    if (Array.isArray(value)) {
      var index = 0;
      return makeIter(function() {
        if (index >= value.length) { return doneResult(); }
        var item = value[index];
        index = index + 1;
        return { value: item, done: false };
      });
    }
    if (typeof value === "string") {
      var position = 0;
      return makeIter(function() {
        if (position >= value.length) { return doneResult(); }
        var ch = value.slice(position, position + 1);
        position = position + 1;
        return { value: ch, done: false };
      });
    }
    throw new TypeError("Iterator.from requires an iterable or iterator");
  };
  proto.map = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.map callback is not callable");
    }
    var source = receiver(this);
    var counter = 0;
    return makeIter(function() {
      var r = step(source);
      if (r.done) { return doneResult(); }
      var item = callback(r.value, counter);
      counter = counter + 1;
      return { value: item, done: false };
    });
  };
  proto.filter = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.filter callback is not callable");
    }
    var source = receiver(this);
    var counter = 0;
    return makeIter(function() {
      while (true) {
        var r = step(source);
        if (r.done) { return doneResult(); }
        var keep = callback(r.value, counter);
        counter = counter + 1;
        if (keep) { return { value: r.value, done: false }; }
      }
    });
  };
  proto.take = function(limit) {
    var source = receiver(this);
    var left = toLimit(limit);
    return makeIter(function() {
      if (left === 0) {
        close(source);
        return doneResult();
      }
      var r = step(source);
      if (r.done) { return doneResult(); }
      left = left - 1;
      return { value: r.value, done: false };
    });
  };
  proto.drop = function(limit) {
    var source = receiver(this);
    var left = toLimit(limit);
    return makeIter(function() {
      while (left > 0) {
        var skipped = step(source);
        if (skipped.done) { return doneResult(); }
        left = left - 1;
      }
      var r = step(source);
      if (r.done) { return doneResult(); }
      return { value: r.value, done: false };
    });
  };
  proto.flatMap = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.flatMap callback is not callable");
    }
    var source = receiver(this);
    var counter = 0;
    var inner = null;
    return makeIter(function() {
      while (true) {
        if (inner !== null) {
          var ir = step(inner);
          if (!ir.done) { return { value: ir.value, done: false }; }
          inner = null;
        }
        var r = step(source);
        if (r.done) { return doneResult(); }
        var mapped = callback(r.value, counter);
        counter = counter + 1;
        inner = Iterator.from(mapped);
      }
    });
  };
  proto.reduce = function(callback, initial) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.reduce callback is not callable");
    }
    var source = receiver(this);
    var index = 0;
    var accumulator;
    if (arguments.length > 1) {
      accumulator = initial;
    } else {
      var first = step(source);
      if (first.done) {
        throw new TypeError("Reduce of empty iterator with no initial value");
      }
      accumulator = first.value;
      index = 1;
    }
    while (true) {
      var r = step(source);
      if (r.done) { return accumulator; }
      accumulator = callback(accumulator, r.value, index);
      index = index + 1;
    }
  };
  proto.toArray = function() {
    var source = receiver(this);
    var values = [];
    while (true) {
      var r = step(source);
      if (r.done) { return values; }
      values.push(r.value);
    }
  };
  proto.forEach = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.forEach callback is not callable");
    }
    var source = receiver(this);
    var index = 0;
    while (true) {
      var r = step(source);
      if (r.done) { return undefined; }
      callback(r.value, index);
      index = index + 1;
    }
  };
  proto.some = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.some callback is not callable");
    }
    var source = receiver(this);
    var index = 0;
    while (true) {
      var r = step(source);
      if (r.done) { return false; }
      var found = callback(r.value, index);
      index = index + 1;
      if (found) { close(source); return true; }
    }
  };
  proto.every = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.every callback is not callable");
    }
    var source = receiver(this);
    var index = 0;
    while (true) {
      var r = step(source);
      if (r.done) { return true; }
      var keep = callback(r.value, index);
      index = index + 1;
      if (!keep) { close(source); return false; }
    }
  };
  proto.find = function(callback) {
    if (!isCallable(callback)) {
      throw new TypeError("Iterator.find callback is not callable");
    }
    var source = receiver(this);
    var index = 0;
    while (true) {
      var r = step(source);
      if (r.done) { return undefined; }
      if (callback(r.value, index)) { close(source); return r.value; }
      index = index + 1;
    }
  };
  return [Iterator, proto, generatorProto];
})()"#;

/// Async generator suspension state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AsyncGeneratorState {
    #[default]
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

/// Outcome requested from the VM by a generator resume helper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratorAction {
    Run,
    Done(Value),
    Raise(Value),
}

macro_rules! suspension_record {
    ($name:ident, $state:ident, $label:literal) => {
        #[derive(Clone, Debug, Default)]
        pub struct $name {
            pub state: $state,
            pub saved: Vec<Value>,
            pub awaiting: Option<Value>,
        }
        impl $name {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn is_done(&self) -> bool {
                self.state == $state::Completed
            }
            pub fn next(&mut self, sent: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Completed => Ok(GeneratorAction::Done(Value::UNDEFINED)),
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(sent);
                        Ok(GeneratorAction::Run)
                    }
                }
            }
            pub fn r#return(&mut self, value: Value) -> Result<GeneratorAction, JsError> {
                if self.state == $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    ));
                }
                self.state = $state::Completed;
                Ok(GeneratorAction::Done(value))
            }
            pub fn throw(&mut self, error: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::Completed => {
                        self.state = $state::Completed;
                        Ok(GeneratorAction::Raise(error))
                    }
                    $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(error);
                        Ok(GeneratorAction::Raise(error))
                    }
                }
            }
            pub fn yield_value(&mut self, value: Value) -> Result<Value, JsError> {
                if self.state != $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is not executing"),
                    ));
                }
                self.state = $state::SuspendedYield;
                self.saved.push(value);
                Ok(value)
            }
            pub fn complete(&mut self, value: Value) -> GeneratorAction {
                self.state = $state::Completed;
                GeneratorAction::Done(value)
            }
        }
    };
}

suspension_record!(GeneratorRecord, GeneratorState, "Generator");
suspension_record!(AsyncGeneratorRecord, AsyncGeneratorState, "AsyncGenerator");

/// Installs `Iterator`, `Iterator.from`, and ES2025 iterator helpers.
pub fn install_iterator_builtins(vm: &mut Vm, _realm: &mut Realm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let result = vm
        .eval_source(ITERATOR_PRELUDE, &mut host)
        .expect("iterator prelude compiles");
    vm.root_temp(result);
    let iterator = crate::vm::get_element(vm, &mut host, result, Value::from_i32(0))
        .expect("iterator prelude constructor");
    vm.root_temp(iterator);
    let proto = crate::vm::get_element(vm, &mut host, result, Value::from_i32(1))
        .expect("iterator prelude prototype");
    vm.root_temp(proto);
    let generator_proto = crate::vm::get_element(vm, &mut host, result, Value::from_i32(2))
        .expect("generator prototype");
    vm.root_temp(generator_proto);
    let iterator_atom = vm.atoms.intern("Iterator");
    vm.declare_global(iterator_atom, iterator, true);
    let generator_proto_atom = vm.atoms.intern(GENERATOR_PROTO_GLOBAL);
    vm.declare_global(generator_proto_atom, generator_proto, true);
    vm.install_generator_methods(&mut host, generator_proto)
        .expect("generator prototype methods");
    vm.exit_roots(base);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::R;
    use crate::realm::Realm;
    use crate::vm::ops;

    fn make_realm() -> Realm {
        let mut realm = Realm::new().expect("realm");
        let mut vm = std::mem::take(&mut realm.vm);
        install_iterator_builtins(&mut vm, &mut realm);
        realm.vm = vm;
        realm
    }

    fn eval_js(realm: &mut Realm, src: &str) -> R<String> {
        let mut host = crate::DefaultHost;
        let value = realm.vm.eval_source(src, &mut host)?;
        let text = ops::to_string_value(&mut realm.vm, value)?;
        let id = text
            .as_string()
            .ok_or_else(|| err(ErrorKind::TypeError, "no string"))?;
        Ok(realm.vm.heap.strings.to_rust_string_lossy(id))
    }

    #[test]
    fn iterator_helpers_transform_and_terminate_arrays() {
        let mut realm = make_realm();
        let src = r#"
            Iterator.from([1, 2, 3, 4])
              .filter(function(x) { return x % 2 === 0; })
              .map(function(x, i) { return x * 10 + i; })
              .take(1)
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("map"), "20");
        let pipeline = r#"
            Iterator.from([1, 2, 3, 4, 5])
              .drop(2)
              .take(2)
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, pipeline).expect("drop"), "3,4");
        let flat = r#"
            Iterator.from([1, 2])
              .flatMap(function(x) { return [x, x * 10]; })
              .toArray()
              .join(",");
        "#;
        assert_eq!(eval_js(&mut realm, flat).expect("flatMap"), "1,10,2,20");
        let reduce = r#"
            Iterator.from([1, 2, 3]).reduce(function(acc, x, i) {
              return acc + x * (i + 1);
            }, 0);
        "#;
        assert_eq!(eval_js(&mut realm, reduce).expect("reduce"), "14");
        let string_iter = r#"
            Iterator.from("abc").map(function(ch) { return ch + "!"; }).toArray().join("");
        "#;
        assert_eq!(eval_js(&mut realm, string_iter).expect("string"), "a!b!c!");
    }

    #[test]
    fn iterator_predicates_short_circuit_and_close_sources() {
        let mut realm = make_realm();
        let src = r#"
            var closed = false;
            var source = {
              i: 0,
              next: function() { this.i = this.i + 1; return { value: this.i, done: this.i > 5 }; },
              return: function() { closed = true; return { value: undefined, done: true }; }
            };
            var found = Iterator.from(source).find(function(x) { return x > 2; });
            [found, closed].join(",");
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("find"), "3,true");
        let checks = r#"
            var seen = [];
            var some = Iterator.from([1, 2, 3, 4]).some(function(x) {
              seen.push(x); return x === 2;
            });
            var every = Iterator.from([2, 4, 5, 6]).every(function(x) {
              return x % 2 === 0;
            });
            var forEachCount = 0;
            Iterator.from([1, 2, 3]).forEach(function(x, i) {
              forEachCount = forEachCount + x + i;
            });
            [some, seen.join(""), every, forEachCount].join(",");
        "#;
        assert_eq!(
            eval_js(&mut realm, checks).expect("checks"),
            "true,12,false,9"
        );
        let neg = r#"
            var bad = false;
            try { Iterator.from(42); } catch (e) { bad = e.name === "TypeError"; }
            bad;
        "#;
        assert_eq!(eval_js(&mut realm, neg).expect("neg"), "true");
    }

    #[test]
    fn generators_start_suspended_and_inherit_iterator_helpers() {
        let mut realm = make_realm();
        let empty = r#"
            var ran = false;
            function* g() { ran = true; }
            var it = g();
            var ranBeforeNext = ran;
            var result = it.next();
            [
              ranBeforeNext === false,
              ran === true,
              result.value === undefined,
              result.done,
              typeof it.next,
              Object.getOwnPropertyNames(it).length,
              it.hasOwnProperty("next"),
              Object.getPrototypeOf(it) === g.prototype,
              Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(it))) === Iterator.prototype
            ].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, empty).expect("empty generator"),
            "true|true|true|true|function|0|false|true|true"
        );
        let helpers = r#"
            function* nums() { yield 1; yield 2; yield 3; }
            var taken = nums().take(2).toArray().join(",");
            var mapped = nums().map(function(x) { return x * 10; }).toArray().join(",");
            taken + "|" + mapped;
        "#;
        assert_eq!(
            eval_js(&mut realm, helpers).expect("iterator helpers"),
            "1,2|10,20,30"
        );
        let resume = r#"
            function* ids(a, b) {
              var x = yield a;
              yield x + b;
              return 9;
            }
            var gen = ids(1, 2);
            var first = gen.next();
            var second = gen.next(10);
            var third = gen.next();
            [first.value, first.done, second.value, second.done, third.value, third.done].join(":");
        "#;
        assert_eq!(
            eval_js(&mut realm, resume).expect("resume"),
            "1:false:12:false:9:true"
        );
    }

    #[test]
    fn generator_array_iterator_override_does_not_recurse() {
        let mut realm = make_realm();
        let src = r#"
            var original = Array.prototype[Symbol.iterator];
            Array.prototype[Symbol.iterator] = function*() { yield 1; };
            var [a] = [1];
            Array.prototype[Symbol.iterator] = original;
            a;
        "#;
        assert_eq!(eval_js(&mut realm, src).expect("array override"), "1");
    }

    #[test]
    fn callable_proxy_routes_through_apply_trap() {
        let mut realm = make_realm();
        let src = r#"
            var seen = [];
            var target = function(x) { return x + 1; };
            var proxy = new Proxy(target, {
              apply: function(t, thisArg, args) {
                seen.push(t === target);
                seen.push(args[0]);
                return 40 + args[0];
              }
            });
            var direct = proxy(2);
            var fallbackProxy = new Proxy(function(x) { return x * 2; }, {});
            var fallback = fallbackProxy(21);
            [direct, fallback, seen.join(":")].join("|");
        "#;
        assert_eq!(
            eval_js(&mut realm, src).expect("proxy apply"),
            "42|42|true:2"
        );
    }

    #[test]
    fn generator_suspension_records_track_state_transitions() {
        let sent = Value::from_i32(5);
        let mut record = GeneratorRecord::new();
        assert!(!record.is_done());
        assert_eq!(record.state, GeneratorState::SuspendedStart);
        assert_eq!(record.next(sent).expect("start"), GeneratorAction::Run);
        assert_eq!(record.state, GeneratorState::Executing);
        assert_eq!(record.yield_value(sent).expect("yield"), sent);
        assert_eq!(record.state, GeneratorState::SuspendedYield);
        assert_eq!(
            record.next(Value::UNDEFINED).expect("resume"),
            GeneratorAction::Run
        );
        assert_eq!(record.complete(sent), GeneratorAction::Done(sent));
        assert!(record.is_done());
        assert_eq!(
            record.next(sent).expect("done"),
            GeneratorAction::Done(Value::UNDEFINED)
        );
        assert_eq!(
            record.throw(sent).expect("throw-done"),
            GeneratorAction::Raise(sent)
        );
        let executing = GeneratorRecord {
            state: GeneratorState::Executing,
            saved: Vec::new(),
            awaiting: None,
        };
        let mut running = executing;
        assert_eq!(
            running.next(sent).expect_err("running").kind,
            ErrorKind::TypeError
        );
        let mut fresh = GeneratorRecord::new();
        assert_eq!(
            fresh.r#return(sent).expect("return"),
            GeneratorAction::Done(sent)
        );
        assert_eq!(fresh.state, GeneratorState::Completed);
        let mut yielded = GeneratorRecord::new();
        yielded.next(sent).expect("start");
        yielded.yield_value(sent).expect("yield");
        assert_eq!(
            yielded.throw(sent).expect("throw"),
            GeneratorAction::Raise(sent)
        );
        assert_eq!(yielded.state, GeneratorState::Executing);
    }

    #[test]
    fn async_generator_records_match_suspension_transitions() {
        let sent = Value::from_i32(9);
        let mut record = AsyncGeneratorRecord::new();
        assert_eq!(record.state, AsyncGeneratorState::SuspendedStart);
        assert_eq!(record.next(sent).expect("start"), GeneratorAction::Run);
        assert_eq!(record.yield_value(sent).expect("yield"), sent);
        assert_eq!(record.state, AsyncGeneratorState::SuspendedYield);
        assert_eq!(
            record.r#return(sent).expect("return"),
            GeneratorAction::Done(sent)
        );
        assert!(record.is_done());
        let mut throwing = AsyncGeneratorRecord {
            state: AsyncGeneratorState::SuspendedStart,
            saved: Vec::new(),
            awaiting: Some(sent),
        };
        assert_eq!(
            throwing.throw(sent).expect("throw"),
            GeneratorAction::Raise(sent)
        );
        assert_eq!(throwing.state, AsyncGeneratorState::Completed);
        let mut yielding = AsyncGeneratorRecord::new();
        yielding.next(sent).expect("start");
        yielding.yield_value(sent).expect("yield");
        assert_eq!(
            yielding.next(Value::UNDEFINED).expect("resume"),
            GeneratorAction::Run
        );
        assert_eq!(yielding.complete(sent), GeneratorAction::Done(sent));
    }
}
