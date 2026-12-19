use super::Space;
#[path = "insert/across.rs"]
pub(super) mod across;
#[path = "insert/cross.rs"]
pub(super) mod cross;
use glam::Vec2;

use super::{Layout, Tile, geometry, swap::Swap};
use crate::tile_planner::model::framing;
use crate::tile_planner::timing::Move;

#[derive(Debug)]
pub(super) struct Insert {
    pub(super) source: Layout,
    pub(super) target: Layout,
    guest: usize,
    passed: Vec<usize>,
    boundaries: Vec<f32>,
    /// Where the boundaries land when the insert also carries the share resize after it.
    end_boundaries: Option<Vec<f32>>,
    motion: Swap,
    /// Each phase of `motion` with its group cell at the phase's start and end, and the
    /// farthest a part travels in it, in pixels.
    phases: Vec<(usize, Tile, Tile, f32)>,
    gap: f32,
}

fn phase_ends(motion: &Swap) -> Vec<(usize, Tile, Tile, f32)> {
    let mut ends = Vec::new();
    let mut tick = 0;
    while let Some((phase, start, end)) = motion.phase_window(tick) {
        let cell = |tick: usize| motion.sample(tick).gutters[1].expect("group cell");
        let travel = motion
            .raw_parts(start)
            .iter()
            .zip(motion.raw_parts(end))
            .step_by(2)
            .map(|((_, a), (_, b))| {
                ((a.low - b.low).abs().max((a.high - b.high).abs())
                    * framing::VIEWPORT
                    * 0.5)
                    .max_element()
            })
            .fold(0.0_f32, f32::max);
        ends.push((phase, cell(start), cell(end), travel));
        tick = end;
    }
    ends
}

impl Insert {
    #[cfg(test)]
    pub(super) fn gutter_cells(&self, tick: usize) -> Vec<(Tile, Vec2)> {
        let mut cells = self.motion.gutter_cells(tick);
        let layout = self.frame(tick).0;
        let padding = Vec2::splat(self.gap) / framing::VIEWPORT;
        for (index, (owner, raw)) in self.motion.raw_parts(tick).into_iter().enumerate()
        {
            if owner != 1 || index % 2 == 0 || !raw.high.cmpgt(raw.low).all() {
                continue;
            }
            for (band, &id) in self.passed.iter().enumerate() {
                let head = layout.gutters[id].unwrap();
                let low = if band == 0 {
                    raw.low.y
                } else {
                    raw.low.y.max(head.low.y)
                };
                let high = if band + 1 == self.passed.len() {
                    raw.high.y
                } else {
                    raw.high.y.min(head.high.y)
                };
                if high > low {
                    cells.push((
                        Tile {
                            low: Vec2::new(raw.low.x, low),
                            high: Vec2::new(raw.high.x, high),
                        },
                        padding,
                    ));
                }
            }
        }
        cells
    }

