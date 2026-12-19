//! A transfer across a column seam as a slide: the guest keeps its height and slides
//! sideways from the end of one column into the matching end of the next, taking the
//! destination's width as it crosses.
//!
//! In seam-local coordinates the seam is at `x = 0`, the source column spans
//! `-source..0` and the destination `0..destination`, and the guest's band is
//! `0..height` along both columns from the end the transfer uses.
//!
//! 1. Give way: the destination's end tile shrinks its head out of the band.
//! 2. Slide: the guest crosses the seam, each edge moving one way only; the source's end
//!    tile takes the band behind it while the destination's end tile gives the band up
//!    ahead of it.
//! 3. Fill: the source's end tile grows its head into the band.

use super::{
    Layout, Space, Tile,
    liquid::{Quad, eroded},
    pivot::Frame,
    swap::Rect,
};
use crate::tile_planner::timing::{Move, progress, split};

#[derive(Debug)]
pub(super) struct Slide {
    pub(super) guest: usize,
    /// The source tile that fills in behind the guest.
    filler: usize,
    /// The destination tile that gives way ahead of it.
    yielder: usize,
    affected: [usize; 3],
    frame: Frame,
    shape: Shape,
    /// The shape the slide grows into when it also carries the share resize after it,
    /// and the farthest that resize moves an edge on each axis, in pixels.
    end: Option<(Shape, glam::DVec2)>,
    padding: f64,
    /// Ticks of the give-way, slide and fill phases.
    spans: [usize; 3],
}

/// The seam and the participants' extents in seam-local coordinates.
#[derive(Clone, Copy, Debug)]
struct Shape {
    /// The seam's world position across the columns.
    seam: f64,
    /// The source and destination column widths.
    source: f64,
    destination: f64,
    /// The guest's extent along the columns.
    band: f64,
    /// The far edges of the filler and the yielder along their columns.
    filler_far: f64,
    yielder_far: f64,
}

impl Shape {
    /// This shape with each edge moved up to `reach` pixels towards its place in `to`,
    /// as a resize moves edges; `toward` is the slide's direction across the seam.
    fn eased(self, to: Self, reach: glam::DVec2, toward: f64) -> Self {
        let ease = |a: f64, b: f64, reach: f64| a + (b - a).clamp(-reach, reach);
        let seam = ease(self.seam, to.seam, reach.x);
        let far =
            |shape: Self, width: f64, side: f64| shape.seam + side * toward * width;
        let source_far = ease(
            far(self, self.source, -1.0),
            far(to, to.source, -1.0),
            reach.x,
        );
        let destination_far = ease(
            far(self, self.destination, 1.0),
            far(to, to.destination, 1.0),
            reach.x,
        );
        Self {
            seam,
            source: (seam - source_far) * toward,
            destination: (destination_far - seam) * toward,
            band: ease(self.band, to.band, reach.y),
            filler_far: ease(self.filler_far, to.filler_far, reach.y),
            yielder_far: ease(self.yielder_far, to.yielder_far, reach.y),
        }
    }
}

impl Slide {
    /// The slide of `guest` from `from` to `target`, or `None` when `target` is not
    /// `from` with the guest slid into the next column and its neighbours resized.
    pub(super) fn plan(
        from: &Layout,
        target: &Layout,
        guest: usize,
        space: Space,
    ) -> Option<Self> {
        let cell =
            |layout: &Layout, id: usize| Some(Rect::from_tile(layout.gutters[id]?));
        let column_of = |layout: &Layout, id: usize| {
            layout
                .columns
                .iter()
                .position(|column| column.members().any(|member| member == id))
        };
        let (start, end) = (cell(from, guest)?, cell(target, guest)?);
        let rightward = end.low.x > start.low.x;
        let at_high_end = (start.high.y - end.high.y).abs() < 1e-3
            && from.columns[column_of(from, guest)?]
                .members()
                .filter_map(|id| cell(from, id))
                .all(|rect| rect.high.y <= start.high.y + 1e-3);
        let frame = Frame {
            origin: glam::DVec2::new(
                if rightward { start.high.x } else { start.low.x },
                if at_high_end {
                    start.high.y
                } else {
                    start.low.y
                },
            ),
            sign: glam::DVec2::new(
                if rightward { 1.0 } else { -1.0 },
                if at_high_end { -1.0 } else { 1.0 },
            ),
        };
        let neighbour = |layout: &Layout, column: usize, edge: f64| {
            layout.columns[column].members().find(|&id| {
                cell(layout, id)
                    .is_some_and(|rect| (frame.local(rect).y0 - edge).abs() < 1e-3)
            })
        };
        let source = column_of(from, guest)?;
        let destination = column_of(target, guest)?;
        let guest_local = frame.local(start);
        let band = guest_local.y1;
        let width = -guest_local.x0;
        let reach = frame.local(end).x1;
        let filler = neighbour(from, source, band)?;
        let yielder = neighbour(from, destination, 0.0)?;
        let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
        let expect = |rect: Rect, x0: f64, x1: f64, y0: f64, y1: f64| {
            let quad = frame.local(rect);
            near(quad.x0, x0)
                && near(quad.x1, x1)
                && near(quad.y0, y0)
                && near(quad.y1, y1)
        };
        let filler_far = frame.local(cell(from, filler)?).y1;
        let yielder_far = frame.local(cell(from, yielder)?).y1;
        let shapes_match = near(guest_local.x1, 0.0)
            && near(guest_local.y0, 0.0)
            && expect(end, 0.0, reach, 0.0, band)
            && expect(cell(from, filler)?, -width, 0.0, band, filler_far)
            && expect(cell(target, filler)?, -width, 0.0, 0.0, filler_far)
            && expect(cell(from, yielder)?, 0.0, reach, 0.0, yielder_far)
            && expect(cell(target, yielder)?, 0.0, reach, band, yielder_far);
        let others_hold = (0..from.gutters.len())
            .filter(|&id| ![guest, filler, yielder].contains(&id))
            .all(|id| from.gutters[id] == target.gutters[id]);
        if !shapes_match || !others_hold {
            return None;
        }
        let mut slide = Self {
            guest,
            filler,
            yielder,
            affected: [guest, filler, yielder],
            frame,
            shape: Shape {
                seam: frame.origin.x,
                source: width,
                destination: reach,
                band,
                filler_far,
                yielder_far,
            },
            end: None,
            padding: f64::from(space.gap) * 0.5,
            spans: [0; 3],
        };
        #[expect(clippy::cast_possible_truncation, reason = "pixel travel fits f32")]
        let travels = [band as f32, width.max(reach) as f32, band as f32];
        slide.spans = split(space.motion.speed.ticks(Move::Transfer), travels);
        Some(slide)
    }

