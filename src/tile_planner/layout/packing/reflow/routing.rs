use super::{Layout, construct::Builder, swap::Swap};

fn number(value: usize) -> f64 {
    f64::from(u32::try_from(value).expect("bounded column membership"))
}

impl Builder {
    fn opening_height(&self, count: usize) -> f64 {
        let minimum = self.minimum();
        let available = self.height() - minimum * number(count - 1);
        let required = minimum * self.height() / (0.75 * (self.height() + minimum));
        // Equalise midpoint guest width (3hW/4H) and survivor width ((1 - 2h/H)W).
        (self.height() * 4.0 / 11.0)
            .max(required)
            .min(f64::midpoint(available, required))
    }

    fn opening_target(
        &self,
        source: &Layout,
        index: usize,
        at: usize,
        guest: usize,
    ) -> Layout {
        let cell = super::swap::Rect::from_tile(
            source.gutters[guest].expect("guest territory"),
        );
        let height = cell.high.y - cell.low.y;
        let width = (cell.high.x - cell.low.x) * 2.0 * height / self.height();
        let cut = if at == index {
            cell.low.x + width
        } else {
            cell.high.x - width
        };
        let mut after = source.clone();
        let mut columns: Vec<Vec<_>> = source
            .columns
            .iter()
            .map(|column| column.members().collect())
            .collect();
        columns[index].retain(|&id| id != guest);
        columns.insert(at, vec![guest]);
        for members in &mut columns[at + 1..] {
            members.reverse();
        }
        let donor = index + usize::from(at == index);
        self.column(
            &mut after,
            &columns[donor],
            donor,
            if at == index { cut } else { cell.low.x },
            if at == index { cell.high.x } else { cut },
            None,
        );
        self.column(
            &mut after,
            &[guest],
            at,
            if at == index { cell.low.x } else { cut },
            if at == index { cut } else { cell.high.x },
            None,
        );
        Self::columns(&mut after, &columns);
        after
    }

    fn prepare_opening(&mut self, index: usize, guest: usize) {
        let columns = self.members();
        let height = self.opening_height(columns[index].len());
        let required = self.minimum_width(&columns[index]) * self.height()
            / (0.75 * height)
            + 0.01;
        let cell = self.cell(guest);
        if cell.high.x - cell.low.x < required {
            self.widen(&[index], required)
                .expect("column lanes fit the repository field");
        }
        let cell = self.cell(guest);
        let mut after = self.current.clone();
        self.column(
            &mut after,
            &columns[index],
            index,
            cell.low.x,
            cell.high.x,
            Some((guest, height)),
        );
        self.resize(after);
    }

    fn closing_target(&self, source: usize, destination: usize) -> Layout {
        let mut columns = self.members();
        assert_eq!(columns[source].len(), 1);
        let guest = columns[source][0];
        let left = self.cell(columns[source.min(destination)][0]).low.x;
        let right = self.cell(columns[source.max(destination)][0]).high.x;
        if source < destination {
            columns[destination].insert(0, guest);
        } else {
            columns[destination].push(guest);
        }
        columns.remove(source);
        for members in &mut columns[source..] {
            members.reverse();
        }
        let index = destination - usize::from(source < destination);
        let height = self.opening_height(columns[index].len());
        let mut after = self.current.clone();
        self.column(
            &mut after,
            &columns[index],
            index,
            left,
            right,
            Some((guest, height)),
        );
        Self::columns(&mut after, &columns);
        after
    }

    pub fn transfer_member(&mut self, source: usize, destination: usize) {
        let columns = self.members();
        if destination == columns.len() {
            self.open_column(source);
            return;
        }
        if columns[source].len() == 1 {
            assert_eq!(source.abs_diff(destination), 1);
            let guest = columns[source][0];
            let merged = self.closing_target(source, destination);
            let donor = destination - usize::from(source < destination);
            let mut preparation = Self::new(merged, self.space);
            preparation.prepare_opening(donor, guest);
            let aligned =
                preparation.opening_target(&preparation.current, donor, source, guest);
            self.resize(aligned);
            let motion = Swap::transfer(
                &self.current,
                &preparation.current,
                guest,
                self.space.gap,
            )
            .expect("reverse opening closes an adjacent singleton");
            self.exchange(motion);
            return;
        }
        self.transfer_adjacent(source, destination)
            .expect("adjacent transfer has supported head");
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
        let motion = Swap::transfer(&self.current, &after, guest, self.space.gap)?;
        self.exchange(motion);
        Some(())
    }

    pub fn open_column(&mut self, source: usize) {
        let guest = *self.members()[source].last().expect("opening guest");
        self.open_column_at(source, source + 1, guest);
    }

    pub fn open_column_at(&mut self, source: usize, at: usize, guest: usize) {
        assert!(at == source || at == source + 1);
        self.prepare_opening(source, guest);
        let after = self.opening_target(&self.current, source, at, guest);
        let motion = Swap::transfer(&self.current, &after, guest, self.space.gap)
            .expect("aligned column opening has supported head");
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
    use crate::tile_planner::Space;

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
            speed: crate::tile_planner::EdgeSpeed::default(),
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

    #[test]
    fn opening_transfer_never_emits_inverted_glass() {
        let space = Space::new(4.0, 1.7);
        let before = super::super::endpoint::select(
            space,
            &[8.0, 4.0],
            &[true; 2],
            &Layout::default(),
        );
        let mut builder = Builder::new(before, space);
        builder.open_column(0);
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
            &[10.0, 12.0, 4.0, 2.0, 2.0],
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
