use anyhow::ensure;
use glam::Vec2;

use super::{Tile, aspect_fits, coverage::gutters_connected, paced::Program};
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
    let mut audit = PlaybackAudit::default();
    for tick in 0..=program.layout_tick(ticks - 1) {
        audit.tick(program, field, gutter, tick)?;
    }
    Ok(())
}

pub(crate) use super::coverage::{gutter_bands, uncovered};

#[derive(Default)]
pub(crate) struct PlaybackAudit {
    previous: Option<CoverFrame>,
    out_of_cap: Vec<usize>,
    pub longest_out_of_cap: usize,
    pub out_of_cap_tile_ticks: usize,
}

#[derive(PartialEq)]
struct CoverFrame {
    visible: Vec<Tile>,
    bands: Vec<Tile>,
    archive: Vec<Tile>,
}

impl PlaybackAudit {
    pub(crate) fn tick(
        &mut self,
        program: &Program,
        field: Tile,
        gutter: f32,
        tick: usize,
    ) -> anyhow::Result<()> {
        let layout = program.sample(tick);
        self.out_of_cap.resize(layout.tiles.len(), 0);
        for (id, (head, duration)) in
            layout.tiles.iter().zip(&mut self.out_of_cap).enumerate()
        {
            let Some(tile) = head else {
                *duration = 0;
                continue;
            };
            ensure!(
                tile.low.is_finite() && tile.high.is_finite(),
                "non-finite head at tick {tick}, repository {id}"
            );
            ensure!(
                tile.pixels().min_element() >= 16.0 - 0.001
                    || program.minimum_side_exempt(tick, id),
                "minimum side at tick {tick}, repository {id}: {:?}",
                tile.pixels()
            );
            if aspect_fits(*tile) {
                *duration = 0;
            } else {
                ensure!(
                    program.moving_tile(tick, id),
                    "settled aspect at tick {tick}, repository {id}: {:?}",
                    tile.pixels()
                );
                *duration += 1;
                self.longest_out_of_cap = self.longest_out_of_cap.max(*duration);
                self.out_of_cap_tile_ticks += 1;
            }
        }
        self.cover(program, field, gutter, tick, &layout)
    }

    fn cover(
        &mut self,
        program: &Program,
        field: Tile,
        gutter: f32,
        tick: usize,
        layout: &super::Layout,
    ) -> anyhow::Result<()> {
        let visible: Vec<_> = layout
            .tiles
            .iter()
            .flatten()
            .copied()
            .chain(program.trails(tick).into_iter().map(|(_, tile)| tile))
            .collect();
        if visible.is_empty() {
            self.previous = None;
            return Ok(());
        }
        let padding = Vec2::splat(gutter) / framing::VIEWPORT;
        let archive = program.archive_cells(tick);
        let bands: Vec<_> = layout
            .gutters
            .iter()
            .flatten()
            .copied()
            .chain(archive.iter().copied())
            .map(|cell| (cell, padding))
            .chain(program.gutter_cells(tick))
            .flat_map(|(cell, padding)| gutter_bands(cell, padding))
            .collect();
        let frame = CoverFrame {
            visible,
            bands,
            archive,
        };
        if self.previous.as_ref() == Some(&frame) {
            return Ok(());
        }
        let CoverFrame {
            visible,
            bands,
            archive,
        } = &frame;
        let tolerance = 1e-6 * field.area().max(1.0);
        for (index, tile) in visible.iter().enumerate() {
            ensure!(
                tile.low.is_finite() && tile.high.is_finite(),
                "non-finite tile at tick {tick}"
            );
            for other in &visible[..index] {
                let overlap = (tile.high.min(other.high) - tile.low.max(other.low))
                    .max(Vec2::ZERO);
                ensure!(
                    overlap.element_product() <= tolerance,
                    "overlap at tick {tick}"
                );
            }
        }
        ensure!(
            gutters_connected(field, bands, visible),
            "disconnected gutters at tick {tick}"
        );
        let rectangles: Vec<_> = visible
            .iter()
            .chain(bands)
            .chain(archive)
            .copied()
            .collect();
        let missing = uncovered(field, &rectangles);
        ensure!(
            missing <= f64::from(tolerance),
            "non-gutter background at tick {tick}: uncovered area {missing}"
        );
        self.previous = Some(frame);
        Ok(())
    }
}

pub(crate) fn verify(
    program: &Program,
    field: Tile,
    gutter: f32,
    start: usize,
    end: usize,
) -> anyhow::Result<()> {
    let mut audit = PlaybackAudit::default();
    for tick in start..=end {
        audit.cover(program, field, gutter, tick, &program.sample(tick))?;
    }
    Ok(())
}

/// Fails unless the columns of `layout` descend in width from the left and each column's
/// tiles descend in cell area.
pub(crate) fn width_then_area_order(layout: &super::Layout) -> anyhow::Result<()> {
    ensure!(
        super::endpoint::width_inversions(layout) == 0,
        "column widths {:?}",
        super::endpoint::column_widths(layout)
    );
    for column in &layout.columns {
        let areas: Vec<_> = column
            .members()
            .filter_map(|id| layout.gutters[id].map(Tile::area))
            .collect();
        ensure!(
            areas.is_sorted_by(|a, b| a + 1e-6 >= *b),
            "cell areas in a column {areas:?}"
        );
    }
    Ok(())
}
