//! Layouts that preserve the relative order of surviving tiles during a deferred reorder.

use glam::DVec2;

use super::super::{
    endpoint::{TALL_CAP, WIDE_CAP},
    swap::Rect,
};
use super::{Builder, Layout, Slots, Space};

/// How far the worst tile lies outside the aspect caps, as a ratio: 1.0 inside.
pub(super) fn excess(layout: &Layout) -> f64 {
    layout
        .tiles
        .iter()
        .flatten()
        .map(|tile| f64::from(tile.ground_aspect()))
        .map(|aspect| (aspect / WIDE_CAP).max(1.0 / (aspect * TALL_CAP)))
        .fold(1.0, f64::max)
}

/// Shares of `total` in proportion to `weights`, each within its inclusive
/// bounds; `None` when the bounds cannot hold `total`.
fn fill(total: f64, weights: &[f64], bounds: &[(f64, f64)]) -> Option<Vec<f64>> {
    let (least, most) = bounds
        .iter()
        .fold((0.0, 0.0), |(least, most), (low, high)| {
            (least + low, most + high)
        });
    if least > total || most < total || bounds.iter().any(|(low, high)| low > high) {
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

/// `columns` across the field, each tile's area following `weights` above its
/// title floor, and inside the aspect caps when `capped`.
fn arrange(
    builder: &Builder,
    columns: &[Vec<usize>],
    weights: &[f64],
    capped: bool,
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
        .map(|(_, members)| {
            if capped {
                capped_lane(builder, members, gap)
            } else {
                Some((builder.minimum_width(members), f64::INFINITY))
            }
        })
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
                if capped {
                    (
                        floor.max((lane - gap) / WIDE_CAP + gap),
                        TALL_CAP * (lane - gap) + gap,
                    )
                } else {
                    (floor, f64::INFINITY)
                }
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
    layout.heads_fit().then_some(layout)
}

/// The layouts to try, those inside the aspect caps and then the rest from the
/// least excess: the survivors untouched when nothing arrives, then `arriving`
/// joining the last column, taking a new column, or cut into columns the size
/// of the goal's.
pub(super) fn layouts(
    survivors: &Layout,
    goal: &Layout,
    arriving: &[usize],
    space: Space,
    counts: Option<&[f32]>,
    birth_ranks: Option<&[f32]>,
) -> (Vec<Layout>, Vec<Layout>) {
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
    // Choosing a birth slot can avoid a later exchange without moving any survivor
    // out of order. The forecast chooses only its position; current counts size it.
    let ranked = birth_ranks
        .filter(|_| !arriving.is_empty() && !present.is_empty())
        .map(|rank| {
            let mut columns = present.clone();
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
        });
    let mut joined = present.clone();
    match joined.last_mut() {
        Some(last) => last.extend(arriving),
        None => joined.push(arriving.to_vec()),
    }
    let mut opened = present;
    opened.push(arriving.to_vec());
    let order: Vec<_> = joined.iter().flatten().copied().collect();
    let mut rest = order.as_slice();
    let cut = goal
        .columns
        .iter()
        .map(|column| {
            let (members, later) = rest.split_at(column.members().count());
            rest = later;
            members.to_vec()
        })
        .collect();
    let shapes = [joined, opened, cut];
    let (builder, weights) = (&builder, &weights);
    let arranged = |capped| {
        ranked
            .iter()
            .chain(shapes.iter())
            .filter_map(move |columns| arrange(builder, columns, weights, capped))
    };
    let untouched =
        (counts.is_none() && arriving.is_empty()).then(|| survivors.clone());
    let (mut capped, mut loose): (Vec<_>, Vec<_>) = untouched
        .into_iter()
        .partition(|layout| excess(layout) <= 1.0 + 1e-6);
    capped.extend(arranged(true));
    loose.extend(arranged(false));
    loose.sort_by(|a, b| excess(a).total_cmp(&excess(b)));
    (capped, loose)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let layout =
                arrange(&builder, &columns, &weights, true).unwrap_or_else(|| {
                    panic!("capped hold should fit weights {weights:?}")
                });
            assert!(layout.heads_fit());
            assert!(excess(&layout) <= 1.0 + 1e-6);
        }
    }
}
