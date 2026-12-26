// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WICG Observable and `EventTarget.prototype.when()` bindings.

use wind::host::HostHooks;
use wind::vm::Vm;

use crate::state::install_method;

pub(super) fn install_observable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let global = super::helpers::global_object_id(vm);
    install_method(
        vm,
        host,
        global,
        "__ksPseudoKindAtPoint",
        super::event_core::pseudo_kind_at_point,
    );
    let _ = vm.eval_source(OBSERVABLE_JS, host);
}

const OBSERVABLE_JS: &str = r#"(function(g){
"use strict";

function isObject(v) {
  return v !== null && (typeof v === "object" || typeof v === "function");
}
function isCallable(v) { return typeof v === "function"; }

function reportException(error, line) {
  var message = "";
  try {
    message = error && error.message !== undefined ? String(error.message) : String(error);
  } catch (e) { message = ""; }
  var ln = line ? 1 : 0;
  try {
    if (isCallable(g.ErrorEvent) && isCallable(g.dispatchEvent)) {
      var event = new g.ErrorEvent("error", {
        message: message,
        filename: "",
        lineno: ln,
        colno: ln,
        error: error,
        cancelable: true
      });
      g.dispatchEvent(event);
      return;
    }
  } catch (e) {}
  try { if (isCallable(g.reportError)) g.reportError(error); } catch (e) {}
}

function normalizeObserver(observerOrNext) {
  if (observerOrNext === undefined || observerOrNext === null) return {};
  if (typeof observerOrNext === "function") return { next: observerOrNext };
  if (isObject(observerOrNext)) {
    return {
      next: typeof observerOrNext.next === "function" ? observerOrNext.next : undefined,
      error: typeof observerOrNext.error === "function" ? observerOrNext.error : undefined,
      complete: typeof observerOrNext.complete === "function" ? observerOrNext.complete : undefined
    };
  }
  return {};
}

function Subscriber() {
  throw new TypeError("Illegal constructor");
}
function checkSubscriber(self) {
  if (!(self instanceof Subscriber) || self._teardowns === undefined) {
    throw new TypeError("Illegal invocation");
  }
}
function makeSubscriber() {
  var sub = Object.create(Subscriber.prototype);
  sub._active = true;
  sub._controller = new AbortController();
  sub._teardowns = [];
  sub._observers = [];
  sub._closeKind = "";
  sub._observable = null;
  sub._asyncReport = false;
  return sub;
}
function removeEntry(entry) {
  var producer = entry.producer;
  if (!producer) return;
  var index = producer._observers.indexOf(entry);
  if (index >= 0) producer._observers.splice(index, 1);
}
function createEntry(producer, observer, thisArg, signal, onAbort, holder, active) {
  var entry = {
    active: active,
    observer: observer,
    thisArg: thisArg,
    producer: producer,
    onAbort: onAbort || null,
    signal: signal,
    close: function(reason) { closeEntry(entry, reason); }
  };
  if (holder) holder.entry = entry;
  return entry;
}
function closeProducer(producer, reason, kind) {
  if (!producer._active) return;
  producer._active = false;
  producer._closeKind = kind || "";
  if (producer._observable && producer._observable._producer === producer) {
    producer._observable._producer = null;
  }
  try { producer._controller.abort(reason); } catch (e) {}
  var teardowns = producer._teardowns;
  producer._teardowns = [];
  for (var i = teardowns.length - 1; i >= 0; i--) {
    teardowns[i]();
  }
}
function closeEntry(entry, reason) {
  if (!entry.active) return;
  entry.active = false;
  var producer = entry.producer;
  removeEntry(entry);
  if (producer && producer._active && producer._observers.length === 0) {
    closeProducer(producer, reason, "unsubscribe");
  }
}
function onEntrySignalAbort(entry, reason) {
  if (!entry.active) return;
  entry.active = false;
  var producer = entry.producer;
  removeEntry(entry);
  if (entry.onAbort) {
    try { entry.onAbort(reason); } catch (e) { reportException(e, true); }
  }
  if (producer && producer._active && producer._observers.length === 0) {
    closeProducer(producer, reason, "unsubscribe");
  }
}
function attachSignal(entry, signal) {
  if (!isObject(signal) || typeof signal.addEventListener !== "function") return;
  var listener = function() {
    onEntrySignalAbort(entry, signal.reason);
  };
  try { signal.addEventListener("abort", listener); } catch (e) {}
}
function completeProducer(producer) {
  if (!producer._active) return;
  var entries = producer._observers.slice();
  producer._observers = [];
  closeProducer(producer, undefined, "complete");
  for (var i = 0; i < entries.length; i++) {
    var entry = entries[i];
    if (!entry.active) continue;
    entry.active = false;
    var obs = entry.observer;
    if (obs && typeof obs.complete === "function") {
      try { obs.complete.call(entry.thisArg); } catch (e) { reportException(e, true); }
    }
  }
}
function errorProducer(producer, reason) {
  if (!producer._active) {
    reportException(reason, !producer._asyncReport);
    return;
  }
  var entries = producer._observers.slice();
  producer._observers = [];
  var asyncReport = producer._asyncReport;
  closeProducer(producer, reason, "error");
  if (entries.length === 0) {
    reportException(reason, !asyncReport);
    return;
  }
  for (var i = 0; i < entries.length; i++) {
    var entry = entries[i];
    if (!entry.active) continue;
    entry.active = false;
    var obs = entry.observer;
    if (obs && typeof obs.error === "function") {
      try { obs.error.call(entry.thisArg, reason); } catch (e) { reportException(e, true); }
    } else {
      reportException(reason, !asyncReport);
    }
  }
}
function entryFail(entry, err) {
  if (!entry.active) return;
  entry.active = false;
  var producer = entry.producer;
  removeEntry(entry);
  var obs = entry.observer;
  if (obs && typeof obs.error === "function") {
    try { obs.error.call(entry.thisArg, err); } catch (e) { reportException(e, true); }
  } else {
    reportException(err, true);
  }
  if (producer && producer._active && producer._observers.length === 0) {
    closeProducer(producer, err, "error");
  }
}

