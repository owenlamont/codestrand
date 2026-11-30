use glam::Vec2;

use super::{Layout, Space, Tile, columns::Column, lifecycle::Program, swap, timing};
use crate::tile_planner::{
    Timeline,
    model::{count, framing},
};

pub(crate) fn plan(timeline: Timeline<'_>, gap: f32) -> (Program, f32) {
    let repositories = timeline.births.len();
    let root = repositories.isqrt();
    let columns = root + usize::from(root * root < repositories);
    let rows = repositories.div_ceil(columns);
    let growth = (Vec2::new(count(columns), count(rows)) * (16.0 + gap + 0.01)
        / Tile::viewport().pixels())
    .max_element()
    .max(1.0);
    let field = Space::new(gap, growth).field(framing::MARGIN);
    let mut events: Vec<_> = (0..timeline.live_files.len()).step_by(60).collect();
    events.extend(
        timeline
            .births
            .iter()
            .filter_map(|&(start, _)| (start != usize::MAX).then_some(start)),
    );
    events.extend(
        timeline
            .archives
            .iter()
            .flatten()
            .map(|exit| usize::try_from(exit.start).expect("validated archive tick")),
    );
    events.sort_unstable();
    events.dedup();
    let mut members = vec![Vec::new(); columns];
    let mut order: Vec<_> = (0..repositories).collect();
    order.sort_by_key(|&id| (timeline.births[id].0, id));
    for (index, id) in order.into_iter().enumerate() {
        members[index % columns].push(id);
    }
    let grid = Grid {
        field,
        gap,
        members,
        repositories,
    };
    let opening = grid.target(timeline, 0, true);
    let mut motions = Vec::new();
    let mut current = opening.clone();
    let mut previous_target: Option<Layout> = None;
    for tick in events {
        if let Some((start, end, motion)) = motions.last() {
            current = Motion::raw(
                motion,
                if tick >= *end {
                    1.0
                } else {
                    timing::progress(tick.saturating_sub(*start), end - start)
                },
            );
        }
        let target = grid.target(timeline, tick, false);
        if previous_target
            .as_ref()
            .is_some_and(|previous| previous.gutters == target.gutters)
        {
            continue;
        }
        previous_target = Some(target.clone());
        if target.gutters == current.gutters {
            continue;
        }
        let motion = Motion::new(current.clone(), target, field, gap);
        let duration = if current
            .tiles
            .iter()
            .flatten()
            .all(|tile| tile.area() <= 0.0)
        {
            1
        } else {
            let lifecycle_end = timeline
                .births
                .iter()
                .copied()
                .chain(timeline.archives.iter().flatten().map(|exit| {
                    (
                        usize::try_from(exit.start).expect("validated archive tick"),
                        usize::try_from(exit.end).expect("validated archive tick"),
                    )
                }))
                .filter(|&(start, end)| start <= tick && tick < end)
                .map(|(_, end)| end)
                .max()
                .unwrap_or(tick);
            motion.duration().max(lifecycle_end - tick)
        };
        motions.push((tick, tick.saturating_add(duration), motion));
    }
    (
        Program::fallback(
            Motion::new(opening.clone(), opening, field, gap).sample(1.0),
            motions,
        ),
        growth,
    )
}

struct Grid {
    field: Tile,
    gap: f32,
    members: Vec<Vec<usize>>,
    repositories: usize,
}

