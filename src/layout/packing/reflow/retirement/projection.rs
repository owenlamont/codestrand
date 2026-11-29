use super::{Layout, Tile};
use crate::{
    layout::packing::{BOUND, MIN_TILE_SIDE_PX},
    model::framing,
};

const MAX_PASSES: usize = 256;
const CLEARANCE_PX: f64 = 0.01;
const RESIDUAL_PX: f64 = 0.000_01;

// Coordinates shared by several seams move together, preserving their order
// and the existing tiling. A shape limit becomes a linear constraint on the cuts.
pub(in super::super) fn project(
    layout: &Layout,
    departing: Option<usize>,
    field: Tile,
) -> Option<Layout> {
    let axes: [Vec<f32>; 2] = std::array::from_fn(|axis| {
        let mut edges: Vec<_> = layout
            .gutters
            .iter()
            .flatten()
            .flat_map(|cell| [cell.low[axis], cell.high[axis]])
            .collect();
        edges.sort_unstable_by(f32::total_cmp);
        edges.dedup_by(|a, b| a.to_bits() == b.to_bits());
        edges
    });
    let scale = framing::VIEWPORT * 0.5;
    let mut limits = Vec::new();
    let offsets = [0, axes[0].len()];
    let edge = |axis: usize, value: f32, coefficient: f64| {
        let i = axes[axis]
            .binary_search_by(|value_at| value_at.total_cmp(&value))
            .expect("every tile edge is indexed");
        let position = (field.low[axis] < value && value < field.high[axis])
            .then_some(offsets[axis] + i);
        (position, coefficient)
    };

    let mut limit = |bound: f64, terms: &[(Option<usize>, f64)]| {
        limits.push(Limit {
            bound,
            terms: terms.iter().filter_map(|&(i, c)| Some((i?, c))).collect(),
            correction: 0.0,
        });
    };
    for (axis, edges) in axes.iter().enumerate() {
        for coords in edges.windows(2) {
            let [low, high] = [coords[0], coords[1]];
            let span = f64::from(high - low) * f64::from(scale[axis]);
            limit(
                span - CLEARANCE_PX.min(span),
                &[edge(axis, low, 1.0), edge(axis, high, -1.0)],
            );
        }
    }
    let aspect = f64::from(BOUND) - 0.000_1;
    for (repo, (&tile, &cell)) in layout.tiles.iter().zip(&layout.gutters).enumerate() {
        let (Some(tile), Some(cell)) = (tile, cell) else {
            continue;
        };
        if Some(repo) == departing {
            continue;
        }
        let size = tile.pixels();
        for axis in 0..2 {
            let cross = 1 - axis;
            let width = f64::from(size[axis]);
            limit(
                width - f64::from(MIN_TILE_SIDE_PX) - CLEARANCE_PX,
                &[
                    edge(axis, cell.low[axis], 1.0),
                    edge(axis, cell.high[axis], -1.0),
                ],
            );
            limit(
                aspect * f64::from(size[cross]) - width,
                &[
                    edge(axis, cell.low[axis], -1.0),
                    edge(axis, cell.high[axis], 1.0),
                    edge(cross, cell.low[cross], aspect),
                    edge(cross, cell.high[cross], -aspect),
                ],
            );
        }
    }

    let mut delta = vec![0.0; axes.iter().map(Vec::len).sum()];
    // Revisit every constraint in a bounded number of passes. Keeping the
    // previous corrections drives the cuts toward the nearest feasible layout.
    if !(0..MAX_PASSES).any(|_| {
        limits
            .iter_mut()
            .map(|limit| limit.project(&mut delta))
            .fold(0.0_f64, f64::max)
            <= RESIDUAL_PX
    }) {
        return None;
    }
    let movement = |axis: usize, value: f32| {
        edge(axis, value, 1.0).0.map_or(0.0, |i| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "subpixel layout coordinates"
            )]
            let movement = (delta[i] / f64::from(scale[axis])) as f32;
            movement
        })
    };
    Some(move_edges(layout, movement))
}

fn move_edges(layout: &Layout, movement: impl Fn(usize, f32) -> f32) -> Layout {
    let mut target = layout.clone();
    for (&before, (cell, tile)) in layout
        .gutters
        .iter()
        .zip(target.gutters.iter_mut().zip(&mut target.tiles))
    {
        if let (Some(before), Some(cell), Some(tile)) = (before, cell, tile) {
            for axis in 0..2 {
                let low = movement(axis, before.low[axis]);
                let high = movement(axis, before.high[axis]);
                cell.low[axis] += low;
                cell.high[axis] += high;
                tile.low[axis] += low;
                tile.high[axis] += high;
            }
        }
    }
    target
}

struct Limit {
    bound: f64,
    terms: Vec<(usize, f64)>,
    correction: f64,
}

impl Limit {
    fn project(&mut self, delta: &mut [f64]) -> f64 {
        let residual: f64 =
            self.terms.iter().map(|&(i, c)| delta[i] * c).sum::<f64>() - self.bound;
        let norm: f64 = self.terms.iter().map(|&(_, c)| c * c).sum();
        if norm == 0.0 {
            return residual;
        }
        let change = (residual / norm).max(-self.correction);
        self.correction += change;
        for &(i, coefficient) in &self.terms {
            delta[i] -= change * coefficient;
        }
        residual
    }
}
