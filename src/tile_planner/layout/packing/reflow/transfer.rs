use super::Space;
#[cfg(test)]
use super::swap::MAX_EDGE_STEP_PX;
use glam::Vec2;

use super::{
    Layout, Tile,
    columns::{self, Column},
    geometry,
    swap::Rect,
};
use crate::tile_planner::model::{count, framing};

#[derive(Debug)]
pub(super) struct Transfer {
    pub guest: usize,
    local_guest: usize,
    columns: Vec<Column>,
    affected: Vec<usize>,
    start_areas: Vec<f64>,
    end_areas: Vec<f64>,
    field: Tile,
    geometry_field: Tile,
    glass: Tile,
    edge_step: f32,
    gap: f32,
    parks: [Tile; 2],
    spans: [usize; 5],
    distances: [f32; 5],
    crossing: f32,
    reversed: bool,
    minimum_heads: Vec<Vec2>,
}

struct Geometry {
    cells: Vec<Option<Tile>>,
    parts: Vec<Tile>,
}

fn area(tile: Tile) -> f64 {
    let rect = Rect::from_tile(tile);
    (rect.high - rect.low).element_product()
}

fn intersection(a: Tile, b: Tile) -> Tile {
    Tile {
        low: a.low.max(b.low),
        high: a.high.min(b.high),
    }
}

impl Transfer {
    #[cfg(test)]
    pub(super) fn phase_ticks(&self) -> [usize; 5] {
        let mut spans = self.spans;
        if self.reversed {
            spans.reverse();
        }
        spans
    }

    pub(super) fn participants(&self) -> &[usize] {
        &self.affected
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        self.guest = members
            .binary_search(&self.guest)
            .expect("transfer guest retained");
        for id in &mut self.affected {
            *id = members
                .binary_search(id)
                .expect("transfer participant retained");
        }
    }
    pub(super) fn heap_bytes(&self) -> u128 {
        super::buffer_bytes(&self.columns)
            + self.columns.iter().map(Column::heap_bytes).sum::<u128>()
            + super::buffer_bytes(&self.affected)
            + super::buffer_bytes(&self.start_areas)
            + super::buffer_bytes(&self.end_areas)
            + super::buffer_bytes(&self.minimum_heads)
    }
    pub(super) fn plan(
        from: &Layout,
        target: &Layout,
        guest: usize,
        space: Space,
    ) -> Option<Self> {
        Self::forward(from, target, guest, space).or_else(|| {
            Self::forward(target, from, guest, space).map(|mut motion| {
                motion.reversed = true;
                motion
            })
        })
    }

    fn transfer_columns(
        from: &Layout,
        target: &Layout,
        guest: usize,
    ) -> Option<(usize, usize, Vec<Column>)> {
        let source = from
            .columns
            .iter()
            .position(|column| column.members().any(|id| id == guest))?;
        let mut target_columns = target.columns.clone();
        if from.columns[source].members().count() == 1
            && target_columns.len() + 1 == from.columns.len()
        {
            target_columns.insert(
                source,
                Column {
                    rows: Vec::new(),
                    upward: from.columns[source].upward,
                    reversed: Vec::new(),
                },
            );
        }
        let destination = target_columns
            .iter()
            .position(|column| column.members().any(|id| id == guest))?;
        if source.abs_diff(destination) != 1
            || from.columns.len() != target_columns.len()
        {
            return None;
        }
        for (column, original) in target_columns.iter_mut().zip(&from.columns) {
            if column.upward != original.upward {
                column.rows.reverse();
                column.reversed.reverse();
                column.upward = original.upward;
            }
        }
        Some((source, destination, target_columns))
    }

