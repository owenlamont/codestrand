use super::super::{TILE_SPAN_EPSILON_PX, minimum_tile_span};
use super::{Layout, Space, Tile, compatible, connected, glide, retirement};
use crate::model::{count, framing, geometric_floor};
use bevy::math::{FloatExt, Vec2};

mod strip;

#[derive(Debug)]
pub(super) struct Birth {
    start: Layout,
    end: Layout,
    pub(super) guest: usize,
    cut: Option<Cut>,
    has_donors: bool,
}

#[derive(Clone, Copy, Debug)]
struct Cut {
    host: usize,
    guest: usize,
    axis: usize,
    high: bool,
    start: f32,
    end: f32,
    outer_inset: f32,
}

#[derive(Debug)]
pub(super) struct BirthBatch {
    opening: Layout,
    settled: Layout,
    cuts: Vec<(usize, usize, Cut)>,
    gap: f32,
    joint: Option<JointBirth>,
}

#[derive(Debug)]
struct JointBirth {
    start: usize,
    end: usize,
    collapsed: Layout,
    ramp: f32,
}

fn floor_limit(layout: &Layout, guest: usize, forecast: &[f32]) -> f32 {
    let (area, live) = super::totals(&layout.tiles, forecast);
    let arriving = forecast[guest];
    let total = if layout.tiles[guest].is_some() {
        live
    } else {
        live + arriving
    };
    (area * arriving / total).max(geometric_floor::minimum_area_anywhere()) * 3.0
}

fn floor_preference(tile: Tile, field: Tile, limit: f32) -> f32 {
    let floor = geometric_floor::minimum_area(tile, field);
    if floor <= limit { 0.0 } else { floor / limit }
}

fn cut_fractions(
    tile: Tile,
    cell: Tile,
    gap: Vec2,
) -> impl Iterator<Item = (usize, bool, f32, bool)> {
    [(0, false), (0, true), (1, false), (1, true)]
        .into_iter()
        .flat_map(move |(axis, high)| {
            let span =
                minimum_tile_span(tile.pixels()[1 - axis]) + TILE_SPAN_EPSILON_PX;
            let inset = if high {
                cell.high[axis] - tile.high[axis]
            } else {
                tile.low[axis] - cell.low[axis]
            };
            let minimum = (span * 2.0 / framing::VIEWPORT[axis] + inset + gap[axis])
                / (cell.high[axis] - cell.low[axis]);
            [0.15, 0.20, 0.25, 1.0 / 3.0, 0.5, minimum]
                .into_iter()
                .enumerate()
                .map(move |(index, fraction)| (axis, high, fraction, index == 5))
        })
}

impl Birth {
    #[cfg(test)]
    pub(super) fn trace_cut(&self) -> (&'static str, Option<usize>) {
        if let Some(cut) = self.cut {
            ("host_birth", Some(cut.host))
        } else if self.has_donors {
            ("strip_birth", None)
        } else {
            ("field_birth", None)
        }
    }

    pub(super) fn with_neighbours(
        layout: &Layout,
        space: Space,
        guest: usize,
        weights: &[f32],
        forecast: &[f32],
        ticks: usize,
    ) -> Option<Self> {
        let single = Self::plan(layout, space, guest, weights, forecast, ticks);
        strip::plan(layout, space, guest, forecast, ticks, single.as_ref()).or(single)
    }

    pub(super) fn plan(
        layout: &Layout,
        space: Space,
        guest: usize,
        weights: &[f32],
        forecast: &[f32],
        ticks: usize,
    ) -> Option<Self> {
        if layout.tiles.iter().all(Option::is_none) {
            let field = space.field(framing::MARGIN);
            let centre = field.low.midpoint(field.high);
            let mut start = layout.clone();
            let point = Some(Tile {
                low: centre,
                high: centre,
            });
            start.tiles[guest] = point;
            start.gutters[guest] = point;
            let mut end = layout.clone();
            end.tiles[guest] = Some(field);
            end.gutters[guest] = Some(field);
            let max_travel = glide::MAX_EDGE_STEP_PX
                * super::timing::REFLOW_LINEAR_FRACTION
                * count(ticks);
            if glide::edge_travel(&start, &end) > max_travel {
                // With no donor, the new tile can appear at its settled footprint.
                start.tiles[guest] = Some(field);
                start.gutters[guest] = Some(field);
            }
            return Some(Self {
                start,
                end,
                guest,
                cut: None,
                has_donors: false,
            });
        }
        Self::with_edges(
            layout,
            space,
            guest,
            weights,
            floor_limit(layout, guest, forecast),
            ticks,
            |_| true,
        )
    }