Object.defineProperty(Subscriber.prototype, "active", {
  configurable: true,
  enumerable: true,
  get: function() {
    checkSubscriber(this);
    return !!this._active;
  }
});
Object.defineProperty(Subscriber.prototype, "signal", {
  configurable: true,
  enumerable: true,
  get: function() {
    checkSubscriber(this);
    return this._controller.signal;
  }
});
Subscriber.prototype.next = function next(value) {
  checkSubscriber(this);
  if (arguments.length < 1) throw new TypeError("Subscriber.next requires an argument");
  if (!this._active) return;
  var entries = this._observers.slice();
  for (var i = 0; i < entries.length; i++) {
    var entry = entries[i];
    if (!entry.active) continue;
    var obs = entry.observer;
    if (obs && typeof obs.next === "function") {
      try { obs.next.call(entry.thisArg, value); }
      catch (err) { entryFail(entry, err); }
    }
    if (!this._active) break;
  }
};
Subscriber.prototype.error = function error(reason) {
  checkSubscriber(this);
  if (arguments.length < 1) throw new TypeError("Subscriber.error requires an argument");
  errorProducer(this, reason);
};
Subscriber.prototype.complete = function complete() {
  checkSubscriber(this);
  completeProducer(this);
};
Subscriber.prototype.addTeardown = function addTeardown(fn) {
  checkSubscriber(this);
  if (typeof fn !== "function") throw new TypeError("addTeardown requires a function");
  if (!this._active) {
    fn.call(undefined);
    return;
  }
  this._teardowns.push(fn);
};

function Observable(initializer) {
  if (!(this instanceof Observable)) {
    throw new TypeError("Failed to construct 'Observable': Please use the 'new' operator.");
  }
  if (typeof initializer !== "function") {
    throw new TypeError("Failed to construct 'Observable': parameter 1 is not of type 'Function'.");
  }
  this._initializer = initializer;
  this._producer = null;
}

