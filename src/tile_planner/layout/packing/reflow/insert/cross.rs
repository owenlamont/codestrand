use super::super::{Layout, Tile, geometry, swap, transfer};
use crate::tile_planner::model::framing;
use glam::Vec2;

#[derive(Debug)]
pub(in super::super) struct Cross {
    pub source: Layout,
    pub target: Layout,
    slots: Vec<usize>,
    cells: Vec<Tile>,
    heads: [Vec<Tile>; 6],
    end_cells: Vec<Tile>,
    field: Tile,
    gap: Vec2,
    spans: [usize; 5],
    turn: usize,
    preparation: Option<Box<super::super::construct::Motion>>,
}

fn blend(a: Tile, b: Tile, t: f32) -> Tile {
    Tile {
        low: a.low.lerp(b.low, t),
        high: a.high.lerp(b.high, t),
    }
}

fn advance(a: Tile, b: Tile, tick: usize) -> Tile {
    let distance =
        Vec2::splat(crate::tile_planner::model::count(tick) * swap::MAX_EDGE_STEP_PX)
            / (framing::VIEWPORT * 0.5);
    Tile {
        low: a.low + (b.low - a.low).clamp(-distance, distance),
        high: a.high + (b.high - a.high).clamp(-distance, distance),
    }
}

impl Cross {
    pub fn plan(source: &Layout, gap: f32) -> Option<Self> {
        if let Some(motion) = Self::geometry(source, gap) {
            return Some(motion);
        }
        if source.columns.len() != 2 {
            return None;
        }
        let members: Vec<Vec<_>> = source
            .columns
            .iter()
            .map(|column| column.members().collect())
            .collect();
        if members.iter().any(|column| column.len() < 2) {
            return None;
        }
        let mut builder = super::super::construct::Builder::new(
            source.clone(),
            super::super::Space::new(gap, 1.0),
        );
        let destination = builder.cell(members[0][1]);
        let guest = *members[1].last()?;
        let first = builder.cell(members[1][0]);
        let height = (builder.field.high.y - destination.high.y + builder.minimum())
            .max(builder.minimum());
        let others = f64::from(u32::try_from(members[1].len() - 1).ok()?);
        if builder.height() - height < others * 2.0 * builder.minimum() {
            return None;
        }
        let mut aligned = source.clone();
        builder.column(
            &mut aligned,
            &members[1],
            1,
            first.low.x,
            first.high.x,
            Some((guest, height)),
        );
        let mut motion = Self::geometry(&aligned, gap)?;
        builder.resize(aligned);
        motion.preparation = builder.moves.pop().map(Box::new);
        motion.source = source.clone();
        Some(motion)
    }

