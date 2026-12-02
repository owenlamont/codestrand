use rayon::prelude::*;
use std::cmp::Ordering;

use super::{Layout, Space, Tile, columns::Column};
use crate::tile_planner::{layout::packing::MIN_TILE_SIDE_PX, model::framing};

const FLOOR_STEPS: u32 = 64;
const WATER_FILL_STEPS: usize = 64;
const WIDE_CAP: f64 = 5.0;
const TALL_CAP: f64 = 2.0;

#[derive(Clone, Debug, PartialEq)]
struct Band {
    start: usize,
    stop: usize,
    width: f64,
    heights: Vec<f64>,
    cost: f64,
}

#[derive(Clone, Copy, Debug)]
struct Score {
    displacement: usize,
    cost: f64,
}

impl Score {
    fn compare(self, other: Self) -> Ordering {
        self.displacement
            .cmp(&other.displacement)
            .then_with(|| self.cost.total_cmp(&other.cost))
    }
}

struct State {
    band: usize,
    columns: usize,
    previous: Option<usize>,
    score: Score,
}

struct Field {
    width: f64,
    height: f64,
    gap: f64,
    minimum_heads: Vec<glam::DVec2>,
    compensate_gutters: bool,
}

impl Field {
    fn pair(&self, weights: &[f64], previous_columns: usize) -> Option<Vec<Band>> {
        if weights.len() != 2 {
            return None;
        }
        let share = weights[0] / weights.iter().sum::<f64>();
        let split = |available: f64, minimum: f64, maximum: f64| {
            let low = minimum.max(available - maximum).max(available * 0.5);
            let high = maximum.min(available - minimum);
            (low <= high).then(|| (available * share).clamp(low, high))
        };
        let width = self.width - self.gap;
        let height = self.height - self.gap;
        let floor = self.minimum_heads.iter().copied().fold(
            glam::DVec2::splat(f64::from(MIN_TILE_SIDE_PX)),
            glam::DVec2::max,
        ) + glam::DVec2::splat(0.001);
        let stacked = split(
            self.height - 2.0 * self.gap,
            floor.y.max(width / WIDE_CAP),
            width * TALL_CAP,
        )
        .map(|first| {
            let total = self.height - 2.0 * self.gap;
            (
                first / total,
                vec![Band {
                    start: 0,
                    stop: 2,
                    width: self.width,
                    heights: vec![first + self.gap, total - first + self.gap],
                    cost: 0.0,
                }],
            )
        });
        let adjacent = split(
            self.width - 2.0 * self.gap,
            floor.x.max(height / TALL_CAP),
            height * WIDE_CAP,
        )
        .map(|first| {
            let total = self.width - 2.0 * self.gap;
            (
                first / total,
                [first, total - first]
                    .into_iter()
                    .enumerate()
                    .map(|(index, width)| Band {
                        start: index,
                        stop: index + 1,
                        width: width + self.gap,
                        heights: vec![self.height],
                        cost: 0.0,
                    })
                    .collect::<Vec<_>>(),
            )
        });
        let error = |actual: f64| {
            (actual / share - 1.0)
                .abs()
                .max(((1.0 - actual) / (1.0 - share) - 1.0).abs())
        };
        [stacked, adjacent]
            .into_iter()
            .flatten()
            .min_by(|(a, first), (b, second)| {
                error(*a).total_cmp(&error(*b)).then_with(|| {
                    first
                        .len()
                        .abs_diff(previous_columns)
                        .cmp(&second.len().abs_diff(previous_columns))
                })
            })
            .map(|(_, bands)| bands)
    }

