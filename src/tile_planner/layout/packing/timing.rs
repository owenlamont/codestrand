//! Timing curves for repository cell movement.

use crate::tile_planner::model::{TICK_RATE, count};

#[cfg(test)]
pub(crate) const MAX_EXCHANGE_HISTORY_DELAY_TICKS: usize = TICK_RATE as usize;

pub(super) const RAMP_FRACTION: f32 = 0.125;
pub(super) const REFLOW_LINEAR_FRACTION: f32 = 1.0 - RAMP_FRACTION;

pub(super) fn reflow_ticks() -> usize {
    span(2 * TICK_RATE)
}
pub(crate) fn progress(elapsed: usize, duration: usize) -> f32 {
    ease(elapsed, duration, RAMP_FRACTION)
}

pub(crate) fn birth_ease(elapsed: usize, duration: usize) -> f32 {
    ease(elapsed, duration, birth_ramp(duration))
}

pub(super) fn birth_ramp(duration: usize) -> f32 {
    if duration
        < usize::try_from(crate::tile_planner::model::BIRTH_TICKS)
            .expect("bounded birth")
    {
        0.0625
    } else {
        0.25
    }
}

pub(super) fn ease(elapsed: usize, duration: usize, ramp_fraction: f32) -> f32 {
    let phase = count(elapsed.min(duration)) / count(duration);
    let integrate = |phase: f32| {
        let ramp = phase.min(ramp_fraction);
        (phase - ramp + 0.5 * ramp * ramp / ramp_fraction) / (1.0 - ramp_fraction)
    };
    if phase <= 0.5 {
        integrate(phase)
    } else {
        1.0 - integrate(1.0 - phase)
    }
}

fn span(ticks: u32) -> usize {
    usize::try_from(ticks).expect("tick spans fit usize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_accelerates_symmetrically_and_holds_steady_speed() {
        let duration = 240;
        let speed = |tick| progress(tick + 1, duration) - progress(tick, duration);
        let middle = speed(duration / 2);
        assert!(speed(0) < middle / 10.0);
        for tick in 0..duration / 8 {
            assert!(speed(tick) < speed(tick + 1));
            assert!((speed(tick) - speed(duration - tick - 1)).abs() < 1e-6);
        }
        for tick in duration / 8..duration * 7 / 8 {
            assert!((speed(tick) - middle).abs() < 1e-6);
        }
    }
}
