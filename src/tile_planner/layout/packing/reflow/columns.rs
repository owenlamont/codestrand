use glam::{DVec2, Vec2};

use super::{
    Layout, Space, Tile, lifecycle::glass_in_cell, partition, retirement, swap::Rect,
};
use crate::tile_planner::model::{count, framing};

const MAX_ROW_MEMBERS: usize = 4;
const KEEP_ASPECT: f64 = 2.5;
const KEEP_WEIGHT: f64 = 1_000.0;

#[derive(Debug)]
pub(super) struct ForecastRank {
    first: usize,
    last: usize,
}

impl ForecastRank {
    pub(super) fn new(
        members: impl Iterator<Item = usize>,
        guest: usize,
        forecast: &[f32],
    ) -> Self {
        members.filter(|&id| id != guest).fold(
            Self { first: 0, last: 0 },
            |mut rank, id| {
                rank.first += usize::from(forecast[id] > forecast[guest]);
                rank.last += usize::from(forecast[id] >= forecast[guest]);
                rank
            },
        )
    }

    pub(super) fn distance(&self, rank: usize) -> usize {
        rank.abs_diff(rank.clamp(self.first, self.last))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]

pub(crate) struct Column {
    pub rows: Vec<Vec<usize>>,
    pub upward: bool,
    pub reversed: Vec<bool>,
}

impl Column {
    pub fn members(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter().flatten().copied()
    }

    pub(super) fn remove(&mut self, guest: usize) {
        for row in &mut self.rows {
            row.retain(|&id| id != guest);
        }
        (self.rows, self.reversed) = std::mem::take(&mut self.rows)
            .into_iter()
            .zip(std::mem::take(&mut self.reversed))
            .filter(|(row, _)| !row.is_empty())
            .unzip();
    }

