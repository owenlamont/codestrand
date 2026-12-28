use super::{Layout, columns::Column, topology::Slots};

#[cfg(test)]
#[path = "order_bound/oracle.rs"]
mod oracle;

#[cfg(test)]
pub(super) fn remaining(before: &Layout, target: &Layout) -> usize {
    let desired: Vec<_> = target.columns.iter().flat_map(Column::members).collect();
    let present: Vec<_> = before.columns.iter().flat_map(Column::members).collect();
    let mut tails = Vec::new();
    let mut common = 0;
    for rank in present
        .iter()
        .filter_map(|id| desired.iter().position(|x| x == id))
    {
        common += 1;
        let at = tails.partition_point(|&tail| tail < rank);
        if at == tails.len() {
            tails.push(rank);
        } else {
            tails[at] = rank;
        }
    }
    common - tails.len()
}

pub(super) fn estimate(before: &Layout, target: &Layout) -> usize {
    Target::new(target).estimate(&Slots::from_layout(before))
}

pub(super) struct Target {
    ranks: Vec<Option<(usize, usize)>>,
    sizes: Vec<usize>,
    count: usize,
}

impl Target {
    pub(super) fn new(target: &Layout) -> Self {
        let length = target
            .columns
            .iter()
            .flat_map(Column::members)
            .max()
            .map_or(0, |id| id + 1);
        let mut ranks = vec![None; length];
        let mut rank = 0;
        let mut sizes = Vec::with_capacity(target.columns.len());
        for (column, members) in target.columns.iter().enumerate() {
            sizes.push(members.members().count());
            for id in members.members() {
                ranks[id] = Some((rank, column));
                rank += 1;
            }
        }
        Self {
            ranks,
            sizes,
            count: rank,
        }
    }

    fn position(&self, id: usize) -> Option<(usize, usize)> {
        self.ranks.get(id).copied().flatten()
    }

    /// How many columns each surviving tile is from its goal, in goal order, so the
    /// largest comes first.
    pub(super) fn column_distances(&self, slots: &Slots) -> Vec<usize> {
        let mut distances = vec![0; self.count];
        for (column, members) in slots.0.iter().enumerate() {
            for (rank, goal) in members.iter().filter_map(|&id| self.position(id)) {
                distances[rank] = column.abs_diff(goal);
            }
        }
        distances
    }

    /// Among surviving tiles, count wrong columns, reversed pairs sharing a column
    /// in both layouts and all reversed pairs along the snake.
    pub(super) fn disorder(&self, slots: &Slots) -> (usize, usize, usize) {
        let mut previous = Vec::with_capacity(self.count);
        let (mut misplaced, mut inverted, mut crossed) = (0, 0, 0);
        for (column, members) in slots.0.iter().enumerate() {
            for (rank, goal) in members.iter().filter_map(|&id| self.position(id)) {
                misplaced += usize::from(column != goal);
                for &(earlier, from, to) in &previous {
                    let reversed = earlier > rank;
                    crossed += usize::from(reversed);
                    inverted += usize::from(reversed && column == from && goal == to);
                }
                previous.push((rank, column, goal));
            }
        }
        (misplaced, inverted, crossed)
    }

    pub(super) fn estimate(&self, before: &Slots) -> usize {
        let mut tails = Vec::with_capacity(self.count);
        self.estimate_with(before, &mut tails)
    }

    pub(super) fn estimate_with(
        &self,
        before: &Slots,
        tails: &mut Vec<usize>,
    ) -> usize {
        tails.clear();
        let mut common = 0;
        let mut archives = 0;
        let mut displacement = 0;
        for (column, id) in
            before.0.iter().enumerate().flat_map(|(column, members)| {
                members.iter().map(move |&id| (column, id))
            })
        {
            let Some((rank, wanted_column)) = self.position(id) else {
                archives += 1;
                continue;
            };
            common += 1;
            displacement += column.abs_diff(wanted_column);
            let at = tails.partition_point(|&tail| tail < rank);
            if at == tails.len() {
                tails.push(rank);
            } else {
                tails[at] = rank;
            }
        }
        let births = self.count - common;
        let mut actual = 0;
        let mut goal = 0;
        let mut transfers = 0;
        for cut in 0..before.0.len().max(self.sizes.len()).saturating_sub(1) {
            actual += before.0.get(cut).map_or(0, Vec::len);
            goal += self.sizes.get(cut).copied().unwrap_or(0);
            transfers += goal.saturating_sub(births).saturating_sub(actual)
                + actual.saturating_sub(goal + archives);
        }
        let order = common - tails.len();
        let columns = before.0.len().abs_diff(self.sizes.len());
        let moves = (order + transfers).max((displacement + transfers).div_ceil(2));
        moves + columns + births + archives
    }
}

