//! Layouts that preserve the relative order of surviving tiles during a deferred reorder.

use glam::DVec2;

use super::super::{
    MIN_TILE_SIDE_PX,
    endpoint::{self, SHARE_TOLERANCE, TALL_CAP, WIDE_CAP},
    order_bound::Target,
    swap::Rect,
};
use super::{Builder, Layout, Slots, Space};

/// Shares of `total` in proportion to `weights`, each within its inclusive
/// bounds; `None` when the bounds cannot hold `total`.
fn fill(total: f64, weights: &[f64], bounds: &[(f64, f64)]) -> Option<Vec<f64>> {
    let (least, most) = bounds
        .iter()
        .fold((0.0, 0.0), |(least, most), (low, high)| {
            (least + low, most + high)
        });
    if least > total + 1e-9
        || most < total - 1e-9
        || bounds.iter().any(|(low, high)| low > high)
    {
        return None;
    }
    let shares = |factor: f64| {
        weights
            .iter()
            .zip(bounds)
            .map(move |(weight, &(low, high))| (factor * weight).clamp(low, high))
    };
    let mut under = 0.0;
    let mut over = total / weights.iter().copied().fold(f64::INFINITY, f64::min);
    for _ in 0..64 {
        let factor = f64::midpoint(under, over);
        if shares(factor).sum::<f64>() < total {
            under = factor;
        } else {
            over = factor;
        }
    }
    Some(shares(over).collect())
}

fn capped_lane(builder: &Builder, members: &[usize], gap: f64) -> Option<(f64, f64)> {
    let floor = f64::from(MIN_TILE_SIDE_PX) + 0.001;
    let count = |n| f64::from(u32::try_from(n).unwrap());
    let available = builder.height() - gap * count(members.len());
    let tallest = floor.max(available / count(members.len()));
    let minimum = builder.minimum().max(tallest / TALL_CAP + gap);
    let mut remaining = available;
    let mut widest = f64::INFINITY;
    // Each possible set of floor-bound rows leaves a height budget for the other rows.
    for rows in (1..=members.len()).rev() {
        widest = widest.min(remaining / count(rows) * WIDE_CAP + gap);
        remaining -= floor;
    }
    (remaining >= 0.0).then_some((minimum, widest))
}

fn column_weight(members: &[usize], weights: &[f64]) -> f64 {
    members.iter().map(|&id| weights[id]).sum()
}

/// Try to preserve the tallest row's proportional height and the shortest row's
/// area at the aspect limits.
fn proportional_lane(
    builder: &Builder,
    members: &[usize],
    weights: &[f64],
    width: f64,
    limits: (f64, f64),
) -> (f64, f64) {
    let gap = f64::from(builder.space.gap);
    let rows = f64::from(u32::try_from(members.len()).expect("bounded rows"));
    let available = builder.height() - gap * rows;
    let total = column_weight(members, weights);
    let heights = members.iter().map(|&id| available * weights[id] / total);
    let tallest = heights.clone().fold(0.0, f64::max);
    let smallest_area = heights.fold(f64::INFINITY, f64::min) * (width - gap);
    let low = limits.0.max(tallest / TALL_CAP + gap);
    let high = limits.1.min((smallest_area * WIDE_CAP).sqrt() + gap);
    if low <= high { (low, high) } else { limits }
}

fn arrangements(
    builder: &Builder,
    columns: &[Vec<usize>],
    weights: &[f64],
) -> Vec<Layout> {
    let gap = f64::from(builder.space.gap);
    let occupied = columns.iter().filter(|members| !members.is_empty());
    let Some(lanes) = occupied
        .clone()
        .map(|members| capped_lane(builder, members, gap))
        .collect::<Option<Vec<_>>>()
    else {
        return Vec::new();
    };
    let masses: Vec<_> = occupied
        .clone()
        .map(|members| column_weight(members, weights))
        .collect();
    let Some(widths) = fill(builder.width(), &masses, &lanes) else {
        return Vec::new();
    };
    let unlimited = builder.space.motion.max_reorder_lag == u32::MAX;
    let birth = unlimited
        && widths.len() > 1
        && columns
            .iter()
            .flatten()
            .any(|&id| builder.current.tiles[id].is_none());
    let pooled = |widths: &[f64]| {
        let mut even = endpoint::pooled_widths(widths.iter().copied());
        // When the newborn needs its full lane, pool only the columns to its left.
        if birth && *even.last()? < lanes.last()?.0 {
            let (right, left) = widths.split_last()?;
            even = endpoint::pooled_widths(left.iter().copied());
            if even == left {
                return None;
            }
            even.push(*right);
        }
        for (width, &(low, high)) in even.iter().zip(&lanes) {
            if !(low..=high).contains(width) {
                return None;
            }
        }
        place(builder, columns, weights, &even)
    };
    let mut layouts = Vec::new();
    // An unlimited hold may never get an exchange to correct an inverted width.
    if unlimited && widths.windows(2).any(|pair| pair[0] + 1.0 < pair[1]) {
        layouts.extend(pooled(&widths));
    }
    layouts.extend(place(builder, columns, weights, &widths));
    if birth {
        let bounds: Vec<_> = occupied
            .zip(&widths)
            .zip(&lanes)
            .map(|((members, &width), &limits)| {
                proportional_lane(builder, members, weights, width, limits)
            })
            .collect();
        if bounds != lanes
            && let Some(preferred) = fill(builder.width(), &masses, &bounds)
            && preferred != widths
            && let Some(layout) = pooled(&preferred)
            && !layouts.contains(&layout)
        {
            layouts.push(layout);
        }
    }
    layouts
}

