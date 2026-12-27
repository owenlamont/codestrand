//! Draws each repository's tree for its tile and moves it from drawing to drawing.
use super::{Packing, Tile, fit};
use crate::layout::{
    Dir, Drawn, GLYPH_SCALE, Layout, NODE_RADIUS, NOWHERE, Pace, reaching,
};
use glam::Vec2;
use std::sync::Arc;

mod epoch;
mod flight;
mod history;
mod schedule;
#[cfg(test)]
pub(crate) mod script;
mod seats;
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

    /// The most that its files travel round it to `to`, at these file scales.
    fn swing(&self, to: &Self, [from, until]: [f32; 2]) -> f32 {
        let files = self.offsets.iter().zip(&to.offsets);
        let ways = files.map(|(&p, &q)| (p * from).distance(q * until));
        ways.fold(0.0, f32::max)
    }
}

#[derive(Clone, Debug)]
pub(in crate::layout) struct Pose {
    cells: Box<[Cell]>,
    scale: f32,
    low: Vec2,
    high: Vec2,
}

impl Pose {
    fn bytes(&self) -> u128 {
        let cell = |cell: &Cell| {
            let ids = cell.slots.0.as_ref().map_or(0, |ids| size_of_val(&**ids));
            size_of::<Cell>() + size_of_val(&*cell.offsets) + ids
        };
        (size_of::<Self>() + self.cells.iter().map(cell).sum::<usize>()) as u128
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

    /// This pose with its files and the ways between them larger by `factor`.
    fn resized(&self, factor: f32) -> Self {
        let mut cells = self.cells.clone();
        for cell in &mut cells {
            cell.point *= factor;
        }
        Self::new(cells, self.scale * factor)
    }

    /// `to` moved and resized so that both take as much room. A tile enlarges a pose only
    /// so far, so a smaller scale would shrink files that reach the largest size there,
    /// and a larger one would let them pass it.
    fn matched(&self, to: &Self, target: Target) -> Self {
        let [(a, b), (c, d)] = [self, to].map(|pose| pose.outline(target.pad));
        let filled = target.score(to) / fit::inset(target.tile.usable(), f32::INFINITY);
        let factor = ((b - a) / (d - c)).element_product().sqrt();
        let factor = factor.min(filled.recip()).max(filled);
        let mut to = to.resized(factor);
        let shift = a.midpoint(b) - c.midpoint(d) * factor;
        for cell in &mut to.cells {
            cell.point += shift;
        }
        (to.low, to.high) = (to.low + shift, to.high + shift);
        to
    }

    /// This pose half a turn round its middle, with files upright.
    fn turned_over(&self) -> Self {
        let mut cells = self.cells.clone();
        for cell in &mut cells {
            cell.point = self.low + self.high - cell.point;
            for offset in &mut cell.offsets {
                *offset = -*offset;
            }
        }
        Self::new(cells, self.scale)
    }

    /// How fast anything may go between this pose and `to`.
    fn pace(&self, to: &Self) -> Pace {
        let side = |pose: &Self| (pose.high - pose.low).max_element();
        Pace::across(side(self).max(side(to)))
    }

    /// How far anything travels to `to`, which holds the same, by straight ways.
    #[cfg(test)]
    fn widest(&self, to: &Self) -> f32 {
        let cells = self.cells.iter().zip(&to.cells);
        let ways = cells.map(|(a, b)| {
            a.point.distance(b.point) + a.swing(b, [self.scale, to.scale])
        });
        ways.fold(0.0, f32::max)
    }

    fn cell(&self, id: usize) -> Option<&Cell> {
        let index = self.cells.binary_search_by_key(&id, |cell| cell.id).ok()?;
        Some(&self.cells[index])
    }

    /// How far the directory that travels farthest to `to` goes.
    fn farthest(&self, to: &Self) -> f32 {
        let ways = to
            .cells
            .iter()
            .filter_map(|cell| Some(self.cell(cell.id)?.point.distance(cell.point)));
        ways.fold(0.0, f32::max)
    }

    /// Everything that `to` holds where it stands here, and the rest where it stands
    /// there.
    fn joined(&self, to: &Self) -> Self {
        let cells = to.cells.iter().map(|cell| {
            let held = self.cell(cell.id);
            let offset = |(k, &end): (usize, &Vec2)| {
                let known = held.and_then(|held| held.offset(cell.slots.index(k)));
                known.unwrap_or(end * to.scale / self.scale)
            };
            Cell {
                point: held.map_or(cell.point, |held| held.point),
                offsets: cell.offsets.iter().enumerate().map(offset).collect(),
                ..cell.clone()
            }
        });
        Self::new(cells.collect(), self.scale)
    }

    /// This pose with all else that `shown` names riding along from where `held` has it,
    /// for what goes before the move there lands.
    fn carrying(&self, held: &Self, shown: &history::Roster) -> Self {
        let mut cells: Vec<Cell> = Vec::with_capacity(shown.0.len());
        for (id, slots) in &shown.0 {
            let (here, there) = (self.cell(*id), held.cell(*id));
            let known = here.or(there).expect("a directory shown before or after");
            let parent = here.or(there).and_then(|cell| {
                let from = if here.is_some() { self } else { held };
                Some(from.cells[cell.parent?].id)
            });
            let parent = parent.map(|parent| {
                let index = cells.binary_search_by_key(&parent, |cell| cell.id);
                index.expect("a shown directory's parent")
            });
            // One that goes keeps its way from its parent.
            let point = match (here, parent) {
                (None, Some(parent)) => {
                    let before = held.cell(cells[parent].id);
                    let before = before.expect("a parent shown as long");
                    cells[parent].point + known.point - before.point
                }
                _ => known.point,
            };
            let offsets = slots.iter().map(|&slot| {
                let offset = here.and_then(|cell| cell.offset(slot));
                // Among larger files, what goes keeps its place.
                let place = |p| p * held.scale / self.scale;
                let offset = offset.or_else(|| there?.offset(slot).map(place));
                offset.expect("a file shown before or after")
            });
            cells.push(Cell {
                id: *id,
                parent,
                point,
                offsets: offsets.collect(),
                slots: Slots::listed(slots),
            });
        }
        Self::new(cells.into(), self.scale)
    }

    /// Shows the pose `progress` of the way to `to`, each directory on its own flight if
    /// it has one; `files` false moves only directories, for a replay that holds its
    /// files.
    fn show_between(
        self: &Arc<Self>,
        to: &Arc<Self>,
        flights: Option<&[flight::Flight]>,
        progress: f32,
        files: bool,
        layout: &mut Layout,
    ) {
        // A rest shows one drawing exactly, so its files can stay as they are.
        let rests = Arc::ptr_eq(self, to);
        let progress = if rests { 1.0 } else { progress };
        let scale = self.scale + (to.scale - self.scale) * flight::ease(progress);
        layout.posed |= files;
        for (i, (a, b)) in self.cells.iter().zip(&to.cells).enumerate() {
            let own = flights.map_or(progress, |flights| flights[i].local(progress));
            let via = flights.map_or(a.point.midpoint(b.point), |f| f[i].via);
            let eased = flight::ease(own);
            // A directory's last frame sweeps to the tick that releases it, so its pose
            // still places it then.
            let dir = &mut layout.dirs[a.id];
            layout.refitted.push((a.id, dir.position, dir.file_scale));
            dir.position = flight::bend(a.point, via, b.point, eased);
            dir.file_scale = scale;
            if !files {
                continue;
            }
            if let Some(drawn) = &mut dir.drawn
                && drawn
                    .rest
                    .as_ref()
                    .is_some_and(|rest| Arc::ptr_eq(rest, self))
            {
                drawn.shown = true;
                continue;
            }
            let mut reach = NOWHERE;
            for (slot, id) in dir.slots.iter().enumerate() {
                let Some(id) = id else { continue };
                let index = a.slots.position(a.offsets.len(), slot);
                debug_assert!(index.is_ok(), "directory {} slot {slot}", a.id);
                let Ok(index) = index else { continue };
                // Files go straight, however far their size has come.
                let from = a.offsets[index] * (self.scale / scale);
                let end = b.offsets[index] * (to.scale / scale);
                let file = layout.files.get_mut(id).expect("live file");
                file.slot_offset = end;
                file.previous_slot = (own < 1.0 && from != end).then_some((from, own));
                file.position = dir.position + from.lerp(end, eased) * scale;
                reach = reaching(reach, file.offset());
            }
            dir.drawn = Some(Drawn {
                rest: rests.then(|| self.clone()),
                reach,
                shown: true,
            });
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
        let pose = Arc::new(self.clone());
        pose.show_between(&pose, None, 1.0, true, layout);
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
