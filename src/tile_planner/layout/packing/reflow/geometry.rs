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
pub(crate) fn settled_glass_error_px(after: &Layout, space: super::Space) -> f32 {
    use crate::tile_planner::model::framing;
    use glam::Vec2;

    let Some(_) = gutter_bounds(after) else {
        return if after.tiles.iter().any(Option::is_some) {
            f32::INFINITY
        } else {
            0.0
        };
    };
    let field = space.field(super::super::GUTTER_MARGIN);
    if !fills_field(after, field) {
        return f32::INFINITY;
    }
    let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
    let pixels = framing::VIEWPORT * 0.5;
    after
        .tiles
        .iter()
        .zip(&after.gutters)
        .map(|(&glass, &cell)| match (glass, cell) {
            (Some(glass), Some(cell)) => {
                let expected = Tile {
                    low: cell.low + padding,
                    high: cell.high - padding,
                };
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
        && layout.gutters.iter().enumerate().all(|(i, cell)| {
            cell.is_none_or(|a| {
                layout.gutters[..i]
                    .iter()
                    .flatten()
                    .all(|&b| !super::sequence::overlap(a, b))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settled_rows_allow_roundoff_at_the_shared_seam() {
        let field = Tile {
            low: Vec2::ZERO,
            high: Vec2::ONE,
        };
        let seam = 0.204_376_43_f32;
        let row = |low, high| {
            Some(Tile {
                low: Vec2::new(0.0, low),
                high: Vec2::new(1.0, high),
            })
        };
        let mut layout = Layout {
            gutters: vec![row(0.0, seam.next_up()), row(seam, 1.0)],
            ..Layout::default()
        };
        assert!(fills_field(&layout, field));

        // Equal areas can conceal a gap at the top and an overlap at the seam.
        layout.gutters[1] = row(seam - 0.01, 0.99);
        assert!(!fills_field(&layout, field));
    }

    #[test]
    fn settled_glass_uses_configured_gutters_and_detects_missing_geometry() {
        for gap in [0.0, 4.0, 20.0] {
            let space = super::super::Space::new(gap, 1.0);
            let layout = super::super::endpoint::select(
                space,
                &[2.0, 1.0],
                &[true; 2],
                &Layout::default(),
            );
            assert!(settled_glass_error_px(&layout, space) <= 0.01);
            let mut missing_glass = layout.clone();
            missing_glass.tiles[0].as_mut().unwrap().high.x -=
                2.0 / crate::tile_planner::model::framing::VIEWPORT.x;
            assert!(settled_glass_error_px(&missing_glass, space) > 0.99);
            let mut missing_territory = layout;
            missing_territory.tiles[0] = None;
            missing_territory.gutters[0] = None;
            assert!(settled_glass_error_px(&missing_territory, space).is_infinite());
        }
    }
}
