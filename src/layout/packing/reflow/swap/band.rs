use super::{MAX_EDGE_STEP_PX, Route, Swap, edge_travel, step_ticks};
use crate::{
    layout::packing::{MIN_TILE_SIDE_PX, Space, Tile, minimum_tile_span},
    model::framing,
};
use bevy::math::Vec2;

use super::super::{
    Layout,
    lifecycle::glass_in_cell,
    relocation::Targets,
    retirement::{
        best_slide, contained, fills_field, gutter_bounds, projection, rectangle_bounds,
    },
    timing,
};

const MAX_GROUP_TILES: usize = 18;
const EPSILON: f32 = 1e-6;

#[derive(Debug)]
pub(in super::super) struct Reband {
    pub(super) repositories: Box<[usize]>,
    tucked: Layout,
    legs: [usize; 2],
}

impl Reband {
    pub(super) fn duration(&self) -> usize {
        self.legs.iter().sum()
    }

    pub(super) fn sample(&self, from: &Layout, to: &Layout, elapsed: usize) -> Layout {
        let [first, second] = self.legs;
        if elapsed >= first + second {
            return to.clone();
        }
        if elapsed >= first {
            self.tucked
                .blend_edges(to, timing::progress(elapsed - first, second))
        } else {
            from.blend_edges(&self.tucked, timing::progress(elapsed, first))
        }
    }
}

pub(in super::super) fn candidates(
    from: &Layout,
    space: Space,
    targets: &Targets<'_>,
    mover: usize,
    start: usize,
    slot: impl Fn(&Layout, &[usize], usize) -> Option<(usize, usize)>,
) -> Vec<(usize, usize, Swap)> {
    let Some(field) = gutter_bounds(from) else {
        return Vec::new();
    };
    let Some(glass) = rectangle_bounds(&from.tiles) else {
        return Vec::new();
    };
    let Some(cell) = from.gutters[mover] else {
        return Vec::new();
    };
    let mut attempts = Vec::new();
    for axis in 0..2 {
        let cross = 1 - axis;
        if !same(cell.low[cross], field.low[cross])
            || !same(cell.high[cross], field.high[cross])
        {
            continue;
        }
        for near_high in [false, true] {
            let Some(group) = Group::find(from, field, cell, axis, near_high) else {
                continue;
            };
            let Some((start, budget)) = slot(from, &group.members, start) else {
                continue;
            };
            let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
            let make_tile = |cell| glass_in_cell(cell, field, glass, padding);
            for &host in &group.members {
                if host == mover || targets.weights[host] <= 0.0 {
                    continue;
                }
                let Some((tucked, to)) = group.placement(
                    from,
                    cell,
                    mover,
                    host,
                    targets.area(mover),
                    make_tile,
                ) else {
                    continue;
                };
                let balanced = group.balance(&to, space, targets, mover, budget);
                if let Some(motion) = balanced
                    .and_then(|balanced| {
                        group.certify(from, tucked.clone(), balanced, field, budget)
                    })
                    .or_else(|| group.certify(from, tucked, to, field, budget))
                {
                    attempts.push((host, start, motion));
                }
            }
        }
    }
    attempts
}

struct Group {
    union: Tile,
    axis: usize,
    near_high: bool,
    members: Vec<usize>,
}

impl Group {
    fn find(
        from: &Layout,
        field: Tile,
        mover: Tile,
        axis: usize,
        near_high: bool,
    ) -> Option<Self> {
        let inside = edge(mover, axis, !near_high);
        let far = from
            .gutters
            .iter()
            .flatten()
            .flat_map(|cell| [cell.low[axis], cell.high[axis]])
            .filter(|&coordinate| {
                if near_high {
                    coordinate < inside
                } else {
                    coordinate > inside
                }
            })
            .filter(|&coordinate| {
                from.gutters.iter().flatten().all(|tile| {
                    tile.high[axis] <= coordinate || tile.low[axis] >= coordinate
                })
            })
            .min_by(|a, b| {
                if near_high {
                    b.total_cmp(a)
                } else {
                    a.total_cmp(b)
                }
            })?;
        let mut union = mover;
        set_edge(&mut union, axis, !near_high, far);
        if union == field {
            return None;
        }
        let members: Vec<_> = from
            .gutters
            .iter()
            .enumerate()
            .filter_map(|(repo, &cell)| {
                let cell = cell?;
                (cell.low.cmpge(union.low).all() && cell.high.cmple(union.high).all())
                    .then_some(repo)
            })
            .collect();
        (3..=MAX_GROUP_TILES)
            .contains(&members.len())
            .then_some(Self {
                union,
                axis,
                near_high,
                members,
            })
    }