    fn with_edges(
        layout: &Layout,
        space: Space,
        guest: usize,
        weights: &[f32],
        max_floor: f32,
        ticks: usize,
        available: impl Fn(Cut) -> bool,
    ) -> Option<Self> {
        if layout.tiles.get(guest)?.is_some() {
            return None;
        }
        let field = space.field(framing::MARGIN);
        let gap = Vec2::splat(space.gap) / framing::VIEWPORT;
        let speed = glide::MAX_EDGE_STEP_PX * (1.0 - super::timing::birth_ramp(ticks));
        let max_travel = speed * count(ticks);
        let mut best = None;
        let mut cost = (f32::INFINITY, true, f32::INFINITY);
        let glass = retirement::rectangle_bounds(&layout.tiles)?;
        for (host, (&tile, &cell)) in
            layout.tiles.iter().zip(&layout.gutters).enumerate()
        {
            let Some((tile, cell)) = tile.zip(cell) else {
                continue;
            };
            let share = weights[guest].max(1.0)
                / (weights[host].max(1.0) + weights[guest].max(1.0));
            for (axis, high, fraction, at_minimum) in cut_fractions(tile, cell, gap) {
                let edge = if high {
                    cell.high[axis]
                } else {
                    cell.low[axis]
                };
                if !(field.low[axis]..=field.high[axis]).contains(&edge) {
                    continue;
                }
                let width = (cell.high[axis] - cell.low[axis]) * fraction;
                let cut = if high { edge - width } else { edge + width };
                let tiles = halves(tile, axis, high, cut - gap[axis], cut + gap[axis]);
                let gutter_cells = halves(cell, axis, high, cut, cut);
                let [host_tile, guest_tile] = tiles;
                if !host_tile.is_settled_shape() || !guest_tile.is_settled_shape() {
                    continue;
                }
                let ratio = gutter_cells[1].area() / cell.area();
                let cut_recipe = Cut {
                    host,
                    guest,
                    axis,
                    high,
                    start: edge,
                    end: cut,
                    outer_inset: if high {
                        edge - tile.high[axis]
                    } else {
                        tile.low[axis] - edge
                    },
                };
                let candidate_cost = (
                    floor_preference(guest_tile, glass, max_floor),
                    at_minimum,
                    (ratio - share).abs() + fraction * 0.1,
                );
                if candidate_cost >= cost || !available(cut_recipe) {
                    continue;
                }
                let mut start = layout.clone();
                start.tiles[guest] = Some(collapsed(guest_tile, axis, edge));
                start.gutters[guest] = Some(collapsed(gutter_cells[1], axis, edge));
                let mut end = layout.clone();
                [end.tiles[host], end.tiles[guest]] = tiles.map(Some);
                [end.gutters[host], end.gutters[guest]] = gutter_cells.map(Some);
                if glide::edge_travel(&start, &end) > max_travel
                    || !retirement::contained(&end)
                    || !compatible(&start.tiles, &end.tiles)
                    || !compatible(&start.gutters, &end.gutters)
                    || !connected(&end, &end, false)
                {
                    continue;
                }
                cost = candidate_cost;
                best = Some(Self {
                    start,
                    end,
                    guest,
                    cut: Some(cut_recipe),
                    has_donors: true,
                });
            }
        }
        best
    }

    pub(super) fn sample(&self, presence: f32) -> Layout {
        if presence >= 1.0 {
            return self.end.clone();
        }
        let mut layout = self.start.blend_edges(&self.end, presence);
        if presence <= 0.0 {
            layout.tiles[self.guest] = None;
            layout.gutters[self.guest] = None;
        }
        layout
    }

    pub(super) fn progress(&self, elapsed: usize, duration: usize) -> f32 {
        if self.has_donors {
            super::timing::birth_ease(elapsed, duration)
        } else {
            super::timing::progress(elapsed, duration)
        }
    }
}

