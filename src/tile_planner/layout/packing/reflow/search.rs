#[path = "search/constructive.rs"]
pub(super) mod constructive;
#[path = "search/depth.rs"]
mod depth;
#[path = "search/hold.rs"]
mod hold;
use super::{
    Layout, Space, buffer_bytes,
    construct::{Builder, Motion},
    order_bound,
    sequence::{Compact, Group},
    successors,
    topology::{Action, Slots},
};
use crate::tile_planner::Error;
use rayon::prelude::*;

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct Key {
    slots: Slots,
    columns: Vec<super::columns::Column>,
    rectangles: Vec<Option<[u32; 4]>>,
}

impl Key {
    fn new(layout: &Layout) -> Self {
        let bits = |value: f32| if value == 0.0 { 0 } else { value.to_bits() };
        Self {
            slots: Slots::from_layout(layout),
            columns: layout.columns.clone(),
            rectangles: layout
                .tiles
                .iter()
                .chain(&layout.gutters)
                .map(|cell| {
                    cell.map(|tile| {
                        [
                            bits(tile.low.x),
                            bits(tile.low.y),
                            bits(tile.high.x),
                            bits(tile.high.y),
                        ]
                    })
                })
                .collect(),
        }
    }

    fn heap_bytes(&self) -> u128 {
        self.slots.heap_bytes()
            + buffer_bytes(&self.columns)
            + self
                .columns
                .iter()
                .map(super::columns::Column::heap_bytes)
                .sum::<u128>()
            + buffer_bytes(&self.rectangles)
            + (std::mem::size_of::<Key>() + 2 * std::mem::size_of::<usize>()) as u128
    }

    #[cfg(test)]
    fn layout(&self) -> Layout {
        let rectangles: Vec<_> = self
            .rectangles
            .iter()
            .map(|rect| {
                rect.map(|[lx, ly, hx, hy]| super::Tile {
                    low: glam::Vec2::new(f32::from_bits(lx), f32::from_bits(ly)),
                    high: glam::Vec2::new(f32::from_bits(hx), f32::from_bits(hy)),
                })
            })
            .collect();
        let count = rectangles.len() / 2;
        Layout {
            minimum_heads: std::sync::Arc::default(),
            tiles: rectangles[..count].to_vec(),
            gutters: rectangles[count..].to_vec(),
            columns: self.columns.clone(),
        }
    }
}

pub(super) struct Plan {
    pub motions: Vec<Compact>,
    pub groups: Vec<Group>,
    pub primitives: usize,
    pub expanded: usize,
    pub peak_bytes: u128,
    pub actions: Vec<Action>,
    pub lower_bound: usize,
    pub limit_hit: Option<LimitHit>,
}

/// Route-search work over a program's events. The counts are the same on every
/// machine and thread count unless the planning-time limit binds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchCost {
    pub searches: usize,
    pub expanded: usize,
    pub limit_hits: usize,
}

