use super::{Layout, glide::Rect, retirement::gutter_bounds};

fn area(rect: Rect) -> f64 {
    (rect.high - rect.low).element_product()
}

pub(super) fn admits_window(from: &Layout, to: &Layout, live: &[Vec<f32>]) -> bool {
    live.iter().enumerate().all(|(index, row)| {
        (index > 0 && row == &live[index - 1]) || admits(from, to, &live[..=index])
    })
}

pub(super) fn admits(from: &Layout, to: &Layout, live: &[Vec<f32>]) -> bool {
    let active: Vec<_> = from
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(i, t)| t.map(|_| i))
        .collect();
    let after = to
        .tiles
        .iter()
        .flatten()
        .map(|t| f64::from(t.area()))
        .sum::<f64>();
    let weights: Vec<_> = active
        .iter()
        .map(|&i| f64::from(live.last().expect("history window")[i]))
        .collect();
    let pixels = f64::from(crate::model::framing::VIEWPORT.element_product());
    let growth = growth_shares(from, &active, live);
    let (targets, lower) = settled_bounds(&weights, &growth, after * pixels);
    active
        .iter()
        .zip(targets)
        .zip(lower)
        .all(|((&i, target), floor)| {
            let Some(b) = to.tiles[i] else {
                return false;
            };
            let target = target / pixels / after;
            let floor = floor / pixels / after;
            let share = f64::from(b.area()) / after;
            share + 1e-6 >= floor && share <= 1.2 * target + 1e-6
        })
}

pub(super) fn needed(layout: &Layout, weights: &[f32], growth: f32) -> bool {
    let active: Vec<_> = layout
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(i, t)| t.map(|t| (i, Rect::from_tile(t))))
        .collect();
    let total = active.iter().map(|(_, r)| area(*r)).sum::<f64>();
    let counts: Vec<_> = active.iter().map(|(i, _)| f64::from(weights[*i])).collect();
    let targets = shares(&counts, total);
    let mut excess = 0.0;
    let mut visible = false;
    for ((_, rect), target) in active.iter().zip(targets) {
        excess += (area(*rect) - 1.2 * target).max(0.0);
        visible |= (rect.high - rect.low).min_element() / f64::from(growth.max(1.0))
            >= 4.0
            && area(*rect) > 3.0 * target;
    }
    visible || excess > 0.05 * total
}

fn shares(weights: &[f64], total: f64) -> Vec<f64> {
    let mut result = vec![0.0; weights.len()];
    let mut free: Vec<_> = (0..weights.len()).collect();
    let mut available = total;
    while !free.is_empty() {
        let unit = available / free.iter().map(|&i| weights[i]).sum::<f64>();
        let mut pinned = false;
        free.retain(|&i| {
            result[i] = (unit * weights[i]).max(256.0);
            if result[i] <= 256.0 {
                available -= 256.0;
                pinned = true;
                false
            } else {
                true
            }
        });
        if !pinned {
            break;
        }
    }
    result
}

fn seed(ids: &[usize], weights: &[f64], field: Rect, axis: usize, cells: &mut [Rect]) {
    if ids.len() == 1 {
        cells[ids[0]] = field;
        return;
    }
    let total = ids.iter().map(|&i| weights[i]).sum::<f64>();
    let mut prefix = 0.0;
    let mut cut = (1, weights[ids[0]], f64::INFINITY);
    for (index, &id) in ids.iter().enumerate().take(ids.len() - 1) {
        prefix += weights[id];
        let error = (prefix - total * 0.5).abs();
        if error < cut.2 {
            cut = (index + 1, prefix, error);
        }
    }
    let edge = field.low[axis] + (field.high[axis] - field.low[axis]) * cut.1 / total;
    let mut a = field;
    let mut b = field;
    a.high[axis] = edge;
    b.low[axis] = edge;
    let longer_axis = |r: Rect| usize::from(r.high.y - r.low.y > r.high.x - r.low.x);
    seed(&ids[..cut.0], weights, a, longer_axis(a), cells);
    seed(&ids[cut.0..], weights, b, longer_axis(b), cells);
}

struct Target<'a> {
    field: Rect,
    visible: Rect,
    gap: f64,
    weights: &'a [f64],
    growth_shares: &'a [f64],
}

