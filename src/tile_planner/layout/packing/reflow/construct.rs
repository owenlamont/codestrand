use glam::{DVec2, Vec2};

use super::{
    Layout, Space, Tile,
    columns::Column,
    swap::{self, Rect, Swap},
};
use crate::tile_planner::model::{count, framing};
use crate::tile_planner::timing::Move;

#[derive(Debug)]
pub(super) enum Motion {
    Resize {
        before: Layout,
        after: Layout,
        ticks: usize,
        step: f32,
    },
    Exchange(Box<Swap>),
    Insert(Box<super::insert::Insert>),
    Across(Box<super::insert::across::Across>),
}

impl Motion {
    pub(super) fn heap_bytes(&self) -> u128 {
        match self {
            Self::Resize { before, after, .. } => {
                before.heap_bytes() + after.heap_bytes()
            }
            Self::Across(insert) => {
                std::mem::size_of::<super::insert::across::Across>() as u128
                    + insert.heap_bytes()
            }
            Self::Insert(insert) => {
                std::mem::size_of::<super::insert::Insert>() as u128
                    + insert.heap_bytes()
            }
            Self::Exchange(swap) => {
                std::mem::size_of::<Swap>() as u128 + swap.heap_bytes()
            }
        }
    }
    pub(super) fn source(&self) -> &Layout {
        match self {
            Self::Resize { before, .. } => before,
            Self::Exchange(swap) => swap.source(),
            Self::Insert(insert) => &insert.source,
            Self::Across(insert) => &insert.source,
        }
    }

    pub(super) fn participants(&self) -> Vec<usize> {
        match self {
            Self::Resize { .. } => Vec::new(),
            Self::Exchange(swap) => swap.participants(),
            Self::Insert(insert) => insert.participants(),
            Self::Across(insert) => insert.participants(),
        }
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        match self {
            Self::Resize { before, after, .. } => {
                before.retain_members(members);
                after.retain_members(members);
            }
            Self::Exchange(swap) => swap.retain_members(members),
            Self::Insert(insert) => insert.retain_members(members),
            Self::Across(insert) => insert.retain_members(members),
        }
    }
    pub(super) fn target(&self) -> &Layout {
        match self {
            Self::Resize { after, .. } => after,
            Self::Exchange(swap) => swap.target(),
            Self::Insert(insert) => &insert.target,
            Self::Across(insert) => &insert.target,
        }
    }
    pub(super) fn duration(&self) -> usize {
        match self {
            Self::Resize { ticks, .. } => *ticks,
            Self::Exchange(swap) => swap.duration(),
            Self::Insert(insert) => insert.duration(),
            Self::Across(insert) => insert.duration(),
        }
    }

    pub(super) fn sample(&self, tick: usize) -> Layout {
        match self {
            Self::Resize {
                before,
                after,
                ticks,
                step,
            } => {
                let mut result = if tick >= *ticks {
                    after.clone()
                } else {
                    before.advance_edges(after, tick, *step)
                };
                for (cell, head) in
                    result.gutters.iter_mut().zip(&mut result.tiles).filter(
                        |(cell, _)| {
                            cell.is_some_and(|tile| !tile.high.cmpgt(tile.low).all())
                        },
                    )
                {
                    *cell = None;
                    *head = None;
                }
                result
            }
            Self::Exchange(swap) => swap.sample(tick),
            Self::Insert(insert) => insert.frame(tick).0,
            Self::Across(insert) => insert.frame(tick).0,
        }
    }

    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        match self {
            Self::Resize { .. } => Vec::new(),
            Self::Exchange(swap) => swap.trails(tick),
            Self::Insert(insert) => insert.frame(tick).1,
            Self::Across(insert) => insert.frame(tick).1,
        }
    }
}

/// Whether a resize grows a new tile, closes an archived one, or only reshapes.
fn resize_kind(before: &Layout, after: &Layout) -> Move {
    let present =
        |cell: &Option<Tile>| cell.is_some_and(|cell| cell.high.cmpgt(cell.low).all());
    let pairs = || before.gutters.iter().zip(&after.gutters);
    if pairs().any(|(a, b)| !present(a) && present(b)) {
        Move::Birth
    } else if pairs().any(|(a, b)| present(a) && !present(b)) {
        Move::ArchiveClose
    } else {
        Move::Resize
    }
}

