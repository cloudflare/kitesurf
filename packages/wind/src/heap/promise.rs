// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise slots, reactions, and the state behind the functions promises hand to pages.
//! Everything here is plain data, so a pending `await` costs a record and not a closure.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use super::Edges;
use super::arena::BufferBytes;
use crate::value::{ObjectId, Value};

// Tags are ordered by reference count (0, 1, then 2 object ids in `payload`), so GC
// marking classifies inline promises with range checks instead of matching every tag.
pub(crate) const PROMISE_SPILLED: u32 = 0;
pub(crate) const PROMISE_INLINE_FULFILLED: u32 = 1;
pub(crate) const PROMISE_INLINE_PENDING: u32 = 2;
pub(crate) const PROMISE_INLINE_ADOPT: u32 = 3;
pub(crate) const PROMISE_INLINE_ASYNC_GEN: u32 = 4;
pub(crate) const PROMISE_INLINE_ELEMENT: u32 = 5;
pub(crate) const PROMISE_INLINE_THEN_FULFILL: u32 = 6;
pub(crate) const PROMISE_INLINE_THEN_REJECT: u32 = 7;
pub(crate) const PROMISE_INLINE_AWAIT: u32 = 8;
pub(crate) const PROMISE_INLINE_FINALLY: u32 = 9;
pub(crate) const SHORTCUT_PROMISE_RESOLVE: u32 = 0x108;
pub(crate) const SHORTCUT_PROMISE_REJECT: u32 = 0x109;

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
    Await {
        frame: ObjectId,
        promise: ObjectId,
    },
    AsyncGenerator {
        generator: ObjectId,
        stage: AsyncStage,
    },
    /// A combinator such as `all` waits for this promise. Page code sees the functions for an
    /// element only in a `then` of its own, so the original one needs none.
    Element {
        combinator: ObjectId,
        index: u32,
    },
    Finally {
        on_finally: ObjectId,
        derived: ObjectId,
    },
    DelayAdopt(ObjectId),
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

impl AsyncStage {
    pub(crate) const fn as_u8(self) -> u8 {
        match self {
            Self::Body => 0,
            Self::Yield => 1,
            Self::Return => 2,
            Self::Drain => 3,
        }
    }

    pub(crate) const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Body),
            1 => Some(Self::Yield),
            2 => Some(Self::Return),
            3 => Some(Self::Drain),
            _ => None,
        }
    }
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

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.first.is_none()
    }

    #[inline(always)]
    pub(crate) fn push_empty(&mut self, request: AsyncRequest) {
        debug_assert!(self.first.is_none());
        self.first = Some(request);
    }

    #[inline(always)]
    pub(crate) fn pop(&mut self) -> Option<AsyncRequest> {
        let out = self.first.take();
        if !self.rest.is_empty() {
            self.first = self.rest.pop_front();
        }
        out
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

    #[inline]
    fn visit(self, visit: &mut (impl FnMut(Value) + ?Sized)) {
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
    #[inline]
    pub(crate) fn visit(self, visit: &mut (impl FnMut(Value) + ?Sized)) {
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
            Self::Finally {
                on_finally,
                derived,
            } => {
                visit(Value::from_object(on_finally));
                visit(Value::from_object(derived));
            }
            Self::DelayAdopt(promise) => visit(Value::from_object(promise)),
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
            Self::Finally {
                on_finally,
                derived,
            } => {
                edges.value(Value::from_object(on_finally));
                edges.value(Value::from_object(derived));
            }
            Self::DelayAdopt(promise) => edges.value(Value::from_object(promise)),
        }
    }
}

