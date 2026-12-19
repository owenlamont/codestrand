//! Layouts that preserve the relative order of surviving tiles during a deferred reorder.

use glam::DVec2;

use super::super::{
    endpoint::{self, SHARE_TOLERANCE, TALL_CAP, WIDE_CAP},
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
    let mut floors: Vec<_> = members
        .iter()
        .map(|&id| f64::from(builder.current.minimum_head(id).y) + 0.001)
        .collect();
    floors.sort_unstable_by(|a, b| b.total_cmp(a));
    let count = |n| f64::from(u32::try_from(n).unwrap());
    let available = builder.height() - gap * count(floors.len());
    let tallest = floors[0].max(available / count(floors.len()));
    let minimum = builder.minimum_width(members).max(tallest / TALL_CAP + gap);
    let mut remaining = available;
    let mut widest = f64::INFINITY;
    // Each possible set of floor-bound rows leaves a height budget for the other rows.
    for (index, floor) in floors.iter().enumerate() {
        widest = widest.min(remaining / count(floors.len() - index) * WIDE_CAP + gap);
        remaining -= floor;
    }
    (remaining >= 0.0).then_some((minimum, widest))
}

fn arrange(
    builder: &Builder,
    columns: &[Vec<usize>],
    weights: &[f64],
) -> Option<Layout> {
    let gap = f64::from(builder.space.gap);
    let occupied = columns.iter().filter(|members| !members.is_empty());
    let lanes: Vec<_> = occupied
        .clone()
        .map(|members| capped_lane(builder, members, gap))
        .collect::<Option<_>>()?;
    let masses: Vec<f64> = occupied
        .map(|members| members.iter().map(|&id| weights[id]).sum())
        .collect();
    let widths = fill(builder.width(), &masses, &lanes)?;
    // An unlimited hold may never get an exchange to correct an inverted width.
    if builder.space.motion.max_reorder_lag == u32::MAX
        && widths.windows(2).any(|pair| pair[0] < pair[1])
        && let Some(balanced) = endpoint::rebalanced_widths(widths.iter().copied())
        && balanced
            .iter()
            .zip(&lanes)
            .all(|(width, &(low, high))| (low..=high).contains(width))
        && let Some(layout) = place(builder, columns, weights, &balanced)
        && share_error(&layout, weights) <= SHARE_TOLERANCE
    {
        return Some(layout);
    }
    place(builder, columns, weights, &widths)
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
        let rows: Vec<_> = members
            .iter()
            .map(|&id| {
                let floor = f64::from(layout.minimum_head(id).y) + gap + 0.001;
                (
                    floor.max((lane - gap) / WIDE_CAP + gap),
                    TALL_CAP * (lane - gap) + gap,
                )
            })
            .collect();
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

fn share_error(layout: &Layout, weights: &[f64]) -> f64 {
    let members: Vec<_> = layout.order().collect();
    let areas: Vec<_> = members
        .iter()
        .map(|&id| f64::from(layout.tiles[id].unwrap().pixels().element_product()))
        .collect();
    let floors: Vec<_> = members
        .iter()
        .map(|&id| {
            (
                f64::from(layout.minimum_head(id).element_product()),
                f64::INFINITY,
            )
        })
        .collect();
    let weights: Vec<_> = members.iter().map(|&id| weights[id]).collect();
    fill(areas.iter().sum(), &weights, &floors).map_or(f64::INFINITY, |ideal| {
        areas
            .iter()
            .zip(ideal)
            .map(|(actual, ideal)| (actual / ideal - 1.0).abs())
            .fold(0.0, f64::max)
    })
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

pub(super) fn report_shortfall(held: &Layout, counts: &[f32]) {
    let error = share_error(held, &live_weights(counts));
    if error > SHARE_TOLERANCE {
        eprintln!(
            "tile planning held_share_fallback repositories={} share_error={error:.6} width_inversions={} area_inversions={}",
            held.order().count(),
            endpoint::width_inversions(held),
            area_inversions(held),
        );
    }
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
                .min_by_key(|members| {
                    members.iter().map(|&k| weights[k]).sum::<f64>().to_bits()
                })
                .expect("occupied field")
        };
        let row = members
            .iter()
            .position(|&other| rank[id] > rank[other])
            .unwrap_or(members.len());
        members.insert(row, id);
    }
    columns
}

fn rank_births(
    direct: &mut [Layout],
    cuts: &mut [Layout],
    goal: &Layout,
    weights: &[f64],
) {
    let wanted = Slots::from_layout(goal);
    let limit = goal.column_depth();
    let priority = |layout: &Layout| {
        let error = share_error(layout, weights);
        let misses = error > SHARE_TOLERANCE;
        let inversions = endpoint::width_inversions(layout);
        // Repeated share misses can stack births in one column without a depth limit.
        let excess = layout.column_depth().saturating_sub(limit);
        (
            misses,
            inversions != 0,
            if misses { excess } else { 0 },
            inversions,
            area_inversions(layout),
            Slots::from_layout(layout).disorder(&wanted),
            error.to_bits(),
        )
    };
    direct.sort_by_cached_key(priority);
    cuts.sort_by_cached_key(priority);
}