    pub(super) fn plan(
        source: &Layout,
        guest: usize,
        passed: &[usize],
        space: Space,
    ) -> Option<Self> {
        let group = |rectangles: &[Option<Tile>]| {
            geometry::rectangle_bounds(
                &passed.iter().map(|&id| rectangles[id]).collect::<Vec<_>>(),
            )
        };
        let gutter = group(&source.gutters)?;
        let glass = group(&source.tiles)?;
        let mut ordered = passed.to_vec();
        let low = |id: usize| source.gutters[id].map_or(0.0, |cell| cell.low.y);
        ordered.sort_by(|&a, &b| low(a).total_cmp(&low(b)));
        let mut boundaries = vec![0.0];
        for &id in &ordered {
            let cell = source.gutters[id]?;
            if (cell.low.x - gutter.low.x).abs() > 1e-6
                || (cell.high.x - gutter.high.x).abs() > 1e-6
            {
                return None;
            }
            boundaries
                .push((cell.high.y - gutter.low.y) / (gutter.high.y - gutter.low.y));
        }
        let combined = Layout {
            minimum_heads: if source.minimum_heads.is_empty() {
                std::sync::Arc::default()
            } else {
                let minimum = ordered
                    .iter()
                    .enumerate()
                    .map(|(index, &id)| {
                        let floor = source.minimum_head(id);
                        Vec2::new(
                            floor.x,
                            (floor.y + space.gap)
                                / (boundaries[index + 1] - boundaries[index])
                                - space.gap,
                        )
                    })
                    .fold(Vec2::ZERO, Vec2::max);
                vec![source.minimum_head(guest), minimum].into()
            },
            gutters: vec![source.gutters[guest], Some(gutter)],
            tiles: vec![source.tiles[guest], Some(glass)],
            columns: Vec::new(),
        };
        let motion = Swap::exchange(&combined, &[[0, 1]], space, Move::Insert)?;
        let mut insert = Self {
            source: source.clone(),
            target: source.clone(),
            guest,
            passed: ordered,
            boundaries,
            end_boundaries: None,
            phases: phase_ends(&motion),
            motion,
            gap: space.gap,
        };
        insert.target = insert.frame(insert.duration()).0;
        if passed.len() == 1
            && !source.columns.iter().any(|column| {
                column.members().any(|id| id == guest)
                    && column.members().any(|id| id == passed[0])
            })
        {
            for id in insert
                .target
                .columns
                .iter_mut()
                .flat_map(|column| column.rows.iter_mut().flatten())
            {
                if *id == guest {
                    *id = passed[0];
                } else if *id == passed[0] {
                    *id = guest;
                }
            }
            return Some(insert);
        }
        for column in &mut insert.target.columns {
            let Some(position) =
                column.rows.iter().position(|row| row.contains(&guest))
            else {
                continue;
            };
            let other = column
                .rows
                .iter()
                .position(|row| row.iter().any(|id| passed.contains(id)))?;
            let row = column.rows.remove(position);
            let destination = if position < other {
                other + passed.len() - 1
            } else {
                other
            };
            column.rows.insert(destination, row);
        }
        Some(insert)
    }

    pub(super) fn duration(&self) -> usize {
        self.motion.duration()
    }

    /// This insert carrying on into `target`, a share resize of its own end, so its
    /// tiles land straight in their resized cells while every other tile resizes
    /// alongside; `None` when their cells in `target` are not this insert's.
    pub(super) fn retargeted(&self, target: &Layout) -> Option<Self> {
        let cells: Vec<Tile> = self
            .passed
            .iter()
            .map(|&id| target.gutters[id])
            .collect::<Option<_>>()?;
        let gutter = geometry::rectangle_bounds(
            &cells.iter().copied().map(Some).collect::<Vec<_>>(),
        )?;
        let glass = geometry::rectangle_bounds(
            &self
                .passed
                .iter()
                .map(|&id| target.tiles[id])
                .collect::<Vec<_>>(),
        )?;
        let mut boundaries = vec![0.0];
        let mut below = gutter.low.y;
        for cell in &cells {
            if (cell.low.x - gutter.low.x).abs() > 1e-6
                || (cell.high.x - gutter.high.x).abs() > 1e-6
                || (cell.low.y - below).abs() > 1e-6
            {
                return None;
            }
            below = cell.high.y;
            boundaries
                .push((cell.high.y - gutter.low.y) / (gutter.high.y - gutter.low.y));
        }
        let mut combined = self.motion.target().clone();
        combined.gutters = vec![target.gutters[self.guest], Some(gutter)];
        combined.tiles = vec![target.tiles[self.guest], Some(glass)];
        let reach = Swap::reach(&self.target, target);
        let motion = self.motion.retargeted_within(&combined, reach)?;
        Some(Self {
            source: self.source.clone(),
            target: target.clone(),
            guest: self.guest,
            passed: self.passed.clone(),
            boundaries: self.boundaries.clone(),
            end_boundaries: Some(boundaries),
            phases: phase_ends(&motion),
            motion,
            gap: self.gap,
        })
    }

    /// Each boundary's fraction of the passed group on `tick`.
    fn fractions(&self, tick: usize) -> Vec<f32> {
        let Some(end) = &self.end_boundaries else {
            return self.boundaries.clone();
        };
        let carried = self.motion.carried(tick, 1);
        self.boundaries
            .iter()
            .zip(end)
            .map(|(start, end)| start + (end - start) * carried)
            .collect()
    }