    fn placement(
        &self,
        from: &Layout,
        mover_cell: Tile,
        mover: usize,
        host: usize,
        target: f32,
        glass_in: impl Fn(Tile) -> Tile,
    ) -> Option<(Layout, Layout)> {
        let axis = self.axis;
        let cross = 1 - axis;
        let inside = edge(mover_cell, axis, !self.near_high);
        let outside = edge(mover_cell, axis, self.near_high);
        let host_cell = from.gutters[host]?;
        if !same(edge(host_cell, axis, self.near_high), inside) {
            return None;
        }

        let mut tuck = mover_cell;
        tuck.low[cross] = host_cell.low[cross];
        tuck.high[cross] = host_cell.high[cross];
        let tucked_tile = glass_in(tuck);
        if !tucked_tile.is_settled_shape() {
            return None;
        }
        let mut tucked = from.clone();
        tucked.gutters[mover] = Some(tuck);
        tucked.tiles[mover] = Some(tucked_tile);

        let host_height = tucked_tile.pixels()[cross].max(MIN_TILE_SIDE_PX);
        let desired_span = target * framing::VIEWPORT.element_product() / host_height;
        let span = desired_span.max(minimum_tile_span(host_height));
        let padding = (tuck.pixels()[axis] - tucked_tile.pixels()[axis]).max(0.0);
        let width = (span + padding) * 2.0 / framing::VIEWPORT[axis];
        let width = width.min((inside - outside).abs());
        let cut = if self.near_high {
            outside - width
        } else {
            outside + width
        };

        let mut band = Layout {
            tiles: vec![None; from.tiles.len()],
            gutters: vec![None; from.gutters.len()],
        };
        for &repo in &self.members {
            let mut cell = from.gutters[repo]?;
            if repo == mover {
                cell = tuck;
                set_edge(&mut cell, axis, !self.near_high, cut);
            } else if same(edge(cell, axis, self.near_high), inside) {
                set_edge(
                    &mut cell,
                    axis,
                    self.near_high,
                    if repo == host { cut } else { outside },
                );
            }
            band.gutters[repo] = Some(cell);
            band.tiles[repo] = Some(glass_in(cell));
        }
        let band = if self
            .members
            .iter()
            .all(|&repo| band.tiles[repo].is_some_and(Tile::is_settled_shape))
        {
            band
        } else {
            projection::project(&band, None, self.union)?
        };
        let mut to = from.clone();
        for &repo in &self.members {
            to.gutters[repo] = band.gutters[repo];
            to.tiles[repo] = band.tiles[repo];
        }
        Some((tucked, to))
    }

    fn balance(
        &self,
        to: &Layout,
        space: Space,
        targets: &Targets<'_>,
        mover: usize,
        budget: usize,
    ) -> Option<Layout> {
        let mut band = Layout {
            tiles: vec![None; to.tiles.len()],
            gutters: vec![None; to.gutters.len()],
        };
        for &repo in &self.members {
            band.tiles[repo] = to.tiles[repo];
            band.gutters[repo] = to.gutters[repo];
        }
        let score = |candidate: &Layout| -targets.excess(candidate, mover);
        if score(&band) >= -EPSILON {
            return None;
        }
        for _ in &self.members {
            let Some(next) = best_slide(&band, space, budget, None, score) else {
                break;
            };
            band = next;
            if score(&band) >= -EPSILON {
                break;
            }
        }
        let mut balanced = to.clone();
        for &repo in &self.members {
            balanced.tiles[repo] = band.tiles[repo];
            balanced.gutters[repo] = band.gutters[repo];
        }
        (score(&balanced) > score(to)).then_some(balanced)
    }

