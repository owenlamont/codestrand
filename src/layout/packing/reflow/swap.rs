use super::super::{MIN_TILE_SIDE_PX, TILE_SPAN_EPSILON_PX, minimum_tile_span};
use super::{
    Layout, Space, Tile, compatible, connected,
    lifecycle::glass_in_cell,
    opening::{aspect_excess, density_cost, settled_density_error},
    retirement::{contained, fills_field, gutter_bounds, rectangle_bounds},
    timing,
};
use crate::model::framing;
use bevy::math::Vec2;

pub(super) mod band;

#[derive(Debug)]
pub(super) struct Swap {
    from: Layout,
    to: Layout,
    route: Route,
    pub(super) peak_gap: f32,
    pub(super) uncovered_ticks: usize,
    #[cfg(test)]
    pub(super) path_summary: Option<[usize; 2]>,
}

#[derive(Debug)]
enum Route {
    Pair(Box<Exchange>),
    Band(band::Reband),
}

impl Swap {
    pub(super) fn plan(
        from: &Layout,
        space: Space,
        weights: &[f32],
        slot: impl Fn([usize; 2]) -> Option<(usize, usize)>,
        accepts_glyphs: impl Fn(&Layout) -> bool,
    ) -> Option<(usize, Self)> {
        let field = gutter_bounds(from)?;
        let glass = rectangle_bounds(&from.tiles)?;
        if !fills_field(from, field) || !contained(from) {
            return None;
        }
        let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
        let mut best = None;
        let mut cost = density_cost(from, weights);
        let (mut mean_error, worst_error) = settled_density_error(from, glass, weights);
        let pairs = from
            .gutters
            .iter()
            .copied()
            .enumerate()
            .flat_map(|(a, cell)| {
                let right = from.gutters.iter().copied().enumerate().skip(a + 1);
                right.filter_map(move |(b, other)| neighbours((a, cell?), (b, other?)))
            });
        for (pair, union, along) in pairs {
            let Some((start, budget)) = slot(pair) else {
                continue;
            };
            let contents = glass_in_cell(union, field, glass, padding);
            let candidates = [
                (along, [pair[1], pair[0]]),
                (1 - along, pair),
                (1 - along, [pair[1], pair[0]]),
            ];
            for (axis, order) in candidates {
                let Some(cells) = split(
                    contents,
                    union,
                    axis,
                    order.map(|repo| weights[repo]),
                    space.gap,
                ) else {
                    continue;
                };
                let mut to = from.clone();
                for (repo, cell) in order.into_iter().zip(cells) {
                    to.gutters[repo] = Some(cell);
                    to.tiles[repo] = Some(glass_in_cell(cell, field, glass, padding));
                }
                let score = density_cost(&to, weights);
                if score >= cost || aspect_excess(&to) > aspect_excess(from) + 1e-6 {
                    continue;
                }
                let (mean, worst) = settled_density_error(&to, glass, weights);
                if mean + 1e-6 >= mean_error
                    || worst > worst_error
                    || !accepts_glyphs(&to)
                {
                    continue;
                }
                if let Some(swap) =
                    Self::certify(from, to, pair, union, field, glass, budget)
                {
                    cost = score;
                    mean_error = mean;
                    best = Some((start, swap));
                }
            }
        }
        best
    }

    pub(super) fn reverse(
        from: &Layout,
        space: Space,
        [mover, neighbour]: [usize; 2],
        weights: &[f32],
        budget: usize,
    ) -> Option<Self> {
        let field = gutter_bounds(from)?;
        let glass = rectangle_bounds(&from.tiles)?;
        let (pair, union, axis) = neighbours(
            (mover, from.gutters[mover]?),
            (neighbour, from.gutters[neighbour]?),
        )?;
        let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
        let contents = glass_in_cell(union, field, glass, padding);
        let order = [pair[1], pair[0]];
        let cells = split(
            contents,
            union,
            axis,
            order.map(|repo| weights[repo]),
            space.gap,
        )?;
        let mut to = from.clone();
        for (repo, cell) in order.into_iter().zip(cells) {
            to.gutters[repo] = Some(cell);
            to.tiles[repo] = Some(glass_in_cell(cell, field, glass, padding));
        }
        let regular = Exchange::plan(from, &to, pair, glass, budget);
        let alternates = [0.5, 0.3, 0.4, 0.6, 0.7].into_iter().filter_map(|lane| {
            let (mut route, phases) = Exchange::geometry(from, &to, pair, glass, lane)?;
            route.allocate_time(from, &to, phases, budget)?;
            Some(route)
        });
        regular.into_iter().chain(alternates).find_map(|route| {
            Self::certify_route(from, to.clone(), pair, union, field, route)
        })
    }

