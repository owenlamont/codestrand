//! Timing curves for repository cell movement.

use crate::tile_planner::model::count;

pub(super) const REFLOW_LINEAR_FRACTION: f32 = 1.0;

pub(crate) fn progress(elapsed: usize, duration: usize) -> f32 {
    if duration == 0 {
        1.0
    } else {
        count(elapsed.min(duration)) / count(duration)
    }
}

/// Ticks for an edge to travel `travel_px` reference pixels at `step_px` per tick.
/// Every planned move takes its length from here, so a fixed-duration policy is one
/// change. Saturates at `u32::MAX` ticks.
pub(crate) fn span_ticks(travel_px: f32, step_px: f32) -> usize {
    let ticks = f64::from(travel_px / (REFLOW_LINEAR_FRACTION * step_px))
        .ceil()
        .clamp(0.0, f64::from(u32::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to the u32 range"
    )]
    let ticks = ticks as u32;
    usize::try_from(ticks).unwrap_or(usize::MAX)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_holds_steady_speed_from_the_first_tick() {
        let duration = 240;
        let speed = |tick| progress(tick + 1, duration) - progress(tick, duration);
        let middle = speed(duration / 2);
        for tick in 0..duration {
            assert!((speed(tick) - middle).abs() < 1e-6);
        }
    }
}