#[inline(always)]
pub(crate) fn encode_inline_reaction(reaction: Reaction) -> Option<(u32, u64)> {
    match reaction {
        Reaction::Handlers {
            on_fulfilled,
            on_rejected: None,
            target: ReactionTarget::Promise(derived),
        } => Some((
            PROMISE_INLINE_THEN_FULFILL,
            u64::from(on_fulfilled.map_or(0, ObjectId::raw)) | (u64::from(derived.raw()) << 32),
        )),
        Reaction::Handlers {
            on_fulfilled: None,
            on_rejected: Some(on_rejected),
            target: ReactionTarget::Promise(derived),
        } => Some((
            PROMISE_INLINE_THEN_REJECT,
            u64::from(on_rejected.raw()) | (u64::from(derived.raw()) << 32),
        )),
        Reaction::Handlers { .. } => None,
        Reaction::Adopt(target) => Some((PROMISE_INLINE_ADOPT, u64::from(target.raw()))),
        Reaction::Await { frame, promise } => Some((
            PROMISE_INLINE_AWAIT,
            u64::from(frame.raw()) | (u64::from(promise.raw()) << 32),
        )),
        Reaction::AsyncGenerator { generator, stage } => Some((
            PROMISE_INLINE_ASYNC_GEN,
            u64::from(generator.raw()) | (u64::from(stage.as_u8()) << 32),
        )),
        Reaction::Element { combinator, index } => Some((
            PROMISE_INLINE_ELEMENT,
            u64::from(combinator.raw()) | (u64::from(index) << 32),
        )),
        Reaction::Finally {
            on_finally,
            derived,
        } => Some((
            PROMISE_INLINE_FINALLY,
            u64::from(on_finally.raw()) | (u64::from(derived.raw()) << 32),
        )),
        Reaction::DelayAdopt(_) => None,
    }
}

#[inline(always)]
pub(crate) fn decode_inline_reaction(tag: u32, payload: u64) -> Option<Reaction> {
    let lo = payload as u32;
    let hi = (payload >> 32) as u32;
    match tag {
        PROMISE_INLINE_THEN_FULFILL => Some(Reaction::Handlers {
            on_fulfilled: ObjectId::from_raw(lo),
            on_rejected: None,
            target: ReactionTarget::Promise(ObjectId::from_raw(hi)?),
        }),
        PROMISE_INLINE_THEN_REJECT => Some(Reaction::Handlers {
            on_fulfilled: None,
            on_rejected: Some(ObjectId::from_raw(lo)?),
            target: ReactionTarget::Promise(ObjectId::from_raw(hi)?),
        }),
        PROMISE_INLINE_ADOPT => Some(Reaction::Adopt(ObjectId::from_raw(lo)?)),
        PROMISE_INLINE_AWAIT => Some(Reaction::Await {
            frame: ObjectId::from_raw(lo)?,
            promise: ObjectId::from_raw(hi)?,
        }),
        PROMISE_INLINE_ASYNC_GEN => Some(Reaction::AsyncGenerator {
            generator: ObjectId::from_raw(lo)?,
            stage: AsyncStage::from_u8(hi as u8)?,
        }),
        PROMISE_INLINE_ELEMENT => Some(Reaction::Element {
            combinator: ObjectId::from_raw(lo)?,
            index: hi,
        }),
        PROMISE_INLINE_FINALLY => Some(Reaction::Finally {
            on_finally: ObjectId::from_raw(lo)?,
            derived: ObjectId::from_raw(hi)?,
        }),
        _ => None,
    }
}

/// Reports whether an object header tag represents an inline (non-spilled) promise.
/// Inline promises are always pending or fulfilled and never carry rejection-tracking state.
#[inline(always)]
pub(crate) fn is_inline_tag(tag: u32) -> bool {
    tag != PROMISE_SPILLED
}

