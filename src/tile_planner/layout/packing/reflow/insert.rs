#[path = "insert/cross.rs"]
pub(super) mod cross;
use glam::Vec2;

use super::{Layout, Tile, geometry, swap::Swap};
use crate::tile_planner::model::framing;

#[derive(Debug)]
pub(super) struct Insert {
    pub(super) source: Layout,
    pub(super) target: Layout,
    guest: usize,
    passed: Vec<usize>,
    boundaries: Vec<f32>,
    motion: Swap,
    gap: f32,
}

impl Insert {
    pub(super) fn plan(
        source: &Layout,
        guest: usize,
        passed: &[usize],
        gap: f32,
    ) -> Option<Self> {
        let group = |rectangles: &[Option<Tile>]| {
            geometry::rectangle_bounds(
                &passed.iter().map(|&id| rectangles[id]).collect::<Vec<_>>(),
            )
        };
        let gutter = group(&source.gutters)?;
        let glass = group(&source.tiles)?;
        let mut ordered = passed.to_vec();
        ordered.sort_by(|&a, &b| {
            source.gutters[a]
                .unwrap()
                .low
                .y
                .total_cmp(&source.gutters[b].unwrap().low.y)
        });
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
            gutters: vec![source.gutters[guest], Some(gutter)],
            tiles: vec![source.tiles[guest], Some(glass)],
            columns: Vec::new(),
        };
        let motion = Swap::exchange(&combined, &[[0, 1]], gap)?;
        let mut insert = Self {
            source: source.clone(),
            target: source.clone(),
            guest,
            passed: ordered,
            boundaries,
            motion,
            gap,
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

    pub(super) fn frame(&self, tick: usize) -> (Layout, Vec<(usize, Tile)>) {
        let combined = self.motion.sample(tick);
        let head = combined.tiles[1].unwrap();
        let raw_head = combined.gutters[1].unwrap();
        let mut layout = self.source.clone();
        layout.tiles[self.guest] = combined.tiles[0];
        layout.gutters[self.guest] = combined.gutters[0];
        let mut trails = Vec::new();
        let padding = self.gap / framing::VIEWPORT.y;
        let cuts: Vec<_> = self
            .boundaries
            .iter()
            .map(|&fraction| {
                raw_head.low.y + fraction * (raw_head.high.y - raw_head.low.y)
            })
            .collect();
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
    for piece in pieces {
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

pub(super) fn cross_candidate(source: &[Tile; 7], progress: f32) -> Vec<(usize, Tile)> {
    let split = source[0].high.x;
    let left = source[0].low.x;
    let right = source[6].high.x;
    let bottom = source[3].low.y;
    let reveal = (progress * 4.0).min(1.0);
    let left_cut = split - (split - left) * reveal;
    let right_cut = split + (right - split) * reveal;
    let mut pieces = vec![(0, source[0])];
    let mut add = |id, x0, y0, x1, y1| {
        if x1 > x0 && y1 > y0 {
            pieces.push((
                id,
                Tile {
                    low: Vec2::new(x0, y0),
                    high: Vec2::new(x1, y1),
                },
            ));
        }
    };
    let mix = |a: f32, b: f32| a + (b - a) * progress;
    add(
        6,
        left_cut,
        mix(source[1].high.y, source[1].low.y),
        split,
        source[1].high.y,
    );
    for id in 1..=3 {
        let cell = source[id];
        let next = source[(id + 1).min(3)];
        let low = if id == 3 {
            bottom
        } else {
            mix(cell.low.y, next.low.y)
        };
        let high = if id == 3 {
            mix(cell.high.y, bottom)
        } else {
            mix(cell.high.y, next.high.y)
        };
        add(id, left, cell.low.y, left_cut, cell.high.y);
        add(id, left_cut, low, split, high);
    }
    add(3, split, bottom, right_cut, mix(bottom, source[4].high.y));
    add(
        4,
        split,
        mix(source[4].low.y, source[5].low.y),
        right_cut,
        mix(source[4].high.y, source[5].high.y),
    );
    add(4, right_cut, source[4].low.y, right, source[4].high.y);
    add(
        5,
        split,
        mix(source[5].low.y, source[6].low.y),
        right_cut,
        source[6].low.y,
    );
    add(5, right_cut, source[5].low.y, right, source[5].high.y);
    let cap_x = mix(right, split);
    let cap_y = mix(source[6].low.y, source[6].high.y);
    add(5, cap_x, source[6].low.y, right, cap_y);
    add(6, split, source[6].low.y, cap_x, source[6].high.y);
    add(6, cap_x, cap_y, right, source[6].high.y);
    pieces
}

#[cfg(test)]
#[path = "insert/tests.rs"]
mod tests;