    fn insert_neighbor(&mut self, guest: usize, at: usize, nested: bool) -> Option<()> {
        if nested {
            let row = &mut self.rows[at.saturating_sub(1)];
            if row.len() >= MAX_ROW_MEMBERS {
                return None;
            }
            if at == 0 {
                row.insert(0, guest);
            } else {
                row.push(guest);
            }
        } else {
            self.rows.insert(at, vec![guest]);
            self.reversed.insert(at, false);
        }
        Some(())
    }
}

pub(super) fn insert_guest(
    columns: &[Column],
    host: usize,
    guest: usize,
    axis: usize,
    high: bool,
) -> Option<Vec<Column>> {
    if columns.is_empty() {
        return Some(Vec::new());
    }
    let mut result = columns.to_vec();
    if axis == 1
        && let Some(index) = columns.iter().position(|column| {
            column.rows.len() == 1
                && column.rows[0].len() > 1
                && !column.reversed[0]
                && column.rows[0].contains(&host)
        })
    {
        let column = &columns[index];
        let replacement = column.rows[0].iter().map(|&id| {
            let rows = if id == host {
                if high == column.upward {
                    vec![vec![host], vec![guest]]
                } else {
                    vec![vec![guest], vec![host]]
                }
            } else {
                vec![vec![id]]
            };
            Column {
                reversed: vec![false; rows.len()],
                rows,
                upward: column.upward,
            }
        });
        result.splice(index..=index, replacement);
        return Some(result);
    }
    for column in &mut result {
        for row in 0..column.rows.len() {
            let Some(position) = column.rows[row].iter().position(|&id| id == host)
            else {
                continue;
            };
            if axis == 0 && column.rows[row].len() < MAX_ROW_MEMBERS {
                let after = high != column.reversed[row];
                column.rows[row].insert(position + usize::from(after), guest);
            } else if axis == 1 && column.rows[row].len() == 1 {
                let after = high == column.upward;
                let at = row + usize::from(after);
                column.rows.insert(at, vec![guest]);
                column.reversed.insert(at, false);
            } else {
                return None;
            }
            return Some(result);
        }
    }
    None
}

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

pub(super) fn cells(
    field: Rect,
    columns: &[Column],
    areas: &[f64],
) -> Vec<Option<Tile>> {
    rectangles(field, columns, areas)
        .into_iter()
        .map(|cell| cell.map(Rect::tile))
        .collect()
}

fn rectangles(field: Rect, columns: &[Column], areas: &[f64]) -> Vec<Option<Rect>> {
    let mut result = vec![None; areas.len()];
    let height = field.high.y - field.low.y;
    let mut x = field.low.x;
    for (index, column) in columns.iter().enumerate() {
        let total = column.members().map(|i| areas[i]).sum::<f64>();
        if total <= f64::EPSILON {
            continue;
        }
        let right = if index + 1 == columns.len() {
            field.high.x
        } else {
            x + total / height
        };
        let width = right - x;
        let mut y = if column.upward {
            field.low.y
        } else {
            field.high.y
        };
        for (row_index, row) in column.rows.iter().enumerate() {
            let row_area = row.iter().map(|&i| areas[i]).sum::<f64>();
            if row_area <= f64::EPSILON {
                continue;
            }
            let last = row_index + 1 == column.rows.len();
            let edge = if last {
                if column.upward {
                    field.high.y
                } else {
                    field.low.y
                }
            } else if column.upward {
                y + row_area / width
            } else {
                y - row_area / width
            };
            let low = y.min(edge);
            let high = y.max(edge);
            let mut left = x;
            for position in 0..row.len() {
                let member = if column.reversed[row_index] {
                    row[row.len() - position - 1]
                } else {
                    row[position]
                };
                let next = if position + 1 == row.len() {
                    right
                } else {
                    left + areas[member] / (high - low)
                };
                result[member] = Some(Rect {
                    low: DVec2::new(left, low),
                    high: DVec2::new(next, high),
                });
                left = next;
            }
            y = edge;
        }
        x = right;
    }
    result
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

pub(super) fn fit(from: &Layout, live: &[Vec<f32>], gap: f32) -> Option<Layout> {
    if !crate::tile_planner::budget::available() {
        return None;
    }
    if from.columns.is_empty() {
        return None;
    }
    let field = retirement::gutter_bounds(from)?;
    let glass = retirement::rectangle_bounds(&from.tiles)?;
    let field_px = Rect::from_tile(field);
    let area = |tile: Tile| {
        (Rect::from_tile(tile).high - Rect::from_tile(tile).low).element_product()
    };
    let mut result = from.clone();
    result.retain_live_columns();
    let window = partition::Window::new(from, live, gap)?;
    let mut areas = window.areas(area(field))?;
    let padding = Vec2::splat(gap) / framing::VIEWPORT;
    for _ in 0..64 {
        if !crate::tile_planner::budget::available() {
            return None;
        }
        result.gutters = cells(field_px, &result.columns, &areas);
        result.tiles = result
            .gutters
            .iter()
            .map(|cell| cell.map(|cell| glass_in_cell(cell, field, glass, padding)))
            .collect();
        let total = result.tiles.iter().flatten().map(|&tile| area(tile)).sum();
        let desired = window.areas(total)?;
        let mut changed = false;
        for (i, (cell, tile)) in result.gutters.iter().zip(&result.tiles).enumerate() {
            if let Some((cell, tile)) = cell.zip(*tile) {
                let next = desired[i] + area(cell) - area(tile);
                changed |= next.to_bits() != areas[i].to_bits();
                areas[i] = next;
            }
        }
        if !changed {
            break;
        }
    }
    if !window.admits(&result, None) {
        return None;
    }
    fit_shapes(from, result, live, gap, None, true)
}

fn shape_cost(layout: &Layout) -> f32 {
    layout
        .tiles
        .iter()
        .flatten()
        .map(|tile| {
            let sides = tile.pixels();
            (sides.max_element() / (3.5 * sides.min_element()) - 1.0)
                .max(0.0)
                .powi(2)
                + (16.0 / sides.min_element() - 1.0).max(0.0).powi(2)
        })
        .sum()
}

fn fit_shapes(
    from: &Layout,
    best: Layout,
    live: &[Vec<f32>],
    gap: f32,
    movable: Option<&[usize]>,
    require_bands: bool,
) -> Option<Layout> {
    optimise_areas(
        from,
        best,
        live,
        gap,
        FitScope {
            members: movable,
            require_bands,
        },
        |layout| {
            if layout
                .tiles
                .iter()
                .flatten()
                .all(|tile| tile.is_settled_shape())
            {
                (0.0, 0.0)
            } else {
                (shape_cost(layout), 0.0)
            }
        },
    )
}

#[derive(Clone, Copy)]
struct FitScope<'a> {
    members: Option<&'a [usize]>,
    require_bands: bool,
}

fn optimise_areas(
    from: &Layout,
    mut best: Layout,
    live: &[Vec<f32>],
    gap: f32,
    scope: FitScope<'_>,
    evaluate: impl Fn(&Layout) -> (f32, f32),
) -> Option<Layout> {
    let field = retirement::gutter_bounds(&best)?;
    let glass = retirement::rectangle_bounds(&best.tiles)?;
    let padding = Vec2::splat(gap) / framing::VIEWPORT;
    let active: Vec<_> = scope.members.map_or_else(
        || {
            best.tiles
                .iter()
                .enumerate()
                .filter_map(|(i, tile)| tile.map(|_| i))
                .collect()
        },
        <[usize]>::to_vec,
    );
    let area = |tile: Tile| {
        (Rect::from_tile(tile).high - Rect::from_tile(tile).low).element_product()
    };
    let total = area(field);
    let window = if scope.require_bands {
        Some(partition::Window::new(from, live, gap)?)
    } else {
        None
    };
    let mut step = total * 0.01;
    let mut remaining = 4_096;
    while remaining > 0 && step > total * 1e-6 {
        if evaluate(&best) <= (0.0, 0.0) {
            return Some(best);
        }
        let areas: Vec<_> = best
            .gutters
            .iter()
            .map(|cell| cell.map_or(0.0, area))
            .collect();
        let mut improved = None;
        let mut cost = evaluate(&best);
        for (&a, &b) in active
            .iter()
            .flat_map(|a| active.iter().map(move |b| (a, b)))
        {
            if !crate::tile_planner::budget::available() {
                return None;
            }
            if a == b || areas[b] <= step || remaining == 0 {
                continue;
            }
            remaining -= 1;
            let mut candidate = best.clone();
            let mut trial = areas.clone();
            trial[a] += step;
            trial[b] -= step;
            candidate.gutters =
                cells(Rect::from_tile(field), &candidate.columns, &trial);
            candidate.tiles = candidate
                .gutters
                .iter()
                .map(|cell| cell.map(|cell| glass_in_cell(cell, field, glass, padding)))
                .collect();
            let next = evaluate(&candidate);
            if next < cost
                && window
                    .as_ref()
                    .is_none_or(|window| window.admits(&candidate, scope.members))
            {
                cost = next;
                improved = Some(candidate);
            }
        }
        if let Some(candidate) = improved {
            best = candidate;
        } else {
            step *= 0.5;
        }
    }
    best.tiles
        .iter()
        .flatten()
        .all(|tile| tile.is_settled_shape())
        .then_some(best)
}

pub(super) fn destination(
    from: &Layout,
    weights: &[f32],
    order: &[usize],
    gap: f32,
) -> Option<Layout> {
    let field = retirement::gutter_bounds(from)?;
    let size = Rect::from_tile(field).high - Rect::from_tile(field).low;
    let visible = Rect::from_tile(retirement::rectangle_bounds(&from.tiles)?);
    let total = (visible.high - visible.low).element_product();
    let shares: Vec<_> = partition::fair_areas(from, &[weights.to_vec()], total, gap)?
        .into_iter()
        .map(|area| area / total)
        .collect();
    let mut seed = from.clone();
    seed.columns = cut(order, &shares, size, &from.columns)?;
    fit(&seed, &[weights.to_vec()], gap)
}

pub(super) fn initial(
    space: Space,
    weights: &[f32],
    active: &[usize],
) -> Option<Layout> {
    let mut order = active.to_vec();
    order.sort_by(|&a, &b| weights[b].total_cmp(&weights[a]).then(a.cmp(&b)));
    let mut seed = Layout {
        tiles: vec![None; weights.len()],
        gutters: vec![None; weights.len()],
        columns: Vec::new(),
    };
    for &i in active {
        seed.tiles[i] = Some(space.field(framing::MARGIN));
        seed.gutters[i] = Some(space.field(super::super::GUTTER_MARGIN));
    }
    destination(&seed, weights, &order, space.gap)
}

type BirthProposal = (Vec<Column>, usize, f32, usize);

fn birth_proposals(
    from: &Layout,
    guest: usize,
    forecast: &[f32],
    field: Tile,
) -> Option<Vec<BirthProposal>> {
    let desired = ForecastRank::new(
        from.columns.iter().flat_map(Column::members),
        guest,
        forecast,
    );
    let mut proposals = Vec::new();
    let mut rank: usize = 0;
    for boundary in 0..=from.columns.len() {
        if desired.distance(rank) <= 1 {
            let edge = if let Some(column) = from.columns.get(boundary) {
                from.gutters[column.members().next()?]?.low.x
            } else {
                field.high.x
            };
            let mut columns = from.columns.clone();
            let upward = from
                .columns
                .get(boundary)
                .is_some_and(|column| !column.upward);
            columns.insert(
                boundary,
                Column {
                    rows: vec![vec![guest]],
                    upward,
                    reversed: vec![false],
                },
            );
            proposals.push((columns, 0, edge, desired.distance(rank)));
        }
        let Some(column) = from.columns.get(boundary) else {
            break;
        };
        proposals.extend(row_proposals(from, guest, &desired, boundary, rank, field)?);
        rank += column.members().count();
    }
    Some(proposals)
}

fn row_proposals(
    from: &Layout,
    guest: usize,
    desired: &ForecastRank,
    boundary: usize,
    rank: usize,
    field: Tile,
) -> Option<Vec<BirthProposal>> {
    let column = &from.columns[boundary];
    let mut proposals = Vec::new();
    let mut row_rank = rank;
    for row_boundary in 0..=column.rows.len() {
        if desired.distance(row_rank) <= 1 {
            let edge = if let Some(row) = column.rows.get(row_boundary) {
                let cell = from.gutters[row[0]]?;
                if column.upward {
                    cell.low.y
                } else {
                    cell.high.y
                }
            } else if column.upward {
                field.high.y
            } else {
                field.low.y
            };
            let mut columns = from.columns.clone();
            columns[boundary].rows.insert(row_boundary, vec![guest]);
            columns[boundary].reversed.insert(row_boundary, false);
            proposals.push((columns, 1, edge, desired.distance(row_rank)));
        }
        let Some(row) = column.rows.get(row_boundary) else {
            break;
        };
        for at in (0..=row.len()).filter(|_| row.len() < MAX_ROW_MEMBERS) {
            let error = desired.distance(row_rank + at);
            if error > 1 {
                continue;
            }
            let reversed = column.reversed[row_boundary];
            let edge = if let Some(&id) = row.get(at) {
                let cell = from.gutters[id]?;
                if reversed { cell.high.x } else { cell.low.x }
            } else {
                let cell = from.gutters[*row.last()?]?;
                if reversed { cell.low.x } else { cell.high.x }
            };
            let mut columns = from.columns.clone();
            columns[boundary].rows[row_boundary].insert(at, guest);
            proposals.push((columns, 0, edge, error));
        }
        row_rank += row.len();
    }
    Some(proposals)
}

pub(super) fn birth(
    from: &Layout,
    guest: usize,
    weights: &[f32],
    forecast: &[f32],
    gap: f32,
    ticks: usize,
) -> Option<(Layout, Layout)> {
    let field = retirement::gutter_bounds(from)?;
    let proposals = birth_proposals(from, guest, forecast, field)?;
    let mut best = None;
    let mut score = (usize::MAX, f32::INFINITY);
    for (columns, axis, edge, error) in proposals {
        if !crate::tile_planner::budget::available() {
            break;
        }
        if error > score.0 {
            continue;
        }
        let mut seed = from.clone();
        seed.columns = columns;
        let centre = field.low.midpoint(field.high);
        seed.tiles[guest] = Some(Tile {
            low: centre,
            high: centre,
        });
        seed.gutters[guest] = seed.tiles[guest];
        let Some(end) = fit(&seed, &[weights.to_vec()], gap) else {
            continue;
        };
        for end in birth_targets(end, guest, gap) {
            let collapse = |mut tile: Tile| {
                tile.low[axis] = edge;
                tile.high[axis] = edge;
                tile
            };
            let mut start = from.clone();
            start.columns.clone_from(&end.columns);
            let column = end
                .columns
                .iter()
                .find(|column| column.members().any(|id| id == guest))?;
            let members: Vec<_> = if axis == 1 {
                column.members().filter(|&id| id != guest).collect()
            } else {
                column
                    .rows
                    .iter()
                    .find(|row| row.contains(&guest))?
                    .iter()
                    .copied()
                    .filter(|&id| id != guest)
                    .collect()
            };
            let bounds = |rectangles: &[Option<Tile>]| {
                let cells: Vec<_> = if members.is_empty() {
                    rectangles.iter().flatten().copied().collect()
                } else {
                    members.iter().filter_map(|&id| rectangles[id]).collect()
                };
                cells
                    .into_iter()
                    .reduce(|a, b| Tile {
                        low: a.low.min(b.low),
                        high: a.high.max(b.high),
                    })
                    .map(collapse)
            };
            start.tiles[guest] = bounds(&from.tiles);
            start.gutters[guest] = bounds(&from.gutters);
            let travel = super::swap::edge_travel(&start, &end);
            if (error, travel) >= score {
                continue;
            }
            if travel
                > super::swap::MAX_EDGE_STEP_PX
                    * (1.0 - super::timing::birth_ramp(ticks))
                    * count(ticks)
                || !super::compatible(&start.tiles, &end.tiles)
                || !super::compatible(&start.gutters, &end.gutters)
            {
                continue;
            }
            let certified = (1..=ticks).all(|tick| {
                if !crate::tile_planner::budget::available() {
                    return false;
                }
                let frame =
                    start.blend_edges(&end, super::timing::birth_ease(tick, ticks));
                retirement::fills_field(&frame, field)
                    && retirement::contained(&frame)
                    && frame
                        .tiles
                        .iter()
                        .enumerate()
                        .filter(|&(id, _)| id != guest)
                        .filter_map(|(_, tile)| tile.as_ref())
                        .all(|tile| tile.is_settled_shape())
            });
            if certified {
                score = (error, travel);
                best = Some((start, end));
                break;
            }
        }
    }
    best
}

fn birth_targets(fitted: Layout, guest: usize, gap: f32) -> Vec<Layout> {
    let Some(field) = retirement::gutter_bounds(&fitted) else {
        return Vec::new();
    };
    let Some(glass) = retirement::rectangle_bounds(&fitted.tiles) else {
        return Vec::new();
    };
    let area = |cell: Tile| {
        (Rect::from_tile(cell).high - Rect::from_tile(cell).low).element_product()
    };
    let areas: Vec<_> = fitted
        .gutters
        .iter()
        .map(|cell| cell.map_or(0.0, area))
        .collect();
    let others = areas.iter().sum::<f64>() - areas[guest];
    let mut targets = Vec::new();
    for step in 1..=20 {
        let released = areas[guest] * f64::from(step) / 20.0;
        let trial: Vec<_> = areas
            .iter()
            .enumerate()
            .map(|(id, &value)| {
                if id == guest {
                    value - released
                } else {
                    value * (1.0 + released / others)
                }
            })
            .collect();
        let mut target = fitted.clone();
        target.gutters = cells(Rect::from_tile(field), &target.columns, &trial);
        target.tiles = target
            .gutters
            .iter()
            .map(|cell| {
                cell.map(|cell| {
                    glass_in_cell(
                        cell,
                        field,
                        glass,
                        Vec2::splat(gap) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        if target
            .tiles
            .iter()
            .zip(&fitted.tiles)
            .all(|(tile, original)| {
                original.is_none() || tile.is_some_and(Tile::is_settled_shape)
            })
        {
            targets.push(target);
        }
    }
    targets.insert(0, fitted);
    targets
}

pub(super) fn snake_layout(from: &Layout) -> Layout {
    let mut snake = from.clone();
    for (index, column) in snake.columns.iter_mut().enumerate() {
        let upward = index % 2 == 1;
        if column.upward != upward {
            column.rows.reverse();
            column.reversed.reverse();
            column.upward = upward;
        }
    }
    snake
}

fn row_preparations(
    from: &Layout,
    index: usize,
    weights: &[f32],
    gap: f32,
) -> Vec<super::swap::Swap> {
    let column = &from.columns[index];
    let mut candidates = Vec::new();
    if column.rows.len() > 1 {
        for (row, members) in column.rows.iter().enumerate() {
            let [a, b] = *members.as_slice() else {
                continue;
            };
            let Some((first, second)) = from.gutters[a].zip(from.gutters[b]) else {
                continue;
            };
            let share = first.area() / (first.area() + second.area());
            if let Some(motion) = rotate_pair(from, index, row, share, gap) {
                candidates.push(motion);
            }
        }
    }
    for row in 0..column.rows.len().saturating_sub(1) {
        if let Some(motion) = combine_rows(from, index, row, weights, gap) {
            candidates.push(motion);
        }
    }
    candidates
}
pub(super) fn birth_preparations(
    from: &Layout,
    weights: &[f32],
    gap: f32,
    require_bands: bool,
) -> Vec<super::swap::Swap> {
    let Some(field) = retirement::gutter_bounds(from) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    if let Some(regroup) = super::swap::Swap::regroup(from, snake_layout(from)) {
        candidates.push(regroup);
    }
    for (index, column) in from.columns.iter().enumerate() {
        if !crate::tile_planner::budget::available() {
            break;
        }
        candidates.extend(split_preparations(from, index, weights, gap, require_bands));
        if let Some(motion) = rotate_row(from, index, weights, gap) {
            candidates.push(motion);
        }
        candidates.extend(row_preparations(from, index, weights, gap));
        let [row] = column.rows.as_slice() else {
            continue;
        };
        if column.reversed[0] || row.len() < 2 {
            continue;
        }
        let full_height = row.iter().all(|&id| {
            from.gutters[id].is_some_and(|cell| {
                (cell.low.y - field.low.y).abs() < 1e-6
                    && (cell.high.y - field.high.y).abs() < 1e-6
            })
        });
        if !full_height {
            continue;
        }
        for split in 1..row.len() {
            let mut grouped = from.clone();
            grouped.columns.splice(
                index..=index,
                [
                    Column {
                        rows: vec![row[..split].to_vec()],
                        upward: column.upward,
                        reversed: vec![false],
                    },
                    Column {
                        rows: vec![row[split..].to_vec()],
                        upward: !column.upward,
                        reversed: vec![false],
                    },
                ],
            );
            if let Some(regroup) = super::swap::Swap::regroup(from, grouped.clone()) {
                candidates.push(regroup);
            }
            for candidate in [index, index + 1] {
                if let Some(motion) = rotate_row(&grouped, candidate, weights, gap) {
                    candidates.push(motion);
                }
            }
        }
    }
    for index in 0..from.columns.len().saturating_sub(1) {
        let left: Vec<_> = from.columns[index].members().collect();
        let right: Vec<_> = from.columns[index + 1].members().collect();
        let ([a], [b]) = (left.as_slice(), right.as_slice()) else {
            continue;
        };
        let Some((first, second)) = from.gutters[*a].zip(from.gutters[*b]) else {
            continue;
        };
        if (first.low.y - field.low.y).abs() > 1e-6
            || (first.high.y - field.high.y).abs() > 1e-6
            || (second.low.y - field.low.y).abs() > 1e-6
            || (second.high.y - field.high.y).abs() > 1e-6
            || (first.high.x - second.low.x).abs() > 1e-6
        {
            continue;
        }
        for upward in [false, true] {
            let mut grouped = from.clone();
            grouped.columns.splice(
                index..=index + 1,
                [Column {
                    rows: vec![vec![*a, *b]],
                    upward,
                    reversed: vec![false],
                }],
            );
            if let Some(motion) = rotate_row(&grouped, index, weights, gap) {
                candidates.push(motion);
            }
        }
    }
    candidates.extend(merge_preparations(from, weights, gap, require_bands));
    candidates
}

fn split_preparations(
    from: &Layout,
    index: usize,
    weights: &[f32],
    gap: f32,
    require_bands: bool,
) -> Vec<super::swap::Swap> {
    let column = &from.columns[index];
    let mut candidates = Vec::new();
    if column.members().count() <= 1 {
        return candidates;
    }
    for before in [true, false] {
        let guest = if before {
            column.members().next()
        } else {
            column.members().last()
        };
        let Some(guest) = guest else { continue };
        let mut target = from.clone();
        target.columns[index].remove(guest);
        target.columns.insert(
            index + usize::from(!before),
            Column {
                rows: vec![vec![guest]],
                upward: !column.upward,
                reversed: vec![false],
            },
        );
        if let Some(motion) = transfer_target(
            from,
            target,
            &column.members().collect::<Vec<_>>(),
            guest,
            weights,
            gap,
            require_bands,
        ) {
            candidates.push(motion);
        }
    }
    candidates
}

fn combine_rows(
    from: &Layout,
    index: usize,
    row: usize,
    weights: &[f32],
    gap: f32,
) -> Option<super::swap::Swap> {
    let column = &from.columns[index];
    let ([a], [b]) = (column.rows[row].as_slice(), column.rows[row + 1].as_slice())
    else {
        return None;
    };
    let (first, second) = from.gutters[*a].zip(from.gutters[*b])?;
    let union = Tile {
        low: first.low.min(second.low),
        high: first.high.max(second.high),
    };
    let share = weights[*a].max(1.0) / (weights[*a].max(1.0) + weights[*b].max(1.0));
    let cut = union.low.x + (union.high.x - union.low.x) * share;
    let field = retirement::gutter_bounds(from)?;
    let glass = retirement::rectangle_bounds(&from.tiles)?;
    let mut target = from.clone();
    target.columns[index]
        .rows
        .splice(row..=row + 1, [vec![*a, *b]]);
    target.columns[index]
        .reversed
        .splice(row..=row + 1, [false]);
    for (id, cell) in [
        (
            *a,
            Tile {
                low: union.low,
                high: Vec2::new(cut, union.high.y),
            },
        ),
        (
            *b,
            Tile {
                low: Vec2::new(cut, union.low.y),
                high: union.high,
            },
        ),
    ] {
        target.gutters[id] = Some(cell);
        target.tiles[id] = Some(glass_in_cell(
            cell,
            field,
            glass,
            Vec2::splat(gap) / framing::VIEWPORT,
        ));
    }
    super::swap::Swap::plan(from, &target, gap)
}

fn rotate_row(
    from: &Layout,
    index: usize,
    weights: &[f32],
    gap: f32,
) -> Option<super::swap::Swap> {
    let column = &from.columns[index];
    let [row] = column.rows.as_slice() else {
        return None;
    };
    let [a, b] = *row.as_slice() else {
        return None;
    };
    let share = weights[a].max(1.0) / (weights[a].max(1.0) + weights[b].max(1.0));
    rotate_pair(from, index, 0, share, gap)
        .or_else(|| rotate_pair(from, index, 0, 0.5, gap))
}

fn rotate_pair(
    from: &Layout,
    index: usize,
    row: usize,
    share: f32,
    gap: f32,
) -> Option<super::swap::Swap> {
    let column = &from.columns[index];
    let [a, b] = *column.rows[row].as_slice() else {
        return None;
    };
    let (first, second) = from.gutters[a].zip(from.gutters[b])?;
    let union = Tile {
        low: first.low.min(second.low),
        high: first.high.max(second.high),
    };
    let cut = if column.upward {
        union.low.y + (union.high.y - union.low.y) * share
    } else {
        union.high.y - (union.high.y - union.low.y) * share
    };
    let lower = Tile {
        low: union.low,
        high: Vec2::new(union.high.x, cut),
    };
    let upper = Tile {
        low: Vec2::new(union.low.x, cut),
        high: union.high,
    };
    let field = retirement::gutter_bounds(from)?;
    let glass = retirement::rectangle_bounds(&from.tiles)?;
    let mut target = from.clone();
    target.columns[index]
        .rows
        .splice(row..=row, [vec![a], vec![b]]);
    target.columns[index]
        .reversed
        .splice(row..=row, [false, false]);
    let cells = if column.upward {
        [(a, lower), (b, upper)]
    } else {
        [(a, upper), (b, lower)]
    };
    for (id, cell) in cells {
        target.gutters[id] = Some(cell);
        target.tiles[id] = Some(glass_in_cell(
            cell,
            field,
            glass,
            Vec2::splat(gap) / framing::VIEWPORT,
        ));
    }
    super::swap::Swap::plan(from, &target, gap)
}
fn merge_preparations(
    from: &Layout,
    weights: &[f32],
    gap: f32,
    require_bands: bool,
) -> Vec<super::swap::Swap> {
    let mut candidates = Vec::new();
    for (source, column, destination) in
        from.columns
            .iter()
            .enumerate()
            .flat_map(|(source, column)| {
                [
                    source.checked_sub(1),
                    (source + 1 < from.columns.len()).then_some(source + 1),
                ]
                .into_iter()
                .flatten()
                .map(move |destination| (source, column, destination))
            })
    {
        let guest = if source < destination {
            column.members().last()
        } else {
            column.members().next()
        };
        let Some(guest) = guest else {
            continue;
        };
        for nested in [false, true] {
            let mut target = from.clone();
            let affected: Vec<_> = from.columns[source]
                .members()
                .chain(from.columns[destination].members())
                .collect();
            let at = if source < destination {
                0
            } else {
                target.columns[destination].rows.len()
            };
            if target.columns[destination]
                .insert_neighbor(guest, at, nested)
                .is_none()
            {
                continue;
            }
            target.columns[source].remove(guest);
            if target.columns[source].rows.is_empty() {
                target.columns.remove(source);
            }
            if let Some(motion) = transfer_target(
                from,
                target,
                &affected,
                guest,
                weights,
                gap,
                require_bands,
            ) {
                candidates.push(motion);
            }
        }
    }

    candidates
}

fn transfer_target(
    from: &Layout,
    mut target: Layout,
    affected: &[usize],
    guest: usize,
    weights: &[f32],
    gap: f32,
    require_bands: bool,
) -> Option<super::swap::Swap> {
    let field = retirement::gutter_bounds(from)?;
    let glass = retirement::rectangle_bounds(&from.tiles)?;
    let raw_area = |cell: Tile| {
        (Rect::from_tile(cell).high - Rect::from_tile(cell).low).element_product()
    };
    let mut areas: Vec<_> = from
        .gutters
        .iter()
        .map(|cell| cell.map_or(0.0, raw_area))
        .collect();
    let total = affected.iter().map(|&id| areas[id]).sum::<f64>();
    let files = affected
        .iter()
        .map(|&id| f64::from(weights[id].max(1.0)))
        .sum::<f64>();
    for &id in affected {
        areas[id] = total * f64::from(weights[id].max(1.0)) / files;
    }
    target.gutters = cells(Rect::from_tile(field), &target.columns, &areas);
    target.tiles = target
        .gutters
        .iter()
        .map(|cell| {
            cell.map(|cell| {
                glass_in_cell(cell, field, glass, Vec2::splat(gap) / framing::VIEWPORT)
            })
        })
        .collect();
    let history = [weights.to_vec()];
    let mut target =
        fit_shapes(from, target, &history, gap, Some(affected), require_bands)?;
    for id in 0..target.tiles.len() {
        if !affected.contains(&id) {
            target.tiles[id] = from.tiles[id];
            target.gutters[id] = from.gutters[id];
        }
    }
    if require_bands
        && !partition::admits_members(from, &target, &history, Some(affected), gap)
    {
        return None;
    }
    super::swap::Swap::transfer(from, &target, guest, gap)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_birth_certificate_stops_when_its_budget_expires() {
        let from = initial(Space::new(4.0, 1.0), &[1.0, 0.0], &[0]).unwrap();
        let birth = crate::tile_planner::budget::run(|| {
            super::birth(&from, 1, &[1.0, 1.0], &[1.0, 1.0], 4.0, 10_000_000)
        });
        assert!(birth.is_none());
    }

    #[test]
    fn an_expired_budget_skips_column_candidates() {
        assert!(
            crate::tile_planner::budget::expired(|| super::cut(
                &[0, 1],
                &[0.5, 0.5],
                glam::DVec2::splat(100.0),
                &[]
            ))
            .is_none()
        );
    }
    use super::*;

    #[test]
    fn an_existing_full_height_seam_can_prepare_a_transfer() {
        let weights = [100.0, 100.0, 10.0, 10.0];
        let from = initial(Space::new(4.0, 1.0), &weights, &[0, 1, 2, 3]).unwrap();
        let regroup = birth_preparations(&from, &weights, 4.0, false)
            .into_iter()
            .find(|motion| {
                motion.duration() == 0
                    && motion.sample(0).columns.len() > from.columns.len()
            })
            .expect("existing full-height seam is available to the route search");
        let after = regroup.sample(0);
        assert_eq!(after.tiles, from.tiles);
        assert_eq!(after.gutters, from.gutters);
    }

    #[test]
    #[ignore = "compares intermediate transfer admission on the deletion witness"]
    fn diagnose_intermediate_deletion_bands() {
        let field = Space::new(4.0, 1.0).field(framing::MARGIN);
        let columns = vec![
            Column {
                rows: vec![vec![1]],
                upward: false,
                reversed: vec![false],
            },
            Column {
                rows: vec![vec![0, 3], vec![2]],
                upward: false,
                reversed: vec![false, false],
            },
        ];
        let total = (Rect::from_tile(field).high - Rect::from_tile(field).low)
            .element_product();
        let areas = [17.0, 20.0, 20.0, 3.0].map(|share| total * share / 60.0);
        let gutters = cells(Rect::from_tile(field), &columns, &areas);
        let tiles = gutters
            .iter()
            .map(|cell| {
                cell.map(|cell| {
                    glass_in_cell(
                        cell,
                        field,
                        field,
                        Vec2::splat(4.0) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        let from = Layout {
            tiles,
            gutters,
            columns,
        };
        let weights = [300.0, 30.0, 30.0, 30.0];
        let target = destination(&from, &weights, &[0, 1, 2, 3], 4.0);
        assert!(target.is_some());
    }

    #[test]
    fn a_full_height_row_can_split_one_host_vertically() {
        let original = vec![Column {
            rows: vec![vec![0, 1]],
            upward: false,
            reversed: vec![false],
        }];
        let columns = insert_guest(&original, 0, 2, 1, true).unwrap();
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::splat(100.0),
        };
        let before = cells(field, &original, &[5_000.0, 5_000.0, 0.0]);
        let after = cells(field, &columns, &[2_500.0, 5_000.0, 2_500.0]);
        assert_eq!(before[1], after[1]);
        assert_eq!(after[0].unwrap().high.y, after[2].unwrap().low.y);
        assert_eq!(
            columns.iter().flat_map(Column::members).collect::<Vec<_>>(),
            [2, 0, 1]
        );
    }

    #[test]
    fn snake_traversal_preserves_existing_cells() {
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(600.0, 400.0),
        };
        let columns = vec![
            Column {
                rows: vec![vec![0], vec![1]],
                upward: false,
                reversed: vec![false; 2],
            },
            Column {
                rows: vec![vec![2], vec![3]],
                upward: false,
                reversed: vec![false; 2],
            },
        ];
        let areas = [60_000.0; 4];
        let gutters = cells(field, &columns, &areas);
        let from = Layout {
            columns,
            tiles: gutters.clone(),
            gutters,
        };
        let snake = snake_layout(&from);
        assert_eq!(cells(field, &snake.columns, &areas), from.gutters);
        assert!(!snake.columns[0].upward);
        assert!(snake.columns[1].upward);
        let regroup = super::super::swap::Swap::regroup(&from, snake).unwrap();
        assert_eq!(regroup.duration(), 0);
        assert_eq!(regroup.sample(0).tiles, from.tiles);
        assert_eq!(regroup.trails(0), Vec::new());
    }

    #[test]
    fn equal_forecasts_allow_the_whole_tie_interval() {
        let rank = ForecastRank::new(0..4, 3, &[9.0, 7.0, 7.0, 7.0]);
        assert!((1..=3).all(|position| rank.distance(position) == 0));
        assert_eq!(rank.distance(0), 1);
        assert_eq!(rank.distance(4), 1);
        assert_eq!(rank.distance(5), 2);
    }

    #[test]
    fn neighbouring_full_height_singletons_rotate_as_one_row() {
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(600.0, 300.0),
        }
        .tile();
        let columns: Vec<_> = (0..3)
            .map(|id| Column {
                rows: vec![vec![id]],
                upward: id % 2 == 1,
                reversed: vec![false],
            })
            .collect();
        let gutters = cells(
            Rect::from_tile(field),
            &columns,
            &[45_000.0, 45_000.0, 90_000.0],
        );
        let tiles = gutters
            .iter()
            .map(|cell| {
                cell.map(|cell| {
                    glass_in_cell(
                        cell,
                        field,
                        field,
                        Vec2::splat(4.0) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        let from = Layout {
            tiles,
            gutters,
            columns,
        };
        let motions = birth_preparations(&from, &[1.0, 1.0, 2.0], 4.0, true);
        let motion = motions
            .iter()
            .find(|motion| {
                let end = motion.sample(motion.duration());
                end.columns.len() == 2 && end.columns[0].rows == vec![vec![0], vec![1]]
            })
            .expect("adjacent full-height tiles admit a pair rotation");
        assert_eq!(motion.sample(0).tiles, from.tiles);
        assert_eq!(motion.sample(motion.duration()).tiles[2], from.tiles[2]);
    }

    #[test]
    fn adjacent_singleton_rows_rotate_without_moving_the_other_row() {
        let field = Rect {
            low: glam::DVec2::ZERO,
            high: glam::DVec2::new(300.0, 400.0),
        };
        for upward in [false, true] {
            let columns = vec![Column {
                rows: vec![vec![0], vec![1], vec![2]],
                upward,
                reversed: vec![false; 3],
            }];
            let gutters = cells(field, &columns, &[30_000.0, 30_000.0, 60_000.0]);
            let tiles = gutters
                .iter()
                .map(|cell| {
                    cell.map(|cell| {
                        glass_in_cell(
                            cell,
                            field.tile(),
                            field.tile(),
                            Vec2::splat(4.0) / framing::VIEWPORT,
                        )
                    })
                })
                .collect();
            let from = Layout {
                tiles,
                gutters,
                columns,
            };
            let motion = combine_rows(&from, 0, 0, &[1.0, 1.0, 2.0], 4.0).unwrap();
            assert_eq!(motion.sample(0).tiles, from.tiles);
            for tick in 0..=motion.duration() {
                assert_eq!(motion.sample(tick).tiles[2], from.tiles[2]);
            }
            let end = motion.sample(motion.duration());
            assert_eq!(end.columns[0].rows, vec![vec![0, 1], vec![2]]);
            assert!(
                end.tiles
                    .iter()
                    .flatten()
                    .all(|tile| tile.is_settled_shape())
            );
        }
    }

    #[test]
    fn removing_retired_rows_preserves_survivor_direction() {
        let tile = Space::new(4.0, 1.0).field(framing::MARGIN);
        let mut layout = Layout {
            tiles: vec![None, None, Some(tile)],
            gutters: vec![None, None, Some(tile)],
            columns: vec![Column {
                rows: vec![vec![0, 1], vec![2]],
                upward: true,
                reversed: vec![true, false],
            }],
        };
        layout.retain_live_columns();
        assert_eq!(
            layout.columns,
            vec![Column {
                rows: vec![vec![2]],
                upward: true,
                reversed: vec![false]
            }]
        );
        layout.tiles[2] = None;
        layout.retain_live_columns();
        assert_eq!(layout.columns, Vec::new());
    }

    #[test]
    fn a_new_row_starts_at_its_existing_column_width() {
        let field = Rect {
            low: glam::DVec2::ZERO,
            high: glam::DVec2::new(800.0, 400.0),
        };
        let columns = vec![
            Column {
                rows: vec![vec![0, 1, 2]],
                upward: false,
                reversed: vec![false],
            },
            Column {
                rows: vec![vec![3]],
                upward: true,
                reversed: vec![false],
            },
            Column {
                rows: vec![vec![4], vec![5]],
                upward: false,
                reversed: vec![false, false],
            },
        ];
        let weights = [2.0, 3.0, 2.0, 3.0, 2.0, 1.0, 6.0];
        let areas: Vec<_> = weights
            .iter()
            .enumerate()
            .map(|(id, &weight)| {
                if id == 6 {
                    0.0
                } else {
                    f64::from(weight) * 320_000.0 / 13.0
                }
            })
            .collect();
        let gutters = cells(field, &columns, &areas);
        let tiles = gutters
            .iter()
            .map(|cell| {
                cell.map(|cell| {
                    glass_in_cell(
                        cell,
                        field.tile(),
                        field.tile(),
                        Vec2::splat(4.0) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        let from = Layout {
            tiles,
            gutters,
            columns,
        };
        let (start, end) = birth(&from, 6, &weights, &weights, 4.0, 90).unwrap();
        assert!(super::super::compatible(&start.gutters, &end.gutters));
        for tick in 0..=90 {
            let frame =
                start.blend_edges(&end, super::super::timing::birth_ease(tick, 90));
            assert!(retirement::fills_field(&frame, field.tile()));
            assert!(retirement::contained(&frame));
        }
    }

    #[test]
    fn a_fifth_equal_repository_enters_beside_a_full_row() {
        let space = Space::new(4.0, 1.0);
        let field = Rect::from_tile(space.field(super::super::super::GUTTER_MARGIN));
        let total = (field.high - field.low).element_product();
        let columns = vec![Column {
            rows: vec![vec![0, 1, 2, 3]],
            upward: false,
            reversed: vec![false],
        }];
        let gutters = cells(
            field,
            &columns,
            &[total / 4.0, total / 4.0, total / 4.0, total / 4.0, 0.0],
        );
        let tiles = gutters
            .iter()
            .map(|cell| {
                cell.map(|cell| {
                    glass_in_cell(
                        cell,
                        field.tile(),
                        space.field(framing::MARGIN),
                        Vec2::splat(space.gap) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        let from = Layout {
            tiles,
            gutters,
            columns,
        };
        let (_, end) = birth(&from, 4, &[3.0; 5], &[3.0; 5], 4.0, 90).unwrap();
        assert_eq!(end.columns[0].rows, vec![vec![0, 1, 2, 3]]);
        assert_eq!(end.columns[1].rows, vec![vec![4]]);
        assert!(partition::admits_window(&end, &end, &[vec![3.0; 5]], 4.0));
    }

    #[test]
    fn columns_cover_a_sorted_field_without_reserving_peak_counts() {
        let weights = [100.0, 60.0, 40.0, 25.0, 15.0, 10.0];
        let layout =
            initial(Space::new(4.0, 1.0), &weights, &[0, 1, 2, 3, 4, 5]).unwrap();
        assert_eq!(
            layout
                .columns
                .iter()
                .flat_map(Column::members)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5]
        );
        assert!(
            layout
                .tiles
                .iter()
                .flatten()
                .all(|tile| tile.is_settled_shape())
        );
        assert!(retirement::fills_field(
            &layout,
            Space::new(4.0, 1.0).field(super::super::super::GUTTER_MARGIN)
        ));
        assert!(retirement::contained(&layout));
        assert!(partition::admits_window(
            &layout,
            &layout,
            &[weights.to_vec()],
            4.0
        ));
    }

    #[test]
    fn a_small_count_change_retains_legal_columns() {
        let weights = [100.0, 60.0, 40.0, 25.0, 15.0, 10.0];
        let from =
            initial(Space::new(4.0, 1.0), &weights, &[0, 1, 2, 3, 4, 5]).unwrap();
        let next = [101.0, 60.0, 40.0, 25.0, 15.0, 10.0];
        let to = destination(&from, &next, &[0, 1, 2, 3, 4, 5], 4.0).unwrap();
        assert_eq!(from.columns, to.columns);
    }
}