fn place(
    builder: &Builder,
    columns: &[Vec<usize>],
    weights: &[f64],
    widths: &[f64],
) -> Option<Layout> {
    let gap = f64::from(builder.space.gap);
    let height = builder.height();
    let mut layout = builder.current.clone();
    let mut left = builder.field.low.x;
    let occupied = columns
        .iter()
        .enumerate()
        .filter(|(_, members)| !members.is_empty());
    for (position, ((index, members), &lane)) in occupied.zip(widths).enumerate() {
        let right = if position + 1 == widths.len() {
            builder.field.high.x
        } else {
            left + lane
        };
        let low = builder.minimum().max((lane - gap) / WIDE_CAP + gap);
        let high = TALL_CAP * (lane - gap) + gap;
        let rows = vec![(low, high); members.len()];
        let shares: Vec<_> = members.iter().map(|&id| weights[id]).collect();
        let mut cursor = 0.0;
        for (row, (&id, tall)) in members
            .iter()
            .zip(fill(height, &shares, &rows)?)
            .enumerate()
        {
            let end = if row + 1 == members.len() {
                height
            } else {
                cursor + tall
            };
            let (low, high) = if index % 2 == 1 {
                (builder.field.low.y + cursor, builder.field.low.y + end)
            } else {
                (builder.field.high.y - end, builder.field.high.y - cursor)
            };
            builder.put(
                &mut layout,
                id,
                Rect {
                    low: DVec2::new(left, low),
                    high: DVec2::new(right, high),
                },
            );
            cursor = end;
        }
        left = right;
    }
    Builder::columns(&mut layout, columns);
    layout.settled_geometry_fits().then_some(layout)
}

/// Every tile's area in `layout` with its fair area at `weights`.
fn fair_areas(layout: &Layout, weights: &[f64]) -> Option<Vec<(f64, f64)>> {
    let members: Vec<_> = layout.order().collect();
    let areas: Vec<_> = members
        .iter()
        .map(|&id| f64::from(layout.tiles[id].unwrap().pixels().element_product()))
        .collect();
    let floor = f64::from(MIN_TILE_SIDE_PX).powi(2);
    let floors = vec![(floor, f64::INFINITY); members.len()];
    let weights: Vec<_> = members.iter().map(|&id| weights[id]).collect();
    let ideal = fill(areas.iter().sum(), &weights, &floors)?;
    Some(areas.into_iter().zip(ideal).collect())
}

/// The worst tile's area error as a fraction of its fair area.
fn share_error(layout: &Layout, weights: &[f64]) -> f64 {
    fair_areas(layout, weights).map_or(f64::INFINITY, |areas| worst_error(&areas))
}

fn worst_error(areas: &[(f64, f64)]) -> f64 {
    areas
        .iter()
        .map(|(actual, ideal)| (actual / ideal - 1.0).abs())
        .fold(0.0, f64::max)
}

/// The fraction of visible tile area that would need to change hands for fair
/// shares. Count each transfer of area once, including losses in the old column.
pub(in super::super) fn area_error(
    layout: &Layout,
    counts: &[f32],
) -> Option<AreaError> {
    let areas = fair_areas(layout, &live_weights(counts))?;
    let total: f64 = areas.iter().map(|(area, _)| area).sum();
    let miss: f64 = areas.iter().map(|(area, ideal)| (area - ideal).abs()).sum();
    Some(AreaError {
        crowded: worst_error(&areas) > SHARE_TOLERANCE,
        fraction: miss / (2.0 * total),
    })
}

pub(in super::super) struct AreaError {
    pub crowded: bool,
    pub fraction: f64,
}

/// The worst tile's area error as a fraction of all tile area.
fn area_miss(layout: &Layout, weights: &[f64]) -> f64 {
    fair_areas(layout, weights).map_or(f64::INFINITY, |areas| {
        let total: f64 = areas.iter().map(|(actual, _)| actual).sum();
        areas
            .iter()
            .map(|(actual, ideal)| (actual - ideal).abs() / total)
            .fold(0.0, f64::max)
    })
}