impl BirthBatch {
    pub(super) fn plan<'a>(
        opening: Layout,
        space: Space,
        births: &[(usize, usize, usize)],
        weights: impl Fn(usize) -> Option<&'a [f32]>,
        allow_perpendicular: bool,
    ) -> Option<(Self, usize, usize)> {
        let mut current = opening.clone();
        let mut cuts: Vec<(usize, usize, Cut)> = Vec::with_capacity(births.len());
        let mut processed = 0;
        for &(start, end, guest) in births {
            if current.tiles[guest].is_some() {
                processed += 1;
                continue;
            }
            let Some(duration) = end.checked_sub(start).filter(|&ticks| ticks > 0)
            else {
                break;
            };
            let Some(birth) = Birth::with_edges(
                &current,
                space,
                guest,
                weights(end)?,
                floor_limit(
                    &current,
                    guest,
                    weights(end.saturating_add(super::timing::reflow_ticks()))?,
                ),
                duration,
                |cut| {
                    opening.tiles[cut.host].is_some()
                        && cuts.iter().all(|&(_, _, earlier)| {
                            cut.host != earlier.host
                                || (cut.axis == earlier.axis
                                    && cut.high != earlier.high)
                                || (cut.axis != earlier.axis && allow_perpendicular)
                        })
                },
            ) else {
                break;
            };
            current = birth.end;
            cuts.push((start, end, birth.cut?));
            processed += 1;
        }
        let births = &births[..processed];
        let start = births.first()?.0;
        let end = births.iter().map(|&(_, end, _)| end).max()?;
        let settled = Self::certify(&opening, births, start, end, |tick| {
            Self::apply_cuts(&opening, &cuts, space.gap, tick, &[])
        })?;
        Some((
            Self {
                opening,
                settled,
                cuts,
                gap: space.gap,
                joint: None,
            },
            processed,
            end,
        ))
    }

    pub(super) fn plan_together<'a>(
        opening: Layout,
        space: Space,
        births: &[(usize, usize, usize)],
        weights: impl Fn(usize) -> Option<&'a [f32]>,
    ) -> Option<(Self, usize, usize)> {
        let start = births.first()?.0;
        let end = births.iter().map(|&(_, ready, _)| ready).min()?;
        let processed = births.partition_point(|&(begin, _, _)| begin < end);
        if processed < 2 || end <= start {
            return None;
        }
        let births = &births[..processed];
        if let Some(batch) =
            Self::joint_opening(&opening, space, births, start, end, &weights)
        {
            return Some((batch, processed, end));
        }
        let mut settled = opening.clone();
        let mut ghosts = opening.clone();
        let mut cuts = Vec::with_capacity(processed);
        for &(_, ready, guest) in births {
            if settled.tiles[guest].is_some() {
                continue;
            }
            let birth = Birth::plan(
                &settled,
                space,
                guest,
                weights(ready)?,
                weights(ready.saturating_add(super::timing::reflow_ticks()))?,
                end - start,
            )?;
            let cut = birth.cut?;
            let host_tile = ghosts.tiles[cut.host]?;
            let host_cell = ghosts.gutters[cut.host]?;
            let side = |rect: Tile| {
                if cut.high {
                    rect.high[cut.axis]
                } else {
                    rect.low[cut.axis]
                }
            };
            let edge = side(host_cell);
            ghosts.tiles[guest] = Some(collapsed(host_tile, cut.axis, edge));
            ghosts.gutters[guest] = Some(collapsed(host_cell, cut.axis, edge));
            settled = birth.end;
            cuts.push((start, end, cut));
        }
        Self::certify(&opening, births, start, end, |tick| {
            let progress = super::timing::birth_ease(tick - start, end - start);
            if tick == end {
                settled.clone()
            } else {
                ghosts.blend_edges(&settled, progress)
            }
        })?;
        Some((
            Self {
                opening,
                settled,
                cuts,
                gap: space.gap,
                joint: Some(JointBirth {
                    start,
                    end,
                    collapsed: ghosts,
                    ramp: super::timing::birth_ramp(end - start),
                }),
            },
            processed,
            end,
        ))
    }

    fn joint_opening<'a>(
        opening: &Layout,
        space: Space,
        births: &[(usize, usize, usize)],
        start: usize,
        end: usize,
        weights: impl Fn(usize) -> Option<&'a [f32]>,
    ) -> Option<Self> {
        if births.len() < 3 {
            return None;
        }
        let mut present = opening
            .gutters
            .iter()
            .enumerate()
            .filter_map(|(repo, &cell)| cell.map(|cell| (repo, cell)));
        let (host, field) = present.next()?;
        if present.next().is_some() {
            return None;
        }
        let mut sizes = vec![0.0; opening.tiles.len()];
        for &(_, ready, repo) in births {
            sizes[repo] = weights(ready)?[repo].max(1.0);
        }
        sizes[host] = weights(end)?[host].max(1.0);
        let mut seed = opening.clone();
        let centre = field.low.midpoint(field.high);
        for &(_, _, repo) in births {
            if repo != host {
                let point = Some(Tile {
                    low: centre,
                    high: centre,
                });
                seed.tiles[repo] = point;
                seed.gutters[repo] = point;
            }
        }
        let labels: Vec<_> = (0..sizes.len()).map(|id| id.to_string()).collect();
        for target in super::partition::candidates(&seed, &[sizes], &labels, space.gap)
        {
            let Some((settled, collapsed)) =
                Self::certify_joint(opening, &target, births, host, (start, end))
            else {
                continue;
            };
            return Some(Self {
                opening: opening.clone(),
                settled,
                cuts: Vec::new(),
                gap: space.gap,
                joint: Some(JointBirth {
                    start,
                    end,
                    collapsed,
                    ramp: super::timing::birth_ramp(end - start)
                        .min(super::timing::RAMP_FRACTION),
                }),
            });
        }
        None
    }
    fn certify_joint(
        opening: &Layout,
        settled: &Layout,
        births: &[(usize, usize, usize)],
        host: usize,
        (start, end): (usize, usize),
    ) -> Option<(Layout, Layout)> {
        let field = opening.gutters[host]?;
        let host_cell = settled.gutters[host]?;
        let collapse = |rect: Tile, host: Tile, outer: Tile| {
            let map = |point: Vec2| {
                outer.low
                    + ((point - host.low) / (host.high - host.low))
                        .clamp(Vec2::ZERO, Vec2::ONE)
                        * (outer.high - outer.low)
            };
            Tile {
                low: map(rect.low),
                high: map(rect.high),
            }
        };
        let mut ghosts = opening.clone();
        for &(_, _, repo) in births {
            if repo == host {
                continue;
            }
            ghosts.tiles[repo] = Some(collapse(settled.tiles[repo]?, host_cell, field));
            ghosts.gutters[repo] =
                Some(collapse(settled.gutters[repo]?, host_cell, field));
        }
        let settled = Self::certify(opening, births, start, end, |tick| {
            if tick == end {
                settled.clone()
            } else {
                ghosts.blend_edges(
                    settled,
                    super::timing::ease(
                        tick - start,
                        end - start,
                        super::timing::birth_ramp(end - start)
                            .min(super::timing::RAMP_FRACTION),
                    ),
                )
            }
        })?;
        Some((settled, ghosts))
    }

    fn certify(
        opening: &Layout,
        births: &[(usize, usize, usize)],
        start: usize,
        end: usize,
        sample: impl Fn(usize) -> Layout,
    ) -> Option<Layout> {
        let field = retirement::gutter_bounds(opening)?;
        let mut previous = sample(start);
        for tick in start + 1..=end {
            let next = sample(tick);
            if glide::edge_travel(&previous, &next) > glide::MAX_EDGE_STEP_PX
                || !retirement::fills_field(&next, field)
                || !retirement::contained(&next)
                || !compatible(&previous.tiles, &next.tiles)
                || !compatible(&previous.gutters, &next.gutters)
                || !connected(&next, &next, false)
                || births.iter().any(|&(_, ready, repo)| {
                    ready.min(end) == tick && next.tiles[repo].is_none()
                })
            {
                return None;
            }
            previous = next;
        }
        Some(previous)
    }

    pub(super) fn sample(&self, tick: usize, overrides: &[(usize, u64)]) -> Layout {
        if let Some(joint) = &self.joint {
            if tick <= joint.start {
                return self.opening.clone();
            }
            if tick >= joint.end {
                return self.settled();
            }
            let progress = super::timing::ease(
                tick - joint.start,
                joint.end - joint.start,
                joint.ramp,
            );
            return joint.collapsed.blend_edges(&self.settled, progress);
        }
        Self::apply_cuts(&self.opening, &self.cuts, self.gap, tick, overrides)
    }

    pub(super) fn settled(&self) -> Layout {
        self.settled.clone()
    }

    pub(super) fn has_guest(&self, repository: usize) -> bool {
        self.opening.tiles[repository].is_none()
            && self.settled.tiles[repository].is_some()
    }

    fn apply_cuts(
        opening: &Layout,
        cuts: &[(usize, usize, Cut)],
        gap: f32,
        tick: usize,
        overrides: &[(usize, u64)],
    ) -> Layout {
        let mut layout = opening.clone();
        for &(start, end, cut) in cuts {
            let progress = overrides
                .iter()
                .find(|&&(repo, _)| repo == cut.guest)
                .map_or_else(
                    || {
                        super::timing::birth_ease(
                            tick.saturating_sub(start),
                            end - start,
                        )
                    },
                    |&(_, elapsed)| crate::layout::packing::birth_presence(elapsed),
                );
            if progress > 0.0 {
                cut.apply(&mut layout, gap, progress);
            }
        }
        layout
    }

    pub(super) fn has_override(
        &self,
        overrides: &[(usize, u64)],
        accept: impl Fn(u64) -> bool,
    ) -> bool {
        self.joint.is_none()
            && self.cuts.iter().any(|&(_, _, cut)| {
                overrides
                    .iter()
                    .any(|&(repo, elapsed)| repo == cut.guest && accept(elapsed))
            })
    }

    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
        if self.joint.is_some() {
            self.settled.tiles.iter().flatten().count()
                - self.opening.tiles.iter().flatten().count()
        } else {
            self.cuts.len()
        }
    }
}

