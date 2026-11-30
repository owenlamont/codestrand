use anyhow::ensure;
use glam::Vec2;

use super::{Action, Program, Tile};
use crate::tile_planner::model::framing;

pub(crate) fn history_timing(
    program: &Program,
    timeline: crate::tile_planner::Timeline<'_>,
) -> anyhow::Result<()> {
    for tick in 0..timeline.live_files.len() {
        let layout = program.sample(tick, &[]);
        let now = u64::try_from(tick).expect("bounded tick");
        for (repository, (&(start, end), exit)) in
            timeline.births.iter().zip(timeline.archives).enumerate()
        {
            let visible =
                layout.tiles[repository].is_some_and(|tile| tile.area() > 0.0);
            ensure!(
                tick.saturating_add(60) >= start || !visible,
                "early birth at tick {tick}, repository {repository}"
            );
            let alive = tick >= end.saturating_add(60)
                && exit.is_none_or(|exit| now.saturating_add(60) < exit.end);
            ensure!(
                !alive || visible,
                "missing live tile at tick {tick}, repository {repository}"
            );
            ensure!(
                exit.is_none_or(|exit| now <= exit.end.saturating_add(60)) || !visible,
                "late archive at tick {tick}, repository {repository}"
            );
        }
    }
    Ok(())
}

pub(crate) fn audited(
    program: &Program,
    field: Tile,
    gutter: f32,
    counts: &[Vec<f32>],
) -> anyhow::Result<()> {
    hard(program, field, gutter, counts.len())?;
    eprintln!("QUALITY {:?}", quality(program, gutter, counts));
    Ok(())
}

