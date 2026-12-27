//! Which file takes which place of a new drawing.
use glam::Vec2;
use std::{cmp::Ordering, collections::HashSet, time::Instant};

fn order(a: Vec2, b: Vec2) -> Ordering {
    a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y))
}

/// Gives each slot one of `offers`: a file at one of them stays, the others keep
/// their order across the grid, and newcomers take what remains.
pub(super) fn matched(
    known: &[Option<Vec2>],
    offers: &[Vec2],
    deadline: Option<Instant>,
) -> Box<[Vec2]> {
    let key = |p: Vec2| (p + 0.0).to_array().map(f32::to_bits);
    let offered: HashSet<_> = offers.iter().copied().map(key).collect();
    let stays = |slot: &Option<Vec2>| slot.filter(|&p| offered.contains(&key(p)));
    let taken: HashSet<_> = known.iter().filter_map(stays).map(key).collect();
    let mut free = offers.iter().copied().filter(|&p| !taken.contains(&key(p)));
    let mut movers: Vec<_> = (0..known.len())
        .filter(|&i| known[i].is_some() && stays(&known[i]).is_none())
        .collect();
    movers.sort_unstable_by(|&i, &j| {
        order(known[i].unwrap_or_default(), known[j].unwrap_or_default())
    });
    let mut near: Vec<_> = free.by_ref().take(movers.len()).collect();
    near.sort_unstable_by(|&a, &b| order(a, b));
    let mut result: Vec<_> = known.iter().map(stays).collect();
    for (id, slot) in movers.into_iter().zip(near) {
        result[id] = Some(slot);
    }
    let filled = result.into_iter().map(|slot| slot.or_else(|| free.next()));
    let mut seats: Box<[_]> = filled
        .map(|slot| slot.expect("an offer per slot"))
        .collect();
    shorten(known, &mut seats, deadline);
    seats
}

/// Exchanges seats while that shortens the squared ways there, so that many files take a
/// step where one would cross its directory.
fn shorten(known: &[Option<Vec2>], seats: &mut [Vec2], deadline: Option<Instant>) {
    // Bounds the work without a deadline; most settle within a few rounds.
    let mut pairs = 30_000_000_usize;
    let mut changed = true;
    while std::mem::take(&mut changed) {
        for i in 0..seats.len() {
            let Some(from) = known[i] else { continue };
            pairs = pairs.saturating_sub(seats.len());
            if pairs == 0 || crate::layout::planner::expired(deadline) {
                return;
            }
            for j in 0..seats.len() {
                let (a, b) = (seats[i], seats[j]);
                let other = |to: Vec2| known[j].map_or(0.0, |p| p.distance_squared(to));
                let gain = from.distance_squared(a) + other(b)
                    - from.distance_squared(b)
                    - other(a);
                if gain > 1e-3 {
                    seats.swap(i, j);
                    changed = true;
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn files_keep_the_places_a_new_grid_still_offers() {
    let at = |x: f32| Vec2::new(x, 0.0);
    let known = [
        Some(at(2.0)),
        None,
        Some(at(9.0)),
        Some(at(0.0)),
        Some(at(7.0)),
    ];
    let matched = matched(&known, &[0.0, 1.0, 2.0, 3.0, 4.0].map(at), None);
    assert_eq!(*matched, [2.0, 1.0, 4.0, 0.0, 3.0].map(at));
}
