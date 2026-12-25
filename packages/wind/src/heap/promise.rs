// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise slots, reactions, and the state behind the functions promises hand to pages.
//! Everything here is plain data, so a pending `await` costs a record and not a closure.

use std::collections::VecDeque;

use super::Edges;
use super::arena::BufferBytes;
use crate::value::{ObjectId, Value};

pub(crate) const PROMISE_INLINE_FULFILLED: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PromiseState {
    #[default]
    Pending,
    Fulfilled,
    Rejected,
}

/// Reactions of a pending promise, oldest first. Nearly every promise gets exactly one, which
/// then needs neither a list nor room for it in the promises that have none.
#[derive(Clone, Debug, Default)]
pub(crate) enum Reactions {
    #[default]
    None,
    One(Reaction),
    Many(Vec<Reaction>),
}

/// A promise has either reactions or a result, so they share their room. It also means that a
/// settled promise cannot keep alive what its reactions referred to.
#[derive(Clone, Debug)]
pub(crate) enum Phase {
    Pending(Reactions),
    Fulfilled(Value),
    Rejected(Value),
}

#[derive(Clone, Debug, Default)]
pub struct PromiseData {
    pub(crate) phase: Phase,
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
    Functions { resolve: ObjectId, reject: ObjectId },
}

/// Ids instead of values keep this at 20 bytes. A burst of promises has one of these in each
/// of them and another in the queue, so every byte here counts twice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reaction {
    /// A handler is missing where the page passed nothing callable.
    /// The value or reason then goes to the target unchanged.
    Handlers {
        on_fulfilled: Option<ObjectId>,
        on_rejected: Option<ObjectId>,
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
    /// A combinator such as `all` waits for this promise. Page code sees the functions for an
    /// element only in a `then` of its own, so the original one needs none.
    Element { combinator: ObjectId, index: u32 },
}

const _: () = assert!(size_of::<Reaction>() == 20);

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
pub(crate) enum AsyncTarget {
    Promise(ObjectId),
    Reaction(Reaction),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AsyncRequest {
    pub(crate) completion: Completion,
    pub(crate) target: AsyncTarget,
}

/// Calls of an async generator that have not been answered, oldest first. An executing
/// generator can be waiting at an `await`, so its state says more than its frame does.
#[derive(Clone, Debug, Default)]
pub(crate) struct AsyncQueue {
    pub(crate) state: AsyncState,
    /// Loops ask for one value at a time, so most generators never need the list.
    /// It is only in use while this is.
    first: Option<AsyncRequest>,
    rest: VecDeque<AsyncRequest>,
}

impl Completion {
    pub(crate) fn value(self) -> Value {
        let (Self::Normal(value) | Self::Return(value) | Self::Throw(value)) = self;
        value
    }
}

impl AsyncQueue {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>() + self.rest.capacity() * size_of::<AsyncRequest>()
    }

    pub(crate) fn first(&self) -> Option<AsyncRequest> {
        self.first
    }

    pub(crate) fn push(&mut self, request: AsyncRequest) {
        if self.first.is_none() {
            self.first = Some(request);
        } else {
            self.rest.push_back(request);
        }
    }

    pub(crate) fn pop(&mut self) -> Option<AsyncRequest> {
        let next = self.rest.pop_front();
        core::mem::replace(&mut self.first, next)
    }

    pub(crate) fn visit(&self, visit: &mut dyn FnMut(Value)) {
        for request in self.first.iter().chain(&self.rest) {
            visit(request.completion.value());
            match request.target {
                AsyncTarget::Promise(id) => visit(Value::from_object(id)),
                AsyncTarget::Reaction(reaction) => reaction.visit(visit),
            }
        }
    }
}

impl ReactionTarget {
    /// Takes functions that the caller has checked to be callable, which makes them objects.
    pub(crate) fn functions(resolve: Value, reject: Value) -> Self {
        match (resolve.as_object(), reject.as_object()) {
            (Some(resolve), Some(reject)) => Self::Functions { resolve, reject },
            _ => Self::Nothing,
        }
    }

    fn visit(self, visit: &mut dyn FnMut(Value)) {
        match self {
            Self::Nothing => {}
            Self::Promise(promise) => visit(Value::from_object(promise)),
            Self::Functions { resolve, reject } => {
                visit(Value::from_object(resolve));
                visit(Value::from_object(reject));
            }
        }
    }

    #[inline]
    pub(crate) fn trace(self, edges: &mut impl Edges) {
        match self {
            Self::Nothing => {}
            Self::Promise(promise) => edges.value(Value::from_object(promise)),
            Self::Functions { resolve, reject } => {
                edges.value(Value::from_object(resolve));
                edges.value(Value::from_object(reject));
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
                for handler in on_fulfilled.into_iter().chain(on_rejected) {
                    visit(Value::from_object(handler));
                }
                target.visit(visit);
            }
            Self::Adopt(promise) => visit(Value::from_object(promise)),
            Self::Await { frame, promise } => {
                visit(Value::from_object(frame));
                visit(Value::from_object(promise));
            }
            Self::AsyncGenerator { generator, .. } => visit(Value::from_object(generator)),
            Self::Element { combinator, .. } => visit(Value::from_object(combinator)),
        }
    }

