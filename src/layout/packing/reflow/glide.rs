use bevy::math::{DVec2, Vec2};

use super::{Layout, Tile, retirement::rectangle_bounds};
use crate::model::framing;

const LIMIT: usize = 480;
const CANDIDATES: usize = 4_096;

pub(super) struct Budget {
    roomy: usize,
    compact: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            roomy: CANDIDATES / 4,
            compact: CANDIDATES,
        }
    }
}
pub(super) const MAX_EDGE_STEP_PX: f32 = 8.0;

pub(super) fn edge_travel(from: &Layout, to: &Layout) -> f32 {
    let pixels = framing::VIEWPORT * 0.5;
    from.tiles
        .iter()
        .zip(&to.tiles)
        .chain(from.gutters.iter().zip(&to.gutters))
        .filter_map(|(&a, &b)| a.zip(b))
        .map(|(a, b)| {
            ((a.low - b.low).abs() * pixels).max((a.high - b.high).abs() * pixels)
        })
        .fold(Vec2::ZERO, Vec2::max)
        .max_element()
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Rect {
    pub(super) low: DVec2,
    pub(super) high: DVec2,
}

impl Rect {
    pub(super) fn from_tile(tile: Tile) -> Self {
        let scale = framing::VIEWPORT.as_dvec2() * 0.5;
        Self {
            low: tile.low.as_dvec2() * scale,
            high: tile.high.as_dvec2() * scale,
        }
    }

    pub(super) fn tile(self) -> Tile {
        let scale = framing::VIEWPORT.as_dvec2() * 0.5;
        Tile {
            low: (self.low / scale).as_vec2(),
            high: (self.high / scale).as_vec2(),
        }
    }

    fn compact(self, side: f64) -> Self {
        let centre = (self.low + self.high) * 0.5;
        let half = (self.high - self.low).min(DVec2::splat(side)) * 0.5;
        Self {
            low: centre - half,
            high: centre + half,
        }
    }

    fn contains(self, other: Self) -> bool {
        other.low.cmpge(self.low).all() && other.high.cmple(self.high).all()
    }

    fn duration(self, other: Self) -> usize {
        let duration = ((self.low - other.low)
            .abs()
            .max((self.high - other.high).abs())
            .max_element()
            / 7.0)
            .ceil()
            .clamp(1.0, tick_value(LIMIT + 1));
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "ceil and clamp bound the integer duration to 1..=481"
        )]
        let duration = duration as u16;
        usize::from(duration)
    }
}

fn tick_value(tick: usize) -> f64 {
    f64::from(u16::try_from(tick).expect("bounded glide tick"))
}

#[derive(Clone, Debug)]
struct Path {
    points: Vec<Rect>,
    spans: Vec<usize>,
}

impl Path {
    fn duration(&self) -> usize {
        self.spans.iter().sum()
    }

    fn sample(&self, tick: f64) -> Rect {
        self.sample_with(tick, |index| self.points[index])
    }

    fn sample_with(&self, mut tick: f64, point: impl Fn(usize) -> Rect) -> Rect {
        for (index, &span) in self.spans.iter().enumerate() {
            let span = tick_value(span);
            if tick < span {
                let phase = tick / span;
                let mirrored = phase.min(1.0 - phase);
                let ramp = mirrored.min(0.125);
                let integral = (mirrored - ramp + 4.0 * ramp * ramp) / 0.875;
                let fraction = if phase <= 0.5 {
                    integral
                } else {
                    1.0 - integral
                };
                return Rect {
                    low: point(index).low.lerp(point(index + 1).low, fraction),
                    high: point(index).high.lerp(point(index + 1).high, fraction),
                };
            }
            tick -= span;
        }
        point(self.points.len() - 1)
    }

    fn clear_interval(&self, other: &Self, low: f64, high: f64, depth: usize) -> bool {
        let a = [self.sample(low), self.sample(high)];
        let b = [other.sample(low), other.sample(high)];
        if (0..2).any(|axis| {
            a[0].high[axis].max(a[1].high[axis]) + 0.001
                <= b[0].low[axis].min(b[1].low[axis])
                || b[0].high[axis].max(b[1].high[axis]) + 0.001
                    <= a[0].low[axis].min(a[1].low[axis])
        }) {
            return true;
        }
        let middle = low.midpoint(high);
        let a = self.sample(middle);
        let b = other.sample(middle);
        if depth == 14 || (a.low.cmplt(b.high) & b.low.cmplt(a.high)).all() {
            return false;
        }
        self.clear_interval(other, low, middle, depth + 1)
            && self.clear_interval(other, middle, high, depth + 1)
    }