    pub(super) fn adjacent(from: &Layout, repository: usize, other: usize) -> bool {
        from.gutters[repository]
            .zip(from.gutters[other])
            .is_some_and(|(tile, other)| {
                side_by_side(tile, other)
                    .or_else(|| side_by_side(other, tile))
                    .is_some()
            })
    }

    fn certify(
        from: &Layout,
        to: Layout,
        pair: [usize; 2],
        union: Tile,
        field: Tile,
        glass: Tile,
        budget: usize,
    ) -> Option<Self> {
        let route = Exchange::plan(from, &to, pair, glass, budget)?;
        Self::certify_route(from, to, pair, union, field, route)
    }

    fn certify_route(
        from: &Layout,
        to: Layout,
        pair: [usize; 2],
        union: Tile,
        field: Tile,
        route: Exchange,
    ) -> Option<Self> {
        if !fills_field(&to, field) || !contained(&to) {
            return None;
        }
        let mut previous = from.clone();
        let mut peak_gap = 0.0_f32;
        let mut uncovered_ticks = 0;
        for tick in 0..=route.duration() {
            let next = route.sample(from, &to, tick);
            if edge_travel(&previous, &next) > MAX_EDGE_STEP_PX + 0.001 {
                return None;
            }
            let covered = covered_area(&next, pair, union)?;
            let gap = (1.0 - covered / union.area()).max(0.0);
            if gap > 1e-6 {
                uncovered_ticks += 1;
                peak_gap = peak_gap.max(gap);
            }
            previous = next;
        }
        Some(Self {
            from: from.clone(),
            to,
            route: Route::Pair(Box::new(route)),
            peak_gap,
            uncovered_ticks,
            #[cfg(test)]
            path_summary: None,
        })
    }

    pub(super) fn sample(&self, elapsed: usize) -> Layout {
        match &self.route {
            Route::Pair(route) => route.sample(&self.from, &self.to, elapsed),
            Route::Band(route) => route.sample(&self.from, &self.to, elapsed),
        }
    }

    pub(super) fn settled(&self) -> Layout {
        self.to.clone()
    }

    pub(super) fn repositories(&self) -> &[usize] {
        match &self.route {
            Route::Pair(route) => &route.repositories,
            Route::Band(route) => &route.repositories,
        }
    }

    #[cfg(test)]
    pub(super) fn displaced(&self) -> impl Iterator<Item = usize> + '_ {
        self.repositories()
            .iter()
            .copied()
            .filter(|&repo| self.from.tiles[repo] != self.to.tiles[repo])
    }

    pub(super) fn duration(&self) -> usize {
        match &self.route {
            Route::Pair(route) => route.duration(),
            Route::Band(route) => route.duration(),
        }
    }
}

fn neighbours(
    (mut a, mut first): (usize, Tile),
    (mut b, mut second): (usize, Tile),
) -> Option<([usize; 2], Tile, usize)> {
    let along = side_by_side(first, second).or_else(|| {
        std::mem::swap(&mut a, &mut b);
        std::mem::swap(&mut first, &mut second);
        side_by_side(first, second)
    })?;
    Some((
        [a, b],
        Tile {
            low: first.low,
            high: second.high,
        },
        along,
    ))
}