pub(crate) fn hard(
    program: &Program,
    field: Tile,
    gutter: f32,
    ticks: usize,
) -> anyhow::Result<()> {
    verify(program, field, gutter, 0, ticks - 1)?;
    let mut previous = Vec::new();
    for tick in 0..ticks {
        let layout = program.sample(tick, &[]);
        for (id, tile) in layout.tiles.iter().enumerate() {
            let Some(tile) = tile else { continue };
            ensure!(
                tile.low.is_finite() && tile.high.is_finite(),
                "non-finite tile at {tick}"
            );
            ensure!(
                program.minimum_side_exempt(tick, id)
                    || tile.pixels().min_element() >= 16.0,
                "minimum side at {tick}: {tile:?}"
            );
        }
        let visible: Vec<_> = layout
            .tiles
            .iter()
            .flatten()
            .copied()
            .chain(program.trails(tick).into_iter().map(|(_, tile)| tile))
            .collect();
        if visible == previous {
            continue;
        }
        for (index, tile) in visible.iter().enumerate() {
            ensure!(
                tile.low.is_finite() && tile.high.is_finite(),
                "non-finite tail at {tick}"
            );
            for other in &visible[..index] {
                let overlap = (tile.high.min(other.high) - tile.low.max(other.low))
                    .max(Vec2::ZERO);
                ensure!(
                    overlap.element_product() <= 1e-6 * field.area().max(1.0),
                    "overlap at {tick}"
                );
            }
        }
        previous = visible;
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Quality {
    pub aspect: usize,
    pub entitlement: usize,
    pub speed: usize,
    pub survivor_jumps: usize,
}

pub(crate) fn quality(program: &Program, gutter: f32, counts: &[Vec<f32>]) -> Quality {
    let mut quality = Quality::default();
    let exceptions = program.aspect_episodes(counts.len() - 1);
    let mut previous = program.sample(0, &[]);
    let mut counts_changed = None;
    let mut unfair_since = None;
    let mut prior_band = true;
    for (tick, live) in counts.iter().enumerate() {
        if tick > 0 && live != &counts[tick - 1] {
            counts_changed = Some(tick);
            unfair_since = None;
        }
        let layout = program.sample(tick, &[]);
        let phase = program
            .phases
            .iter()
            .rev()
            .find(|phase| phase.start <= tick);
        let moving = phase.is_some_and(|phase| tick < phase.end);
        let settled = phase.is_none_or(|phase| tick >= phase.end + 150);
        let stable = counts_changed.is_none_or(|changed| tick - changed >= 150);
        let in_band = if tick > 0
            && live == &counts[tick - 1]
            && layout.tiles == previous.tiles
        {
            prior_band
        } else {
            layout.tiles.iter().all(Option::is_none)
                || super::super::partition::admits_window(
                    &layout,
                    &layout,
                    std::slice::from_ref(live),
                    gutter,
                )
        };
        prior_band = in_band;
        if in_band {
            unfair_since = None;
        } else {
            unfair_since.get_or_insert(tick);
        }
        let overdue = unfair_since.is_some_and(|since| tick - since >= 600);
        if !moving {
            for (id, tile) in layout.tiles.iter().enumerate() {
                let Some(tile) = tile else { continue };
                let exempt = exceptions.iter().any(|episode| {
                    episode.repository == id
                        && episode.start <= tick
                        && tick <= episode.end
                });
                quality.aspect += usize::from(!exempt && !tile.is_settled_shape());
            }
        }
        if stable && (settled || overdue) && !layout.tiles.iter().all(Option::is_none) {
            quality.entitlement += usize::from(!in_band);
        }
        if tick > 0 {
            for (before, after) in previous.tiles.iter().zip(&layout.tiles) {
                if let Some((before, after)) = before.zip(*after) {
                    quality.survivor_jumps +=
                        usize::from(before != after && program.atomic_change(tick));
                    let movement = (before.low - after.low)
                        .abs()
                        .max((before.high - after.high).abs())
                        * framing::VIEWPORT
                        * 0.5;
                    quality.speed += usize::from(
                        movement.max_element()
                            > super::super::swap::MAX_EDGE_STEP_PX + 0.001,
                    );
                }
            }
        }
        previous = layout;
    }
    quality
}

fn uncovered(field: Tile, rectangles: &[Tile]) -> f64 {
    let rectangles: Vec<_> = rectangles
        .iter()
        .map(|tile| Tile {
            low: tile.low.max(field.low),
            high: tile.high.min(field.high),
        })
        .filter(|tile| tile.high.cmpgt(tile.low).all())
        .collect();
    let mut edges = vec![field.low.x, field.high.x];
    for tile in &rectangles {
        edges.extend([tile.low.x, tile.high.x]);
    }
    edges.sort_by(f32::total_cmp);
    edges.dedup();
    edges
        .windows(2)
        .map(|pair| {
            let [left, right] = [pair[0], pair[1]];
            let mut intervals: Vec<_> = rectangles
                .iter()
                .filter(|tile| tile.low.x <= left && tile.high.x >= right)
                .map(|tile| (tile.low.y, tile.high.y))
                .collect();
            intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut end = field.low.y;
            let mut missing = 0.0_f64;
            for (low, high) in intervals {
                missing += f64::from((low - end).max(0.0));
                end = end.max(high);
            }
            missing += f64::from((field.high.y - end).max(0.0));
            f64::from(right - left) * missing
        })
        .sum()
}

fn gutter_bands(cell: Tile, padding: Vec2) -> impl Iterator<Item = Tile> {
    (0..2).flat_map(move |axis| {
        let mut low = cell;
        let mut high = cell;
        low.high[axis] = (cell.low[axis] + padding[axis]).min(cell.high[axis]);
        high.low[axis] = (cell.high[axis] - padding[axis]).max(cell.low[axis]);
        [low, high]
    })
}

pub(crate) fn verify(
    program: &Program,
    field: Tile,
    gutter: f32,
    start: usize,
    end: usize,
) -> anyhow::Result<()> {
    let padding = Vec2::splat(gutter) / framing::VIEWPORT;
    let mut previous = None::<super::Layout>;
    let mut previous_trails = Vec::new();
    for tick in start..=end {
        let layout = program.sample(tick, &[]);
        let trails = program.trails(tick);
        if program
            .phases
            .iter()
            .any(|phase| phase.start <= tick && tick < phase.end)
        {
            previous = None;
        } else {
            if previous.as_ref().is_some_and(|last| {
                last.tiles == layout.tiles && last.gutters == layout.gutters
            }) && trails == previous_trails
            {
                continue;
            }
            previous = Some(layout.clone());
            previous_trails.clone_from(&trails);
        }
        if layout.tiles.iter().all(Option::is_none) || program.archiving(tick) {
            continue;
        }
        let mut rectangles: Vec<_> = layout
            .tiles
            .iter()
            .flatten()
            .copied()
            .chain(trails.into_iter().map(|(_, tile)| tile))
            .filter(|tile| tile.high.cmpgt(tile.low).all())
            .map(|tile| Tile {
                low: tile.low.max(field.low),
                high: tile.high.min(field.high),
            })
            .collect();
        let mut cells: Vec<_> = layout
            .gutters
            .iter()
            .flatten()
            .copied()
            .map(|cell| (cell, padding))
            .collect();
        if let Some(phase) = program
            .phases
            .iter()
            .rev()
            .find(|phase| phase.start <= tick)
            && tick < phase.end
            && let Action::Swap(swap) = &phase.action
        {
            cells.extend(swap.gutter_cells(tick - phase.start));
        }
        rectangles.extend(
            cells
                .into_iter()
                .flat_map(|(cell, padding)| gutter_bands(cell, padding)),
        );
        let missing = uncovered(field, &rectangles);
        ensure!(
            missing <= f64::from(1e-6 * field.area().max(1.0)),
            "non-gutter background at tick {tick}: uncovered area {missing}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_overlap_cannot_hide_an_uncovered_strip() {
        let field = Tile {
            low: Vec2::ZERO,
            high: Vec2::ONE,
        };
        let left = Tile {
            high: Vec2::new(0.5, 1.0),
            ..field
        };
        assert_eq!(uncovered(field, &[left, left]), 0.5);
        assert_eq!(uncovered(field, &[field]), 0.0);
        let outside = Tile {
            low: Vec2::new(-1.0, 0.5),
            high: Vec2::new(0.0, 2.0),
        };
        assert_eq!(uncovered(field, &[field, outside]), 0.0);
        assert_eq!(uncovered(field, &[left, outside]), 0.5);
    }

    #[test]
    fn gutters_can_consume_a_thin_tail_but_not_a_wide_one() {
        for width in [3.0, 10.0] {
            let field = Tile {
                low: Vec2::ZERO,
                high: Vec2::new(width, 100.0),
            };
            let gutters: Vec<_> = gutter_bands(field, Vec2::splat(2.0)).collect();
            assert_eq!(uncovered(field, &gutters) > 0.0, width > 4.0);
        }
    }
}
