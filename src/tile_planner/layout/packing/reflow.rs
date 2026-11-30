use super::{Space, Tile, timing};

#[path = "reflow/birth.rs"]
mod birth;
#[path = "reflow/columns.rs"]
mod columns;
#[path = "reflow/entitlement.rs"]
mod entitlement;
#[path = "reflow/fallback.rs"]
pub(crate) mod fallback;
#[path = "reflow/lifecycle.rs"]
pub(crate) mod lifecycle;
#[path = "reflow/opening.rs"]
pub(super) mod opening;
#[path = "reflow/partition.rs"]
mod partition;
#[path = "reflow/retirement.rs"]
mod retirement;
#[path = "reflow/swap.rs"]
mod swap;
#[path = "reflow/transfer.rs"]
mod transfer;

const MOVING_GUTTER_PX: f32 = 4.0;

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub tiles: Vec<Option<Tile>>,
    pub gutters: Vec<Option<Tile>>,
    pub(crate) columns: Vec<columns::Column>,
}

impl Layout {
    fn within_search_limit(&self) -> bool {
        self.tiles
            .iter()
            .flatten()
            .take(super::MAX_REBALANCE_TILES + 1)
            .count()
            <= super::MAX_REBALANCE_TILES
    }

    fn retain_live_columns(&mut self) {
        for column in &mut self.columns {
            let rows = std::mem::take(&mut column.rows);
            let reversed = std::mem::take(&mut column.reversed);
            for (mut row, direction) in rows.into_iter().zip(reversed) {
                row.retain(|&id| self.tiles[id].is_some());
                if !row.is_empty() {
                    column.rows.push(row);
                    column.reversed.push(direction);
                }
            }
        }
        self.columns.retain(|column| !column.rows.is_empty());
    }

    fn swapped(&self, a: usize, b: usize) -> Self {
        let mut to = self.clone();
        to.tiles.swap(a, b);
        to.gutters.swap(a, b);
        for column in &mut to.columns {
            for member in column.rows.iter_mut().flatten() {
                if *member == a {
                    *member = b;
                } else if *member == b {
                    *member = a;
                }
            }
        }
        to
    }

    fn heap_bytes(repositories: u128) -> u128 {
        repositories
            * (2 * std::mem::size_of::<Option<Tile>>()
                + 2 * std::mem::size_of::<columns::Column>()
                + 2 * std::mem::size_of::<Vec<usize>>()
                + 2 * std::mem::size_of::<usize>()) as u128
    }

    fn blend_edges(&self, to: &Self, progress: f32) -> Self {
        let mut layout = self.clone();
        let blend = |rects: &mut [Option<Tile>], target: &[Option<Tile>]| {
            for (rect, goal) in rects.iter_mut().zip(target) {
                if let (Some(rect), Some(goal)) = (rect, goal) {
                    rect.low += (goal.low - rect.low) * progress;
                    rect.high += (goal.high - rect.high) * progress;
                }
            }
        };
        blend(&mut layout.tiles, &to.tiles);
        blend(&mut layout.gutters, &to.gutters);
        layout
    }
}

pub(crate) fn connected(from: &Layout, to: &Layout, allow_corners: bool) -> bool {
    let cells: Vec<_> = from
        .gutters
        .iter()
        .zip(&to.gutters)
        .filter_map(|(&a, &b)| a.zip(b))
        .collect();
    if cells.is_empty() {
        return false;
    }
    let mut reached = vec![false; cells.len()];
    reached[0] = true;
    let mut pending = vec![0];
    let shares_edge = |a: Tile, b: Tile, axis: usize| {
        let cross = 1 - axis;
        let overlap = a.high[cross].min(b.high[cross]) - a.low[cross].max(b.low[cross]);
        (a.high[axis] - b.low[axis]).abs() <= f32::EPSILON
            && (overlap > 0.0 || (allow_corners && overlap >= 0.0))
    };
    while let Some(i) = pending.pop() {
        let (a, end_a) = cells[i];
        for (j, &(b, end_b)) in cells.iter().enumerate() {
            if !reached[j]
                && (0..2).any(|axis| {
                    (shares_edge(a, b, axis) && shares_edge(end_a, end_b, axis))
                        || (shares_edge(b, a, axis) && shares_edge(end_b, end_a, axis))
                })
            {
                reached[j] = true;
                pending.push(j);
            }
        }
    }
    reached.into_iter().all(|seen| seen)
}

fn totals(tiles: &[Option<Tile>], weights: &[f32]) -> (f32, f32) {
    tiles
        .iter()
        .zip(weights)
        .fold((0.0, 0.0), |sum, (&tile, &weight)| {
            tile.map_or(sum, |tile| (sum.0 + tile.area(), sum.1 + weight))
        })
}

fn compatible(from: &[Option<Tile>], to: &[Option<Tile>]) -> bool {
    let pairs: Vec<_> = from
        .iter()
        .zip(to)
        .filter_map(|(&a, &b)| a.zip(b))
        .collect();
    for (i, &(a, end_a)) in pairs.iter().enumerate() {
        for &(b, end_b) in &pairs[..i] {
            // A shared separating direction stays separated throughout the ease.
            let before = a.high.cmple(b.low);
            let after = end_a.high.cmple(end_b.low);
            let reverse_before = b.high.cmple(a.low);
            let reverse_after = end_b.high.cmple(end_a.low);
            if !((before & after) | (reverse_before & reverse_after)).any() {
                return false;
            }
        }
    }
    true
}
