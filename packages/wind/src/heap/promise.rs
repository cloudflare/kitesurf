// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise slots, reactions, and the state behind the functions promises hand to pages.
//! Everything here is plain data, so a pending `await` costs a record and not a closure.

use std::collections::VecDeque;

use smallvec::SmallVec;

use super::arena::BufferBytes;
use crate::value::{ObjectId, Value};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PromiseState {
    #[default]
    Pending,
    Fulfilled,
    Rejected,
}

#[derive(Clone, Debug, Default)]
pub struct PromiseData {
    pub state: PromiseState,
    pub result: Value,
    pub(crate) reactions: SmallVec<[Reaction; 1]>,
    /// Set by the first reaction, after which a rejection is no longer unhandled.
    /// It stays set when that reaction has run, because the outcome was observed.
    pub(crate) handled: bool,
    /// The host heard about this rejection, so it must also hear about a later handler.
    /// It would otherwise keep listing an error that the page has dealt with.
    pub(crate) reported: bool,
    /// Counts the resolving functions that were used. A pair remembers the count it was made
    /// with, so using either one disarms both without a flag object that they would share.
    pub(crate) uses: u32,
}

/// Where the outcome of a reaction goes. A plain promise is settled directly, because nobody
/// can have seen its resolving functions; other constructors gave theirs to an executor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ReactionTarget {
    Nothing,
    Promise(ObjectId),
    Functions { resolve: Value, reject: Value },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reaction {
    /// Handlers are `undefined` where the page passed nothing callable.
    /// The value or reason then goes to the target unchanged.
    Handlers {
        on_fulfilled: Value,
        on_rejected: Value,
        target: ReactionTarget,
    },
    /// Another promise was resolved with this one and takes over its outcome.
    /// Both are plain, so no page code could see the resolving functions this replaces.
    Adopt(ObjectId),
    /// An async function stopped at an `await`. Only the awaited promise refers to its frame,
    /// so the function goes away together with a promise that nobody can settle.
    Await { frame: ObjectId, promise: ObjectId },
    AsyncGenerator {
        generator: ObjectId,
        stage: AsyncStage,
    },
}

/// What an async generator does with the outcome it waits for.
/// `Return` and `Drain` both await the operand of `return`, with and without a body to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsyncStage {
    Body,
    Yield,
    Return,
    Drain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum AsyncState {
    #[default]
    SuspendedStart,
    SuspendedYield,
    Executing,
    Draining,
    Completed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Completion {
    Normal(Value),
    Return(Value),
    Throw(Value),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AsyncRequest {
    pub(crate) completion: Completion,
    pub(crate) promise: ObjectId,
}

/// Calls of an async generator that have not been answered, oldest first. An executing
/// generator can be waiting at an `await`, so its state says more than its frame does.
#[derive(Clone, Debug, Default)]
pub(crate) struct AsyncQueue {
    pub(crate) state: AsyncState,
    pub(crate) requests: VecDeque<AsyncRequest>,
}

impl Completion {
    pub(crate) fn value(self) -> Value {
        let (Self::Normal(value) | Self::Return(value) | Self::Throw(value)) = self;
        value
    }
}

impl AsyncQueue {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>() + self.requests.capacity() * size_of::<AsyncRequest>()
    }

    pub(crate) fn visit(&self, visit: &mut dyn FnMut(Value)) {
        for request in &self.requests {
            visit(request.completion.value());
            visit(Value::from_object(request.promise));
        }
    }
}

impl ReactionTarget {
    fn visit(self, visit: &mut dyn FnMut(Value)) {
        match self {
            Self::Nothing => {}
            Self::Promise(promise) => visit(Value::from_object(promise)),
            Self::Functions { resolve, reject } => {
                visit(resolve);
                visit(reject);
            }
        }
    }
}

impl Reaction {
    pub(crate) fn visit(self, visit: &mut dyn FnMut(Value)) {
        match self {
            Self::Handlers {
                on_fulfilled,
                on_rejected,
                target,
            } => {
                visit(on_fulfilled);
                visit(on_rejected);
                target.visit(visit);
            }
            Self::Adopt(promise) => visit(Value::from_object(promise)),
            Self::Await { frame, promise } => {
                visit(Value::from_object(frame));
                visit(Value::from_object(promise));
            }
            Self::AsyncGenerator { generator, .. } => visit(Value::from_object(generator)),
        }
    }
}

impl BufferBytes for PromiseData {
    fn buffer_bytes(&self) -> usize {
        if self.reactions.spilled() {
            self.reactions.capacity() * size_of::<Reaction>()
        } else {
            0
        }
    }
}

impl BufferBytes for NativeSlots {}

impl PromiseData {
    pub(crate) fn visit(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.result);
        for reaction in &self.reactions {
            reaction.visit(visit);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CombinatorKind {
    All,
    AllSettled,
    Any,
}

/// What a combinator stores for an element. `allSettled` hands out one function per outcome,
/// and both write the same slot, so whichever runs second finds it filled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ElementOutcome {
    Value,
    Fulfilled,
    Rejected,
}

/// State of a function that the engine creates for one promise operation or module.
/// `FLAG_EXOTIC` on a native function says that its payload is an index of one of these.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NativeSlots {
    Resolving {
        promise: ObjectId,
        uses: u32,
        rejects: bool,
    },
    Executor {
        resolve: Value,
        reject: Value,
    },
    Finally {
        on_finally: Value,
        ctor: Value,
        rejected: bool,
    },
    Outcome {
        value: Value,
        throws: bool,
    },
    /// The `import.meta.resolve` of the module at the URL `referrer`.
    ResolveUrl {
        referrer: Value,
    },
    Element {
        combinator: ObjectId,
        index: u32,
        outcome: ElementOutcome,
    },
    /// Shared by the element functions of one call and never handed to a page.
    /// `keys` is set for the variants that take an object instead of an iterable.
    Combinator {
        kind: CombinatorKind,
        values: ObjectId,
        keys: Option<ObjectId>,
        remaining: u32,
        target: ReactionTarget,
    },
}

impl NativeSlots {
    pub(crate) fn visit(self, visit: &mut dyn FnMut(Value)) {
        match self {
            Self::Resolving { promise, .. } => visit(Value::from_object(promise)),
            Self::Executor { resolve, reject } => {
                visit(resolve);
                visit(reject);
            }
            Self::Finally {
                on_finally, ctor, ..
            } => {
                visit(on_finally);
                visit(ctor);
            }
            Self::Outcome { value, .. } => visit(value),
            Self::ResolveUrl { referrer } => visit(referrer),
            Self::Element { combinator, .. } => visit(Value::from_object(combinator)),
            Self::Combinator {
                values,
                keys,
                target,
                ..
            } => {
                visit(Value::from_object(values));
                if let Some(keys) = keys {
                    visit(Value::from_object(keys));
                }
                target.visit(visit);
            }
        }
    }
}
