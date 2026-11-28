use super::{
    Birth, BirthBatch, Layout, Space, Tile, collapsed, compatible, retirement, swap,
};
use crate::{
    layout::packing::{
        BOUND, MIN_TILE_SIDE_PX, TILE_SPAN_EPSILON_PX, minimum_tile_span, timing,
    },
    model::{BIRTH_TICKS, count, framing, geometric_floor},
};
use bevy::math::Vec2;

const MAX_DONORS: usize = 8;
const WORST_ERROR_FACTOR: f32 = 1.15;

pub(super) fn plan(
    from: &Layout,
    space: Space,
    guest: usize,
    weights: &[f32],
    ticks: usize,
    single: Option<&Birth>,
) -> Option<Birth> {
    if from.tiles[guest].is_some()
        || weights[guest] <= 0.0
        || from
            .tiles
            .iter()
            .zip(weights)
            .any(|(tile, &files)| tile.is_some() && files >= weights[guest])
    {
        return None;
    }
    let field = retirement::gutter_bounds(from)?;
    let glass = retirement::rectangle_bounds(&from.tiles)?;
    let (area, live) = super::super::totals(&from.tiles, weights);
    let target = area * weights[guest] / (live + weights[guest]);
    if single
        .and_then(|birth| birth.end.tiles[guest])
        .is_some_and(|tile| tile.area() >= target)
    {
        return None;
    }
    let mut best = None;
    let settled_error = |birth: &Birth| {
        let tick = timing::reflow_ticks();
        let after = super::super::opening::plan_shift(space, &birth.end, weights, tick);
        density_error(after.as_ref().unwrap_or(&birth.end), glass, weights)
    };
    let (mut mean, control_worst) =
        single.map_or((f32::INFINITY, f32::INFINITY), settled_error);
    let pad = Vec2::splat(space.gap) / framing::VIEWPORT;
    let motion = Motion {
        from,
        field,
        glass,
        guest,
        pad,
        target,
        ticks,
    };
    let mut cells: Vec<_> = from
        .gutters
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(repo, cell)| Some((repo, cell?)))
        .collect();
    for (axis, high) in [(0, false), (0, true), (1, false), (1, true)] {
        let cross = 1 - axis;
        let side = Side { axis, high };
        cells.sort_unstable_by(|(a, first), (b, second)| {
            side.edge(*first)
                .total_cmp(&side.edge(*second))
                .then_with(|| first.low[cross].total_cmp(&second.low[cross]))
                .then_with(|| a.cmp(b))
        });
        for (first, &(repo, cell)) in cells.iter().enumerate() {
            let mut donors = vec![repo];
            let mut band = cell;
            for &(repo, next) in cells.iter().skip(first + 1).take(MAX_DONORS - 1) {
                if side.edge(next).to_bits() != side.edge(cell).to_bits()
                    || band.high[cross].to_bits() != next.low[cross].to_bits()
                {
                    break;
                }
                band.high[cross] = next.high[cross];
                donors.push(repo);
                let Some(birth) = motion.candidate(side, band, &donors) else {
                    continue;
                };
                let (candidate_mean, worst) = settled_error(&birth);
                if candidate_mean < mean
                    && worst <= control_worst * WORST_ERROR_FACTOR
                    && motion.certifies(&birth)
                {
                    mean = candidate_mean;
                    best = Some(birth);
                }
            }
        }
    }
    best
}

struct Motion<'a> {
    from: &'a Layout,
    field: Tile,
    glass: Tile,
    guest: usize,
    pad: Vec2,
    target: f32,
    ticks: usize,
}

#[derive(Clone, Copy)]
struct Side {
    axis: usize,
    high: bool,
}

impl Side {
    fn edge(self, tile: Tile) -> f32 {
        if self.high {
            tile.high[self.axis]
        } else {
            tile.low[self.axis]
        }
    }
}