    fn band(
        &self,
        weights: &[f64],
        start: usize,
        stop: usize,
        total: f64,
        columns: usize,
        blend: f64,
    ) -> Option<Band> {
        let selected = &weights[start..stop];
        let mass = selected.iter().sum::<f64>() / total;
        let share = if columns == 0 {
            mass
        } else {
            (1.0 - blend) * mass
                + blend / f64::from(u32::try_from(columns).expect("bounded columns"))
        };
        let members =
            f64::from(u32::try_from(selected.len()).expect("bounded repositories"));
        let compensation = if self.compensate_gutters {
            // More rows lose more visible area to gutters. These width corrections
            // sum to zero across the selected columns, preserving the field width.
            let mean = f64::from(u32::try_from(weights.len()).expect("bounded rows"))
                / f64::from(u32::try_from(columns).expect("bounded columns"));
            self.gap * (members - mean)
        } else {
            0.0
        };
        let width = self.width * share + compensation;
        let minimum = self
            .minimum_heads
            .get(start..stop)
            .unwrap_or_default()
            .iter()
            .copied()
            .fold(
                glam::DVec2::splat(f64::from(MIN_TILE_SIDE_PX)),
                glam::DVec2::max,
            );
        let low = (minimum.y + self.gap + 0.001)
            .max((width - self.gap) / WIDE_CAP + self.gap);
        let high = TALL_CAP * (width - self.gap) + self.gap;
        if width < minimum.x + self.gap + 0.001
            || low * members > self.height
            || high * members < self.height
        {
            return None;
        }
        let mut lower = 0.0;
        let mut upper = self.height / selected.last().copied()?;
        for _ in 0..WATER_FILL_STEPS {
            let factor = f64::midpoint(lower, upper);
            if selected
                .iter()
                .map(|weight| (factor * weight).clamp(low, high))
                .sum::<f64>()
                < self.height
            {
                lower = factor;
            } else {
                upper = factor;
            }
        }
        let heights: Vec<_> = selected
            .iter()
            .map(|weight| (upper * weight).clamp(low, high))
            .collect();
        let cost = heights
            .iter()
            .zip(selected)
            .map(|(height, weight)| {
                (width * height / (self.width * self.height * weight / total))
                    .ln()
                    .powi(2)
            })
            .sum();
        Some(Band {
            start,
            stop,
            width,
            heights,
            cost,
        })
    }

    fn extensions(
        &self,
        band: &Band,
        bands: &[Band],
        states: &[State],
        previous: &[usize],
        cuts: &[usize],
        members: usize,
    ) -> Vec<Option<(usize, Score)>> {
        let mut best = vec![None::<(usize, Score)>; band.start + 2];
        for &index in previous {
            let previous = &states[index];
            let last = &bands[previous.band];
            if (last.width - self.gap)
                * (last.heights.last().expect("nonempty band") - self.gap)
                + 1e-8
                < (band.width - self.gap) * (band.heights[0] - self.gap)
            {
                continue;
            }
            let columns = previous.columns + 1;
            let displacement = cuts.get(columns - 1).map_or_else(
                || if cuts.is_empty() { 0 } else { members },
                |cut| band.stop.abs_diff(*cut),
            );
            let score = Score {
                displacement: previous.score.displacement + displacement,
                cost: previous.score.cost + band.cost,
            };
            if best[columns].is_none_or(|(_, old)| score.compare(old).is_lt()) {
                best[columns] = Some((index, score));
            }
        }
        best
    }
    fn partition(
        &self,
        weights: &[f64],
        cuts: &[usize],
        columns: usize,
        blend: f64,
    ) -> Option<(Score, Vec<Band>)> {
        let total = weights.iter().sum();
        let mut bands = Vec::<Band>::new();
        let mut states = Vec::<State>::new();
        let mut ending = vec![Vec::<usize>::new(); weights.len() + 1];
        let candidates: Vec<_> = (1..=weights.len())
            .into_par_iter()
            .map(|stop| {
                (0..stop)
                    .map(|start| self.band(weights, start, stop, total, columns, blend))
                    .collect::<Vec<_>>()
            })
            .collect();
        for (row, candidates) in candidates.into_iter().enumerate() {
            let stop = row + 1;
            for (start, candidate) in candidates.into_iter().enumerate() {
                let Some(band) = candidate else {
                    continue;
                };
                let band_index = bands.len();
                if start == 0 {
                    ending[stop].push(states.len());
                    states.push(State {
                        band: band_index,
                        columns: 1,
                        previous: None,
                        score: Score {
                            displacement: cuts
                                .first()
                                .map_or(0, |cut| stop.abs_diff(*cut)),
                            cost: band.cost,
                        },
                    });
                    bands.push(band);
                    continue;
                }
                for (columns, (previous, score)) in self
                    .extensions(
                        &band,
                        &bands,
                        &states,
                        &ending[start],
                        cuts,
                        weights.len(),
                    )
                    .into_iter()
                    .enumerate()
                    .filter_map(|(columns, candidate)| {
                        candidate.map(|candidate| (columns, candidate))
                    })
                {
                    ending[stop].push(states.len());
                    states.push(State {
                        band: band_index,
                        columns,
                        previous: Some(previous),
                        score,
                    });
                }
                bands.push(band);
            }
        }
        let score = |index: usize| {
            let state = &states[index];
            Score {
                displacement: state.score.displacement
                    + cuts.len().saturating_sub(state.columns) * weights.len(),
                ..state.score
            }
        };
        let best = *ending[weights.len()]
            .iter()
            .filter(|&&index| columns == 0 || states[index].columns == columns)
            .min_by(|&&a, &&b| score(a).compare(score(b)))?;
        let best_score = score(best);
        let mut cursor = Some(best);
        let mut result = Vec::new();
        while let Some(index) = cursor {
            result.push(bands[states[index].band].clone());
            cursor = states[index].previous;
        }
        result.reverse();
        Some((best_score, result))
    }

