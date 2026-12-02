use super::super::{Layout, Tile, geometry, swap, transfer};
use crate::tile_planner::model::framing;
use glam::Vec2;

#[derive(Debug)]
pub(in super::super) struct Cross {
    pub source: Layout,
    pub target: Layout,
    slots: [usize; 7],
    cells: [Tile; 7],
    parks: [Tile; 7],
    end_cells: [Tile; 7],
    end_heads: [Tile; 7],
    landed: [Tile; 7],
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

fn head_parks(
    cells: [Tile; 7],
    heads: [Tile; 7],
    field: Tile,
    padding: Vec2,
) -> ([Tile; 7], [Tile; 7]) {
    let glass = Tile {
        low: field.low + padding,
        high: field.high - padding,
    };
    let inset = |cell| swap::moving_glass(cell, field, glass, padding);
    let mut parks = heads;
    for (id, next) in [(1, 2), (2, 3), (4, 5)] {
        let shifted = blend(cells[id], cells[next], 0.25);
        parks[id] = inset(Tile {
            low: cells[id].low.max(shifted.low),
            high: cells[id].high.min(shifted.high),
        });
    }
    let half = Vec2::splat(12.0) * 2.0 / framing::VIEWPORT;
    let park = |center: Vec2| Tile {
        low: center - half,
        high: center + half,
    };
    let split = cells[0].high.x;
    let guest_low = cells[1].high.y - (cells[1].high.y - cells[1].low.y) * 0.25;
    let guest_y = f32::midpoint(
        guest_low.max(cells[6].low.y),
        cells[1].high.y.min(cells[6].high.y),
    );
    parks[6] = park(Vec2::new(split + padding.x + half.x, guest_y));
    parks[3] = park(Vec2::new(
        split - padding.x - half.x,
        field.low.y + padding.y + half.y,
    ));
    parks[5] = park(Vec2::new(
        field.high.x - padding.x - half.x,
        cells[6].low.y - padding.y - half.y,
    ));
    let mut landed = parks;
    landed[6] = park(Vec2::new(split - padding.x - half.x, guest_y));
    landed[3] = park(Vec2::new(
        split + padding.x + half.x,
        field.low.y + padding.y + half.y,
    ));
    landed[5] = park(Vec2::new(
        field.high.x - padding.x - half.x,
        cells[6].low.y + padding.y + half.y,
    ));
    for (id, next) in [(1, 2), (2, 3), (4, 5)] {
        landed[id] = inset(blend(cells[id], cells[next], 0.25));
    }
    (parks, landed)
}

fn motion_spans(lengths: [f32; 5]) -> Option<[usize; 5]> {
    let mut spans = [6; 5];
    for (span, length) in spans.iter_mut().zip(lengths) {
        let ticks = (length * 1.2 / swap::MAX_EDGE_STEP_PX).ceil();
        if !ticks.is_finite() || ticks < 0.0 || f64::from(ticks) > f64::from(u32::MAX) {
            return None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "finite nonnegative whole ticks checked against u32 range"
        )]
        let ticks = ticks as u32;
        *span = usize::try_from(ticks).ok()?.max(6);
    }
    Some(spans)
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
        let heads = slots.map(|id| source.tiles[id].unwrap());
        let field = geometry::gutter_bounds(source)?;
        let padding = Vec2::splat(gap) / framing::VIEWPORT;
        let (parks, landed) = head_parks(cells, heads, field, padding);
        let split = cells[0].high.x;
        let mut target = source.clone();
        for (id, slot) in [(6, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)] {
            target.gutters[slots[id]] = Some(cells[slot]);
            target.tiles[slots[id]] = Some(heads[slot]);
        }
        super::super::construct::Builder::columns(
            &mut target,
            &[
                vec![slots[0], slots[6], slots[1], slots[2]],
                vec![slots[3], slots[4], slots[5]],
            ],
        );
        let end_cells = slots.map(|id| target.gutters[id].unwrap());
        let end_heads = slots.map(|id| target.tiles[id].unwrap());
        let builder = super::super::construct::Builder::new(
            target.clone(),
            super::super::Space::new(gap, 1.0),
        );
        builder.column(
            &mut target,
            &[slots[3], slots[4], slots[5]],
            1,
            f64::from(split * framing::VIEWPORT.x * 0.5),
            f64::from(field.high.x * framing::VIEWPORT.x * 0.5),
            None,
        );
        let pixels = framing::VIEWPORT * 0.5;
        let distance = |from: &[Tile; 7], to: &[Tile; 7]| {
            from.iter()
                .zip(to)
                .map(|(a, b)| {
                    ((a.low - b.low).abs().max((a.high - b.high).abs()) * pixels)
                        .max_element()
                })
                .fold(0.0_f32, f32::max)
        };
        let normalized_heads = slots.map(|id| target.tiles[id].unwrap());
        let width = ((cells[0].high - cells[0].low)
            .x
            .max((cells[6].high - cells[6].low).x))
            * pixels.x;
        let spans = motion_spans([
            distance(&heads, &parks),
            width,
            distance(&parks, &landed),
            width,
            distance(&landed, &normalized_heads),
        ])?;
        Some(Self {
            source: source.clone(),
            target,
            slots,
            cells,
            parks,
            end_cells,
            end_heads,
            landed,
            field,
            gap: padding,
            spans,
        })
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
        let progress = match phase {
            0 => 0.0,
            1 => 0.25 * t,
            2 => 0.25,
            3 => 0.25 + 0.75 * t,
            _ => 1.0,
        };
        let raw = if phase == 4 {
            self.slots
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
                .collect()
        } else {
            super::cross_candidate(&self.cells, progress)
        };
        let mut heads = self.parks;
        let glass = Tile {
            low: self.field.low + self.gap,
            high: self.field.high - self.gap,
        };
        for (local, head) in heads.iter_mut().enumerate() {
            *head = match phase {
                0 => blend(
                    self.source.tiles[self.slots[local]].unwrap(),
                    self.parks[local],
                    t,
                ),
                1 => self.parks[local],
                2 => blend(self.parks[local], self.landed[local], t),
                3 => match local {
                    1 | 2 | 4 => swap::moving_glass(
                        blend(self.cells[local], self.cells[local + 1], progress),
                        self.field,
                        glass,
                        self.gap,
                    ),
                    _ => self.landed[local],
                },
                _ => blend(
                    if matches!(local, 1 | 2 | 4) {
                        self.end_heads[local]
                    } else {
                        self.landed[local]
                    },
                    self.target.tiles[self.slots[local]].unwrap(),
                    t,
                ),
            };
        }
        let mut layout = self.source.clone();
        let mut tails = Vec::new();
        for (local, &id) in self.slots.iter().enumerate() {
            layout.tiles[id] = Some(heads[local]);
            layout.gutters[id] = Some(heads[local]);
            let own: Vec<_> = raw
                .iter()
                .filter(|(owner, _)| *owner == local)
                .map(|&(_, cell)| cell)
                .collect();
            let visible = super::visible_parts(&own, self.field, self.gap);
            tails.extend(
                visible
                    .into_iter()
                    .flat_map(|cell| transfer::subtract(cell, heads[local]))
                    .map(|cell| (id, cell)),
            );
        }
        (layout, tails)
    }
}
