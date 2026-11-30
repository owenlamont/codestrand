use glam::Vec2;

use super::{
    Layout, Tile,
    columns::{self, Column},
    retirement,
    swap::{MAX_EDGE_STEP_PX, Rect},
    timing,
};
use crate::tile_planner::model::{count, framing};

#[derive(Debug)]
pub(super) struct Transfer {
    pub guest: usize,
    columns: Vec<Column>,
    affected: Vec<usize>,
    start_areas: Vec<f64>,
    end_areas: Vec<f64>,
    field: Tile,
    glass: Tile,
    gap: f32,
    parks: [Tile; 2],
    spans: [usize; 5],
    reversed: bool,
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

fn blend(a: Tile, b: Tile, t: f32) -> Tile {
    Tile {
        low: a.low.lerp(b.low, t),
        high: a.high.lerp(b.high, t),
    }
}

impl Transfer {
    pub(super) fn retained_bytes(repositories: u128) -> u128 {
        std::mem::size_of::<Self>() as u128
            + Layout::heap_bytes(repositories)
            + 2 * (repositories + 1) * std::mem::size_of::<f64>() as u128
    }
    pub(super) fn plan(
        from: &Layout,
        target: &Layout,
        guest: usize,
        gap: f32,
    ) -> Option<Self> {
        Self::forward(from, target, guest, gap).or_else(|| {
            Self::forward(target, from, guest, gap).map(|mut motion| {
                motion.reversed = true;
                motion
            })
        })
    }

    fn forward(from: &Layout, target: &Layout, guest: usize, gap: f32) -> Option<Self> {
        if !crate::tile_planner::budget::available() {
            return None;
        }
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
        let mut start_areas: Vec<_> = from
            .gutters
            .iter()
            .map(|tile| tile.map_or(0.0, area))
            .collect();
        let mut end_areas: Vec<_> = target
            .gutters
            .iter()
            .map(|tile| tile.map_or(0.0, area))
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
        let field = retirement::gutter_bounds(from)?;
        let glass = retirement::rectangle_bounds(&from.tiles)?;
        let mut transfer = Self {
            guest,
            affected: from.columns[source]
                .members()
                .chain(from.columns[destination].members())
                .collect(),
            columns,
            start_areas,
            end_areas,
            field,
            glass,
            gap,
            parks: [from.gutters[guest]?, target.gutters[guest]?],
            spans: [1; 5],
            reversed: false,
        };
        transfer.choose_parks()?;
        transfer.certify()?;
        Some(transfer)
    }

    fn choose_parks(&mut self) -> Option<()> {
        let guest = self.guest;
        let virtual_guest = self.start_areas.len() - 1;
        let gap = self.gap;
        let glass = self.glass;
        let start = self.geometry(0.0);
        let middle = self.geometry(0.5);
        let end = self.geometry(1.0);
        let source = *start.parts.first()?;
        let destination = *end.parts.first()?;
        let source_middle = middle.cells[guest]?;
        let destination_middle = middle.cells[virtual_guest]?;
        let common_y = intersection(source_middle, destination_middle);
        let size = Vec2::splat(16.0 + gap) * 2.0 / framing::VIEWPORT;
        let padding = Vec2::splat(gap) / framing::VIEWPORT;
        let y = (common_y.low.y + common_y.high.y - size.y) * 0.5;
        let park = |cell: Tile| {
            let low = Vec2::new((cell.low.x + cell.high.x - size.x) * 0.5, y);
            Tile {
                low: low.max(glass.low + padding),
                high: low.max(glass.low + padding) + size,
            }
        };
        self.parks = [
            park(intersection(source, source_middle)),
            park(intersection(destination, destination_middle)),
        ];
        let support = |index, begin: f32, finish: f32, initial| {
            (0..=256).try_fold(initial, |shared, sample| {
                let fraction = begin + (finish - begin) * count(sample) / 256.0;
                Some(intersection(shared, self.geometry(fraction).cells[index]?))
            })
        };
        if let Some((source, destination)) = support(guest, 0.0, 0.5, source)
            .zip(support(virtual_guest, 0.5, 1.0, destination))
        {
            let interior = Tile {
                low: glass.low + padding,
                high: glass.high - padding,
            };
            let source = intersection(source, interior);
            let destination = intersection(destination, interior);
            let shared = intersection(source, destination);
            let width = (source.high.x - source.low.x)
                .min(destination.high.x - destination.low.x);
            let height = shared.high.y - shared.low.y;
            if width >= size.x && height >= size.y {
                self.parks = [source, destination].map(|support| {
                    let x = (support.low.x + support.high.x - width) * 0.5;
                    Tile {
                        low: Vec2::new(x, shared.low.y),
                        high: Vec2::new(x + width, shared.high.y),
                    }
                });
            }
        }
        Some(())
    }