    fn clear(&self, other: &Self) -> bool {
        let mut cuts = vec![0, self.duration().max(other.duration())];
        for path in [self, other] {
            let mut tick = 0;
            for &span in &path.spans {
                tick += span;
                cuts.push(tick);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        cuts.windows(2)
            .all(|p| self.clear_interval(other, tick_value(p[0]), tick_value(p[1]), 0))
    }
}

fn waypoints(start: Rect, end: Rect, field: Rect) -> Vec<Vec<Rect>> {
    let mut choices = vec![vec![start, end]];
    for fraction in [0.25, 0.5, 0.75] {
        for axis in 0..2 {
            for offset in [-64.0, 64.0, -128.0, 128.0] {
                let mut middle = Rect {
                    low: start.low.lerp(end.low, fraction),
                    high: start.high.lerp(end.high, fraction),
                };
                middle.low[axis] += offset;
                middle.high[axis] += offset;
                if field.contains(middle) {
                    choices.push(vec![start, middle, end]);
                }
            }
        }
    }
    choices
}

fn find_path(
    start: Rect,
    end: Rect,
    field: Rect,
    budget: usize,
    reservations: &[Path],
    index: usize,
    remaining: &mut usize,
) -> Option<Path> {
    let choices = waypoints(start, end, field);
    for wait in (0..budget).step_by(8) {
        for points in &choices {
            let mut spans = vec![wait];
            spans.extend(points.windows(2).map(|pair| pair[0].duration(pair[1])));
            if spans.iter().sum::<usize>() > budget {
                continue;
            }
            *remaining = remaining.checked_sub(1)?;
            let mut route = vec![start];
            route.extend(points);
            let route = Path {
                points: route,
                spans,
            };
            if reservations
                .iter()
                .enumerate()
                .all(|(other, path)| other == index || route.clear(path))
            {
                return Some(route);
            }
        }
    }
    None
}

#[derive(Debug)]
pub(super) struct Glide {
    paths: Vec<(usize, Path)>,
    from: Layout,
    target: Layout,
    duration: usize,
}

impl Glide {
    pub(super) fn retained_bytes(repositories: u128) -> u128 {
        std::mem::size_of::<Self>() as u128
            + repositories.min(super::super::MAX_REBALANCE_TILES as u128)
                * (std::mem::size_of::<(usize, Path)>()
                    + 8 * std::mem::size_of::<Rect>()
                    + 8 * std::mem::size_of::<usize>()) as u128
    }
    pub(super) fn plan(
        from: &Layout,
        target: &Layout,
        budget: &mut Budget,
    ) -> Option<Self> {
        Self::with_compact_side(from, target, &mut budget.roomy, 32.02).or_else(|| {
            Self::with_compact_side(from, target, &mut budget.compact, 16.02)
        })
    }
    fn with_compact_side(
        from: &Layout,
        target: &Layout,
        remaining: &mut usize,
        side: f64,
    ) -> Option<Self> {
        let field = Rect::from_tile(rectangle_bounds(&from.tiles)?);
        let pairs: Vec<_> = from
            .tiles
            .iter()
            .zip(&target.tiles)
            .enumerate()
            .filter_map(|(id, (&a, &b))| {
                a.zip(b)
                    .map(|(a, b)| (id, Rect::from_tile(a), Rect::from_tile(b)))
            })
            .collect();
        if pairs.is_empty()
            || pairs.len() > super::super::MAX_REBALANCE_TILES
            || from
                .tiles
                .iter()
                .zip(&target.tiles)
                .any(|(a, b)| a.is_some() != b.is_some())
        {
            return None;
        }
        let shrink = pairs
            .iter()
            .map(|(id, a, _)| {
                Rect::from_tile(from.gutters[*id].expect("active gutter"))
                    .duration(a.compact(side))
            })
            .max()?;
        let grow = pairs
            .iter()
            .map(|(id, _, b)| {
                b.compact(side).duration(Rect::from_tile(
                    target.gutters[*id].expect("active gutter"),
                ))
            })
            .max()?;
        let budget = LIMIT.checked_sub(shrink + grow)?;
        for reverse in [true, false] {
            let mut order: Vec<_> = (0..pairs.len()).collect();
            order.sort_by_key(|&i| {
                pairs[i].1.compact(side).duration(pairs[i].2.compact(side))
            });
            if reverse {
                order.reverse();
            }
            let mut paths: Vec<_> = pairs
                .iter()
                .map(|(_, a, _)| Path {
                    points: vec![a.compact(side); 2],
                    spans: vec![budget],
                })
                .collect();
            let mut accepted = 0;
            for index in order {
                let start = pairs[index].1.compact(side);
                let end = pairs[index].2.compact(side);
                let Some(route) =
                    find_path(start, end, field, budget, &paths, index, remaining)
                else {
                    break;
                };
                paths[index] = route;
                accepted += 1;
            }
            if accepted != pairs.len() {
                continue;
            }
            let travel = paths.iter().map(Path::duration).max()?;
            for (path, &(_, from, to)) in paths.iter_mut().zip(&pairs) {
                let wait = travel - path.duration();
                path.points.insert(0, from);
                path.spans.insert(0, shrink);
                path.points.extend([to.compact(side), to]);
                path.spans.extend([wait, grow]);
            }
            if paths
                .iter()
                .enumerate()
                .any(|(i, a)| paths[..i].iter().any(|b| !a.clear(b)))
            {
                continue;
            }
            return Some(Self {
                paths: pairs.iter().map(|p| p.0).zip(paths).collect(),
                from: from.clone(),
                target: target.clone(),
                duration: shrink + travel + grow,
            });
        }
        None
    }

    pub(super) fn duration(&self) -> usize {
        self.duration
    }

    pub(super) fn repositories(&self) -> Vec<usize> {
        self.paths.iter().map(|p| p.0).collect()
    }

    pub(super) fn contains(&self, repository: usize) -> bool {
        self.from.tiles[repository].is_some()
    }

    pub(super) fn gaps(&self) -> (f32, usize) {
        let area = self
            .from
            .gutters
            .iter()
            .flatten()
            .map(|r| r.area())
            .sum::<f32>();
        let mut maximum = 0.0_f32;
        let mut uncovered = 0;
        for tick in 0..=self.duration {
            let occupied = self
                .sample(tick)
                .gutters
                .iter()
                .flatten()
                .map(|r| r.area())
                .sum::<f32>();
            let gap = (1.0 - occupied / area).max(0.0);
            maximum = maximum.max(gap);
            uncovered += usize::from(gap > 1e-6);
        }
        (maximum, uncovered)
    }

    pub(super) fn sample(&self, tick: usize) -> Layout {
        if tick == 0 {
            return self.from.clone();
        }
        if tick >= self.duration {
            return self.target.clone();
        }
        let mut frame = self.target.clone();
        for (id, path) in &self.paths {
            let tile = path.sample(tick_value(tick)).tile();
            frame.tiles[*id] = Some(tile);
            frame.gutters[*id] = Some(
                path.sample_with(tick_value(tick), |index| {
                    if index == 0 {
                        Rect::from_tile(self.from.gutters[*id].expect("active gutter"))
                    } else if index + 1 == path.points.len() {
                        Rect::from_tile(
                            self.target.gutters[*id].expect("active gutter"),
                        )
                    } else {
                        path.points[index]
                    }
                })
                .tile(),
            );
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64) -> Rect {
        Rect {
            low: DVec2::new(x, 0.0),
            high: DVec2::new(x + 16.0, 16.0),
        }
    }

    #[test]
    fn rejects_collision_between_clear_endpoints() {
        let a = Path {
            points: vec![rect(0.0), rect(100.0)],
            spans: vec![100],
        };
        let b = Path {
            points: vec![rect(100.0), rect(0.0)],
            spans: vec![100],
        };
        assert!(!a.clear(&b));
        let stationary = Path {
            points: vec![rect(200.0); 2],
            spans: vec![100],
        };
        assert!(a.clear(&stationary));
    }

    #[test]
    fn wide_gutters_shrink_and_regrow_within_the_edge_speed_limit() {
        let cells = [0.0, 200.0].map(|x| Rect {
            low: DVec2::new(x, 0.0),
            high: DVec2::new(x + 200.0, 200.0),
        });
        let from = Layout {
            gutters: cells.iter().map(|cell| Some(cell.tile())).collect(),
            tiles: cells
                .iter()
                .map(|cell| {
                    Some(
                        Rect {
                            low: cell.low + DVec2::splat(10.0),
                            high: cell.high - DVec2::splat(10.0),
                        }
                        .tile(),
                    )
                })
                .collect(),
        };
        let glide = Glide::plan(&from, &from, &mut Budget::default()).unwrap();
        let mut previous = glide.sample(0);
        for tick in 1..=glide.duration() {
            let frame = glide.sample(tick);
            assert!(edge_travel(&previous, &frame) <= MAX_EDGE_STEP_PX + 1e-4);
            for (tile, gutter) in frame.tiles.iter().zip(&frame.gutters) {
                assert!(
                    Rect::from_tile(gutter.unwrap())
                        .contains(Rect::from_tile(tile.unwrap()))
                );
            }
            previous = frame;
        }
        assert_eq!(previous.gutters, from.gutters);
    }

    #[test]
    #[ignore = "requires the saved warm witness"]
    fn warm_route() -> anyhow::Result<()> {
        #[derive(serde::Deserialize)]
        struct Witness {
            name: String,
            points: Vec<[f64; 4]>,
        }
        let path = std::env::var("CODESTRAND_GLIDE_WITNESS")?;
        let mut saved: Vec<Witness> = serde_json::from_slice(&std::fs::read(path)?)?;
        saved.sort_by(|a, b| a.name.cmp(&b.name));
        let layout = |end: bool| {
            let tiles = saved
                .iter()
                .map(|r| {
                    let p = if end {
                        r.points.last().expect("endpoint")
                    } else {
                        &r.points[0]
                    };
                    Some(
                        Rect {
                            low: DVec2::new(p[0], p[1]),
                            high: DVec2::new(p[2], p[3]),
                        }
                        .tile(),
                    )
                })
                .collect::<Vec<_>>();
            Layout {
                gutters: tiles.clone(),
                tiles,
            }
        };
        let from = layout(false);
        let to = layout(true);
        let mut remaining = Budget::default();
        let glide = Glide::plan(&from, &to, &mut remaining).expect("warm route");
        assert!(glide.duration() <= LIMIT);
        assert_eq!(glide.sample(0).tiles, from.tiles);
        assert_eq!(glide.sample(glide.duration()).tiles, to.tiles);
        for tick in 0..=glide.duration() {
            let frame = glide.sample(tick);
            assert!(frame.tiles.iter().flatten().all(|t| t.is_settled_shape()));
        }
        eprintln!("warm geometry route ticks={}", glide.duration());
        let snapshot: serde_json::Value = serde_json::from_slice(&std::fs::read(
            std::env::var("CODESTRAND_GLIDE_SNAPSHOT")?,
        )?)?;
        let labels: Vec<_> = saved.iter().map(|r| r.name.clone()).collect();
        let weights: Vec<_> = labels
            .iter()
            .map(|name| {
                let index = snapshot["labels"]
                    .as_array()
                    .expect("labels")
                    .iter()
                    .position(|label| label.as_str() == Some(name))
                    .expect("repository");
                serde_json::from_value::<f32>(
                    snapshot["live_files"][19513][index].clone(),
                )
                .expect("file count")
            })
            .collect();
        let candidates =
            super::super::partition::candidates(&from, &[weights], &labels, 4.0);
        eprintln!("warm generated endpoints={}", candidates.len());
        remaining = Budget::default();
        let generated = candidates
            .into_iter()
            .find_map(|target| Glide::plan(&from, &target, &mut remaining))
            .expect("generated endpoint and route");
        eprintln!("warm generated route ticks={}", generated.duration());
        Ok(())
    }
}
