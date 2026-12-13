//! Timing curves for repository cell movement.

use crate::tile_planner::model::count;

/// A kind of tile move. Every move of one kind lasts the same time, however far its
/// tiles travel or however large they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Move {
    /// Tiles keep their places and change size: share changes, alignment and widening.
    Resize,
    /// A new tile grows from nothing while its neighbours make room.
    Birth,
    /// The neighbours of an archived tile close its gap.
    ArchiveClose,
    /// Two tiles in one column, or in one row across a seam, roll past each other.
    Swap,
    /// Two tiles that share part of a column seam flow past each other.
    LiquidSwap,
    /// A tile slides from the end of one column into the matching end of the next.
    Transfer,
    /// The end tile of a column pivots out to stand beside the rest of its column.
    ColumnOpen,
    /// A tile alone in its column pivots in to join the end of the next column.
    ColumnClose,
    /// A tile moves past several stack neighbours in its own column.
    Insert,
    /// A tile crosses a column seam past several tiles.
    CrossColumnInsert,
}

impl Move {
    /// Ticks at 60 per second that a move of this kind takes at the default tile motion
    /// speed. This table is the one place to retune how long moves take.
    #[expect(
        clippy::match_same_arms,
        reason = "one row per move kind, so each retunes on its own"
    )]
    pub(crate) const fn default_ticks(self) -> usize {
        match self {
            Self::Resize => 16,
            Self::Birth => 20,
            Self::ArchiveClose => 20,
            Self::Transfer => 48,
            Self::Swap => 60,
            Self::ColumnOpen => 60,
            Self::ColumnClose => 60,
            Self::Insert => 72,
            Self::CrossColumnInsert => 72,
            Self::LiquidSwap => 80,
        }
    }

    /// Every kind, in table order.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 10] = [
        Self::Resize,
        Self::Birth,
        Self::ArchiveClose,
        Self::Swap,
        Self::LiquidSwap,
        Self::Transfer,
        Self::ColumnOpen,
        Self::ColumnClose,
        Self::Insert,
        Self::CrossColumnInsert,
    ];
}

pub(crate) fn progress(elapsed: usize, duration: usize) -> f32 {
    if duration == 0 {
        1.0
    } else {
        count(elapsed.min(duration)) / count(duration)
    }
}

/// Splits `ticks` into whole phase spans in proportion to `weights`, so every phase
/// moves at about the same speed. A phase of zero weight gets no ticks; any other gets
/// at least one, so the spans exceed `ticks` only when there are more phases than ticks.
pub(crate) fn split<const N: usize>(ticks: usize, weights: [f32; N]) -> [usize; N] {
    let moving = |weight: f32| weight > 0.0 && weight.is_finite();
    let total: f64 = weights
        .iter()
        .filter(|&&weight| moving(weight))
        .map(|&weight| f64::from(weight))
        .sum();
    let mut spans = [0; N];
    if total <= 0.0 {
        if let Some(last) = spans.last_mut() {
            *last = ticks;
        }
        return spans;
    }
    // One tick for each moving phase, then the rest by weight, largest remainders first.
    let floors = weights.iter().filter(|&&weight| moving(weight)).count();
    let rest = f64::from(count(ticks.saturating_sub(floors)));
    let mut remainders = [0.0_f64; N];
    for ((span, remainder), &weight) in
        spans.iter_mut().zip(&mut remainders).zip(&weights)
    {
        if !moving(weight) {
            continue;
        }
        let share = rest * f64::from(weight) / total;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a share of a usize tick count"
        )]
        {
            *span = 1 + share.floor() as usize;
        }
        *remainder = share - share.floor();
    }
    let mut order: Vec<usize> =
        (0..N).filter(|&index| moving(weights[index])).collect();
    order.sort_by(|&a, &b| remainders[b].total_cmp(&remainders[a]).then(a.cmp(&b)));
    let spare = ticks.saturating_sub(spans.iter().sum());
    for &index in order.iter().cycle().take(spare) {
        spans[index] += 1;
    }
    spans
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

    /// The search bounds a route's remaining duration by one resize per move.
    #[test]
    fn a_resize_is_the_shortest_move() {
        let shortest = Move::ALL.map(Move::default_ticks).into_iter().min();
        assert_eq!(shortest, Some(Move::Resize.default_ticks()));
    }

    #[test]
    fn phase_spans_fill_the_duration_in_proportion() {
        assert_eq!(split(60, [1.0, 1.0, 2.0]), [15, 15, 30]);
        assert_eq!(split(10, [1.0, 1.0, 1.0]), [4, 3, 3]);
        assert_eq!(split(10, [0.0, 3.0, 0.0]), [0, 10, 0]);
        assert_eq!(split(12, [1000.0, 0.001]), [11, 1]);
        assert_eq!(split(7, [0.0; 2]), [0, 7]);
    }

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