fn settled_bounds(weights: &[f64], growth: &[f64], total: f64) -> (Vec<f64>, Vec<f64>) {
    let fair = shares(weights, total);
    let claims: Vec<_> = fair
        .iter()
        .zip(growth)
        .map(|(&target, &share)| {
            ((share * total).min(1.2 * target) - 0.8 * target).max(0.0)
        })
        .collect();
    let claimed = claims.iter().sum::<f64>();
    let available = (total - 0.8 * fair.iter().sum::<f64>()).max(0.0);
    let fraction = if claimed > 0.0 {
        (available / claimed).min(1.0)
    } else {
        1.0
    };
    let lower = fair
        .iter()
        .zip(claims)
        .map(|(&target, claim)| 0.8 * target + fraction * claim)
        .collect();
    (fair, lower)
}

fn growth_shares(from: &Layout, active: &[usize], live: &[Vec<f32>]) -> Vec<f64> {
    let total = from
        .tiles
        .iter()
        .flatten()
        .map(|tile| f64::from(tile.area()))
        .sum::<f64>();
    active
        .iter()
        .map(|&index| {
            if live.windows(2).any(|rows| rows[1][index] > rows[0][index]) {
                f64::from(from.tiles[index].expect("active tile").area()) / total
            } else {
                0.0
            }
        })
        .collect()
}

impl Target<'_> {
    fn glass(&self, mut cell: Rect) -> Rect {
        for axis in 0..2 {
            cell.low[axis] = if cell.low[axis] > self.field.low[axis] + 0.002 {
                cell.low[axis] + self.gap * 0.5
            } else {
                self.visible.low[axis]
            };
            cell.high[axis] = if cell.high[axis] < self.field.high[axis] - 0.002 {
                cell.high[axis] - self.gap * 0.5
            } else {
                self.visible.high[axis]
            };
        }
        cell
    }

    fn areas(&self, total: f64) -> Vec<f64> {
        let (fair, lower) = settled_bounds(self.weights, self.growth_shares, total);
        let extra = fair
            .iter()
            .zip(&lower)
            .map(|(&a, &b)| (b - a).max(0.0))
            .sum::<f64>();
        let spare = fair
            .iter()
            .zip(&lower)
            .map(|(&a, &b)| (a - b).max(0.0))
            .sum::<f64>();
        let fraction = if spare > 0.0 {
            (extra / spare).min(1.0)
        } else {
            0.0
        };
        fair.iter()
            .zip(lower)
            .map(|(&target, floor)| {
                target.max(floor) - fraction * (target - floor).max(0.0)
            })
            .collect()
    }

    fn valid(&self, cells: &[Rect]) -> bool {
        let tiles: Vec<_> = cells.iter().map(|&r| self.glass(r)).collect();
        let (fair, lower) = settled_bounds(
            self.weights,
            self.growth_shares,
            tiles.iter().map(|&r| area(r)).sum(),
        );
        tiles
            .iter()
            .zip(fair)
            .zip(lower)
            .all(|((&r, target), floor)| {
                let side = r.high - r.low;
                side.min_element() >= 16.0
                    && side.max_element() <= 3.5 * side.min_element()
                    && area(r) + 1e-6 >= floor
                    && area(r) <= 1.2 * target + 1e-6
            })
    }
}

fn windmill(field: Rect, areas: [f64; 5]) -> Option<[Rect; 5]> {
    let size = field.high - field.low;
    let (width, height) = (size.x, size.y);
    let [top, right, bottom, left, _] = areas;
    let total = width * height;
    let qa = height * (bottom + left - total);
    let qb = (total - left) * (total - right) + width * top * height
        - bottom * (total + top);
    let qc = width * top * (bottom - total + right);
    let discriminant = qb * qb - 4.0 * qa * qc;
    if discriminant < 0.0 || qa.abs() < 1e-12 {
        return None;
    }
    for right_cut in [
        (-qb + discriminant.sqrt()) / (2.0 * qa),
        (-qb - discriminant.sqrt()) / (2.0 * qa),
    ] {
        if !(0.0..width).contains(&right_cut) || right_cut == 0.0 {
            continue;
        }
        let (top_cut, bottom_cut) = (top / right_cut, right / (width - right_cut));
        let left_cut = left / (height - top_cut);
        if !(0.0 < top_cut
            && top_cut < bottom_cut
            && bottom_cut < height
            && 0.0 < left_cut
            && left_cut < right_cut)
        {
            continue;
        }
        let rect = |x, y, right, bottom| Rect {
            low: field.low + bevy::math::DVec2::new(x, y),
            high: field.low + bevy::math::DVec2::new(right, bottom),
        };
        return Some([
            rect(0.0, 0.0, right_cut, top_cut),
            rect(right_cut, 0.0, width, bottom_cut),
            rect(left_cut, bottom_cut, width, height),
            rect(0.0, top_cut, left_cut, height),
            rect(left_cut, top_cut, right_cut, bottom_cut),
        ]);
    }
    None
}

