use super::super::Space;
use super::super::{Layout, Tile, geometry, swap, transfer};
use crate::tile_planner::model::{count, framing};
use crate::tile_planner::timing::Move;
use glam::Vec2;

#[derive(Debug)]
pub(in super::super) struct Cross {
    pub source: Layout,
    pub target: Layout,
    slots: Vec<usize>,
    cells: Vec<Tile>,
    heads: [Vec<Tile>; 6],
    end_cells: Vec<Tile>,
    /// Each head inside its shifted cell, before the receiving column restacks.
    end_heads: Vec<Tile>,
    field: Tile,
    gap: Vec2,
    /// Reference pixels each phase's edges move a tick.
    steps: [f32; 5],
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

fn advance(a: Tile, b: Tile, tick: usize, step: f32) -> Tile {
    let distance = Vec2::splat(crate::tile_planner::model::count(tick) * step)
        / (framing::VIEWPORT * 0.5);
    Tile {
        low: a.low + (b.low - a.low).clamp(-distance, distance),
        high: a.high + (b.high - a.high).clamp(-distance, distance),
    }
}

impl Cross {
    pub fn plan(source: &Layout, space: Space) -> Option<Self> {
        if let Some(motion) = Self::geometry(source, space) {
            return Some(motion);
        }
        Self::uniform_preparation(source, space)
            .or_else(|| Self::local_preparation(source, space))
    }

    fn uniform_preparation(source: &Layout, space: Space) -> Option<Self> {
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
        let mut builder = super::super::construct::Builder::new(source.clone(), space);
        builder.field = swap::Rect::from_tile(geometry::gutter_bounds(source)?);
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
        let mut motion = Self::geometry(&aligned, space)?;
        builder.resize(aligned);
        motion.preparation = builder.moves.pop().map(Box::new);
        motion.source = source.clone();
        Some(motion)
    }

    fn local_preparation(source: &Layout, space: Space) -> Option<Self> {
        use super::super::construct::Builder;

        if source.columns.len() != 2 {
            return None;
        }
        let members: Vec<Vec<_>> = source
            .columns
            .iter()
            .map(|column| column.members().collect())
            .collect();
        if members.iter().any(|column| column.len() < 3) {
            return None;
        }
        let mut builder = Builder::new(source.clone(), space);
        builder.field = swap::Rect::from_tile(geometry::gutter_bounds(source)?);
        let mut aligned = source.clone();
        let minimum = builder.minimum();
        let anchor = builder.cell(members[0][0]);
        let guest_height = builder.field.high.y - anchor.low.y + minimum;
        for (column, ids) in members.iter().enumerate() {
            let ids = if column == 0 { &ids[1..] } else { &ids[..] };
            let low = builder.field.low.y;
            let high = if column == 0 {
                anchor.low.y
            } else {
                builder.field.high.y
            };
            let floors: Vec<_> = (0..ids.len())
                .map(|row| {
                    if column == 1 && row == ids.len() - 1 {
                        guest_height
                    } else if row == 0 || row == ids.len() - 1 - column {
                        2.0 * minimum
                    } else {
                        minimum
                    }
                })
                .collect();
            let extra_height = high - low - floors.iter().sum::<f64>();
            if extra_height < 0.0 {
                return None;
            }
            let extra = extra_height / f64::from(u32::try_from(ids.len()).ok()?);
            let mut cursor = if column == 0 { high } else { low };
            for (&id, floor) in ids.iter().zip(floors) {
                let mut cell = builder.cell(id);
                let next = cursor
                    + if column == 0 {
                        -floor - extra
                    } else {
                        floor + extra
                    };
                cell.low.y = cursor.min(next);
                cell.high.y = cursor.max(next);
                builder.put(&mut aligned, id, cell);
                cursor = next;
            }
        }
        let mut motion = Self::geometry(&aligned, space)?;
        builder.resize(aligned);
        motion.preparation = builder.moves.pop().map(Box::new);
        motion.source = source.clone();
        Some(motion)
    }

    fn geometry(source: &Layout, space: Space) -> Option<Self> {
        let gap = space.gap;
        if source.columns.len() != 2
            || source.columns[0].rows.len() < 2
            || source.columns[1].rows.is_empty()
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
        let raw = super::cross_cells(&cells, turn, 0.5);
        let first = |id| raw.iter().find(|(owner, _)| *owner == id).unwrap().1;
        let last = |id| raw.iter().rev().find(|(owner, _)| *owner == id).unwrap().1;
        let initial: Vec<_> =
            slots.iter().map(|&id| source.tiles[id].unwrap()).collect();
        let mut heads = std::array::from_fn(|_| initial.clone());
        heads[1] = (0..slots.len())
            .map(|id| inset(if id == guest { last(id) } else { first(id) }))
            .collect();
        let (initial, following) = heads.split_at_mut(2);
        for phase in &mut following[..2] {
            phase.clone_from(&initial[1]);
        }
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
        let mut builder = super::super::construct::Builder::new(target.clone(), space);
        builder.field = swap::Rect::from_tile(field);
        builder.column(
            &mut target,
            &slots[turn..guest],
            1,
            f64::from(cells[0].high.x * framing::VIEWPORT.x * 0.5),
            f64::from(field.high.x * framing::VIEWPORT.x * 0.5),
            None,
        );
        heads[5] = slots.iter().map(|&id| target.tiles[id].unwrap()).collect();
        if heads.iter().any(|phase| {
            phase.iter().enumerate().any(|(index, head)| {
                !(source.head_fits(slots[index], *head)
                    || index == 0 && cells[0].high.y <= cells[0].low.y)
            })
        }) {
            return None;
        }
        let end_heads = Self::approach_restack(&mut heads, |index, head| {
            source.head_fits(slots[index], head)
        });
        let mut motion = Self {
            source: source.clone(),
            target,
            slots,
            cells,
            heads,
            end_cells,
            end_heads,
            field,
            gap: padding,
            steps: [0.0; 5],
            spans: [1; 5],
            turn,
            preparation: None,
        };
        motion.time(space.motion.speed.ticks(Move::CrossColumnInsert))?;
        Some(motion)
    }

