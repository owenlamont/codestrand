//! Layouts that preserve the relative order of surviving tiles during a deferred reorder.

use glam::DVec2;

use super::super::{
    endpoint::{TALL_CAP, WIDE_CAP},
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
    let (width, height) = (builder.width(), builder.height());
    let occupied: Vec<_> = columns
        .iter()
        .enumerate()
        .filter(|(_, members)| !members.is_empty())
        .collect();
    let lanes: Vec<_> = occupied
        .iter()
        .map(|(_, members)| capped_lane(builder, members, gap))
        .collect::<Option<_>>()?;
    let masses: Vec<f64> = occupied
        .iter()
        .map(|(_, members)| members.iter().map(|&id| weights[id]).sum())
        .collect();
    let widths = fill(width, &masses, &lanes)?;
    let mut layout = builder.current.clone();
    let mut left = builder.field.low.x;
    for (position, (&(index, members), lane)) in occupied.iter().zip(widths).enumerate()
    {
        let right = if position + 1 == occupied.len() {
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
        |counts| {
            counts
                .iter()
                .map(|&count| f64::from(count.max(1.0)))
                .collect()
        },
    );
    let present = Slots::from_layout(survivors).0;
    // The forecast can avoid a later exchange while current counts size the tile.
    let ranked = birth_ranks
        .filter(|_| !arriving.is_empty() && !present.is_empty())
        .map(|rank| forecast_births(present.clone(), arriving, rank));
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
    if let Some(ranked) =
        ranked.and_then(|columns| arrange(&builder, &columns, &weights))
    {
        layouts.push(ranked);
    }
    if let Some(joined) = arrange(&builder, &joined, &weights)
        && !layouts.contains(&joined)
    {
        layouts.push(joined);
    }
    let mut candidates: Vec<_> = [tail_cut, Some(cut)]
        .into_iter()
        .flatten()
        .filter_map(|columns| arrange(&builder, &columns, &weights))
        .collect();
    if !arriving.is_empty() {
        candidates.sort_by_cached_key(|layout| {
            let first = layout
                .order()
                .next()
                .and_then(|id| layout.tiles[id])
                .unwrap();
            let largest_first = layout
                .tiles
                .iter()
                .flatten()
                .all(|tile| tile.area() <= first.area() + 1e-6);
            (!largest_first, share_error(layout, &weights).to_bits())
        });
    }
    for layout in candidates {
        if !layouts.contains(&layout) {
            layouts.push(layout);
        }
    }
    if let Some(opened) = arrange(&builder, &opened, &weights)
        && !layouts.contains(&opened)
    {
        layouts.push(opened);
    }
    layouts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_birth_uses_a_legal_cut_before_opening_a_singleton() {
        let space = Space::new(4.0, 1.0);
        let counts = [500.0, 100.0, 100.0, 100.0, 100.0, 1.0];
        let mut minimum = [glam::Vec2::new(16.0, 130.0); 6];
        minimum[5].y = 115.0;
        let builder = Builder::new(
            Layout {
                minimum_heads: minimum.into(),
                tiles: vec![None; 6],
                gutters: vec![None; 6],
                ..Layout::default()
            },
            space,
        );
        let weights = counts.map(f64::from);
        let survivors = arrange(&builder, &[vec![0], vec![1, 2, 3, 4]], &weights)
            .expect("survivors fit");
        let goal = arrange(&builder, &[vec![0], vec![1, 2], vec![3, 4, 5]], &weights)
            .expect("the cut fits");
        let layouts = layouts(&survivors, &goal, &[5], space, Some(&counts), None);
        let held = &layouts[0];
        assert_eq!(Slots::from_layout(held), Slots::from_layout(&goal));
        assert!(held.tiles[5].unwrap().area() < held.tiles[0].unwrap().area() / 10.0);
    }

    #[test]
    fn capped_hold_gives_a_tall_title_enough_width_and_its_neighbour_enough_height() {
        let builder = Builder::new(
            Layout {
                minimum_heads: [
                    glam::Vec2::splat(16.0),
                    glam::Vec2::new(16.0, 450.0),
                    glam::Vec2::splat(16.0),
                ]
                .into(),
                tiles: vec![None; 3],
                gutters: vec![None; 3],
                ..Layout::default()
            },
            Space::new(4.0, 1.0),
        );
        let columns = [vec![0], vec![1, 2]];
        for weights in [[100.0, 1.0, 1.0], [1.0, 100.0, 100.0]] {
            let layout = arrange(&builder, &columns, &weights).unwrap_or_else(|| {
                panic!("capped hold should fit weights {weights:?}")
            });
            assert!(layout.heads_fit());
            assert!(layout.settled_geometry_fits());
        }
    }
}