/// `error` as a sort key that ranks every error within the tolerance alike.
fn miss(error: f64) -> u64 {
    if error > SHARE_TOLERANCE {
        error.to_bits()
    } else {
        0
    }
}

fn opens_column(before: &Layout, after: &Layout) -> bool {
    after.occupied_columns() > before.occupied_columns()
}

/// Whether `after` opens a column and leaves a worse share miss than `before`.
pub(in super::super) fn oversizes(
    before: &Layout,
    after: &Layout,
    counts: &[f32],
) -> bool {
    opens_column(before, after) && {
        let weights = live_weights(counts);
        share_error(after, &weights)
            > SHARE_TOLERANCE.max(share_error(before, &weights) + 1e-9)
    }
}

/// `order` cut into columns as deep as `goal`'s.
fn cut_like(goal: &Layout, order: impl IntoIterator<Item = usize>) -> Vec<Vec<usize>> {
    let mut rest = order.into_iter();
    goal.columns
        .iter()
        .map(|column| rest.by_ref().take(column.members().count()).collect())
        .collect()
}

/// Layouts that open or fold `held`'s last column to approach `goal`'s column count,
/// best first. Each beats `held` on width order, then on its worst share miss.
pub(in super::super) fn recuts(
    held: &Layout,
    goal: &Layout,
    space: Space,
    counts: &[f32],
) -> Vec<Layout> {
    let change = goal.occupied_columns().cmp(&held.occupied_columns());
    if change.is_eq() {
        return Vec::new();
    }
    let mut options = vec![cut_like(goal, held.order())];
    let mut columns = Slots::from_layout(held).0;
    while columns.pop_if(|column| column.is_empty()).is_some() {}
    let last = columns.pop().expect("occupied field");
    if change.is_gt() {
        options.extend((1..last.len()).map(|row| {
            let (kept, moved) = last.split_at(row);
            let mut columns = columns.clone();
            columns.extend([kept.to_vec(), moved.to_vec()]);
            columns
        }));
    } else if let Some(before) = columns.last_mut().filter(|before| !before.is_empty())
    {
        before.extend(last);
        options.push(columns);
    }
    let weights = live_weights(counts);
    let cost = |layout: &Layout| {
        (
            endpoint::width_inversions(layout),
            miss(share_error(layout, &weights)),
        )
    };
    let builder = Builder::new(held.clone(), space);
    let now = cost(held);
    let mut better: Vec<_> = options
        .iter()
        .flat_map(|columns| arrangements(&builder, columns, &weights))
        .filter(|layout| cost(layout) < now)
        .collect();
    better.sort_by_cached_key(|layout| {
        let error = share_error(layout, &weights);
        (cost(layout), area_inversions(layout), error.to_bits())
    });
    better
}

fn area_inversions(layout: &Layout) -> usize {
    let areas: Vec<_> = layout
        .order()
        .map(|id| layout.tiles[id].unwrap().pixels().element_product())
        .collect();
    areas
        .iter()
        .enumerate()
        .map(|(index, area)| {
            areas[index + 1..]
                .iter()
                .filter(|&&later| later > area + 1.0)
                .count()
        })
        .sum()
}

fn live_weights(counts: &[f32]) -> Vec<f64> {
    counts
        .iter()
        .map(|&count| f64::from(count.max(1.0)))
        .collect()
}

pub(super) fn shortfall(held: &Layout, counts: Option<&[f32]>) -> Option<String> {
    let widths = endpoint::width_inversions(held);
    let areas = area_inversions(held);
    let error = counts.map(|counts| share_error(held, &live_weights(counts)));
    if widths == 0 && areas == 0 && error.is_none_or(|error| error <= SHARE_TOLERANCE) {
        return None;
    }
    // A membership-only route sizes tiles from geometry without live counts.
    let error = error.map_or_else(|| "unavailable".to_owned(), |e| format!("{e:.6}"));
    Some(format!(
        "tile planning held_share_fallback repositories={} share_error={error} width_inversions={widths} area_inversions={areas}",
        held.order().count(),
    ))
}

fn forecast_births(
    mut columns: Vec<Vec<usize>>,
    arriving: &[usize],
    rank: &[f32],
) -> Vec<Vec<usize>> {
    for &id in arriving {
        let slot = columns.iter().enumerate().find_map(|(column, members)| {
            members
                .iter()
                .position(|&other| rank[id] > rank[other])
                .map(|row| (column, row))
        });
        if let Some((column, row)) = slot {
            columns[column].insert(row, id);
        } else {
            columns.last_mut().expect("occupied field").push(id);
        }
    }
    columns
}

fn insert_by_rank(members: &mut Vec<usize>, id: usize, rank: &[f32]) {
    let row = members
        .iter()
        .position(|&other| rank[id] > rank[other])
        .unwrap_or(members.len());
    members.insert(row, id);
}