function subscribeInternal(observable, observerOrNext, options, onAbort, holder) {
  var observer = normalizeObserver(observerOrNext);
  var thisArg = (observerOrNext !== null && typeof observerOrNext === "object")
    ? observerOrNext : undefined;
  var signal = undefined;
  if (options !== null && typeof options === "object") signal = options.signal;
  var hasSignal = isObject(signal);
  var outerAborted = hasSignal && !!signal.aborted;
  var outerReason = outerAborted ? signal.reason : undefined;
  var producer = observable._producer;
  if (producer && producer._active) {
    if (outerAborted) {
      if (onAbort) {
        try { onAbort(outerReason); } catch (e) { reportException(e, true); }
      }
      return { active: false, close: function() {}, producer: producer };
    }
    var existingEntry = createEntry(
      producer, observer, thisArg, signal, onAbort, holder, true
    );
    producer._observers.push(existingEntry);
    attachSignal(existingEntry, signal);
    return existingEntry;
  }
  producer = makeSubscriber();
  producer._observable = observable;
  observable._producer = producer;
  var active = !outerAborted;
  if (!active) {
    producer._active = false;
    producer._controller.abort(outerReason);
  }
  var entry = createEntry(producer, observer, thisArg, signal, onAbort, holder, active);
  if (active) {
    producer._observers.push(entry);
    attachSignal(entry, signal);
  }
  try {
    observable._initializer(producer);
  } catch (err) {
    if (producer._active) errorProducer(producer, err);
    else reportException(err, true);
  }
  if (!producer._active && observable._producer === producer) {
    observable._producer = null;
  }
  if (!active && onAbort) {
    try { onAbort(outerReason); } catch (e) { reportException(e, true); }
  }
  return entry;
}

function subscribeToSource(source, subscriber, handlers) {
  return subscribeInternal(source, {
    next: handlers.next && function(value) {
      if (subscriber._active) handlers.next(value);
    },
    error: handlers.error && function(err) {
      if (subscriber._active) handlers.error(err);
    },
    complete: handlers.complete && function() {
      if (subscriber._active) handlers.complete();
    }
  }, { signal: subscriber.signal }, null, null);
}

Observable.prototype.subscribe = function subscribe(observerOrNext, options) {
  subscribeInternal(this, observerOrNext, options, null, null);
  return undefined;
};

function getMethod(value, key) {
  var func = value[key];
  if (func === undefined || func === null) return undefined;
  if (typeof func !== "function") throw new TypeError("The property is not callable.");
  return func;
}

function fromIterable(iterable) {
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var iterator;
    try {
      var method = getMethod(iterable, g.Symbol.iterator);
      if (method === undefined) throw new TypeError("The object is not iterable.");
      iterator = method.call(iterable);
      if (!isObject(iterator)) throw new TypeError("The iterator is not an object.");
    } catch (e) {
      errorProducer(subscriber, e);
      return;
    }
    if (!subscriber._active) return;
    var finished = false;
    function closeIterator(reason) {
      if (finished) return;
      finished = true;
      if (iterator && typeof iterator.return === "function") {
        var result = iterator.return(reason);
        if (!isObject(result)) {
          throw new TypeError("Iterator.return() did not return an Object");
        }
      }
    }
    subscriber.addTeardown(function() {
      closeIterator(subscriber.signal.reason);
    });
    while (subscriber._active && !finished) {
      var result;
      try { result = iterator.next(); }
      catch (e) { finished = true; errorProducer(subscriber, e); return; }
      if (!isObject(result)) {
        finished = true;
        errorProducer(subscriber, new TypeError("Iterator result is not an object"));
        return;
      }
      var done;
      try { done = !!result.done; }
      catch (e) { finished = true; errorProducer(subscriber, e); return; }
      if (done) {
        finished = true;
        completeProducer(subscriber);
        return;
      }
      var value;
      try { value = result.value; }
      catch (e) { finished = true; errorProducer(subscriber, e); return; }
      subscriber.next(value);
    }
  });
}