pub(super) struct Builder {
    pub current: Layout,
    pub moves: Vec<Motion>,
    pub space: Space,
    pub field: Rect,
}

impl Builder {
    pub fn new(current: Layout, space: Space) -> Self {
        let field = Rect::from_tile(space.field(super::super::GUTTER_MARGIN));
        Self {
            current,
            moves: Vec::new(),
            space,
            field,
        }
    }

    pub fn minimum(&self) -> f64 {
        self.current
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(id, tile)| {
                tile.map(|_| f64::from(self.current.minimum_head(id).y))
            })
            .fold(16.0, f64::max)
            + f64::from(self.space.gap)
            + 0.001
    }

    pub fn minimum_width(&self, members: &[usize]) -> f64 {
        members
            .iter()
            .map(|&id| f64::from(self.current.minimum_head(id).x))
            .fold(16.0, f64::max)
            + f64::from(self.space.gap)
            + 0.001
    }
    pub fn height(&self) -> f64 {
        self.field.high.y - self.field.low.y
    }
    pub fn width(&self) -> f64 {
        self.field.high.x - self.field.low.x
    }

    pub fn members(&self) -> Vec<Vec<usize>> {
        self.current
            .columns
            .iter()
            .map(|column| column.members().collect())
            .collect()
    }

    pub fn cell(&self, id: usize) -> Rect {
        Rect::from_tile(
            self.current.gutters[id].expect("active repository has territory"),
        )
    }

    pub fn put(&self, layout: &mut Layout, id: usize, cell: Rect) {
        let cell = cell.tile();
        let padding = (Vec2::splat(self.space.gap) / framing::VIEWPORT)
            .min((cell.high - cell.low).max(Vec2::ZERO) * 0.5);
        layout.gutters[id] = Some(cell);
        layout.tiles[id] = Some(Tile {
            low: cell.low + padding,
            high: cell.high - padding,
        });
    }

    pub fn resize(&mut self, after: Layout) {
        if self.current.can_align_to(&after) {
            let mut aligned = self.current.clone();
            for (cell, goal) in aligned
                .tiles
                .iter_mut()
                .zip(&after.tiles)
                .chain(aligned.gutters.iter_mut().zip(&after.gutters))
                .filter_map(|(cell, goal)| Some((cell.as_mut()?, goal.as_ref()?)))
            {
                cell.low.x = goal.low.x;
                cell.high.x = goal.high.x;
            }
            if aligned != after {
                self.resize(aligned);
            }
        }
        if let Some(Motion::Resize { before, .. }) = self.moves.last()
            && before.columns == after.columns
            && before.aligned_columns()
            && after.aligned_columns()
            && before
                .tiles
                .iter()
                .zip(&after.tiles)
                .all(|(a, b)| match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => {
                        a.pixels().min_element() >= 16.0
                            && b.pixels().min_element() >= 16.0
                    }
                    _ => false,
                })
        {
            let Some(Motion::Resize { before, .. }) = self.moves.pop() else {
                unreachable!()
            };
            self.current = before;
            self.retarget_last_resize(&after);
        }
        let travel = swap::edge_travel(&self.current, &after);
        if travel < 1e-5 {
            self.current = after;
            return;
        }
        let ticks = self
            .space
            .motion
            .speed
            .ticks(resize_kind(&self.current, &after));
        let mut resize = vec![Motion::Resize {
            before: self.current.clone(),
            after: after.clone(),
            ticks,
            step: travel / count(ticks),
        }];
        super::pivot::hoist_alignment(&mut self.moves, &mut resize, self.space);
        self.moves.extend(resize);
        self.current = after;
    }

    fn retarget_last_resize(&mut self, after: &Layout) {
        if let Some(Motion::Resize {
            before,
            after: intermediate,
            ticks,
            step,
        }) = self.moves.last_mut()
            && intermediate.columns == after.columns
            && before
                .gutters
                .iter()
                .zip(&intermediate.gutters)
                .all(|(a, b)| match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => {
                        a.low.y.to_bits() == b.low.y.to_bits()
                            && a.high.y.to_bits() == b.high.y.to_bits()
                    }
                    _ => false,
                })
        {
            for (layout, final_layout) in
                [(&mut *intermediate, &after), (&mut self.current, &after)]
            {
                for (cell, goal) in layout
                    .tiles
                    .iter_mut()
                    .zip(&final_layout.tiles)
                    .chain(layout.gutters.iter_mut().zip(&final_layout.gutters))
                    .filter_map(|(cell, goal)| Some((cell.as_mut()?, goal.as_ref()?)))
                {
                    cell.low.x = goal.low.x;
                    cell.high.x = goal.high.x;
                }
            }
            *ticks = self
                .space
                .motion
                .speed
                .ticks(resize_kind(before, intermediate));
            *step = swap::edge_travel(before, intermediate) / count(*ticks);
        }
    }

    pub fn exchange(&mut self, motion: Swap) {
        self.current = motion.sample(motion.duration());
        self.moves.push(Motion::Exchange(Box::new(motion)));
    }

    pub fn columns(layout: &mut Layout, members: &[Vec<usize>]) {
        layout.columns = members
            .iter()
            .enumerate()
            .map(|(index, members)| Column {
                rows: members.iter().map(|&id| vec![id]).collect(),
                reversed: vec![false; members.len()],
                upward: index % 2 == 1,
            })
            .collect();
    }

    pub fn column(
        &self,
        layout: &mut Layout,
        members: &[usize],
        index: usize,
        left: f64,
        right: f64,
        guest: Option<(usize, f64)>,
    ) {
        let (reserved, special) = guest.map_or((0.0, 0), |(_, height)| (height, 1));
        let ordinary = (self.height() - reserved)
            / f64::from(
                u32::try_from(members.len() - special).expect("bounded column"),
            );
        let mut cursor = 0.0;
        for &id in members {
            let height = guest
                .filter(|(guest, _)| *guest == id)
                .map_or(ordinary, |(_, height)| height);
            let low = if index % 2 == 1 {
                self.field.low.y + cursor
            } else {
                self.field.high.y - cursor - height
            };
            self.put(
                layout,
                id,
                Rect {
                    low: DVec2::new(left, low),
                    high: DVec2::new(right, low + height),
                },
            );
            cursor += height;
        }
    }

    /// Gives every column one pair of sides and the selected columns at least
    /// `floor` of width; `None` when the columns' title widths cannot all fit.
    pub fn widen(&mut self, selected: &[usize], floor: f64) -> Option<()> {
        let members = self.members();
        let widths: Vec<_> = members
            .iter()
            .map(|column| {
                if column.is_empty() {
                    return 0.0;
                }
                let cell = self.cell(column[0]);
                cell.high.x - cell.low.x
            })
            .collect();
        let floors: Vec<_> = (0..members.len())
            .map(|index| {
                if members[index].is_empty() {
                    0.0
                } else if selected.contains(&index) {
                    floor.max(self.minimum_width(&members[index]))
                } else {
                    self.minimum_width(&members[index])
                }
            })
            .collect();
        let required: f64 = floors.iter().sum();
        let surplus: f64 = widths
            .iter()
            .zip(&floors)
            .map(|(width, floor)| (width - floor).max(0.0))
            .sum();
        if required > self.width() || surplus <= 0.0 {
            return None;
        }
        let mut after = self.current.clone();
        let mut left = self.field.low.x;
        for ((column, width), minimum) in members.iter().zip(widths).zip(floors) {
            if column.is_empty() {
                continue;
            }
            let width = minimum
                + (width - minimum).max(0.0) * (self.width() - required) / surplus;
            for &id in column {
                let mut cell = self.cell(id);
                cell.low.x = left;
                cell.high.x = left + width;
                self.put(&mut after, id, cell);
            }
            left += width;
        }
        self.resize(after);
        Some(())
    }

    pub fn roll(&mut self, first: usize, second: usize) {
        self.try_roll(first, second)
            .expect("reference route has rolling lanes");
    }

    pub fn try_roll(&mut self, first: usize, second: usize) -> Option<()> {
        let original = self.current.clone();
        let members = self.members();
        let a = members
            .iter()
            .position(|column| column.contains(&first))
            .expect("first member");
        let b = members
            .iter()
            .position(|column| column.contains(&second))
            .expect("second member");
        if a == b {
            let cell = self.cell(first);
            let required = 2.0 * self.minimum_width(&[first, second]);
            if cell.high.x - cell.low.x < required {
                if members.iter().any(Vec::is_empty) {
                    return None;
                }
                self.widen(&[a], required)?;
            }
        } else if let Some(motion) =
            Swap::landing(&self.current, &[[first, second]], self.space)
        {
            self.exchange(motion);
            return Some(());
        } else if members[a].len() != 1 || members[b].len() != 1 {
            assert_eq!(a.abs_diff(b), 1);
            if members[a].len() == 1 || members[b].len() == 1 {
                let (source, destination) =
                    if members[a].len() > 1 { (a, b) } else { (b, a) };
                self.transfer_member(source, destination);
                self.roll(first, second);
                self.transfer_member(destination, source);
                let original = original.swapped(first, second);
                if original.heads_fit() {
                    self.resize(original);
                }
                return Some(());
            }
            let height_a = self.cell(first).high.y - self.cell(first).low.y;
            let height_b = self.cell(second).high.y - self.cell(second).low.y;
            let capacity = self.height()
                - self.minimum()
                    * f64::from(
                        u32::try_from(members[a].len().max(members[b].len()) - 1)
                            .expect("bounded column"),
                    );
            let band = f64::midpoint(height_a, height_b)
                .max(2.0 * self.minimum())
                .min(capacity);
            assert!(
                band >= 2.0 * self.minimum(),
                "two lanes fit the aligned seam"
            );
            let mut aligned = self.current.clone();
            for (column, guest) in [(a, first), (b, second)] {
                let cell = self.cell(guest);
                self.column(
                    &mut aligned,
                    &members[column],
                    column,
                    cell.low.x,
                    cell.high.x,
                    Some((guest, band)),
                );
            }
            self.resize(aligned);
        }
        let aligned = self.current.clone();
        let motion = Swap::landing(&self.current, &[[first, second]], self.space)?;
        self.exchange(motion);
        self.resize(aligned.swapped(first, second));
        let original = original.swapped(first, second);
        if original.heads_fit() {
            self.resize(original);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn staggered_columns_align_before_their_row_boundaries_move() {
        let space = super::Space::new(4.0, 1.0);
        let mut before = super::super::endpoint::select(
            space,
            &[1.0; 4],
            &[true; 4],
            &super::Layout::default(),
        );
        super::Builder::columns(&mut before, &[vec![0, 1], vec![2, 3]]);
        let mut builder = super::Builder::new(before.clone(), space);
        let cell = |left, bottom, right, top| super::Rect {
            low: builder.field.low
                + (builder.field.high - builder.field.low)
                    * glam::DVec2::new(left, bottom),
            high: builder.field.low
                + (builder.field.high - builder.field.low)
                    * glam::DVec2::new(right, top),
        };
        let mut after = before.clone();
        for (id, start, end) in [
            (0, cell(0.0, 0.0, 0.3, 0.5), cell(0.0, 0.0, 0.5, 0.4)),
            (1, cell(0.0, 0.5, 0.6, 1.0), cell(0.0, 0.4, 0.5, 1.0)),
            (2, cell(0.6, 0.5, 1.0, 1.0), cell(0.5, 0.6, 1.0, 1.0)),
            (3, cell(0.3, 0.0, 1.0, 0.5), cell(0.5, 0.0, 1.0, 0.6)),
        ] {
            builder.put(&mut before, id, start);
            builder.put(&mut after, id, end);
        }
        builder.current = before.clone();
        builder.resize(after.clone());
        super::super::sequence::Sequence::new(
            before.clone(),
            after.clone(),
            builder.moves,
        )
        .audit(space);
        let mut deferred = space;
        deferred.motion.max_reorder_lag = u32::MAX;
        let plan = super::super::search::constructive::plan(
            &before,
            &after,
            deferred,
            u128::MAX,
        )
        .expect("a staggered seam can straighten before the rows resize");
        super::super::sequence::Sequence::grouped(
            before,
            after,
            plan.motions,
            plan.groups,
        )
        .audit(deferred);
    }

    use super::*;

    #[test]
    /// A 30 px shared edge cannot pass two 16 px heads, so the rows align first.
    fn partial_seam_alignment_takes_one_resize() {
        let space = Space::new(4.0, 1.0);
        let mut source = Layout {
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 4],
            gutters: vec![None; 4],
            ..Layout::default()
        };
        let mut builder = Builder::new(source.clone(), space);
        builder.column(
            &mut source,
            &[0, 1],
            0,
            builder.field.low.x,
            200.0,
            Some((1, 30.0)),
        );
        builder.column(
            &mut source,
            &[2, 3],
            1,
            200.0,
            builder.field.high.x,
            Some((2, 350.0)),
        );
        Builder::columns(&mut source, &[vec![0, 1], vec![2, 3]]);
        builder.current = source.clone();
        builder.roll(1, 2);
        let Motion::Exchange(swap) = &builder.moves[1] else {
            panic!("alignment is followed by the rolling swap");
        };
        let alignment = &builder.moves[0];
        let alignment_peak = (1..=alignment.duration())
            .map(|tick| {
                swap::edge_travel(&alignment.sample(tick - 1), &alignment.sample(tick))
            })
            .fold(0.0_f32, f32::max);
        let lane_peak = (1..=swap.lane_ticks())
            .map(|tick| swap::edge_travel(&swap.sample(tick - 1), &swap.sample(tick)))
            .fold(0.0_f32, f32::max);
        assert_eq!(
            alignment.duration(),
            space
                .motion
                .speed
                .ticks(crate::tile_planner::timing::Move::Resize)
        );
        assert!(lane_peak <= swap::jump_px());
        assert!(alignment_peak <= swap::jump_px());
        let mut target = builder.current.clone();
        for (id, tile) in target
            .tiles
            .iter_mut()
            .enumerate()
            .chain(target.gutters.iter_mut().enumerate())
        {
            let tile = tile.as_mut().unwrap();
            if id == 0 || id == 2 {
                tile.high.x -= 3.0 / 640.0;
            } else {
                tile.low.x -= 3.0 / 640.0;
            }
        }
        builder.resize(target.clone());
        // The swap lands on the aligned cells; one resize then restores the rows and
        // shifts the seam together.
        assert_eq!(builder.moves.len(), 3);
        assert!(matches!(builder.moves[2], Motion::Resize { .. }));
        assert_eq!(builder.moves[2].target(), &target);
        super::super::sequence::Sequence::new(source, builder.current, builder.moves)
            .audit(space);
    }

    #[test]
    fn a_roll_beside_a_title_too_wide_for_two_lanes_is_refused() {
        let space = Space::new(4.0, 1.0);
        let mut stacked = Layout {
            minimum_heads: [Vec2::new(1000.0, 16.0), Vec2::splat(16.0)].into(),
            tiles: vec![None; 2],
            gutters: vec![None; 2],
            ..Layout::default()
        };
        let mut builder = Builder::new(stacked.clone(), space);
        let (left, right) = (builder.field.low.x, builder.field.high.x);
        builder.column(&mut stacked, &[0, 1], 0, left, right, None);
        Builder::columns(&mut stacked, &[vec![0, 1]]);
        builder.current = stacked;
        assert_eq!(builder.try_roll(0, 1), None);
    }

    #[test]
    fn preparation_resize_uses_the_swap_speed_curve() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[2.0, 1.0],
            &[true; 2],
            &Layout::default(),
        );
        let mut builder = Builder::new(before.clone(), space);
        builder.resize(before.swapped(0, 1));
        let motion = &builder.moves[0];
        let first = swap::edge_travel(&motion.sample(0), &motion.sample(1));
        let middle = motion.duration() / 2;
        let cruise =
            swap::edge_travel(&motion.sample(middle), &motion.sample(middle + 1));
        assert!((first - cruise).abs() < 0.001);
        for tick in 1..=motion.duration() {
            assert!(
                swap::edge_travel(&motion.sample(tick - 1), &motion.sample(tick))
                    <= swap::jump_px()
            );
        }
    }

    #[test]
    fn same_column_roll_preserves_survivor_minimum() {
        let space = Space::new(4.0, 1.0);
        let opening = super::super::endpoint::select(
            space,
            &[2.0, 1.0],
            &[true; 2],
            &Layout::default(),
        );
        let mut builder = Builder::new(opening, space);
        builder.roll(0, 1);
        for motion in builder.moves {
            for tick in 0..=motion.duration() {
                assert!(
                    motion
                        .sample(tick)
                        .tiles
                        .into_iter()
                        .flatten()
                        .all(|tile| tile.pixels().min_element() >= 16.0 - 0.001)
                );
            }
        }
    }
}