fn split(
    contents: Tile,
    union: Tile,
    axis: usize,
    [first, second]: [f32; 2],
    gap: f32,
) -> Option<[Tile; 2]> {
    let size = contents.pixels();
    let span = size[axis] - gap;
    let cross = size[1 - axis];
    let minimum = minimum_tile_span(cross) + TILE_SPAN_EPSILON_PX;
    let maximum = cross * super::super::BOUND - TILE_SPAN_EPSILON_PX;
    let low = minimum.max(span - maximum);
    let high = maximum.min(span - minimum);
    if low > high || cross < MIN_TILE_SIDE_PX || first <= 0.0 || second <= 0.0 {
        return None;
    }
    let length = (span * first / (first + second)).clamp(low, high);
    let cut = contents.low[axis] + (length + gap * 0.5) * 2.0 / framing::VIEWPORT[axis];
    let mut cells = [union; 2];
    cells[0].high[axis] = cut;
    cells[1].low[axis] = cut;
    Some(cells)
}

fn covered_area(layout: &Layout, [a, b]: [usize; 2], union: Tile) -> Option<f32> {
    let (a_cell, b_cell) = (layout.gutters[a]?, layout.gutters[b]?);
    let disjoint = (a_cell.high.min(b_cell.high) - a_cell.low.max(b_cell.low))
        .min_element()
        <= 0.0;
    let within = |cell: Tile| {
        cell.low.cmpge(union.low).all() && cell.high.cmple(union.high).all()
    };
    let inside = |repo: usize, cell: Tile| {
        layout.tiles[repo].is_some_and(|tile| {
            tile.is_settled_shape()
                && tile.low.cmpge(cell.low).all()
                && tile.high.cmple(cell.high).all()
        })
    };
    (disjoint
        && within(a_cell)
        && within(b_cell)
        && inside(a, a_cell)
        && inside(b, b_cell))
    .then(|| a_cell.area() + b_cell.area())
}

pub(super) const MAX_EDGE_STEP_PX: f32 = 8.0;
const PHASES: usize = 5;

#[derive(Clone, Copy, Debug)]
struct Footprint {
    tile: Tile,
    gutter: Tile,
}

impl Footprint {
    fn at(layout: &Layout, repo: usize) -> Option<Self> {
        Some(Self {
            tile: layout.tiles[repo]?,
            gutter: layout.gutters[repo]?,
        })
    }