    #[cfg(test)]
    pub(super) fn inspect(&self, members: &[usize], tick: usize) -> serde_json::Value {
        serde_json::json!({
            "insert": members,
            "delegated_swap_phase": self.motion.rolling_phase(tick),
            "phase_ticks": self.motion.inspect(&[0, 1])["phase_ticks"],
        })
    }

    pub(super) fn participants(&self) -> Vec<usize> {
        std::iter::once(self.guest)
            .chain(self.passed.iter().copied())
            .collect()
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        self.source.retain_members(members);
        self.target.retain_members(members);
        self.guest = members
            .binary_search(&self.guest)
            .expect("insert guest retained");
        for id in &mut self.passed {
            *id = members.binary_search(id).expect("passed tile retained");
        }
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        self.source.heap_bytes()
            + self.target.heap_bytes()
            + self.motion.heap_bytes()
            + super::buffer_bytes(&self.passed)
            + super::buffer_bytes(&self.boundaries)
            + super::buffer_bytes(&self.phases)
    }

    fn cuts(&self, tick: usize, raw_head: Tile) -> Vec<f32> {
        let movement = self.motion.phase_window(tick).map(|(phase, start, end)| {
            let &(_, from, to, travel) = self
                .phases
                .iter()
                .find(|(index, ..)| *index == phase)
                .expect("phase ends");
            let elapsed = crate::tile_planner::model::count(tick - start)
                / crate::tile_planner::model::count(end - start);
            let distance = travel * elapsed / (framing::VIEWPORT.y * 0.5);
            (phase, from, to, distance, elapsed)
        });
        let window = self.motion.phase_window(tick);
        let (first, last) = window.map_or_else(
            || (self.fractions(tick), self.fractions(tick)),
            |(_, start, end)| (self.fractions(start), self.fractions(end)),
        );
        self.fractions(tick)
            .into_iter()
            .zip(first.into_iter().zip(last))
            .map(|(fraction, (first, last))| {
                let Some((phase, from, to, mut distance, elapsed)) =
                    movement.filter(|_| fraction > 0.0 && fraction < 1.0)
                else {
                    return raw_head.low.y
                        + fraction * (raw_head.high.y - raw_head.low.y);
                };
                let begin = from.low.y + first * (from.high.y - from.low.y);
                let end = to.low.y + last * (to.high.y - to.low.y);
                let clearance = match phase {
                    1 if to.low.y < from.low.y => begin - from.low.y,
                    1 => from.high.y - begin,
                    _ => 0.0,
                };
                // A carried resize can move a boundary farther than the guest travels, so
                // it keeps the pace that still lands it by the phase end.
                if self.end_boundaries.is_some() {
                    distance =
                        distance.max(((end - begin).abs() + clearance) * elapsed);
                }
                distance = (distance - clearance).max(0.0);
                begin + (end - begin).clamp(-distance, distance)
            })
            .collect()
    }