    pub(super) fn duration(&self) -> usize {
        self.spans.iter().sum()
    }

    /// This slide carrying on into `target`, a share resize of its own end, so its
    /// participants land straight in their resized cells; `None` when their cells in
    /// `target` are not this slide's arrangement.
    pub(super) fn retargeted(
        &self,
        target: &Layout,
        reach: glam::Vec2,
    ) -> Option<Self> {
        let cell = |id: usize| Some(Rect::from_tile(target.gutters[id]?));
        let seam = if self.frame.sign.x > 0.0 {
            cell(self.filler)?.high.x
        } else {
            cell(self.filler)?.low.x
        };
        let frame = Frame {
            origin: glam::DVec2::new(seam, self.frame.origin.y),
            sign: self.frame.sign,
        };
        let [guest, filler, yielder] = [self.guest, self.filler, self.yielder]
            .map(|id| cell(id).map(|rect| frame.local(rect)));
        let (guest, filler, yielder) = (guest?, filler?, yielder?);
        let end = Shape {
            seam,
            source: -filler.x0,
            destination: guest.x1,
            band: guest.y1,
            filler_far: filler.y1,
            yielder_far: yielder.y1,
        };
        let pixels = crate::tile_planner::model::framing::VIEWPORT.as_dvec2() * 0.5;
        let mut slide = Self {
            end: Some((end, reach.as_dvec2() * pixels)),
            spans: self.spans,
            ..*self
        };
        let landed = [0, 1, 2].map(|index| slide.cells_at([1.0; 3], index).0);
        let near = |a: Quad, b: Quad| {
            [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1]
                .iter()
                .all(|d| d.abs() < 1e-3)
        };
        if !near(landed[0], guest)
            || !near(landed[1], filler)
            || !near(landed[2], yielder)
        {
            return None;
        }
        let ends = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 1.0, 1.0],
        ];
        let pixels = crate::tile_planner::model::framing::VIEWPORT * 0.5;
        let far = reach.as_dvec2() * pixels.as_dvec2();
        // Every other tile resizes too; an eased drift peaks at 1.5 times its mean speed.
        #[expect(clippy::cast_possible_truncation, reason = "pixel travel fits f32")]
        let drifted = |from: [f64; 3], to: [f64; 3]| {
            let [a, b] = [Self::drift(from), Self::drift(to)];
            (1.5 * ((b[0] - a[0]).abs() * far.x).max((b[1] - a[1]).abs() * far.y))
                as f32
        };
        let travels: [f32; 3] = std::array::from_fn(|phase| {
            (0..3)
                .map(|index| {
                    let (a, _) = slide.cells_at(ends[phase], index);
                    let (b, _) = slide.cells_at(ends[phase + 1], index);
                    let (a, b) = (
                        slide.world_at(ends[phase], a),
                        slide.world_at(ends[phase + 1], b),
                    );
                    ((a.low - b.low).abs().max((a.high - b.high).abs()) * pixels)
                        .max_element()
                })
                .fold(drifted(ends[phase], ends[phase + 1]), f32::max)
        });
        slide.spans = split(self.duration(), travels);
        Some(slide)
    }

    /// How far a retargeted slide has resized everything towards its end on `tick`,
    /// across and along the columns; `None` for a slide that keeps its sizes.
    pub(super) fn drift_at(&self, tick: usize) -> Option<glam::Vec2> {
        self.end?;
        let [x, y] = Self::drift(self.progress(tick));
        #[expect(clippy::cast_possible_truncation, reason = "a fraction fits f32")]
        Some(glam::Vec2::new(x as f32, y as f32))
    }

    /// Across the columns the shape resizes while the guest slides and along them while
    /// the filler fills in, the phases whose heads move that way, eased in and out so
    /// each starts and ends at rest.
    fn drift([_, slide, fill]: [f64; 3]) -> [f64; 2] {
        let ease = |t: f64| t * t * (3.0 - 2.0 * t);
        [ease(slide), ease(fill)]
    }

    pub(super) fn participants(&self) -> &[usize] {
        &self.affected
    }

    #[cfg(test)]
    pub(super) fn phase_ticks(&self) -> [usize; 3] {
        self.spans
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        let local = |id: &mut usize| {
            *id = members
                .binary_search(id)
                .expect("slide participant retained");
        };
        local(&mut self.guest);
        local(&mut self.filler);
        local(&mut self.yielder);
        self.affected.iter_mut().for_each(local);
    }

    /// Progress through the give-way, slide and fill phases on `tick`.
    fn progress(&self, tick: usize) -> [f64; 3] {
        let mut elapsed = tick;
        self.spans.map(|span| {
            let phase = f64::from(progress(elapsed, span));
            elapsed = elapsed.saturating_sub(span);
            phase
        })
    }

    /// The shape and frame at phase progress `progress`.
    fn shaped(&self, progress: [f64; 3]) -> (Shape, Frame) {
        let Some((end, reach)) = self.end else {
            return (self.shape, self.frame);
        };
        let [across, along] = Self::drift(progress);
        let shape = self.shape.eased(
            end,
            reach * glam::DVec2::new(across, along),
            self.frame.sign.x,
        );
        let frame = Frame {
            origin: glam::DVec2::new(shape.seam, self.frame.origin.y),
            sign: self.frame.sign,
        };
        (shape, frame)
    }

    fn world_at(&self, progress: [f64; 3], quad: Quad) -> Tile {
        self.shaped(progress).1.world(quad)
    }

    /// The head cell and every cell of participant `index` on `tick`.
    fn cells(&self, index: usize, tick: usize) -> (Quad, Vec<Quad>) {
        self.cells_at(self.progress(tick), index)
    }

    /// The head cell and every cell of participant `index` at phase progress
    /// `progress`, in the frame of that moment.
    fn cells_at(&self, progress: [f64; 3], index: usize) -> (Quad, Vec<Quad>) {
        let [give, slide, fill] = progress;
        let (shape, _) = self.shaped(progress);
        let quad = |x0, y0, x1, y1| Quad { x0, y0, x1, y1 };
        let (source, destination) = (shape.source, shape.destination);
        let (band, filler_far, yielder_far) =
            (shape.band, shape.filler_far, shape.yielder_far);
        let trailing = source * (slide - 1.0);
        let leading = destination * slide;
        match index {
            0 => {
                let cell = quad(trailing, 0.0, leading, band);
                (cell, vec![cell])
            }
            1 => {
                // The band the guest left behind, which the filler fills as its own far
                // edge comes in: the guest takes its new height only in its new column.
                let left = self.shape.band.min(filler_far);
                let head = quad(-source, left, 0.0, filler_far)
                    .lerp(quad(-source, 0.0, 0.0, filler_far), fill);
                let behind = quad(-source, 0.0, trailing, left);
                (head, vec![quad(-source, left, 0.0, filler_far), behind])
            }
            _ => {
                let head = quad(0.0, 0.0, destination, yielder_far)
                    .lerp(quad(0.0, band, destination, yielder_far), give);
                let ahead = quad(leading, 0.0, destination, band);
                (head, vec![quad(0.0, band, destination, yielder_far), ahead])
            }
        }
    }

    /// Writes every participant's head and head cell into `layout`.
    pub(super) fn apply(&self, layout: &mut Layout, tick: usize) {
        let frame = self.shaped(self.progress(tick)).1;
        for (index, &id) in self.affected.iter().enumerate() {
            let (head, _) = self.cells(index, tick);
            layout.gutters[id] = Some(frame.world(head));
            layout.tiles[id] = Some(frame.world(head.grown(-self.padding)));
        }
    }

    /// Each participant's glass outside its head.
    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        if tick == 0 || tick >= self.duration() {
            return Vec::new();
        }
        let frame = self.shaped(self.progress(tick)).1;
        self.affected
            .iter()
            .enumerate()
            .flat_map(move |(index, &id)| {
                let (head, regions) = self.cells(index, tick);
                let regions: Vec<_> =
                    regions.into_iter().filter(|quad| quad.present()).collect();
                let glass = head.grown(-self.padding);
                eroded(&regions, self.padding)
                    .into_iter()
                    .flat_map(move |part| part.minus(glass))
                    .map(move |tail| (id, frame.world(tail)))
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
        let frame = self.shaped(self.progress(tick)).1;
        (0..self.affected.len())
            .flat_map(|index| self.cells(index, tick).1)
            .filter(|quad| quad.present())
            .map(|quad| (frame.world(quad), padding))
            .collect()
    }
}
