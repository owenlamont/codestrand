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

/// The same live tiles can change order many times before their counts change.
/// Only score permutations of the tiles used to build these ranks.
pub(super) struct CountRanks {
    by_id: Vec<std::ops::Range<usize>>,
    snake: Vec<usize>,
    next: Vec<usize>,
}

impl CountRanks {
    pub fn new(slots: &Slots, counts: &[f32]) -> Self {
        let mut snake: Vec<_> = slots.0.iter().flatten().copied().collect();
        snake.sort_unstable_by(|&a, &b| counts[b].total_cmp(&counts[a]));
        let mut by_id = vec![0..0; counts.len()];
        let mut first = 0;
        for tied in snake.chunk_by(|&a, &b| counts[a].to_bits() == counts[b].to_bits())
        {
            let end = first + tied.len();
            for &id in tied {
                by_id[id] = first..end;
            }
            first = end;
        }
        Self {
            by_id,
            snake,
            next: Vec::new(),
        }
    }

    /// Distances in descending count order, keeping tied tiles in valid slots and
    /// matching the rest to the vacant ranks in snake order.
    pub fn distances(&mut self, slots: &Slots) -> Vec<usize> {
        slots.flatten_into(&mut self.snake);
        self.next.clear();
        self.next.extend(0..self.snake.len());
        let mut distances = vec![0; self.snake.len()];
        for (at, &id) in self.snake.iter().enumerate() {
            let ranks = &self.by_id[id];
            debug_assert!(!ranks.is_empty(), "tile {id} has no count rank");
            if ranks.contains(&at) {
                continue;
            }
            let vacant = &mut self.next[ranks.start];
            while self.by_id[self.snake[*vacant]].start == ranks.start {
                *vacant += 1;
            }
            distances[*vacant] = at.abs_diff(at.clamp(ranks.start, ranks.end - 1));
            *vacant += 1;
        }
        distances
    }
}

impl Slots {
    fn flatten_into(&self, flat: &mut Vec<usize>) {
        flat.clear();
        for column in &self.0 {
            flat.extend_from_slice(column);
        }
    }

    pub fn rank_distances(&self, counts: &[f32]) -> Vec<usize> {
        CountRanks::new(self, counts).distances(self)
    }

    pub fn needs_pivot(&self, source: usize, destination: usize) -> bool {
        self.0[destination].is_empty() || self.0[source].len() == 1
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
        next.apply_mut(action, &mut Vec::new());
        next
    }

    pub fn apply_mut(&mut self, action: Action, flat: &mut Vec<usize>) -> Action {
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
                self.flatten_into(flat);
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
        let slots = Slots(vec![vec![6, 2, 4], vec![3, 0, 1, 5]]);
        let mut ranks = CountRanks::new(&slots, &[8., 5., 9., 5., 3., 2., 5.]);
        assert_eq!(ranks.distances(&slots), [1, 3, 2, 0, 1, 3, 0]);
        let swap = slots.apply(Action::Swap(6, 0));
        assert_eq!(ranks.distances(&swap), [1, 1, 1, 0, 0, 3, 0]);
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
                let mut flat = Vec::new();
                for action in before.actions(&goal) {
                    let undo = scratch.apply_mut(action, &mut flat);
                    scratch.apply_mut(undo, &mut flat);
                    assert_eq!(scratch, before, "{action:?}");
                }
            }
        }
    }
}