    fn forward(
        from: &Layout,
        target: &Layout,
        guest: usize,
        space: Space,
    ) -> Option<Self> {
        let gap = space.gap;
        let (source, destination, target_columns) =
            Self::transfer_columns(from, target, guest)?;
        let mut columns = from.columns.clone();
        let mut expected_source = columns[source].clone();
        expected_source.remove(guest);
        if expected_source != target_columns[source] {
            return None;
        }
        let mut expected_destination = target_columns[destination].clone();
        expected_destination.remove(guest);
        if expected_destination != from.columns[destination] {
            return None;
        }
        columns[destination] = target_columns[destination].clone();
        let virtual_guest = from.tiles.len();
        for member in columns[destination].rows.iter_mut().flatten() {
            if *member == guest {
                *member = virtual_guest;
            }
        }
        let affected: Vec<_> = from.columns[source]
            .members()
            .chain(from.columns[destination].members())
            .collect();
        let local_guest = affected.iter().position(|&id| id == guest)?;
        let minimum_heads = affected.iter().map(|&id| from.minimum_head(id)).collect();
        let mut start_areas: Vec<_> = affected
            .iter()
            .map(|&id| from.gutters[id].map_or(0.0, area))
            .collect();
        let mut end_areas: Vec<_> = affected
            .iter()
            .map(|&id| target.gutters[id].map_or(0.0, area))
            .collect();
        start_areas.push(0.0);
        end_areas.push(0.0);
        for (index, column) in from.columns.iter().enumerate() {
            if index != source
                && index != destination
                && column
                    .members()
                    .any(|id| from.gutters[id] != target.gutters[id])
            {
                return None;
            }
        }
        let field = geometry::gutter_bounds(from)?;
        let glass = geometry::rectangle_bounds(&from.tiles)?;
        let geometry_field = geometry::rectangle_bounds(
            &affected
                .iter()
                .map(|&id| from.gutters[id])
                .collect::<Vec<_>>(),
        )?;
        let mut columns =
            columns[source.min(destination)..=source.max(destination)].to_vec();
        for member in columns
            .iter_mut()
            .flat_map(|column| column.rows.iter_mut().flatten())
        {
            *member = if *member == virtual_guest {
                affected.len()
            } else {
                affected.iter().position(|id| *id == *member)?
            };
        }
        let mut transfer = Self {
            guest,
            local_guest,
            affected,
            columns,
            start_areas,
            end_areas,
            field,
            geometry_field,
            glass,
            edge_step: space.motion.speed.pixels_per_tick(),
            gap,
            parks: [from.gutters[guest]?, target.gutters[guest]?],
            spans: [1; 5],
            distances: [0.0; 5],
            crossing: 0.5,
            reversed: false,
            minimum_heads,
        };
        for offset in 0_u16..63 {
            let step = if offset.is_multiple_of(2) {
                32 + offset / 2
            } else {
                32 - offset.div_ceil(2)
            };
            transfer.crossing = f32::from(step) / 64.0;
            if transfer.choose_parks().is_some() && transfer.certify().is_some() {
                return Some(transfer);
            }
        }
        None
    }

    fn choose_parks(&mut self) -> Option<()> {
        let guest = self.local_guest;
        let virtual_guest = self.start_areas.len() - 1;
        let gap = self.gap;
        let glass = self.glass;
        let start = self.geometry(0.0);
        let middle = self.geometry(self.crossing);
        let end = self.geometry(1.0);
        let source = *start.parts.first()?;
        let destination = *end.parts.first()?;
        let source_middle = middle.cells[guest]?;
        let destination_middle = middle.cells[virtual_guest]?;
        let common_y = intersection(source_middle, destination_middle);
        let size =
            (self.minimum_heads[guest] + Vec2::splat(gap)) * 2.0 / framing::VIEWPORT;
        let padding = Vec2::splat(gap) / framing::VIEWPORT;
        let y = (common_y.low.y + common_y.high.y - size.y) * 0.5;
        let park = |cell: Tile| {
            let low = Vec2::new((cell.low.x + cell.high.x - size.x) * 0.5, y);
            Tile {
                low: low.max(glass.low + padding),
                high: low.max(glass.low + padding) + size,
            }
        };
        let source = intersection(source, source_middle);
        let destination = intersection(destination, destination_middle);
        self.parks = [source, destination].map(park);
        let source = intersection(source, self.field);
        let destination = intersection(destination, self.field);
        let fits = |a: Tile, b: Tile| {
            let shared = intersection(a, b);
            (a.high.x - a.low.x).min(b.high.x - b.low.x) >= size.x
                && shared.high.y - shared.low.y >= size.y
        };
        // Intersecting more samples can only shrink the space for a parked head.
        if !fits(source, destination) {
            return Some(());
        }
        let support = |index, begin: f32, finish: f32, initial, other| {
            (0..=256).try_fold(initial, |shared, sample| {
                let fraction = begin + (finish - begin) * count(sample) / 256.0;
                let shared =
                    intersection(shared, self.geometry(fraction).cells[index]?);
                fits(shared, other).then_some(shared)
            })
        };
        if let Some(source) = support(guest, 0.0, self.crossing, source, destination)
            && let Some(destination) =
                support(virtual_guest, self.crossing, 1.0, destination, source)
        {
            let shared = intersection(source, destination);
            let width = (source.high.x - source.low.x)
                .min(destination.high.x - destination.low.x);
            self.parks = [source, destination].map(|support| {
                let x = (support.low.x + support.high.x - width) * 0.5;
                Tile {
                    low: Vec2::new(x.max(support.low.x), shared.low.y),
                    high: Vec2::new((x + width).min(support.high.x), shared.high.y),
                }
            });
        }
        Some(())
    }