fn grouped(target: &Target<'_>) -> Vec<Vec<Rect>> {
    let mut ids: Vec<_> = (0..target.weights.len()).collect();
    if ids.len() < 5 {
        return Vec::new();
    }
    ids.sort_by(|&a, &b| {
        target.weights[b]
            .total_cmp(&target.weights[a])
            .then(a.cmp(&b))
    });
    let centre = ids.pop().expect("at least five tiles");
    let mut groups: [Vec<usize>; 4] = std::array::from_fn(|_| Vec::new());
    let mut totals = [0.0_f64; 4];
    for id in ids {
        let group = (0..4)
            .min_by(|&a, &b| totals[a].total_cmp(&totals[b]).then(a.cmp(&b)))
            .expect("four groups");
        groups[group].push(id);
        totals[group] += target.weights[id].max(1.0);
    }
    let mut results = Vec::new();
    let mut order = [0, 1, 2, 3];
    loop {
        let mut areas = target.areas(area(target.field));
        let mut cells = vec![target.field; target.weights.len()];
        for _ in 0..64 {
            let mut arms = [areas[centre]; 5];
            for (arm, &group) in order.iter().enumerate() {
                arms[arm] = groups[group].iter().map(|&id| areas[id]).sum();
            }
            let Some(parts) = windmill(target.field, arms) else {
                break;
            };
            cells[centre] = parts[4];
            for (&group, part) in order.iter().zip(parts) {
                let size = part.high - part.low;
                seed(
                    &groups[group],
                    &areas,
                    part,
                    usize::from(size.y > size.x),
                    &mut cells,
                );
            }
            if target.valid(&cells) {
                results.push(cells);
                break;
            }
            let total = cells.iter().map(|&r| area(target.glass(r))).sum();
            areas = target
                .areas(total)
                .iter()
                .zip(&cells)
                .map(|(&desired, &r)| desired + area(r) - area(target.glass(r)))
                .collect();
        }
        if results.len() == 4 {
            break;
        }
        let Some(pivot) = (0..3).rev().find(|&i| order[i] < order[i + 1]) else {
            break;
        };
        let next = (pivot + 1..4)
            .rev()
            .find(|&i| order[i] > order[pivot])
            .expect("permutation successor");
        order.swap(pivot, next);
        order[pivot + 1..].reverse();
    }
    results
}

fn assign(
    from: &Layout,
    active: &[usize],
    cells: &mut [Rect],
    target: &Target<'_>,
    remaining: &mut usize,
) {
    let score = |cells: &[Rect]| {
        let mut maximum = 0.0_f64;
        let mut sum = 0.0;
        for (&id, &rect) in active.iter().zip(cells) {
            let old = Rect::from_tile(from.tiles[id].expect("active tile"));
            let to = target.glass(rect);
            maximum = maximum.max(
                (old.low - to.low)
                    .abs()
                    .max((old.high - to.high).abs())
                    .max_element(),
            );
            sum += ((old.low + old.high - to.low - to.high) * 0.5).length();
        }
        (maximum, sum)
    };
    for _ in 0..64 {
        let mut best = cells.to_vec();
        let mut cost = score(cells);
        for first in 0..cells.len() {
            for second in first + 1..cells.len() {
                let Some(next) = remaining.checked_sub(1) else {
                    cells.copy_from_slice(&best);
                    return;
                };
                *remaining = next;
                let mut trial = cells.to_vec();
                trial.swap(first, second);
                let next = score(&trial);
                if next < cost && target.valid(&trial) {
                    best = trial;
                    cost = next;
                }
            }
        }
        if score(cells) <= cost {
            break;
        }
        cells.copy_from_slice(&best);
    }
}

