use glam::Vec2;

use super::{Layout, Tile};

pub(super) fn gutter_bounds(layout: &Layout) -> Option<Tile> {
    rectangle_bounds(&layout.gutters)
}

pub(super) fn rectangle_bounds(rectangles: &[Option<Tile>]) -> Option<Tile> {
    rectangles
        .iter()
        .flatten()
        .copied()
        .reduce(|bounds, cell| Tile {
            low: bounds.low.min(cell.low),
            high: bounds.high.max(cell.high),
        })
}

pub(super) fn glass_in_cell(cell: Tile, field: Tile, glass: Tile, gap: Vec2) -> Tile {
    Tile {
        low: Vec2::select(cell.low.cmpeq(field.low), glass.low, cell.low + gap),
        high: Vec2::select(cell.high.cmpeq(field.high), glass.high, cell.high - gap),
    }
}

#[cfg(test)]
pub(crate) fn settled_glass_error_px(
    before: &Layout,
    after: &Layout,
    space: super::Space,
) -> f32 {
    use crate::tile_planner::model::framing;
    use glam::Vec2;

    let Some(field) = gutter_bounds(after) else {
        return if after.tiles.iter().any(Option::is_some) {
            f32::INFINITY
        } else {
            0.0
        };
    };
    if !fills_field(after, field) {
        return f32::INFINITY;
    }
    let visible = if Some(field) == gutter_bounds(before) {
        rectangle_bounds(&before.tiles).unwrap()
    } else if field == space.field(super::super::GUTTER_MARGIN) {
        space.field(framing::MARGIN)
    } else {
        return f32::INFINITY;
    };
    let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
    let pixels = framing::VIEWPORT * 0.5;
    after
        .tiles
        .iter()
        .zip(&after.gutters)
        .map(|(&glass, &cell)| match (glass, cell) {
            (Some(glass), Some(cell)) => {
                let expected = glass_in_cell(cell, field, visible, padding);
                let error = (glass.low - expected.low)
                    .abs()
                    .max((glass.high - expected.high).abs());
                (error * pixels).max_element()
            }
            (None, None) => 0.0,
            _ => f32::INFINITY,
        })
        .fold(0.0, f32::max)
}
#[cfg(test)]
pub(super) fn fills_field(layout: &Layout, field: Tile) -> bool {
    let tolerance = Vec2::splat(1e-6);
    let area = layout
        .gutters
        .iter()
        .flatten()
        .map(|tile| f64::from(tile.area()))
        .sum::<f64>();
    (f64::from(field.area()) - area).abs() <= f64::from(1e-6 * field.area().max(1.0))
        && layout.gutters.iter().flatten().all(|tile| {
            tile.low.cmpge(field.low - tolerance).all()
                && tile.high.cmple(field.high + tolerance).all()
                && tile.low.cmple(tile.high).all()
        })
        && super::compatible(&layout.gutters, &layout.gutters)
}