    fn certify(&mut self) -> Option<()> {
        let guest = self.local_guest;
        let virtual_guest = self.start_areas.len() - 1;
        for phase in 0..5 {
            let before = self.phase(phase, 0.0);
            let after = self.phase(phase, 1.0);
            let distance = if phase == 1 || phase == 3 {
                geometry_travel(&before.0, &after.0).0
            } else {
                edge_step(&before, &after, |cell| cell).max(edge_step(
                    &before,
                    &after,
                    |cell| self.inset(cell),
                ))
            };
            self.distances[phase] = distance;
            let ticks = (distance / self.edge_step).ceil();
            if !ticks.is_finite() || f64::from(ticks) > f64::from(u32::MAX) {
                return None;
            }
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "finite nonnegative duration checked against u32 range"
            )]
            {
                self.spans[phase] = (ticks as usize).max(1);
            }
        }
        let mut previous = self.frame(0);
        for tick in 0..=self.duration() {
            let current = self.frame(tick);
            let (geometry, head) = &current;
            let covered = geometry
                .parts
                .iter()
                .map(|&part| {
                    let overlap = intersection(part, *head);
                    if overlap.high.cmpgt(overlap.low).all() {
                        area(overlap)
                    } else {
                        0.0
                    }
                })
                .sum::<f64>();
            if (covered - area(*head)).abs() > 0.01
                || (self.inset(*head).pixels() + Vec2::splat(1e-3))
                    .cmplt(self.minimum_heads[guest])
                    .any()
                || edge_step(&previous, &current, |cell| self.inset(cell))
                    > self.edge_step + 1e-3
                || geometry
                    .cells
                    .iter()
                    .enumerate()
                    .filter(|&(id, _)| id != guest && id != virtual_guest)
                    .filter_map(|(id, &cell)| cell.map(|cell| (id, cell)))
                    .any(|(id, cell)| {
                        (self.inset(cell).pixels() + Vec2::splat(1e-3))
                            .cmplt(self.minimum_heads[id])
                            .any()
                    })
            {
                return None;
            }
            previous = current;
        }
        Some(())
    }

    pub(super) fn duration(&self) -> usize {
        self.spans.iter().sum()
    }

    fn geometry(&self, fraction: f32) -> Geometry {
        let mut areas: Vec<_> = self
            .start_areas
            .iter()
            .zip(&self.end_areas)
            .map(|(&a, &b)| a + (b - a) * f64::from(fraction))
            .collect();
        let guest_area = areas[self.local_guest];
        let virtual_guest = areas.len() - 1;
        areas[self.local_guest] = guest_area * (1.0 - f64::from(fraction));
        areas[virtual_guest] = guest_area * f64::from(fraction);
        let cells = columns::including_empty(
            Rect::from_tile(self.geometry_field),
            &self.columns,
            &areas,
        );
        let parts = [cells[self.local_guest], cells[virtual_guest]]
            .into_iter()
            .flatten()
            .filter(|cell| cell.high.cmpgt(cell.low).all())
            .collect();
        Geometry { cells, parts }
    }

    fn phase(&self, phase: usize, t: f32) -> (Geometry, Tile) {
        let advance = |a: Tile, b: Tile| {
            let scale = framing::VIEWPORT * 0.5;
            let distance = ((a.low - b.low).abs().max((a.high - b.high).abs()) * scale)
                .max_element();
            let limit = Vec2::splat(t * self.distances[phase].max(distance)) / scale;
            Tile {
                low: a.low + (b.low - a.low).clamp(-limit, limit),
                high: a.high + (b.high - a.high).clamp(-limit, limit),
            }
        };
        match phase {
            0 => {
                let g = self.geometry(0.0);
                let head = advance(g.parts[0], self.parks[0]);
                (g, head)
            }
            1 | 3 => {
                let (start, end, park) = if phase == 1 {
                    (0.0, self.crossing, 0)
                } else {
                    (self.crossing, 1.0, 1)
                };
                let before = self.geometry(start);
                let after = self.geometry(end);
                let (distance, rising) = geometry_travel(&before, &after);
                let pixels = t * distance;
                let scale = framing::VIEWPORT * 0.5;
                let edge = |from: Vec2, to: Vec2| {
                    let delta = (to - from) * scale;
                    let limit = Vec2::new(
                        pixels,
                        if delta.y < 0.0 {
                            (pixels - rising).max(0.0)
                        } else {
                            pixels
                        },
                    );
                    from + delta.clamp(-limit, limit) / scale
                };
                let cells: Vec<_> = before
                    .cells
                    .iter()
                    .zip(after.cells)
                    .map(|(&a, b)| {
                        a.zip(b).map(|(a, b)| Tile {
                            low: edge(a.low, b.low),
                            high: edge(a.high, b.high),
                        })
                    })
                    .collect();
                let parts = [cells[self.local_guest], cells[cells.len() - 1]]
                    .into_iter()
                    .flatten()
                    .filter(|cell| cell.high.cmpgt(cell.low).all())
                    .collect();
                (Geometry { cells, parts }, self.parks[park])
            }
            2 => (
                self.geometry(self.crossing),
                advance(self.parks[0], self.parks[1]),
            ),
            _ => {
                let g = self.geometry(1.0);
                let head = advance(self.parks[1], g.parts[0]);
                (g, head)
            }
        }
    }

    fn frame(&self, mut tick: usize) -> (Geometry, Tile) {
        if self.reversed {
            tick = self.duration().saturating_sub(tick);
        }
        for (phase, &span) in self.spans.iter().enumerate() {
            if tick < span {
                let progress = if self.distances[phase] == 0.0 {
                    1.0
                } else {
                    (count(tick) * self.edge_step / self.distances[phase]).min(1.0)
                };
                return self.phase(phase, progress);
            }
            tick -= span;
        }
        self.phase(4, 1.0)
    }

    fn inset(&self, cell: Tile) -> Tile {
        super::swap::moving_glass(
            cell,
            self.field,
            self.glass,
            Vec2::splat(self.gap) / framing::VIEWPORT,
        )
    }

    pub(super) fn apply(&self, layout: &mut Layout, tick: usize) {
        let (geometry, head) = self.frame(tick);
        for (&id, &cell) in self.affected.iter().zip(&geometry.cells) {
            let cell = if id == self.guest { Some(head) } else { cell };
            layout.gutters[id] = cell;
            layout.tiles[id] = cell.map(|cell| self.inset(cell));
        }
    }

    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        if tick == 0 || tick >= self.duration() {
            return Vec::new();
        }
        let (geometry, head) = self.frame(tick);
        let mut visible: Vec<_> = geometry
            .parts
            .iter()
            .map(|&part| self.inset(part))
            .collect();
        if let [a, b] = geometry.parts.as_slice()
            && ((a.high.x - b.low.x).abs() <= f32::EPSILON
                || (b.high.x - a.low.x).abs() <= f32::EPSILON)
        {
            let small = usize::from(
                visible[1].high.y - visible[1].low.y
                    < visible[0].high.y - visible[0].low.y,
            );
            let other = visible[1 - small];
            let shift = 0.0_f32
                .max(other.low.y - visible[small].low.y)
                .min(other.high.y - visible[small].high.y);
            visible[small].low.y += shift;
            visible[small].high.y += shift;
            let (left, right) = if a.low.x < b.low.x {
                (visible[0], visible[1])
            } else {
                (visible[1], visible[0])
            };
            let bridge = Tile {
                low: Vec2::new(left.high.x, left.low.y.max(right.low.y)),
                high: Vec2::new(right.low.x, left.high.y.min(right.high.y)),
            };
            if bridge.high.cmpgt(bridge.low).all() {
                let mut uncovered = vec![bridge];
                for &part in &visible {
                    uncovered = uncovered
                        .into_iter()
                        .flat_map(|piece| subtract(piece, part))
                        .collect();
                }
                visible.extend(uncovered);
            }
        }
        let head = self.inset(head);
        visible
            .into_iter()
            .flat_map(|part| subtract(part, head))
            .map(|tail| (self.guest, tail))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn gutter_cells(&self, tick: usize) -> Vec<(Tile, Vec2)> {
        let (geometry, _) = self.frame(tick);
        geometry
            .cells
            .into_iter()
            .flatten()
            .chain(geometry.parts)
            .map(|cell| (cell, Vec2::splat(self.gap) / framing::VIEWPORT))
            .collect()
    }
}

