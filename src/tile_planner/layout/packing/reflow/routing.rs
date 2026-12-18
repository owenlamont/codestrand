use glam::DVec2;

use super::{
    Layout,
    construct::Builder,
    swap::{Rect, Swap},
};

fn number(value: usize) -> f64 {
    f64::from(u32::try_from(value).expect("bounded column membership"))
}

/// `weights` scaled to sum to `total`, each at least `floor`: members a plain scale
/// would push below the floor stay at it and the rest share what is left in proportion.
fn scaled_above(weights: &[f64], total: f64, floor: f64) -> Option<Vec<f64>> {
    if number(weights.len()) * floor > total + 1e-9 {
        return None;
    }
    let mut pinned = vec![false; weights.len()];
    loop {
        let free: f64 = weights
            .iter()
            .zip(&pinned)
            .filter(|&(_, &pinned)| !pinned)
            .map(|(weight, _)| weight)
            .sum();
        let spare =
            total - floor * number(pinned.iter().filter(|&&pinned| pinned).count());
        let scale = spare / free;
        let mut changed = false;
        for (weight, pinned) in weights.iter().zip(&mut pinned) {
            if !*pinned && weight * scale < floor {
                *pinned = true;
                changed = true;
            }
        }
        if !changed {
            return Some(
                weights
                    .iter()
                    .zip(&pinned)
                    .map(
                        |(weight, &pinned)| if pinned { floor } else { weight * scale },
                    )
                    .collect(),
            );
        }
    }
}