#[cfg(test)]
fn boundary_changes(before: &[usize], target: &[usize]) -> usize {
    let mut left = 0;
    let mut right = 0;
    (0..before.len().max(target.len()).saturating_sub(1))
        .map(|column| {
            left += before.get(column).copied().unwrap_or(0);
            right += target.get(column).copied().unwrap_or(0);
            left.abs_diff(right)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};

    use super::*;

    fn layout(order: &[usize]) -> Layout {
        let mut result = Layout::default();
        super::super::construct::Builder::columns(&mut result, &[order.to_vec()]);
        result
    }

    #[test]
    fn disorder_ignores_births_and_archives_when_counting_reversed_pairs() {
        let goal = Layout {
            columns: Slots(vec![vec![1, 3], vec![0, 5, 2]]).columns(),
            ..Layout::default()
        };
        let before = Slots(vec![vec![5, 4, 0], vec![3, 6, 1]]);
        assert_eq!(Target::new(&goal).disorder(&before), (4, 2, 6));
    }

    fn assert_insert_distance(count: usize) {
        let target: Vec<_> = (0..count).collect();
        let mut distances = HashMap::from([(target.clone(), 0)]);
        let mut queue = VecDeque::from([target.clone()]);
        while let Some(order) = queue.pop_front() {
            let distance = distances[&order];
            assert_eq!(remaining(&layout(&order), &layout(&target)), distance);
            for (from, to) in
                (0..count).flat_map(|from| (0..count).map(move |to| (from, to)))
            {
                let mut next = order.clone();
                let guest = next.remove(from);
                next.insert(to, guest);
                if !distances.contains_key(&next) {
                    distances.insert(next.clone(), distance + 1);
                    queue.push_back(next);
                }
            }
        }
        assert_eq!(distances.len(), (1..=count).product::<usize>());
    }

    #[test]
    fn increasing_subsequence_bound_equals_unrestricted_insert_distance() {
        for count in 1..=8 {
            assert_insert_distance(count);
        }
    }

    #[test]
    fn boundary_bound_matches_transfers_and_empty_end_columns() {
        let mut states = Vec::new();
        for a in 0..=3 {
            states.push(vec![a, 3 - a]);
            for b in 0..=3 - a {
                states.push(vec![a, b, 3 - a - b]);
            }
        }
        states.push(vec![3]);
        for target in &states {
            assert_boundary_distance(target, states.len());
        }
    }

    fn assert_boundary_distance(target: &[usize], expected: usize) {
        let mut distances = HashMap::from([(target.to_vec(), 0)]);
        let mut queue = VecDeque::from([target.to_vec()]);
        while let Some(counts) = queue.pop_front() {
            let depth = distances[&counts];
            let estimate =
                boundary_changes(&counts, target) + counts.len().abs_diff(target.len());
            assert_eq!(estimate, depth, "{counts:?} -> {target:?}");
            let mut neighbours = Vec::new();
            for (from, to) in
                (1..counts.len()).flat_map(|seam| [(seam - 1, seam), (seam, seam - 1)])
            {
                if counts[from] > 0 {
                    let mut next = counts.clone();
                    next[from] -= 1;
                    next[to] += 1;
                    neighbours.push(next);
                }
            }
            if counts.len() < 3 {
                let mut next = counts.clone();
                next.push(0);
                neighbours.push(next);
            }
            if counts.last() == Some(&0) {
                neighbours.push(counts[..counts.len() - 1].to_vec());
            }
            for next in neighbours {
                if !distances.contains_key(&next) {
                    distances.insert(next.clone(), depth + 1);
                    queue.push_back(next);
                }
            }
        }
        assert_eq!(distances.len(), expected);
    }
}
