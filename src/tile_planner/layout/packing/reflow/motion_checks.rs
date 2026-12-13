use anyhow::ensure;
use glam::Vec2;

use super::{Tile, paced::Program};
use crate::tile_planner::model::framing;

pub(crate) fn history_timing(
    program: &Program,
    timeline: crate::tile_planner::Timeline<'_>,
) -> anyhow::Result<()> {
    for tick in 0..=program.last_tick() {
        let layout = program.sample(tick);
        let source = program.source_tick(tick);
        let now = u64::try_from(source).expect("bounded tick");
        for (repository, (&(start, end), exit)) in
            timeline.births.iter().zip(timeline.archives).enumerate()
        {
            let visible =
                layout.tiles[repository].is_some_and(|tile| tile.area() > 0.0);
            ensure!(
                source.saturating_add(60) >= start || !visible,
                "early birth at tick {tick}, repository {repository}"
            );
            // A closing tile may vanish any time after its exit starts: closes have a
            // fixed duration, not one that fills the exit window.
            let alive = source >= end.saturating_add(60)
                && exit.is_none_or(|exit| now.saturating_add(60) < exit.start);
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
    hard(program, field, gutter, counts.len())
}

pub(crate) fn hard(
    program: &Program,
    field: Tile,
    gutter: f32,
    ticks: usize,
) -> anyhow::Result<()> {
    let ticks = program.layout_tick(ticks - 1) + 1;
    verify(program, field, gutter, 0, ticks - 1)?;
    let mut previous = Vec::new();
    for tick in 0..ticks {
        let layout = program.sample(tick);
        for (id, tile) in layout.tiles.iter().enumerate() {
            let Some(tile) = tile else { continue };
            ensure!(
                tile.low.is_finite() && tile.high.is_finite(),
                "non-finite tile at {tick}"
            );
            ensure!(
                program.minimum_side_exempt(tick, id)
                    || tile.pixels().min_element() >= 16.0 - 0.001,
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

pub(crate) use super::coverage::{gutter_bands, uncovered};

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
        let layout = program.sample(tick);
        let trails = program.trails(tick);
        if program
            .events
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
        cells.extend(program.gutter_cells(tick));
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