impl Grid {
    fn target(&self, timeline: Timeline<'_>, tick: usize, opening: bool) -> Layout {
        let weights: Vec<_> = timeline
            .births
            .iter()
            .zip(timeline.archives)
            .enumerate()
            .map(|(id, (&(start, end), exit))| {
                if (if opening { end == 0 } else { start <= tick })
                    && exit.is_none_or(|exit| {
                        tick < usize::try_from(exit.start)
                            .expect("validated archive tick")
                    })
                {
                    f64::from(timeline.live_files[tick][id].max(1.0))
                } else {
                    0.0
                }
            })
            .collect();
        let column_weights: Vec<_> = self
            .members
            .iter()
            .map(|members| members.iter().map(|&id| weights[id]).sum())
            .collect();
        let pixels = self.field.pixels().as_dvec2();
        let floor = f64::from(16.0 + self.gap + 0.01);
        let gap = f64::from(self.gap + 0.01);
        let aspect = f64::from(super::super::BOUND);
        let column_bounds: Vec<_> = self
            .members
            .iter()
            .map(|members| {
                let rows = members.iter().filter(|&&id| weights[id] > 0.0).count();
                if rows == 0 {
                    return (0.0, 0.0);
                }
                let mean = pixels.y / f64::from(count(rows));
                ((mean / aspect + gap).max(floor), (mean - gap) * aspect)
            })
            .collect();
        let widths = bounded_shares(&column_weights, &column_bounds, pixels.x)
            .unwrap_or_else(|| allocate(&column_weights, pixels.x, floor));
        let mut result = Layout {
            tiles: vec![None; self.repositories],
            gutters: vec![None; self.repositories],
            columns: Vec::new(),
        };
        let x = boundaries(self.field.low.x, self.field.high.x, &widths);
        for (column, members) in self.members.iter().enumerate() {
            let row_weights: Vec<_> = members.iter().map(|&id| weights[id]).collect();
            let row_bounds: Vec<_> = row_weights
                .iter()
                .map(|&weight| {
                    if weight == 0.0 {
                        return (0.0, 0.0);
                    }
                    (
                        (widths[column] / aspect + gap).max(floor),
                        (widths[column] - gap) * aspect,
                    )
                })
                .collect();
            let heights = bounded_shares(&row_weights, &row_bounds, pixels.y)
                .unwrap_or_else(|| allocate(&row_weights, pixels.y, floor));
            let y = boundaries(self.field.low.y, self.field.high.y, &heights);
            for (row, &id) in members.iter().enumerate() {
                let cell = Some(Tile {
                    low: Vec2::new(x[column], y[row]),
                    high: Vec2::new(x[column + 1], y[row + 1]),
                });
                result.tiles[id] = cell;
                result.gutters[id] = cell;
            }
            result.columns.push(Column {
                rows: members.iter().map(|&id| vec![id]).collect(),
                upward: true,
                reversed: vec![false; members.len()],
            });
        }
        result
    }
}

fn bounded_shares(
    weights: &[f64],
    bounds: &[(f64, f64)],
    total: f64,
) -> Option<Vec<f64>> {
    if bounds.iter().any(|&(low, high)| low > high)
        || bounds.iter().map(|&(low, _)| low).sum::<f64>() > total
        || bounds.iter().map(|&(_, high)| high).sum::<f64>() < total
    {
        return None;
    }
    let mut low = 0.0_f64;
    let mut high = weights
        .iter()
        .zip(bounds)
        .filter(|&(&weight, _)| weight > 0.0)
        .map(|(&weight, &(_, high))| high / weight)
        .fold(0.0, f64::max);
    for _ in 0..64 {
        let middle = low.midpoint(high);
        let sum: f64 = weights
            .iter()
            .zip(bounds)
            .map(|(&weight, &(low, high))| (weight * middle).clamp(low, high))
            .sum();
        if sum < total {
            low = middle;
        } else {
            high = middle;
        }
    }
    let sizes: Vec<_> = weights
        .iter()
        .zip(bounds)
        .map(|(&weight, &(low, upper))| (weight * high).clamp(low, upper))
        .collect();
    let scale = total / sizes.iter().sum::<f64>();
    sizes
        .iter()
        .zip(bounds)
        .all(|(&size, &(low, high))| (low..=high).contains(&(size * scale)))
        .then_some(sizes)
}

fn allocate(weights: &[f64], total: f64, floor: f64) -> Vec<f64> {
    let mut sizes = vec![0.0; weights.len()];
    let mut remaining = total;
    let mut free: Vec<_> = weights
        .iter()
        .enumerate()
        .filter_map(|(id, &weight)| (weight > 0.0).then_some(id))
        .collect();
    while !free.is_empty() {
        let sum: f64 = free.iter().map(|&id| weights[id]).sum();
        let fixed: Vec<_> = free
            .iter()
            .copied()
            .filter(|&id| remaining * weights[id] / sum < floor)
            .collect();
        if fixed.is_empty() {
            for id in free {
                sizes[id] = remaining * weights[id] / sum;
            }
            break;
        }
        for &id in &fixed {
            sizes[id] = floor;
            remaining -= floor;
        }
        free.retain(|id| !fixed.contains(id));
    }
    sizes
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "interpolated boundaries stay between finite f32 field edges"
)]
fn boundaries(low: f32, high: f32, sizes: &[f64]) -> Vec<f32> {
    let total: f64 = sizes.iter().sum();
    let mut result = vec![low];
    let mut used = 0.0;
    for &size in sizes {
        used += size;
        result.push(if total == 0.0 {
            low
        } else if used >= total {
            high
        } else {
            (f64::from(low) + f64::from(high - low) * used / total) as f32
        });
    }
    result
}

