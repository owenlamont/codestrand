use super::{Layout, retirement::gutter_bounds, swap::Rect};

fn area(rect: Rect) -> f64 {
    (rect.high - rect.low).element_product()
}

fn unavoidable_minimum(field: Rect, count: usize) -> f64 {
    let square = f64::from(super::super::MIN_TILE_SIDE_PX).powi(2);
    if count == 2 {
        // A two-rectangle cover has one straight cut; both tiles span an axis.
        square.max((field.high - field.low).min_element().powi(2) / 3.5)
    } else {
        square
    }
}

pub(super) fn admits_window(
    from: &Layout,
    to: &Layout,
    live: &[Vec<f32>],
    gap: f32,
) -> bool {
    admits_members(from, to, live, None, gap)
}

pub(super) fn admits_members(
    from: &Layout,
    to: &Layout,
    live: &[Vec<f32>],
    members: Option<&[usize]>,
    gap: f32,
) -> bool {
    Window::new(from, live, gap).is_some_and(|window| window.admits(to, members))
}

pub(super) struct Window {
    active: Vec<usize>,
    history: Vec<Vec<f64>>,
    growth: Vec<f64>,
    repositories: usize,
}

impl Window {
    pub(super) fn new(from: &Layout, live: &[Vec<f32>], gap: f32) -> Option<Self> {
        let active: Vec<_> = from
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.map(|_| i))
            .collect();
        let growth = growth_shares(from, &active, live);
        let history = entitlements(from, live, &active, f64::from(gap))?;
        Some(Self {
            active,
            history,
            growth,
            repositories: from.tiles.len(),
        })
    }

    pub(super) fn admits(&self, to: &Layout, members: Option<&[usize]>) -> bool {
        let after = to
            .tiles
            .iter()
            .flatten()
            .map(|t| f64::from(t.area()))
            .sum::<f64>();
        let pixels =
            f64::from(crate::tile_planner::model::framing::VIEWPORT.element_product());
        let minimum = f64::from(super::super::MIN_TILE_SIDE_PX).powi(2);
        let Some(bounds) =
            Bounds::new(&self.history, &self.growth, after * pixels, minimum)
        else {
            return false;
        };
        self.active.iter().zip(bounds.lower).zip(bounds.upper).all(
            |((&i, lower), upper)| {
                if members.is_some_and(|members| !members.contains(&i)) {
                    return true;
                }
                let Some(b) = to.tiles[i] else {
                    return false;
                };
                let lower = lower / pixels / after;
                let upper = upper / pixels / after;
                let share = f64::from(b.area()) / after;
                share + 1e-6 >= lower && share <= upper + 1e-6
            },
        )
    }

    pub(super) fn areas(&self, total: f64) -> Option<Vec<f64>> {
        let minimum = f64::from(super::super::MIN_TILE_SIDE_PX).powi(2);
        let bounds = Bounds::new(&self.history, &self.growth, total, minimum)?;
        let mut result = vec![0.0; self.repositories];
        for (&index, area) in self.active.iter().zip(bounds.areas(total)) {
            result[index] = area;
        }
        Some(result)
    }
}

fn counts(live: &[Vec<f32>], active: &[usize]) -> Vec<Vec<f64>> {
    let mut rows: Vec<_> = live
        .iter()
        .map(|row| active.iter().map(|&i| f64::from(row[i])).collect())
        .collect();
    rows.dedup();
    rows
}

fn entitlements(
    from: &Layout,
    live: &[Vec<f32>],
    active: &[usize],
    gap: f64,
) -> Option<Vec<Vec<f64>>> {
    let field = Rect::from_tile(super::retirement::rectangle_bounds(&from.tiles)?);
    counts(live, active)
        .iter()
        .map(|row| super::entitlement::shares(field.high - field.low, gap, row))
        .collect()
}

pub(super) fn fair_areas(
    from: &Layout,
    live: &[Vec<f32>],
    total: f64,
    gap: f32,
) -> Option<Vec<f64>> {
    Window::new(from, live, gap)?.areas(total)
}

