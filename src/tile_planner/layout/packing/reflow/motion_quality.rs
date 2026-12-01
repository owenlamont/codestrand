use super::paced::Program;
use crate::tile_planner::model::framing;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Quality {
    pub aspect: usize,
    pub entitlement: usize,
    pub speed: usize,
    pub survivor_jumps: usize,
    pub settle: usize,
    pub timing: usize,
    pub samples: usize,
}

#[cfg(test)]
pub(crate) fn quality(program: &Program, gutter: f32, counts: &[Vec<f32>]) -> Quality {
    measure(program, gutter, counts, None)
}

pub(super) fn measure(
    program: &Program,
    gutter: f32,
    counts: &[Vec<f32>],
    timeline: Option<crate::tile_planner::Timeline<'_>>,
) -> Quality {
    let mut quality = Quality::default();

    let mut previous = program.sample(0);
    let mut counts_changed = None;
    let mut unfair_since = None;
    let mut prior_band = true;
    for tick in 0..=program.last_tick() {
        let source = program.source_tick(tick);
        let live = &counts[source];
        if tick > 0 && live != &counts[program.source_tick(tick - 1)] {
            counts_changed = Some(tick);
            unfair_since = None;
        }
        let layout = program.sample(tick);
        if let Some(timeline) = timeline {
            let now = u64::try_from(source).expect("bounded tick");
            for (id, (&(start, end), exit)) in
                timeline.births.iter().zip(timeline.archives).enumerate()
            {
                let visible = layout.tiles[id].is_some();
                let alive = source >= end.saturating_add(60)
                    && exit.is_none_or(|exit| now.saturating_add(60) < exit.end);
                let misplaced = if visible {
                    source.saturating_add(60) < start
                        || exit.is_some_and(|exit| now > exit.end.saturating_add(60))
                } else {
                    alive
                };
                quality.timing += usize::from(misplaced);
            }
        }
        let phase = program
            .events
            .iter()
            .rev()
            .find(|phase| phase.start <= tick);
        let moving = phase.is_some_and(|phase| tick < phase.end);
        let settled = phase.is_none_or(|phase| tick >= phase.end + 150);
        let stable = counts_changed.is_none_or(|changed| tick - changed >= 150);
        let in_band = if tick > 0
            && live == &counts[program.source_tick(tick - 1)]
            && layout.tiles == previous.tiles
        {
            prior_band
        } else {
            layout.tiles.iter().all(Option::is_none)
                || super::partition::admits_window(
                    &layout,
                    &layout,
                    std::slice::from_ref(live),
                    gutter,
                )
        };
        quality.samples += 1;
        prior_band = in_band;
        if in_band {
            unfair_since = None;
        } else {
            unfair_since.get_or_insert(tick);
        }
        let overdue = unfair_since.is_some_and(|since| tick - since >= 600);
        quality.settle += usize::from(overdue && !in_band);
        if !moving {
            for (id, tile) in layout.tiles.iter().enumerate() {
                let Some(tile) = tile else { continue };
                let exempt = program.minimum_side_exempt(tick, id);
                quality.aspect += usize::from(!exempt && !tile.is_settled_shape());
            }
        }
        if stable && (settled || overdue) && !layout.tiles.iter().all(Option::is_none) {
            quality.entitlement += usize::from(!in_band);
        }
        if tick > 0 {
            for (before, after) in previous.tiles.iter().zip(&layout.tiles) {
                if let Some((before, after)) = before.zip(*after) {
                    quality.survivor_jumps += usize::from(
                        before != after && !moving && !program.shifting(tick - 1),
                    );
                    let movement = (before.low - after.low)
                        .abs()
                        .max((before.high - after.high).abs())
                        * framing::VIEWPORT
                        * 0.5;
                    quality.speed += usize::from(
                        movement.max_element() > super::swap::MAX_EDGE_STEP_PX + 0.001,
                    );
                }
            }
        }
        previous = layout;
    }
    quality
}