impl Motion<'_> {
    fn candidate(&self, side: Side, band: Tile, donors: &[usize]) -> Option<Birth> {
        use super::super::lifecycle::glass_in_cell;

        let axis = side.axis;
        let cross = 1 - axis;
        let edge = side.edge(band);
        let pixels = framing::VIEWPORT[axis] * 0.5;
        let gap = self.pad[axis] * pixels;
        let band_glass = glass_in_cell(band, self.field, self.glass, self.pad);
        let cross_px = band_glass.pixels()[cross];
        let inset = (side.edge(band_glass) - edge).abs() * pixels;
        let minimum = minimum_tile_span(cross_px) + inset + gap + TILE_SPAN_EPSILON_PX;
        let presentation = count(usize::try_from(BIRTH_TICKS).ok()?) * 0.75;
        let schedule = count(self.ticks) * (1.0 - timing::birth_ramp(self.ticks));
        let travel = swap::MAX_EDGE_STEP_PX * schedule.min(presentation);
        let mut maximum =
            (cross_px * BOUND + inset + gap - TILE_SPAN_EPSILON_PX).min(travel);
        for &repo in donors {
            let tile = self.from.tiles[repo]?;
            let extent = tile.pixels();
            let outer_inset = (side.edge(tile) - edge).abs() * pixels;
            let slack = extent[axis] - minimum_tile_span(extent[cross]);
            maximum = maximum.min(slack + outer_inset - gap - TILE_SPAN_EPSILON_PX);
        }
        if minimum > maximum || cross_px < MIN_TILE_SIDE_PX {
            return None;
        }
        let depth =
            self.target * framing::VIEWPORT.element_product() / cross_px + inset + gap;
        let depth = depth.clamp(minimum, maximum) / pixels;
        let cut = if side.high {
            edge - depth
        } else {
            edge + depth
        };
        let mut guest_cell = band;
        if side.high {
            guest_cell.low[axis] = cut;
        } else {
            guest_cell.high[axis] = cut;
        }
        let guest_tile = glass_in_cell(guest_cell, self.field, self.glass, self.pad);
        let mut end = self.from.clone();
        end.gutters[self.guest] = Some(guest_cell);
        end.tiles[self.guest] = Some(guest_tile);
        for &repo in donors {
            let (mut tile, mut cell) = (end.tiles[repo]?, end.gutters[repo]?);
            if side.high {
                tile.high[axis] = cut - self.pad[axis];
                cell.high[axis] = cut;
            } else {
                tile.low[axis] = cut + self.pad[axis];
                cell.low[axis] = cut;
            }
            if !tile.is_settled_shape() {
                return None;
            }
            end.tiles[repo] = Some(tile);
            end.gutters[repo] = Some(cell);
        }
        let mut start = self.from.clone();
        start.tiles[self.guest] = Some(collapsed(guest_tile, axis, edge));
        start.gutters[self.guest] = Some(collapsed(guest_cell, axis, edge));
        (guest_tile.is_settled_shape() && swap::edge_travel(&start, &end) <= travel)
            .then_some(Birth {
                start,
                end,
                guest: self.guest,
                cut: None,
                has_donors: true,
            })
    }

    fn certifies(&self, birth: &Birth) -> bool {
        compatible(&birth.start.tiles, &birth.end.tiles)
            && compatible(&birth.start.gutters, &birth.end.gutters)
            && BirthBatch::certify(
                self.from,
                &[(0, self.ticks, self.guest)],
                0,
                self.ticks,
                |tick| birth.sample(birth.progress(tick, self.ticks)),
            )
            .is_some()
    }
}

fn density_error(layout: &Layout, field: Tile, weights: &[f32]) -> (f32, f32) {
    let live_tiles = layout
        .tiles
        .iter()
        .copied()
        .zip(weights)
        .filter_map(|(tile, &files)| Some((tile.filter(|_| files > 0.0)?, files)));
    let (area, live) = live_tiles
        .clone()
        .fold((0.0, 0.0), |(a, n), (tile, files)| {
            (a + tile.area(), n + files)
        });
    live_tiles
        .map(|(tile, files)| {
            let target =
                geometric_floor::minimum_area(tile, field).max(area * files / live);
            ((tile.area() / target - 1.0).abs(), files)
        })
        .fold((0.0, 0.0_f32), |(mean, worst), (error, files)| {
            (mean + error * files / live, worst.max(error))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::packing::{
        birth_presence,
        reflow::{lifecycle::glass_in_cell, retirement::Retirement},
    };

    #[test]
    fn a_large_birth_claims_space_from_both_aligned_donors() {
        let half = Vec2::new(480.0, 320.0) / framing::VIEWPORT;
        let field = Tile {
            low: -half,
            high: half,
        };
        let space = Space::new(4.0, 1.0);
        let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
        let mut donors = [field, field];
        donors[0].high.x = 0.0;
        donors[1].low.x = 0.0;
        let donor_tiles = donors.map(|cell| glass_in_cell(cell, field, field, padding));
        let opening = Layout {
            tiles: vec![Some(donor_tiles[0]), Some(donor_tiles[1]), None],
            gutters: vec![Some(donors[0]), Some(donors[1]), None],
        };
        let ready = [10.0, 10.0, 1.0];
        let forecast = [10.0, 10.0, 80.0];
        let birth =
            Birth::with_neighbours(&opening, space, 2, &ready, &forecast, 90).unwrap();
        let single = Birth::plan(&opening, space, 2, &ready, 90).unwrap();
        assert!(
            birth.end.tiles[2].unwrap().area()
                > 2.0 * single.end.tiles[2].unwrap().area()
        );
        for (donor, tile) in donor_tiles.into_iter().enumerate() {
            assert!(birth.end.tiles[donor].unwrap().area() < tile.area());
        }
        let mut previous = opening;
        for tick in 1..=90 {
            let current = birth.sample(birth_presence(tick));
            assert!(retirement::fills_field(&current, field));
            assert!(retirement::contained(&current));
            assert!(swap::edge_travel(&previous, &current) <= swap::MAX_EDGE_STEP_PX);
            assert!(
                current.tiles[..2]
                    .iter()
                    .flatten()
                    .all(|tile| tile.is_settled_shape())
            );
            previous = current;
        }
        let closure =
            Retirement::plan(previous, 2, space, 240, |_, tile| tile.area()).unwrap();
        assert!(retirement::fills_field(&closure.sample(0.0), field));
        assert!(closure.sample(0.0).tiles[2].is_none());
    }
}
