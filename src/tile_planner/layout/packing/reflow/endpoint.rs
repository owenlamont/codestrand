use rayon::prelude::*;
use std::cmp::Ordering;

use super::{Layout, Space, Tile, columns::Column};
use crate::tile_planner::{layout::packing::MIN_TILE_SIDE_PX, model::framing};

const FLOOR_STEPS: u32 = 64;
const WATER_FILL_STEPS: usize = 64;
pub(super) const WIDE_CAP: f64 = 5.0;
pub(super) const TALL_CAP: f64 = 2.0;
/// Rank 4's share tolerance, within which column widths may be evened into order.
const SHARE_TOLERANCE: f64 = 0.2;

fn count_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).expect("bounded columns"))
}

/// The largest relative gap between a tile's share of the area in `bands` and its share
/// of `weights`.
fn deviation(weights: &[f64], bands: &[Band]) -> f64 {
    let total: f64 = weights.iter().sum();
    let areas: Vec<_> = bands
        .iter()
        .flat_map(|band| band.heights.iter().map(move |height| band.width * height))
        .collect();
    let area: f64 = areas.iter().sum();
    weights
        .iter()
        .zip(&areas)
        .map(|(weight, tile)| ((tile / area) / (weight / total) - 1.0).abs())
        .fold(0.0, f64::max)
}

/// Whether `bands` never widen from one column to the next.
fn descending(bands: &[Band]) -> bool {
    bands
        .windows(2)
        .all(|pair| pair[0].width + 1e-6 >= pair[1].width)
}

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
    fit_titles: bool,
    /// Keeps each column no wider than the one before it in count order, so the columns
    /// descend in width and the tiles in area along the snake without reordering.
    ordered: bool,
}

impl Field {
    fn minimum(&self, start: usize, stop: usize) -> glam::DVec2 {
        self.minimum_heads
            .get(start..stop)
            .unwrap_or_default()
            .iter()
            .copied()
            .fold(
                glam::DVec2::splat(f64::from(MIN_TILE_SIDE_PX)),
                glam::DVec2::max,
            )
    }

