// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Web Animations timing model: phase, active time, iterations and progress.

use crate::cssom::easing::Easing;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fill {
    None,
    Forwards,
    Backwards,
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Before,
    Active,
    After,
    Idle,
}

#[derive(Clone, Debug)]
pub struct Timing {
    pub delay: f64,
    pub end_delay: f64,
    pub duration: f64,
    pub iterations: f64,
    pub iteration_start: f64,
    pub direction: Direction,
    pub fill: Fill,
    pub easing: Easing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Computed {
    pub phase: Phase,
    pub active_duration: f64,
    pub end_time: f64,
    pub progress: Option<f64>,
    pub current_iteration: Option<f64>,
}

impl Timing {
    /// web-animations-1 sections 4.8 to 4.10 for one local time and playback rate.
    pub fn compute(&self, local_time: Option<f64>, playback_rate: f64) -> Computed {
        let active_duration = self.active_duration();
        let end_time = (self.delay + active_duration + self.end_delay).max(0.0);
        let mut out = Computed {
            phase: Phase::Idle,
            active_duration,
            end_time,
            progress: None,
            current_iteration: None,
        };
        let Some(local) = local_time else {
            return out;
        };
        let phase = self.phase(local, active_duration, end_time, playback_rate);
        out.phase = phase;
        let Some(active_time) = self.active_time(phase, local, active_duration) else {
            return out;
        };
        let overall = self.overall_progress(phase, active_time);
        let simple = self.simple_progress(phase, overall, active_time, active_duration);
        let current = self.current_iteration(phase, overall, simple);
        let forwards = self.forwards(current);
        let directed = if forwards { simple } else { 1.0 - simple };
        let before = (phase == Phase::Before && forwards) || (phase == Phase::After && !forwards);
        out.progress = Some(self.easing.output(directed, before));
        out.current_iteration = Some(current);
        out
    }

    fn active_duration(&self) -> f64 {
        if self.duration == 0.0 || self.iterations == 0.0 {
            0.0
        } else {
            self.duration * self.iterations
        }
    }

    fn phase(&self, local: f64, active_duration: f64, end_time: f64, rate: f64) -> Phase {
        let before_active = self.delay.min(end_time).max(0.0);
        let active_after = (self.delay + active_duration).min(end_time).max(0.0);
        let backwards = rate < 0.0;
        if local < before_active || (backwards && local == before_active) {
            Phase::Before
        } else if local > active_after || (!backwards && local >= active_after) {
            Phase::After
        } else {
            Phase::Active
        }
    }

    fn active_time(&self, phase: Phase, local: f64, active_duration: f64) -> Option<f64> {
        match phase {
            Phase::Before => matches!(self.fill, Fill::Backwards | Fill::Both)
                .then(|| (local - self.delay).max(0.0)),
            Phase::Active => Some(local - self.delay),
            Phase::After => matches!(self.fill, Fill::Forwards | Fill::Both)
                .then(|| (local - self.delay).min(active_duration).max(0.0)),
            Phase::Idle => None,
        }
    }

    fn overall_progress(&self, phase: Phase, active_time: f64) -> f64 {
        let elapsed = if self.duration == 0.0 {
            if phase == Phase::Before {
                0.0
            } else {
                self.iterations
            }
        } else {
            active_time / self.duration
        };
        elapsed + self.iteration_start
    }

    fn simple_progress(
        &self,
        phase: Phase,
        overall: f64,
        active_time: f64,
        active_duration: f64,
    ) -> f64 {
        let base = if overall.is_infinite() {
            self.iteration_start
        } else {
            overall
        };
        let simple = base % 1.0;
        let at_end = active_time == active_duration && self.iterations != 0.0;
        if simple == 0.0 && matches!(phase, Phase::Active | Phase::After) && at_end {
            1.0
        } else {
            simple
        }
    }

    fn current_iteration(&self, phase: Phase, overall: f64, simple: f64) -> f64 {
        if phase == Phase::After && self.iterations.is_infinite() {
            f64::INFINITY
        } else if simple == 1.0 {
            overall.floor() - 1.0
        } else {
            overall.floor()
        }
    }

    /// Infinite current iterations have no parity in the spec and count as forwards.
    fn forwards(&self, current_iteration: f64) -> bool {
        match self.direction {
            Direction::Normal => true,
            Direction::Reverse => false,
            Direction::Alternate | Direction::AlternateReverse => {
                let offset = f64::from(self.direction == Direction::AlternateReverse);
                let index = current_iteration + offset;
                index.is_infinite() || index % 2.0 == 0.0
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
}