/// Try the birth's goal column, or the lightest column if that one is already
/// as deep as the deepest goal column. Keep the survivors in their columns.
fn spread_births(
    mut columns: Vec<Vec<usize>>,
    arriving: &[usize],
    rank: &[f32],
    goal: &Layout,
    weights: &[f64],
) -> Vec<Vec<usize>> {
    let limit = goal.column_depth();
    for &id in arriving {
        let index = goal
            .columns
            .iter()
            .position(|column| column.members().any(|member| member == id))
            .expect("arrivals belong to the goal")
            .min(columns.len());
        if index == columns.len() {
            columns.push(Vec::new());
        }
        let members = if columns[index].len() < limit {
            &mut columns[index]
        } else {
            columns
                .iter_mut()
                .min_by_key(|members| column_weight(members, weights).to_bits())
                .expect("occupied field")
        };
        insert_by_rank(members, id, rank);
    }
    columns
}

/// When equal counts span columns, also try the shallowest one, then the lightest.
fn tied_births(
    mut columns: Vec<Vec<usize>>,
    arriving: &[usize],
    rank: &[f32],
    weights: &[f64],
) -> Option<Vec<Vec<usize>>> {
    for &id in arriving {
        let members = columns
            .iter_mut()
            .filter(|members| {
                members
                    .iter()
                    .any(|&k| rank[k].total_cmp(&rank[id]).is_eq())
            })
            .min_by_key(|members| {
                (members.len(), column_weight(members, weights).to_bits())
            })?;
        insert_by_rank(members, id, rank);
    }
    Some(columns)
}

fn birth_columns(
    present: &[Vec<usize>],
    arriving: &[usize],
    rank: &[f32],
    goal: &Layout,
    weights: &[f64],
) -> Vec<Slots> {
    let ranked = forecast_births(present.to_vec(), arriving, rank);
    let spread = spread_births(present.to_vec(), arriving, rank, goal, weights);
    let tied = tied_births(present.to_vec(), arriving, rank, weights);
    let mut tail = present.to_vec();
    let last = tail.last_mut().expect("occupied field");
    for &id in arriving {
        insert_by_rank(last, id, rank);
    }

    let mut choices = Vec::new();
    for columns in [Some(ranked), Some(spread), tied, Some(tail)]
        .into_iter()
        .flatten()
    {
        let slots = Slots(columns);
        if !choices.contains(&slots) {
            choices.push(slots);
        }
    }
    choices
}

fn rank_births(
    direct: &mut [Layout],
    cuts: &mut [Layout],
    survivors: &Layout,
    goal: &Layout,
    weights: &[f64],
) {
    let wanted = Target::new(goal);
    let priority = |layout: &Layout| {
        let error = share_error(layout, weights);
        // On a miss, minimise the worst share error before counting area inversions.
        (
            endpoint::width_inversions(layout),
            miss(error),
            area_inversions(layout),
            wanted.disorder(&Slots::from_layout(layout)),
            error.to_bits(),
        )
    };
    let opens = |layout: &Layout| opens_column(survivors, layout);
    let last_width = |layout: &Layout| {
        let last = layout.order().last().and_then(|id| layout.tiles[id]);
        last.map_or(0.0, |tile| tile.pixels().x)
    };
    let fits = |layout: &Layout| {
        opens_column(survivors, goal) && last_width(layout) <= last_width(goal) + 1.0
    };
    direct.sort_by_cached_key(|layout| {
        (opens(layout) && !fits(layout), priority(layout))
    });
    let join = direct.iter().find(|&layout| !opens(layout));
    if join.is_some_and(|join| join.column_depth() > survivors.column_depth())
        && let Some(at) = direct
            .iter()
            .position(|layout| opens(layout) && fits(layout))
    {
        direct[..=at].rotate_right(1);
    }
    cuts.sort_by_cached_key(priority);
}