    /// Moves each head's end of the crossing towards where the restack takes it, as far
    /// as its shifted cell allows, so no edge turns back when the restack starts.
    /// Returns the heads that fill their shifted cells.
    fn approach_restack(
        heads: &mut [Vec<Tile>; 6],
        fits: impl Fn(usize, Tile) -> bool,
    ) -> Vec<Tile> {
        let filling = heads[4].clone();
        for (index, cell) in filling.iter().enumerate() {
            let restacked = heads[5][index];
            let head = Tile {
                low: restacked.low.clamp(cell.low, cell.high),
                high: restacked.high.clamp(cell.low, cell.high),
            };
            if head.high.cmpgt(head.low).all() && fits(index, head) {
                heads[4][index] = head;
            }
        }
        filling
    }

    /// Ends the motion where the passed rows shifted into each other's cells, dropping
    /// the last phase that restacks the receiving column, and retimes the rest.
    pub fn skip_restack(&mut self) -> Option<()> {
        for (local, &id) in self.slots.iter().enumerate() {
            self.target.gutters[id] = Some(self.end_cells[local]);
            self.target.tiles[id] = Some(self.end_heads[local]);
        }
        self.heads[4].clone_from(&self.end_heads);
        self.heads[5].clone_from(&self.end_heads);
        let ticks = self.spans.iter().sum();
        self.time(ticks)
    }

    /// Splits `ticks` over the phases by travel and sets each phase's edge speed.
    fn time(&mut self, ticks: usize) -> Option<()> {
        let mut lengths = [0.0; 5];
        for (phase, length) in lengths.iter_mut().enumerate() {
            *length = self.phase_travel(phase)?;
        }
        self.spans = super::super::super::timing::split(ticks, lengths);
        for ((step, length), &span) in
            self.steps.iter_mut().zip(lengths).zip(&self.spans)
        {
            *step = if span == 0 { 0.0 } else { length / count(span) };
        }
        Some(())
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

    /// The longest edge travel of `phase`, in reference pixels.
    fn phase_travel(&self, phase: usize) -> Option<f32> {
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
        if !length.is_finite() {
            return None;
        }
        Some(length)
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

    #[cfg(test)]
    pub(super) fn phase_ticks_in_order(&self) -> Vec<usize> {
        self.preparation
            .iter()
            .map(|motion| motion.duration())
            .chain(self.spans)
            .collect()
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        self.source.heap_bytes()
            + self.target.heap_bytes()
            + super::super::buffer_bytes(&self.slots)
            + super::super::buffer_bytes(&self.cells)
            + super::super::buffer_bytes(&self.end_cells)
            + self
                .heads
                .iter()
                .map(super::super::buffer_bytes)
                .sum::<u128>()
            + self.preparation.as_ref().map_or(0, |motion| {
                std::mem::size_of::<super::super::construct::Motion>() as u128
                    + motion.heap_bytes()
            })
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        self.source.retain_members(members);
        self.target.retain_members(members);
        for id in &mut self.slots {
            *id = members.binary_search(id).expect("cross member retained");
        }
        if let Some(preparation) = &mut self.preparation {
            preparation.retain_members(members);
        }
    }

    fn phase(&self, mut tick: usize) -> (usize, usize) {
        let mut phase = 0;
        while tick >= self.spans[phase] {
            tick -= self.spans[phase];
            phase += 1;
        }
        (phase, tick)
    }

    fn raw_frame(&self, phase: usize, tick: usize) -> Vec<(usize, Tile)> {
        self.raw(phase, 0.0)
            .into_iter()
            .zip(self.raw(phase, 1.0))
            .map(|((id, from), (other, to))| {
                assert_eq!(id, other);
                (id, advance(from, to, tick, self.steps[phase]))
            })
            .filter(|(_, cell)| cell.high.cmpgt(cell.low).all())
            .collect()
    }

    #[cfg(test)]
    pub(super) fn gutter_cells(&self, mut tick: usize) -> Vec<(usize, Tile, Vec2)> {
        let cells = |layout: &Layout| {
            layout
                .gutters
                .iter()
                .enumerate()
                .filter_map(|(id, cell)| cell.map(|cell| (id, cell, self.gap)))
                .collect()
        };
        if tick >= self.duration() {
            return cells(&self.target);
        }
        if let Some(preparation) = &self.preparation {
            if tick < preparation.duration() {
                return cells(&preparation.sample(tick));
            }
            tick -= preparation.duration();
        }
        let (phase, tick) = self.phase(tick);
        self.raw_frame(phase, tick)
            .into_iter()
            .map(|(local, cell)| (self.slots[local], cell, self.gap))
            .collect()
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
        let (phase, tick) = self.phase(tick);
        let raw = self.raw_frame(phase, tick);
        let mut layout = self.source.clone();
        let mut tails = Vec::new();
        for (local, &id) in self.slots.iter().enumerate() {
            let head = advance(
                self.heads[phase][local],
                self.heads[phase + 1][local],
                tick,
                self.steps[phase],
            );
            layout.tiles[id] = Some(head);
            layout.gutters[id] = Some(Tile {
                low: head.low - self.gap,
                high: head.high + self.gap,
            });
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