pub(super) fn layouts(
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
    // The forecast can avoid a later exchange while current counts size the tile.
    let forecast = birth_ranks.filter(|_| !arriving.is_empty() && !present.is_empty());
    let ranked = forecast.map(|rank| forecast_births(present.clone(), arriving, rank));
    let spread = forecast
        .map(|rank| spread_births(present.clone(), arriving, rank, goal, &weights));
    let mut joined = present.clone();
    match joined.last_mut() {
        Some(last) => last.extend(arriving),
        None => joined.push(arriving.to_vec()),
    }
    let mut opened = present;
    opened.push(arriving.to_vec());
    let order: Vec<_> = joined.iter().flatten().copied().collect();
    let mut rest = order.as_slice();
    let cut: Vec<Vec<usize>> = goal
        .columns
        .iter()
        .map(|column| {
            let (members, later) = rest.split_at(column.members().count());
            rest = later;
            members.to_vec()
        })
        .collect();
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
    let fit = |columns: Vec<Vec<usize>>| arrange(&builder, &columns, &weights);
    let mut direct: Vec<_> = [ranked, spread, Some(joined)]
        .into_iter()
        .flatten()
        .filter_map(fit)
        .collect();
    let mut opened = fit(opened);
    let mut cuts: Vec<_> = [tail_cut, Some(cut)]
        .into_iter()
        .flatten()
        .filter_map(fit)
        .collect();
    if forecast.is_some() {
        // Try a new column before a recut because a transfer can stall a commit.
        direct.extend(opened.take());
        rank_births(&mut direct, &mut cuts, goal, &weights);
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
    fn a_heavier_right_column_can_share_width_only_within_tolerance() {
        let builder = two_pairs(1.0);
        for (right, inversions) in [(1.25, 0), (2.0, 1), (5.0, 1)] {
            let weights = [1.0, 1.0, right, right];
            let held = arrange(&builder, &[vec![0, 1], vec![2, 3]], &weights).unwrap();
            let error = share_error(&held, &weights);
            assert!(
                error <= SHARE_TOLERANCE,
                "right={right} share error {error}"
            );
            assert_eq!(endpoint::width_inversions(&held), inversions);
        }
    }

    #[test]
    fn a_column_within_tolerance_can_still_oversize_its_smallest_row() {
        let weights = [1.0, 5.0, 4.0, 3.0];
        let held =
            arrange(&two_pairs(1.0), &[vec![0, 1], vec![2, 3]], &weights).unwrap();
        let error = share_error(&held, &weights);
        assert!(error <= SHARE_TOLERANCE, "share error {error}");
        assert_eq!(endpoint::width_inversions(&held), 1);
    }

    #[test]
    fn a_twentyfold_weight_difference_keeps_the_narrow_column_at_its_aspect_limit() {
        let weights = [1.0, 1.0, 20.0, 20.0];
        let held =
            arrange(&two_pairs(1.0), &[vec![0, 1], vec![2, 3]], &weights).unwrap();
        let size = held.tiles[0].unwrap().pixels();
        assert!((f64::from(size.y) - TALL_CAP * f64::from(size.x)).abs() < 0.001);
    }

    #[test]
    fn a_pooled_row_rounding_past_the_aspect_cap_keeps_the_original_widths() {
        let builder = two_pairs(23.0);
        let columns = [vec![0, 1], vec![2, 3]];
        let weights = [1.0, 4.0, 5.0, 1.0];
        let pooled = [builder.width() * 0.5; 2];
        assert!(place(&builder, &columns, &weights, &pooled).is_none());
        let held = arrange(&builder, &columns, &weights).unwrap();
        assert_eq!(endpoint::width_inversions(&held), 1);
    }

    fn first_birth_layout<const N: usize>(counts: [f32; N]) -> Layout {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let mut present = [true; N];
        present[N - 1] = false;
        let before = endpoint::select(space, &counts, &present, &Layout::default());
        let goal = endpoint::select(space, &counts, &[true; N], &before);
        layouts(
            &before,
            &goal,
            &[N - 1],
            space,
            Some(&counts),
            Some(&counts),
        )
        .remove(0)
    }

    #[test]
    fn a_birth_prefers_shares_within_tolerance_to_ordered_widths() {
        let counts = [2.0, 1.0, 2.0];
        let held = first_birth_layout(counts);
        let error = share_error(&held, &counts.map(f64::from));
        assert!(error <= SHARE_TOLERANCE, "share error {error}");
        assert_eq!(endpoint::width_inversions(&held), 1);
    }

    #[test]
    fn a_birth_within_tolerance_prefers_ordered_widths_to_matching_goal_columns() {
        let held = first_birth_layout([5.0, 3.0, 4.0]);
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
        let survivors =
            arrange(&builder, &[vec![0, 1]], &weights).expect("survivors fit");
        let goal = arrange(&builder, &[vec![0], vec![1], vec![2]], &weights)
            .expect("the goal fits");
        assert!(arrange(&builder, &[vec![0, 1, 2]], &weights).is_none());
        let layouts = layouts(&survivors, &goal, &[2], space, Some(&counts), None);
        assert_eq!(Slots::from_layout(&layouts[0]), Slots::from_layout(&goal));
    }
}