function fromAsyncIterable(iterable) {
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var iterator;
    try {
      var asyncMethod = getMethod(iterable, g.Symbol.asyncIterator);
      if (asyncMethod !== undefined) {
        iterator = asyncMethod.call(iterable);
      } else {
        var syncMethod = getMethod(iterable, g.Symbol.iterator);
        if (syncMethod === undefined) throw new TypeError("The object is not async iterable.");
        var syncIterator = syncMethod.call(iterable);
        iterator = {
          next: function() { return syncIterator.next(); },
          return: function(reason) {
            return syncIterator.return ? syncIterator.return(reason) : { done: true };
          }
        };
      }
      if (!isObject(iterator)) throw new TypeError("The async iterator is not an object.");
    } catch (e) {
      errorProducer(subscriber, e);
      return;
    }
    if (!subscriber._active) return;
    var finished = false;
    var stopped = false;
    function closeAsync(reason) {
      if (finished || stopped) return;
      stopped = true;
      if (iterator && typeof iterator.return === "function") {
        try { iterator.return(reason); } catch (e) {}
      }
    }
    subscriber.addTeardown(function() {
      closeAsync(subscriber.signal.reason);
    });
    function pull() {
      if (stopped) return;
      var resultPromise;
      try {
        var nextResult = iterator.next();
        resultPromise = Promise.resolve(nextResult);
      } catch (err) {
        resultPromise = Promise.reject(err);
      }
      resultPromise.then(function(result) {
        if (!isObject(result)) throw new TypeError("Iterator result is not an object");
        var done;
        try { done = !!result.done; }
        catch (e) {
          if (subscriber._active) errorProducer(subscriber, e);
          else reportException(e, true);
          return;
        }
        if (done) {
          finished = true;
          if (subscriber._active) completeProducer(subscriber);
          return;
        }
        var value;
        try { value = result.value; }
        catch (e) {
          if (subscriber._active) errorProducer(subscriber, e);
          else reportException(e, true);
          return;
        }
        if (subscriber._active) subscriber.next(value);
        if (!stopped) pull();
      }, function(err) {
        if (subscriber._active) errorProducer(subscriber, err);
        else reportException(err, true);
      });
    }
    pull();
  });
}

function fromPromise(promise) {
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    Promise.resolve(promise).then(function(value) {
      if (!subscriber._active) return;
      subscriber.next(value);
      if (subscriber._active) completeProducer(subscriber);
    }, function(reason) {
      if (!subscriber._active) {
        reportException(reason, false);
        return;
      }
      subscriber._asyncReport = true;
      errorProducer(subscriber, reason);
    });
  });
}

Observable.from = function from(value) {
  if (value instanceof Observable) return value;
  if (!isObject(value)) {
    throw new TypeError("Failed to execute 'from' on 'Observable': value is not convertible to an Observable.");
  }
  if (g.Symbol && g.Symbol.asyncIterator) {
    var asyncMethod = getMethod(value, g.Symbol.asyncIterator);
    if (asyncMethod !== undefined) return fromAsyncIterable(value);
  }
  var iterMethod = getMethod(value, g.Symbol.iterator);
  if (iterMethod !== undefined) return fromIterable(value);
  if (value instanceof g.Promise) return fromPromise(value);
  throw new TypeError("Failed to execute 'from' on 'Observable': value is not convertible to an Observable.");
};

Observable.prototype.map = function map(mapper) {
  if (typeof mapper !== "function") throw new TypeError("map requires a function");
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var index = 0;
    subscribeToSource(source, subscriber, {
      next: function(value) {
        var mapped;
        try { mapped = mapper(value, index++); }
        catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
        if (subscriber._active) subscriber.next(mapped);
      },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); }
    });
  });
};

Observable.prototype.filter = function filter(predicate) {
  if (typeof predicate !== "function") throw new TypeError("filter requires a function");
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var index = 0;
    subscribeToSource(source, subscriber, {
      next: function(value) {
        var keep;
        try { keep = predicate(value, index++); }
        catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
        if (keep && subscriber._active) subscriber.next(value);
      },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); }
    });
  });
};

function toUnsignedLongLong(value) {
  var n = Number(value);
  if (!isFinite(n) || n === 0) return 0;
  var t = n < 0 ? Math.ceil(n) : Math.floor(n);
  var mod = 18446744073709551616;
  var r = t % mod;
  if (r < 0) r += mod;
  return r;
}

