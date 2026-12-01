use super::{
    columns::{Column, rectangles},
    swap::Rect,
};
use crate::tile_planner::model::count;
use glam::DVec2;
const MAX_ROW_MEMBERS: usize = 4;
const KEEP_ASPECT: f64 = 2.5;
const KEEP_WEIGHT: f64 = 1_000.0;

#[derive(Clone)]
struct Candidate {
    rows: Vec<Vec<usize>>,
    aspect: f64,
}

#[derive(Clone, Copy)]
struct Step {
    start: usize,
    used: usize,
}

fn candidate(order: &[usize], shares: &[f64], field: DVec2) -> Option<Candidate> {
    let sum = order.iter().map(|&i| shares[i]).sum::<f64>();
    let square = sum * sum * field.x / field.y;
    let mut low = 0.0;
    let mut high = 0.0;
    let mut aspect = 1.0_f64;
    let mut plain = sum * field.x >= 16.0;
    for &i in order {
        let lower = (0.8 * shares[i])
            .max(square / 3.5)
            .max(16.0 * sum / field.y);
        let upper = (1.2 * shares[i]).min(3.5 * square);
        plain &= lower <= upper;
        low += lower;
        high += upper;
        let ratio = square / shares[i].max(lower).min(upper);
        aspect = aspect.max(ratio).max(ratio.recip());
    }
    if plain && low <= sum + 1e-12 && high + 1e-12 >= sum {
        return Some(Candidate {
            rows: order.iter().map(|&i| vec![i]).collect(),
            aspect,
        });
    }
    let mut costs = vec![f64::INFINITY; order.len() + 1];
    let mut previous = vec![None; order.len() + 1];
    costs[0] = 1.0;
    for end in 1..=order.len() {
        for size in 1..=MAX_ROW_MEMBERS.min(end) {
            let start = end - size;
            if !costs[start].is_finite() {
                continue;
            }
            let row = &order[start..end];
            let total = row.iter().map(|&i| shares[i]).sum::<f64>();
            let mut worst = 1.0_f64;
            let legal = row.iter().all(|&i| {
                let width = sum * field.x * shares[i] / total;
                let height = field.y * total / sum;
                worst = worst.max(width / height).max(height / width);
                width >= 16.0 && height >= 16.0 && worst <= 3.5
            });
            let cost = costs[start].max(worst);
            if legal && cost < costs[end] {
                costs[end] = cost;
                previous[end] = Some(start);
            }
        }
    }
    let mut end = order.len();
    let mut rows = Vec::new();
    while end > 0 {
        let start = previous[end]?;
        rows.push(order[start..end].to_vec());
        end = start;
    }
    rows.reverse();
    Some(Candidate {
        rows,
        aspect: costs[order.len()],
    })
}

fn cut(
    order: &[usize],
    shares: &[f64],
    field: DVec2,
    previous: &[Column],
) -> Option<Vec<Column>> {
    let size = order.len();
    if size == 0 {
        return None;
    }
    let mut old = vec![None; shares.len()];
    for (column, group) in previous.iter().enumerate() {
        for member in group.members() {
            old[member] = Some(column);
        }
    }
    let mut geometry = Vec::with_capacity(size);
    for start in 0..size {
        let mut row = Vec::with_capacity(size - start);
        for end in start + 1..=size {
            if !crate::tile_planner::budget::available() {
                return None;
            }
            row.push(candidate(&order[start..end], shares, field));
        }
        geometry.push(row);
    }
    let mut scores = vec![vec![f64::NEG_INFINITY; previous.len() + 1]; size + 1];
    let mut back = vec![vec![None; previous.len() + 1]; size + 1];
    scores[0][0] = 0.0;
    for start in 0..size {
        if !crate::tile_planner::budget::available() {
            return None;
        }
        let mut prefix = Vec::with_capacity(previous.len() + 1);
        let mut best = (f64::NEG_INFINITY, 0);
        for (used, &score) in scores[start].iter().enumerate() {
            if score > best.0 {
                best = (score, used);
            }
            prefix.push(best);
        }
        for end in start + 1..=size {
            let Some(shape) = &geometry[start][end - start - 1] else {
                continue;
            };
            let cost = shape.aspect.ln() + 0.3;
            for used in 0..=previous.len() {
                let score = scores[start][used] - cost;
                if score > scores[end][used] {
                    scores[end][used] = score;
                    back[end][used] = Some(Step { start, used });
                }
            }
            if shape.aspect > KEEP_ASPECT {
                continue;
            }
            let mut kept = vec![0; previous.len()];
            for &i in &order[start..end] {
                if let Some(column) = old[i] {
                    kept[column] += 1;
                }
            }
            for (column, kept) in kept.into_iter().enumerate() {
                let (prior, used) = prefix[column];
                let score = prior + KEEP_WEIGHT * f64::from(count(kept)) - cost;
                if kept > 0 && score > scores[end][column + 1] {
                    scores[end][column + 1] = score;
                    back[end][column + 1] = Some(Step { start, used });
                }
            }
        }
    }
    let mut used = scores[size]
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))?
        .0;
    let mut end = size;
    let mut result = Vec::new();
    while end > 0 {
        let Step { start, used: prior } = back[end][used]?;
        let shape = geometry[start][end - start - 1].as_ref()?;
        result.push(Column {
            rows: shape.rows.clone(),
            upward: false,
            reversed: vec![false; shape.rows.len()],
        });
        end = start;
        used = prior;
    }
    result.reverse();
    for (index, column) in result.iter_mut().enumerate() {
        column.upward = index % 2 == 1;
        for (row, reversed) in column.reversed.iter_mut().enumerate() {
            *reversed = row % 2 == 1;
        }
    }
    Some(result)
}

pub(super) fn proportional_rectangles(
    size: DVec2,
    gap: f64,
    shares: &[f64],
) -> Option<Vec<Rect>> {
    let mut order: Vec<_> = (0..shares.len()).collect();
    order.sort_by(|&a, &b| shares[b].total_cmp(&shares[a]).then(a.cmp(&b)));
    let columns = cut(&order, shares, size, &[])?;
    let field = Rect {
        low: DVec2::ZERO,
        high: size,
    };
    let mut areas: Vec<_> = shares
        .iter()
        .map(|share| share * size.element_product())
        .collect();
    let mut sizes = vec![DVec2::ZERO; shares.len()];
    let mut visible_rectangles = vec![field; shares.len()];
    for _ in 0..64 {
        let layout = rectangles(field, &columns, &areas);
        let mut raw_areas = vec![0.0; shares.len()];
        for (id, cell) in layout.into_iter().enumerate() {
            let cell = cell?;
            let mut visible = cell;
            for axis in 0..2 {
                if cell.low[axis] > 0.002 {
                    visible.low[axis] += gap * 0.5;
                }
                if cell.high[axis] < size[axis] - 0.002 {
                    visible.high[axis] -= gap * 0.5;
                }
            }
            sizes[id] = visible.high - visible.low;
            visible_rectangles[id] = visible;
            raw_areas[id] = (cell.high - cell.low).element_product();
        }
        let total: f64 = sizes.iter().map(|s| s.element_product()).sum();
        for id in 0..areas.len() {
            areas[id] =
                shares[id] * total + raw_areas[id] - sizes[id].element_product();
        }
    }
    Some(visible_rectangles)
}
