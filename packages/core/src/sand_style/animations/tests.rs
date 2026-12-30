use super::*;
use sand::animation_set::AnimationSet;
use sand::cssom::animation::KeyframeStop;
use sand::dom::NodeId;

const T0: &[f64] = &[0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0];

// Chrome 159.0.8154.113 `element.animate(keyframes, {easing})` accepts and rejects these.
const CHROME_EASINGS_ACCEPTED: [&str; 13] = [
    "linear",
    "ease",
    "ease-in",
    "linear(0, 1)",
    "linear(0 0%, 1 100%)",
    "steps(2, jump-start)",
    "steps(2, jump-end)",
    "steps(2, jump-both)",
    "steps(2, jump-none)",
    "steps(3, end)",
    "step-start",
    "LINEAR",
    "  linear  ",
];
const CHROME_EASINGS_REJECTED: [&str; 10] = [
    "linear()",
    "linear(0.5)",
    "cubic-bezier(-0.5, 0, 1.5, 1)",
    "steps(1, jump-none)",
    "steps(0)",
    "var(--x)",
    "",
    "linear, ease",
    "bogus",
    "initial",
];

#[test]
fn easing_validity_matches_chrome() {
    for text in CHROME_EASINGS_ACCEPTED {
        assert!(parse_easing(text).is_ok(), "{text} is accepted by Chrome");
    }
    for text in CHROME_EASINGS_REJECTED {
        assert!(parse_easing(text).is_err(), "{text} is rejected by Chrome");
    }
}

const INF: f64 = f64::INFINITY;
type TimingRow = (
    [f64; 7],
    Option<f64>,
    f64,
    Phase,
    f64,
    f64,
    Option<f64>,
    Option<f64>,
);

// Each row is Chrome 159.0.8154.113 `getComputedTiming()`: timing, localTime, rate,
// phase, activeDuration, endTime, progress, currentIteration.
const CHROME_TIMINGS: [TimingRow; 19] = [
    (
        [0.0, 0.0, 1000.0, INF, 0.0, 0.0, 0.0],
        Some(2500.0),
        1.0,
        Phase::Active,
        INF,
        INF,
        Some(0.5),
        Some(2.0),
    ),
    (
        [500.0, 0.0, 1000.0, INF, 0.0, 0.0, 0.0],
        Some(100.0),
        1.0,
        Phase::Before,
        INF,
        INF,
        None,
        None,
    ),
    (
        [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(0.0),
        1.0,
        Phase::Active,
        1000.0,
        1000.0,
        Some(0.0),
        Some(0.0),
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 2.0],
        Some(0.0),
        1.0,
        Phase::Before,
        1000.0,
        1500.0,
        Some(0.0),
        Some(0.0),
    ),
    (
        [-500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(200.0),
        1.0,
        Phase::Active,
        1000.0,
        500.0,
        Some(0.7),
        Some(0.0),
    ),
    (
        [-500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 2.0],
        Some(0.0),
        1.0,
        Phase::Active,
        1000.0,
        500.0,
        Some(0.5),
        Some(0.0),
    ),
    (
        [0.0, 500.0, 1000.0, 1.0, 0.0, 0.0, 1.0],
        Some(1200.0),
        1.0,
        Phase::After,
        1000.0,
        1500.0,
        Some(1.0),
        Some(0.0),
    ),
    (
        [0.0, 500.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(1200.0),
        1.0,
        Phase::After,
        1000.0,
        1500.0,
        None,
        None,
    ),
    (
        [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(500.0),
        0.0,
        Phase::Active,
        1000.0,
        1000.0,
        Some(0.5),
        Some(0.0),
    ),
    (
        [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(500.0),
        -1.0,
        Phase::Active,
        1000.0,
        1000.0,
        Some(0.5),
        Some(0.0),
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(0.0),
        1.0,
        Phase::Before,
        1000.0,
        1500.0,
        None,
        None,
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 2.0],
        Some(0.0),
        1.0,
        Phase::Before,
        1000.0,
        1500.0,
        Some(0.0),
        Some(0.0),
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 1.0],
        Some(0.0),
        1.0,
        Phase::Before,
        1000.0,
        1500.0,
        None,
        None,
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 3.0],
        Some(0.0),
        1.0,
        Phase::Before,
        1000.0,
        1500.0,
        Some(0.0),
        Some(0.0),
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        Some(2000.0),
        1.0,
        Phase::After,
        1000.0,
        1500.0,
        None,
        None,
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 2.0],
        Some(2000.0),
        1.0,
        Phase::After,
        1000.0,
        1500.0,
        None,
        None,
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 1.0],
        Some(2000.0),
        1.0,
        Phase::After,
        1000.0,
        1500.0,
        Some(1.0),
        Some(0.0),
    ),
    (
        [500.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 3.0],
        Some(2000.0),
        1.0,
        Phase::After,
        1000.0,
        1500.0,
        Some(1.0),
        Some(0.0),
    ),
    (
        [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0],
        None,
        1.0,
        Phase::Idle,
        1000.0,
        1000.0,
        None,
        None,
    ),
];