impl SearchCost {
    pub(super) fn record(&mut self, plan: Option<&Plan>) {
        self.searches += 1;
        if let Some(plan) = plan {
            self.expanded += plan.expanded;
            self.limit_hits += usize::from(plan.limit_hit.is_some());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LimitHit {
    Work,
    Time,
    Memory,
}

#[derive(Clone, Copy)]
pub(super) struct Budget {
    pub work: usize,
    pub deadline: Option<std::time::Instant>,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            work: 200_000_000,
            deadline: None,
        }
    }
}

impl Budget {
    pub fn event(
        duration: Option<std::time::Duration>,
        began: std::time::Instant,
    ) -> Self {
        Self {
            work: duration.map_or_else(|| Self::default().work, |_| usize::MAX),
            deadline: duration.and_then(|duration| began.checked_add(duration)),
        }
    }
}

fn estimate(layout: &Layout, goal: &Layout, space: Space) -> (usize, usize) {
    let count = order_bound::estimate(layout, goal);
    // Any remaining motion takes at least the shortest move in the duration table; a
    // seam swap of any size is one move, so the bound does not grow with the count.
    let shortest = crate::tile_planner::timing::Move::Resize;
    let ticks = if super::swap::edge_travel(layout, goal) > 0.0 {
        space.motion.speed.ticks(shortest)
    } else {
        0
    };
    (count, ticks)
}

/// Compacts each edge's moves after their groups, first hoisting the column widths a
/// move sets right after a column pivot to before that pivot.
pub(super) fn compact_edges(
    mut edges: Vec<(Group, Vec<Motion>)>,
    space: Space,
    motions: &mut Vec<Compact>,
    groups: &mut Vec<Group>,
) {
    // An edge that only renames columns sits between a close and the move after it.
    for index in 0..edges.len() {
        let Some(next) =
            (index + 1..edges.len()).find(|&next| !edges[next].1.is_empty())
        else {
            break;
        };
        let (done, rest) = edges.split_at_mut(next);
        super::pivot::hoist_alignment(&mut done[index].1, &mut rest[0].1, space);
    }
    super::construct::fold_share_resizes(&mut edges);
    for (mut group, moves) in edges {
        motions.extend(moves.into_iter().filter_map(Compact::new));
        group.end = motions.len();
        groups.push(group);
    }
}

pub(super) fn builder_bytes(builder: &Builder) -> u128 {
    builder.current.heap_bytes()
        + buffer_bytes(&builder.moves)
        + builder.moves.iter().map(Motion::heap_bytes).sum::<u128>()
}

fn reaches_goal(current: &Layout, goal: &Layout) -> bool {
    Slots::from_layout(current) == Slots::from_layout(goal)
        && (current == goal
            || current.aligned_columns() && goal.aligned_columns()
            || super::compatible(&current.gutters, &goal.gutters))
}

#[cfg(test)]
pub(super) fn plan(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    source_tick: usize,
) -> Result<Plan, Error> {
    plan_with_budget(before, goal, space, limit, source_tick, Budget::default())
        .map(|route| route.expect("route within the default work"))
}

#[cfg(test)]
thread_local! {
    /// Skips the constructive baseline and searches with this much work.
    pub(super) static BACKSTOP_WORK: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    /// Counts route searches on this thread, each of which may spend the event's
    /// planning time.
    pub(super) static ROUTE_SEARCHES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// The constructive route, or the work allowed to search for one without it.
fn baseline(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
) -> Result<Plan, usize> {
    #[cfg(test)]
    if let Some(work) = BACKSTOP_WORK.get() {
        return Err(work);
    }
    constructive::plan(before, goal, space, limit).ok_or(Budget::default().work)
}

pub(super) fn plan_with_budget(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    source_tick: usize,
    budget: Budget,
) -> Result<Option<Plan>, Error> {
    #[cfg(test)]
    ROUTE_SEARCHES.set(ROUTE_SEARCHES.get() + 1);
    let mut plan = match baseline(before, goal, space, limit) {
        Ok(plan) => plan,
        Err(work) => {
            eprintln!(
                "tile planning baseline_search event={source_tick} repositories={}",
                goal.tiles.iter().flatten().count()
            );
            return depth::first_route(before, goal, space, limit, source_tick, work);
        }
    };
    if budget
        .deadline
        .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    {
        eprintln!(
            "tile planning baseline_overrun event={source_tick} repositories={} bound={} gap={}",
            goal.tiles.iter().flatten().count(),
            plan.lower_bound,
            plan.primitives - plan.lower_bound
        );
        plan.limit_hit = Some(LimitHit::Time);
        return Ok(Some(plan));
    }
    if plan.primitives == order_bound::estimate(before, goal) {
        return Ok(Some(plan));
    }
    depth::improve(before, goal, space, limit, source_tick, plan, budget).map(Some)
}

/// The constructive route alone, for a quick try that must not spend the event's
/// planning time on improving it.
pub(super) fn constructive_route(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
) -> Option<Plan> {
    baseline(before, goal, space, limit).ok()
}

fn compact_bytes(motions: &Vec<Compact>) -> u128 {
    buffer_bytes(motions) + motions.iter().map(Compact::heap_bytes).sum::<u128>()
}

fn groups_bytes(groups: &Vec<Group>) -> u128 {
    buffer_bytes(groups) + groups.iter().map(Group::heap_bytes).sum::<u128>()
}

#[cfg(test)]
pub(super) fn breadth_first(
    before: &Layout,
    goal: &Layout,
    space: Space,
) -> (usize, usize) {
    // Layers by primitive cost, since a seam swap stands for several primitives.
    let mut layers = vec![std::collections::BTreeMap::from([(Key::new(before), 0)])];
    let mut seen = std::collections::BTreeSet::new();
    let wanted = Slots::from_layout(goal);
    for depth in 0.. {
        let frontier: Vec<(Layout, usize)> = std::mem::take(&mut layers[depth])
            .into_iter()
            .filter(|(key, _)| !seen.contains(key))
            .map(|(key, duration)| (key.layout(), duration))
            .collect();
        seen.extend(frontier.iter().map(|(layout, _)| Key::new(layout)));
        let best = frontier
            .iter()
            .filter(|(layout, _)| reaches_goal(layout, goal))
            .map(|(layout, elapsed)| {
                let mut settle = Builder::new(layout.clone(), space);
                settle.resize(goal.clone());
                elapsed
                    + settle
                        .moves
                        .iter()
                        .map(super::construct::Motion::duration)
                        .sum::<usize>()
            })
            .min();
        if let Some(duration) = best {
            return (depth, duration);
        }
        for (layout, elapsed) in frontier {
            for action in Slots::from_layout(&layout).actions(&wanted) {
                let Some(edge) = successors::construct(&layout, goal, space, action)
                else {
                    continue;
                };
                let duration = elapsed
                    + edge
                        .moves
                        .iter()
                        .map(super::construct::Motion::duration)
                        .sum::<usize>();
                let key = Key::new(&edge.current);
                if seen.contains(&key) {
                    continue;
                }
                let at = depth + action.cost();
                if layers.len() <= at {
                    layers.resize_with(at + 1, std::collections::BTreeMap::default);
                }
                layers[at]
                    .entry(key)
                    .and_modify(|known| *known = (*known).min(duration))
                    .or_insert(duration);
            }
        }
        assert!(layers[depth + 1..].iter().any(|layer| !layer.is_empty()));
        if layers.len() <= depth + 1 {
            layers.push(std::collections::BTreeMap::default());
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_swap_preserves_separation_during_terminal_resize() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[63.0, 31.0, 1.0, 32.0, 1.0, 68.0, 30.0, 97.0],
            &[true; 8],
            &Layout::default(),
        );
        let goal = super::super::endpoint::select(
            space,
            &[15.0, 73.0, 17.0, 25.0, 40.0, 67.0, 63.0, 90.0],
            &[true; 8],
            &before,
        );
        let result = plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
        super::super::sequence::Sequence::from_compact(before, goal, result.motions)
            .audit(space);
    }

    fn align_drawn_layout(source: &Layout, space: Space) -> Layout {
        let columns = Slots::from_layout(source).0;
        let builder = Builder::new(source.clone(), space);
        let mut aligned = source.clone();
        let mut left = builder.field.low.x;
        for (column, members) in columns.iter().enumerate() {
            let right = columns
                .get(column + 1)
                .map_or(builder.field.high.x, |next| builder.cell(next[0]).low.x);
            let upward = column % 2 == 1;
            let mut cursor = if upward {
                builder.field.low.y
            } else {
                builder.field.high.y
            };
            for (row, &id) in members.iter().enumerate() {
                let cell = builder.cell(id);
                let end = if upward {
                    builder.field.high.y
                } else {
                    builder.field.low.y
                };
                let edge = if row + 1 == members.len() {
                    end
                } else if upward {
                    cell.high.y
                } else {
                    cell.low.y
                };
                builder.put(
                    &mut aligned,
                    id,
                    super::super::swap::Rect {
                        low: glam::DVec2::new(left, cursor.min(edge)),
                        high: glam::DVec2::new(right, cursor.max(edge)),
                    },
                );
                cursor = edge;
            }
            left = right;
        }
        let correction = super::super::swap::edge_travel(source, &aligned);
        eprintln!("DRAWN_LAYOUT reconstruction_correction_px={correction}");
        assert!(correction < 0.001);
        aligned
    }

    #[test]
    #[ignore = "profiles an external pair of drawn layouts"]
    fn profile_layout_witness() {
        #[derive(serde::Deserialize)]
        struct Witness {
            before: Vec<[f32; 4]>,
            after: Vec<[f32; 4]>,
            before_columns: Vec<Vec<usize>>,
            after_columns: Vec<Vec<usize>>,
            growth: f32,
        }
        let path = std::env::var_os("CODESTRAND_LAYOUT_WITNESS").unwrap();
        let witness: Witness =
            serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
        let space = Space::new(4.0, witness.growth);
        let make = |rectangles: Vec<[f32; 4]>, columns: Vec<Vec<usize>>| {
            let padding =
                glam::Vec2::splat(4.0) / crate::tile_planner::model::framing::VIEWPORT;
            let tiles: Vec<_> = rectangles
                .into_iter()
                .map(|[lx, ly, hx, hy]| {
                    Some(super::super::Tile {
                        low: glam::Vec2::new(lx, ly),
                        high: glam::Vec2::new(hx, hy),
                    })
                })
                .collect();
            let gutters = tiles
                .iter()
                .map(|tile| {
                    tile.map(|tile| super::super::Tile {
                        low: tile.low - padding,
                        high: tile.high + padding,
                    })
                })
                .collect();
            align_drawn_layout(
                &Layout {
                    minimum_heads: std::sync::Arc::default(),
                    tiles,
                    gutters,
                    columns: Slots(columns).columns(),
                },
                space,
            )
        };
        let before = make(witness.before, witness.before_columns);
        let goal = make(witness.after, witness.after_columns);
        let began = std::time::Instant::now();
        let result = plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
        eprintln!(
            "LAYOUT_WITNESS time={:?} count={} bound={} gap={} peak_bytes={} actions={:?}",
            began.elapsed(),
            result.primitives,
            result.lower_bound,
            result.primitives - result.lower_bound,
            result.peak_bytes,
            result.actions
        );
        let sequence = super::super::sequence::Sequence::from_compact(
            before,
            goal,
            result.motions,
        );
        eprintln!("LAYOUT_WITNESS ticks={}", sequence.ticks);
        sequence.audit(space);
        eprintln!("LAYOUT_WITNESS audit=passed");
    }

    #[test]
    fn every_one_and_two_move_topology_through_eight_tiles_is_minimal() {
        for count in 2..=8 {
            for sizes in [vec![count], vec![count / 2, count - count / 2]] {
                check_two_layers(&columns(&sizes));
            }
        }
    }

    fn check_two_layers(before: &Layout) {
        let space = Space::new(4.0, 1.0);
        let wanted = Slots::from_layout(before);
        let mut goals =
            std::collections::BTreeMap::from([(wanted.clone(), (before.clone(), 0))]);
        let mut seen = std::collections::BTreeSet::from([Key::new(before)]);
        let mut frontier = vec![before.clone()];
        for depth in 1..=2 {
            let mut next = Vec::new();
            for (current, action) in frontier.iter().flat_map(|current| {
                Slots::from_layout(current)
                    .actions(&wanted)
                    .into_iter()
                    .map(move |action| (current, action))
            }) {
                let Some(edge) = successors::construct(current, before, space, action)
                else {
                    continue;
                };
                if seen.insert(Key::new(&edge.current)) {
                    goals
                        .entry(Slots::from_layout(&edge.current))
                        .or_insert_with(|| (edge.current.clone(), depth));
                    next.push(edge.current);
                }
            }
            frontier = next;
        }
        eprintln!(
            "two-layer oracle tiles={} topologies={}",
            before.tiles.len(),
            goals.len()
        );
        for (_, (goal, expected)) in goals {
            let result = plan(before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
            assert_eq!(
                result.primitives,
                expected,
                "{:?} -> {:?}",
                wanted,
                Slots::from_layout(&goal)
            );
            super::super::sequence::Sequence::from_compact(
                before.clone(),
                goal,
                result.motions,
            )
            .audit(space);
        }
    }

    #[test]
    fn a_changed_target_finishes_the_started_primitive_with_exact_topology() {
        let space = Space::new(4.0, 1.0);
        for (sizes, actions) in [
            (
                vec![3, 1],
                vec![Action::SettledSwap(0, 1), Action::SettledSwap(0, 2)],
            ),
            (vec![2, 2], vec![Action::Swap(1, 2), Action::Swap(0, 2)]),
            (
                vec![2],
                vec![
                    Action::Open,
                    Action::Transfer {
                        source: 0,
                        destination: 1,
                    },
                ],
            ),
        ] {
            let before = columns(&sizes);
            let mut current = before.clone();
            let mut motions = Vec::new();
            let mut groups = Vec::new();
            let mut first_end = None;
            for action in actions {
                let edge =
                    successors::construct(&current, &before, space, action).unwrap();
                let mut group = Group::new(0, &current, &edge.current);
                current = edge.current;
                let had_motion = !edge.moves.is_empty();
                motions.extend(edge.moves.into_iter().filter_map(Compact::new));
                group.end = motions.len();
                groups.push(group);
                if had_motion && first_end.is_none() {
                    first_end = Some(current.clone());
                }
            }
            let mut sequence = super::super::sequence::Sequence::grouped(
                before, current, motions, groups,
            );
            assert!(sequence.finish_started(1));
            assert!(Key::new(&sequence.after) == Key::new(&first_end.unwrap()));
            sequence.audit(space);
            let target = columns(&sizes);
            let replanned =
                plan(&sequence.after, &target, space, 128 * 1024 * 1024, 0).unwrap();
            assert_eq!(
                replanned.primitives,
                breadth_first(&sequence.after, &target, space).0
            );
            super::super::sequence::Sequence::grouped(
                sequence.after,
                target,
                replanned.motions,
                replanned.groups,
            )
            .audit(space);
        }
    }

    #[test]
    fn bounded_improvement_returns_the_same_audited_route_on_every_thread_count() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[3, 3]);
        let goal = before.swapped(0, 1).swapped(0, 4);
        let run = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    let result = plan_with_budget(
                        &before,
                        &goal,
                        space,
                        128 * 1024 * 1024,
                        0,
                        Budget {
                            work: 0,
                            deadline: None,
                        },
                    )
                    .unwrap()
                    .unwrap();
                    assert_eq!(result.limit_hit, Some(LimitHit::Work));
                    assert!(result.lower_bound <= result.primitives);
                    let representation = format!("{:?}", result.motions);
                    super::super::sequence::Sequence::from_compact(
                        before.clone(),
                        goal.clone(),
                        result.motions,
                    )
                    .audit(space);
                    (result.primitives, result.lower_bound, representation)
                })
        };
        assert_eq!(run(1), run(4));
        let result = plan_with_budget(
            &before,
            &goal,
            space,
            128 * 1024 * 1024,
            0,
            Budget {
                work: usize::MAX,
                deadline: Some(std::time::Instant::now()),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.limit_hit, Some(LimitHit::Time));
        super::super::sequence::Sequence::from_compact(before, goal, result.motions)
            .audit(space);
    }

    #[test]
    fn disjoint_swaps_commute_and_have_a_stable_parallel_order() {
        let before = columns(&[2, 2]);
        let space = Space::new(4.0, 1.0);
        let route = |actions: [Action; 2]| {
            let mut current = before.clone();
            let mut duration = 0;
            for action in actions {
                let edge =
                    successors::construct(&current, &before, space, action).unwrap();
                duration += edge
                    .moves
                    .iter()
                    .map(super::super::construct::Motion::duration)
                    .sum::<usize>();
                current = edge.current;
            }
            (current, duration)
        };
        let first = route([Action::Swap(0, 1), Action::Swap(2, 3)]);
        let second = route([Action::Swap(2, 3), Action::Swap(0, 1)]);
        assert!(Key::new(&first.0) == Key::new(&second.0));
        assert_eq!(first.1, second.1);
        let run = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    let result =
                        plan(&before, &first.0, space, 128 * 1024 * 1024, 0).unwrap();
                    assert_eq!(result.primitives, 2);
                    assert_eq!(
                        result
                            .motions
                            .iter()
                            .map(super::super::sequence::Compact::duration)
                            .sum::<usize>(),
                        first.1
                    );
                    format!("{:?}", result.motions)
                })
        };
        assert_eq!(run(1), run(4));
    }

    #[test]
    fn reference_route_exchanges_are_exact_successors() {
        let space = Space::new(4.0, 1.0);
        for (first, last) in [
            (
                vec![8.0, 4.0, 7.0, 1.0, 3.0, 6.0, 2.0, 5.0],
                vec![1.0, 7.0, 3.0, 6.0, 8.0, 2.0, 5.0, 4.0],
            ),
            (
                (1..=16)
                    .rev()
                    .map(|x| f32::from(u16::try_from(x).unwrap()))
                    .collect(),
                vec![
                    1.0, 9.0, 2.0, 10.0, 3.0, 11.0, 4.0, 12.0, 5.0, 13.0, 6.0, 14.0,
                    7.0, 15.0, 8.0, 16.0,
                ],
            ),
        ] {
            let active = vec![true; first.len()];
            let before = super::super::endpoint::select(
                space,
                &first,
                &active,
                &Layout::default(),
            );
            let goal = super::super::endpoint::select(space, &last, &active, &before);
            let mut reference = Builder::new(before, space);
            reference.construct(&goal);
            for motion in reference.moves {
                if let Motion::Exchange(swap) = &motion {
                    let slots = Slots::from_layout(motion.source());
                    let target = Slots::from_layout(motion.target());
                    let actions: Vec<_> = slots
                        .actions(&target)
                        .into_iter()
                        .filter(|&action| slots.apply(action) == target)
                        .collect();
                    assert_eq!(
                        swap.primitive_counts().0 + swap.primitive_counts().1,
                        1
                    );
                    assert!(
                        actions.into_iter().any(|action| successors::construct(
                            motion.source(),
                            &goal,
                            space,
                            action
                        )
                        .is_some_and(
                            |edge| Key::new(&edge.current) == Key::new(motion.target())
                        )),
                        "missing reference exchange {slots:?} -> {target:?}"
                    );
                }
            }
        }
    }

    fn columns(counts: &[usize]) -> Layout {
        let count = counts.iter().sum();
        let mut layout = Layout {
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; count],
            gutters: vec![None; count],
            columns: Vec::new(),
        };
        let builder = Builder::new(layout.clone(), Space::new(4.0, 1.0));
        let width = builder.width() / f64::from(u32::try_from(counts.len()).unwrap());
        let mut cursor = 0;
        let mut groups = Vec::new();
        for (index, &count) in counts.iter().enumerate() {
            let group: Vec<_> = (cursor..cursor + count).collect();
            let left =
                builder.field.low.x + width * f64::from(u32::try_from(index).unwrap());
            builder.column(&mut layout, &group, index, left, left + width, None);
            groups.push(group);
            cursor += count;
        }
        Builder::columns(&mut layout, &groups);
        layout
    }

    #[test]
    fn crossed_rows_swap_across_their_seam_in_one_move() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[3, 3]);
        let goal = before.swapped(2, 3).swapped(1, 4).swapped(0, 5);
        let plan = plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
        assert_eq!(
            plan.actions,
            [Action::SeamSwap {
                seam: 1,
                rows: 0b111
            }]
        );
        assert_eq!(plan.primitives, order_bound::estimate(&before, &goal));
        super::super::sequence::Sequence::from_compact(before, goal, plan.motions)
            .audit(space);
    }

    #[test]
    fn the_baseline_swaps_crossed_rows_in_one_batch() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[3, 3]);
        let goal = before.swapped(2, 3).swapped(1, 4).swapped(0, 5);
        let baseline =
            constructive::plan(&before, &goal, space, 128 * 1024 * 1024).unwrap();
        assert_eq!(
            baseline.actions,
            [Action::SeamSwap {
                seam: 1,
                rows: 0b111
            }]
        );
    }

    #[test]
    fn seven_crossed_rows_still_swap_in_one_move() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[7, 7]);
        let goal =
            (0..7).fold(before.clone(), |goal, row| goal.swapped(6 - row, 7 + row));
        let plan = plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
        assert_eq!(
            plan.actions,
            [Action::SeamSwap {
                seam: 1,
                rows: 0b111_1111
            }]
        );
    }

    #[test]
    fn forty_crossed_rows_batch_without_dropping_a_row() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[40, 40]);
        let slots = Slots::from_layout(&before);
        let goal = Slots(vec![(40..80).rev().collect(), (0..40).rev().collect()]);
        let action = Action::SeamSwap {
            seam: 1,
            rows: (1 << 40) - 1,
        };
        assert!(slots.actions(&goal).contains(&action));
        assert_eq!(slots.apply(action), goal);
        // Rows this short leave no room for two heads to pass each other.
        assert!(successors::construct(&before, &before, space, action).is_none());
    }

    #[test]
    fn a_seam_swap_lines_up_its_rows_first() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[3, 2]);
        let action = Action::SeamSwap {
            seam: 1,
            rows: 0b11,
        };
        let edge = successors::construct(&before, &before, space, action).unwrap();
        assert!(matches!(
            edge.moves[..],
            [
                super::super::construct::Motion::Resize { .. },
                super::super::construct::Motion::Exchange(_)
            ]
        ));
        super::super::sequence::Sequence::new(before, edge.current, edge.moves)
            .audit(space);
    }

    #[test]
    fn closing_a_narrow_column_does_not_strand_an_empty_interior_column() {
        let space = Space::new(4.0, 1.0);
        let mut before = columns(&[1, 1, 6]);
        let builder = Builder::new(before.clone(), space);
        let right = builder.field.high.x;
        builder.column(
            &mut before,
            &[0],
            0,
            builder.field.low.x,
            right - 244.0,
            None,
        );
        builder.column(&mut before, &[1], 1, right - 244.0, right - 108.0, None);
        builder.column(
            &mut before,
            &[2, 3, 4, 5, 6, 7],
            2,
            right - 108.0,
            right,
            None,
        );
        let goal = columns(&[2, 6]);
        let result = constructive::plan(&before, &goal, space, 128 * 1024 * 1024)
            .expect("draining the final column leaves a legal cut route");
        super::super::sequence::Sequence::from_compact(before, goal, result.motions)
            .audit(space);
    }

    #[test]
    fn narrow_column_insert_gets_two_rolling_lanes() {
        let space = Space::new(4.0, 1.0);
        let mut before = columns(&[1, 3]);
        let builder = Builder::new(before.clone(), space);
        let seam = builder.field.high.x - 30.0;
        builder.column(&mut before, &[0], 0, builder.field.low.x, seam, None);
        builder.column(&mut before, &[1, 2, 3], 1, seam, builder.field.high.x, None);
        let edge = successors::construct(
            &before,
            &before,
            space,
            Action::AlignedInsert { from: 1, to: 3 },
        )
        .unwrap();
        assert_eq!(
            Slots::from_layout(&edge.current),
            Slots(vec![vec![0], vec![2, 3, 1]])
        );
        super::super::sequence::Sequence::new(before, edge.current, edge.moves)
            .audit(space);
    }

    #[test]
    fn crowded_column_aligned_transfer_matches_a_plain_transfer() {
        let space = Space::new(4.0, 1.0);
        let before = columns(&[1, 31]);
        let mut reference = Builder::new(before.clone(), space);
        reference.transfer_member(1, 0);
        let edge = successors::construct(
            &before,
            &reference.current,
            space,
            Action::AlignedTransfer {
                source: 1,
                destination: 0,
            },
        )
        .unwrap();
        assert!(Key::new(&edge.current) == Key::new(&reference.current));
        super::super::sequence::Sequence::new(before, edge.current, edge.moves)
            .audit(space);
    }

    #[test]
    fn executable_search_matches_breadth_first_through_eight_tiles() {
        let space = Space::new(4.0, 1.0);
        for count in 2..=8 {
            for split in [false, true] {
                if split && count < 3 {
                    continue;
                }
                let before = columns(&if split {
                    vec![2, count - 2]
                } else {
                    vec![count]
                });
                let goal = successors::construct(
                    &before,
                    &before,
                    space,
                    Action::Insert {
                        from: count - 1,
                        to: 0,
                    },
                )
                .unwrap()
                .current;
                let expected = breadth_first(&before, &goal, space);
                let result = plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
                assert_eq!(
                    (
                        result.primitives,
                        result
                            .motions
                            .iter()
                            .map(super::super::sequence::Compact::duration)
                            .sum::<usize>()
                    ),
                    expected
                );
                assert_eq!(expected.0, 1);
                super::super::sequence::Sequence::from_compact(
                    before,
                    goal,
                    result.motions,
                )
                .audit(space);
            }
        }
    }

    #[test]
    fn constructed_successors_preserve_geometry_through_eight_tiles() {
        let space = Space::new(4.0, 1.0);
        for (count, split) in
            (2..=8).flat_map(|count| (0..count).map(move |split| (count, split)))
        {
            let before = columns(&if split == 0 {
                vec![count]
            } else {
                vec![split, count - split]
            });
            let slots = Slots::from_layout(&before);
            for action in slots.actions(&slots) {
                let Some(edge) = successors::construct(&before, &before, space, action)
                else {
                    continue;
                };
                eprintln!("count={count} split={split} action={action:?}");
                super::super::sequence::Sequence::new(
                    before.clone(),
                    edge.current,
                    edge.moves,
                )
                .audit(space);
            }
        }
    }

    #[test]
    fn birth_and_transfer_costs_match_the_oracle() {
        let space = Space::new(4.0, 1.0);
        let before = super::super::endpoint::select(
            space,
            &[8.0, 4.0, 0.0],
            &[true, true, false],
            &Layout::default(),
        );
        let goal = super::super::endpoint::select(
            space,
            &[8.0, 4.0, 20.0],
            &[true; 3],
            &before,
        );
        for actions in [
            [
                Action::Birth {
                    member: 2,
                    column: 0,
                    row: 0,
                },
                Action::Transfer {
                    source: 0,
                    destination: 1,
                },
            ],
            [
                Action::Transfer {
                    source: 0,
                    destination: 1,
                },
                Action::Birth {
                    member: 2,
                    column: 0,
                    row: 0,
                },
            ],
        ] {
            let mut current = before.clone();
            let mut duration = 0;
            for action in actions {
                let edge =
                    successors::construct(&current, &goal, space, action).unwrap();
                duration += edge
                    .moves
                    .iter()
                    .map(super::super::construct::Motion::duration)
                    .sum::<usize>();
                current = edge.current;
            }
            let mut settle = Builder::new(current, space);
            settle.resize(goal.clone());
            duration += settle
                .moves
                .iter()
                .map(super::super::construct::Motion::duration)
                .sum::<usize>();
            eprintln!("birth actions {actions:?}: {duration}");
        }
        let expected = breadth_first(&before, &goal, space);
        let result = plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
        assert_eq!(result.primitives, expected.0);
    }

    #[test]
    fn slot_preservation_rejects_relocating_the_newborn() {
        use super::super::{sequence::Sequence, swap::Swap};
        let space = Space::new(4.0, 1.0);
        let before = columns(&[2, 1]);
        let swap = Swap::exchange(
            &before,
            &[[0, 1]],
            space,
            crate::tile_planner::timing::Move::Swap,
        )
        .unwrap();
        let sequence = Sequence::new(
            before.clone(),
            swap.target().clone(),
            vec![Motion::Exchange(Box::new(swap))],
        );
        assert!(!sequence.preserves_slot(1));
        for (action, relocated) in [
            (
                Action::Transfer {
                    source: 0,
                    destination: 1,
                },
                vec![1],
            ),
            (Action::Insert { from: 2, to: 0 }, vec![0, 1, 2]),
        ] {
            let edge = successors::construct(&before, &before, space, action).unwrap();
            let sequence = Sequence::new(before.clone(), edge.current, edge.moves);
            for id in relocated {
                assert!(!sequence.preserves_slot(id));
            }
        }
    }

    #[test]
    fn search_memory_limit_reports_the_event() {
        let before = columns(&[4]);
        let space = Space::new(4.0, 1.0);
        let goal = successors::construct(
            &before,
            &before,
            space,
            Action::Insert { from: 3, to: 0 },
        )
        .unwrap()
        .current;
        let measured = plan(&before, &goal, space, 128 * 1024 * 1024, 17).unwrap();
        let limit = measured.peak_bytes - 1;
        assert!(
            matches!(plan(&before, &goal, space, limit, 17), Err(Error::MemoryLimit { source_tick: 17, retained, limit: reported }) if retained > limit && reported == limit)
        );
    }

    #[test]
    fn successor_thread_counts_preserve_the_selected_motion() {
        let before = columns(&[3, 2]);
        let space = Space::new(4.0, 1.0);
        let goal = successors::construct(
            &before,
            &before,
            space,
            Action::Insert { from: 4, to: 0 },
        )
        .unwrap()
        .current;
        let run = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| {
                    let result =
                        plan(&before, &goal, space, 128 * 1024 * 1024, 0).unwrap();
                    (result.primitives, format!("{:?}", result.motions))
                })
        };
        assert_eq!(run(1), run(4));
    }

    #[test]
    fn state_key_preserves_row_groups_and_orientation() {
        let mut layout = Layout::default();
        Builder::columns(&mut layout, &[vec![0, 1]]);
        let key = Key::new(&layout);
        layout.columns[0].rows = vec![vec![0, 1]];
        layout.columns[0].reversed = vec![true];
        layout.columns[0].upward = true;
        let grouped = Key::new(&layout);
        assert!(key != grouped);
        assert_eq!(grouped.layout().columns, layout.columns);
    }

    #[test]
    fn nine_place_walk_is_one_planned_insert() {
        let space = Space::new(4.0, 1.0);
        let mut before = Layout {
            minimum_heads: std::sync::Arc::default(),
            tiles: vec![None; 10],
            gutters: vec![None; 10],
            columns: Vec::new(),
        };
        let builder = Builder::new(before.clone(), space);
        let order: Vec<_> = (0..10).collect();
        builder.column(
            &mut before,
            &order,
            0,
            builder.field.low.x,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut before, &[order]);
        let expected = super::super::insert::Insert::plan(
            &before,
            9,
            &(0..9).collect::<Vec<_>>(),
            space,
        )
        .unwrap()
        .target;
        let result = plan(&before, &expected, space, 128 * 1024 * 1024, 0).unwrap();
        assert_eq!(result.primitives, 1);
        assert_eq!(result.expanded, 0);
        assert!(result.peak_bytes > 0);
        super::super::sequence::Sequence::from_compact(
            before,
            expected,
            result.motions,
        )
        .audit(space);
    }
}
