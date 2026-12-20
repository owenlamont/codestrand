use super::{Layout, columns::Column};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Slots(pub Vec<Vec<usize>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Action {
    Swap(usize, usize),
    SettledSwap(usize, usize),
    Insert {
        from: usize,
        to: usize,
    },
    AlignedInsert {
        from: usize,
        to: usize,
    },
    Transfer {
        source: usize,
        destination: usize,
    },
    AlignedTransfer {
        source: usize,
        destination: usize,
    },
    Open,
    Close,
    Birth {
        member: usize,
        column: usize,
        row: usize,
    },
    Archive {
        column: usize,
        row: usize,
    },
    /// Every pair whose bit is set in `rows` swaps across the seam before column `seam`
    /// in one move. Bit `k` pairs the `k`th tile from the seam's shared end on each side.
    SeamSwap {
        seam: usize,
        rows: u64,
    },
}

impl Action {
    /// Whether the action only rearranges live tiles, which admission may start at will.
    pub fn is_discretionary(self) -> bool {
        !matches!(
            self,
            Self::Open | Self::Close | Self::Birth { .. } | Self::Archive { .. }
        )
    }

    /// The primitives the action stands for: one per flat-adjacent swap it could replace.
    /// A seam-end pair is flat-adjacent; any other pair can cut the order bound by two,
    /// so it counts twice and the bound stays admissible.
    pub fn cost(self) -> usize {
        match self {
            Self::SeamSwap { rows, .. } => {
                2 * rows.count_ones() as usize - (rows & 1) as usize
            }
            _ => 1,
        }
    }
}

/// Whether a seam swap's `rows` mask includes `row`.
fn batched(rows: u64, row: usize) -> bool {
    u32::try_from(row)
        .ok()
        .and_then(|row| rows.checked_shr(row))
        .is_some_and(|rest| rest & 1 == 1)
}

impl Slots {
    /// Distances in descending count order, keeping tied tiles in valid slots and
    /// matching the rest to the vacant ranks in snake order.
    pub fn rank_distances(&self, counts: &[f32]) -> Vec<usize> {
        let snake: Vec<_> = self.0.iter().flatten().map(|&id| counts[id]).collect();
        let mut positions: Vec<_> = (0..snake.len()).collect();
        positions.sort_by(|&a, &b| snake[b].total_cmp(&snake[a]));
        let mut distances = vec![0; snake.len()];
        let mut first = 0;
        for tied in
            positions.chunk_by(|&a, &b| snake[a].to_bits() == snake[b].to_bits())
        {
            let end = first + tied.len();
            let vacant = (first..end)
                .filter(|&rank| snake[rank].to_bits() != snake[tied[0]].to_bits());
            let displaced =
                tied.iter().copied().filter(|at| !(first..end).contains(at));
            for (rank, at) in vacant.zip(displaced) {
                distances[rank] = at.abs_diff(at.clamp(first, end - 1));
            }
            first = end;
        }
        distances
    }

    pub fn discretionary_actions(&self, goal: &Self, current: &Layout) -> Vec<Action> {
        let mut actions = self.actions(goal);
        actions.retain(|action| action.is_discretionary());
        for [left, right] in self.0.array_windows() {
            let pairs = left
                .iter()
                .flat_map(|&a| right.iter().map(move |&b| (a, b)));
            for (a, b) in pairs {
                if left.last() == Some(&a) && right.first() == Some(&b) {
                    continue;
                }
                if let Some((l, r)) = current.gutters[a].zip(current.gutters[b])
                    && (l.high.x - r.low.x).abs() < 1e-6
                    && l.high.y.min(r.high.y) > l.low.y.max(r.low.y)
                {
                    actions.push(Action::Swap(a, b));
                }
            }
        }
        actions
    }

    /// How far the slots are from `goal`: tiles outside their goal column, then pairs that
    /// share a column in both but stand in the other order, then pairs in the other order
    /// along the snake.
    pub fn disorder(&self, goal: &Self) -> (usize, usize, usize) {
        let column = |slots: &Self, id: usize| {
            slots.0.iter().position(|members| members.contains(&id))
        };
        let misplaced = self
            .0
            .iter()
            .enumerate()
            .flat_map(|(index, members)| members.iter().map(move |&id| (index, id)))
            .filter(|&(index, id)| {
                column(goal, id).is_some_and(|wanted| wanted != index)
            })
            .count();
        let inverted = goal
            .0
            .iter()
            .flat_map(|members| {
                members.iter().enumerate().flat_map(move |(rank, &first)| {
                    members[rank + 1..]
                        .iter()
                        .map(move |&second| (first, second))
                })
            })
            .filter(|&(first, second)| {
                self.0.iter().any(|members| {
                    let at = |id| members.iter().position(|&other| other == id);
                    at(first).zip(at(second)).is_some_and(|(a, b)| a > b)
                })
            })
            .count();
        let snake: Vec<_> = self.0.iter().flatten().copied().collect();
        let wanted: Vec<_> = goal.0.iter().flatten().copied().collect();
        let rank = |id| wanted.iter().position(|&other| other == id);
        let crossed = snake
            .iter()
            .enumerate()
            .flat_map(|(at, &first)| {
                snake[at + 1..].iter().map(move |&second| (first, second))
            })
            .filter(|&(first, second)| {
                rank(first).zip(rank(second)).is_some_and(|(a, b)| a > b)
            })
            .count();
        (misplaced, inverted, crossed)
    }

    pub fn from_layout(layout: &Layout) -> Self {
        Self(
            layout
                .columns
                .iter()
                .map(|column| column.members().collect())
                .collect(),
        )
    }

    pub fn columns(&self) -> Vec<Column> {
        self.0
            .iter()
            .enumerate()
            .map(|(index, members)| Column {
                rows: members.iter().map(|&id| vec![id]).collect(),
                upward: index % 2 == 1,
                reversed: vec![false; members.len()],
            })
            .collect()
    }

    pub fn heap_bytes(&self) -> u128 {
        super::buffer_bytes(&self.0)
            + self.0.iter().map(super::buffer_bytes).sum::<u128>()
    }

    /// The member pairs of a seam swap, left column first.
    pub fn seam_pairs(&self, seam: usize, rows: u64) -> Vec<[usize; 2]> {
        let (left, right) = (&self.0[seam - 1], &self.0[seam]);
        (0..left.len().min(right.len()))
            .filter(|&row| batched(rows, row))
            .map(|row| [left[left.len() - 1 - row], right[row]])
            .collect()
    }

    pub fn apply(&self, action: Action) -> Self {
        let mut next = self.clone();
        next.apply_mut(action);
        next
    }

    pub fn apply_mut(&mut self, action: Action) -> Action {
        match action {
            Action::Swap(a, b) | Action::SettledSwap(a, b) => {
                for id in self.0.iter_mut().flatten() {
                    if *id == a {
                        *id = b;
                    } else if *id == b {
                        *id = a;
                    }
                }
                action
            }
            Action::Insert { from, to } | Action::AlignedInsert { from, to } => {
                let mut flat: Vec<_> = self.0.iter().flatten().copied().collect();
                let guest = flat.remove(from);
                flat.insert(to, guest);
                let mut cursor = 0;
                for column in &mut self.0 {
                    let end = cursor + column.len();
                    column.copy_from_slice(&flat[cursor..end]);
                    cursor = end;
                }
                Action::Insert { from: to, to: from }
            }
            Action::Transfer {
                source,
                destination,
            }
            | Action::AlignedTransfer {
                source,
                destination,
            } => {
                let row = if source < destination {
                    self.0[source].len() - 1
                } else {
                    0
                };
                let guest = self.0[source].remove(row);
                let at = if source < destination {
                    0
                } else {
                    self.0[destination].len()
                };
                self.0[destination].insert(at, guest);
                Action::Transfer {
                    source: destination,
                    destination: source,
                }
            }
            Action::Open => {
                self.0.push(Vec::new());
                Action::Close
            }
            Action::Close => {
                self.0.pop();
                Action::Open
            }
            Action::Birth {
                member,
                column,
                row,
            } => {
                self.0[column].insert(row, member);
                Action::Archive { column, row }
            }
            Action::Archive { column, row } => {
                let member = self.0[column].remove(row);
                Action::Birth {
                    member,
                    column,
                    row,
                }
            }
            Action::SeamSwap { seam, rows } => {
                let length = self.0[seam - 1].len();
                for row in (0..length.min(self.0[seam].len()))
                    .filter(|&row| batched(rows, row))
                {
                    let (left, right) = self.0.split_at_mut(seam);
                    std::mem::swap(
                        &mut left[seam - 1][length - 1 - row],
                        &mut right[0][row],
                    );
                }
                action
            }
        }
    }

    pub fn actions(&self, goal: &Self) -> Vec<Action> {
        let positions: Vec<_> = self
            .0
            .iter()
            .enumerate()
            .flat_map(|(column, rows)| {
                rows.iter()
                    .enumerate()
                    .map(move |(row, &id)| (column, row, id))
            })
            .collect();
        let mut actions = Vec::new();
        for pair in positions.windows(2) {
            actions.push(Action::Swap(pair[0].2, pair[1].2));
            actions.push(Action::SettledSwap(pair[0].2, pair[1].2));
        }
        for (from, &(a, _, _)) in positions.iter().enumerate() {
            for (to, &(b, _, _)) in positions.iter().enumerate() {
                if from.abs_diff(to) <= 1 || a.abs_diff(b) > 1 {
                    continue;
                }
                actions.push(Action::Insert { from, to });
                if a == b {
                    actions.push(Action::AlignedInsert { from, to });
                }
            }
        }
        for seam in 1..self.0.len() {
            for (source, destination) in [(seam - 1, seam), (seam, seam - 1)] {
                if !self.0[source].is_empty() {
                    actions.push(Action::Transfer {
                        source,
                        destination,
                    });
                    actions.push(Action::AlignedTransfer {
                        source,
                        destination,
                    });
                }
            }
        }
        for seam in 1..self.0.len() {
            let goal_column =
                |id: usize| goal.0.iter().position(|members| members.contains(&id));
            let (left, right) = (&self.0[seam - 1], &self.0[seam]);
            // The minimum tile side keeps a column far below 64 rows; any row past the
            // mask still moves by the other actions.
            let rows = (0..left.len().min(right.len()).min(u64::BITS as usize))
                .filter(|&row| {
                    goal_column(left[left.len() - 1 - row])
                        .is_some_and(|column| column >= seam)
                        && goal_column(right[row]).is_some_and(|column| column < seam)
                })
                .fold(0_u64, |rows, row| rows | 1 << row);
            if rows.count_ones() >= 2 {
                actions.push(Action::SeamSwap { seam, rows });
            }
        }
        actions.push(Action::Open);
        if self.0.last().is_some_and(Vec::is_empty) {
            actions.push(Action::Close);
        }
        for &(column, row, id) in &positions {
            if !goal.0.iter().flatten().any(|&wanted| wanted == id) {
                actions.push(Action::Archive { column, row });
            }
        }
        for (column, rows) in goal.0.iter().enumerate() {
            if column >= self.0.len() {
                continue;
            }
            for (row, &member) in rows.iter().enumerate() {
                if !positions.iter().any(|&(_, _, id)| member == id)
                    && row <= self.0[column].len()
                {
                    actions.push(Action::Birth {
                        member,
                        column,
                        row,
                    });
                }
            }
        }
        actions.sort_unstable();
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Space, endpoint};
    use super::*;

    #[test]
    fn distinct_counts_measure_displacement_largest_first() {
        let slots = Slots(vec![vec![2, 0], vec![3, 1]]);
        assert_eq!(slots.rank_distances(&[1., 4., 2., 3.]), [3, 1, 2, 2]);
    }

    #[test]
    fn touching_seam_pairs_extend_the_snake_swaps_without_duplicates() {
        use Action::Swap;

        let layout = endpoint::select(
            Space::new(4.0, 1.0),
            &[1.0; 4],
            &[true; 4],
            &Layout::default(),
        );
        let slots = Slots::from_layout(&layout);
        let mut swaps: Vec<_> = slots
            .discretionary_actions(&slots, &layout)
            .into_iter()
            .filter(|action| matches!(action, Swap(..)))
            .collect();
        swaps.sort_unstable();
        assert_eq!(swaps, [Swap(0, 1), Swap(0, 3), Swap(1, 2), Swap(2, 3)]);
    }

    #[test]
    fn tied_tiles_keep_their_correct_ranks_and_measure_to_the_nearest_end() {
        let slots = Slots(vec![vec![0, 1], vec![2, 3, 4]]);
        assert_eq!(slots.rank_distances(&[2., 3., 2., 1., 2.]), [1, 1, 0, 1, 1]);
    }

    #[test]
    fn candidate_edits_restore_every_slot() {
        for (count, split) in
            (1..=8).flat_map(|count| (0..=count).map(move |split| (count, split)))
        {
            let before = Slots(vec![(0..split).collect(), (split..count).collect()]);
            let crossed = Slots(vec![before.0[1].clone(), before.0[0].clone()]);
            for goal in [
                before.clone(),
                Slots(vec![vec![count], Vec::new()]),
                crossed,
            ] {
                let mut scratch = before.clone();
                for action in before.actions(&goal) {
                    let undo = scratch.apply_mut(action);
                    scratch.apply_mut(undo);
                    assert_eq!(scratch, before, "{action:?}");
                }
            }
        }
    }
}