#[derive(Debug)]
pub(super) struct Motion {
    from: Layout,
    to: Layout,
    field: Tile,
    gap: f32,
}

impl Motion {
    fn new(mut from: Layout, mut to: Layout, field: Tile, gap: f32) -> Self {
        for column in &from.columns {
            let first = column.members().next().expect("nonempty fallback column");
            let a = from.gutters[first].expect("fallback cell");
            let b = to.gutters[first].expect("fallback cell");
            for id in column.members() {
                if a.high.x <= a.low.x {
                    let goal = to.gutters[id].expect("fallback cell");
                    let cell = from.gutters[id].as_mut().expect("fallback cell");
                    cell.low.y = goal.low.y;
                    cell.high.y = goal.high.y;
                    from.tiles[id] = Some(*cell);
                } else if b.high.x <= b.low.x {
                    let start = from.gutters[id].expect("fallback cell");
                    let cell = to.gutters[id].as_mut().expect("fallback cell");
                    cell.low.y = start.low.y;
                    cell.high.y = start.high.y;
                    to.tiles[id] = Some(*cell);
                }
            }
        }
        Self {
            from,
            to,
            field,
            gap,
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "ceiling of positive finite travel in ticks"
    )]
    fn duration(&self) -> usize {
        (2.0 * swap::edge_travel(&self.from, &self.to)
            / (swap::MAX_EDGE_STEP_PX * timing::REFLOW_LINEAR_FRACTION))
            .ceil()
            .max(1.0) as usize
    }

    fn raw(&self, progress: f32) -> Layout {
        if progress >= 1.0 {
            self.to.clone()
        } else {
            self.from.blend_edges(&self.to, progress)
        }
    }

    pub(super) fn sample(&self, progress: f32) -> Layout {
        self.glass(self.raw(progress))
    }

    pub(super) fn birth_reference(
        &self,
        repository: usize,
        duration: usize,
    ) -> Option<Vec2> {
        self.entering(repository).then(|| {
            self.raw(timing::progress(1, duration)).gutters[repository]
                .expect("fallback cell")
                .pixels()
                / timing::birth_ease(1, 90)
        })
    }

    pub(super) fn sample_births(
        &self,
        progress: f32,
        births: &[(usize, u64)],
        goal: impl Fn(usize) -> Option<(Vec2, f32)>,
    ) -> Layout {
        let mut layout = self.raw(progress);
        let mut widths = Vec::new();
        let mut fixed_widths = Vec::new();
        let mut rows = Vec::new();
        for column in &layout.columns {
            let mut members = Vec::new();
            let mut heights = Vec::new();
            let mut fixed_heights = Vec::new();
            let mut width = 0.0_f64;
            let mut current_width = 0.0_f64;
            let mut ordinary = false;
            let mut presence = 0.0_f64;
            for id in column.members() {
                let cell = layout.gutters[id].expect("fallback cell");
                current_width = current_width.max(f64::from(cell.pixels().x));
                let elapsed = births.iter().find(|&&(repo, _)| repo == id);
                let fraction = elapsed.map_or(1.0, |&(_, elapsed)| {
                    f64::from(timing::birth_ease(
                        usize::try_from(elapsed.min(90)).expect("bounded birth"),
                        90,
                    ))
                });
                let visible = cell.high.cmpgt(cell.low).all();
                let reference = if elapsed.is_some() {
                    goal(id)
                        .map(|(initial, nominal)| birth_size(cell, initial, nominal))
                } else if visible {
                    Some(cell.pixels())
                } else {
                    None
                };
                let pixels = reference.unwrap_or(Vec2::ZERO).as_dvec2();
                width = width.max(pixels.x);
                let retained = visible && elapsed.is_none() && !self.departing(id);
                ordinary |= retained;
                presence =
                    presence.max(if reference.is_some() { fraction } else { 0.0 });
                members.push(id);
                heights.push(pixels.y);
                fixed_heights.push((!retained).then_some(pixels.y * fraction));
            }
            widths.push(if ordinary { current_width } else { width });
            fixed_widths.push((!ordinary).then_some(width * presence));
            rows.push((members, heights, fixed_heights));
        }
        let pixels = self.field.pixels().as_dvec2();
        let floor = f64::from(16.0 + self.gap + 0.01);
        let widths = redistribute(&widths, &fixed_widths, pixels.x, floor);
        let x = boundaries(self.field.low.x, self.field.high.x, &widths);
        for (column, (members, heights, fixed)) in rows.into_iter().enumerate() {
            let heights = redistribute(&heights, &fixed, pixels.y, floor);
            let y = boundaries(self.field.low.y, self.field.high.y, &heights);
            for (row, id) in members.into_iter().enumerate() {
                let cell = Some(Tile {
                    low: Vec2::new(x[column], y[row]),
                    high: Vec2::new(x[column + 1], y[row + 1]),
                });
                layout.tiles[id] = cell;
                layout.gutters[id] = cell;
            }
        }
        self.glass(layout)
    }