#[test]
fn computed_timing_matches_chrome() {
    for (timing, local, rate, phase, active, end, progress, iteration) in CHROME_TIMINGS {
        let t = parse_timing(&timing, "linear").expect("sand timing");
        let got = computed_timing(&t, local, rate);
        let at = format!("{timing:?} at {local:?} rate {rate}");
        assert_eq!(got.phase, phase, "{at}");
        assert_eq!(got.active_duration, active, "{at}");
        assert_eq!(got.end_time, end, "{at}");
        assert_eq!(got.current_iteration, iteration, "{at}");
        match (got.progress, progress) {
            (Some(x), Some(y)) => assert!((x - y).abs() < 1e-9, "{at}: {x} vs {y}"),
            (x, y) => assert_eq!(x, y, "{at}"),
        }
    }
}

#[test]
fn effect_easing_applies_to_the_directed_progress() {
    let timing = parse_timing(T0, "ease-in").expect("ease-in");
    let p = computed_timing(&timing, Some(300.0), 1.0)
        .progress
        .expect("progress");
    assert!((p - 0.12957676074547098).abs() < 1e-6, "{p}");
    assert!(parse_easing("bogus").is_err());
    assert!(parse_easing("initial").is_err());
}

#[test]
fn occurrence_ordinals_count_duplicates_from_the_end() {
    assert_eq!(occurrence_ordinals(["a"]), vec![0]);
    assert_eq!(occurrence_ordinals(["a", "b", "a"]), vec![1, 0, 0]);
    assert_eq!(occurrence_ordinals(["a", "a", "a"]), vec![2, 1, 0]);
    assert_eq!(occurrence_ordinals(["a", "b"]), vec![0, 0]);
}

#[test]
fn playback_local_time_prefers_hold() {
    let held = Playback {
        start_epoch_ms: Some(100.0),
        hold_ms: Some(40.0),
        rate: 2.0,
    };
    assert_eq!(held.local_time(500.0), Some(40.0));
    let running = Playback {
        start_epoch_ms: Some(100.0),
        hold_ms: None,
        rate: 2.0,
    };
    assert_eq!(running.local_time(300.0), Some(400.0));
    assert_eq!(Playback::default().local_time(300.0), None);
}

#[test]
fn phase_at_matches_chrome_boundaries() {
    assert_eq!(phase_at(0.0, 10.0, 5.0), TransitionPhase::Pending);
    assert_eq!(phase_at(10.0, 10.0, 5.0), TransitionPhase::Running);
    assert_eq!(phase_at(14.0, 10.0, 5.0), TransitionPhase::Running);
    assert_eq!(phase_at(15.0, 10.0, 5.0), TransitionPhase::Finished);
}

fn script_set(node: u32, timing: Timing, start: Option<f64>, hold: Option<f64>) -> AnimationSet {
    let mut set = AnimationSet::default();
    let stops = [KeyframeStop {
        offset: 0.0,
        decls: std::sync::Arc::from([]),
    }];
    set.set_script((NodeId(node), None), 1, &stops, timing, start, hold, 1.0);
    set
}

#[test]
fn animation_set_queries() {
    let timing = parse_timing(T0, "linear").unwrap();
    let empty = AnimationSet::default();
    assert!(!needs_ticks(&empty, 0.0));
    assert!(active_nodes(&empty, 0.0).is_empty());

    let running = script_set(7, timing.clone(), Some(0.0), None);
    assert!(needs_ticks(&running, 500.0));
    assert!(!needs_ticks(&running, 1000.0));
    assert_eq!(active_nodes(&running, 500.0), vec![NodeId(7)]);
    assert!(active_nodes(&running, 1000.0).is_empty());

    let paused = script_set(7, timing, Some(0.0), Some(100.0));
    assert!(!needs_ticks(&paused, 500.0));
    assert_eq!(active_nodes(&paused, 500.0), vec![NodeId(7)]);
}
