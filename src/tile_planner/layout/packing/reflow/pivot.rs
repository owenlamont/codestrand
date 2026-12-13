//! Column open and close as half a within-column swap: the end tile of a column pivots
//! 90 degrees to stand beside the rest of the column, or back.
//!
//! In column-local coordinates the column spans `0..width` across and `0..height` along,
//! the guest sits at the far end (`y` up to `height`) and opens into the lane on the far
//! side (`x` from `lane`). The stacked members keep their order in the near lane.
//!
//! 1. Split: regions hold while every head narrows into its lane.
//! 2. Slide: the guest's lane edge rises through the far lane to the near end while its
//!    near-lane part retreats; each stacked member's near-lane boundary waits until the
//!    guest's edge has passed it, so every member stays one connected piece.
//!
//! A column close plays the same motion backwards.

use glam::DVec2;

use super::{
    Layout, Space, Tile,
    construct::{Builder, Motion},
    liquid::{Quad, eroded},
    swap::Rect,
};
use crate::tile_planner::timing::{Move, progress, split};

/// Maps world pixels to column-local ones and back, flipping either axis.
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    pub(super) origin: DVec2,
    pub(super) sign: DVec2,
}

impl Frame {
    pub(super) fn local(self, rect: Rect) -> Quad {
        let a = (rect.low - self.origin) * self.sign;
        let b = (rect.high - self.origin) * self.sign;
        Quad {
            x0: a.x.min(b.x),
            y0: a.y.min(b.y),
            x1: a.x.max(b.x),
            y1: a.y.max(b.y),
        }
    }

    pub(super) fn world(self, quad: Quad) -> Tile {
        let a = DVec2::new(quad.x0, quad.y0) * self.sign + self.origin;
        let b = DVec2::new(quad.x1, quad.y1) * self.sign + self.origin;
        Rect {
            low: a.min(b),
            high: a.max(b),
        }
        .tile()
    }
}

/// Each member's far boundary along the column when stacked and once open, from 0,
/// given each member's local cells; `None` unless the members tile the near lane in
/// order, `widths` wide stacked and open.
fn stacked_boundaries(
    members: &[usize],
    [stacked_width, open_width]: [f64; 2],
    cells: impl Fn(usize) -> Option<(Quad, Quad)>,
) -> Option<(Vec<f64>, Vec<f64>)> {
    let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
    let mut starts = vec![0.0];
    let mut ends = vec![0.0];
    for &id in members {
        let (from, to) = cells(id)?;
        if !near(from.y0, *starts.last()?)
            || !near(to.y0, *ends.last()?)
            || !near(from.x0, 0.0)
            || !near(from.x1, stacked_width)
            || !near(to.x0, 0.0)
            || !near(to.x1, open_width)
        {
            return None;
        }
        starts.push(from.y1);
        ends.push(to.y1);
    }
    Some((starts, ends))
}

#[derive(Debug)]
pub(super) struct Pivot {
    pub(super) guest: usize,
    /// The other members of the column, from the near end.
    members: Vec<usize>,
    /// Every participant, members then guest.
    affected: Vec<usize>,
    frame: Frame,
    width: f64,
    height: f64,
    /// Where the near lane meets the far lane once open.
    lane: f64,
    /// The members' boundaries along the column when stacked, from 0 to the guest's
    /// near edge.
    starts: Vec<f64>,
    /// The same boundaries once open, from 0 to `height`.
    ends: Vec<f64>,
    padding: f64,
    /// Ticks of the split and slide phases.
    spans: [usize; 2],
    /// Plays the open backwards, as a column close.
    closing: bool,
}

