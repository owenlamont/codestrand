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

/// Whether `motion` only resizes tiles in place, with no birth, archive or column change.
fn shares_only(motion: &Motion) -> bool {
    matches!(motion, Motion::Resize { before, after, .. }
        if before.columns == after.columns && resize_kind(before, after) == Move::Resize)
}

/// Whether a head's centre turns back by more than 2 px a tick between two
/// consecutive ticks of `motions` played in turn, or where they take over from the
/// motion before or hand over to the one after: the reversal a viewer sees as a jolt.
fn jolts(motions: &[&Motion], before: Option<&Motion>, after: Option<&Motion>) -> bool {
    let centres = |layout: Layout| {
        layout
            .tiles
            .iter()
            .map(|tile| {
                tile.map(|tile| (tile.low + tile.high) * framing::VIEWPORT * 0.25)
            })
            .collect::<Vec<_>>()
    };
    let lead = before.map(|before| before.sample(before.duration().saturating_sub(1)));
    let tail = after.map(|after| after.sample(1.min(after.duration())));
    let mut frames = lead
        .into_iter()
        .chain(motions.iter().enumerate().flat_map(|(index, motion)| {
            (usize::from(index > 0)..=motion.duration()).map(|tick| motion.sample(tick))
        }))
        .chain(tail)
        .map(centres);
    let Some(mut previous) = frames.next() else {
        return false;
    };
    let mut steps = vec![Vec2::ZERO; previous.len()];
    for next in frames {
        for ((before, after), last) in previous.iter().zip(&next).zip(&mut steps) {
            let (Some(before), Some(after)) = (before, after) else {
                continue;
            };
            let step = *after - *before;
            if (0..2).any(|axis| {
                step[axis] * last[axis] < 0.0
                    && step[axis].abs() > 2.0
                    && last[axis].abs() > 2.0
            }) {
                return true;
            }
            *last = step;
        }
        previous = next;
    }
    false
}

/// How often an edge of a tile's footprint, its cell and trails together, turns back
/// by more than half a pixel between two consecutive ticks of `motions` played in turn,
/// counting the handover from `before` and to `after`.
fn edge_flips(
    motions: &[&Motion],
    before: Option<&Motion>,
    after: Option<&Motion>,
) -> usize {
    let footprint = |motion: &Motion, tick: usize| {
        let layout = motion.sample(tick);
        let trails = motion.trails(tick);
        layout
            .gutters
            .iter()
            .enumerate()
            .map(|(id, cell)| {
                cell.map(|cell| {
                    let bounds = trails.iter().filter(|(owner, _)| *owner == id).fold(
                        cell,
                        |bounds, (_, trail)| Tile {
                            low: bounds.low.min(trail.low),
                            high: bounds.high.max(trail.high),
                        },
                    );
                    let pixels = framing::VIEWPORT * 0.5;
                    [bounds.low * pixels, bounds.high * pixels]
                })
            })
            .collect::<Vec<_>>()
    };
    let lead =
        before.map(|before| footprint(before, before.duration().saturating_sub(1)));
    let tail = after.map(|after| footprint(after, 1.min(after.duration())));
    let played = motions.iter().enumerate().flat_map(|(index, motion)| {
        (usize::from(index > 0)..=motion.duration()).map(|tick| footprint(motion, tick))
    });
    let mut frames = lead.into_iter().chain(played).chain(tail);
    let Some(mut previous) = frames.next() else {
        return 0;
    };
    let mut steps = vec![[Vec2::ZERO; 2]; previous.len()];
    let mut flips = 0;
    for next in frames {
        for ((before, after), last) in previous.iter().zip(&next).zip(&mut steps) {
            let (Some(before), Some(after)) = (before, after) else {
                continue;
            };
            for corner in 0..2 {
                let step = after[corner] - before[corner];
                flips += (0..2)
                    .filter(|&axis| {
                        step[axis] * last[corner][axis] < 0.0
                            && step[axis].abs() > 0.5
                            && last[corner][axis].abs() > 0.5
                    })
                    .count();
                last[corner] = step;
            }
        }
        previous = next;
    }
    flips
}

