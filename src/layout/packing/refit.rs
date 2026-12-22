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

    fn duration(&self, other: &Self) -> usize {
        let mut farthest = 0.0_f32;
        for (a, b) in self.cells.iter().zip(&other.cells) {
            let delta = a.point - b.point;
            farthest = farthest.max(delta.length_squared());
            for (&p, &q) in a.offsets.iter().zip(&b.offsets) {
                farthest =
                    farthest.max((delta + (p - q) * self.scale).length_squared());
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

    fn apply(&self, to: &Self, progress: f32, layout: &mut Layout) {
        let eased = progress * progress * (3.0 - 2.0 * progress);
        for (a, b) in self.cells.iter().zip(&to.cells) {
            let dir = &mut layout.dirs[a.id];
            layout.refitted.push((a.id, dir.position));
            dir.position = a.point.lerp(b.point, eased);
            for (index, id) in dir.slots.iter().flatten().enumerate() {
                let file = layout.files.get_mut(id).expect("live file");
                let from = a.offsets[index];
                let end = b.offsets[index];
                file.slot_offset = end;
                file.previous_slot =
                    (progress < 1.0 && from != end).then_some((from, progress));
                file.position = dir.position + file.offset() * dir.file_scale;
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

    pub(super) fn resize(
        &self,
        current: &Self,
        layout: &mut Layout,
        tile: Tile,
    ) -> Self {
        layout.remove_offsets();
        layout.restore_refits();
        let geometry = crate::theme::Theme::neon().geometry();
        let target = Target::new(tile, false, geometry, geometry.file_max.y);
        let search = search::Search {
            offsets: &[],
            layout,
            base: self,
            current,
            target,
            deadline: Some(Instant::now() + Duration::from_millis(40)),
        };
        let mut best = search
            .improve(|_| true)
            .0
            .unwrap_or_else(|| current.clone());
        if std::ptr::eq(self, current)
            && self.cells.len() > 1
            && let Some(route) = search.quiet(target.score(&best), usize::MAX)
        {
            best = route.end;
        }
        current.apply(&best, 1.0, layout);
        best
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
