//! Resize a settled tree without changing ownership, slot identity or branch order.
use super::{Packing, Tile, fit};
use crate::layout::{
    Dir, GLYPH_SCALE, Layout, MAX_ACCELERATION, MAX_SPEED, NODE_RADIUS, outline,
};
use glam::Vec2;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

mod balance;
#[cfg_attr(not(test), expect(dead_code, reason = "the epoch planner takes over"))]
mod history;
mod proof;
#[cfg_attr(not(test), expect(dead_code, reason = "the epoch planner takes over"))]
mod route;
mod schedule;
#[cfg(test)]
pub(crate) mod script;
mod search;
#[cfg_attr(not(test), expect(dead_code, reason = "the epoch planner takes over"))]
mod track;
pub(crate) use schedule::Survey;
pub(super) use schedule::Tracks;

const HALF: f32 = crate::theme::GLYPH_WIDTH * GLYPH_SCALE * 0.5;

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

    fn with(&self, files: usize, slot: usize) -> Self {
        if self.0.is_none() && slot == files {
            return Self(None);
        }
        let mut ids: Vec<_> = (0..files).map(|i| self.index(i)).collect();
        let at = ids.partition_point(|&id| id < slot);
        ids.insert(at, slot);
        Self(Some(ids.into()))
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Site {
    id: usize,
    point: Vec2,
    files: usize,
    slots: Slots,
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

#[derive(Clone, Debug)]
pub(super) struct Pose {
    cells: Box<[Cell]>,
    scale: f32,
    low: Vec2,
    high: Vec2,
}

impl Pose {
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
                let at = cell.slots.position(cell.offsets.len(), slot);
                cell.offsets[at.expect("a pose holds every slot it shows")]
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

    fn capture(layout: &Layout, sites: &[Site], scale: f32) -> Self {
        let cells = sites
            .iter()
            .map(|site| {
                let dir = layout.dir(site.id);
                let parent = dir.parent.map(|id| {
                    sites
                        .binary_search_by_key(&id, |s| s.id)
                        .expect("active parent")
                });
                Cell {
                    id: site.id,
                    parent,
                    point: site.point,
                    slots: site.slots.clone(),
                    offsets: (0..site.files)
                        .map(|k| dir.grid.offset(site.slots.index(k)))
                        .collect(),
                }
            })
            .collect();
        Self::new(cells, scale)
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

    /// The same sites with files `factor` times smaller.
    fn shrunk(&self, factor: f32) -> Self {
        Self::new(self.cells.clone(), self.scale / factor)
    }

    fn center(&self) -> Vec2 {
        self.low.midpoint(self.high)
    }

    /// The base at `sites` and `scale` over this pose's slots, including those since
    /// emptied.
    fn rebased(&self, layout: &Layout, sites: &[Site], scale: f32) -> Self {
        let cells = self
            .cells
            .iter()
            .zip(sites)
            .map(|(cell, site)| {
                debug_assert_eq!(cell.id, site.id);
                let grid = &layout.dir(cell.id).grid;
                Cell {
                    id: cell.id,
                    parent: cell.parent,
                    point: site.point,
                    slots: cell.slots.clone(),
                    offsets: (0..cell.offsets.len())
                        .map(|k| grid.offset(cell.slots.index(k)))
                        .collect(),
                }
            })
            .collect();
        Self::new(cells, scale)
    }

    /// These sites holding the slots of `other`: each file at its offset here, or
    /// at `other`'s where this pose has no such slot.
    fn like(&self, other: &Self) -> Self {
        let cells = self.cells.iter().zip(&other.cells).map(|(cell, wanted)| {
            debug_assert_eq!(cell.id, wanted.id);
            let offset = |k: usize| {
                let held = cell
                    .slots
                    .position(cell.offsets.len(), wanted.slots.index(k));
                held.map_or(wanted.offsets[k], |index| cell.offsets[index])
            };
            Cell {
                id: cell.id,
                parent: cell.parent,
                point: cell.point,
                slots: wanted.slots.clone(),
                offsets: (0..wanted.offsets.len()).map(offset).collect(),
            }
        });
        Self::new(cells.collect(), self.scale)
    }

    /// This pose without the slots `keep` rejects, inside the same outline.
    fn pruned(&self, mut keep: impl FnMut(usize, usize) -> bool) -> Option<Self> {
        let mut changed = false;
        let cells = self
            .cells
            .iter()
            .enumerate()
            .map(|(site, cell)| {
                let files = cell.offsets.len();
                let kept: Vec<_> = (0..files)
                    .filter(|&k| keep(site, cell.slots.index(k)))
                    .collect();
                if kept.len() == files {
                    return cell.clone();
                }
                changed = true;
                Cell {
                    id: cell.id,
                    parent: cell.parent,
                    point: cell.point,
                    slots: Slots(Some(
                        kept.iter().map(|&k| cell.slots.index(k)).collect(),
                    )),
                    offsets: kept.iter().map(|&k| cell.offsets[k]).collect(),
                }
            })
            .collect();
        changed.then_some(Self { cells, ..*self })
    }

    fn insert(&mut self, site: usize, slot: usize, offset: Vec2) {
        let cell = &mut self.cells[site];
        let files = cell.offsets.len();
        let at = cell
            .slots
            .position(files, slot)
            .expect_err("a slot the pose lacks");
        let mut offsets = std::mem::take(&mut cell.offsets).into_vec();
        offsets.insert(at, offset);
        cell.offsets = offsets.into();
        cell.slots = cell.slots.with(files, slot);
        let point = cell.point + offset * self.scale;
        self.low = self.low.min(point - HALF * self.scale);
        self.high = self.high.max(point + HALF * self.scale);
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
        usize::try_from(crate::model::Time::seconds(seconds).ticks(true))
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
            // A pose keeps the scale it left with until it returns to its base's.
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
    pub(super) fn settled(layout: &Layout) -> Self {
        let sites: Vec<_> = layout
            .dirs()
            .map(|(id, dir)| Site {
                id,
                point: dir.position,
                files: dir.files,
                slots: Slots::capture(dir),
            })
            .collect();
        Self::capture(layout, &sites, layout.dir(sites[0].id).file_scale)
    }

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
        let (a, b) = pose.outline(self.pad);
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