fn shares(weights: &[f64], total: f64, minimum: f64) -> Vec<f64> {
    let mut result = vec![0.0; weights.len()];
    let mut free: Vec<_> = (0..weights.len()).collect();
    let mut available = total;
    while !free.is_empty() {
        let unit = available / free.iter().map(|&i| weights[i]).sum::<f64>();
        let mut pinned = false;
        free.retain(|&i| {
            result[i] = (unit * weights[i]).max(minimum);
            if result[i] <= minimum {
                available -= minimum;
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

fn reseed(
    ids: &[usize],
    original: &[Rect],
    areas: &[f64],
    field: Rect,
    cells: &mut [Rect],
) -> Option<()> {
    if ids.len() == 1 {
        cells[ids[0]] = field;
        return Some(());
    }
    for axis in 0..2 {
        for &id in ids {
            let cut = original[id].high[axis];
            let (left, right): (Vec<_>, Vec<_>) = ids
                .iter()
                .copied()
                .partition(|&i| original[i].high[axis] <= cut + 0.002);
            if left.is_empty()
                || right.is_empty()
                || right.iter().any(|&i| original[i].low[axis] < cut - 0.002)
            {
                continue;
            }
            let total: f64 = ids.iter().map(|&i| areas[i]).sum();
            let fraction = left.iter().map(|&i| areas[i]).sum::<f64>() / total;
            let edge =
                field.low[axis] + (field.high[axis] - field.low[axis]) * fraction;
            let mut a = field;
            let mut b = field;
            a.high[axis] = edge;
            b.low[axis] = edge;
            reseed(&left, original, areas, a, cells)?;
            reseed(&right, original, areas, b, cells)?;
            return Some(());
        }
    }
    None
}

struct Target<'a> {
    field: Rect,
    visible: Rect,
    gap: f64,
    weights: &'a [f64],
    history: &'a [Vec<f64>],
    growth_shares: &'a [f64],
}

struct Bounds {
    fair: Vec<f64>,
    lower: Vec<f64>,
    upper: Vec<f64>,
}

impl Bounds {
    fn new(
        history: &[Vec<f64>],
        growth: &[f64],
        total: f64,
        minimum: f64,
    ) -> Option<Self> {
        let mut lower = vec![minimum; growth.len()];
        let mut upper = vec![total; growth.len()];
        if lower.iter().sum::<f64>() > total {
            return None;
        }
        for row in history {
            for ((low, high), fair) in lower
                .iter_mut()
                .zip(&mut upper)
                .zip(shares(row, total, minimum))
            {
                *low = low.max(0.8 * fair);
                *high = high.min(1.2 * fair);
            }
        }
        let available = total - lower.iter().sum::<f64>();
        if available < -1e-6
            || upper.iter().sum::<f64>() + 1e-6 < total
            || lower.iter().zip(&upper).any(|(low, high)| low > high)
        {
            return None;
        }
        let claims: Vec<_> = lower
            .iter()
            .zip(&upper)
            .zip(growth)
            .map(|((&low, &high), &share)| ((share * total).min(high) - low).max(0.0))
            .collect();
        let claimed = claims.iter().sum::<f64>();
        let fraction = if claimed > 0.0 {
            (available.max(0.0) / claimed).min(1.0)
        } else {
            1.0
        };
        for (low, claim) in lower.iter_mut().zip(claims) {
            *low += fraction * claim;
        }
        Some(Self {
            fair: shares(history.last()?, total, minimum),
            lower,
            upper,
        })
    }

    fn areas(&self, total: f64) -> Vec<f64> {
        let mut areas: Vec<_> = self
            .fair
            .iter()
            .zip(&self.lower)
            .zip(&self.upper)
            .map(|((&fair, &low), &high)| fair.clamp(low, high))
            .collect();
        let difference = total - areas.iter().sum::<f64>();
        let slack: Vec<_> = areas
            .iter()
            .zip(&self.lower)
            .zip(&self.upper)
            .map(|((&area, &low), &high)| {
                if difference > 0.0 {
                    high - area
                } else {
                    area - low
                }
            })
            .collect();
        let available = slack.iter().sum::<f64>();
        if available > 0.0 {
            for (area, slack) in areas.iter_mut().zip(slack) {
                *area += difference * slack / available;
            }
        }
        areas
    }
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
    fn shape_areas(&self, cells: &[Rect], total: f64) -> Option<Vec<f64>> {
        let side = f64::from(super::super::MIN_TILE_SIDE_PX);
        let mut bounds =
            Bounds::new(self.history, self.growth_shares, total, side.powi(2))?;
        for ((lower, &upper), &cell) in
            bounds.lower.iter_mut().zip(&bounds.upper).zip(cells)
        {
            let visible = self.glass(cell);
            let longest = (visible.high - visible.low).max_element();
            let needed = (side.max(longest / 3.5)
                + f64::from(super::super::TILE_SPAN_EPSILON_PX))
                * longest;
            *lower = lower.max(needed.min(upper));
        }
        (bounds.lower.iter().sum::<f64>() <= total).then(|| bounds.areas(total))
    }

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

    fn tile(&self, cell: Rect) -> super::Tile {
        super::lifecycle::glass_in_cell(
            cell.tile(),
            self.field.tile(),
            self.visible.tile(),
            glam::DVec2::splat(self.gap).as_vec2()
                / crate::tile_planner::model::framing::VIEWPORT,
        )
    }

    fn areas(&self, total: f64) -> Option<Vec<f64>> {
        Some(
            Bounds::new(
                self.history,
                self.growth_shares,
                total,
                f64::from(super::super::MIN_TILE_SIDE_PX).powi(2),
            )?
            .areas(total),
        )
    }

    fn valid(&self, cells: &[Rect]) -> bool {
        let total = cells.iter().map(|&r| area(self.glass(r))).sum();
        Bounds::new(
            self.history,
            self.growth_shares,
            total,
            f64::from(super::super::MIN_TILE_SIDE_PX).powi(2),
        )
        .is_some_and(|bounds| self.fits(cells, &bounds))
    }

    fn fits(&self, cells: &[Rect], bounds: &Bounds) -> bool {
        if cells
            .iter()
            .any(|&cell| !self.tile(cell).is_settled_shape())
        {
            return false;
        }
        let tiles: Vec<_> = cells.iter().map(|&r| self.glass(r)).collect();
        tiles
            .iter()
            .zip(&bounds.lower)
            .zip(&bounds.upper)
            .all(|((&r, &low), &high)| {
                let side = r.high - r.low;
                side.min_element() >= f64::from(super::super::MIN_TILE_SIDE_PX)
                    && side.max_element() <= 3.5 * side.min_element()
                    && area(r) + 1e-6 >= low
                    && area(r) <= high + 1e-6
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
            low: field.low + glam::DVec2::new(x, y),
            high: field.low + glam::DVec2::new(right, bottom),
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
    let initial = target.areas(area(target.field)).unwrap_or_else(|| {
        shares(
            target.weights,
            area(target.field),
            unavoidable_minimum(target.visible, target.weights.len()),
        )
    });
    loop {
        let mut areas = initial.clone();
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
            let Some(desired) = target.areas(total) else {
                break;
            };
            areas = desired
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
    let total = cells.iter().map(|&r| area(target.glass(r))).sum();
    let Some(bounds) = Bounds::new(
        target.history,
        target.growth_shares,
        total,
        f64::from(super::super::MIN_TILE_SIDE_PX).powi(2),
    ) else {
        return;
    };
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
                if next < cost && target.fits(&trial, &bounds) {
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
    _labels: &[String],
    gap: f32,
) -> Vec<Layout> {
    let Some(weights) = live.last() else {
        return Vec::new();
    };
    let Some(field) = gutter_bounds(from).map(Rect::from_tile) else {
        return Vec::new();
    };
    let active: Vec<_> = from
        .tiles
        .iter()
        .enumerate()
        .filter_map(|(i, t)| t.map(|_| i))
        .collect();
    if active.is_empty() || active.len() > super::super::MAX_REBALANCE_TILES {
        return Vec::new();
    }
    let counts: Vec<_> = active.iter().map(|&i| f64::from(weights[i])).collect();
    let growth_shares = growth_shares(from, &active, live);
    let Some(history) = entitlements(from, live, &active, f64::from(gap)) else {
        return Vec::new();
    };
    let target = Target {
        field,
        visible: Rect::from_tile(
            super::retirement::rectangle_bounds(&from.tiles).expect("active tiles"),
        ),
        gap: f64::from(gap),
        weights: &counts,
        history: &history,
        growth_shares: &growth_shares,
    };
    let layout = |cells: &[Rect]| {
        let mut layout = from.clone();
        for (&id, &cell) in active.iter().zip(cells) {
            layout.gutters[id] = Some(cell.tile());
            layout.tiles[id] = Some(target.tile(cell));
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
            let mut areas = target.areas(area(field)).unwrap_or_else(|| {
                shares(
                    target.weights,
                    area(field),
                    unavoidable_minimum(target.visible, target.weights.len()),
                )
            });
            for _ in 0..64 {
                seed(&order, &areas, field, axis, &mut cells);
                let total = cells.iter().map(|&r| area(target.glass(r))).sum();
                let Some(desired) = target.areas(total) else {
                    break;
                };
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
    if results.is_empty()
        && let Some(cells) = entitlement_cells(&target)
    {
        results.push(layout(&cells));
    }
    results
}

fn entitlement_cells(target: &Target<'_>) -> Option<Vec<Rect>> {
    let witness = super::entitlement::solution(
        target.visible.high - target.visible.low,
        target.gap,
        target.weights,
    )?;
    let original: Vec<_> = witness
        .rectangles
        .into_iter()
        .map(|mut cell| {
            cell.low += target.visible.low;
            cell.high += target.visible.low;
            for axis in 0..2 {
                cell.low[axis] = if cell.low[axis] > target.visible.low[axis] + 0.002 {
                    cell.low[axis] - target.gap * 0.5
                } else {
                    target.field.low[axis]
                };
                cell.high[axis] = if cell.high[axis] < target.visible.high[axis] - 0.002
                {
                    cell.high[axis] + target.gap * 0.5
                } else {
                    target.field.high[axis]
                };
            }
            cell
        })
        .collect();
    let mut cells = original.clone();
    let ids: Vec<_> = (0..target.weights.len()).collect();
    for _ in 0..64 {
        if target.valid(&cells) {
            return Some(cells);
        }
        let total = cells.iter().map(|&r| area(target.glass(r))).sum();
        let Some(desired) = target.shape_areas(&cells, total) else {
            break;
        };
        let areas: Vec<_> = desired
            .iter()
            .zip(&cells)
            .map(|(desired, &cell)| desired + area(cell) - area(target.glass(cell)))
            .collect();
        if reseed(&ids, &original, &areas, target.field, &mut cells).is_none() {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec2;

    #[test]
    fn intermediate_member_admission_does_not_relax_final_admission() {
        let tiles = [(0.0, 30.0), (30.0, 50.0), (50.0, 100.0)]
            .map(|(left, right)| {
                Some(
                    Rect {
                        low: DVec2::new(left, 0.0),
                        high: DVec2::new(right, 100.0),
                    }
                    .tile(),
                )
            })
            .to_vec();
        let layout = Layout {
            gutters: tiles.clone(),
            tiles,
            columns: Vec::new(),
        };
        let live = [vec![1.0; 3]];
        assert!(admits_members(&layout, &layout, &live, Some(&[0]), 0.0));
        assert!(!admits_members(&layout, &layout, &live, Some(&[1]), 0.0));
        assert!(!admits_window(&layout, &layout, &live, 0.0));
    }

    #[test]
    fn aspect_floor_depends_on_field_not_current_strip() {
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(1200.0, 600.0),
        };
        let minimum = unavoidable_minimum(field, 2);
        assert!((minimum - 600.0_f64.powi(2) / 3.5).abs() < 1e-6);
        let areas = shares(&[1.0, 64.0], area(field), minimum);
        assert_eq!(areas[0], minimum);
        assert!((areas.iter().sum::<f64>() - area(field)).abs() < 1e-6);
        assert_eq!(unavoidable_minimum(field, 11), 256.0);
    }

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
            columns: Vec::new(),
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
            columns: Vec::new(),
            gutters: tiles.clone(),
            tiles,
        };
        let labels: Vec<_> = (0..5).map(|index| index.to_string()).collect();
        let targets = candidates(&from, &[vec![1.0; 5]], &labels, 4.0);
        assert!(!targets.is_empty());
        assert!(targets.iter().all(|target| admits_window(
            &from,
            target,
            &[vec![1.0; 5]],
            4.0
        )));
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
            columns: Vec::new(),
            gutters: tiles.clone(),
            tiles,
        };
        let live = vec![vec![23.0, 38.0, 20.0, 24.0, 29.0, 1.0]];
        let labels = (0..6).map(|index| index.to_string()).collect::<Vec<_>>();
        let targets = candidates(&from, &live, &labels, 4.0);
        assert!(!targets.is_empty());
        assert!(
            targets
                .iter()
                .all(|target| admits_window(&from, target, &live, 4.0))
        );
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
        assert!(
            targets
                .iter()
                .all(|target| admits_window(&from, target, &live, 4.0))
        );
    }

    #[test]
    fn admission_uses_the_same_unavoidable_floor_as_targets() {
        let from = divided(0.5);
        assert!(!admits_window(
            &from,
            &divided(0.005),
            &[vec![1.0, 1000.0]],
            0.0
        ));
        assert!(!admits_window(
            &from,
            &divided(0.0128),
            &[vec![1.0, 1000.0]],
            0.0
        ));
        assert!(admits_window(
            &from,
            &divided(1.0 / 7.0),
            &[vec![1.0, 1000.0]],
            0.0
        ));
    }

    #[test]
    fn settlement_cannot_depend_on_a_write_still_waiting_for_its_avatar() {
        let from = divided(0.5);
        let live = vec![vec![10.0, 10.0], vec![90.0, 10.0]];
        let target = divided(0.84);
        assert!(admits_window(&from, &target, &live[1..], 0.0));
        assert!(!admits_window(&from, &target, &live, 0.0));
        assert!(admits_window(&from, &from, &vec![vec![10.0, 10.0]; 2], 0.0));
    }

    #[test]
    fn late_growth_is_capped_by_the_common_fair_upper_bound() {
        let from = divided(0.145_683_4);
        let mut live = vec![vec![19.0, 260.0]; 205];
        live[198..].fill(vec![23.0, 260.0]);
        let growth = growth_shares(&from, &[0, 1], &live);
        let history = counts(&live, &[0, 1]);
        let total = 20_000.0;
        let bounds = Bounds::new(&history, &growth, total, 256.0).unwrap();
        let upper = 1.2 * 19.0 / 279.0 * total;
        assert!((bounds.upper[0] - upper).abs() < 1e-6);
        assert!((bounds.lower[0] - upper).abs() < 1e-6);
        let areas = bounds.areas(total);
        assert!((areas.iter().sum::<f64>() - total).abs() < 1e-6);
        for row in &history {
            for (&area, fair) in areas.iter().zip(shares(row, total, 256.0)) {
                assert!(area + 1e-6 >= 0.8 * fair && area <= 1.2 * fair + 1e-6);
            }
        }
    }

    #[test]
    fn nonempty_common_bands_must_fit_together() {
        let history: Vec<_> = (0..4)
            .map(|index| {
                let mut row = vec![2.0; 4];
                row[index] = 3.0;
                row
            })
            .collect();
        let lower = 0.8 * 3.0 / 9.0;
        let upper = 1.2 * 2.0 / 9.0;
        assert!(lower <= upper + 1e-12);
        assert!(Bounds::new(&history, &[0.0; 4], 40_000.0, 256.0).is_none());
    }

    #[test]
    fn gross_field_area_does_not_reject_feasible_glass_bounds() {
        let rectangles = [
            [0.0, 0.0, 510.5, 289.0],
            [510.5, 0.0, 1_000.0, 311.0],
            [489.5, 311.0, 1_000.0, 600.0],
            [0.0, 289.0, 489.5, 600.0],
            [489.5, 289.0, 510.5, 311.0],
        ];
        let cells: Vec<_> = rectangles
            .map(|[left, bottom, right, top]| Rect {
                low: DVec2::new(left, bottom),
                high: DVec2::new(right, top),
            })
            .into();
        let live = vec![
            vec![383.0, 394.0, 383.0, 394.0, 0.0],
            vec![383.0, 394.0, 383.0, 394.0, 1.0],
        ];
        let history = counts(&live, &[0, 1, 2, 3, 4]);
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(1_000.0, 600.0),
        };
        let target = Target {
            field,
            visible: field,
            gap: 4.0,
            weights: &history[1],
            history: &history,
            growth_shares: &[0.0; 5],
        };
        assert!(Bounds::new(&history, &[0.0; 5], area(field), 256.0).is_none());
        assert!(target.valid(&cells));
        let from = Layout {
            columns: Vec::new(),
            tiles: cells
                .iter()
                .map(|&cell| Some(target.glass(cell).tile()))
                .collect(),
            gutters: cells.iter().map(|&cell| Some(cell.tile())).collect(),
        };
        let labels = (0..5).map(|index| index.to_string()).collect::<Vec<_>>();
        let targets = candidates(&from, &live, &labels, 4.0);
        assert!(
            !targets.is_empty(),
            "entitlements: {:?}",
            entitlements(&from, &live, &[0, 1, 2, 3, 4], 4.0)
        );
        assert!(
            targets
                .iter()
                .all(|to| admits_window(&from, to, &live, 4.0))
        );
    }

    #[test]
    fn growth_floors_yield_to_fair_shares_when_they_cannot_all_fit() {
        let from = divided(0.85);
        let live = vec![vec![6.0, 3.0], vec![7.0, 3.0]];
        let labels = vec!["first".into(), "second".into()];
        let targets = candidates(&from, &live, &labels, 4.0);
        assert!(!targets.is_empty());
        for target in targets {
            assert!(admits_window(&from, &target, &live, 4.0));
            let total = target
                .tiles
                .iter()
                .flatten()
                .map(|tile| tile.area())
                .sum::<f32>();
            assert!(
                (target.tiles[0].unwrap().area() / total - 11.0 / 15.0).abs() < 1e-5
            );
        }
    }

    #[test]
    fn own_file_growth_gets_a_floor_capped_by_fair_entitlement() {
        let from = divided(0.5);
        let unchanged = vec![vec![7.0, 3.0]; 2];
        assert!(admits_window(&from, &divided(0.7), &unchanged, 0.0));
        let growing = vec![vec![7.0, 3.0], vec![7.0, 4.0], vec![7.0, 3.0]];
        assert!(!admits_window(&from, &divided(0.7), &growing, 0.0));
        assert!(admits_window(&from, &divided(0.64), &growing, 0.0));
        assert!(!admits_window(&from, &divided(0.6), &growing, 0.0));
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
            columns: Vec::new(),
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
            history: &[vec![1.0; 3]],
            growth_shares: &[0.0; 3],
        };
        assign(&from, &[0, 1, 2], &mut cells, &target, &mut 1);
        assert_eq!(cells[0].low, DVec2::new(100.0, 0.0));
    }
}