pub(super) fn candidates(
    from: &Layout,
    live: &[Vec<f32>],
    labels: &[String],
    gap: f32,
) -> Vec<Layout> {
    let Some(weights) = live.last() else {
        return Vec::new();
    };
    let Some(field) = gutter_bounds(from).map(Rect::from_tile) else {
        return Vec::new();
    };
    let mut active: Vec<_> = from
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(i, t)| t.map(|_| i))
        .collect();
    if active.is_empty() || active.len() > super::super::MAX_REBALANCE_TILES {
        return Vec::new();
    }
    active.sort_by(|&a, &b| labels[a].cmp(&labels[b]));
    let counts: Vec<_> = active.iter().map(|&i| f64::from(weights[i])).collect();
    let growth_shares = growth_shares(from, &active, live);
    let target = Target {
        field,
        visible: Rect::from_tile(
            super::retirement::rectangle_bounds(&from.tiles).expect("active tiles"),
        ),
        gap: f64::from(gap),
        weights: &counts,
        growth_shares: &growth_shares,
    };
    let layout = |cells: &[Rect]| {
        let mut layout = from.clone();
        for (&id, &cell) in active.iter().zip(cells) {
            layout.gutters[id] = Some(cell.tile());
            layout.tiles[id] = Some(target.glass(cell).tile());
        }
        layout
    };
    let mut results = Vec::new();
    for reverse in [false, true] {
        for axis in 0..2 {
            let mut remaining = 1_024;
            let mut order: Vec<_> = (0..active.len()).collect();
            order.sort_by(|&a, &b| {
                let comparison = counts[a].total_cmp(&counts[b]);
                (if reverse {
                    comparison.reverse()
                } else {
                    comparison
                })
                .then(a.cmp(&b))
            });
            let mut cells = vec![field; active.len()];
            let mut areas = target.areas(area(field));
            for _ in 0..64 {
                seed(&order, &areas, field, axis, &mut cells);
                let total = cells.iter().map(|&r| area(target.glass(r))).sum();
                let desired = target.areas(total);
                areas = desired
                    .iter()
                    .zip(&cells)
                    .map(|(&desired, &r)| desired + area(r) - area(target.glass(r)))
                    .collect();
            }
            if !target.valid(&cells) {
                continue;
            }
            assign(from, &active, &mut cells, &target, &mut remaining);
            results.push(layout(&cells));
        }
    }
    if results.is_empty() {
        results.extend(grouped(&target).iter().map(|cells| layout(cells)));
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::math::DVec2;

    fn divided(fraction: f64) -> Layout {
        let a = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(200.0 * fraction, 100.0),
        };
        let b = Rect {
            low: DVec2::new(200.0 * fraction, 0.0),
            high: DVec2::new(200.0, 100.0),
        };
        let tiles = vec![Some(a.tile()), Some(b.tile())];
        Layout {
            gutters: tiles.clone(),
            tiles,
        }
    }

    #[test]
    fn fair_partitions_do_not_require_a_windmill() {
        let tiles: Vec<_> = (0..5)
            .map(|index| {
                Some(
                    Rect {
                        low: DVec2::new(f64::from(index) * 400.0, 0.0),
                        high: DVec2::new(f64::from(index + 1) * 400.0, 1_000.0),
                    }
                    .tile(),
                )
            })
            .collect();
        let from = Layout {
            gutters: tiles.clone(),
            tiles,
        };
        let labels: Vec<_> = (0..5).map(|index| index.to_string()).collect();
        let targets = candidates(&from, &[vec![1.0; 5]], &labels, 4.0);
        assert!(!targets.is_empty());
        assert!(
            targets
                .iter()
                .all(|target| admits(&from, target, &[vec![1.0; 5]]))
        );
    }

    #[test]
    fn a_small_tile_can_settle_inside_a_grouped_partition() {
        let tiles: Vec<_> = (0..6)
            .map(|index| {
                Some(
                    Rect {
                        low: DVec2::new(f64::from(index) * 300.0, 0.0),
                        high: DVec2::new(f64::from(index + 1) * 300.0, 900.0),
                    }
                    .tile(),
                )
            })
            .collect();
        let from = Layout {
            gutters: tiles.clone(),
            tiles,
        };
        let live = vec![vec![23.0, 38.0, 20.0, 24.0, 29.0, 1.0]];
        let labels = (0..6).map(|index| index.to_string()).collect::<Vec<_>>();
        let targets = candidates(&from, &live, &labels, 4.0);
        assert!(!targets.is_empty());
        assert!(targets.iter().all(|target| admits(&from, target, &live)));
        assert!(targets.iter().all(|target| {
            target
                .tiles
                .iter()
                .flatten()
                .all(|tile| tile.is_settled_shape())
        }));
    }
    #[test]
    fn settlement_targets_preserve_a_growing_tiles_share() {
        let from = divided(0.5);
        let live = vec![vec![7.0, 3.0], vec![7.0, 4.0]];
        let labels = vec!["first".into(), "second".into()];
        let targets = candidates(&from, &live, &labels, 4.0);
        assert!(!targets.is_empty());
        assert!(targets.iter().all(|target| admits(&from, target, &live)));
    }

    #[test]
    fn admission_uses_the_same_pixel_floor_as_targets() {
        let from = divided(0.5);
        assert!(!admits(&from, &divided(0.005), &[vec![1.0, 1000.0]]));
        assert!(admits(&from, &divided(0.0128), &[vec![1.0, 1000.0]]));
    }

    #[test]
    fn settlement_cannot_depend_on_a_write_still_waiting_for_its_avatar() {
        let from = divided(0.5);
        let live = vec![vec![10.0, 10.0], vec![90.0, 10.0]];
        let target = divided(0.88);
        assert!(admits(&from, &target, &live));
        assert!(!admits_window(&from, &target, &live));
        assert!(admits_window(&from, &from, &vec![vec![10.0, 10.0]; 2]));
    }

    #[test]
    fn growth_floors_yield_to_fair_shares_when_they_cannot_all_fit() {
        let from = divided(0.85);
        let live = vec![vec![6.0, 3.0], vec![7.0, 3.0]];
        let labels = vec!["first".into(), "second".into()];
        let targets = candidates(&from, &live, &labels, 4.0);
        assert!(!targets.is_empty());
        for target in targets {
            assert!(admits(&from, &target, &live));
            let total = target
                .tiles
                .iter()
                .flatten()
                .map(|tile| tile.area())
                .sum::<f32>();
            assert!((target.tiles[0].unwrap().area() / total - 0.76).abs() < 1e-5);
        }
    }

    #[test]
    fn own_file_growth_gets_a_floor_capped_by_fair_entitlement() {
        let from = divided(0.5);
        let unchanged = vec![vec![7.0, 3.0]; 2];
        assert!(admits(&from, &divided(0.7), &unchanged));
        let growing = vec![vec![7.0, 3.0], vec![7.0, 4.0], vec![7.0, 3.0]];
        assert!(!admits(&from, &divided(0.7), &growing));
        assert!(admits(&from, &divided(0.64), &growing));
        assert!(!admits(&from, &divided(0.6), &growing));
    }

    #[test]
    fn windmill_changes_topology_without_a_spanning_cut() {
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::splat(200.0),
        };
        let parts = windmill(field, [9600.0, 9600.0, 9600.0, 9600.0, 1600.0]).unwrap();
        assert!(
            (parts.iter().map(|&r| area(r)).sum::<f64>() - area(field)).abs() < 0.001
        );
        for (i, a) in parts.iter().enumerate() {
            assert!((a.high - a.low).max_element() < 200.0);
            assert!(
                parts[..i]
                    .iter()
                    .all(|b| (a.high.min(b.high) - a.low.max(b.low)).min_element()
                        <= 0.0)
            );
        }
    }

    #[test]
    fn assignment_keeps_its_best_move_when_the_budget_expires() {
        let mut cells: Vec<_> = (0..3)
            .map(|index| Rect {
                low: DVec2::new(f64::from(index) * 100.0, 0.0),
                high: DVec2::new(f64::from(index + 1) * 100.0, 100.0),
            })
            .collect();
        let tiles = [cells[1], cells[0], cells[2]]
            .map(|cell| Some(cell.tile()))
            .to_vec();
        let from = Layout {
            gutters: tiles.clone(),
            tiles,
        };
        let target = Target {
            field: Rect {
                low: DVec2::ZERO,
                high: DVec2::new(300.0, 100.0),
            },
            visible: Rect::from_tile(gutter_bounds(&from).unwrap()),
            gap: 0.0,
            weights: &[1.0; 3],
            growth_shares: &[0.0; 3],
        };
        assign(&from, &[0, 1, 2], &mut cells, &target, &mut 1);
        assert_eq!(cells[0].low, DVec2::new(100.0, 0.0));
    }
}
