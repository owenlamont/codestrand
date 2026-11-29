use super::{Space, Tile, timing};

mod birth;
pub(super) mod lifecycle;
pub(super) mod opening;
mod retirement;
mod swap;

const MOVING_GUTTER_PX: f32 = 4.0;

#[derive(Clone, Debug)]
pub(super) struct Layout {
    pub tiles: Vec<Option<Tile>>,
    pub gutters: Vec<Option<Tile>>,
}

impl Layout {
    fn blend_edges(&self, to: &Self, progress: f32) -> Self {
        let mut layout = self.clone();
        let blend = |rects: &mut [Option<Tile>], target: &[Option<Tile>]| {
            for (rect, goal) in rects.iter_mut().zip(target) {
                if let (Some(rect), Some(goal)) = (rect, goal) {
                    *rect = blend_tile(*rect, *goal, progress);
                }
            }
        };
        blend(&mut layout.tiles, &to.tiles);
        blend(&mut layout.gutters, &to.gutters);
        layout
    }
}

fn blend_tile(from: Tile, to: Tile, progress: f32) -> Tile {
    Tile {
        low: from.low + (to.low - from.low) * progress,
        high: from.high + (to.high - from.high) * progress,
    }
}

fn connected(from: &Layout, to: &Layout, allow_corners: bool) -> bool {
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
