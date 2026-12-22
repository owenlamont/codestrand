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
mod proof;
mod schedule;
mod search;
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

/// A slot its pose gave up, whose file may still wait in playback for its ray. The
/// file retreats to its directory, where it widens no outline.
#[derive(Clone, Copy, Debug)]
struct Ghost {
    site: usize,
    slot: usize,
    from: Vec2,
    to: Vec2,
}

#[derive(Clone, Debug)]
pub(super) struct Pose {
    cells: Box<[Cell]>,
    scale: f32,
    low: Vec2,
    high: Vec2,
}

impl Pose {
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

    /// This pose without the slots `keep` rejects, inside the same outline.
    fn pruned(
        &self,
        mut keep: impl FnMut(usize, usize) -> bool,
        ghosts: &mut Vec<Ghost>,
    ) -> Option<Self> {
        let before = ghosts.len();
        let cells = self
            .cells
            .iter()
            .enumerate()
            .map(|(site, cell)| {
                let files = cell.offsets.len();
                let (kept, dropped): (Vec<_>, Vec<_>) =
                    (0..files).partition(|&k| keep(site, cell.slots.index(k)));
                if dropped.is_empty() {
                    return cell.clone();
                }
                ghosts.extend(dropped.iter().map(|&k| Ghost {
                    site,
                    slot: cell.slots.index(k),
                    from: cell.offsets[k],
                    to: Vec2::ZERO,
                }));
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
        (ghosts.len() > before).then_some(Self { cells, ..*self })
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

    fn duration(&self, other: &Self) -> usize {
        self.span(other, &[])
    }

    /// The ticks a move takes when `ghosts` ride along.
    fn span(&self, other: &Self, ghosts: &[Ghost]) -> usize {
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
        for ghost in ghosts {
            farthest = farthest.max(travel(ghost.site, [ghost.from, ghost.to]));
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
    fn apply(
        &self,
        to: &Self,
        progress: f32,
        (ghosts, files): (&[Ghost], bool),
        layout: &mut Layout,
    ) {
        let eased = progress * progress * (3.0 - 2.0 * progress);
        for (site, (a, b)) in self.cells.iter().zip(&to.cells).enumerate() {
            let dir = &mut layout.dirs[a.id];
            // Fades run on while commits pause, so a directory may retire early.
            if !dir.live {
                continue;
            }
            layout.refitted.push((a.id, dir.position, dir.file_scale));
            dir.position = a.point.lerp(b.point, eased);
            // A pose keeps the scale it left with until it returns to its base's.
            dir.file_scale = self.scale + (to.scale - self.scale) * eased;
            if !files {
                continue;
            }
            let slots = (0..a.offsets.len()).map(|index| {
                (a.slots.index(index), a.offsets[index], b.offsets[index])
            });
            // A slot that a later file took belongs to the pose again.
            let ghosts = ghosts
                .iter()
                .filter(|ghost| {
                    ghost.site == site
                        && a.slots.position(a.offsets.len(), ghost.slot).is_err()
                })
                .map(|ghost| (ghost.slot, ghost.from, ghost.to));
            for (slot, from, end) in slots.chain(ghosts) {
                let Some(id) = dir.slots.get(slot).copied().flatten() else {
                    continue;
                };
                let file = layout.files.get_mut(&id).expect("live file");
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
        self.apply(self, 1.0, (&[], true), layout);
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