/// Folds the share resizes that follow a move into the move itself, so its tiles land
/// straight in their resized cells while every other tile resizes alongside; a move
/// that cannot carry them keeps them after it. Each motion stays in its edge.
pub(super) fn fold_share_resizes(edges: &mut [(super::sequence::Group, Vec<Motion>)]) {
    let mut flat: Vec<(usize, Motion)> = edges
        .iter_mut()
        .enumerate()
        .flat_map(|(edge, (_, moves))| {
            moves.drain(..).map(move |motion| (edge, motion))
        })
        .collect();
    let mut index = 0;
    while index < flat.len() {
        let resizes = flat[index + 1..]
            .iter()
            .take_while(|(_, motion)| shares_only(motion))
            .count();
        let folded = (1..=resizes).rev().find_map(|count| {
            let chained = flat[index..=index + count]
                .windows(2)
                .all(|pair| pair[0].1.target() == pair[1].1.source());
            let target = flat[index + count].1.target();
            let carried = match &flat[index].1 {
                _ if !chained => None,
                Motion::Exchange(swap) => swap
                    .retargeted(target)
                    .map(|swap| Motion::Exchange(Box::new(swap))),
                Motion::Insert(insert) => insert
                    .retargeted(target)
                    .map(|insert| Motion::Insert(Box::new(insert))),
                _ => None,
            };
            let before = index.checked_sub(1).map(|previous| &flat[previous].1);
            let after = flat.get(index + count + 1).map(|(_, after)| after);
            let unfolded: Vec<&Motion> = flat[index..=index + count]
                .iter()
                .map(|(_, motion)| motion)
                .collect();
            // A fold that adds footprint flips still wins when it removes a jolt.
            carried
                .filter(|motion| !jolts(&[motion], before, after))
                .filter(|motion| {
                    edge_flips(&[motion], before, after)
                        <= edge_flips(&unfolded, before, after)
                        || jolts(&unfolded, before, after)
                })
                .map(|motion| (count, motion))
        });
        if let Some((count, motion)) = folded {
            flat[index].1 = motion;
            flat.drain(index + 1..=index + count);
        }
        index += 1;
    }
    for (edge, motion) in flat {
        edges[edge].1.push(motion);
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

    /// `layout` with `columns` restacked: the seam between the first two columns at
    /// `seam` of the field's width, and each tile's height in proportion to its weight.
    pub(in super::super) fn restacked(
        layout: &Layout,
        space: Space,
        columns: &[Vec<usize>],
        seam: f64,
        weights: &[f64],
    ) -> Layout {
        let builder = Builder::new(layout.clone(), space);
        let mut after = layout.clone();
        let cut = builder.field.low.x + builder.width() * seam;
        for (index, members) in columns.iter().enumerate() {
            let (left, right) = if index == 0 {
                (builder.field.low.x, cut)
            } else {
                (cut, builder.field.high.x)
            };
            let total: f64 = members.iter().map(|&id| weights[id]).sum();
            let mut cursor = 0.0;
            for &id in members {
                let height = builder.height() * weights[id] / total;
                let low = if index % 2 == 1 {
                    builder.field.low.y + cursor
                } else {
                    builder.field.high.y - cursor - height
                };
                builder.put(
                    &mut after,
                    id,
                    Rect {
                        low: DVec2::new(left, low),
                        high: DVec2::new(right, low + height),
                    },
                );
                cursor += height;
            }
        }
        Builder::columns(&mut after, columns);
        after
    }

    /// Folds `moves`, a move and the share resizes after it, and asserts that a fold
    /// keeps every rule on every tick: legal geometry, no centre reversal, edge travel
    /// within the jump limit, and a landing on the resize's end. Returns whether the
    /// move took the resizes.
    pub(in super::super) fn folds_cleanly(
        from: &Layout,
        moves: Vec<Motion>,
        space: Space,
    ) -> bool {
        let count = moves.len();
        let target = moves.last().expect("a move to fold").target().clone();
        let mut edges =
            vec![(super::super::sequence::Group::new(0, from, &target), moves)];
        fold_share_resizes(&mut edges);
        let folded = edges.pop().unwrap().1;
        if folded.len() == count {
            return false;
        }
        assert_eq!(folded.len(), 1, "every resize folds into the move");
        let motion = &folded[0];
        assert_eq!(motion.sample(motion.duration()), target);
        let centres = |tick: usize| {
            motion
                .sample(tick)
                .tiles
                .iter()
                .map(|tile| {
                    tile.map(|tile| (tile.low + tile.high) * framing::VIEWPORT * 0.25)
                })
                .collect::<Vec<_>>()
        };
        let mut previous = centres(0);
        let mut steps = vec![Vec2::ZERO; previous.len()];
        for tick in 1..=motion.duration() {
            assert!(
                swap::edge_travel(&motion.sample(tick - 1), &motion.sample(tick))
                    <= swap::jump_px(),
                "edge jump at {tick}"
            );
            let next = centres(tick);
            for (id, (before, after)) in previous.iter().zip(&next).enumerate() {
                let (Some(before), Some(after)) = (before, after) else {
                    continue;
                };
                let step = *after - *before;
                for axis in 0..2 {
                    assert!(
                        !(step[axis] * steps[id][axis] < 0.0
                            && step[axis].abs() > 2.0
                            && steps[id][axis].abs() > 2.0),
                        "tile {id} reverses on axis {axis} at {tick}: {:?} -> {step:?}",
                        steps[id]
                    );
                }
                steps[id] = step;
            }
            previous = next;
        }
        super::super::sequence::Sequence::new(from.clone(), target, folded)
            .audit(space);
        true
    }

    proptest::proptest! {
        #![proptest_config(crate::tile_planner::property_config(32))]
        /// Any swap of two stacked tiles carries the share resize after it, landing
        /// straight in the resized cells while every other tile resizes alongside.
        #[test]
        fn a_stacked_swap_folds_its_share_resize(
            weights in proptest::array::uniform5(1.0_f64..8.0),
            ends in proptest::array::uniform5(1.0_f64..8.0),
            seam in 0.35_f64..0.65,
            end_seam in 0.35_f64..0.65,
            pair in 0_usize..2,
            upper in proptest::bool::ANY,
        ) {
            let space = Space::new(4.0, 1.0);
            let columns = [vec![0, 1, 2], vec![3, 4]];
            let base = super::super::endpoint::select(space, &[1.0; 5], &[true; 5], &Layout::default());
            let from = restacked(&base, space, &columns, seam, &weights);
            proptest::prop_assume!(from.heads_fit());
            let [a, b] = if upper { [pair, pair + 1] } else { [3, 4] };
            let Some(swap) = Swap::landing(&from, &[[a, b]], space) else {
                return Err(proptest::test_runner::TestCaseError::reject("no landing"));
            };
            let mut swapped = columns.clone();
            for column in &mut swapped {
                for id in column.iter_mut() {
                    *id = if *id == a { b } else if *id == b { a } else { *id };
                }
            }
            let target = restacked(swap.target(), space, &swapped, end_seam, &ends);
            proptest::prop_assume!(target.heads_fit());
            let landing = swap.target().clone();
            let resize = Motion::Resize {
                before: landing.clone(),
                after: target.clone(),
                ticks: 16,
                step: swap::edge_travel(&landing, &target) / 16.0,
            };
            // About one in eight folds would jolt a head and keeps the resize after it.
            proptest::prop_assume!(folds_cleanly(
                &from,
                vec![Motion::Exchange(Box::new(swap)), resize],
                space
            ));
        }
    }
}

#[cfg(test)]
mod slide_fold_tests {
    use super::tests::{folds_cleanly, restacked};
    use super::*;

    proptest::proptest! {
        #![proptest_config(crate::tile_planner::property_config(32))]
        /// Any slide across a column seam carries the share resize after it.
        #[test]
        fn a_slide_folds_its_share_resize(
            weights in proptest::array::uniform5(1.0_f64..8.0),
            ends in proptest::array::uniform5(1.0_f64..8.0),
            seam in 0.35_f64..0.65,
            end_seam in 0.35_f64..0.65,
            rightward in proptest::bool::ANY,
        ) {
            let space = Space::new(4.0, 1.0);
            let columns = [vec![0, 1, 2], vec![3, 4]];
            let base = super::super::endpoint::select(space, &[1.0; 5], &[true; 5], &Layout::default());
            let from = restacked(&base, space, &columns, seam, &weights);
            proptest::prop_assume!(from.heads_fit());
            let mut builder = Builder::new(from.clone(), space);
            let (source, destination) = if rightward { (0, 1) } else { (1, 0) };
            proptest::prop_assume!(builder.slide_member(source, destination).is_some());
            let moved = builder.members();
            let target = restacked(&builder.current, space, &moved, end_seam, &ends);
            proptest::prop_assume!(target.heads_fit());
            let mut moves = std::mem::take(&mut builder.moves);
            moves.retain(|motion| matches!(motion, Motion::Exchange(_)));
            let start = moves[0].source().clone();
            let landing = builder.current.clone();
            moves.push(Motion::Resize {
                before: landing.clone(),
                after: target.clone(),
                ticks: 16,
                step: swap::edge_travel(&landing, &target) / 16.0,
            });
            // About one in twenty-five folds would jolt a head and keeps the resize.
            proptest::prop_assume!(folds_cleanly(&start, moves, space));
        }
    }
}

#[cfg(test)]
mod insert_fold_tests {
    use super::tests::{folds_cleanly, restacked};
    use super::*;

    proptest::proptest! {
        #![proptest_config(crate::tile_planner::property_config(32))]
        /// Any insert of a tile past two others in its column carries the share resize
        /// after it.
        #[test]
        fn an_insert_folds_its_share_resize(
            weights in proptest::array::uniform5(1.0_f64..8.0),
            ends in proptest::array::uniform5(1.0_f64..8.0),
            seam in 0.35_f64..0.65,
            end_seam in 0.35_f64..0.65,
            downward in proptest::bool::ANY,
        ) {
            let space = Space::new(4.0, 1.0);
            let columns = [vec![0, 1, 2], vec![3, 4]];
            let base = super::super::endpoint::select(space, &[1.0; 5], &[true; 5], &Layout::default());
            let from = restacked(&base, space, &columns, seam, &weights);
            proptest::prop_assume!(from.heads_fit());
            let (guest, passed) = if downward { (0, [1, 2]) } else { (2, [0, 1]) };
            let Some(insert) = super::super::insert::Insert::plan(&from, guest, &passed, space) else {
                return Err(proptest::test_runner::TestCaseError::reject("no insert"));
            };
            let moved: Vec<Vec<usize>> = insert
                .target
                .columns
                .iter()
                .map(|column| column.members().collect())
                .collect();
            let target = restacked(&insert.target, space, &moved, end_seam, &ends);
            proptest::prop_assume!(target.heads_fit());
            let landing = insert.target.clone();
            let resize = Motion::Resize {
                before: landing.clone(),
                after: target.clone(),
                ticks: 16,
                step: swap::edge_travel(&landing, &target) / 16.0,
            };
            // About one in four folds would jolt a head and keeps the resize after it.
            proptest::prop_assume!(folds_cleanly(
                &from,
                vec![Motion::Insert(Box::new(insert)), resize],
                space
            ));
        }
    }
}

#[cfg(test)]
mod liquid_fold_tests {
    use super::tests::{folds_cleanly, restacked};
    use super::*;

    /// Whether the liquid swap of `pair` folds the share resize after it, checked clean
    /// when it does; `None` when the pair has no liquid swap or a layout has no room.
    fn folds(
        weights: [f64; 5],
        ends: [f64; 5],
        seams: [f64; 2],
        [a, b]: [usize; 2],
    ) -> Option<bool> {
        let space = Space::new(4.0, 1.0);
        let columns = [vec![0, 1, 2], vec![3, 4]];
        let base = super::super::endpoint::select(
            space,
            &[1.0; 5],
            &[true; 5],
            &Layout::default(),
        );
        let from = restacked(&base, space, &columns, seams[0], &weights);
        let swap = Swap::landing(&from, &[[a, b]], space)
            .filter(|swap| from.heads_fit() && !swap.liquids().is_empty())?;
        let swapped: Vec<Vec<usize>> = columns
            .iter()
            .map(|column| {
                column
                    .iter()
                    .map(|&id| {
                        if id == a {
                            b
                        } else if id == b {
                            a
                        } else {
                            id
                        }
                    })
                    .collect()
            })
            .collect();
        let target = restacked(swap.target(), space, &swapped, seams[1], &ends);
        let landing = swap.target().clone();
        let resize = Motion::Resize {
            before: landing.clone(),
            after: target.clone(),
            ticks: 16,
            step: swap::edge_travel(&landing, &target) / 16.0,
        };
        target.heads_fit().then(|| {
            folds_cleanly(&from, vec![Motion::Exchange(Box::new(swap)), resize], space)
        })
    }

    proptest::proptest! {
        #![proptest_config(crate::tile_planner::property_config(32))]
        /// Any liquid swap across a column seam that carries the share resize after it
        /// lands cleanly in the resized cells.
        #[test]
        fn a_liquid_swap_folds_its_share_resize_cleanly(
            weights in proptest::array::uniform5(1.0_f64..8.0),
            ends in proptest::array::uniform5(1.0_f64..8.0),
            seams in proptest::array::uniform2(0.35_f64..0.65),
            a in 0_usize..3,
            b in 3_usize..5,
        ) {
            proptest::prop_assume!(folds(weights, ends, seams, [a, b]).is_some());
        }
    }

    #[test]
    fn a_liquid_swap_and_a_small_resize_fold_into_one_move() {
        let weights = [3.0, 2.0, 4.0, 3.0, 5.0];
        let ends = [3.0, 2.0, 4.6, 3.0, 5.0];
        assert_eq!(folds(weights, ends, [0.5, 0.5], [2, 4]), Some(true));
    }
}
