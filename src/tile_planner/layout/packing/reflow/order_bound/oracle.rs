use std::collections::{HashMap, VecDeque};

use super::*;

type State = Vec<Vec<usize>>;

fn neighbours(state: &State) -> Vec<(State, usize)> {
    let mut result = Vec::new();
    let flat: Vec<_> = state.iter().flatten().copied().collect();
    let columns: Vec<_> = state
        .iter()
        .enumerate()
        .flat_map(|(column, members)| std::iter::repeat_n(column, members.len()))
        .collect();
    for from in 0..flat.len() {
        for to in 0..flat.len() {
            if columns[from].abs_diff(columns[to]) > 1 {
                continue;
            }
            let mut order = flat.clone();
            let guest = order.remove(from);
            order.insert(to, guest);
            let mut cursor = 0;
            let next = state
                .iter()
                .map(|column| {
                    let rows = order[cursor..cursor + column.len()].to_vec();
                    cursor += column.len();
                    rows
                })
                .collect();
            result.push((next, 5));
        }
    }
    for seam in 1..state.len() {
        for (from, to) in [(seam - 1, seam), (seam, seam - 1)] {
            if state[from].is_empty() {
                continue;
            }
            let mut next = state.clone();
            let row = if from < to { next[from].len() - 1 } else { 0 };
            let member = next[from].remove(row);
            let row = if from < to { 0 } else { next[to].len() };
            next[to].insert(row, member);
            result.push((next, 5));
        }
    }
    if state.len() < 3 {
        let mut next = state.clone();
        next.push(Vec::new());
        result.push((next, 0));
    }
    if state.last().is_some_and(Vec::is_empty) {
        result.push((state[..state.len() - 1].to_vec(), 0));
    }
    for (column, rows) in state.iter().enumerate() {
        for row in 0..rows.len() {
            let mut next = state.clone();
            next[column].remove(row);
            result.push((next, 0));
        }
        for member in (0..3).filter(|id| !flat.contains(id)) {
            for row in 0..=rows.len() {
                let mut next = state.clone();
                next[column].insert(row, member);
                result.push((next, 0));
            }
        }
    }
    result
}

fn layout(state: &State) -> Layout {
    let mut result = Layout::default();
    super::super::construct::Builder::columns(&mut result, state);
    result
}

#[test]
fn membership_cut_and_order_bounds_are_consistent_and_admissible() {
    let mut states = vec![Vec::new()];
    let mut indices = HashMap::from([(Vec::new(), 0)]);
    let mut cursor = 0;
    let mut edges = Vec::new();
    while cursor < states.len() {
        let mut outgoing = Vec::new();
        for (next, duration) in neighbours(&states[cursor]) {
            let index = *indices.entry(next.clone()).or_insert_with(|| {
                states.push(next);
                states.len() - 1
            });
            outgoing.push((index, duration));
        }
        edges.push(outgoing);
        cursor += 1;
    }
    let layouts: Vec<_> = states.iter().map(layout).collect();
    let masks: Vec<u8> = states
        .iter()
        .map(|state| state.iter().flatten().fold(0, |mask, &id| mask | (1 << id)))
        .collect();
    let mut incoming = vec![Vec::new(); states.len()];
    for (from, outgoing) in edges.iter().enumerate() {
        for &(to, duration) in outgoing {
            incoming[to].push((from, duration));
        }
    }
    for (goal, target) in layouts.iter().enumerate() {
        let mut distances = vec![None; states.len()];
        distances[goal] = Some(0);
        let mut pending = VecDeque::from([goal]);
        while let Some(to) = pending.pop_front() {
            let after_bound = estimate(&layouts[to], target);
            for &(from, duration) in &incoming[to] {
                let born = masks[to] & !masks[from];
                let archived = masks[from] & !masks[to];
                if born & !masks[goal] != 0 || archived & masks[goal] != 0 {
                    continue;
                }
                let before_bound = estimate(&layouts[from], target);
                assert!(
                    before_bound.0 <= 1 + after_bound.0,
                    "count: {:?} -> {:?}, goal {:?}",
                    states[from],
                    states[to],
                    states[goal]
                );
                assert!(
                    before_bound.1 <= duration + after_bound.1,
                    "duration: {:?} -> {:?}, goal {:?}",
                    states[from],
                    states[to],
                    states[goal]
                );
                if distances[from].is_none() {
                    distances[from] = Some(distances[to].unwrap() + 1);
                    pending.push_back(from);
                }
            }
        }
        for (state, distance) in layouts.iter().zip(distances) {
            assert!(
                estimate(state, target).0
                    <= distance.expect("directed graph connected")
            );
        }
    }
}