impl Cut {
    fn apply(self, layout: &mut Layout, gap: f32, progress: f32) {
        let Self {
            host,
            guest,
            axis,
            high,
            start,
            end,
            outer_inset,
        } = self;
        let Some((tile, cell)) = layout.tiles[host].zip(layout.gutters[host]) else {
            return;
        };
        let margin = gap / framing::VIEWPORT[axis];
        let host_inset = outer_inset.lerp(margin, progress);
        let guest_inset = margin * progress;
        let guest_outer = outer_inset * progress;
        let cut = start.lerp(end, progress);
        let [before, after] = if high {
            [cut - host_inset, cut + guest_inset]
        } else {
            [cut - guest_inset, cut + host_inset]
        };
        let [host_tile, mut guest_tile] = halves(tile, axis, high, before, after);
        if high {
            guest_tile.high[axis] = start - guest_outer;
        } else {
            guest_tile.low[axis] = start + guest_outer;
        }
        let [host_cell, guest_cell] = halves(cell, axis, high, cut, cut);
        [layout.tiles[host], layout.tiles[guest]] = [Some(host_tile), Some(guest_tile)];
        [layout.gutters[host], layout.gutters[guest]] =
            [Some(host_cell), Some(guest_cell)];
    }
}

fn halves(
    rect: Tile,
    axis: usize,
    high: bool,
    low_cut: f32,
    high_cut: f32,
) -> [Tile; 2] {
    let [mut lower, mut upper] = [rect; 2];
    lower.high[axis] = low_cut;
    upper.low[axis] = high_cut;
    if high { [lower, upper] } else { [upper, lower] }
}

fn collapsed(mut rect: Tile, axis: usize, edge: f32) -> Tile {
    rect.low[axis] = edge;
    rect.high[axis] = edge;
    rect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_births_settle_at_their_fair_shares() {
        let space = Space::new(4.0, 1.0);
        let field = space.field(framing::MARGIN);
        let opening = Layout {
            tiles: vec![Some(field), None, None, None],
            gutters: vec![Some(field), None, None, None],
        };
        let weights = [6.0, 2.0, 1.0, 1.0];
        let batch = BirthBatch::joint_opening(
            &opening,
            space,
            &[(0, 90, 1), (0, 90, 2), (0, 90, 3)],
            0,
            90,
            |_| Some(&weights),
        )
        .expect("certified joint opening");
        let settled = batch.settled();
        let total = settled
            .tiles
            .iter()
            .flatten()
            .map(|tile| tile.area())
            .sum::<f32>();
        for (tile, files) in settled.tiles.iter().zip(weights) {
            let share = tile.unwrap().area() / total;
            assert!((share / (files / 10.0) - 1.0).abs() <= 0.2);
        }
    }
}
