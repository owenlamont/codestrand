use super::{Dir, Grid};
use glam::Vec2;
use num_traits::ToPrimitive;

#[derive(Clone, Debug)]
pub(in crate::layout::planner) struct Bands {
    levels: Vec<Vec<usize>>,
    parents: Vec<usize>,
    turn: bool,
}

// All edges between two depths run between the same two parallel lines. The
// order on each line rules out crossings. A slope below sqrt(3) keeps an edge
// at least one radius from the next site when successive sites are two radii apart.
const SLOPE: f32 = 1.5;

impl Bands {
    pub(super) fn new(children: &[Vec<usize>], aspect: f32) -> Self {
        let mut levels: Vec<Vec<_>> = Vec::new();
        let mut parents = vec![0; children.len()];
        let mut stack = vec![(0, 0)];
        while let Some((i, depth)) = stack.pop() {
            if levels.len() == depth {
                levels.push(Vec::new());
            }
            levels[depth].push(i);
            for &child in children[i].iter().rev() {
                stack.push((child, depth + 1));
                parents[child] = i;
            }
        }
        let breadth = levels.iter().map(Vec::len).max().unwrap_or(0);
        let turn = (breadth > levels.len()) == (aspect > 1.0);
        Self {
            levels,
            parents,
            turn,
        }
    }

    fn axes(&self, v: Vec2) -> Vec2 {
        if self.turn { v.perp() } else { v }
    }

    fn position_level(
        &self,
        level: &[usize],
        lateral: &mut [f32],
        radius: impl Fn(usize) -> f32,
    ) -> (f32, f32) {
        let mut y = 0.0_f32;
        let mut first = None;
        let mut last = 0.0;
        let mut widest = 0.0_f32;
        let mut previous = 0.0_f32;
        for &i in level {
            let r = radius(i);
            if r > 0.0 {
                if previous > 0.0 {
                    y += 2.0 * previous.max(r);
                }
                first.get_or_insert(y);
                last = y;
                previous = r;
                widest = widest.max(r);
            }
            lateral[i] = y;
            y += 0.001;
        }
        let middle = last.midpoint(first.unwrap_or(0.0));
        let mut run = 0.0_f32;
        for &i in level {
            lateral[i] -= middle;
            if i != 0 && radius(i) > 0.0 {
                run = run.max((lateral[i] - lateral[self.parents[i]]).abs() / SLOPE);
            }
        }
        (widest, run)
    }

    pub(super) fn pack(
        &self,
        reserved: &[Vec<f32>],
        report: impl Fn(usize, usize),
    ) -> Vec<Vec<Vec2>> {
        let samples = reserved[0].len();
        let mut positions = vec![vec![Vec2::ZERO; samples]; reserved.len()];
        let mut lateral = vec![0.0; reserved.len()];
        let grid = Grid::default();
        for tick in 0..samples {
            report(tick, samples);
            let radius = |i: usize| {
                reserved[i][tick]
                    .to_usize()
                    .and_then(|n| n.checked_sub(1))
                    .map_or(0.0, |files| grid.reach(files) * 1.01)
            };
            let mut x = 0.0;
            let mut last = 0.0_f32;
            for (depth, level) in self.levels.iter().enumerate() {
                let (widest, run) = self.position_level(level, &mut lateral, radius);
                let gap = (2.0 * widest.max(last)).max(run);
                if depth > 0 {
                    x += gap.max(0.001);
                }
                for &i in level {
                    positions[i][tick] = self.axes(Vec2::new(x, lateral[i]));
                }
                last = widest;
            }
        }
        positions
    }

    pub(in crate::layout::planner) fn fit(&self, dirs: &[Dir]) -> f32 {
        let mut scale = 1.0_f32;
        let mut last: Option<(f32, f32)> = None;
        for level in &self.levels {
            let mut previous: Option<(f32, f32)> = None;
            let mut widest = 0.0_f32;
            let mut x = 0.0;
            for &i in level {
                let dir = &dirs[i];
                if !dir.live {
                    continue;
                }
                let r = dir.grid.reach(dir.slots.len().max(dir.shifting));
                widest = widest.max(r);
                let point = if self.turn {
                    -dir.position.perp()
                } else {
                    dir.position
                };
                x = point.x;
                if let Some((y, reach)) = previous {
                    scale = scale.min((point.y - y) / (2.01 * reach.max(r)));
                }
                previous = Some((point.y, r));
            }
            if previous.is_none() {
                break;
            }
            if let Some((left, reach)) = last {
                scale = scale.min((x - left) / (2.01 * reach.max(widest)));
            }
            last = Some((x, widest));
        }
        scale.clamp(0.0, 1.0)
    }
}
