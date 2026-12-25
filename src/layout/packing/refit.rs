//! Resize a settled tree without changing ownership, slot identity or branch order.
use super::{Packing, Tile, fit};
use crate::layout::{
    Dir, GLYPH_SCALE, Layout, MAX_ACCELERATION, MAX_SPEED, NODE_RADIUS,
};
use glam::Vec2;
use std::{sync::Arc, time::Instant};

mod epoch;
mod fold;
mod history;
mod proof;
mod route;
mod schedule;
#[cfg(test)]
pub(crate) mod script;
mod search;
mod track;
pub(crate) use history::Survey;
pub(super) use schedule::Tracks;

const HALF: f32 = crate::theme::GLYPH_WIDTH * GLYPH_SCALE * 0.5;

/// The low and high corners of what a repository shows.
type Room = (Vec2, Vec2);

// Only sparse cells need a map from occupied positions to logical slots.
#[derive(Clone, Debug, Default, PartialEq)]
struct Slots(Option<Arc<[usize]>>);

impl Slots {
    fn matches(&self, dir: &Dir) -> bool {
        match &self.0 {
            None => dir.slots.len() == dir.files,
            Some(ids) => {
                ids.len() == dir.files
                    && ids
                        .iter()
                        .all(|&id| dir.slots.get(id).is_some_and(Option::is_some))
            }
        }
    }

    fn capture(dir: &Dir) -> Self {
        if dir.slots.len() == dir.files {
            return Self::default();
        }
        Self(Some(
            dir.slots
                .iter()
                .enumerate()
                .filter_map(|(i, slot)| slot.map(|_| i))
                .collect(),
        ))
    }

    /// The slots `ids`, in order.
    fn listed(ids: &[usize]) -> Self {
        let sparse = ids.last().is_some_and(|&last| last + 1 != ids.len());
        Self(sparse.then(|| ids.into()))
    }

    fn index(&self, i: usize) -> usize {
        self.0.as_ref().map_or(i, |ids| ids[i])
    }

    /// Where `slot` sits among `files` covered slots, or where it would be inserted.
    fn position(&self, files: usize, slot: usize) -> Result<usize, usize> {
        match &self.0 {
            None if slot < files => Ok(slot),
            None => Err(files),
            Some(ids) => ids.binary_search(&slot),
        }
    }
}

#[derive(Clone, Debug)]
struct Cell {
    id: usize,
    parent: Option<usize>,
    point: Vec2,
    slots: Slots,
    // One offset per occupied slot, in logical slot order.
    offsets: Box<[Vec2]>,
}

impl Cell {
    fn offset(&self, slot: usize) -> Option<Vec2> {
        let index = self.slots.position(self.offsets.len(), slot).ok()?;
        Some(self.offsets[index])
    }
}

#[derive(Clone, Debug)]
pub(super) struct Pose {
    cells: Box<[Cell]>,
    scale: f32,
    low: Vec2,
    high: Vec2,
}

impl Pose {
    fn holds(&self, roster: &history::Roster) -> bool {
        roster.0.iter().all(|(dir, slots)| {
            let index = self.cells.binary_search_by_key(dir, |cell| cell.id);
            index.is_ok_and(|index| {
                let cell = &self.cells[index];
                slots.iter().all(|&slot| cell.offset(slot).is_some())
            })
        })
    }

    fn bytes(&self) -> u128 {
        let cell = |cell: &Cell| {
            let ids = cell.slots.0.as_ref().map_or(0, |ids| size_of_val(&**ids));
            size_of::<Cell>() + size_of_val(&*cell.offsets) + ids
        };
        (size_of::<Self>() + self.cells.iter().map(cell).sum::<usize>()) as u128
    }

    /// The directories and slots `roster` names, all of which this pose holds.
    fn restricted(&self, roster: &history::Roster) -> Self {
        let place = |dir: usize| {
            roster
                .0
                .binary_search_by_key(&dir, |row| row.0)
                .expect("a shown directory's parent")
        };
        let cells = roster.0.iter().map(|(dir, slots)| {
            let index = self
                .cells
                .binary_search_by_key(dir, |cell| cell.id)
                .expect("a pose holds every directory it shows");
            let cell = &self.cells[index];
            let offset = |&slot: &usize| {
                cell.offset(slot).expect("a pose holds every slot it shows")
            };
            Cell {
                id: cell.id,
                parent: cell.parent.map(|parent| place(self.cells[parent].id)),
                point: cell.point,
                slots: Slots::listed(slots),
                offsets: slots.iter().map(offset).collect(),
            }
        });
        Self::new(cells.collect(), self.scale)
    }

    fn new(cells: Box<[Cell]>, scale: f32) -> Self {
        let mut low = Vec2::splat(f32::INFINITY);
        let mut high = -low;
        let radius = NODE_RADIUS * scale;
        for cell in &cells {
            low = low.min(cell.point - radius);
            high = high.max(cell.point + radius);
            for &offset in &cell.offsets {
                let point = cell.point + offset * scale;
                low = low.min(point - HALF * scale);
                high = high.max(point + HALF * scale);
            }
        }
        Self {
            cells,
            scale,
            low,
            high,
        }
    }