Observable.prototype.take = function take(amount) {
  var limit = toUnsignedLongLong(amount);
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    if (limit === 0) {
      completeProducer(subscriber);
      return;
    }
    var remaining = limit;
    subscribeToSource(source, subscriber, {
      next: function(value) {
        if (remaining <= 0) return;
        remaining--;
        subscriber.next(value);
        if (remaining === 0 && subscriber._active) completeProducer(subscriber);
      },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); }
    });
  });
};

Observable.prototype.drop = function drop(amount) {
  var skip = toUnsignedLongLong(amount);
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var remaining = skip;
    subscribeToSource(source, subscriber, {
      next: function(value) {
        if (remaining > 0) {
          remaining--;
          return;
        }
        subscriber.next(value);
      },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); }
    });
  });
};

Observable.prototype.flatMap = function flatMap(mapper) {
  if (typeof mapper !== "function") throw new TypeError("flatMap requires a function");
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var queue = [];
    var activeToken = null;
    var sourceCompleted = false;
    var resultFinished = false;
    function pump() {
      if (!subscriber._active || activeToken) return;
      if (queue.length === 0) {
        if (sourceCompleted && !resultFinished) {
          resultFinished = true;
          completeProducer(subscriber);
        }
        return;
      }
      var inner = queue.shift();
      var innerObservable;
      try { innerObservable = Observable.from(inner); }
      catch (err) { errorProducer(subscriber, err); return; }
      var token = { done: false, holder: {} };
      activeToken = token;
      subscribeInternal(innerObservable, {
        next: function(value) { if (subscriber._active) subscriber.next(value); },
        error: function(err) {
          if (token.done) return;
          token.done = true;
          if (activeToken === token) activeToken = null;
          if (subscriber._active) errorProducer(subscriber, err);
        },
        complete: function() {
          if (token.done) return;
          token.done = true;
          if (activeToken === token) activeToken = null;
          if (subscriber._active) pump();
        }
      }, { signal: subscriber.signal }, null, token.holder);
    }
    var index = 0;
    subscribeToSource(source, subscriber, {
      next: function(value) {
        var inner;
        try { inner = mapper(value, index++); }
        catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
        queue.push(inner);
        pump();
      },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() {
        sourceCompleted = true;
        pump();
      }
    });
  });
};

Observable.prototype.switchMap = function switchMap(mapper) {
  if (typeof mapper !== "function") throw new TypeError("switchMap requires a function");
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var activeToken = null;
    var sourceCompleted = false;
    var index = 0;
    function closeActive() {
      var token = activeToken;
      activeToken = null;
      if (token && !token.done) {
        token.done = true;
        if (token.entry && token.entry.active) token.entry.close(undefined);
      }
    }
    function onInnerComplete(token) {
      if (token.done) return;
      token.done = true;
      if (activeToken === token) activeToken = null;
      if (subscriber._active && sourceCompleted) completeProducer(subscriber);
    }
    function onInnerError(token, err) {
      if (token.done) return;
      token.done = true;
      if (activeToken === token) activeToken = null;
      if (subscriber._active) errorProducer(subscriber, err);
    }
    function subscribeInner(inner) {
      var innerObservable;
      try { innerObservable = Observable.from(inner); }
      catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
      var token = { done: false, entry: null, holder: {} };
      activeToken = token;
      subscribeInternal(innerObservable, {
        next: function(value) { if (subscriber._active) subscriber.next(value); },
        error: function(err) { onInnerError(token, err); },
        complete: function() { onInnerComplete(token); }
      }, { signal: subscriber.signal }, null, token.holder);
      token.entry = token.holder.entry;
    }
    subscribeToSource(source, subscriber, {
      next: function(value) {
        var inner;
        try { inner = mapper(value, index++); }
        catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
        closeActive();
        if (!subscriber._active) return;
        subscribeInner(inner);
      },
      error: function(err) {
        closeActive();
        if (subscriber._active) errorProducer(subscriber, err);
      },
      complete: function() {
        sourceCompleted = true;
        if (!activeToken && subscriber._active) completeProducer(subscriber);
      }
    });
  });
};

