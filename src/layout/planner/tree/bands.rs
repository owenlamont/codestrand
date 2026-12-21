use super::{Dir, fan, geometry::Topology};
use glam::{Vec2, Vec2Swizzles};
use num_traits::ToPrimitive;
use std::time::Instant;

mod lanes;
pub(super) use lanes::Lanes;

#[derive(Clone, Debug)]
pub(in crate::layout::planner) struct Bands {
    levels: Vec<Vec<usize>>,
    links: Vec<(usize, usize, usize)>,
    slope: f32,
    pub(super) lanes: Lanes,
}

// The two runs of a cyclic fan face opposite ways. Visit one in reverse
// so neighbours on each side retain their order around the junction.
fn wings(tree: &Topology<'_>, pivot: usize, start: usize, cut: usize) -> Bands {
    let (_, mut children) = fan::branches(tree, pivot);
    children[pivot].rotate_left(start);
    let spread = |group: &[usize]| {
        let mut levels = Vec::new();
        let mut row = group.to_vec();
        while !row.is_empty() {
            let next = row
                .iter()
                .flat_map(|&i| children[i].iter().copied())
                .collect();
            levels.push(row);
            row = next;
        }
        levels
    };
    let (left, right) = children[pivot].split_at(cut);
    let mut levels = spread(left);
    levels.reverse();
    for level in &mut levels {
        level.reverse();
    }
    levels.push(vec![pivot]);
    levels.extend(spread(right));
    let mut depths = vec![0; children.len()];
    for (depth, level) in levels.iter().enumerate() {
        for &i in level {
            depths[i] = depth;
        }
    }
    let links = tree
        .edges()
        .map(|(i, j)| {
            if depths[i] < depths[j] {
                (i, j, depths[i])
            } else {
                (j, i, depths[j])
            }
        })
        .collect();
    Bands {
        levels,
        links,
        slope: 0.9,
        lanes: Lanes {
            columns: 1,
            turn: false,
        },
    }
}

struct Work {
    points: Vec<Vec2>,
    widths: Vec<f32>,
    gaps: Vec<Vec2>,
}

impl Work {
    fn place_level(
        &mut self,
        bands: &Bands,
        level: &[usize],
        count: &impl Fn(usize) -> Option<usize>,
    ) -> f32 {
        let (mut widest, mut previous, mut y) = (0.0_f32, 0.0_f32, 0.0_f32);
        let mut first = None;
        let mut last = 0.0;
        for &i in level {
            let gap = count(i)
                .map_or(Vec2::ZERO, |files| bands.lanes.gaps(files, bands.slope));
            self.gaps[i] = gap;
            if gap.y > 0.0 {
                if previous > 0.0 {
                    y += previous.max(gap.y);
                }
                first.get_or_insert(y);
                last = y;
                previous = gap.y;
                widest = widest.max(gap.x);
            }
            self.points[i].y = y;
            y += 0.001;
        }
        let mid = first.unwrap_or(last).midpoint(last);
        for &i in level {
            self.points[i].y -= mid;
        }
        widest
    }

    fn new(n: usize) -> Self {
        Self {
            points: vec![Vec2::ZERO; n],
            widths: vec![0.0; n],
            gaps: vec![Vec2::ZERO; n],
        }
    }
}