    fn minimum_width(&self, start: usize, stop: usize) -> f64 {
        let rows = f64::from(u32::try_from(stop - start).expect("bounded rows"));
        (self.minimum(start, stop).x + self.gap + 0.001)
            .max((self.height / rows - self.gap) / TALL_CAP + self.gap)
    }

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
        .filter(|_| width >= floor.x)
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
        .filter(|_| height >= floor.y)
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
        let compensation = if self.fit_titles {
            // More rows lose more visible area to gutters. These width corrections
            // sum to zero across the selected columns, preserving the field width.
            let mean = f64::from(u32::try_from(weights.len()).expect("bounded rows"))
                / f64::from(u32::try_from(columns).expect("bounded columns"));
            self.gap * (members - mean)
        } else {
            0.0
        };
        let width = self.width * share + compensation;
        let width = if self.fit_titles {
            width.max(self.minimum_width(start, stop))
        } else {
            width
        };
        self.fitted_band(weights, start, stop, total, width)
    }

    fn fitted_band(
        &self,
        weights: &[f64],
        start: usize,
        stop: usize,
        total: f64,
        width: f64,
    ) -> Option<Band> {
        let selected = &weights[start..stop];
        let members =
            f64::from(u32::try_from(selected.len()).expect("bounded repositories"));
        let minimum = self.minimum(start, stop);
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

    fn fit_columns(&self, weights: &[f64], bands: &[Band]) -> Option<Vec<Band>> {
        let floors: Vec<_> = bands
            .iter()
            .map(|band| self.minimum_width(band.start, band.stop))
            .collect();
        if floors.iter().sum::<f64>() > self.width {
            return None;
        }
        let mut low = 0.0;
        let mut high = 1.0;
        for _ in 0..WATER_FILL_STEPS {
            let factor = f64::midpoint(low, high);
            let width: f64 = bands
                .iter()
                .zip(&floors)
                .map(|(band, &floor)| (band.width * factor).max(floor))
                .sum();
            if width < self.width {
                low = factor;
            } else {
                high = factor;
            }
        }
        let total = weights.iter().sum();
        let fitted: Vec<_> = bands
            .iter()
            .zip(floors)
            .map(|(band, floor)| {
                self.fitted_band(
                    weights,
                    band.start,
                    band.stop,
                    total,
                    (band.width * high).max(floor),
                )
            })
            .collect::<Option<_>>()?;
        Some(fitted)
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
            if self.ordered && bands[previous.band].width + 1e-9 < band.width {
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
        ending[weights.len()]
            .iter()
            .filter(|&&index| columns == 0 || states[index].columns == columns)
            .filter_map(|&best| {
                let mut best_score = score(best);
                let mut cursor = Some(best);
                let mut result = Vec::new();
                while let Some(index) = cursor {
                    result.push(bands[states[index].band].clone());
                    cursor = states[index].previous;
                }
                result.reverse();
                if self.fit_titles {
                    result = self.fit_columns(weights, &result)?;
                    best_score.cost = result.iter().map(|band| band.cost).sum();
                }
                if self.ordered && !descending(&result) {
                    return None;
                }
                Some((best_score, result))
            })
            .min_by(|(a, _), (b, _)| a.compare(*b))
    }

    /// The columns for `weights` in count order, keeping `previous`'s cuts where it holds
    /// every tile, with the weights the chosen partition floors and its blend. Only
    /// `blend` is tried when it is given.
    fn select_bands(
        &self,
        weights: &[f64],
        previous: &Layout,
        order: &[usize],
        blend: Option<f64>,
    ) -> Option<(Vec<f64>, Vec<Band>, f64)> {
        let fixed = blend;
        let maximum = weights[0];
        let pair = self.pair(weights, previous.columns.len());
        let (weights, bands, blend) = pair
            .filter(|_| fixed.is_none_or(|fixed| fixed.abs() <= f64::EPSILON))
            .map(|bands| (weights.to_vec(), bands, 0.0))
            .or_else(|| {
                (0..=FLOOR_STEPS).find_map(|step| {
                    let blend = f64::from(step) / f64::from(FLOOR_STEPS);
                    if fixed.is_some_and(|fixed| (fixed - blend).abs() > f64::EPSILON) {
                        return None;
                    }
                    let floor = maximum * blend;
                    let adjusted: Vec<_> =
                        weights.iter().map(|weight| weight.max(floor)).collect();
                    self.choose(&adjusted, &[], blend)
                        .map(|bands| (adjusted, bands, blend))
                })
            })?;
        let bands = if weights.len() != 2
            && previous.tiles.iter().flatten().count() == order.len()
        {
            // Columns stand widest first on screen; the cuts follow them in count order.
            let rank = |id: usize| order.iter().position(|&other| other == id);
            let mut previous_columns: Vec<_> = previous.columns.iter().collect();
            previous_columns
                .sort_by_key(|column| column.members().filter_map(rank).min());
            let mut cut = 0;
            let cuts: Vec<_> = previous_columns
                .into_iter()
                .map(|column| {
                    cut += column.members().count();
                    cut
                })
                .collect();
            // Keeping the cuts must not cost a tile its share beyond rank 4.
            self.choose(&weights, &cuts, blend)
                .filter(|kept| {
                    deviation(&weights, kept)
                        <= SHARE_TOLERANCE.max(deviation(&weights, &bands))
                })
                .unwrap_or(bands)
        } else {
            bands
        };
        Some((weights, bands, blend))
    }

    /// Among one partition per column count and `bands`, the one whose widest-first
    /// arrangement has the fewest snake area inversions, with that count.
    fn fewest_inversions(
        &self,
        weights: &[f64],
        blend: f64,
        bands: Vec<Band>,
    ) -> (usize, Vec<Band>) {
        let inversions = |bands: &[Band]| {
            let mut columns = bands.to_vec();
            columns.sort_by(|a, b| {
                b.width.total_cmp(&a.width).then(a.start.cmp(&b.start))
            });
            let areas: Vec<_> = columns
                .iter()
                .flat_map(|band| {
                    band.heights.iter().map(move |height| band.width * height)
                })
                .collect();
            areas
                .iter()
                .enumerate()
                .map(|(index, area)| {
                    areas[index + 1..]
                        .iter()
                        .filter(|later| *later > area)
                        .count()
                })
                .sum::<usize>()
        };
        (1..=weights.len())
            .filter_map(|columns| self.partition(weights, &[], columns, blend))
            .map(|(_, bands)| bands)
            .chain(std::iter::once(bands))
            .map(|bands| (inversions(&bands), bands))
            .min_by_key(|(count, _)| *count)
            .expect("the given bands are a candidate")
    }

    /// `bands` with widths evened where a later column is wider than an earlier one, when
    /// every column stays within the rank 4 tolerance of its share and still fits.
    fn rebalanced(&self, weights: &[f64], bands: &[Band]) -> Option<Vec<Band>> {
        let mut pools: Vec<(f64, usize)> = Vec::new();
        for band in bands {
            pools.push((band.width, 1));
            while let [.., (left, left_count), (right, right_count)] = pools[..] {
                if left + 1e-9 >= right {
                    break;
                }
                pools.pop();
                let count = left_count + right_count;
                let total =
                    left * count_f64(left_count) + right * count_f64(right_count);
                *pools.last_mut()? = (total / count_f64(count), count);
            }
        }
        let widths = pools
            .iter()
            .flat_map(|&(width, count)| std::iter::repeat_n(width, count));
        let total = weights.iter().sum();
        bands
            .iter()
            .zip(widths)
            .map(|(band, width)| {
                let ratio = width / band.width;
                ((1.0 - SHARE_TOLERANCE)..=(1.0 + SHARE_TOLERANCE))
                    .contains(&ratio)
                    .then(|| {
                        self.fitted_band(weights, band.start, band.stop, total, width)
                    })
                    .flatten()
            })
            .collect()
    }

    fn choose(&self, weights: &[f64], cuts: &[usize], blend: f64) -> Option<Vec<Band>> {
        if blend == 0.0 && !self.fit_titles {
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
                        .requested_head(a)
                        .x
                        .total_cmp(&previous.requested_head(b).x);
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
    order.sort_by(|&a, &b| counts[b].total_cmp(&counts[a]).then(a.cmp(&b)));
    let geometry_only = Layout {
        minimum_heads: std::sync::Arc::default(),
        allow_title_gap: false,
        ..previous.clone()
    };
    let mut fallback = select_order(space, counts, &order, &geometry_only, false)
        .expect("geometry-only baseline fits valid live counts");
    let gap = order.iter().fold(glam::Vec2::ZERO, |gap, &id| {
        gap.max(previous.requested_head(id) - fallback.tiles[id].unwrap().pixels())
    });
    eprintln!(
        "tile planning title_floor_gap_px={}x{} repositories={}",
        gap.x,
        gap.y,
        order.len()
    );
    fallback.minimum_heads = previous.minimum_heads.clone();
    fallback.allow_title_gap = true;
    fallback
}

fn select_order(
    space: Space,
    counts: &[f32],
    order: &[usize],
    previous: &Layout,
    fit_titles: bool,
) -> Option<Layout> {
    let result = Layout {
        minimum_heads: previous.minimum_heads.clone(),
        allow_title_gap: false,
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
            .map(|&id| previous.requested_head(id).as_dvec2())
            .collect(),
        fit_titles,
        ordered: true,
    };
    let weights: Vec<_> = order
        .iter()
        .map(|&id| f64::from(counts[id].max(1.0)))
        .collect();
    // The ordered attempt runs at the blend the unordered one needs, so it never buys
    // its order by flattening the shares further.
    let unordered = Field {
        ordered: false,
        minimum_heads: geometry.minimum_heads.clone(),
        ..geometry
    };
    let (weights, bands, blend) =
        unordered.select_bands(&weights, previous, order, None)?;
    let bands = geometry
        .select_bands(&weights, previous, order, Some(blend))
        .map(|(_, bands, _)| bands)
        .or_else(|| unordered.rebalanced(&weights, &bands))
        .unwrap_or_else(|| {
            let (inversions, bands) = unordered.fewest_inversions(&weights, blend, bands);
            eprintln!(
                "tile planning snake_order_fallback repositories={} inversions={inversions}",
                order.len()
            );
            bands
        });
    let (order, bands) = widest_first(order, bands);
    let layout = place(space, &order, bands, geometry.height, result);
    layout.heads_fit().then_some(layout)
}

/// Reorders whole columns so they descend in width from the left, keeping each column's
/// members and row heights; ties keep the count order.
fn widest_first(order: &[usize], mut bands: Vec<Band>) -> (Vec<usize>, Vec<Band>) {
    bands.sort_by(|a, b| b.width.total_cmp(&a.width).then(a.start.cmp(&b.start)));
    let mut sorted = Vec::with_capacity(order.len());
    for band in &mut bands {
        let members = &order[band.start..band.stop];
        band.start = sorted.len();
        sorted.extend_from_slice(members);
        band.stop = sorted.len();
    }
    (sorted, bands)
}

/// Each column's cell width in reference pixels, left to right.
pub(super) fn column_widths(layout: &Layout) -> Vec<f32> {
    layout
        .columns
        .iter()
        .filter_map(|column| {
            column
                .members()
                .filter_map(|id| layout.gutters[id])
                .reduce(|a, b| Tile {
                    low: a.low.min(b.low),
                    high: a.high.max(b.high),
                })
                .map(|span| span.pixels().x)
        })
        .collect()
}

/// Adjacent column pairs whose left column is narrower than its right by more than a pixel.
pub(super) fn width_inversions(layout: &Layout) -> usize {
    column_widths(layout)
        .windows(2)
        .filter(|pair| pair[0] + 1.0 < pair[1])
        .count()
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
    use proptest::prelude::*;

    #[test]
    fn a_wide_title_reserves_its_column_before_width_is_redistributed() {
        let previous = Layout {
            minimum_heads: [908.0, 26.0, 26.0]
                .map(|width| glam::Vec2::new(width, 16.0))
                .into(),
            ..Layout::default()
        };
        let space = Space::new(4.0, 1.0);
        let layout = select(space, &[10.0; 3], &[true; 3], &previous);
        assert!(!layout.allow_title_gap);
        assert!(layout.heads_fit());
        let total: f32 = layout.tiles.iter().flatten().map(|tile| tile.area()).sum();
        for tile in layout.tiles.iter().flatten() {
            assert!((0.8 / 3.0..=1.2 / 3.0).contains(&(tile.area() / total)));
            assert!((1.0 / 3.5..=3.5).contains(&tile.ground_aspect()));
        }
        super::super::sequence::Sequence::new(layout.clone(), layout, Vec::new())
            .audit(space);
    }

    #[test]
    fn an_infeasible_title_floor_keeps_playback_and_can_recover() {
        let previous = Layout {
            minimum_heads: vec![glam::Vec2::new(500.0, 16.0); 12].into(),
            ..Layout::default()
        };
        let space = Space::new(4.0, 1.0);
        let crowded = select(space, &[1.0; 12], &[true; 12], &previous);
        assert!(crowded.allow_title_gap);
        assert!(crowded.heads_fit());
        assert_eq!(crowded.minimum_heads, previous.minimum_heads);
        let mut active = [false; 12];
        active[0] = true;
        let recovered = select(space, &[1.0; 12], &active, &crowded);
        assert!(!recovered.allow_title_gap);
        assert!(recovered.heads_fit());
    }

    #[test]
    fn a_title_wider_than_the_glass_uses_the_reported_fallback() {
        let space = Space::new(4.0, 1.0);
        let width = space.field(super::super::super::GUTTER_MARGIN).pixels().x;
        let previous = Layout {
            minimum_heads: [glam::Vec2::new(width, 16.0), glam::Vec2::splat(16.0)]
                .into(),
            ..Layout::default()
        };
        let layout = select(space, &[1.0; 2], &[true; 2], &previous);
        assert!(layout.allow_title_gap);
        assert!(layout.heads_fit());
    }

    proptest! {
        #![proptest_config(crate::tile_planner::property_config(32))]
        #[test]
        fn arbitrary_title_floors_keep_a_legal_endpoint(
            entries in prop::collection::vec((1u16..100, 16u16..1500, 16u16..200), 1..9),
        ) {
            let counts: Vec<_> = entries.iter().map(|&(count, _, _)| f32::from(count)).collect();
            let previous = Layout {
                minimum_heads: entries.iter().map(|&(_, width, height)| {
                    glam::Vec2::new(f32::from(width), f32::from(height))
                }).collect(),
                ..Layout::default()
            };
            let space = Space::new(4.0, 1.0);
            let layout = select(space, &counts, &vec![true; entries.len()], &previous);
            prop_assert!(layout.heads_fit());
            super::super::sequence::Sequence::new(layout.clone(), layout, Vec::new())
                .audit(space);
        }
    }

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
                fit_titles: false,
                ordered: false,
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
            fit_titles: false,
            ordered: false,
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

    /// Asserts the target order: columns descend in width from the left, and each column's
    /// tiles descend in visible area.
    fn assert_width_first(layout: &Layout) {
        assert_eq!(
            width_inversions(layout),
            0,
            "column widths: {:?}",
            column_widths(layout)
        );
        for column in &layout.columns {
            let areas: Vec<_> = column
                .members()
                .map(|id| layout.tiles[id].unwrap().area())
                .collect();
            assert!(
                areas.windows(2).all(|pair| pair[0] + 1e-6 >= pair[1]),
                "visible areas in a column: {areas:?}"
            );
        }
    }

    #[test]
    fn equal_counts_across_columns_keep_width_then_area_order() {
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
        assert_width_first(&layout);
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
    fn extreme_counts_keep_width_then_area_order_and_asymmetric_caps() {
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
            assert_width_first(&layout);
            for tile in layout.tiles.into_iter().flatten() {
                assert!(tile.pixels().min_element() >= 16.0 - 0.001);
                assert!((0.5 - 1e-5..=5.0 + 1e-5).contains(&tile.ground_aspect()));
            }
        }
    }
}
