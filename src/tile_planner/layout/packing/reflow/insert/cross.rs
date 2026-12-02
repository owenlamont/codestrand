use super::super::{Layout, Tile, geometry, swap, transfer};
use crate::tile_planner::model::framing;
use glam::Vec2;

#[derive(Debug)]
pub(in super::super) struct Cross {
    pub source: Layout,
    pub target: Layout,
    slots: [usize; 7],
    cells: [Tile; 7],
    heads: [[Tile; 7]; 6],
    end_cells: [Tile; 7],
    field: Tile,
    gap: Vec2,
    spans: [usize; 5],
}

fn blend(a: Tile, b: Tile, t: f32) -> Tile {
    Tile {
        low: a.low.lerp(b.low, t),
        high: a.high.lerp(b.high, t),
    }
}

impl Cross {
    pub fn plan(source: &Layout, gap: f32) -> Option<Self> {
        if source.columns.len() != 2
            || source.columns[0].rows.len() != 4
            || source.columns[1].rows.len() != 3
        {
            return None;
        }
        let slots: [usize; 7] = source
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .collect::<Vec<_>>()
            .try_into()
            .ok()?;
        let cells = slots.map(|id| source.gutters[id].unwrap());
        let field = geometry::gutter_bounds(source)?;
        let padding = Vec2::splat(gap) / framing::VIEWPORT;
        let glass = Tile {
            low: field.low + padding,
            high: field.high - padding,
        };
        let inset = |cell| swap::moving_glass(cell, field, glass, padding);
        let mut target = source.clone();
        for (id, slot) in [(6, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)] {
            target.gutters[slots[id]] = Some(cells[slot]);
            target.tiles[slots[id]] = source.tiles[slots[slot]];
        }
        super::super::construct::Builder::columns(
            &mut target,
            &[
                vec![slots[0], slots[6], slots[1], slots[2]],
                vec![slots[3], slots[4], slots[5]],
            ],
        );
        let raw = super::cross_candidate(&cells, 0.5);
        let first = |id| raw.iter().find(|(owner, _)| *owner == id).unwrap().1;
        let last = |id| raw.iter().rev().find(|(owner, _)| *owner == id).unwrap().1;
        let initial = slots.map(|id| source.tiles[id].unwrap());
        let mut heads = [initial; 6];
        heads[1] =
            std::array::from_fn(|id| inset(if id == 6 { last(id) } else { first(id) }));
        heads[2] = heads[1];
        heads[3] = heads[1];
        for id in [3, 6] {
            let from = if id == 3 { first(id) } else { last(id) };
            let to = if id == 3 { last(id) } else { first(id) };
            let low = from.low.y.max(to.low.y) + padding.y;
            let high = from.high.y.min(to.high.y) - padding.y;
            heads[2][id].low.y = low;
            heads[2][id].high.y = high;
            heads[3][id] = inset(to);
            heads[3][id].low.y = low;
            heads[3][id].high.y = high;
        }
        let cap = inset(last(5));
        heads[2][5].low.x = cap.low.x;
        heads[2][5].high.x = cap.high.x;
        heads[3][5] = heads[2][5];
        heads[3][5].high.y = cap.high.y;

        heads[4] = slots.map(|id| target.tiles[id].unwrap());
        let end_cells = slots.map(|id| target.gutters[id].unwrap());
        let builder = super::super::construct::Builder::new(
            target.clone(),
            super::super::Space::new(gap, 1.0),
        );
        builder.column(
            &mut target,
            &[slots[3], slots[4], slots[5]],
            1,
            f64::from(cells[0].high.x * framing::VIEWPORT.x * 0.5),
            f64::from(field.high.x * framing::VIEWPORT.x * 0.5),
            None,
        );
        heads[5] = slots.map(|id| target.tiles[id].unwrap());
        let mut motion = Self {
            source: source.clone(),
            target,
            slots,
            cells,
            heads,
            end_cells,
            field,
            gap: padding,
            spans: [1; 5],
        };
        for phase in 0..5 {
            motion.spans[phase] = motion.phase_ticks(phase)?;
        }
        Some(motion)
    }

    fn phase_ticks(&self, phase: usize) -> Option<usize> {
        let pixels = framing::VIEWPORT * 0.5;
        let head_travel = self.heads[phase]
            .iter()
            .zip(self.heads[phase + 1])
            .map(|(a, b)| {
                ((a.low - b.low).abs().max((a.high - b.high).abs()) * pixels)
                    .max_element()
            })
            .fold(0.0_f32, f32::max);
        let raw_travel = if phase == 0 || phase == 3 {
            ((self.field.high - self.field.low) * pixels).max_element() * 0.5
        } else {
            0.0
        };
        let length = head_travel.max(raw_travel);
        let ticks = (length
            / (super::super::super::timing::REFLOW_LINEAR_FRACTION
                * swap::MAX_EDGE_STEP_PX))
            .ceil();
        if !ticks.is_finite() || ticks < 0.0 || f64::from(ticks) > f64::from(u32::MAX) {
            return None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "finite nonnegative whole ticks checked against u32 range"
        )]
        let ticks = ticks as u32;
        Some(usize::try_from(ticks).ok()?.max(6))
    }

    fn raw(&self, phase: usize, t: f32) -> Vec<(usize, Tile)> {
        if phase == 4 {
            return self
                .slots
                .iter()
                .enumerate()
                .map(|(local, &id)| {
                    (
                        local,
                        blend(
                            self.end_cells[local],
                            self.target.gutters[id].unwrap(),
                            t,
                        ),
                    )
                })
                .collect();
        }
        let progress = match phase {
            0 => 0.5 * t,
            3 => 0.5 + 0.5 * t,
            _ => 0.5,
        };
        super::cross_candidate(&self.cells, progress)
    }

    pub fn duration(&self) -> usize {
        self.spans.iter().sum()
    }

    pub fn frame(&self, mut tick: usize) -> (Layout, Vec<(usize, Tile)>) {
        if tick >= self.duration() {
            return (self.target.clone(), Vec::new());
        }
        let mut phase = 0;
        while tick >= self.spans[phase] {
            tick -= self.spans[phase];
            phase += 1;
        }
        let t = super::super::super::timing::progress(tick, self.spans[phase]);
        let raw = self.raw(phase, t);
        let mut layout = self.source.clone();
        let mut tails = Vec::new();
        for (local, &id) in self.slots.iter().enumerate() {
            let head = blend(self.heads[phase][local], self.heads[phase + 1][local], t);
            layout.tiles[id] = Some(head);
            layout.gutters[id] = Some(head);
            let own: Vec<_> = raw
                .iter()
                .filter(|(owner, _)| *owner == local)
                .map(|&(_, cell)| cell)
                .collect();
            tails.extend(
                super::visible_parts(&own, self.field, self.gap)
                    .into_iter()
                    .flat_map(|cell| transfer::subtract(cell, head))
                    .map(|cell| (id, cell)),
            );
        }
        (layout, tails)
    }
}