#[inline]
pub(crate) fn trace_inline_promise(tag: u32, payload: u64, edges: &mut impl Edges) {
    if tag >= PROMISE_INLINE_THEN_FULFILL {
        if let Some(lo) = ObjectId::from_raw(payload as u32) {
            edges.value(Value::from_object(lo));
        }
        if let Some(hi) = ObjectId::from_raw((payload >> 32) as u32) {
            edges.value(Value::from_object(hi));
        }
    } else if tag >= PROMISE_INLINE_ADOPT {
        if let Some(lo) = ObjectId::from_raw(payload as u32) {
            edges.value(Value::from_object(lo));
        }
    } else if tag == PROMISE_INLINE_FULFILLED {
        edges.value(Value::from_bits(payload));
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
    /// The record of one plain `Promise.all` or `Promise.allSettled` call,
    /// never handed to a page.
    Combinator {
        all_settled: bool,
        values: ObjectId,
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
            Self::Combinator { values, target, .. } => {
                visit(Value::from_object(values));
                target.visit(visit);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::UpvalId;

    fn id(raw: u32) -> ObjectId {
        ObjectId::from_raw(raw).expect("id")
    }

    struct Collect(Vec<Value>);

    impl Edges for Collect {
        fn value(&mut self, value: Value) {
            self.0.push(value);
        }

        fn upvalue(&mut self, _id: UpvalId) {}
    }

    #[test]
    fn inline_reaction_codec_and_trace_cover_every_tag() {
        let cases = [
            (
                Reaction::Handlers {
                    on_fulfilled: Some(id(10)),
                    on_rejected: None,
                    target: ReactionTarget::Promise(id(20)),
                },
                PROMISE_INLINE_THEN_FULFILL,
                vec![Value::from_object(id(10)), Value::from_object(id(20))],
            ),
            (
                Reaction::Handlers {
                    on_fulfilled: None,
                    on_rejected: None,
                    target: ReactionTarget::Promise(id(21)),
                },
                PROMISE_INLINE_THEN_FULFILL,
                vec![Value::from_object(id(21))],
            ),
            (
                Reaction::Handlers {
                    on_fulfilled: None,
                    on_rejected: Some(id(11)),
                    target: ReactionTarget::Promise(id(22)),
                },
                PROMISE_INLINE_THEN_REJECT,
                vec![Value::from_object(id(11)), Value::from_object(id(22))],
            ),
            (
                Reaction::Adopt(id(30)),
                PROMISE_INLINE_ADOPT,
                vec![Value::from_object(id(30))],
            ),
            (
                Reaction::Await {
                    frame: id(40),
                    promise: id(41),
                },
                PROMISE_INLINE_AWAIT,
                vec![Value::from_object(id(40)), Value::from_object(id(41))],
            ),
            (
                Reaction::Element {
                    combinator: id(60),
                    index: 12345,
                },
                PROMISE_INLINE_ELEMENT,
                vec![Value::from_object(id(60))],
            ),
            (
                Reaction::Finally {
                    on_finally: id(70),
                    derived: id(71),
                },
                PROMISE_INLINE_FINALLY,
                vec![Value::from_object(id(70)), Value::from_object(id(71))],
            ),
        ];
        for (reaction, tag, expected) in cases {
            let (encoded_tag, payload) = encode_inline_reaction(reaction).expect("encode");
            assert_eq!(encoded_tag, tag);
            assert_eq!(decode_inline_reaction(tag, payload), Some(reaction));
            let mut traced = Collect(Vec::new());
            trace_inline_promise(tag, payload, &mut traced);
            assert_eq!(traced.0, expected);
        }
        for stage in [
            AsyncStage::Body,
            AsyncStage::Yield,
            AsyncStage::Return,
            AsyncStage::Drain,
        ] {
            let reaction = Reaction::AsyncGenerator {
                generator: id(50),
                stage,
            };
            let (tag, payload) = encode_inline_reaction(reaction).expect("encode");
            assert_eq!(tag, PROMISE_INLINE_ASYNC_GEN);
            assert_eq!(decode_inline_reaction(tag, payload), Some(reaction));
            let mut traced = Collect(Vec::new());
            trace_inline_promise(tag, payload, &mut traced);
            assert_eq!(traced.0, vec![Value::from_object(id(50))]);
        }
        for reaction in [
            Reaction::Handlers {
                on_fulfilled: Some(id(1)),
                on_rejected: Some(id(2)),
                target: ReactionTarget::Promise(id(3)),
            },
            Reaction::Handlers {
                on_fulfilled: Some(id(1)),
                on_rejected: None,
                target: ReactionTarget::Nothing,
            },
            Reaction::Handlers {
                on_fulfilled: Some(id(1)),
                on_rejected: None,
                target: ReactionTarget::Functions {
                    resolve: id(2),
                    reject: id(3),
                },
            },
        ] {
            assert_eq!(encode_inline_reaction(reaction), None);
        }
        for tag in [
            PROMISE_SPILLED,
            PROMISE_INLINE_FULFILLED,
            PROMISE_INLINE_PENDING,
        ] {
            assert_eq!(decode_inline_reaction(tag, 0), None);
        }
        let mut pending = Collect(Vec::new());
        trace_inline_promise(PROMISE_INLINE_PENDING, 0, &mut pending);
        assert!(pending.0.is_empty());
        let mut fulfilled = Collect(Vec::new());
        let payload = Value::from_object(id(70)).to_bits();
        trace_inline_promise(PROMISE_INLINE_FULFILLED, payload, &mut fulfilled);
        assert_eq!(fulfilled.0, vec![Value::from_object(id(70))]);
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
