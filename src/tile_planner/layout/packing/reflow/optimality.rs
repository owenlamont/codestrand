use std::collections::{HashMap, VecDeque};

use proptest::prelude::*;

use super::{
    Layout, Space,
    columns::Column,
    construct::{Builder, Motion},
    endpoint,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Slots(Vec<Vec<usize>>);

impl Slots {
    fn from_layout(layout: &Layout) -> Self {
        Self(
            layout
                .columns
                .iter()
                .map(|column| column.members().collect())
                .collect(),
        )
    }

    fn members(&self) -> Vec<usize> {
        self.0.iter().flatten().copied().collect()
    }

    fn remove_empty_columns(&mut self) {
        while let Some(column) = self.0.iter().position(Vec::is_empty) {
            self.0.remove(column);
            for rows in &mut self.0[column..] {
                rows.reverse();
            }
        }
    }

    fn insert_column(&mut self, column: usize, guest: usize) {
        self.0.insert(column, vec![guest]);
        for rows in &mut self.0[column + 1..] {
            rows.reverse();
        }
    }

    fn neighbours(&self, target: &Self) -> Vec<Self> {
        let mut result = Vec::new();
        let members = self.members();
        let wanted = target.members();
        let positions: Vec<_> = self
            .0
            .iter()
            .enumerate()
            .flat_map(|(column, rows)| (0..rows.len()).map(move |row| (column, row)))
            .collect();
        for pair in positions.windows(2) {
            let [(a, ar), (b, br)] = [pair[0], pair[1]];
            if a != b && (self.0[a].len() == 1) != (self.0[b].len() == 1) {
                continue;
            }
            let mut next = self.clone();
            let first = next.0[a][ar];
            next.0[a][ar] = next.0[b][br];
            next.0[b][br] = first;
            result.push(next);
        }
        for cut in 1..self.0.len() {
            let mut right = self.clone();
            let guest = right.0[cut - 1].pop().unwrap();
            right.0[cut].insert(0, guest);
            right.remove_empty_columns();
            result.push(right);
            let mut left = self.clone();
            let guest = left.0[cut].remove(0);
            left.0[cut - 1].push(guest);
            left.remove_empty_columns();
            result.push(left);
            if self.0[cut - 1].len() == 1 {
                let mut next = self.clone();
                let guest = next.0[cut - 1].pop().unwrap();
                next.0[cut].push(guest);
                next.remove_empty_columns();
                result.push(next);
            }
            if self.0[cut].len() == 1 {
                let mut next = self.clone();
                let guest = next.0[cut].pop().unwrap();
                next.0[cut - 1].insert(0, guest);
                next.remove_empty_columns();
                result.push(next);
            }
        }
        for (column, rows) in
            self.0.iter().enumerate().filter(|(_, rows)| rows.len() > 1)
        {
            for row in [0, rows.len() - 1] {
                for side in [column, column + 1] {
                    let mut next = self.clone();
                    let guest = next.0[column].remove(row);
                    next.insert_column(side, guest);
                    result.push(next);
                }
            }
        }
        for (column, row) in positions {
            if !wanted.contains(&self.0[column][row]) {
                let mut next = self.clone();
                next.0[column].remove(row);
                next.remove_empty_columns();
                result.push(next);
            }
        }
        for guest in wanted.into_iter().filter(|id| !members.contains(id)) {
            for (column, rows) in self.0.iter().enumerate() {
                for row in 0..=rows.len() {
                    let mut next = self.clone();
                    next.0[column].insert(row, guest);
                    result.push(next);
                }
            }
            for column in 0..=self.0.len() {
                let mut next = self.clone();
                next.insert_column(column, guest);
                result.push(next);
            }
        }
        result
    }
}

fn minimum(start: Slots, target: &Slots) -> Vec<Slots> {
    let mut seen: HashMap<Slots, Option<Slots>> =
        HashMap::from([(start.clone(), None)]);
    let mut pending = VecDeque::from([start]);
    while let Some(state) = pending.pop_front() {
        if &state == target {
            let mut path = vec![state];
            while let Some(previous) = &seen[path.last().unwrap()] {
                path.push(previous.clone());
            }
            path.reverse();
            return path;
        }
        for next in state.neighbours(target) {
            if !seen.contains_key(&next) {
                seen.insert(next.clone(), Some(state.clone()));
                pending.push_back(next);
            }
        }
    }
    panic!("finite primitive graph must connect valid memberships");
}

fn distance(start: &Slots, target: &Slots) -> usize {
    if start == target {
        return 0;
    }
    let mut left = HashMap::from([(start.clone(), 0)]);
    let mut right = HashMap::from([(target.clone(), 0)]);
    let mut front = vec![start.clone()];
    let mut back = vec![target.clone()];
    loop {
        let (frontier, own, other, goal) = if front.len() <= back.len() {
            (&mut front, &mut left, &right, target)
        } else {
            (&mut back, &mut right, &left, start)
        };
        let mut next = Vec::new();
        let mut best = None;
        for state in frontier.drain(..) {
            let depth = own[&state] + 1;
            for neighbour in state.neighbours(goal) {
                if own.contains_key(&neighbour) {
                    continue;
                }
                if let Some(reverse) = other.get(&neighbour) {
                    let total = depth + reverse;
                    best = Some(best.map_or(total, |old: usize| old.min(total)));
                }
                own.insert(neighbour.clone(), depth);
                next.push(neighbour);
            }
        }
        if let Some(best) = best {
            return best;
        }
        assert!(!next.is_empty(), "primitive graph connects valid layouts");
        *frontier = next;
    }
}

#[test]
fn primitive_graph_edges_are_reversible() {
    let start = Slots(vec![vec![0], vec![1, 2], vec![3]]);
    for next in start.neighbours(&start) {
        assert!(
            next.neighbours(&start).contains(&start),
            "{start:?} -> {next:?}"
        );
        assert_eq!(distance(&start, &next), 1);
    }
}

fn measured(first: &[f32], landed: &[f32]) -> (usize, usize) {
    let space = Space::new(4.0, 1.0);
    let active =
        |counts: &[f32]| counts.iter().map(|&count| count > 0.0).collect::<Vec<_>>();
    let before = endpoint::select(space, first, &active(first), &Layout::default());
    let target = endpoint::select(space, landed, &active(landed), &before);
    let shortest = minimum(Slots::from_layout(&before), &Slots::from_layout(&target));
    let expected = shortest.len() - 1;
    let lifecycle = first
        .iter()
        .zip(landed)
        .filter(|(a, b)| (**a > 0.0) != (**b > 0.0))
        .count();
    let mut builder = Builder::new(before, space);
    builder.construct(&target);
    let actual = lifecycle
        + builder
            .moves
            .iter()
            .map(|motion| match motion {
                Motion::Resize { .. } => 0,
                Motion::Insert(_) => 1,
                Motion::Exchange(swap) => {
                    let (swaps, transfers) = swap.primitive_counts();
                    swaps + transfers
                }
            })
            .sum::<usize>();
    if actual != expected {
        eprintln!("minimum route: {shortest:?}");
    }
    let ordered: Vec<_> = target
        .columns
        .iter()
        .flat_map(Column::members)
        .map(|id| landed[id])
        .collect();
    assert!(ordered.windows(2).all(|pair| pair[0] >= pair[1]));
    (actual, expected)
}

#[test]
fn a_right_edge_birth_needs_only_one_insertion() {
    assert_eq!(
        measured(&[8.0, 4.0, 2.0, 0.0], &[8.0, 4.0, 2.0, 1.0]),
        (1, 1)
    );
}

#[test]
fn overtaking_one_neighbour_needs_only_one_swap() {
    assert_eq!(measured(&[9.0, 5.0, 1.0], &[5.0, 9.0, 1.0]), (1, 1));
}

#[test]
fn growth_during_a_birth_adds_no_rank_swap() {
    assert_eq!(
        measured(&[8.0, 4.0, 2.0, 0.0], &[9.0, 4.0, 2.0, 1.0]),
        (1, 1)
    );
}

#[test]
fn archiving_a_column_neighbour_needs_only_one_removal() {
    assert_eq!(
        measured(&[8.0, 4.0, 2.0, 1.0], &[8.0, 4.0, 2.0, 0.0]),
        (1, 1)
    );
}

#[test]
fn one_column_to_three_needs_a_transfer_and_an_insertion() {
    assert_eq!(measured(&[8.0, 4.0, 0.0], &[8.0, 4.0, 1.0]), (2, 2));
}

#[test]
fn changed_counts_in_the_same_order_need_no_primitive_motion() {
    assert_eq!(measured(&[9.0, 5.0, 1.0], &[10.0, 6.0, 1.0]), (0, 0));
}

proptest! {
    #![proptest_config(proptest::test_runner::Config { cases: 8, timeout: 10_000, ..proptest::test_runner::Config::default() })]
    #[test]
    #[ignore = "known red gate; inbox-29 22:38 parks exact minimum pending Owen's decision"]
    fn one_count_change_matches_the_independent_primitive_graph(
        counts in prop::collection::vec(1u8..20, 2..=6),
        changed in 0usize..8,
        new_count in 1u8..30,
    ) {
        let first: Vec<_> = counts.into_iter().map(f32::from).collect();
        let mut landed = first.clone();
        landed[changed % first.len()] = f32::from(new_count);
        let (actual, optimal) = measured(&first, &landed);
        prop_assert_eq!(actual, optimal, "start={:?}, landed={:?}", first, landed);
    }
}

#[test]
fn report_coalesced_burst_route_ratios() {
    for (first, landed) in [
        (
            vec![10.0, 12.0, 4.0, 2.0, 2.0],
            vec![17.0, 15.0, 9.0, 15.0, 15.0],
        ),
        (vec![3.0, 8.0, 3.0, 3.0], vec![1.0, 2.0, 5.0, 8.0]),
    ] {
        let (actual, optimal) = measured(&first, &landed);
        eprintln!(
            "burst start={first:?}, landed={landed:?}: planner={actual}, oracle={optimal}"
        );
    }
}

#[test]
#[ignore = "bounded diagnostic census of route optimality"]
fn measure_optimality_gap() {
    use proptest::{
        strategy::ValueTree,
        test_runner::{Config, RngSeed, TestRunner},
    };
    let cases = std::env::var("CODESTRAND_ORACLE_CASES")
        .map_or(1008, |value| value.parse().expect("integer case count"));
    let mut runner = TestRunner::new(Config {
        rng_seed: RngSeed::Fixed(29),
        ..Config::default()
    });
    let space = Space::new(4.0, 1.0);
    for case in 0..cases {
        let repositories = 2 + case % 7;
        let values = prop::collection::vec((1u8..20, 1u8..30), repositories)
            .new_tree(&mut runner)
            .unwrap()
            .current();
        let first: Vec<_> = values.iter().map(|&(value, _)| f32::from(value)).collect();
        let burst: Vec<_> = values.iter().map(|&(_, value)| f32::from(value)).collect();
        let mut single = first.clone();
        single[case % repositories] = burst[case % repositories];
        for (kind, landed) in [("single", single), ("burst", burst)] {
            let began = std::time::Instant::now();
            let before = endpoint::select(
                space,
                &first,
                &vec![true; repositories],
                &Layout::default(),
            );
            let target =
                endpoint::select(space, &landed, &vec![true; repositories], &before);
            let before_slots = Slots::from_layout(&before);
            let target_slots = Slots::from_layout(&target);
            let optimal = distance(&before_slots, &target_slots);
            let mut builder = Builder::new(before, space);
            builder.construct(&target);
            let actual: usize = builder
                .moves
                .iter()
                .map(|motion| match motion {
                    Motion::Resize { .. } => 0,
                    Motion::Insert(_) => 1,
                    Motion::Exchange(swap) => {
                        let (swaps, transfers) = swap.primitive_counts();
                        swaps + transfers
                    }
                })
                .sum();
            let memberships = |slots: &Slots| {
                slots
                    .0
                    .iter()
                    .map(|rows| {
                        let mut rows = rows.clone();
                        rows.sort_unstable();
                        rows
                    })
                    .collect::<Vec<_>>()
            };
            println!(
                "GAP_JSON {}",
                serde_json::json!({
                    "case": case, "kind": kind, "repositories": repositories,
                    "first": first, "landed": landed, "before": before_slots.0,
                    "target": target_slots.0, "planner": actual, "oracle": optimal,
                    "column_change": before_slots.0.len() != target_slots.0.len(),
                    "membership_change": memberships(&before_slots) != memberships(&target_slots),
                    "seconds": began.elapsed().as_secs_f64(),
                })
            );
        }
    }
}