    pub(super) fn frame(&self, tick: usize) -> (Layout, Vec<(usize, Tile)>) {
        if self.end_boundaries.is_some() && tick >= self.duration() {
            return (self.target.clone(), Vec::new());
        }
        let combined = self.motion.sample(tick);
        let head = combined.tiles[1].unwrap();
        let raw_head = combined.gutters[1].unwrap();
        let mut layout = self.source.clone();
        self.motion.resize_bystanders(
            &self.source,
            &self.target,
            &mut layout,
            tick,
            &self.participants(),
        );
        layout.tiles[self.guest] = combined.tiles[0];
        layout.gutters[self.guest] = combined.gutters[0];
        let mut trails = Vec::new();
        let padding = self.gap / framing::VIEWPORT.y;
        let cuts = self.cuts(tick, raw_head);
        for (index, &id) in self.passed.iter().enumerate() {
            let low = cuts[index];
            let high = cuts[index + 1];
            layout.gutters[id] = Some(Tile {
                low: Vec2::new(raw_head.low.x, low),
                high: Vec2::new(raw_head.high.x, high),
            });
            layout.tiles[id] = Some(Tile {
                low: Vec2::new(
                    head.low.x,
                    if index == 0 {
                        head.low.y
                    } else {
                        low + padding
                    },
                ),
                high: Vec2::new(
                    head.high.x,
                    if index + 1 == self.passed.len() {
                        head.high.y
                    } else {
                        high - padding
                    },
                ),
            });
        }
        let field = geometry::gutter_bounds(&self.source).unwrap();
        let glass = geometry::rectangle_bounds(&self.source.tiles).unwrap();
        for (index, (owner, raw)) in self.motion.raw_parts(tick).into_iter().enumerate()
        {
            if index % 2 == 0 || !raw.high.cmpgt(raw.low).all() {
                continue;
            }
            if owner == 0 {
                trails.extend(
                    self.motion
                        .trails(tick)
                        .into_iter()
                        .filter(|(id, _)| *id == 0)
                        .map(|(_, tail)| (self.guest, tail)),
                );
                continue;
            }
            for (band, &id) in self.passed.iter().enumerate() {
                let low = if band == 0 {
                    raw.low.y
                } else {
                    raw.low.y.max(cuts[band])
                };
                let high = if band + 1 == self.passed.len() {
                    raw.high.y
                } else {
                    raw.high.y.min(cuts[band + 1])
                };
                if high <= low {
                    continue;
                }
                let cell = Tile {
                    low: Vec2::new(raw.low.x, low),
                    high: Vec2::new(raw.high.x, high),
                };
                let mut tail = super::swap::moving_glass(
                    cell,
                    field,
                    glass,
                    Vec2::splat(self.gap) / framing::VIEWPORT,
                );
                let head = layout.tiles[id].unwrap();
                let raw_band = layout.gutters[id].unwrap();
                tail = join_head(cell, raw_band, head, tail);
                trails.push((id, tail));
            }
        }
        (layout, trails)
    }
}

fn join_head(cell: Tile, raw_band: Tile, head: Tile, mut tail: Tile) -> Tile {
    for axis in 0..2 {
        let cross = 1 - axis;
        if cell.high[cross].min(raw_band.high[cross])
            <= cell.low[cross].max(raw_band.low[cross])
        {
            continue;
        }
        if (cell.high[axis] - raw_band.low[axis]).abs() < 1e-6 {
            tail.high[axis] = head.low[axis];
        } else if (cell.low[axis] - raw_band.high[axis]).abs() < 1e-6 {
            tail.low[axis] = head.high[axis];
        } else {
            continue;
        }
        let shift = 0.0_f32
            .max(head.low[cross] - tail.low[cross])
            .min(head.high[cross] - tail.high[cross]);
        tail.low[cross] += shift;
        tail.high[cross] += shift;
    }
    tail
}

pub(super) fn visible_parts(raw: &[Tile], field: Tile, gap: Vec2) -> Vec<Tile> {
    let glass = Tile {
        low: field.low + gap,
        high: field.high - gap,
    };
    let mut pieces: Vec<_> = raw
        .iter()
        .map(|&cell| super::swap::moving_glass(cell, field, glass, gap))
        .collect();
    for (index, &a) in raw.iter().enumerate() {
        for (other, &b) in raw[..index].iter().enumerate() {
            for axis in 0..2 {
                let cross = 1 - axis;
                if (a.high[axis] - b.low[axis]).abs() >= 1e-6
                    && (b.high[axis] - a.low[axis]).abs() >= 1e-6
                {
                    continue;
                }
                if a.high[cross].min(b.high[cross]) <= a.low[cross].max(b.low[cross]) {
                    continue;
                }
                if pieces[index].high[cross].min(pieces[other].high[cross])
                    > pieces[index].low[cross].max(pieces[other].low[cross])
                {
                    continue;
                }
                let (small, large) = if pieces[index].high[cross]
                    - pieces[index].low[cross]
                    < pieces[other].high[cross] - pieces[other].low[cross]
                {
                    (index, other)
                } else {
                    (other, index)
                };
                let overlap = (gap[cross] * 0.25)
                    .min((pieces[small].high[cross] - pieces[small].low[cross]) * 0.25);
                if pieces[small].low[cross] >= pieces[large].high[cross] {
                    pieces[small].low[cross] = pieces[large].high[cross] - overlap;
                } else {
                    pieces[small].high[cross] = pieces[large].low[cross] + overlap;
                }
            }
        }
    }
    for (index, &a) in raw.iter().enumerate() {
        for (other, &b) in raw[..index].iter().enumerate() {
            for axis in 0..2 {
                let cross = 1 - axis;
                let (left, right) = if (a.high[axis] - b.low[axis]).abs() < 1e-6 {
                    (index, other)
                } else if (b.high[axis] - a.low[axis]).abs() < 1e-6 {
                    (other, index)
                } else {
                    continue;
                };
                if a.high[cross].min(b.high[cross]) <= a.low[cross].max(b.low[cross]) {
                    continue;
                }
                let mut bridge = Tile {
                    low: pieces[left].low.max(pieces[right].low),
                    high: pieces[left].high.min(pieces[right].high),
                };
                bridge.low[axis] = pieces[left].high[axis];
                bridge.high[axis] = pieces[right].low[axis];
                if bridge.high.cmpgt(bridge.low).all() {
                    pieces.push(bridge);
                }
            }
        }
    }
    let mut union = Vec::new();
    for mut piece in pieces {
        piece.low = piece.low.max(glass.low);
        piece.high = piece.high.min(glass.high);
        if !piece.high.cmpgt(piece.low).all() {
            continue;
        }
        let mut addition = vec![piece];
        for &old in &union {
            addition = addition
                .into_iter()
                .flat_map(|cell| super::transfer::subtract(cell, old))
                .collect();
        }
        union.extend(addition);
    }
    union
}