    fn inside(self, gutter: Tile) -> Self {
        let scale = (gutter.high - gutter.low) / (self.gutter.high - self.gutter.low);
        Self {
            gutter,
            tile: Tile {
                low: gutter.low + (self.tile.low - self.gutter.low) * scale,
                high: gutter.high - (self.gutter.high - self.tile.high) * scale,
            },
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Exchange {
    pub(super) repositories: [usize; 2],
    waypoints: [[Footprint; 2]; PHASES - 1],
    durations: [usize; PHASES],
}

impl Exchange {
    pub(super) fn plan(
        from: &Layout,
        to: &Layout,
        repositories: [usize; 2],
        field: Tile,
        budget: usize,
    ) -> Option<Self> {
        let regular = Self::geometry(from, to, repositories, field, 0.5).and_then(
            |(mut route, phases)| {
                route.allocate_time(from, to, phases, budget)?;
                Some(route)
            },
        );
        if regular
            .as_ref()
            .is_some_and(|route| route.duration() == timing::reflow_ticks())
        {
            return regular;
        }
        Self::compact(from, to, repositories, field, budget)
            .filter(|compact| {
                regular
                    .as_ref()
                    .is_none_or(|old| compact.duration() < old.duration())
            })
            .or(regular)
    }

    fn duration(&self) -> usize {
        self.durations.iter().sum()
    }

    fn compact(
        from: &Layout,
        to: &Layout,
        repositories: [usize; 2],
        field: Tile,
        budget: usize,
    ) -> Option<Self> {
        let [left, right] = repositories;
        let before = [Footprint::at(from, left)?, Footprint::at(from, right)?];
        let after = [Footprint::at(to, left)?, Footprint::at(to, right)?];
        let axis = side_by_side(before[0].gutter, before[1].gutter)?;
        if side_by_side(after[1].gutter, after[0].gutter) != Some(axis) {
            return None;
        }
        let band = Tile {
            low: before[0].gutter.low,
            high: before[1].gutter.high,
        };
        let cross = 1 - axis;
        let mid = band.low[cross].midpoint(band.high[cross]);
        let widths = std::array::from_fn::<_, 2, _>(|index| {
            let a = before[index].gutter;
            let b = after[index].gutter;
            (a.high[axis] - a.low[axis]).min(b.high[axis] - b.low[axis])
        });
        let waypoints = |reversed| {
            let first = usize::from(reversed);
            let low = band.low[axis] + widths[first];
            let high = band.high[axis] - widths[1 - first];
            (0..=4).filter_map(move |i| {
                if low > high + f32::EPSILON {
                    return None;
                }
                let cut = low + (high.max(low) - low) * (crate::model::count(i) / 4.0);
                let spans = [
                    [(cut - widths[first]).max(band.low[axis]), cut],
                    [cut, (cut + widths[1 - first]).min(band.high[axis])],
                ];
                let lanes = [[band.low[cross], mid], [mid, band.high[cross]]];
                Some(std::array::from_fn(|index| {
                    let mut cell = band;
                    [cell.low[axis], cell.high[axis]] =
                        spans[[first, 1 - first][index]];
                    [cell.low[cross], cell.high[cross]] = lanes[index];
                    let mut place = before[index].inside(cell);
                    place.tile.low = place.tile.low.max(field.low);
                    place.tile.high = place.tile.high.min(field.high);
                    place
                }))
            })
        };
        let mut best: Option<Self> = None;
        for (enter, leave) in waypoints(false)
            .flat_map(|enter| waypoints(true).map(move |leave| (enter, leave)))
        {
            let mut route = Self {
                repositories,
                waypoints: [enter, leave, enter, leave],
                durations: [0; PHASES],
            };
            if route.allocate_time(from, to, 3, budget).is_some()
                && best
                    .as_ref()
                    .is_none_or(|old| route.duration() < old.duration())
            {
                best = Some(route);
            }
        }
        best
    }

    fn geometry(
        from: &Layout,
        to: &Layout,
        mut repositories: [usize; 2],
        field: Tile,
        lane_fraction: f32,
    ) -> Option<(Self, usize)> {
        let [a, b] = repositories;
        let (mut a, mut b) = (Footprint::at(from, a)?, Footprint::at(from, b)?);
        let axis = side_by_side(a.gutter, b.gutter).or_else(|| {
            repositories.swap(0, 1);
            std::mem::swap(&mut a, &mut b);
            side_by_side(a.gutter, b.gutter)
        })?;
        let lane = 1 - axis;
        let low = a.gutter.low[lane];
        let high = a.gutter.high[lane];
        let cut = if lane_fraction.to_bits() == 0.5_f32.to_bits() {
            low.midpoint(high)
        } else {
            low + (high - low) * lane_fraction
        };
        let [left, right] = repositories;
        let (target_a, target_b) = (to.gutters[left]?, to.gutters[right]?);
        let turn = if side_by_side(target_a, target_b) == Some(lane) {
            Some(true)
        } else if side_by_side(target_b, target_a) == Some(lane) {
            Some(false)
        } else {
            None
        };
        let low_lane = |mut cell: Tile| {
            cell.high[lane] = cut;
            cell
        };
        let high_lane = |mut cell: Tile| {
            cell.low[lane] = cut;
            cell
        };
        let band = Tile {
            low: a.gutter.low,
            high: b.gutter.high,
        };
        let first = turn.unwrap_or(true);
        let lanes = |cell, low| if low { low_lane(cell) } else { high_lane(cell) };
        let shelves = [a.inside(lanes(band, first)), b.inside(lanes(band, !first))];
        let phases = if turn.is_some() { 3 } else { PHASES };
        let mut route = Self {
            repositories,
            waypoints: [
                [
                    a.inside(lanes(a.gutter, first)),
                    b.inside(lanes(b.gutter, !first)),
                ],
                shelves,
                [b.inside(low_lane(b.gutter)), a.inside(high_lane(a.gutter))],
                [b, a],
            ],
            durations: [0; PHASES],
        };
        for point in route.waypoints[..phases - 1].iter_mut().flatten() {
            point.tile.low = point.tile.low.max(field.low);
            point.tile.high = point.tile.high.min(field.high);
        }
        Some((route, phases))
    }

    fn allocate_time(
        &mut self,
        from: &Layout,
        to: &Layout,
        phases: usize,
        budget: usize,
    ) -> Option<()> {
        for points in &self.waypoints[..phases - 1] {
            for (&repo, point) in self.repositories.iter().zip(points) {
                let (start, end) = (from.tiles[repo]?, to.tiles[repo]?);
                if !has_room(point.tile, start, end) {
                    return None;
                }
            }
        }
        let mut before = from.clone();
        for phase in 1..=phases {
            let after = self.layout(from, to, phase, phases);
            self.durations[phase - 1] = step_ticks(&before, &after, budget)?;
            before = after;
        }
        let required = self.duration();
        budget.checked_sub(required)?;
        let extra = timing::reflow_ticks().saturating_sub(required);
        for (phase, duration) in self.durations[..phases].iter_mut().enumerate() {
            *duration += extra / phases + usize::from(phase < extra % phases);
        }
        Some(())
    }

    fn layout(
        &self,
        from: &Layout,
        to: &Layout,
        index: usize,
        phases: usize,
    ) -> Layout {
        if index == phases {
            return to.clone();
        }
        let mut result = from.clone();
        if let Some(index) = index.checked_sub(1) {
            for (&repo, place) in self.repositories.iter().zip(&self.waypoints[index]) {
                result.tiles[repo] = Some(place.tile);
                result.gutters[repo] = Some(place.gutter);
            }
        }
        result
    }

    pub(super) fn sample(
        &self,
        from: &Layout,
        to: &Layout,
        mut elapsed: usize,
    ) -> Layout {
        let phases = self
            .durations
            .iter()
            .take_while(|&&duration| duration > 0)
            .count();
        for (phase, &duration) in self.durations[..phases].iter().enumerate() {
            if elapsed < duration {
                return self.layout(from, to, phase, phases).blend_edges(
                    &self.layout(from, to, phase + 1, phases),
                    timing::progress(elapsed, duration),
                );
            }
            elapsed -= duration;
        }
        to.clone()
    }
}

fn has_room(tile: Tile, start: Tile, end: Tile) -> bool {
    tile.is_settled_shape() && tile.area() >= 0.49 * start.area().min(end.area())
}

fn step_ticks(from: &Layout, to: &Layout, budget: usize) -> Option<usize> {
    if !compatible(&from.gutters, &to.gutters) || !connected(from, to, true) {
        return None;
    }
    let travel = edge_travel(from, to);
    (1..=budget).find(|&ticks| {
        travel
            <= MAX_EDGE_STEP_PX
                * crate::model::count(ticks)
                * timing::REFLOW_LINEAR_FRACTION
    })
}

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

pub(super) fn side_by_side(a: Tile, b: Tile) -> Option<usize> {
    (0..2).find(|&axis| {
        let cross = 1 - axis;
        a.high[axis].to_bits() == b.low[axis].to_bits()
            && a.low[cross].to_bits() == b.low[cross].to_bits()
            && a.high[cross].to_bits() == b.high[cross].to_bits()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_pair_can_exchange_in_compact_lanes_within_four_seconds() {
        let pixels = framing::VIEWPORT * 0.5;
        let union = Tile {
            low: Vec2::new(-548.59, -276.08) / pixels,
            high: Vec2::new(357.43, 193.41) / pixels,
        };
        let pad = Vec2::splat(4.0) / framing::VIEWPORT;
        let divided = |cut, reversed| {
            let mut cells = [union, union];
            cells[0].high.x = cut / pixels.x;
            cells[1].low.x = cut / pixels.x;
            if reversed {
                cells.swap(0, 1);
            }
            Layout {
                gutters: cells.map(Some).into(),
                tiles: cells
                    .map(|cell| {
                        Some(Tile {
                            low: cell.low + pad,
                            high: cell.high - pad,
                        })
                    })
                    .into(),
            }
        };
        let before = divided(61.48, false);
        let after = divided(-370.35, true);
        let glass = rectangle_bounds(&before.tiles).unwrap();
        assert!(
            Swap::certify(&before, after.clone(), [0, 1], union, union, glass, 120)
                .is_none()
        );
        let swap =
            Swap::certify(&before, after.clone(), [0, 1], union, union, glass, 240)
                .unwrap();
        assert!((121..=240).contains(&swap.duration()));
        assert_eq!(swap.sample(swap.duration()).tiles, after.tiles);
    }
}
