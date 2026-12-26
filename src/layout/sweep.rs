use glam::DVec2;

#[derive(Clone, Copy)]
pub(crate) struct Edge {
    pub(crate) ids: [usize; 2],
    pub(crate) from: [DVec2; 2],
    pub(crate) to: [DVec2; 2],
}

impl Edge {
    pub(crate) fn bounds(self) -> (DVec2, DVec2) {
        let [a, b] = self.from;
        let [c, d] = self.to;
        (a.min(b).min(c).min(d), a.max(b).max(c).max(d))
    }

    fn vector(self, origin: usize) -> [DVec2; 2] {
        let vector = |points: [DVec2; 2]| points[1 - origin] - points[origin];
        [vector(self.from), vector(self.to)]
    }

    fn toward(self, other: Self, point: usize) -> [DVec2; 2] {
        [
            other.from[point] - self.from[0],
            other.to[point] - self.to[0],
        ]
    }

    fn half(self, first: bool) -> Self {
        let middle = std::array::from_fn(|i| self.from[i].midpoint(self.to[i]));
        if first {
            Self { to: middle, ..self }
        } else {
            Self {
                from: middle,
                ..self
            }
        }
    }

    pub(crate) fn separated(self, other: Self, depth: u8) -> bool {
        let (low, high) = self.bounds();
        let (other_low, other_high) = other.bounds();
        if high.cmplt(other_low).any() || other_high.cmplt(low).any() {
            return true;
        }

        let shared = self.ids.iter().enumerate().find_map(|(index, id)| {
            other
                .ids
                .iter()
                .position(|other_id| id == other_id)
                .map(|other_index| (index, other_index))
        });
        let certified = if let Some((index, other_index)) = shared {
            let first = self.vector(index);
            let second = other.vector(other_index);
            let cross = quadratic(first, second, DVec2::perp_dot);
            let dot = quadratic(first, second, DVec2::dot);
            positive(&cross) || negative(&cross) || negative(&dot)
        } else {
            self.one_side(other) || other.one_side(self)
        };
        certified
            || (depth > 0
                && self.half(true).separated(other.half(true), depth - 1)
                && self.half(false).separated(other.half(false), depth - 1))
    }

    fn one_side(self, other: Self) -> bool {
        let axis = self.vector(0);
        let first = quadratic(axis, self.toward(other, 0), DVec2::perp_dot);
        let second = quadratic(axis, self.toward(other, 1), DVec2::perp_dot);
        (positive(&first) && positive(&second))
            || (negative(&first) && negative(&second))
    }

    pub(crate) fn nondegenerate(self) -> bool {
        let [start, end] = self.vector(0);
        start.length_squared() > 0.0
            && end.length_squared() > 0.0
            && (start.perp_dot(end) != 0.0 || start.dot(end) >= 0.0)
    }
}

pub(super) fn quadratic(
    [a, b]: [DVec2; 2],
    [c, d]: [DVec2; 2],
    product: impl Fn(DVec2, DVec2) -> f64,
) -> [f64; 3] {
    // Bernstein coefficients bound the whole quadratic on the closed interval.
    [
        product(a, c),
        product(a, d).midpoint(product(b, c)),
        product(b, d),
    ]
}

fn positive(coefficients: &[f64; 3]) -> bool {
    coefficients.iter().all(|&value| value > 0.0)
}

fn negative(coefficients: &[f64; 3]) -> bool {
    coefficients.iter().all(|&value| value < 0.0)
}