pub(super) fn subtract(part: Tile, head: Tile) -> Vec<Tile> {
    let cut = intersection(part, head);
    if !cut.high.cmpgt(cut.low).all() {
        return vec![part];
    }
    [
        Tile {
            low: part.low,
            high: Vec2::new(cut.low.x, part.high.y),
        },
        Tile {
            low: Vec2::new(cut.high.x, part.low.y),
            high: part.high,
        },
        Tile {
            low: Vec2::new(cut.low.x, part.low.y),
            high: Vec2::new(cut.high.x, cut.low.y),
        },
        Tile {
            low: Vec2::new(cut.low.x, cut.high.y),
            high: Vec2::new(cut.high.x, part.high.y),
        },
    ]
    .into_iter()
    .filter(|rect| rect.high.cmpgt(rect.low).all())
    .collect()
}

fn geometry_travel(before: &Geometry, after: &Geometry) -> (f32, f32) {
    let scale = framing::VIEWPORT * 0.5;
    let mut horizontal = 0.0_f32;
    let mut rising = 0.0_f32;
    let mut falling = 0.0_f32;
    for delta in before
        .cells
        .iter()
        .zip(&after.cells)
        .filter_map(|(&a, &b)| a.zip(b))
        .flat_map(|(a, b)| [b.low - a.low, b.high - a.high])
    {
        let delta = delta * scale;
        horizontal = horizontal.max(delta.x.abs());
        rising = rising.max(delta.y);
        falling = falling.max(-delta.y);
    }
    (horizontal.max(rising + falling), rising)
}