Observable.prototype.takeUntil = function takeUntil(notifier) {
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var notifierObservable;
    try { notifierObservable = Observable.from(notifier); }
    catch (err) { errorProducer(subscriber, err); return; }
    subscribeToSource(notifierObservable, subscriber, {
      next: function() { if (subscriber._active) completeProducer(subscriber); },
      error: function() { if (subscriber._active) completeProducer(subscriber); },
      complete: function() {}
    });
    if (!subscriber._active) return;
    subscribeToSource(source, subscriber, {
      next: function(value) { if (subscriber._active) subscriber.next(value); },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); }
    });
  });
};

Observable.prototype["finally"] = function finalize(callback) {
  if (typeof callback !== "function") throw new TypeError("finally requires a function");
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    subscriber.addTeardown(function() {
      try { callback(); } catch (err) { reportException(err, true); }
    });
    subscribeToSource(source, subscriber, {
      next: function(value) { if (subscriber._active) subscriber.next(value); },
      error: function(err) { if (subscriber._active) errorProducer(subscriber, err); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); }
    });
  });
};

Observable.prototype.inspect = function inspect(inspector) {
  var source = this;
  var normalized;
  if (typeof inspector === "function") normalized = { next: inspector };
  else if (isObject(inspector)) normalized = inspector;
  else normalized = {};
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var abortListener = function() {
      if (subscriber._closeKind === "complete" || subscriber._closeKind === "error") return;
      if (typeof normalized.abort === "function") {
        try { normalized.abort.call(normalized, subscriber.signal.reason); }
        catch (err) { reportException(err, true); }
      }
    };
    try { subscriber.signal.addEventListener("abort", abortListener); } catch (e) {}
    if (typeof normalized.subscribe === "function") {
      try { normalized.subscribe.call(normalized); }
      catch (err) { errorProducer(subscriber, err); return; }
    }
    subscribeToSource(source, subscriber, {
      next: function(value) {
        if (typeof normalized.next === "function") {
          try { normalized.next.call(normalized, value); }
          catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
        }
        if (subscriber._active) subscriber.next(value);
      },
      error: function(err) {
        if (typeof normalized.error === "function") {
          try { normalized.error.call(normalized, err); }
          catch (inspectErr) { if (subscriber._active) errorProducer(subscriber, inspectErr); return; }
        }
        if (subscriber._active) errorProducer(subscriber, err);
      },
      complete: function() {
        if (typeof normalized.complete === "function") {
          try { normalized.complete.call(normalized); }
          catch (err) { if (subscriber._active) errorProducer(subscriber, err); return; }
        }
        if (subscriber._active) completeProducer(subscriber);
      }
    });
  });
};

Observable.prototype["catch"] = function catchError(handler) {
  if (typeof handler !== "function") throw new TypeError("catch requires a function");
  var source = this;
  return new Observable(function(subscriber) {
    if (!subscriber._active) return;
    var caught = false;
    subscribeToSource(source, subscriber, {
      next: function(value) { if (subscriber._active) subscriber.next(value); },
      complete: function() { if (subscriber._active) completeProducer(subscriber); },
      error: function(err) {
        if (caught) return;
        caught = true;
        var caughtValue;
        try { caughtValue = handler(err); }
        catch (e) { if (subscriber._active) errorProducer(subscriber, e); return; }
        var innerObservable;
        try { innerObservable = Observable.from(caughtValue); }
        catch (e) { if (subscriber._active) errorProducer(subscriber, e); return; }
        subscribeToSource(innerObservable, subscriber, {
          next: function(value) { if (subscriber._active) subscriber.next(value); },
          error: function(e) { if (subscriber._active) errorProducer(subscriber, e); },
          complete: function() { if (subscriber._active) completeProducer(subscriber); }
        });
      }
    });
  });
};