    fn certify(&mut self) -> Option<()> {
        let guest = self.guest;
        let virtual_guest = self.start_areas.len() - 1;
        for phase in 0..5 {
            if !crate::tile_planner::budget::available() {
                return None;
            }
            let mut previous = self.phase(phase, 0.0);
            let mut derivative = 0.0_f32;
            for sample in 1..=256 {
                let current = self.phase(phase, count(sample) / 256.0);
                derivative = derivative.max(
                    edge_step(&previous, &current, |cell| self.inset(cell)) * 256.0,
                );
                previous = current;
            }
            let ticks = (derivative
                / (timing::REFLOW_LINEAR_FRACTION * MAX_EDGE_STEP_PX))
                .ceil();
            if !ticks.is_finite() || ticks > 600.0 {
                return None;
            }
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "finite duration bounded by 600 ticks"
            )]
            {
                self.spans[phase] = (ticks as usize).max(1);
            }
        }
        if self.duration() > 600 {
            return None;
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
                || self.inset(*head).pixels().min_element() < 16.0 - 1e-3
                || edge_step(&previous, &current, |cell| self.inset(cell))
                    > MAX_EDGE_STEP_PX + 1e-3
                || geometry
                    .cells
                    .iter()
                    .enumerate()
                    .filter(|&(id, _)| id != guest && id != virtual_guest)
                    .filter_map(|(_, &cell)| cell)
                    .any(|cell| !self.inset(cell).is_settled_shape())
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
        let guest_area = areas[self.guest];
        let virtual_guest = areas.len() - 1;
        areas[self.guest] = guest_area * (1.0 - f64::from(fraction));
        areas[virtual_guest] = guest_area * f64::from(fraction);
        let cells = columns::cells(Rect::from_tile(self.field), &self.columns, &areas);
        let parts = [cells[self.guest], cells[virtual_guest]]
            .into_iter()
            .flatten()
            .filter(|cell| cell.high.cmpgt(cell.low).all())
            .collect();
        Geometry { cells, parts }
    }

    fn phase(&self, phase: usize, t: f32) -> (Geometry, Tile) {
        match phase {
            0 => {
                let g = self.geometry(0.0);
                let head = blend(g.parts[0], self.parks[0], t);
                (g, head)
            }
            1 => (self.geometry(t * 0.5), self.parks[0]),
            2 => (self.geometry(0.5), blend(self.parks[0], self.parks[1], t)),
            3 => (self.geometry(0.5 + t * 0.5), self.parks[1]),
            _ => {
                let g = self.geometry(1.0);
                let head = blend(self.parks[1], g.parts[0], t);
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
                return self.phase(phase, timing::progress(tick, span));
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
        for &id in &self.affected {
            let cell = geometry.cells[id];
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
            let seam = if a.low.x < b.low.x {
                a.high.x
            } else {
                b.high.x
            };
            let overlap = intersection(*a, *b);
            let pad = Vec2::splat(self.gap) / framing::VIEWPORT;
            let bridge = Tile {
                low: Vec2::new(
                    seam - pad.x,
                    (overlap.low.y + pad.y).max(self.glass.low.y),
                ),
                high: Vec2::new(
                    seam + pad.x,
                    (overlap.high.y - pad.y).min(self.glass.high.y),
                ),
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

fn subtract(part: Tile, head: Tile) -> Vec<Tile> {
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

fn edge_step(
    a: &(Geometry, Tile),
    b: &(Geometry, Tile),
    inset: impl Fn(Tile) -> Tile,
) -> f32 {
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
        .fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec2;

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
                    super::super::lifecycle::glass_in_cell(
                        cell,
                        field.tile(),
                        glass,
                        Vec2::splat(gap) / framing::VIEWPORT,
                    )
                })
            })
            .collect();
        Layout {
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
                low: DVec2::splat(2.0),
                high: DVec2::new(398.0, 418.0),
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
            let motion =
                super::super::swap::Swap::transfer(&from, &target, 2, gap).unwrap();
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
            let reverse =
                super::super::swap::Swap::transfer(&target, &from, 2, gap).unwrap();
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
        let transfer = Transfer::plan(&from, &target, 3, 4.0).unwrap();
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
            let cells: Vec<_> = geometry
                .cells
                .iter()
                .enumerate()
                .filter(|&(id, _)| id != 3 && id != areas.len())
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
