use super::super::{HALF, NODE, PITCH};
use glam::Vec2;
use num_traits::ToPrimitive;

// Open paired slots either side of the directory. Each ring adds columns
// along the depth axis, then a row above and below. The prefix never changes.
#[derive(Clone, Copy, Debug)]
pub(in crate::layout::planner::tree) struct Lanes {
    pub(super) columns: usize,
    pub(super) turn: bool,
}

impl Lanes {
    pub(super) fn axes(self, local: Vec2) -> Vec2 {
        if self.turn { local.perp() } else { local }
    }

    fn indices(self, slot: usize) -> (usize, usize) {
        let cols = self.columns;
        let inside = |r: usize| 2 * cols * r * (2 * r).saturating_sub(1);
        let root = (slot / (4 * cols)).isqrt();
        let ring = root + usize::from(slot >= inside(root + 1));
        (ring, (slot - inside(ring)) / 2)
    }

    fn offset_x(x: usize) -> f32 {
        NODE + HALF + 0.02 + x.to_f32().expect("column") * PITCH
    }

    pub(in crate::layout::planner::tree) fn refit_offset(
        self,
        index: usize,
        side: usize,
    ) -> Vec2 {
        let pair = index / 2;
        let dx = Self::offset_x(pair / (2 * side + 1));
        let row = (pair % (2 * side + 1)).to_f32().expect("row")
            - side.to_f32().expect("side");
        self.axes(Vec2::new(
            if index.is_multiple_of(2) { dx } else { -dx },
            row * PITCH,
        ))
    }

    pub(in crate::layout::planner::tree) fn offset(self, slot: usize) -> Vec2 {
        let (ring, pair) = self.indices(slot);
        let cols = self.columns;
        let start = cols * (2 * ring).saturating_sub(1);
        let (x, y) = if ring == 0 {
            (pair, 0.0)
        } else if pair < start {
            let row = pair / cols;
            let d = row.div_ceil(2).to_f32().expect("row");
            (
                ring * cols + pair % cols,
                if row.is_multiple_of(2) { d } else { -d },
            )
        } else {
            let d = ring.to_f32().expect("ring");
            (
                (pair - start) / 2,
                if (pair - start).is_multiple_of(2) {
                    d
                } else {
                    -d
                },
            )
        };
        let dx = Self::offset_x(x);
        self.axes(Vec2::new(
            if slot.is_multiple_of(2) { dx } else { -dx },
            y * PITCH,
        ))
    }

    pub(in crate::layout::planner::tree) fn extent(self, count: usize) -> Vec2 {
        if count == 0 {
            return Vec2::splat(NODE);
        }
        let (ring, pair) = self.indices(count - 1);
        let x = ring * self.columns + pair.min(self.columns - 1);
        let top = pair >= self.columns * (2 * ring).saturating_sub(1);
        let y = ring.saturating_sub(usize::from(!top));
        Vec2::new(Self::offset_x(x), y.to_f32().expect("row") * PITCH) + HALF
    }

    // At any other depth, separation d >= x + hypot(x,y) implies
    // d² + h² >= 2(dx + |h|y) for every possible lateral offset h.
    // On the same line the bisector needs twice the half-height. A straight
    // edge can move at most slope * x toward the square before it clears it.
    pub(super) fn gaps(self, count: usize, slope: f32) -> Vec2 {
        let size = self.extent(count);
        let margin = PITCH * 0.1;
        Vec2::new(
            size.x + size.length(),
            (2.0 * size.y).max(size.y + margin + slope * (size.x + margin)),
        ) * 1.01
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_ring_preserves_the_prefix_and_its_bounds() {
        for columns in [1, 2] {
            let grid = Lanes {
                columns,
                turn: false,
            };
            let mut occupied = std::collections::HashSet::new();
            let mut reach = Vec2::ZERO;
            for i in 0..2_000 {
                let point = grid.offset(i);
                assert!(occupied.insert((point.x.to_bits(), point.y.to_bits())));
                reach = reach.max(point.abs() + HALF);
                assert_eq!(grid.extent(i + 1), reach);
            }
        }
    }
}