    fn center(&self) -> Vec2 {
        self.low.midpoint(self.high)
    }

    /// The ticks a move to `other` takes.
    fn span(&self, other: &Self) -> usize {
        let mut farthest = 0.0_f32;
        let travel = |site: usize, [p, q]: [Vec2; 2]| {
            let delta = self.cells[site].point - other.cells[site].point;
            (delta + p * self.scale - q * other.scale).length_squared()
        };
        for (site, (a, b)) in self.cells.iter().zip(&other.cells).enumerate() {
            farthest = farthest.max(travel(site, [Vec2::ZERO; 2]));
            for (&p, &q) in a.offsets.iter().zip(&b.offsets) {
                farthest = farthest.max(travel(site, [p, q]));
            }
        }
        let length = farthest.sqrt();
        if length == 0.0 {
            return 0;
        }
        // A shared smoothstep keeps every point on its certified segment.
        let seconds = (1.5 * length / MAX_SPEED)
            .max((6.0 * length / MAX_ACCELERATION).sqrt())
            .max(crate::layout::slot_duration(0.0));
        usize::try_from((crate::model::Time::ZERO + seconds).ticks(true))
            .expect("bounded refit")
    }

    /// Shows the pose `progress` of the way to `to`; `files` false moves only
    /// directories, for a replay that holds its files.
    fn apply(&self, to: &Self, progress: f32, files: bool, layout: &mut Layout) {
        let eased = progress * progress * (3.0 - 2.0 * progress);
        for (a, b) in self.cells.iter().zip(&to.cells) {
            // A directory's last frame sweeps to the tick that releases it, so its pose
            // still places it then.
            let dir = &mut layout.dirs[a.id];
            layout.refitted.push((a.id, dir.position, dir.file_scale));
            dir.position = a.point.lerp(b.point, eased);
            dir.file_scale = self.scale + (to.scale - self.scale) * eased;
            if !files {
                continue;
            }
            for (slot, id) in dir.slots.iter().enumerate() {
                let Some(id) = id else { continue };
                let index = a.slots.position(a.offsets.len(), slot);
                debug_assert!(index.is_ok(), "directory {} slot {slot}", a.id);
                let Ok(index) = index else { continue };
                let (from, end) = (a.offsets[index], b.offsets[index]);
                let file = layout.files.get_mut(id).expect("live file");
                file.slot_offset = end;
                file.previous_slot =
                    (progress < 1.0 && from != end).then_some((from, progress));
                // Certified paths are straight, also where the scale changes.
                let offset = (from * self.scale).lerp(end * to.scale, eased);
                file.position = dir.position + offset;
            }
        }
    }

    fn outline(&self, pad: Vec2) -> (Vec2, Vec2) {
        let mut low = self.low;
        let mut high = self.high;
        for cell in &self.cells {
            for &o in &cell.offsets {
                let pt = cell.point + o * self.scale;
                low = low.min(pt - pad * self.scale);
                high = high.max(pt + pad * self.scale);
            }
        }
        (low, high)
    }
}

#[cfg(test)]
impl Pose {
    pub(super) fn show(&self, layout: &mut Layout) {
        layout.remove_offsets();
        layout.restore_refits();
        self.apply(self, 1.0, true, layout);
    }
}

#[derive(Clone, Copy)]
struct Target {
    tile: Tile,
    rotated: bool,
    pad: Vec2,
    height: f32,
}

impl Target {
    fn padding(geometry: crate::theme::Geometry) -> Vec2 {
        let bound = geometry.file_max.max(-geometry.file_min);
        Vec2::new(bound.x, bound.z) * GLYPH_SCALE
    }

    fn new(
        tile: Tile,
        rotated: bool,
        geometry: crate::theme::Geometry,
        height: f32,
    ) -> Self {
        Self {
            tile,
            rotated,
            pad: Self::padding(geometry),
            height,
        }
    }

    fn size(self) -> Vec2 {
        let size = self.tile.usable().pixels();
        if self.rotated {
            size.perp().abs()
        } else {
            size
        }
    }
    fn ceiling(self) -> f32 {
        fit::inset(self.tile.usable(), f32::INFINITY)
    }

    /// The size of `pose`'s file glyphs on the tile.
    fn glyph(self, pose: &Pose) -> f32 {
        self.score(pose) * pose.scale
    }

    fn score(self, pose: &Pose) -> f32 {
        self.fit(pose.outline(self.pad))
    }

    /// The scale that fits `room` to the tile.
    fn fit(self, (a, b): Room) -> f32 {
        let axis = |p: Vec2| if self.rotated { p.perp() } else { p };
        fit::anchored_scale(
            self.tile.usable(),
            &[axis(a), axis(b)],
            self.height,
            Vec2::splat(0.5),
        )
        .1
    }
}