    fn geometry(source: &Layout, gap: f32) -> Option<Self> {
        if source.columns.len() != 2
            || source.columns[0].rows.len() < 2
            || source.columns[1].rows.len() < 2
        {
            return None;
        }
        let slots: Vec<usize> = source
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .collect();
        let turn = source.columns[0].rows.len() - 1;
        let guest = slots.len() - 1;
        let cap_id = guest - 1;
        let cells: Vec<_> = slots
            .iter()
            .map(|&id| source.gutters[id].unwrap())
            .collect();
        let field = geometry::gutter_bounds(source)?;
        let padding = Vec2::splat(gap) / framing::VIEWPORT;
        let glass = Tile {
            low: field.low + padding,
            high: field.high - padding,
        };
        let inset = |cell| swap::moving_glass(cell, field, glass, padding);
        let mut target = Self::inserted_layout(source, &slots, &cells, turn);
        let raw = super::cross_parts(&cells, turn, 0.5);
        let first = |id| raw.iter().find(|(owner, _)| *owner == id).unwrap().1;
        let last = |id| raw.iter().rev().find(|(owner, _)| *owner == id).unwrap().1;
        let initial: Vec<_> =
            slots.iter().map(|&id| source.tiles[id].unwrap()).collect();
        let mut heads = std::array::from_fn(|_| initial.clone());
        heads[1] = (0..slots.len())
            .map(|id| inset(if id == guest { last(id) } else { first(id) }))
            .collect();
        heads[2] = heads[1].clone();
        heads[3] = heads[1].clone();
        for id in [turn, guest] {
            let from = if id == turn { first(id) } else { last(id) };
            let to = if id == turn { last(id) } else { first(id) };
            let low = from.low.y.max(to.low.y) + padding.y;
            let high = from.high.y.min(to.high.y) - padding.y;
            heads[2][id].low.y = low;
            heads[2][id].high.y = high;
            heads[3][id] = inset(to);
            heads[3][id].low.y = low;
            heads[3][id].high.y = high;
        }
        let cap = inset(last(cap_id));
        heads[2][cap_id].low.x = cap.low.x;
        heads[2][cap_id].high.x = cap.high.x;
        heads[3][cap_id] = heads[2][cap_id];
        heads[3][cap_id].high.y = cap.high.y;

        heads[4] = slots.iter().map(|&id| target.tiles[id].unwrap()).collect();
        let end_cells = slots
            .iter()
            .map(|&id| target.gutters[id].unwrap())
            .collect();
        let builder = super::super::construct::Builder::new(
            target.clone(),
            super::super::Space::new(gap, 1.0),
        );
        builder.column(
            &mut target,
            &slots[turn..guest],
            1,
            f64::from(cells[0].high.x * framing::VIEWPORT.x * 0.5),
            f64::from(field.high.x * framing::VIEWPORT.x * 0.5),
            None,
        );
        heads[5] = slots.iter().map(|&id| target.tiles[id].unwrap()).collect();
        if heads
            .iter()
            .flatten()
            .any(|head| head.pixels().min_element() < 16.0 - 0.001)
        {
            return None;
        }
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
            turn,
            preparation: None,
        };
        for phase in 0..5 {
            motion.spans[phase] = motion.phase_ticks(phase)?;
        }
        Some(motion)
    }

    fn inserted_layout(
        source: &Layout,
        slots: &[usize],
        cells: &[Tile],
        turn: usize,
    ) -> Layout {
        let guest = slots.len() - 1;
        let mut target = source.clone();
        for id in 1..=guest {
            let slot = if id == guest { 1 } else { id + 1 };
            target.gutters[slots[id]] = Some(cells[slot]);
            target.tiles[slots[id]] = source.tiles[slots[slot]];
        }
        super::super::construct::Builder::columns(
            &mut target,
            &[
                std::iter::once(slots[0])
                    .chain(std::iter::once(slots[guest]))
                    .chain(slots[1..turn].iter().copied())
                    .collect(),
                slots[turn..guest].to_vec(),
            ],
        );
        target
    }

    fn phase_ticks(&self, phase: usize) -> Option<usize> {
        let pixels = framing::VIEWPORT * 0.5;
        let head_travel = self.heads[phase]
            .iter()
            .zip(&self.heads[phase + 1])
            .map(|(a, b)| {
                ((a.low - b.low).abs().max((a.high - b.high).abs()) * pixels)
                    .max_element()
            })
            .fold(0.0_f32, f32::max);
        let raw_travel = self
            .raw(phase, 0.0)
            .iter()
            .zip(self.raw(phase, 1.0))
            .map(|((owner, a), (other, b))| {
                assert_eq!(*owner, other);
                ((a.low - b.low).abs().max((a.high - b.high).abs()) * pixels)
                    .max_element()
            })
            .fold(0.0_f32, f32::max);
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
        Some(usize::try_from(ticks).ok()?.max(1))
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
        super::cross_cells(&self.cells, self.turn, progress)
    }

    pub fn duration(&self) -> usize {
        self.spans.iter().sum::<usize>()
            + self
                .preparation
                .as_ref()
                .map_or(0, |motion| motion.duration())
    }

    pub fn frame(&self, mut tick: usize) -> (Layout, Vec<(usize, Tile)>) {
        if tick >= self.duration() {
            return (self.target.clone(), Vec::new());
        }
        if let Some(preparation) = &self.preparation {
            if tick < preparation.duration() {
                return (preparation.sample(tick), Vec::new());
            }
            tick -= preparation.duration();
        }
        let mut phase = 0;
        while tick >= self.spans[phase] {
            tick -= self.spans[phase];
            phase += 1;
        }
        let raw: Vec<_> = self
            .raw(phase, 0.0)
            .into_iter()
            .zip(self.raw(phase, 1.0))
            .map(|((id, from), (other, to))| {
                assert_eq!(id, other);
                (id, advance(from, to, tick))
            })
            .filter(|(_, cell)| cell.high.cmpgt(cell.low).all())
            .collect();
        let mut layout = self.source.clone();
        let mut tails = Vec::new();
        for (local, &id) in self.slots.iter().enumerate() {
            let head =
                advance(self.heads[phase][local], self.heads[phase + 1][local], tick);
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
