use super::{bidi_segment::BreakOpportunity, BreakSummary, EvictionPolicy, TextContext, TextRunId};
use std::mem::size_of;

#[test]
fn size_budgets_hold() {
    assert_eq!(size_of::<TextRunId>(), 4);
    assert_eq!(size_of::<Option<TextRunId>>(), 4);
    assert!(size_of::<BreakSummary>() <= 48);
    assert!(size_of::<BreakOpportunity>() <= 8);
}

#[test]
fn text_run_id_round_trips_indices() {
    let zero = TextRunId::from_index(0).expect("zero index maps to a text run id");
    assert_eq!(zero.index(), 0);
    assert_eq!(zero.raw(), 1);
    let id = TextRunId::from_index(17).expect("index maps to a text run id");
    assert_eq!(id.index(), 17);
    assert_eq!(id.raw(), 18);
    assert!(TextRunId::from_index(u32::MAX).is_none());
}

#[test]
fn pinned_policy_never_evicts() {
    let policy = EvictionPolicy {
        viewport_multiplier: 2.0,
        pinned: true,
    };
    assert!(!policy.should_evict(10_000.0, 100.0));
    assert!(!policy.should_evict(0.0, 0.0));
}

#[test]
fn eviction_keeps_within_viewport_multiple() {
    let policy = EvictionPolicy::default();
    assert_eq!(policy.viewport_multiplier.to_bits(), 2.0_f32.to_bits());
    assert!(!policy.pinned);
    assert!(!policy.should_evict(0.0, 100.0));
    assert!(!policy.should_evict(199.0, 100.0));
    assert!(!policy.should_evict(200.0, 100.0));
}

#[test]
fn eviction_drops_beyond_viewport_multiple() {
    let policy = EvictionPolicy::default();
    assert!(policy.should_evict(200.5, 100.0));
    assert!(policy.should_evict(300.0, 100.0));
}

#[test]
fn zero_viewport_keeps_content() {
    let policy = EvictionPolicy::default();
    assert!(!policy.should_evict(100.0, 0.0));
    assert!(!policy.should_evict(100.0, -10.0));
}

#[test]
fn text_context_updates_policy() {
    let mut context = TextContext::new();
    assert_eq!(context.policy(), EvictionPolicy::default());
    let pinned = EvictionPolicy {
        viewport_multiplier: 3.0,
        pinned: true,
    };
    context.set_policy(pinned);
    assert_eq!(context.policy(), pinned);
    context.release_scratch();
    assert_eq!(context.policy(), pinned);
}