    fn choose(&self, weights: &[f64], cuts: &[usize], blend: f64) -> Option<Vec<Band>> {
        if blend == 0.0 && !self.compensate_gutters {
            return self
                .partition(weights, cuts, 0, blend)
                .map(|(_, bands)| bands);
        }
        (1..=weights.len())
            .filter(|&columns| {
                let count = f64::from(u32::try_from(columns).expect("bounded columns"));
                let members = f64::from(
                    u32::try_from(weights.len()).expect("bounded repositories"),
                );
                let minimum = f64::from(MIN_TILE_SIDE_PX) + self.gap + 0.001;
                // Each column needs H / (2w - gap) rows. Cauchy bounds their sum
                // below by H * columns² / (2W - columns * gap).
                count * minimum <= self.width
                    && count * (self.height / minimum).floor() >= members
                    && self.height * count * count
                        <= members
                            * (TALL_CAP * (self.width - count * self.gap)
                                + count * self.gap)
                            + 1e-8
            })
            .filter_map(|columns| self.partition(weights, cuts, columns, blend))
            .min_by(|(a, _), (b, _)| a.compare(*b))
            .map(|(_, bands)| bands)
    }
}

pub(super) fn select(
    space: Space,
    counts: &[f32],
    active: &[bool],
    previous: &Layout,
) -> Layout {
    let mut order: Vec<_> = active
        .iter()
        .enumerate()
        .filter_map(|(id, &live)| live.then_some(id))
        .collect();
    order.sort_by(|&a, &b| counts[b].total_cmp(&counts[a]).then(a.cmp(&b)));
    if let Some(layout) = select_order(space, counts, &order, previous, false) {
        return layout;
    }
    for descending in [false, true] {
        order.sort_by(|&a, &b| {
            counts[b]
                .total_cmp(&counts[a])
                .then_with(|| {
                    let widths = previous
                        .minimum_head(a)
                        .x
                        .total_cmp(&previous.minimum_head(b).x);
                    if descending { widths.reverse() } else { widths }
                })
                .then(a.cmp(&b))
        });
        if let Some(layout) = select_order(space, counts, &order, previous, false)
            .or_else(|| select_order(space, counts, &order, previous, true))
        {
            return layout;
        }
    }
    panic!("field admits a title-aware sorted partition");
}

fn select_order(
    space: Space,
    counts: &[f32],
    order: &[usize],
    previous: &Layout,
    compensate_gutters: bool,
) -> Option<Layout> {
    let result = Layout {
        minimum_heads: previous.minimum_heads.clone(),
        tiles: vec![None; counts.len()],
        gutters: vec![None; counts.len()],
        columns: Vec::new(),
    };
    if order.is_empty() {
        return Some(result);
    }
    let field = space.field(super::super::GUTTER_MARGIN);
    let size = field.pixels().as_dvec2();
    let geometry = Field {
        width: size.x,
        height: size.y,
        gap: f64::from(space.gap),
        minimum_heads: order
            .iter()
            .map(|&id| previous.minimum_head(id).as_dvec2())
            .collect(),
        compensate_gutters,
    };
    let weights: Vec<_> = order
        .iter()
        .map(|&id| f64::from(counts[id].max(1.0)))
        .collect();
    let maximum = weights[0];
    let pair = geometry.pair(&weights, previous.columns.len());
    let (weights, bands, blend) = pair
        .map(|bands| (weights.clone(), bands, 0.0))
        .or_else(|| {
            (0..=FLOOR_STEPS).find_map(|step| {
                let blend = f64::from(step) / f64::from(FLOOR_STEPS);
                let floor = maximum * blend;
                let adjusted: Vec<_> =
                    weights.iter().map(|weight| weight.max(floor)).collect();
                geometry
                    .choose(&adjusted, &[], blend)
                    .map(|bands| (adjusted, bands, blend))
            })
        })?;
    let bands = if weights.len() != 2
        && previous.tiles.iter().flatten().count() == order.len()
    {
        let mut cut = 0;
        let cuts: Vec<_> = previous
            .columns
            .iter()
            .map(|column| {
                cut += column.members().count();
                cut
            })
            .collect();
        geometry
            .choose(&weights, &cuts, blend)
            .expect("membership preference preserves feasibility")
    } else {
        bands
    };
    Some(place(space, order, bands, geometry.height, result))
}