#[cfg(test)]
pub(super) fn cross_candidate(source: &[Tile; 7], progress: f32) -> Vec<(usize, Tile)> {
    cross_parts(source, 3, progress)
}

#[cfg(test)]
pub(super) fn cross_parts(
    source: &[Tile],
    turn: usize,
    progress: f32,
) -> Vec<(usize, Tile)> {
    cross_cells(source, turn, progress)
        .into_iter()
        .filter(|(_, cell)| cell.high.cmpgt(cell.low).all())
        .collect()
}

pub(super) fn cross_cells(
    source: &[Tile],
    turn: usize,
    progress: f32,
) -> Vec<(usize, Tile)> {
    let guest = source.len() - 1;
    let split = source[0].high.x;
    let left = source[0].low.x;
    let right = source[guest].high.x;
    let bottom = source[turn].low.y;
    let mut pieces = vec![(0, source[0])];
    let mut add = |id, x0, y0, x1, y1| {
        pieces.push((
            id,
            Tile {
                low: Vec2::new(x0, y0),
                high: Vec2::new(x1, y1),
            },
        ));
    };
    let mix = |a: f32, b: f32| a + (b - a) * progress;
    let single_right = guest == turn + 1;
    let right_cut = if single_right {
        let middle = f32::midpoint(source[1].low.y, source[1].high.y);
        bottom + (middle - bottom) * (progress * 2.0).min(1.0)
    } else {
        mix(bottom, source[turn + 1].high.y)
    };
    add(
        guest,
        left,
        mix(source[1].high.y, source[1].low.y),
        split,
        source[1].high.y,
    );
    for id in 1..=turn {
        let cell = source[id];
        let next = source[(id + 1).min(turn)];
        let low = if id == turn {
            bottom
        } else {
            mix(cell.low.y, next.low.y)
        };
        let high = if id == turn {
            mix(cell.high.y, bottom)
        } else {
            mix(cell.high.y, next.high.y)
        };
        add(id, left, low, split, high);
    }
    add(turn, split, bottom, right, right_cut);
    for id in turn + 1..guest - 1 {
        add(
            id,
            split,
            mix(source[id].low.y, source[id + 1].low.y),
            right,
            mix(source[id].high.y, source[id + 1].high.y),
        );
    }
    add(
        guest - 1,
        split,
        mix(source[guest - 1].low.y, source[guest].low.y),
        right,
        source[guest].low.y,
    );
    let cap_x = mix(right, split);
    add(
        guest - 1,
        cap_x,
        source[guest].low.y,
        right,
        source[guest].high.y,
    );
    add(
        guest,
        split,
        if single_right {
            right_cut
        } else {
            source[guest].low.y
        },
        cap_x,
        source[guest].high.y,
    );
    pieces
}

#[cfg(test)]
#[path = "insert/tests.rs"]
mod tests;