fn edge_step(
    a: &(Geometry, Tile),
    b: &(Geometry, Tile),
    inset: impl Fn(Tile) -> Tile,
) -> f32 {
    let notch = match (a.0.parts.as_slice(), b.0.parts.as_slice()) {
        ([a_left, a_right], [b_left, b_right]) => {
            let low = (a_left.low.y - a_right.low.y) - (b_left.low.y - b_right.low.y);
            let high =
                (a_left.high.y - a_right.high.y) - (b_left.high.y - b_right.high.y);
            low.abs().max(high.abs()) * framing::VIEWPORT.y * 0.5
        }
        _ => 0.0,
    };
    a.0.cells
        .iter()
        .zip(&b.0.cells)
        .filter_map(|(&a, &b)| a.zip(b))
        .chain(std::iter::once((a.1, b.1)))
        .flat_map(|(a, b)| [(a, b), (inset(a), inset(b))])
        .map(|(a, b)| {
            ((a.low - b.low).abs().max((a.high - b.high).abs())
                * framing::VIEWPORT
                * 0.5)
                .max_element()
        })
        .fold(notch, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec2;

    #[test]
    fn opening_a_column_preserves_the_guests_title_width() {
        use super::super::{Space, construct::Builder};
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            tiles: vec![None; 3],
            gutters: vec![None; 3],
            minimum_heads: vec![
                Vec2::splat(16.0),
                Vec2::splat(16.0),
                Vec2::new(70.0, 16.0),
            ]
            .into(),
            ..Layout::default()
        };
        let mut builder = Builder::new(before.clone(), space);
        let right = builder.field.high.x;
        builder.column(
            &mut before,
            &[0],
            0,
            builder.field.low.x,
            right - 80.0,
            None,
        );
        builder.column(&mut before, &[1, 2], 1, right - 80.0, right, None);
        Builder::columns(&mut before, &[vec![0], vec![1, 2]]);
        builder.current = before;
        builder.open_column(1);
        for motion in &builder.moves {
            for tick in 0..=motion.duration() {
                let layout = motion.sample(tick);
                assert!(layout.head_fits(2, layout.tiles[2].unwrap()), "tick {tick}");
            }
        }
    }

    #[test]
    fn a_narrow_opening_crosses_after_the_receiving_lane_can_hold_its_head() {
        use super::super::{Space, construct::Builder, sequence::Sequence, swap::Swap};
        let space = Space::new(0.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 3],
            gutters: vec![None; 3],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        let right = builder.field.high.x;
        builder.column(
            &mut before,
            &[0],
            0,
            builder.field.low.x,
            right - 80.0,
            None,
        );
        builder.column(
            &mut before,
            &[1, 2],
            1,
            right - 80.0,
            right,
            Some((2, 64.0)),
        );
        Builder::columns(&mut before, &[vec![0], vec![1, 2], vec![]]);
        let mut target = before.clone();
        builder.column(&mut target, &[1], 1, right - 80.0, right - 40.0, None);
        builder.column(&mut target, &[2], 2, right - 40.0, right, None);
        Builder::columns(&mut target, &[vec![0], vec![1], vec![2]]);
        let mut transfer =
            Transfer::forward(&before, &target, 2, Space::new(0.0, 1.0)).unwrap();
        assert!(transfer.crossing > 0.5);
        transfer.crossing = 0.5;
        transfer.choose_parks().unwrap();
        assert!(transfer.certify().is_none());
        let motion = Swap::transfer(&before, &target, 2, Space::new(0.0, 1.0)).unwrap();
        Sequence::new(
            before,
            target,
            vec![super::super::construct::Motion::Exchange(Box::new(motion))],
        )
        .audit(space);
    }

    fn layout(
        field: Rect,
        glass: Tile,
        columns: Vec<Column>,
        areas: &[f64],
        gap: f32,
    ) -> Layout {
        let gutters = columns::cells(field, &columns, areas);
        let tiles = gutters
            .iter()
            .map(|cell| {
                cell.map(|cell| {
                    super::super::geometry::glass_in_cell(
                        cell,
                        field.tile(),
                        glass,
                        Vec2::splat(gap) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles,
            gutters,
            columns,
        }
    }
    #[test]
    fn transferring_the_last_member_closes_its_column() {
        for gap in [4.0, 20.0] {
            let field = Rect {
                low: DVec2::ZERO,
                high: DVec2::new(400.0, 420.0),
            };
            let glass = Rect {
                low: DVec2::splat(f64::from(gap) * 0.5),
                high: field.high - DVec2::splat(f64::from(gap) * 0.5),
            }
            .tile();
            let layout =
                |columns, areas: &[f64]| layout(field, glass, columns, areas, gap);
            let from = layout(
                vec![
                    Column {
                        rows: vec![vec![0], vec![1]],
                        upward: true,
                        reversed: vec![false, false],
                    },
                    Column {
                        rows: vec![vec![2]],
                        upward: false,
                        reversed: vec![false],
                    },
                ],
                &[42_000.0, 42_000.0, 84_000.0],
            );
            let target = layout(
                vec![Column {
                    rows: vec![vec![0], vec![1], vec![2]],
                    upward: true,
                    reversed: vec![false; 3],
                }],
                &[56_000.0; 3],
            );
            let motion = super::super::swap::Swap::transfer(
                &from,
                &target,
                2,
                Space::new(gap, 1.0),
            )
            .unwrap();
            let mut previous = from.clone();
            for tick in 0..=motion.duration() {
                let frame = motion.sample(tick);
                assert!(
                    super::super::swap::edge_travel(&previous, &frame)
                        <= MAX_EDGE_STEP_PX + 1e-3
                );
                assert!(
                    frame
                        .tiles
                        .iter()
                        .flatten()
                        .all(|tile| tile.pixels().min_element() >= 16.0 - 1e-3)
                );
                previous = frame;
            }
            assert_eq!(previous.columns, target.columns);
            assert_eq!(previous.tiles, target.tiles);
            let reverse = super::super::swap::Swap::transfer(
                &target,
                &from,
                2,
                Space::new(gap, 1.0),
            )
            .unwrap();
            let mut previous = target;
            for tick in 0..=reverse.duration() {
                let frame = reverse.sample(tick);
                assert!(
                    super::super::swap::edge_travel(&previous, &frame)
                        <= MAX_EDGE_STEP_PX + 1e-3
                );
                previous = frame;
            }
            assert_eq!(previous.columns, from.columns);
            assert_eq!(previous.tiles, from.tiles);
        }
    }

    #[test]
    fn balanced_transfer_opens_its_notch_within_the_motion_budget() {
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(2134.0, 1088.0),
        };
        let glass = Rect {
            low: DVec2::splat(2.0),
            high: field.high - DVec2::splat(2.0),
        }
        .tile();
        let column = |members: Vec<usize>, upward| Column {
            reversed: vec![false; members.len()],
            rows: members.into_iter().map(|id| vec![id]).collect(),
            upward,
        };
        let width = 1067.0;
        let from = layout(
            field,
            glass,
            vec![column(vec![1], false), column(vec![0, 2], true)],
            &[width * 80.0, width * 1088.0, width * 1008.0],
            4.0,
        );
        let target = layout(
            field,
            glass,
            vec![column(vec![1, 0], false), column(vec![2], true)],
            &[width * 80.0, width * 1008.0, width * 1088.0],
            4.0,
        );
        let transfer = Transfer::plan(&from, &target, 0, Space::new(4.0, 1.0)).unwrap();
        let middle = transfer.spans[..3].iter().sum::<usize>();
        let parts = transfer.frame(middle + 2).0.parts;
        let notch =
            (parts[0].high.y - parts[1].high.y).abs() * framing::VIEWPORT.y * 0.5;
        assert!(
            notch <= 2.0 * MAX_EDGE_STEP_PX + 0.001,
            "new notch {notch}px"
        );
    }

    #[test]
    fn a_boundary_child_transfers_between_nested_rows() {
        let columns = vec![
            Column {
                rows: vec![vec![2], vec![0, 1]],
                upward: false,
                reversed: vec![false, false],
            },
            Column {
                rows: vec![vec![3, 4]],
                upward: true,
                reversed: vec![false],
            },
            Column {
                rows: vec![vec![5]],
                upward: false,
                reversed: vec![false],
            },
        ];
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(600.0, 360.0),
        };
        let glass = Rect {
            low: DVec2::splat(2.0),
            high: DVec2::new(598.0, 358.0),
        }
        .tile();
        let areas = [21_600.0, 21_600.0, 43_200.0, 43_200.0, 43_200.0, 43_200.0];
        let layout = |columns| layout(field, glass, columns, &areas, 4.0);
        let from = layout(columns.clone());
        let mut destination = columns;
        destination[0].rows[1].push(3);
        destination[1].rows[0].remove(0);
        let target = layout(destination);
        let transfer = Transfer::plan(&from, &target, 3, Space::new(4.0, 1.0)).unwrap();
        let mut previous = from.clone();
        for tick in 0..=transfer.duration() {
            let mut frame = from.clone();
            transfer.apply(&mut frame, tick);
            assert_eq!(frame.gutters[5], from.gutters[5]);
            assert!(
                super::super::swap::edge_travel(&previous, &frame)
                    <= MAX_EDGE_STEP_PX + 1e-3
            );
            let geometry = transfer.frame(tick).0;
            let cells: Vec<_> = frame
                .gutters
                .iter()
                .enumerate()
                .filter(|&(id, _)| id != 3)
                .filter_map(|(_, &cell)| cell)
                .chain(geometry.parts)
                .collect();
            assert!(
                (cells.iter().map(|&cell| area(cell)).sum::<f64>() - 216_000.0).abs()
                    < 0.1
            );
            for (index, &cell) in cells.iter().enumerate() {
                for &other in &cells[..index] {
                    assert!(
                        (cell.high.min(other.high) - cell.low.max(other.low))
                            .min_element()
                            <= 1e-6
                    );
                }
            }
            let rendered: Vec<_> = frame
                .tiles
                .iter()
                .flatten()
                .copied()
                .chain(transfer.trails(tick).into_iter().map(|(_, rect)| rect))
                .collect();
            for (index, &cell) in rendered.iter().enumerate() {
                for &other in &rendered[..index] {
                    assert!(
                        (cell.high.min(other.high) - cell.low.max(other.low))
                            .min_element()
                            <= 1e-6
                    );
                }
            }
            previous = frame;
        }
        for (a, b) in previous.gutters.iter().zip(&target.gutters) {
            assert!((a.unwrap().low - b.unwrap().low).abs().max_element() < 1e-6);
            assert!((a.unwrap().high - b.unwrap().high).abs().max_element() < 1e-6);
        }
    }
}