    #[inline]
    pub(crate) fn trace(self, edges: &mut impl Edges) {
        match self {
            Self::Handlers {
                on_fulfilled,
                on_rejected,
                target,
            } => {
                if let Some(handler) = on_fulfilled {
                    edges.value(Value::from_object(handler));
                }
                if let Some(handler) = on_rejected {
                    edges.value(Value::from_object(handler));
                }
                target.trace(edges);
            }
            Self::Adopt(promise) => edges.value(Value::from_object(promise)),
            Self::Await { frame, promise } => {
                edges.value(Value::from_object(frame));
                edges.value(Value::from_object(promise));
            }
            Self::AsyncGenerator { generator, .. } => edges.value(Value::from_object(generator)),
            Self::Element { combinator, .. } => edges.value(Value::from_object(combinator)),
        }
    }
}

impl Reactions {
    pub(crate) fn push(&mut self, reaction: Reaction) {
        match self {
            Self::None => *self = Self::One(reaction),
            Self::One(first) => *self = Self::Many(vec![*first, reaction]),
            Self::Many(list) => list.push(reaction),
        }
    }

    pub(crate) fn as_slice(&self) -> &[Reaction] {
        match self {
            Self::None => &[],
            Self::One(reaction) => core::slice::from_ref(reaction),
            Self::Many(list) => list,
        }
    }
}

impl Default for Phase {
    fn default() -> Self {
        Self::Pending(Reactions::None)
    }
}

impl BufferBytes for PromiseData {
    fn buffer_bytes(&self) -> usize {
        match &self.phase {
            Phase::Pending(Reactions::Many(list)) => list.capacity() * size_of::<Reaction>(),
            _ => 0,
        }
    }
}

impl BufferBytes for NativeSlots {}

impl PromiseData {
    /// The state and result that embedders see. A pending promise has the result `undefined`.
    pub(crate) fn outcome(&self) -> (PromiseState, Value) {
        match self.phase {
            Phase::Pending(_) => (PromiseState::Pending, Value::UNDEFINED),
            Phase::Fulfilled(value) => (PromiseState::Fulfilled, value),
            Phase::Rejected(reason) => (PromiseState::Rejected, reason),
        }
    }

    #[inline]
    pub(crate) fn trace(&self, edges: &mut impl Edges) {
        match &self.phase {
            Phase::Fulfilled(result) | Phase::Rejected(result) => edges.value(*result),
            Phase::Pending(reactions) => {
                for reaction in reactions.as_slice() {
                    reaction.trace(edges);
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: u32) -> ObjectId {
        ObjectId::from_raw(raw).expect("id")
    }

    #[test]
    fn reactions_keep_their_order_and_only_a_list_counts_as_a_buffer() {
        let mut promise = PromiseData::default();
        for count in 0..5 {
            let Phase::Pending(reactions) = &promise.phase else {
                panic!("pending");
            };
            let expected: Vec<Reaction> = (1..=count).map(|raw| Reaction::Adopt(id(raw))).collect();
            assert_eq!(reactions.as_slice(), expected);
            assert_eq!(promise.buffer_bytes() > 0, count > 1, "{count}");
            if let Phase::Pending(reactions) = &mut promise.phase {
                reactions.push(Reaction::Adopt(id(count + 1)));
            }
        }
        promise.phase = Phase::Fulfilled(Value::TRUE);
        assert_eq!(promise.buffer_bytes(), 0);
    }

    #[test]
    fn an_async_queue_answers_the_oldest_request_first() {
        let request = |raw| AsyncRequest {
            completion: Completion::Normal(Value::from_i32(raw as i32)),
            target: AsyncTarget::Promise(id(raw)),
        };
        let mut queue = AsyncQueue::default();
        let alone = queue.bytes();
        queue.push(request(1));
        assert_eq!((queue.first(), queue.bytes()), (Some(request(1)), alone));
        queue.push(request(2));
        queue.push(request(3));
        assert!(queue.bytes() > alone);
        assert_eq!(queue.pop(), Some(request(1)));
        queue.push(request(4));
        let mut seen = Vec::new();
        queue.visit(&mut |value| seen.push(value));
        assert_eq!(seen.len(), 6);
        for raw in 2..=4 {
            assert_eq!(queue.first(), Some(request(raw)));
            assert_eq!(queue.pop(), Some(request(raw)));
        }
        assert_eq!((queue.first(), queue.pop()), (None, None));
    }
}
