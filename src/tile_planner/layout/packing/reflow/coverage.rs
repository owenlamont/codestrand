use glam::Vec2;

use super::Tile;

pub(crate) fn uncovered(field: Tile, rectangles: &[Tile]) -> f64 {
    let mut rectangles: Vec<_> = rectangles
        .iter()
        .map(|tile| Tile {
            low: tile.low.max(field.low),
            high: tile.high.min(field.high),
        })
        .filter(|tile| tile.high.cmpgt(tile.low).all())
        .collect();
    rectangles.sort_by(|a, b| a.low.y.total_cmp(&b.low.y));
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
            let intervals = rectangles
                .iter()
                .filter(|tile| tile.low.x <= left && tile.high.x >= right)
                .map(|tile| (tile.low.y, tile.high.y));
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

pub(crate) fn gutter_bands(cell: Tile, padding: Vec2) -> impl Iterator<Item = Tile> {
    (0..2).flat_map(move |axis| {
        let mut low = cell;
        let mut high = cell;
        low.high[axis] = (cell.low[axis] + padding[axis]).min(cell.high[axis]);
        high.low[axis] = (cell.high[axis] - padding[axis]).max(cell.low[axis]);
        [low, high]
    })
}

/// Whether every gutter band left visible by `glass` reaches the field's edge through
/// other visible bands. A band under glass, such as one around a head inside its own
/// tail, shows no background, so it neither needs an outlet nor provides one.
pub(super) fn gutters_connected(field: Tile, bands: &[Tile], glass: &[Tile]) -> bool {
    const ROUNDING: f32 = 1e-6;
    let mut reached = Vec::new();
    let mut pending = Vec::new();
    for &band in bands {
        if !band.high.cmpgt(band.low).all()
            || uncovered(band, glass) <= 1e-3 * f64::from(band.area())
        {
            continue;
        }
        if (band.low - field.low).min_element() <= ROUNDING
            || (field.high - band.high).min_element() <= ROUNDING
        {
            reached.push(band);
        } else {
            pending.push(band);
        }
    }
    let mut cursor = 0;
    while let Some(&band) = reached.get(cursor) {
        reached.extend(pending.extract_if(.., |other| {
            let span = band.high.min(other.high) - band.low.max(other.low);
            span.min_element() >= -ROUNDING && span.max_element() > ROUNDING
        }));
        cursor += 1;
    }
    pending.is_empty()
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

    #[test]
    fn an_interior_gutter_must_reach_the_perimeter() {
        let field = Tile {
            low: Vec2::ZERO,
            high: Vec2::ONE,
        };
        let interior = Tile {
            low: Vec2::splat(0.25),
            high: Vec2::splat(0.75),
        };
        let outlet = Tile {
            low: Vec2::new(0.0, 0.25),
            high: Vec2::splat(0.5),
        };
        assert!(!gutters_connected(field, &[interior], &[]));
        assert!(gutters_connected(field, &[interior], &[field]));
        assert!(gutters_connected(field, &[interior, outlet], &[]));
    }
}
