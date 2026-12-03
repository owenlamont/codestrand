#[cfg(test)]
use super::Layout;
use super::{construct::Builder, swap::Rect};

impl Builder {
    pub(super) fn archive(&mut self, id: usize) {
        let mut columns = self.members();
        let column = columns
            .iter()
            .position(|members| members.contains(&id))
            .expect("archive member");
        let position = columns[column]
            .iter()
            .position(|&member| member == id)
            .expect("archive position");
        let departing = self.cell(id);
        let mut after = self.current.clone();
        let mut zero = departing;
        if columns[column].len() > 1 {
            let neighbor =
                columns[column][if position == 0 { 1 } else { position - 1 }];
            let cell = self.cell(neighbor);
            self.put(
                &mut after,
                neighbor,
                Rect {
                    low: cell.low.min(departing.low),
                    high: cell.high.max(departing.high),
                },
            );
            if cell.low.y + cell.high.y > departing.low.y + departing.high.y {
                zero.high.y = zero.low.y;
            } else {
                zero.low.y = zero.high.y;
            }
            columns[column].retain(|&member| member != id);
        } else if columns.len() > 1 {
            let width = departing.high.x - departing.low.x;
            let scale = self.width() / (self.width() - width);
            for &member in columns.iter().flatten().filter(|&&member| member != id) {
                let mut cell = self.cell(member);
                let right =
                    cell.low.x + cell.high.x > departing.low.x + departing.high.x;
                let offset = if right { width } else { 0.0 };
                cell.low.x =
                    self.field.low.x + (cell.low.x - self.field.low.x - offset) * scale;
                cell.high.x = self.field.low.x
                    + (cell.high.x - self.field.low.x - offset) * scale;
                self.put(&mut after, member, cell);
            }
            zero.low.x =
                self.field.low.x + (departing.low.x - self.field.low.x) * scale;
            zero.high.x = zero.low.x;
            columns.remove(column);
            for members in &mut columns[column..] {
                members.reverse();
            }
        } else {
            zero.high.x = zero.low.x;
            columns.clear();
        }
        self.put(&mut after, id, zero);
        Self::columns(&mut after, &columns);
        self.resize(after);
        self.current.tiles[id] = None;
        self.current.gutters[id] = None;
    }

    #[cfg(test)]
    fn insert_members(&mut self, target: &Layout, arriving: Vec<usize>) -> usize {
        let mut insertion = Self::new(target.clone(), self.space);
        for id in arriving {
            insertion.archive(id);
        }
        let swaps = self.construct(&insertion.current);
        for motion in insertion.moves.into_iter().rev() {
            let super::construct::Motion::Resize { before, after, .. } = motion else {
                unreachable!("removing a target slot only resizes its neighbours");
            };
            if after
                .gutters
                .iter()
                .flatten()
                .all(|cell| !cell.high.cmpgt(cell.low).all())
            {
                self.current = before;
                continue;
            }
            self.current = after;
            self.resize(before);
        }
        swaps
    }

    #[cfg(test)]
    fn prepare_transfers(&mut self, target_columns: &[Vec<usize>]) {
        if self.current.columns.len() == target_columns.len() {
            for source in 0..target_columns.len().saturating_sub(1) {
                let columns = self.members();
                if columns[source].len() < 2 {
                    continue;
                }
                let guest = *columns[source].last().expect("nonempty source");
                let wanted = &target_columns[source + 1];
                if wanted.last() == Some(&guest)
                    && wanted[..wanted.len() - 1] == columns[source + 1]
                {
                    self.open_column(source);
                    self.transfer_member(source + 1, source + 2);
                }
            }
        }
    }

    #[cfg(test)]
    pub fn construct(&mut self, target: &Layout) -> usize {
        let departing: Vec<_> = self
            .current
            .tiles
            .iter()
            .zip(&target.tiles)
            .enumerate()
            .filter_map(|(id, (before, after))| {
                (before.is_some() && after.is_none()).then_some(id)
            })
            .collect();
        for id in departing {
            self.archive(id);
        }
        let arriving: Vec<_> = target
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(id, tile)| {
                (tile.is_some() && self.current.tiles[id].is_none()).then_some(id)
            })
            .collect();
        if !arriving.is_empty() {
            return self.insert_members(target, arriving);
        }
        let order: Vec<_> = target
            .columns
            .iter()
            .flat_map(super::columns::Column::members)
            .collect();

        if order.is_empty() {
            return 0;
        }
        let target_columns: Vec<Vec<_>> = target
            .columns
            .iter()
            .map(super::columns::Column::members)
            .map(Iterator::collect)
            .collect();
        self.prepare_transfers(&target_columns);
        let columns = self.members();
        let capacity = (1..=order.len())
            .take_while(|&count| {
                2.0 * self.minimum()
                    + f64::from(u32::try_from(count - 1).expect("bounded membership"))
                        * self.minimum()
                    <= self.height()
            })
            .last()
            .expect("field fits two rolling lanes");
        let mut sizes: Vec<_> = columns
            .iter()
            .map(|column| column.len().min(capacity))
            .collect();
        let mut extra = order.len() - sizes.iter().sum::<usize>();
        for size in sizes.iter_mut().rev() {
            let added = extra.min(capacity - *size);
            *size += added;
            extra -= added;
        }
        while extra > 0 {
            let added = extra.min(capacity);
            sizes.push(added);
            extra -= added;
        }
        let flat: Vec<_> = columns.into_iter().flatten().collect();
        let mut cursor = 0;
        let safe: Vec<Vec<_>> = sizes
            .into_iter()
            .map(|size| {
                let members = flat[cursor..cursor + size].to_vec();
                cursor += size;
                members
            })
            .collect();
        self.route(&safe);
        let mut flat: Vec<_> = self.members().into_iter().flatten().collect();
        let mut swaps = 0;
        for (position, &id) in order.iter().enumerate() {
            let mut cursor = flat
                .iter()
                .position(|&member| member == id)
                .expect("ranked repository");
            while cursor > position {
                self.roll(flat[cursor - 1], id);
                flat.swap(cursor - 1, cursor);
                cursor -= 1;
                swaps += 1;
            }
        }
        let columns: Vec<Vec<_>> = target
            .columns
            .iter()
            .map(|column| column.members().collect())
            .collect();
        self.route(&columns);
        self.resize(target.clone());
        swaps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile_planner::Space;

    #[test]
    fn birth_archive_and_rank_reversal_finish_at_the_selected_endpoint() {
        let space = Space::new(4.0, 1.0);
        let counts = [8.0, 4.0, 2.0, 1.0];
        let opening = super::super::endpoint::select(
            space,
            &counts,
            &[true, true, true, false],
            &Layout::default(),
        );
        let mut builder = Builder::new(opening, space);
        for active in [
            [true; 4],
            [true, false, true, true],
            [false; 4],
            [false, false, true, false],
        ] {
            let before = builder.current.clone();
            builder.moves.clear();
            let target = super::super::endpoint::select(
                space,
                &[1.0, 2.0, 4.0, 8.0],
                &active,
                &builder.current,
            );
            builder.construct(&target);
            assert_eq!(builder.current.tiles, target.tiles);
            super::super::sequence::Sequence::new(
                before,
                builder.current.clone(),
                std::mem::take(&mut builder.moves),
            )
            .audit(space);
        }
    }
}