Observable.prototype.forEach = function forEach(visitor, options) {
  if (typeof visitor !== "function") throw new TypeError("forEach requires a function");
  var source = this;
  return new Promise(function(resolve, reject) {
    var index = 0;
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        try { visitor(value, index++); }
        catch (err) {
          if (done) return;
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(err);
          reject(err);
        }
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        resolve(undefined);
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.toArray = function toArray(options) {
  var source = this;
  return new Promise(function(resolve, reject) {
    var values = [];
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (!done) values.push(value);
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        resolve(values);
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.first = function first(options) {
  var source = this;
  return new Promise(function(resolve, reject) {
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        done = true;
        if (holder.entry && holder.entry.active) holder.entry.close(undefined);
        resolve(value);
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        reject(new RangeError("The source Observable completed without emitting any values."));
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.last = function last(options) {
  var source = this;
  return new Promise(function(resolve, reject) {
    var done = false;
    var hasValue = false;
    var lastValue = undefined;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        hasValue = true;
        lastValue = value;
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        if (hasValue) resolve(lastValue);
        else reject(new RangeError("The source Observable completed without emitting any values."));
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.find = function find(predicate, options) {
  if (typeof predicate !== "function") throw new TypeError("find requires a function");
  var source = this;
  return new Promise(function(resolve, reject) {
    var index = 0;
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        var matched;
        try { matched = predicate(value, index++); }
        catch (err) {
          if (done) return;
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(err);
          reject(err);
          return;
        }
        if (matched) {
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(undefined);
          resolve(value);
        }
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        resolve(undefined);
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.every = function every(predicate, options) {
  if (typeof predicate !== "function") throw new TypeError("every requires a function");
  var source = this;
  return new Promise(function(resolve, reject) {
    var index = 0;
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        var ok;
        try { ok = predicate(value, index++); }
        catch (err) {
          if (done) return;
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(err);
          reject(err);
          return;
        }
        if (!ok) {
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(undefined);
          resolve(false);
        }
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        resolve(true);
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.some = function some(predicate, options) {
  if (typeof predicate !== "function") throw new TypeError("some requires a function");
  var source = this;
  return new Promise(function(resolve, reject) {
    var index = 0;
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        var matched;
        try { matched = predicate(value, index++); }
        catch (err) {
          if (done) return;
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(err);
          reject(err);
          return;
        }
        if (matched) {
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(undefined);
          resolve(true);
        }
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        resolve(false);
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

Observable.prototype.reduce = function reduce(reducer, initialValue, options) {
  if (typeof reducer !== "function") throw new TypeError("reduce requires a function");
  var source = this;
  var hasSeed = arguments.length >= 2;
  var seed = initialValue;
  return new Promise(function(resolve, reject) {
    var index = 0;
    var hasAcc = hasSeed;
    var acc = seed;
    var done = false;
    var holder = {};
    holder.entry = subscribeInternal(source, {
      next: function(value) {
        if (done) return;
        var currentIndex = index++;
        if (!hasAcc) {
          hasAcc = true;
          acc = value;
          return;
        }
        try { acc = reducer(acc, value, currentIndex); }
        catch (err) {
          if (done) return;
          done = true;
          if (holder.entry && holder.entry.active) holder.entry.close(err);
          reject(err);
        }
      },
      error: function(err) {
        if (done) return;
        done = true;
        reject(err);
      },
      complete: function() {
        if (done) return;
        done = true;
        if (!hasAcc) reject(new TypeError("Reduce of empty observable with no initial value"));
        else resolve(acc);
      }
    }, options, function(reason) {
      if (done) return;
      done = true;
      reject(reason);
    }, holder);
  });
};

g.Observable = Observable;
g.Subscriber = Subscriber;

(function installEventTargetHelpers() {
  var EventTargetCtor = g.EventTarget;
  var proto = EventTargetCtor && EventTargetCtor.prototype;
  if (!proto) return;
  var origAdd = proto.addEventListener;
  var origRemove = proto.removeEventListener;
  function normalizeOptions(options, captureOnly) {
    if (options === null || typeof options !== "object") return options;
    var capture = !!options.capture;
    if (captureOnly) return { capture: capture };
    var once = !!options.once;
    var passive = !!options.passive;
    var signal = options.signal;
    return { capture: capture, once: once, passive: passive, signal: signal };
  }
  if (typeof origAdd === "function") {
    proto.addEventListener = function addEventListener(type, callback, options) {
      return origAdd.call(this, type, callback, normalizeOptions(options, false));
    };
  }
  if (typeof origRemove === "function") {
    proto.removeEventListener = function removeEventListener(type, callback, options) {
      return origRemove.call(this, type, callback, normalizeOptions(options, true));
    };
  }
  function when(type, options) {
    var target = this;
    var capture = false;
    var passive = false;
    if (options !== null && typeof options === "object") {
      capture = !!options.capture;
      passive = !!options.passive;
    }
    var eventType = String(type);
    return new Observable(function(subscriber) {
      if (!subscriber._active) return;
      function listener(event) {
        if (subscriber._active) subscriber.next(event);
      }
      target.addEventListener(eventType, listener, {
        capture: capture,
        passive: passive,
        signal: subscriber.signal
      });
      subscriber.addTeardown(function() {
        target.removeEventListener(eventType, listener, { capture: capture });
      });
    });
  }
  if (!proto.when) proto.when = when;
  if (typeof g.when !== "function") g.when = when;
})();

(function installElementPseudo() {
  var ElementCtor = g.Element;
  var proto = ElementCtor && ElementCtor.prototype;
  if (!proto) return;
  var cache = [];
  proto.pseudo = function pseudo(type) {
    var text = String(type);
    if (text.slice(0, 2) === "::") text = text.slice(2);
    else if (text.charAt(0) === ":") text = text.slice(1);
    text = text.toLowerCase();
    if (text !== "before" && text !== "after" && text !== "marker") return null;
    for (var i = 0; i < cache.length; i++) {
      if (cache[i].element === this && cache[i].type === text) return cache[i].object;
    }
    var object = Object.create(null);
    Object.defineProperty(object, "type", { value: "::" + text, enumerable: true });
    Object.defineProperty(object, "element", { value: this, enumerable: true });
    try {
      if (g.Symbol && g.Symbol.toStringTag) {
        Object.defineProperty(object, g.Symbol.toStringTag, { value: "CSSPseudoElement" });
      }
    } catch (e) {}
    cache.push({ element: this, type: text, object: object });
    return object;
  };
})();

(function installMouseEventPseudoTarget() {
  var Orig = g.MouseEvent;
  if (typeof Orig !== "function" || !Orig.prototype) return;
  Object.defineProperty(Orig.prototype, "pseudoTarget", {
    configurable: true,
    enumerable: true,
    get: function() {
      if (this.__ks_pseudoTarget !== undefined) return this.__ks_pseudoTarget;
      if (this.isTrusted !== true) return null;
      var type = String(this.type || "");
      if (type === "mousemove" || type === "wheel") return null;
      var x = this.clientX;
      var y = this.clientY;
      if (typeof x !== "number" || typeof y !== "number") return null;
      var kind = null;
      try {
        if (typeof g.__ksPseudoKindAtPoint === "function") {
          kind = g.__ksPseudoKindAtPoint(x, y);
        }
      } catch (e) { kind = null; }
      if (kind === "::before" || kind === "::after" || kind === "::marker") {
        var target = this.target;
        if (target && typeof target.pseudo === "function") return target.pseudo(kind);
      }
      return null;
    },
    set: function(value) {
      Object.defineProperty(this, "__ks_pseudoTarget", {
        value: value,
        writable: true,
        configurable: true,
        enumerable: false
      });
    }
  });
  function WrapperMouseEvent(type, init) {
    if (!(this instanceof WrapperMouseEvent)) {
      throw new TypeError("Failed to construct 'MouseEvent': Please use the 'new' operator.");
    }
    var event;
    if (arguments.length === 0) event = new Orig();
    else if (arguments.length === 1) event = new Orig(type);
    else event = new Orig(type, init);
    try {
      if (g.performance && typeof g.performance.now === "function") {
        event.timeStamp = g.performance.now();
      }
    } catch (e) {}
    return event;
  }
  try {
    WrapperMouseEvent.prototype = Orig.prototype;
  } catch (e) {
    try {
      Object.defineProperty(WrapperMouseEvent, "prototype", {
        value: Orig.prototype,
        writable: true,
        configurable: true
      });
    } catch (e2) {}
  }
  try { Object.setPrototypeOf(WrapperMouseEvent, Orig); } catch (e) {}
  try {
    Object.defineProperty(Orig.prototype, "constructor", {
      value: WrapperMouseEvent,
      writable: true,
      configurable: true,
      enumerable: false
    });
  } catch (e) {}
  g.MouseEvent = WrapperMouseEvent;
})();
})(globalThis);"#;