impl Pivot {
    /// The pivot between `stacked`, where `guest` ends its column, and `opened`, where it
    /// stands alone beside the rest of that column in the same footprint; played as a
    /// close when `closing`. `None` when the two layouts are not such a pair.
    pub(super) fn plan(
        stacked: &Layout,
        opened: &Layout,
        guest: usize,
        space: Space,
        closing: bool,
    ) -> Option<Self> {
        let column = stacked
            .columns
            .iter()
            .find(|column| column.members().any(|id| id == guest))?;
        let members: Vec<usize> = column.members().filter(|&id| id != guest).collect();
        if members.is_empty() {
            return None;
        }
        let cell =
            |layout: &Layout, id: usize| Some(Rect::from_tile(layout.gutters[id]?));
        let mut bounds = cell(stacked, guest)?;
        for &id in &members {
            let rect = cell(stacked, id)?;
            bounds.low = bounds.low.min(rect.low);
            bounds.high = bounds.high.max(rect.high);
        }
        let start = cell(stacked, guest)?;
        let end = cell(opened, guest)?;
        let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
        // The guest's end of the column is the far end; its side once open is the far side.
        let far_low_y = near(start.low.y, bounds.low.y);
        let far_low_x = near(end.low.x, bounds.low.x);
        let frame = Frame {
            origin: DVec2::new(
                if far_low_x {
                    bounds.high.x
                } else {
                    bounds.low.x
                },
                if far_low_y {
                    bounds.high.y
                } else {
                    bounds.low.y
                },
            ),
            sign: DVec2::new(
                if far_low_x { -1.0 } else { 1.0 },
                if far_low_y { -1.0 } else { 1.0 },
            ),
        };
        let size = bounds.high - bounds.low;
        let (width, height) = (size.x, size.y);
        let guest_start = frame.local(start);
        let guest_end = frame.local(end);
        if !near(guest_start.y1, height)
            || !near(guest_start.x0, 0.0)
            || !near(guest_start.x1, width)
            || !near(guest_end.x1, width)
            || !near(guest_end.y0, 0.0)
            || !near(guest_end.y1, height)
        {
            return None;
        }
        let lane = guest_end.x0;
        let mut members = members;
        members.sort_by(|&a, &b| {
            let y = |id| cell(stacked, id).map_or(0.0, |rect| frame.local(rect).y0);
            y(a).total_cmp(&y(b))
        });
        let local = |layout: &Layout, id: usize| Some(frame.local(cell(layout, id)?));
        let (starts, ends) = stacked_boundaries(&members, [width, lane], |id| {
            Some((local(stacked, id)?, local(opened, id)?))
        })?;
        if !near(*starts.last()?, guest_start.y0) || !near(*ends.last()?, height) {
            return None;
        }
        let mut affected = members.clone();
        affected.push(guest);
        let mut pivot = Self {
            guest,
            members,
            affected,
            frame,
            width,
            height,
            lane,
            starts,
            ends,
            padding: f64::from(space.gap) * 0.5,
            spans: [0; 2],
            closing,
        };
        let ticks = space.motion.speed.ticks(if closing {
            Move::ColumnClose
        } else {
            Move::ColumnOpen
        });
        #[expect(clippy::cast_possible_truncation, reason = "pixel travel fits f32")]
        let travels = [pivot.split_travel() as f32, pivot.slide_travel() as f32];
        pivot.spans = split(ticks, travels);
        Some(pivot)
    }

    /// The farthest any head edge moves while narrowing into its lane.
    fn split_travel(&self) -> f64 {
        (0..self.affected.len())
            .map(|index| self.whole(index).travel(self.lane_cell(index, 0.0)))
            .fold(0.0, f64::max)
    }

    /// The farthest any boundary moves while sliding.
    fn slide_travel(&self) -> f64 {
        let guest = *self.starts.last().expect("a guest edge");
        self.starts
            .iter()
            .zip(&self.ends)
            .map(|(a, b)| (b - a).abs())
            .fold(guest.max(self.height - guest), f64::max)
    }

    pub(super) fn duration(&self) -> usize {
        self.spans.iter().sum()
    }

    pub(super) fn closing(&self) -> bool {
        self.closing
    }

    pub(super) fn participants(&self) -> &[usize] {
        &self.affected
    }

    #[cfg(test)]
    pub(super) fn phase_ticks(&self) -> [usize; 2] {
        if self.closing {
            [self.spans[1], self.spans[0]]
        } else {
            self.spans
        }
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        let local = |id: &mut usize| {
            *id = members
                .binary_search(id)
                .expect("pivot participant retained");
        };
        local(&mut self.guest);
        self.members.iter_mut().for_each(local);
        self.affected.iter_mut().for_each(local);
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        super::buffer_bytes(&self.members)
            + super::buffer_bytes(&self.affected)
            + super::buffer_bytes(&self.starts)
            + super::buffer_bytes(&self.ends)
    }

    /// Participant `index`'s whole cell when stacked.
    fn whole(&self, index: usize) -> Quad {
        let (y0, y1) = if index < self.members.len() {
            (self.starts[index], self.starts[index + 1])
        } else {
            (*self.starts.last().expect("a guest edge"), self.height)
        };
        Quad {
            x0: 0.0,
            y0,
            x1: self.width,
            y1,
        }
    }

    /// Where the guest's edge in the far lane stands after `slide` of the slide.
    fn rising(&self, slide: f64) -> f64 {
        self.starts.last().expect("a guest edge") * (1.0 - slide)
    }