    fn certify(
        &self,
        from: &Layout,
        tucked: Layout,
        to: Layout,
        field: Tile,
        budget: usize,
    ) -> Option<Swap> {
        if !fills_field(&to, field) || !contained(&to) {
            return None;
        }
        let first = step_ticks(from, &tucked, budget)?;
        let second = step_ticks(&tucked, &to, budget.checked_sub(first)?)?;
        let first = first + timing::reflow_ticks().saturating_sub(first + second);
        let route = Reband {
            repositories: self.members.clone().into(),
            tucked,
            legs: [first, second],
        };
        if route.duration() > budget {
            return None;
        }
        let gap = |layout: &Layout| {
            let occupied = self
                .members
                .iter()
                .map(|&repo| {
                    let cell = layout.gutters[repo]?;
                    let tile = layout.tiles[repo]?;
                    (tile.is_settled_shape()
                        && cell.low.cmpge(self.union.low).all()
                        && cell.high.cmple(self.union.high).all()
                        && tile.low.cmpge(cell.low).all()
                        && tile.high.cmple(cell.high).all())
                    .then(|| cell.area())
                })
                .sum::<Option<f32>>()?;
            Some((1.0 - occupied / self.union.area()).max(0.0))
        };
        let mut last = from.clone();
        let mut peak_gap = 0.0_f32;
        let mut uncovered_ticks = 0;
        for elapsed in 0..=route.duration() {
            let frame = route.sample(from, &to, elapsed);
            if edge_travel(&last, &frame) > MAX_EDGE_STEP_PX + 0.001 {
                return None;
            }
            last = frame;
            let share = gap(&last)?;
            peak_gap = peak_gap.max(share);
            uncovered_ticks += usize::from(share > EPSILON);
        }
        Some(Swap {
            from: from.clone(),
            to,
            route: Route::Band(route),
            peak_gap,
            uncovered_ticks,
            #[cfg(test)]
            path_summary: None,
        })
    }
}

fn same(a: f32, b: f32) -> bool {
    a.to_bits() == b.to_bits()
}

fn edge(tile: Tile, axis: usize, high: bool) -> f32 {
    if high {
        tile.high[axis]
    } else {
        tile.low[axis]
    }
}

fn set_edge(tile: &mut Tile, axis: usize, high: bool, value: f32) {
    if high {
        tile.high[axis] = value;
    } else {
        tile.low[axis] = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spanning_tile_can_join_its_neighbouring_band() {
        let pixels = framing::VIEWPORT * 0.5;
        let tile = |x, y, right, top| Tile {
            low: Vec2::new(x, y) / pixels,
            high: Vec2::new(right, top) / pixels,
        };
        let field = tile(-300.0, -200.0, 300.0, 200.0);
        let cells = [
            tile(-300.0, -200.0, -150.0, 200.0),
            tile(-150.0, -200.0, 150.0, 0.0),
            tile(-150.0, 0.0, 150.0, 200.0),
            tile(150.0, -200.0, 300.0, 200.0),
        ];
        let space = Space::new(4.0, 1.0);
        let from = Layout {
            tiles: cells
                .map(|cell| {
                    Some(glass_in_cell(
                        cell,
                        field,
                        field,
                        Vec2::splat(space.gap) / framing::VIEWPORT,
                    ))
                })
                .into(),
            gutters: cells.map(Some).into(),
        };
        let weights = [5.0, 49.0, 55.0, 61.0];
        let targets = Targets::new(&from, &weights);
        let moves = super::super::super::relocation::plan(
            &from,
            space,
            &weights,
            1,
            |_, _, start| Some((start, 480)),
            |_| true,
        )
        .expect("full-span tile can join the two-row band");
        let [(_, reband)] = moves.as_slice() else {
            panic!("expected one re-band");
        };
        let to = reband.settled();
        assert_eq!(reband.repositories(), &[0, 1, 2]);
        assert!(reband.peak_gap > 0.0);
        assert!(reband.peak_gap < 0.2);
        assert!(reband.uncovered_ticks < reband.duration());
        assert_eq!(to.gutters[3], from.gutters[3]);
        assert!(targets.settles(&to, 0, targets.error(&from)));
        for tick in 0..=reband.duration() {
            let layout = reband.sample(tick);
            crate::model::assert_gutter_routes(layout.gutters.into_iter().flatten());
        }
    }
}
