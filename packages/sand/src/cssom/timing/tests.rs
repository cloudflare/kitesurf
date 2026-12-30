use super::{Direction, Fill, Phase, Timing};
use crate::cssom::easing::{Easing, StepPosition};

fn timing(fill: Fill, direction: Direction, iterations: f64) -> Timing {
    Timing {
        delay: 0.0,
        end_delay: 0.0,
        duration: 1000.0,
        iterations,
        iteration_start: 0.0,
        direction,
        fill,
        easing: Easing::Linear,
    }
}

fn progress(t: &Timing, local: f64) -> Option<f64> {
    t.compute(Some(local), 1.0).progress
}

#[test]
fn active_phase_and_linear_easing() {
    let t = timing(Fill::None, Direction::Normal, 1.0);
    let at = t.compute(Some(250.0), 1.0);
    assert_eq!(at.phase, Phase::Active);
    assert_eq!(at.progress, Some(0.25));
    assert_eq!(at.current_iteration, Some(0.0));
    assert_eq!(at.active_duration, 1000.0);
    assert_eq!(at.end_time, 1000.0);
}

#[test]
fn fill_modes_and_phases() {
    let mut none = timing(Fill::None, Direction::Normal, 1.0);
    none.delay = 500.0;
    assert_eq!(none.compute(Some(100.0), 1.0).phase, Phase::Before);
    assert_eq!(progress(&none, 100.0), None);
    let mut backwards = timing(Fill::Backwards, Direction::Normal, 1.0);
    backwards.delay = 500.0;
    assert_eq!(progress(&backwards, 100.0), Some(0.0));
    let forwards = timing(Fill::Forwards, Direction::Normal, 1.0);
    let end = forwards.compute(Some(5000.0), 1.0);
    assert_eq!(end.phase, Phase::After);
    assert_eq!(end.progress, Some(1.0));
    assert_eq!(end.current_iteration, Some(0.0));
    let mut both = timing(Fill::Both, Direction::Normal, 1.0);
    both.delay = 500.0;
    assert_eq!(both.compute(Some(100.0), 1.0).phase, Phase::Before);
    assert_eq!(progress(&both, 100.0), Some(0.0));
}

#[test]
fn alternate_and_reverse_directions() {
    let alt = timing(Fill::None, Direction::Alternate, 2.0);
    let half = alt.compute(Some(1500.0), 1.0);
    assert_eq!(
        (half.progress, half.current_iteration),
        (Some(0.5), Some(1.0))
    );
    let quarter = alt.compute(Some(1250.0), 1.0);
    assert_eq!(
        (quarter.progress, quarter.current_iteration),
        (Some(0.75), Some(1.0))
    );
    let rev = timing(Fill::None, Direction::Reverse, 1.0);
    assert_eq!(progress(&rev, 250.0), Some(0.75));
}

#[test]
fn fractional_and_infinite_iterations() {
    let frac = timing(Fill::Forwards, Direction::Normal, 1.5);
    let end = frac.compute(Some(5000.0), 1.0);
    assert_eq!(end.phase, Phase::After);
    assert_eq!(end.progress, Some(0.5));
    let inf = timing(Fill::Forwards, Direction::Normal, f64::INFINITY);
    let at = inf.compute(Some(10250.0), 1.0);
    assert_eq!(at.phase, Phase::Active);
    assert_eq!(at.active_duration, f64::INFINITY);
    assert_eq!(at.progress, Some(0.25));
    assert_eq!(at.current_iteration, Some(10.0));
}

#[test]
fn zero_duration_and_steps_easing() {
    let mut zero = timing(Fill::Both, Direction::Normal, 1.0);
    zero.duration = 0.0;
    let at = zero.compute(Some(0.0), 1.0);
    assert_eq!(at.phase, Phase::After);
    assert_eq!(at.progress, Some(1.0));
    let mut steps = timing(Fill::Both, Direction::Normal, 1.0);
    steps.delay = 100.0;
    steps.easing = Easing::Steps {
        count: 4,
        position: StepPosition::JumpStart,
    };
    assert_eq!(steps.compute(Some(0.0), 1.0).progress, Some(0.0));
}

#[test]
fn unresolved_local_time_is_idle() {
    let t = timing(Fill::Both, Direction::Normal, 1.0);
    let idle = t.compute(None, 1.0);
    assert_eq!(idle.phase, Phase::Idle);
    assert_eq!(idle.progress, None);
    assert_eq!(idle.current_iteration, None);
}

#[test]
fn negative_playback_rate_breaks_boundary_ties() {
    let mut t = timing(Fill::Backwards, Direction::Normal, 1.0);
    t.delay = 100.0;
    assert_eq!(t.compute(Some(100.0), 1.0).phase, Phase::Active);
    assert_eq!(t.compute(Some(100.0), -1.0).phase, Phase::Before);
    let end = timing(Fill::Forwards, Direction::Normal, 1.0);
    assert_eq!(end.compute(Some(1000.0), 1.0).phase, Phase::After);
    assert_eq!(end.compute(Some(1000.0), -1.0).phase, Phase::Active);
}