fn place(
    space: Space,
    order: &[usize],
    bands: Vec<Band>,
    height: f64,
    mut result: Layout,
) -> Layout {
    let field = space.field(super::super::GUTTER_MARGIN);
    let scale = framing::VIEWPORT.as_dvec2() * 0.5;
    let origin = field.low.as_dvec2() * scale;
    let mut left = origin.x;
    let columns = bands.len();
    for (index, band) in bands.into_iter().enumerate() {
        let upward = index % 2 == 1;
        let members = &order[band.start..band.stop];
        let mut cursor = 0.0;
        for (row, (&id, row_height)) in members.iter().zip(band.heights).enumerate() {
            let (low, high) = if upward {
                (cursor, cursor + row_height)
            } else {
                (height - cursor - row_height, height - cursor)
            };
            let mut cell = if order.len() == 1 {
                field
            } else {
                Tile {
                    low: (glam::DVec2::new(left, origin.y + low) / scale).as_vec2(),
                    high: (glam::DVec2::new(left + band.width, origin.y + high)
                        / scale)
                        .as_vec2(),
                }
            };
            if index == 0 {
                cell.low.x = field.low.x;
            }
            if index + 1 == columns {
                cell.high.x = field.high.x;
            }
            if (upward && row == 0) || (!upward && row + 1 == members.len()) {
                cell.low.y = field.low.y;
            }
            if (!upward && row == 0) || (upward && row + 1 == members.len()) {
                cell.high.y = field.high.y;
            }
            let padding = glam::Vec2::splat(space.gap) / framing::VIEWPORT;
            result.gutters[id] = Some(cell);
            result.tiles[id] = Some(Tile {
                low: cell.low + padding,
                high: cell.high - padding,
            });
            cursor += row_height;
        }
        result.columns.push(Column {
            rows: members.iter().map(|&id| vec![id]).collect(),
            upward,
            reversed: vec![false; members.len()],
        });
        left += band.width;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_rank_tiles_can_group_their_wide_titles() {
        let previous = Layout {
            minimum_heads: vec![
                glam::Vec2::new(800.0, 16.0),
                glam::Vec2::new(24.0, 16.0),
                glam::Vec2::new(800.0, 16.0),
            ]
            .into(),
            ..Layout::default()
        };
        for gap in [0.0, 4.0] {
            for counts in [[11.0, 10.0, 10.0], [11.0, 11.0, 10.0]] {
                let space = Space::new(gap, 1.0);
                let layout = select(space, &counts, &[true; 3], &previous);
                assert!(layout.heads_fit());
                super::super::sequence::Sequence::new(
                    layout.clone(),
                    layout,
                    Vec::new(),
                )
                .audit(space);
            }
        }
    }

    #[test]
    fn settled_partitions_keep_the_exact_outer_field() {
        for gap in [0.0, 4.0, 20.0] {
            let space = Space::new(gap, 1.0);
            for count in [2, 3, 5, 30] {
                let weights: Vec<_> = (1..=count)
                    .map(|weight| f32::from(u16::try_from(weight).unwrap()))
                    .collect();
                let layout =
                    select(space, &weights, &vec![true; count], &Layout::default());
                assert_eq!(
                    super::super::geometry::gutter_bounds(&layout),
                    Some(space.field(super::super::super::GUTTER_MARGIN))
                );
            }
        }
    }

    #[test]
    fn two_tiles_minimize_worst_relative_visible_share_error() {
        for (width, height, exact_share) in
            [(1248.0, 636.0, false), (1600.0, 600.0, true)]
        {
            let field = Field {
                width,
                height,
                gap: 4.0,
                minimum_heads: Vec::new(),
                compensate_gutters: false,
            };
            let bands = field.pair(&[75.0, 25.0], 0).unwrap();
            let areas: Vec<_> = bands
                .iter()
                .flat_map(|band| {
                    band.heights
                        .iter()
                        .map(|height| (band.width - field.gap) * (height - field.gap))
                })
                .collect();
            let share = areas[0] / areas.iter().sum::<f64>();
            let expected = crate::tile_planner::diagnostics::nearest_two_tile_share(
                glam::DVec2::new(width, height),
                field.gap,
                0.75,
            );
            assert!((share - expected).abs() < 0.001, "{share} vs {expected}");
            if exact_share {
                assert!((share - 0.75).abs() < 0.001);
            }
        }
    }

    #[test]
    fn feasible_column_filter_matches_exhaustive_selection() {
        let field = Field {
            width: 1248.0,
            height: 636.0,
            gap: 4.0,
            minimum_heads: Vec::new(),
            compensate_gutters: false,
        };
        for count in [1, 2, 4, 8, 16, 32, 64, 128, 256] {
            let weights: Vec<_> = (1..=count).rev().map(f64::from).collect();
            for blend in [1.0 / 64.0, 2.0 / 64.0, 1.0] {
                let reference = (1..=weights.len())
                    .filter_map(|columns| {
                        field.partition(&weights, &[], columns, blend)
                    })
                    .min_by(|(a, _), (b, _)| a.compare(*b))
                    .map(|(_, bands)| bands);
                assert_eq!(
                    field.choose(&weights, &[], blend),
                    reference,
                    "count={count} blend={blend}"
                );
            }
        }
    }

    #[test]
    fn equal_counts_across_columns_keep_visible_area_order() {
        let counts = [
            23.0, 38.0, 20.0, 24.0, 34.0, 9.0, 7.0, 23.0, 20.0, 12.0, 6.0, 27.0, 22.0,
            42.0,
        ];
        let layout = select(
            Space::new(4.0, 1.667_300_7),
            &counts,
            &[true; 14],
            &Layout::default(),
        );
        let tiles: Vec<_> = layout
            .columns
            .iter()
            .flat_map(Column::members)
            .map(|id| layout.tiles[id].unwrap())
            .collect();
        assert!(
            tiles
                .windows(2)
                .all(|pair| pair[0].area() + 1e-6 >= pair[1].area()),
            "visible areas: {:?}",
            tiles.iter().map(|tile| tile.area()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn four_equal_tiles_use_two_columns_to_meet_caps() {
        let layout = select(
            Space::new(4.0, 1.0),
            &[1.0; 4],
            &[true; 4],
            &Layout::default(),
        );
        assert_eq!(layout.columns.len(), 2);
        assert!(
            layout
                .tiles
                .into_iter()
                .flatten()
                .all(|tile| (0.5 - 1e-5..=5.0 + 1e-5).contains(&tile.ground_aspect()))
        );
    }

    #[test]
    fn extreme_counts_keep_exact_order_and_asymmetric_caps() {
        for repositories in [1, 2, 3, 4, 8, 16, 32, 64, 128, 256] {
            let counts: Vec<_> = (0..repositories)
                .map(|id| if id == 0 { 100_000.0 } else { 1.0 })
                .collect();
            let layout = select(
                Space::new(4.0, 2.0),
                &counts,
                &vec![true; repositories],
                &Layout::default(),
            );
            let cells: Vec<_> = layout
                .columns
                .iter()
                .flat_map(Column::members)
                .map(|id| layout.tiles[id].unwrap())
                .collect();
            assert!(
                cells
                    .windows(2)
                    .all(|pair| pair[0].area() + 1e-6 >= pair[1].area())
            );
            for tile in layout.tiles.into_iter().flatten() {
                assert!(tile.pixels().min_element() >= 16.0 - 0.001);
                assert!((0.5 - 1e-5..=5.0 + 1e-5).contains(&tile.ground_aspect()));
            }
        }
    }
}