    /// Boundary `j` of the near lane after `slide`: still until the guest's far edge
    /// passes its stacked place, then straight to its open place.
    fn boundary(&self, j: usize, slide: f64) -> f64 {
        let (from, to) = (self.starts[j], self.ends[j]);
        let guest = *self.starts.last().expect("a guest edge");
        let release = if j + 1 == self.starts.len() {
            0.0
        } else {
            1.0 - from / guest
        };
        if slide <= release || release >= 1.0 {
            return from;
        }
        from + (to - from) * (slide - release) / (1.0 - release)
    }

    /// Participant `index`'s cell in its lane after `slide`: the part that holds its head.
    fn lane_cell(&self, index: usize, slide: f64) -> Quad {
        if index < self.members.len() {
            Quad {
                x0: 0.0,
                y0: self.boundary(index, slide),
                x1: self.lane,
                y1: self.boundary(index + 1, slide),
            }
        } else {
            Quad {
                x0: self.lane,
                y0: self
                    .rising(slide)
                    .min(*self.starts.last().expect("a guest edge")),
                x1: self.width,
                y1: self.height,
            }
        }
    }

    /// Participant `index`'s cells after `slide`: its lane cell, then its part of the
    /// other lane.
    fn regions(&self, index: usize, slide: f64) -> [Quad; 2] {
        let own = self.lane_cell(index, slide);
        let rising = self.rising(slide);
        let other = if index < self.members.len() {
            Quad {
                x0: self.lane,
                y0: self.starts[index],
                x1: self.width,
                y1: self.starts[index + 1].min(rising),
            }
        } else {
            Quad {
                x0: 0.0,
                y0: self.boundary(self.members.len(), slide),
                x1: self.lane,
                y1: self.height,
            }
        };
        [own, other]
    }

    /// Forward progress on `tick`: the split phase's progress, then the slide's.
    fn progress(&self, tick: usize) -> (f64, f64) {
        let tick = if self.closing {
            self.duration().saturating_sub(tick)
        } else {
            tick
        };
        let [split, slide] = self.spans;
        (
            f64::from(progress(tick, split)),
            f64::from(progress(tick.saturating_sub(split), slide)),
        )
    }

    /// Participant `index`'s head cell and every cell it holds on `tick`.
    fn cells(&self, index: usize, tick: usize) -> (Quad, Vec<Quad>) {
        let (split, slide) = self.progress(tick);
        let head = if slide > 0.0 {
            self.lane_cell(index, slide)
        } else {
            self.whole(index).lerp(self.lane_cell(index, 0.0), split)
        };
        let regions = if slide > 0.0 {
            self.regions(index, slide).to_vec()
        } else {
            vec![self.whole(index)]
        };
        (
            head,
            regions.into_iter().filter(|quad| quad.present()).collect(),
        )
    }

    /// Writes every participant's head and head cell into `layout`.
    pub(super) fn apply(&self, layout: &mut Layout, tick: usize) {
        for (index, &id) in self.affected.iter().enumerate() {
            let (head, _) = self.cells(index, tick);
            layout.gutters[id] = Some(self.frame.world(head));
            layout.tiles[id] = Some(self.frame.world(head.grown(-self.padding)));
        }
    }