    fn glass(&self, mut layout: Layout) -> Layout {
        for (tile, cell) in layout.tiles.iter_mut().zip(&mut layout.gutters) {
            let raw = cell.expect("fallback cell");
            if !raw.high.cmpgt(raw.low).all() {
                *tile = None;
                *cell = None;
                continue;
            }
            let padding = (Vec2::splat(self.gap) / framing::VIEWPORT)
                .min((raw.high - raw.low) * 0.5);
            let glass = swap::moving_glass(raw, self.field, self.field, padding);
            *tile = glass.high.cmpgt(glass.low).all().then_some(glass);
        }
        layout
    }

    pub(super) fn exempt(&self, repository: usize) -> bool {
        [self.from.tiles[repository], self.to.tiles[repository]]
            .into_iter()
            .flatten()
            .any(|tile| tile.pixels().min_element() < 16.0 + self.gap)
    }

    pub(super) fn entering(&self, repository: usize) -> bool {
        self.from.tiles[repository].is_some_and(|tile| tile.area() == 0.0)
            && self.to.tiles[repository].is_some_and(|tile| tile.area() > 0.0)
    }

    pub(super) fn departing(&self, repository: usize) -> bool {
        self.from.tiles[repository].is_some_and(|tile| tile.area() > 0.0)
            && self.to.tiles[repository].is_some_and(|tile| tile.area() == 0.0)
    }

    #[cfg(test)]
    pub(super) fn archives(&self) -> bool {
        self.from.tiles.iter().zip(&self.to.tiles).any(|(a, b)| {
            a.zip(*b)
                .is_some_and(|(a, b)| a.area() > 0.0 && b.area() == 0.0)
        })
    }
}

fn birth_size(cell: Tile, initial: Vec2, nominal: f32) -> Vec2 {
    if nominal > 0.0 {
        cell.pixels() / nominal
    } else {
        initial
    }
}