pub(in super::super) fn layouts(
    survivors: &Layout,
    goal: &Layout,
    arriving: &[usize],
    space: Space,
    counts: Option<&[f32]>,
    birth_ranks: Option<&[f32]>,
) -> Vec<Layout> {
    let builder = Builder::new(survivors.clone(), space);
    let weights: Vec<_> = counts.map_or_else(
        || {
            survivors
                .gutters
                .iter()
                .zip(&goal.gutters)
                .map(|(held, wanted)| {
                    held.or(*wanted).map_or(0.0, |cell| f64::from(cell.area()))
                })
                .collect()
        },
        live_weights,
    );
    let present = Slots::from_layout(survivors).0;
    // The forecast chooses the position while current counts size the tile.
    let forecast = birth_ranks.filter(|_| !arriving.is_empty() && !present.is_empty());
    let placements =
        forecast.map(|rank| birth_columns(&present, arriving, rank, goal, &weights));
    let mut joined = present.clone();
    match joined.last_mut() {
        Some(last) => last.extend(arriving),
        None => joined.push(arriving.to_vec()),
    }
    let mut opened = present;
    opened.push(arriving.to_vec());
    let cut = cut_like(goal, joined.iter().flatten().copied());
    let tail_cut = joined.last().zip(cut.last()).and_then(|(tail, last)| {
        let rows = last.len().max(2);
        if arriving.is_empty() || rows >= tail.len() {
            return None;
        }
        let mut columns = joined.clone();
        let last = columns
            .last_mut()
            .expect("joined tail")
            .split_off(tail.len() - rows);
        columns.push(last);
        Some(columns)
    });
    let mut layouts = Vec::new();
    if counts.is_none() && arriving.is_empty() && survivors.settled_geometry_fits() {
        layouts.push(survivors.clone());
    }
    let births = !arriving.is_empty() && space.motion.max_reorder_lag == u32::MAX;
    let mut tried = Vec::new();
    let mut fit = |columns: Vec<Vec<usize>>| {
        if tried.contains(&columns) {
            return Vec::new();
        }
        let options = arrangements(&builder, &columns, &weights);
        tried.push(columns);
        if !births || options.len() < 2 {
            return options;
        }
        // A tiny tile's share error can hide how much of the field a large one takes.
        let best = options.into_iter().min_by_key(|layout| {
            let within = share_error(layout, &weights) <= SHARE_TOLERANCE;
            let area = if within {
                0.0
            } else {
                area_miss(layout, &weights)
            };
            (endpoint::width_inversions(layout), area.to_bits())
        });
        best.into_iter().collect()
    };
    let mut opened = Some(opened);
    let mut direct = Vec::new();
    if let Some(placements) = placements {
        let columns = placements.into_iter().map(|slots| slots.0);
        direct.extend(columns.chain(opened.take()).flat_map(&mut fit));
    }
    // A plain append can strand a growing tile behind the whole snake.
    direct.extend(fit(joined));
    let mut cuts: Vec<_> = [tail_cut, Some(cut)]
        .into_iter()
        .flatten()
        .flat_map(&mut fit)
        .collect();
    let opened: Vec<_> = opened.into_iter().flat_map(fit).collect();
    if births {
        rank_births(&mut direct, &mut cuts, survivors, goal, &weights);
    } else if !arriving.is_empty() {
        cuts.sort_by_cached_key(|layout| {
            (
                endpoint::width_inversions(layout),
                share_error(layout, &weights).to_bits(),
            )
        });
    }
    for layout in direct.into_iter().chain(cuts).chain(opened) {
        if !layouts.contains(&layout) {
            layouts.push(layout);
        }
    }
    layouts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_pairs(growth: f32) -> Builder {
        let mut space = Space::new(4.0, growth);
        space.motion.max_reorder_lag = u32::MAX;
        Builder::new(
            Layout {
                tiles: vec![None; 4],
                gutters: vec![None; 4],
                ..Layout::default()
            },
            space,
        )
    }

    #[test]
    fn a_heavier_right_column_keeps_the_unpooled_alternative() {
        let builder = two_pairs(1.0);
        for right in [1.25, 2.0, 5.0] {
            let weights = [1.0, 1.0, right, right];
            let layouts = arrangements(&builder, &[vec![0, 1], vec![2, 3]], &weights);
            let [ordered, original] = layouts.as_slice() else {
                panic!("expected both width choices for {right}");
            };
            assert_eq!(endpoint::width_inversions(ordered), 0);
            assert_eq!(
                share_error(ordered, &weights) <= SHARE_TOLERANCE,
                right < 2.0
            );
            assert_eq!(endpoint::width_inversions(original), 1);
            assert!(share_error(original, &weights) <= SHARE_TOLERANCE);
        }
    }

    #[test]
    fn a_full_height_birth_leaves_the_other_columns_free_to_level_their_widths() {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let counts = [5.0, 1.0, 1.0, 2.0, 1.0, 1.0];
        let mut present = [true; 6];
        present[5] = false;
        let before = endpoint::select(space, &counts, &present, &Layout::default());
        let columns = [vec![0], vec![1, 2], vec![3, 4], vec![5]];
        let builder = Builder::new(before, space);
        let choices = arrangements(&builder, &columns, &counts.map(f64::from));
        assert_eq!(endpoint::width_inversions(&choices[0]), 1);
        assert_eq!(endpoint::width_inversions(&choices[1]), 2);

        let ordered_left = [5.0, 2.0, 2.0, 1.0, 1.0, 1.0];
        assert_eq!(arrangements(&builder, &columns, &ordered_left).len(), 1);
    }

    #[test]
    fn a_wider_right_column_is_reported_even_when_area_order_and_shares_fit() {
        let counts = [3.0, 2.0, 2.0];
        let weights = counts.map(f64::from);
        let layouts = arrangements(&two_pairs(1.0), &[vec![0], vec![1, 2]], &weights);
        let held = layouts.last().unwrap();
        assert_eq!(area_inversions(held), 0);
        assert!(share_error(held, &weights) <= SHARE_TOLERANCE);
        let message = shortfall(held, Some(&counts)).unwrap();
        assert!(message.contains("width_inversions=1"));
    }

    #[test]
    fn area_inversions_are_reported_with_or_without_live_counts() {
        let counts = [4.0, 2.0, 3.0, 1.0];
        let weights = counts.map(f64::from);
        let held = arrangements(&two_pairs(1.0), &[vec![0, 1], vec![2, 3]], &weights)
            .remove(0);
        assert_eq!(endpoint::width_inversions(&held), 0);
        assert!(share_error(&held, &weights) <= SHARE_TOLERANCE);
        assert!(
            shortfall(&held, Some(&counts))
                .unwrap()
                .contains("area_inversions=1")
        );
        assert!(
            shortfall(&held, None)
                .unwrap()
                .contains("share_error=unavailable")
        );
    }

    #[test]
    fn a_column_within_tolerance_can_still_oversize_its_smallest_row() {
        let weights = [1.0, 5.0, 4.0, 3.0];
        let layouts =
            arrangements(&two_pairs(1.0), &[vec![0, 1], vec![2, 3]], &weights);
        assert!(share_error(&layouts[0], &weights) > SHARE_TOLERANCE);
        assert!(share_error(&layouts[1], &weights) <= SHARE_TOLERANCE);
    }

    #[test]
    fn a_twentyfold_weight_difference_keeps_the_narrow_column_at_its_aspect_limit() {
        let weights = [1.0, 1.0, 20.0, 20.0];
        let layouts =
            arrangements(&two_pairs(1.0), &[vec![0, 1], vec![2, 3]], &weights);
        assert!((share_error(&layouts[0], &weights) - 9.5).abs() < 0.001);
        let size = layouts[1].tiles[0].unwrap().pixels();
        assert!((f64::from(size.y) - TALL_CAP * f64::from(size.x)).abs() < 0.001);
    }

    #[test]
    fn a_pooled_row_rounding_past_the_aspect_cap_keeps_the_original_widths() {
        let builder = two_pairs(23.0);
        let columns = [vec![0, 1], vec![2, 3]];
        let weights = [1.0, 4.0, 5.0, 1.0];
        let pooled = [builder.width() * 0.5; 2];
        assert!(place(&builder, &columns, &weights, &pooled).is_none());
        let layouts = arrangements(&builder, &columns, &weights);
        assert_eq!(layouts.len(), 1);
        assert_eq!(endpoint::width_inversions(&layouts[0]), 1);
    }

    fn first_birth_layout<const N: usize>(counts: [f32; N]) -> Layout {
        birth_layouts(counts, Some(&counts), &[N - 1]).remove(0)
    }

    fn birth_layouts<const N: usize>(
        counts: [f32; N],
        forecast: Option<&[f32]>,
        arriving: &[usize],
    ) -> Vec<Layout> {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let mut present = [true; N];
        for &id in arriving {
            present[id] = false;
        }
        let before = endpoint::select(space, &counts, &present, &Layout::default());
        let goal = endpoint::select(space, &counts, &[true; N], &before);
        layouts(&before, &goal, arriving, space, Some(&counts), forecast)
    }

    #[test]
    fn three_births_in_a_new_column_face_the_same_depth_limit() {
        let counts = [1.0, 4.0, 4.0, 4.0];
        let choices = birth_layouts(counts, Some(&counts), &[1, 2, 3]);
        let first = Slots::from_layout(&choices[0]);
        assert_eq!(first.0, [vec![1, 2, 0], vec![3]]);
    }

    #[test]
    fn the_larger_of_two_births_joins_a_column_and_the_smaller_opens_one() {
        let counts = [2.0, 3.0, 5.0, 1.0];
        let choices = birth_layouts(counts, Some(&counts), &[2, 3]);
        let first = Slots::from_layout(&choices[0]);
        assert_eq!(first.0, [vec![2, 1, 0], vec![3]]);
    }

    #[test]
    fn a_fitting_birth_can_deepen_two_full_columns() {
        let counts = [3.0, 2.0, 1.0, 1.0, 1.0];
        let held = first_birth_layout(counts);
        assert_eq!(Slots::from_layout(&held).0, [vec![0, 1], vec![2, 3, 4]]);
        assert_eq!(endpoint::width_inversions(&held), 0);
        assert_eq!(area_inversions(&held), 0);
        assert!(share_error(&held, &counts.map(f64::from)) <= SHARE_TOLERANCE);
        assert_eq!(shortfall(&held, Some(&counts)), None);
        assert_eq!(shortfall(&held, None), None);
    }

    #[test]
    fn a_birth_sizes_columns_for_large_tiles_when_a_tiny_one_misses_its_share() {
        let counts = [20.0, 8.0, 1.0, 1.0, 1.0];
        let held = first_birth_layout(counts);
        assert_eq!(endpoint::width_inversions(&held), 0);
        assert_eq!(area_inversions(&held), 0);
        let weights = counts.map(f64::from);
        assert!(share_error(&held, &weights) > SHARE_TOLERANCE);
        let miss = area_miss(&held, &weights);
        assert!((miss - 0.057).abs() < 0.001, "area miss {miss}");
        assert!(shortfall(&held, Some(&counts)).is_some());
    }

    #[test]
    fn five_tile_births_never_invert_widths_when_an_ordered_fit_exists() {
        let values = [1.0, 2.0, 3.0, 20.0, 5.0, 8.0, 13.0];
        let side = crate::tile_planner::property_size(32, 4, values.len());
        for mut index in 0..side.pow(5) {
            let counts: [_; 5] = std::array::from_fn(|_| {
                let count = values[index % side];
                index /= side;
                count
            });
            let choices = birth_layouts(counts, Some(&counts), &[4]);
            if endpoint::width_inversions(&choices[0]) > 0 {
                let weights = counts.map(f64::from);
                assert!(
                    !choices.iter().any(|layout| {
                        endpoint::width_inversions(layout) == 0
                            && share_error(layout, &weights) <= SHARE_TOLERANCE
                    }),
                    "{counts:?}"
                );
            }
        }
    }

    #[test]
    fn a_birth_prefers_ordered_widths_even_when_only_an_inversion_meets_tolerance() {
        let counts = [2.0, 1.0, 2.0];
        let held = first_birth_layout(counts);
        let error = share_error(&held, &counts.map(f64::from));
        assert!(error > SHARE_TOLERANCE, "share error {error}");
        assert_eq!(endpoint::width_inversions(&held), 0);
    }

    #[test]
    fn a_twentyfold_birth_prioritises_large_areas_over_area_inversions_on_a_miss() {
        let builder = two_pairs(1.0);
        let counts = [1.0, 1.0, 20.0, 20.0];
        let weights = counts.map(f64::from);
        let widths = [builder.width() * 0.5; 2];
        let before =
            place(&builder, &[vec![0, 1], vec![2]], &weights, &widths).unwrap();
        let goal = endpoint::select(builder.space, &counts, &[true; 4], &before);
        let (held, _) = super::super::constructive::held_route(
            &before,
            &goal,
            builder.space,
            u128::MAX,
            Some(&counts),
            Some(&counts),
        )
        .unwrap();
        // Equal columns minimise the share error of the small rows on the left.
        let equal =
            place(&builder, &[vec![3, 0, 1], vec![2]], &weights, &widths).unwrap();
        assert!(held.settled_geometry_fits());
        assert_eq!(endpoint::width_inversions(&held), 0);
        assert_eq!(Slots::from_layout(&held), Slots::from_layout(&equal));
        assert!(area_miss(&held, &weights) < area_miss(&equal, &weights));
        let pairs =
            place(&builder, &[vec![0, 1], vec![2, 3]], &weights, &widths).unwrap();
        let error = share_error(&held, &weights);
        assert!(error > SHARE_TOLERANCE);
        assert!(error < share_error(&pairs, &weights));
        assert!(area_inversions(&held) > area_inversions(&pairs));
    }

    #[test]
    fn a_forecast_leader_can_fit_the_tail_within_tolerance() {
        let counts = [5.0, 3.0, 1.0, 1.0];
        let held = birth_layouts(counts, Some(&[5.0, 3.0, 1.0, 6.0]), &[3]).remove(0);
        assert_eq!(endpoint::width_inversions(&held), 0);
        assert!(share_error(&held, &counts.map(f64::from)) <= SHARE_TOLERANCE);
    }

    #[test]
    fn a_share_miss_does_not_stack_three_of_four_tiles_in_one_column() {
        let held = first_birth_layout([4.0, 3.0, 2.0, 1.0]);
        assert_eq!(held.column_depth(), 2);
        assert_eq!(endpoint::width_inversions(&held), 0);
    }

    #[test]
    fn the_first_plain_append_fits_with_or_without_a_forecast() {
        let counts = [8.0, 5.0, 1.0, 1.0];
        for forecast in [Some([8.0, 5.0, 1.0, 12.0].as_slice()), None] {
            let choices = birth_layouts(counts, forecast, &[3]);
            let joined = choices
                .iter()
                .find(|layout| Slots::from_layout(layout).0 == [vec![0], vec![1, 2, 3]])
                .unwrap();
            assert!(share_error(joined, &counts.map(f64::from)) <= SHARE_TOLERANCE);
        }
    }

    #[test]
    fn an_inverted_fit_in_a_deep_column_waits_for_the_ordered_append() {
        let counts = [8.0, 5.0, 2.0, 3.0];
        let choices = birth_layouts(counts, Some(&counts), &[3]);
        assert!(
            choices
                .iter()
                .take_while(|layout| endpoint::width_inversions(layout) == 0)
                .any(|layout| layout.columns.len() == 2 && layout.order().eq(0..4))
        );
    }

    #[test]
    fn a_birth_joins_its_goal_column_rather_than_open_one_within_tolerance() {
        let held = first_birth_layout([5.0, 3.0, 4.0]);
        assert_eq!(Slots::from_layout(&held).0, [vec![0], vec![2, 1]]);
        assert_eq!(endpoint::width_inversions(&held), 0);
    }

    #[test]
    fn a_birth_with_ordered_widths_prefers_fewer_area_inversions() {
        let held = first_birth_layout([4.0, 3.0, 3.0, 1.0]);
        assert_eq!(held.order().collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn a_birth_outside_tolerance_prefers_ordered_widths_to_a_shallower_column() {
        let counts = [5.0, 5.0, 3.0, 1.0, 1.0, 3.0];
        let held = first_birth_layout(counts);
        assert!(share_error(&held, &counts.map(f64::from)) > SHARE_TOLERANCE);
        assert_eq!(endpoint::width_inversions(&held), 0);
    }

    #[test]
    fn a_birth_too_many_for_one_column_holds_the_goal_cut_before_a_new_column() {
        let space = Space::new(4.0, 1.0);
        let counts = [13.0, 12.0, 11.0];
        let builder = Builder::new(
            Layout {
                tiles: vec![None; 3],
                gutters: vec![None; 3],
                ..Layout::default()
            },
            space,
        );
        let weights = counts.map(f64::from);
        let survivors = arrangements(&builder, &[vec![0, 1]], &weights).remove(0);
        let goal =
            arrangements(&builder, &[vec![0], vec![1], vec![2]], &weights).remove(0);
        assert_eq!(arrangements(&builder, &[vec![0, 1, 2]], &weights), []);
        let layouts = layouts(&survivors, &goal, &[2], space, Some(&counts), None);
        assert_eq!(Slots::from_layout(&layouts[0]), Slots::from_layout(&goal));
    }

    /// The `BeeWare` film once gave its five-item repository a fifth column, a quarter of
    /// the field.
    #[test]
    fn a_five_item_repository_may_not_take_a_column_alone() {
        let columns: [&[f32]; 5] = [
            &[5715.0, 390.0],
            &[793.0, 2064.0, 383.0],
            &[
                226.0, 144.0, 120.0, 70.0, 61.0, 52.0, 37.0, 49.0, 33.0, 30.0, 31.0,
            ],
            &[
                30.0, 29.0, 29.0, 28.0, 19.0, 19.0, 16.0, 16.0, 13.0, 13.0, 10.0, 10.0,
                10.0, 8.0, 8.0, 4.0, 7.0, 4.0,
            ],
            &[5.0],
        ];
        let counts = columns.concat();
        let sizes = columns.map(<[f32]>::len);
        let mut ids = 0..counts.len();
        let mut opened = sizes.map(|size| ids.by_ref().take(size).collect()).to_vec();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let empty = Layout {
            tiles: vec![None; counts.len()],
            gutters: vec![None; counts.len()],
            ..Layout::default()
        };
        let builder = Builder::new(empty, space);
        let fit = |columns: &[Vec<usize>]| {
            arrangements(&builder, columns, &live_weights(&counts)).remove(0)
        };
        let after = fit(&opened);
        let alone = opened.pop().unwrap();
        opened[3].extend(alone);
        let before = fit(&opened);
        assert!(oversizes(&before, &after, &counts));
        assert!(!oversizes(&after, &before, &counts));
    }

    proptest::proptest! {
        #![proptest_config(crate::tile_planner::property_config(64))]

        /// Opening or folding the last column keeps every tile in snake order, fits the
        /// field and never costs width order.
        #[test]
        fn recuts_keep_the_order_and_never_worsen_the_widths(
            counts in proptest::collection::vec(1_u16..500, 3..12),
            split in 1_usize..11,
        ) {
            let counts: Vec<_> = counts.into_iter().map(f32::from).collect();
            let present = vec![true; counts.len()];
            let mut space = Space::new(4.0, 1.0);
            space.motion.max_reorder_lag = u32::MAX;
            let goal = endpoint::select(space, &counts, &present, &Layout::default());
            let order: Vec<_> = goal.order().collect();
            let (left, right) = order.split_at(split.min(order.len() - 1));
            let builder = Builder::new(goal.clone(), space);
            let columns = [left.to_vec(), right.to_vec()];
            for held in arrangements(&builder, &columns, &live_weights(&counts)) {
                for recut in recuts(&held, &goal, space, &counts) {
                    proptest::prop_assert!(recut.order().eq(held.order()));
                    proptest::prop_assert!(recut.settled_geometry_fits());
                    proptest::prop_assert!(
                        endpoint::width_inversions(&recut)
                            <= endpoint::width_inversions(&held)
                    );
                }
            }
        }
    }
}