impl Builder {
    /// Lays `members` out in column `index` between `left` and `right`, each as tall as
    /// its entry in `heights`, in the column's snake direction.
    fn stack(
        &self,
        layout: &mut Layout,
        members: &[usize],
        index: usize,
        (left, right): (f64, f64),
        heights: &[f64],
    ) {
        let mut cursor = 0.0;
        for (&id, &height) in members.iter().zip(heights) {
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

    /// Each member's height scaled so the members fill `total`, none below the minimum
    /// side; `None` when `total` cannot hold every member at the minimum.
    fn stretched(&self, members: &[usize], total: f64) -> Option<Vec<f64>> {
        let heights: Vec<_> = members
            .iter()
            .map(|&id| {
                let cell = self.cell(id);
                cell.high.y - cell.low.y
            })
            .collect();
        scaled_above(&heights, total, self.minimum())
    }

    /// `guest`'s column opened at `at`, beside column `index`: the guest stands alone at
    /// full height with its area, the rest stretch to full height beside it. An empty
    /// column at `at` takes the guest; otherwise a new column is inserted there.
    pub fn opening_target(
        &self,
        index: usize,
        at: usize,
        guest: usize,
    ) -> Option<Layout> {
        let mut columns = self.members();
        let cell = self.cell(guest);
        let (left, right) = (cell.low.x, cell.high.x);
        columns[index].retain(|&id| id != guest);
        let rest = columns[index].clone();
        let lowest = self.minimum_width(&[guest]);
        let highest = right - left - self.minimum_width(&rest);
        if lowest > highest {
            return None;
        }
        let share = (right - left) * (cell.high.y - cell.low.y) / self.height();
        let width = share.clamp(lowest, highest);
        let filling = columns.get(at).is_some_and(Vec::is_empty);
        let guest_left = if filling { at < index } else { at == index };
        let cut = if guest_left {
            left + width
        } else {
            right - width
        };
        if filling {
            columns[at] = vec![guest];
        } else {
            columns.insert(at, vec![guest]);
        }
        let donor = index + usize::from(at == index && !filling);
        let mut after = self.current.clone();
        let heights = self.stretched(&rest, self.height())?;
        let (guest_span, donor_span) = if guest_left {
            ((left, cut), (cut, right))
        } else {
            ((cut, right), (left, cut))
        };
        // Snake order flips every column after an inserted one; the cells stay put.
        let mut ordered = rest.clone();
        let mut ordered_heights = heights;
        if !filling && donor > at {
            ordered.reverse();
            ordered_heights.reverse();
        }
        self.stack(&mut after, &ordered, donor, donor_span, &ordered_heights);
        self.stack(&mut after, &[guest], at, guest_span, &[self.height()]);
        if !filling {
            for members in &mut columns[at + 1..] {
                members.reverse();
            }
        }
        Self::columns(&mut after, &columns);
        Some(after)
    }

    /// Widens column `index` until its rest and `guest` both fit side by side.
    pub fn prepare_opening(&mut self, index: usize, guest: usize) -> Option<()> {
        let rest: Vec<_> = self.members()[index]
            .iter()
            .copied()
            .filter(|&id| id != guest)
            .collect();
        let required = self.minimum_width(&rest) + self.minimum_width(&[guest]) + 0.01;
        let cell = self.cell(guest);
        if cell.high.x - cell.low.x < required {
            self.widen(&[index], required)?;
        }
        Some(())
    }

    /// The single member of column `source` closed into the adjacent end of
    /// `destination`, with its area, the destination's members squeezed beside it. The
    /// emptied column stays in place when `keep_empty`; otherwise it is removed.
    pub fn closing_target(
        &self,
        source: usize,
        destination: usize,
        keep_empty: bool,
    ) -> Option<Layout> {
        let mut columns = self.members();
        let guest = *columns[source].first()?;
        let rest = columns[destination].clone();
        let left = self.cell(columns[source.min(destination)][0]).low.x;
        let right = self.cell(columns[source.max(destination)][0]).high.x;
        let width = self.cell(guest).high.x - self.cell(guest).low.x;
        let room = self.height() - self.minimum() * number(rest.len());
        if room < self.minimum() {
            return None;
        }
        let height =
            (self.height() * width / (right - left)).clamp(self.minimum(), room);
        let heights = self.stretched(&rest, self.height() - height)?;
        if source < destination {
            columns[destination].insert(0, guest);
        } else {
            columns[destination].push(guest);
        }
        let index = if keep_empty {
            columns[source].clear();
            destination
        } else {
            columns.remove(source);
            for members in &mut columns[source..] {
                members.reverse();
            }
            destination - usize::from(source < destination)
        };
        let mut sizes: Vec<_> = rest
            .iter()
            .zip(heights)
            .map(|(&id, height)| (id, height))
            .collect();
        sizes.push((guest, height));
        let ordered: Vec<f64> = columns[index]
            .iter()
            .map(|id| {
                sizes
                    .iter()
                    .find(|(member, _)| member == id)
                    .map_or(0.0, |s| s.1)
            })
            .collect();
        let mut after = self.current.clone();
        self.stack(&mut after, &columns[index], index, (left, right), &ordered);
        Self::columns(&mut after, &columns);
        Some(after)
    }

    pub fn transfer_member(&mut self, source: usize, destination: usize) {
        let mut columns = self.members();
        if destination == columns.len() {
            if let [guest] = columns[source][..] {
                // A lone tile already stands alone, so only its column's label moves.
                columns[source].clear();
                columns.push(vec![guest]);
                Self::columns(&mut self.current, &columns);
            } else {
                self.open_column(source);
            }
            return;
        }
        if columns[source].len() == 1 {
            assert_eq!(source.abs_diff(destination), 1);
            let guest = columns[source][0];
            let merged = self
                .closing_target(source, destination, false)
                .expect("the destination has room for the closing tile");
            let motion = Swap::pivot(&self.current, &merged, guest, self.space, true)
                .expect("a singleton column pivots into its neighbour");
            self.exchange(motion);
            return;
        }
        if self.slide_member(source, destination).is_none() {
            self.transfer_adjacent(source, destination)
                .expect("adjacent transfer has supported head");
        }
    }

    /// Swaps every pair in `pairs` across the seam before column `seam` in one move. When
    /// the cuts between the pairs' rows don't line up, each row before the last pair's
    /// first takes the mean of its two heights, and the other rows share what is left of
    /// each column; the last pair can then flow past each other from one shared cut.
    /// `None` when the aligned rows leave a title or the minimum side without room.
    pub fn seam_swap(&mut self, seam: usize, pairs: &[[usize; 2]]) -> Option<()> {
        if let Some(motion) = Swap::landing(&self.current, pairs, self.space) {
            self.exchange(motion);
            return Some(());
        }
        let members = self.members();
        let height = |id: usize| {
            let cell = self.cell(id);
            cell.high.y - cell.low.y
        };
        // Each column's members from the shared end of the seam.
        let left: Vec<usize> = members[seam - 1].iter().rev().copied().collect();
        let right = &members[seam];
        let rows = pairs
            .iter()
            .map(|&[id, _]| left.iter().position(|&other| other == id))
            .max()??;
        let aligned: Vec<f64> = (0..rows)
            .map(|row| f64::midpoint(height(left[row]), height(right[row])))
            .collect();
        let shared: f64 = aligned.iter().sum();
        let mut layout = self.current.clone();
        for (index, from_end) in [(seam - 1, &left), (seam, right)] {
            let rest = &from_end[rows..];
            let mut heights = aligned.clone();
            heights.extend(self.stretched(rest, self.height() - shared)?);
            if index == seam - 1 {
                heights.reverse();
            }
            let cell = self.cell(from_end[0]);
            self.stack(
                &mut layout,
                &members[index],
                index,
                (cell.low.x, cell.high.x),
                &heights,
            );
        }
        let floor = self.minimum();
        if members[seam - 1..=seam].iter().flatten().any(|&id| {
            layout.tiles[id].is_none_or(|tile| !layout.head_fits(id, tile))
                || layout.gutters[id].is_none_or(|cell| {
                    Rect::from_tile(cell).high.y - Rect::from_tile(cell).low.y
                        < floor - 1e-6
                })
        }) {
            return None;
        }
        let motion = Swap::landing(&layout, pairs, self.space)?;
        self.resize(layout);
        self.exchange(motion);
        Some(())
    }

    /// Slides the end tile of column `source` into the matching end of the adjacent
    /// column `destination`, evening the two columns' widths first only when the seam
    /// leaves either below its minimum width: the guest keeps its
    /// rectangle, its source neighbour takes the band it leaves and the destination's
    /// end tile gives that band up. When the end tile is too short for that, the
    /// destination's members first take their heights after the slide, in proportion to
    /// their current heights, so the guest never shrinks. `None`, leaving the builder
    /// untouched, when either column's titles or the shortened end tile would not fit.
    pub fn slide_member(&mut self, source: usize, destination: usize) -> Option<()> {
        let columns = self.members();
        if columns[source].len() < 2
            || columns[destination].is_empty()
            || source.abs_diff(destination) != 1
        {
            return None;
        }
        let (guest, filler, yielder) = if source < destination {
            let guest = *columns[source].last()?;
            (
                guest,
                columns[source][columns[source].len() - 2],
                columns[destination][0],
            )
        } else {
            (
                columns[source][0],
                columns[source][1],
                *columns[destination].last()?,
            )
        };
        let mut target_columns = columns.clone();
        target_columns[source].retain(|&id| id != guest);
        if source < destination {
            target_columns[destination].insert(0, guest);
        } else {
            target_columns[destination].push(guest);
        }
        let left_column = source.min(destination);
        let right_column = source.max(destination);
        let left = self.cell(columns[left_column][0]).low.x;
        let right = self.cell(columns[right_column][0]).high.x;
        let floor =
            [left_column, right_column]
                .into_iter()
                .fold(0.0_f64, |floor, index| {
                    floor
                        .max(self.minimum_width(&columns[index]))
                        .max(self.minimum_width(&target_columns[index]))
                });
        // Keep the seam where it stands when both columns fit, so a slide straight after
        // another move never drags the seam back; otherwise even the widths.
        let seam = self.cell(columns[left_column][0]).high.x;
        let slide_at = |cut: f64| {
            if cut - left < floor || right - cut < floor {
                return None;
            }
            let span = |index: usize| {
                if index == left_column {
                    (left, cut)
                } else {
                    (cut, right)
                }
            };
            let mut aligned = self.current.clone();
            for index in [left_column, right_column] {
                let (low, high) = span(index);
                for &id in &columns[index] {
                    let mut cell = self.cell(id);
                    (cell.low.x, cell.high.x) = (low, high);
                    self.put(&mut aligned, id, cell);
                }
            }
            self.make_room_for_band(
                &mut aligned,
                destination,
                span(destination),
                [guest, yielder],
            )?;
            let after = self.slid(
                &aligned,
                span(destination),
                [guest, filler, yielder],
                &target_columns,
            )?;
            Swap::slide(&aligned, &after, guest, self.space)
                .map(|motion| (aligned, motion))
        };
        let (aligned, motion) = [seam, f64::midpoint(left, right)]
            .into_iter()
            .find_map(slide_at)?;
        self.resize(aligned);
        self.exchange(motion);
        Some(())
    }

    /// `aligned` after `guest` slides into the column span `span` of its destination:
    /// `filler` takes the band behind it and `yielder` gives the band up. `None` when a
    /// head no longer fits.
    fn slid(
        &self,
        aligned: &Layout,
        span: (f64, f64),
        [guest, filler, yielder]: [usize; 3],
        target_columns: &[Vec<usize>],
    ) -> Option<Layout> {
        let cell =
            |id: usize| Rect::from_tile(aligned.gutters[id].expect("aligned member"));
        let mut after = aligned.clone();
        let (low, high) = span;
        let mut slid = cell(guest);
        (slid.low.x, slid.high.x) = (low, high);
        self.put(&mut after, guest, slid);
        let mut grown = cell(filler);
        grown.low.y = grown.low.y.min(slid.low.y);
        grown.high.y = grown.high.y.max(slid.high.y);
        self.put(&mut after, filler, grown);
        let mut given = cell(yielder);
        if given.low.y < slid.low.y {
            given.high.y = slid.low.y;
        } else {
            given.low.y = slid.high.y;
        }
        self.put(&mut after, yielder, given);
        Self::columns(&mut after, target_columns);
        if [guest, filler, yielder]
            .into_iter()
            .any(|id| !after.head_fits(id, after.tiles[id].expect("slid member")))
        {
            return None;
        }
        Some(after)
    }

    /// When `yielder` is too short to give up `guest`'s band and keep the minimum side,
    /// stacks column `index` at the heights it will have once the band is gone, with the
    /// band still added to `yielder`, so a slide can take it whole. `None` when a
    /// member's title would not fit.
    fn make_room_for_band(
        &self,
        layout: &mut Layout,
        index: usize,
        span: (f64, f64),
        [guest, yielder]: [usize; 2],
    ) -> Option<()> {
        let height = |id: usize| {
            let cell = self.cell(id);
            cell.high.y - cell.low.y
        };
        let band = height(guest);
        if height(yielder) - band >= self.minimum() {
            return Some(());
        }
        let members = &self.members()[index];
        let mut heights = self.stretched(members, self.height() - band)?;
        heights[members.iter().position(|&id| id == yielder)?] += band;
        self.stack(layout, members, index, span, &heights);
        members
            .iter()
            .all(|&id| layout.head_fits(id, layout.tiles[id].expect("recut member")))
            .then_some(())
    }

    pub fn transfer_adjacent(
        &mut self,
        source: usize,
        destination: usize,
    ) -> Option<()> {
        let columns = self.members();
        if columns.iter().any(Vec::is_empty)
            || columns[source].len() < 2
            || source.abs_diff(destination) != 1
        {
            return None;
        }
        let guest = if source < destination {
            *columns[source].last().expect("transfer guest")
        } else {
            columns[source][0]
        };
        let left_column = source.min(destination);
        let right_column = source.max(destination);
        let mut left = self.cell(columns[left_column][0]).low.x;
        let mut right = self.cell(columns[right_column][0]).high.x;
        if right - left < 4.0 * self.minimum() {
            if number(columns.len() + 2) * self.minimum() > self.width() {
                return None;
            }
            self.widen(&[source, destination], 2.0 * self.minimum())?;
            left = self.cell(columns[left_column][0]).low.x;
            right = self.cell(columns[right_column][0]).high.x;
        }
        let height = (4.0 * self.minimum())
            .min(self.height() - self.minimum() * number(columns[source].len() - 1))
            .min(self.height() - self.minimum() * number(columns[destination].len()));
        if height < self.minimum() {
            return None;
        }
        let donor_share = (self.minimum() / height).max(0.5);
        let cut = left
            + (right - left)
                * if source == left_column {
                    donor_share
                } else {
                    1.0 - donor_share
                };
        let mut aligned = self.current.clone();
        for index in [source, destination] {
            self.column(
                &mut aligned,
                &columns[index],
                index,
                if index == left_column { left } else { cut },
                if index == left_column { cut } else { right },
                (index == source).then_some((guest, height)),
            );
        }
        self.resize(aligned);
        let mut target_columns = columns;
        target_columns[source].retain(|&id| id != guest);
        if source < destination {
            target_columns[destination].insert(0, guest);
        } else {
            target_columns[destination].push(guest);
        }
        let cut = left
            + (right - left)
                * if source == left_column {
                    1.0 - donor_share
                } else {
                    donor_share
                };
        let mut after = self.current.clone();
        for index in [source, destination] {
            self.column(
                &mut after,
                &target_columns[index],
                index,
                if index == left_column { left } else { cut },
                if index == left_column { cut } else { right },
                (index == destination).then_some((guest, height)),
            );
        }
        Self::columns(&mut after, &target_columns);
        let motion = Swap::transfer(&self.current, &after, guest, self.space)?;
        self.exchange(motion);
        Some(())
    }

    pub fn open_column(&mut self, source: usize) {
        let guest = *self.members()[source].last().expect("opening guest");
        self.open_column_at(source, source + 1, guest);
    }

    pub fn open_column_at(&mut self, source: usize, at: usize, guest: usize) {
        assert!(at == source || at == source + 1);
        self.prepare_opening(source, guest)
            .expect("column lanes fit the repository field");
        let after = self
            .opening_target(source, at, guest)
            .expect("both lanes fit the widened column");
        let motion = Swap::pivot(&self.current, &after, guest, self.space, false)
            .expect("the end tile pivots out of its column");
        self.exchange(motion);
    }

    #[cfg(test)]
    pub fn route(&mut self, target: &[Vec<usize>]) {
        while self.members() != target {
            let columns = self.members();
            assert_eq!(
                columns.iter().flatten().collect::<Vec<_>>(),
                target.iter().flatten().collect::<Vec<_>>()
            );
            let seams = columns.len().max(target.len()) - 1;
            let actual: Vec<usize> = (0..seams)
                .map(|seam| columns.iter().take(seam + 1).map(Vec::len).sum())
                .collect();
            let desired: Vec<usize> = (0..seams)
                .map(|seam| target.iter().take(seam + 1).map(Vec::len).sum())
                .collect();
            let potential: usize = actual
                .iter()
                .zip(&desired)
                .map(|(a, b)| a.abs_diff(*b))
                .sum();
            let mut next = None;
            for (seam, (&a, &b)) in actual.iter().zip(&desired).enumerate() {
                let candidate =
                    if a > b && seam < columns.len() && columns[seam].len() > 1 {
                        Some((seam, seam + 1))
                    } else if a < b
                        && seam + 1 < columns.len()
                        && (columns[seam + 1].len() > 1
                            || (seam + 1 >= target.len() && seam + 2 == columns.len()))
                    {
                        Some((seam + 1, seam))
                    } else {
                        None
                    };
                if let Some((source, destination)) = candidate
                    && (destination == columns.len()
                        || number(columns[destination].len() + 1) * self.minimum()
                            <= self.height())
                {
                    next = Some((source, destination));
                }
            }
            let (source, destination) =
                next.expect("downstream slack admits a cut-error-reducing transfer");
            self.transfer_member(source, destination);
            let columns = self.members();
            let remaining: usize = desired
                .iter()
                .enumerate()
                .map(|(seam, wanted)| {
                    columns
                        .iter()
                        .take(seam + 1)
                        .map(Vec::len)
                        .sum::<usize>()
                        .abs_diff(*wanted)
                })
                .sum();
            assert_eq!(remaining + 1, potential);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile_planner::{Space, timing::Move};

    fn concave_corners(quads: &[super::super::Tile]) -> usize {
        let mut points: Vec<_> = quads.iter().flat_map(|quad| quad.corners()).collect();
        points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        points.dedup_by(|a, b| a.abs_diff_eq(*b, 1e-6));
        points
            .into_iter()
            .filter(|point| {
                [-1.0, 1.0]
                    .into_iter()
                    .flat_map(|x| {
                        [-1.0, 1.0].map(|y| *point + glam::Vec2::new(x, y) * 2e-6)
                    })
                    .filter(|probe| {
                        quads.iter().any(|quad| {
                            probe.cmpgt(quad.low).all() && probe.cmplt(quad.high).all()
                        })
                    })
                    .count()
                    == 3
            })
            .count()
    }

    fn dense(gap: f32, opening: bool) -> Builder {
        let space = Space::new(gap, 1.0);
        let mut builder = Builder::new(Layout::default(), space);
        let mut count = 1;
        while number(count + 1) * builder.minimum() <= builder.height() {
            count += 1;
        }
        let total = if opening { count } else { 2 * count - 1 };
        let mut layout = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; total],
            gutters: vec![None; total],
            columns: Vec::new(),
        };
        let columns: Vec<Vec<usize>> = if opening {
            vec![(0..count).collect()]
        } else {
            vec![(0..count).collect(), (count..total).collect()]
        };
        let width = builder.width() / number(columns.len());
        for (index, members) in columns.iter().enumerate() {
            let left = builder.field.low.x + number(index) * width;
            builder.column(&mut layout, members, index, left, left + width, None);
        }
        Builder::columns(&mut layout, &columns);
        builder.current = layout;
        builder
    }

    fn glass_shares_edge(a: super::super::Tile, b: super::super::Tile) -> bool {
        (0..2).any(|axis| {
            let cross = 1 - axis;
            a.high[cross].min(b.high[cross]) > a.low[cross].max(b.low[cross])
                && ((a.high[axis] - b.low[axis]).abs() < 1e-6
                    || (b.high[axis] - a.low[axis]).abs() < 1e-6)
        })
    }

    fn assert_connected_glass(quads: &[super::super::Tile], tick: usize) {
        let mut reached = vec![false; quads.len()];
        reached[0] = true;
        for _ in 0..quads.len() {
            for a in 0..quads.len() {
                reached[a] |= (0..quads.len())
                    .any(|b| reached[b] && glass_shares_edge(quads[a], quads[b]));
            }
        }
        assert!(
            reached.into_iter().all(|value| value),
            "detached transfer glass at {tick}: {quads:?}"
        );
    }

    fn assert_transfer_glass(
        motion: &super::super::construct::Motion,
        tick: usize,
        field: super::super::Tile,
    ) {
        let frame = motion.sample(tick);
        let tails = motion.trails(tick);
        let rendered: Vec<_> = frame
            .tiles
            .iter()
            .flatten()
            .copied()
            .chain(tails.iter().map(|(_, cell)| *cell))
            .collect();
        for (index, cell) in rendered.iter().enumerate() {
            for other in &rendered[..index] {
                assert!(
                    (cell.high.min(other.high) - cell.low.max(other.low)).min_element()
                        <= 1e-6,
                    "overlapping transfer glass at {tick}: {cell:?}, {other:?}"
                );
            }
        }
        for &(id, tail) in &tails {
            assert!(
                tail.high.cmpgt(tail.low).all(),
                "inverted transfer glass at {tick}: {tail:?}"
            );
            assert!(
                tail.low.cmpge(field.low - glam::Vec2::splat(1e-6)).all()
                    && tail.high.cmple(field.high + glam::Vec2::splat(1e-6)).all(),
                "transfer glass outside field at {tick}: {tail:?}"
            );
            let quads: Vec<_> = std::iter::once(frame.tiles[id].unwrap())
                .chain(
                    tails
                        .iter()
                        .filter(|(owner, _)| *owner == id)
                        .map(|(_, cell)| *cell),
                )
                .collect();
            assert!(
                concave_corners(&quads) <= 1,
                "transfer is not an L at {tick}: {quads:?}"
            );
            assert_connected_glass(&quads, tick);
        }
    }

    /// Pixel size of `id`'s head on every tick of `motion`.
    fn head_sizes(
        motion: &super::super::construct::Motion,
        id: usize,
    ) -> Vec<glam::Vec2> {
        (0..=motion.duration())
            .map(|tick| motion.sample(tick).tiles[id].unwrap().pixels())
            .collect()
    }

    #[test]
    fn a_transfer_slides_the_guest_whole_into_the_next_column() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[10.0, 9.0, 5.0, 4.0],
            &[true; 4],
            &Layout::default(),
        );
        let mut builder = Builder::new(before.clone(), space);
        assert_eq!(builder.members(), vec![vec![0], vec![1], vec![2, 3]]);
        builder.transfer_member(2, 1);
        assert_eq!(builder.members(), vec![vec![0], vec![1, 2], vec![3]]);
        let slide = builder.moves.last().unwrap();
        assert_eq!(slide.duration(), space.motion.speed.ticks(Move::Transfer));
        let sizes = head_sizes(slide, 2);
        assert!(sizes.iter().all(|size| size.abs_diff_eq(sizes[0], 1e-3)));
        let field = builder.field.tile();
        for tick in 0..=slide.duration() {
            assert_transfer_glass(slide, tick, field);
        }
        super::super::sequence::Sequence::new(before, builder.current, builder.moves)
            .audit(space);
    }