fn redistribute(
    base: &[f64],
    fixed: &[Option<f64>],
    total: f64,
    floor: f64,
) -> Vec<f64> {
    let ordinary = fixed.iter().filter(|value| value.is_none()).count();
    let requested: f64 = fixed.iter().flatten().sum();
    if ordinary == 0 {
        return fixed
            .iter()
            .map(|value| {
                if requested > 0.0 {
                    value.unwrap_or(0.0) * total / requested
                } else {
                    0.0
                }
            })
            .collect();
    }
    let available = (total - f64::from(count(ordinary)) * floor).max(0.0);
    let scale = if requested > available {
        available / requested
    } else {
        1.0
    };
    let weights: Vec<_> = base
        .iter()
        .zip(fixed)
        .map(
            |(&weight, fixed)| {
                if fixed.is_none() { weight } else { 0.0 }
            },
        )
        .collect();
    let mut result = allocate(&weights, total - requested * scale, floor);
    for (size, fixed) in result.iter_mut().zip(fixed) {
        if let Some(fixed) = fixed {
            *size = fixed * scale;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unrelated_birth_override_does_not_floor_a_departing_tile() {
        let mut counts = vec![vec![1.0, 1.0, 0.0]; 700];
        for row in &mut counts[260..] {
            row[1] = 0.0;
        }
        for row in &mut counts[579..] {
            row[2] = 1.0;
        }
        let (program, _) = plan(
            Timeline {
                live_files: &counts,
                births: &[(0, 0), (0, 0), (488, 578)],
                archives: &[
                    None,
                    Some(crate::tile_planner::RepositoryExit {
                        start: 260,
                        end: 500,
                    }),
                    None,
                ],
            },
            4.0,
        );
        let ordinary = program.sample(547, &[]);
        let overridden = program.sample(547, &[(2, 58)]);
        assert_eq!(overridden.tiles[1], ordinary.tiles[1]);
        assert_eq!(
            overridden.tiles[0].unwrap().high.x,
            ordinary.tiles[0].unwrap().high.x
        );
        assert!(ordinary.tiles[1].unwrap().pixels().x < 16.0);
    }

    #[test]
    fn extreme_counts_cannot_normalize_a_tile_below_its_floor() {
        let mut weights = vec![1.0; 306];
        weights[..18].fill(f32::MAX);
        let (program, _) = plan(
            Timeline {
                live_files: &[weights],
                births: &[(0, 0); 306],
                archives: &[None; 306],
            },
            16.0,
        );
        for tile in program.sample(0, &[]).tiles {
            assert!(tile.unwrap().pixels().min_element() >= 16.0);
        }
    }

    #[test]
    fn an_advanced_birth_crosses_its_nominal_start_without_a_jump() {
        let counts = vec![vec![1.0; 2]; 301];
        let (program, growth) = plan(
            Timeline {
                live_files: &counts,
                births: &[(0, 0), (120, 210)],
                archives: &[None; 2],
            },
            4.0,
        );
        let field = Space::new(4.0, growth).field(framing::MARGIN);
        let mut previous = program.sample(69, &[]);
        for tick in 70_usize..=300 {
            let shown = (tick - 70).min(90);
            let nominal = tick.saturating_sub(120).min(90);
            let overrides: Vec<_> = (shown != nominal)
                .then_some((1, u64::try_from(shown).unwrap()))
                .into_iter()
                .collect();
            let layout = program.sample(tick, &overrides);
            assert!(super::super::retirement::fills_field(&layout, field));
            assert!(
                swap::edge_travel(&previous, &layout) <= swap::MAX_EDGE_STEP_PX + 0.001,
                "tick {tick}"
            );
            previous = layout;
        }
    }

    #[test]
    fn unchanged_archive_targets_do_not_restart_motion() {
        let last_tick = |ticks| {
            let mut counts = vec![vec![5000.0, 1.0]; ticks];
            counts[420..].fill(vec![0.0, 1.0]);
            let (program, _) = plan(
                Timeline {
                    live_files: &counts,
                    births: &[(0, 0); 2],
                    archives: &[
                        Some(crate::tile_planner::RepositoryExit {
                            start: 420,
                            end: 660,
                        }),
                        None,
                    ],
                },
                4.0,
            );
            let end = program.last_tick();
            assert!(program.sample(end, &[]).tiles[0].is_none());
            end
        };
        assert_eq!(last_tick(661), last_tick(901));
    }

    #[test]
    fn a_small_repository_beside_a_large_one_keeps_a_readable_shape() {
        let counts = vec![vec![300.0, 30.0, 30.0, 30.0]];
        let (program, _) = plan(
            Timeline {
                live_files: &counts,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            4.0,
        );
        for tile in program.sample(0, &[]).tiles.into_iter().flatten() {
            assert!(tile.is_settled_shape(), "{:?}", tile.pixels());
        }
    }

    #[test]
    fn early_and_delayed_birth_overrides_preserve_survivor_floors_and_cover() {
        let cases = (2..=4).flat_map(|repositories| {
            (0..repositories).map(move |dominant| (repositories, dominant))
        });
        for (repositories, dominant) in cases {
            let mut weights = vec![1.0; repositories];
            weights[dominant] = 300.0;
            let counts = vec![weights; 600];
            let births: Vec<_> = std::iter::once((0, 0))
                .chain((1..repositories).map(|id| (120 * id, 120 * id + 90)))
                .collect();
            let archives = vec![None; repositories];
            let (program, growth) = plan(
                Timeline {
                    live_files: &counts,
                    births: &births,
                    archives: &archives,
                },
                4.0,
            );
            let field = Space::new(4.0, growth).field(framing::MARGIN);
            let guest = repositories - 1;
            for tick in [births[guest].0 - 10, births[guest].1 + 1] {
                assert_birth_override(&program, field, guest, tick);
            }
        }
    }

    fn assert_birth_override(
        program: &Program,
        field: Tile,
        guest: usize,
        tick: usize,
    ) {
        for elapsed in 0..=90 {
            let layout = program.sample(tick, &[(guest, elapsed)]);
            assert_eq!(layout.tiles[guest].is_some(), elapsed > 0);
            assert!(super::super::retirement::fills_field(&layout, field));
            for tile in layout.tiles[..guest].iter().flatten() {
                assert!(tile.low.is_finite() && tile.high.is_finite());
                assert!(tile.pixels().min_element() >= 16.0);
            }
        }
    }

    #[test]
    fn a_padded_row_birth_preserves_cover_without_rewinding_its_neighbours() {
        let counts = vec![vec![3.0; 3]; 300];
        let (program, growth) = plan(
            Timeline {
                live_files: &counts,
                births: &[(0, 0), (88, 178), (94, 184)],
                archives: &[None; 3],
            },
            4.0,
        );
        let field = Space::new(4.0, growth).field(framing::MARGIN);
        let mut previous: Option<Layout> = None;
        for elapsed in 0..=90 {
            let layout = program.sample(185, &[(2, elapsed)]);
            assert_eq!(layout.tiles[2].is_some(), elapsed > 0);
            assert!(super::super::retirement::fills_field(&layout, field));
            for id in [0, 1] {
                assert!(layout.tiles[id].unwrap().pixels().min_element() >= 16.0);
            }
            if let Some(previous) = previous {
                assert!(
                    swap::edge_travel(&previous, &layout)
                        <= swap::MAX_EDGE_STEP_PX + 0.001
                );
            }
            previous = Some(layout);
        }
    }

    #[test]
    fn births_starting_at_zero_are_not_already_settled_in_the_opening() {
        let counts = vec![vec![1.0; 3]; 180];
        let (program, growth) = plan(
            Timeline {
                live_files: &counts,
                births: &[(0, 0), (0, 45), (0, 90)],
                archives: &[None; 3],
            },
            4.0,
        );
        assert_eq!(program.sample(0, &[]).tiles.iter().flatten().count(), 1);
        assert_eq!(program.counts(), (2, 0));
        super::super::lifecycle::checks::hard(
            &program,
            Space::new(4.0, growth).field(framing::MARGIN),
            4.0,
            counts.len(),
        )
        .unwrap();
    }

    #[test]
    fn births_count_changes_and_archives_keep_survivors_continuous() {
        let mut counts = vec![vec![1.0; 4]; 900];
        for row in &mut counts[300..] {
            row[0] = 100.0;
        }
        let births = [(0, 0), (120, 210), (240, 330), (360, 450)];
        let archives = [
            Some(crate::tile_planner::RepositoryExit {
                start: 600,
                end: 690,
            }),
            None,
            Some(crate::tile_planner::RepositoryExit {
                start: 480,
                end: 570,
            }),
            None,
        ];
        let (program, growth) = plan(
            Timeline {
                live_files: &counts,
                births: &births,
                archives: &archives,
            },
            4.0,
        );
        let field = Space::new(4.0, growth).field(framing::MARGIN);
        let checks =
            super::super::lifecycle::checks::hard(&program, field, 4.0, counts.len());
        checks.unwrap();
        let quality = super::super::lifecycle::checks::quality(&program, 4.0, &counts);
        assert_eq!(quality.speed, 0, "{quality:?}");
        assert_eq!(quality.survivor_jumps, 0, "{quality:?}");
        assert_eq!(program.settled_glass_error_px(Space::new(4.0, growth)), 0.0);
    }

    #[test]
    fn every_active_count_has_finite_disjoint_minimum_sized_cover() {
        for repositories in 1..=257 {
            let counts = vec![vec![1.0; repositories]];
            let births = vec![(0, 0); repositories];
            let archives = vec![None; repositories];
            let (program, growth) = plan(
                Timeline {
                    live_files: &counts,
                    births: &births,
                    archives: &archives,
                },
                20.0,
            );
            let field = Space::new(20.0, growth).field(framing::MARGIN);
            super::super::lifecycle::checks::verify(&program, field, 20.0, 0, 0)
                .unwrap();
            let layout = program.sample(0, &[]);
            for (index, tile) in layout.tiles.iter().enumerate() {
                let tile = tile.unwrap();
                assert!(tile.low.is_finite() && tile.high.is_finite());
                assert!(
                    tile.pixels().min_element() >= 16.0,
                    "{repositories} repositories: {tile:?}"
                );
                for other in layout.tiles[..index].iter().flatten() {
                    let overlap = (tile.high.min(other.high) - tile.low.max(other.low))
                        .max(Vec2::ZERO);
                    assert_eq!(overlap.element_product(), 0.0);
                }
            }
        }
    }
}