    /// Each participant's glass outside its head.
    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        if tick == 0 || tick >= self.duration() {
            return Vec::new();
        }
        self.affected
            .iter()
            .enumerate()
            .flat_map(|(index, &id)| {
                let (head, regions) = self.cells(index, tick);
                let glass = head.grown(-self.padding);
                eroded(&regions, self.padding)
                    .into_iter()
                    .flat_map(move |part| part.minus(glass))
                    .map(move |tail| (id, self.frame.world(tail)))
                    .filter(|(_, tail)| tail.high.cmpgt(tail.low).all())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Every cell of every participant, for gutter cover.
    #[cfg(test)]
    pub(super) fn gutter_cells(&self, tick: usize) -> Vec<(Tile, glam::Vec2)> {
        #[expect(clippy::cast_possible_truncation, reason = "a gutter fits f32")]
        let gap = (2.0 * self.padding) as f32;
        let padding =
            glam::Vec2::splat(gap) / crate::tile_planner::model::framing::VIEWPORT;
        (0..self.affected.len())
            .flat_map(|index| self.cells(index, tick).1)
            .map(|quad| (self.frame.world(quad), padding))
            .collect()
    }
}

/// Moves the column widths that a resize right after a column pivot would set to before
/// the pivot, so the pivot lands on them and no edge turns back where the two meet. Row
/// cuts that resize also moves stay in a resize after the pivot: landing on them would
/// hold a member's boundary until the guest passes and then jump. Leaves both runs alone
/// unless `first` ends in a pivot and `second` starts with a resize between the same
/// columns.
pub(super) fn hoist_alignment(
    first: &mut Vec<Motion>,
    second: &mut Vec<Motion>,
    space: Space,
) {
    let (Some(Motion::Exchange(swap)), Some(Motion::Resize { after, .. })) =
        (first.last(), second.first())
    else {
        return;
    };
    let Some((guest, closing)) = swap.pivot_guest() else {
        return;
    };
    let (from, landed) = (swap.source(), swap.target());
    let filled = |layout: &Layout| -> Vec<Vec<usize>> {
        layout
            .columns
            .iter()
            .map(|column| column.members().collect::<Vec<_>>())
            .filter(|members| !members.is_empty())
            .collect()
    };
    if filled(landed) != filled(after) {
        return;
    }
    let builder = Builder::new(landed.clone(), space);
    let mut widened = landed.clone();
    for (id, (own, wanted)) in landed.gutters.iter().zip(&after.gutters).enumerate() {
        if let (Some(own), Some(wanted)) = (own, wanted) {
            let mut cell = Rect::from_tile(*own);
            let wanted = Rect::from_tile(*wanted);
            (cell.low.x, cell.high.x) = (wanted.low.x, wanted.high.x);
            builder.put(&mut widened, id, cell);
        }
    }
    let Some(motions) =
        widened_pivot(from, &widened, guest, closing, space, &swap.participants())
    else {
        return;
    };
    let rest = if widened.gutters == after.gutters {
        Vec::new()
    } else {
        let mut rest = Builder::new(widened, space);
        rest.resize(after.clone());
        rest.moves
    };
    first.pop();
    first.extend(motions);
    second.splice(0..1, rest);
}

/// A resize from `from` to the column edges of `after`, then the pivot of `guest` from
/// there onto `after`; `None` when the hoisted widths leave a title without room.
fn widened_pivot(
    from: &Layout,
    after: &Layout,
    guest: usize,
    closing: bool,
    space: Space,
    participants: &[usize],
) -> Option<Vec<Motion>> {
    let cell = |layout: &Layout, id: usize| Some(Rect::from_tile(layout.gutters[id]?));
    let span = |layout: &Layout, ids: &mut dyn Iterator<Item = usize>| {
        ids.filter_map(|id| cell(layout, id)).fold(
            None,
            |range: Option<(f64, f64)>, rect| {
                Some(range.map_or((rect.low.x, rect.high.x), |(low, high)| {
                    (low.min(rect.low.x), high.max(rect.high.x))
                }))
            },
        )
    };
    let members: Vec<usize> = participants
        .iter()
        .copied()
        .filter(|&id| id != guest)
        .collect();
    let (left, right) = span(after, &mut participants.iter().copied())?;
    let mut builder = Builder::new(from.clone(), space);
    let mut pre = from.clone();
    let place = |pre: &mut Layout, id: usize, (low, high): (f64, f64)| -> Option<()> {
        let mut rect = cell(from, id)?;
        (rect.low.x, rect.high.x) = (low, high);
        builder.put(pre, id, rect);
        Some(())
    };
    for id in (0..from.gutters.len()).filter(|id| !participants.contains(id)) {
        if from.gutters[id].is_some() {
            let rect = cell(after, id)?;
            place(&mut pre, id, (rect.low.x, rect.high.x))?;
        }
    }
    if closing {
        let stacked = span(from, &mut members.iter().copied())?;
        let alone = span(from, &mut std::iter::once(guest))?;
        let share =
            (stacked.1 - stacked.0) / (alone.1 - alone.0 + stacked.1 - stacked.0);
        let cut = if stacked.0 < alone.0 {
            left + (right - left) * share
        } else {
            right - (right - left) * share
        };
        let (rest, own) = if stacked.0 < alone.0 {
            ((left, cut), (cut, right))
        } else {
            ((cut, right), (left, cut))
        };
        for &id in &members {
            place(&mut pre, id, rest)?;
        }
        place(&mut pre, guest, own)?;
    } else {
        for &id in participants {
            place(&mut pre, id, (left, right))?;
        }
    }
    if (0..pre.tiles.len())
        .any(|id| pre.tiles[id].is_some_and(|tile| !pre.head_fits(id, tile)))
    {
        return None;
    }
    let pivot = super::swap::Swap::pivot(&pre, after, guest, space, closing)?;
    builder.resize(pre);
    builder.exchange(pivot);
    Some(builder.moves)
}