    #[test]
    fn a_stack_of_three_opens_by_pivoting_its_end_tile() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 3],
            gutters: vec![None; 3],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        let (left, right) = (builder.field.low.x, builder.field.high.x);
        builder.column(&mut before, &[0, 1, 2], 0, left, right, None);
        Builder::columns(&mut before, &[vec![0, 1, 2]]);
        let mut builder = Builder::new(before.clone(), space);
        builder.open_column(0);
        assert_eq!(builder.members(), [vec![0, 1], vec![2]]);
        let Some(super::super::construct::Motion::Exchange(swap)) =
            builder.moves.last()
        else {
            panic!("the column opens with an exchange");
        };
        assert_eq!(swap.pivot_guest(), Some((2, false)));
        super::super::sequence::Sequence::new(before, builder.current, builder.moves)
            .audit(space);
    }

    #[test]
    fn a_column_opens_by_pivoting_its_end_tile_beside_the_rest() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[10.0, 8.0, 6.0],
            &[true; 3],
            &Layout::default(),
        );
        let mut builder = Builder::new(before.clone(), space);
        let source = builder
            .members()
            .iter()
            .position(|column| column.len() > 1)
            .expect("three tiles share a column");
        builder.open_column(source);
        let pivot = builder.moves.last().unwrap();
        assert_eq!(pivot.duration(), space.motion.speed.ticks(Move::ColumnOpen));
        super::super::sequence::Sequence::new(before, builder.current, builder.moves)
            .audit(space);
    }

    #[test]
    fn a_resize_after_a_column_open_moves_its_seam_before_the_pivot() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[10.0, 8.0, 6.0],
            &[true; 3],
            &Layout::default(),
        );
        let mut builder = Builder::new(before.clone(), space);
        let source = builder
            .members()
            .iter()
            .position(|column| column.len() > 1)
            .expect("three tiles share a column");
        builder.open_column(source);
        let guest = builder.members()[source + 1][0];
        let seam = builder.cell(guest).low.x;
        let mut after = builder.current.clone();
        for id in builder.members().into_iter().flatten() {
            let mut cell = builder.cell(id);
            if (cell.low.x - seam).abs() < 1e-6 {
                cell.low.x += 20.0;
            } else if (cell.high.x - seam).abs() < 1e-6 {
                cell.high.x += 20.0;
            }
            builder.put(&mut after, id, cell);
        }
        builder.resize(after);
        assert!(matches!(
            builder.moves.last(),
            Some(super::super::construct::Motion::Exchange(_))
        ));
        super::super::sequence::Sequence::new(before, builder.current, builder.moves)
            .audit(space);
    }

    #[test]
    fn a_column_open_takes_the_next_widths_and_leaves_its_row_cut_for_after() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            allow_title_gap: false,
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 3],
            gutters: vec![None; 3],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        let (left, right) = (builder.field.low.x, builder.field.high.x);
        builder.column(&mut before, &[0, 1, 2], 0, left, right, None);
        Builder::columns(&mut before, &[vec![0, 1, 2]]);
        let mut builder = Builder::new(before.clone(), space);
        let source = 0;
        builder.open_column(source);
        let guest = builder.members()[source + 1][0];
        let seam = builder.cell(guest).low.x;
        let [first, second] = builder.members()[source][..] else {
            panic!("two tiles stay stacked");
        };
        let (upper, lower) =
            if builder.cell(first).high.y <= builder.cell(second).low.y + 1e-6 {
                (first, second)
            } else {
                (second, first)
            };
        let cut = builder.cell(upper).high.y;
        let mut after = builder.current.clone();
        for id in builder.members().into_iter().flatten() {
            let mut cell = builder.cell(id);
            if (cell.low.x - seam).abs() < 1e-6 {
                cell.low.x += 20.0;
            } else if (cell.high.x - seam).abs() < 1e-6 {
                cell.high.x += 20.0;
            }
            if id == upper {
                cell.high.y = cut + 20.0;
            } else if id == lower {
                cell.low.y = cut + 20.0;
            }
            builder.put(&mut after, id, cell);
        }
        builder.resize(after.clone());
        let [
            ..,
            super::super::construct::Motion::Exchange(_),
            super::super::construct::Motion::Resize { before: landed, .. },
        ] = &builder.moves[..]
        else {
            panic!("the pivot comes before a resize of the row cut");
        };
        let edges = |layout: &Layout| {
            layout
                .gutters
                .iter()
                .flatten()
                .map(|cell| (cell.low.x, cell.high.x))
                .collect::<Vec<_>>()
        };
        assert_eq!(edges(landed), edges(&after));
        assert_eq!(builder.current.gutters, after.gutters);
        super::super::sequence::Sequence::new(before, builder.current, builder.moves)
            .audit(space);
    }

    #[test]
    fn opening_transfer_never_emits_inverted_glass() {
        let space = Space::new(4.0, 1.7);
        let before = super::super::endpoint::select(
            space,
            &[8.0, 4.0, 4.0],
            &[true; 3],
            &Layout::default(),
        );
        let mut builder = Builder::new(before, space);
        let source = builder
            .members()
            .iter()
            .position(|column| column.len() > 1)
            .expect("three tiles share a column");
        builder.open_column(source);
        let field = builder.field.tile();
        for motion in builder.moves {
            for tick in 0..=motion.duration() {
                assert_transfer_glass(&motion, tick, field);
            }
        }
    }

    #[test]
    fn opening_an_interior_column_preserves_physical_neighbour_order() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[10.0, 16.0, 4.0, 3.0, 3.0],
            &[true; 5],
            &Layout::default(),
        );
        let mut builder = Builder::new(before.clone(), space);
        assert_eq!(builder.members(), vec![vec![1], vec![0, 2], vec![3, 4]]);
        builder.open_column(1);
        assert_eq!(
            builder.members(),
            vec![vec![1], vec![0], vec![2], vec![4, 3]]
        );
        builder.roll(1, 0);
        builder.transfer_member(2, 3);
        assert_eq!(builder.members(), vec![vec![0], vec![1], vec![3, 4, 2]]);
        super::super::sequence::Sequence::new(before, builder.current, builder.moves)
            .audit(space);
    }

    fn assert_transfer_floors(builder: Builder, gap: f32, opening: bool) {
        for motion in builder.moves {
            for tick in 0..=motion.duration() {
                assert!(
                    motion
                        .sample(tick)
                        .tiles
                        .iter()
                        .flatten()
                        .all(|tile| tile.pixels().min_element() >= 16.0 - 0.001),
                    "gap={gap}, opening={opening}, tick={tick}"
                );
            }
        }
    }

    #[test]
    fn maximum_membership_transfers_open_and_close_with_gutters() {
        for gap in [0.0, 4.0, 20.0] {
            for opening in [false, true] {
                let mut builder = dense(gap, opening);
                eprintln!("transfer family gap={gap} opening={opening}");
                builder.transfer_member(0, 1);
                if opening {
                    builder.transfer_member(1, 0);
                }
                assert_transfer_floors(builder, gap, opening);
            }
        }
    }

    #[test]
    fn transfer_between_occupied_columns_keeps_every_head() {
        let space = Space::new(4.0, 1.0);
        let layout = super::super::endpoint::select(
            space,
            &[1.0; 8],
            &[true; 8],
            &Layout::default(),
        );
        let mut builder = Builder::new(layout, space);
        builder.transfer_member(0, 1);
        for motion in builder.moves {
            for tick in 0..=motion.duration() {
                assert_eq!(motion.sample(tick).tiles.iter().flatten().count(), 8);
            }
        }
    }
}