impl Bands {
    pub(super) fn new(
        tree: &Topology<'_>,
        counts: &[usize],
        aspect: f32,
        deadline: Option<Instant>,
    ) -> Self {
        let mut best = wings(tree, 0, 0, 0);
        let n = counts.len();
        let mut work = Work::new(n);
        best.lanes.turn = (best.levels.len()
            > best.levels.iter().map(Vec::len).max().unwrap_or(0))
            != (aspect > 1.0);
        let mut score = f32::INFINITY;
        if n == 1 || deadline.is_some_and(|d| Instant::now() >= d) {
            return best;
        }
        let mut junctions: Vec<_> = (0..n).collect();
        junctions.sort_by_key(|&i| std::cmp::Reverse(tree.neighbours(i).count()));
        let aspect = Vec2::new(aspect, 1.0);
        for pivot in
            std::iter::once(0).chain(junctions.into_iter().filter(|&i| i != 0).take(4))
        {
            let degree = tree.neighbours(pivot).count();
            let cuts = [
                (0, 0),
                (0, degree / 2),
                (degree / 3, degree / 2),
                (degree * 2 / 3, degree / 2),
            ];
            for &(start, cut) in &cuts[..if degree > 1 { 4 } else { 1 }] {
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return best;
                }
                let mut trial = wings(tree, pivot, start, cut);
                let cost = trial.select_grid(&mut work, counts, aspect);
                if cost < score {
                    score = cost;
                    best = trial;
                }
            }
        }
        best
    }

    fn select_grid(&mut self, work: &mut Work, counts: &[usize], aspect: Vec2) -> f32 {
        let mut choice = (self.lanes, self.slope);
        let mut best = f32::INFINITY;
        for (columns, slope) in [(1, 0.9), (2, 0.6), (1, 1.4)] {
            self.lanes.columns = columns;
            self.slope = slope;
            // The unit tree only chooses the embedding. Inactive branches
            // have no files to accommodate when a frame is packed.
            let unit = self.place(work, |_| Some(1));
            let initial = self.place(work, |i| Some(counts[i]));
            for turn in [false, true] {
                let fit =
                    |v: Vec2| ((if turn { v.yx() } else { v }) / aspect).max_element();
                let cost = fit(unit) * fit(initial);
                if cost < best {
                    best = cost;
                    self.lanes.turn = turn;
                    choice = (self.lanes, slope);
                }
            }
        }
        (self.lanes, self.slope) = choice;
        best
    }

    fn place(&self, work: &mut Work, count: impl Fn(usize) -> Option<usize>) -> Vec2 {
        let mut prior = 0.0_f32;
        for (d, level) in self.levels.iter().enumerate() {
            let widest = work.place_level(self, level, &count);
            if d > 0 {
                work.widths[d - 1] = widest.max(prior).max(0.001);
            }
            prior = widest;
        }
        for &(a, b, d) in &self.links {
            if work.gaps[a].x > 0.0 && work.gaps[b].x > 0.0 {
                let delta = (work.points[a].y - work.points[b].y).abs();
                work.widths[d] = work.widths[d].max(delta / self.slope);
            }
        }
        let mut x = 0.0;
        let mut min = Vec2::splat(f32::INFINITY);
        let mut max = -min;
        for (d, level) in self.levels.iter().enumerate() {
            for &i in level {
                work.points[i].x = x;
                if let Some(files) = count(i) {
                    let r = self.lanes.extent(files);
                    min = min.min(work.points[i] - r);
                    max = max.max(work.points[i] + r);
                }
            }
            x += work.widths[d];
        }
        max - min
    }

    pub(super) fn pack(
        &self,
        reserved: &[Vec<f32>],
        report: impl Fn(usize, usize),
    ) -> Vec<Vec<Vec2>> {
        let length = reserved[0].len();
        let mut work = Work::new(reserved.len());
        let mut positions = vec![vec![Vec2::ZERO; length]; reserved.len()];
        for sample in 0..length {
            report(sample, length);
            if sample == 0
                || reserved
                    .iter()
                    .any(|v| v[sample].to_bits() != v[sample - 1].to_bits())
            {
                self.place(&mut work, |i| {
                    reserved[i][sample].to_usize()?.checked_sub(1)
                });
            }
            for (row, &p) in positions.iter_mut().zip(&work.points) {
                row[sample] = self.lanes.axes(p);
            }
        }
        positions
    }

    pub(in crate::layout::planner) fn fit(&self, dirs: &[Dir]) -> f32 {
        let axes = |v: Vec2| if self.lanes.turn { -v.perp() } else { v };
        let slope = self
            .links
            .iter()
            .filter(|&&(i, j, _)| dirs[i].live && dirs[j].live)
            .map(|&(i, j, _)| {
                let d = axes(dirs[j].position - dirs[i].position);
                d.y.abs() / d.x
            })
            .fold(self.slope, f32::max);
        let mut scale = 1.0_f32;
        let mut last: Option<(f32, f32)> = None;
        for level in &self.levels {
            let mut previous: Option<(f32, f32)> = None;
            let mut wide = 0.0_f32;
            let mut x = 0.0;
            for &i in level {
                let dir = &dirs[i];
                if !dir.live {
                    continue;
                }
                let gap = self.lanes.gaps(dir.slots.len().max(dir.shifting), slope);
                wide = wide.max(gap.x);
                let p = axes(dir.position);
                x = p.x;
                if let Some((y, height)) = previous {
                    scale = scale.min((p.y - y) / height.max(gap.y));
                }
                previous = Some((p.y, gap.y));
            }
            if previous.is_none() {
                continue;
            }
            if let Some((left, width)) = last {
                scale = scale.min((x - left) / width.max(wide));
            }
            last = Some((x, wide));
        }
        scale.clamp(0.0, 1.0)
    }
}
