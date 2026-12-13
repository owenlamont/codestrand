use std::cell::Cell;

use super::{
    Action, Builder, Compact, Group, Layout, Plan, Slots, Space, buffer_bytes,
    builder_bytes, compact_bytes, groups_bytes, order_bound, successors,
};

fn kept_members(before: &[usize], wanted: &[usize]) -> Vec<usize> {
    let mut tails = Vec::<usize>::new();
    let mut ends = Vec::<usize>::new();
    let mut parents = vec![None; before.len()];
    for (index, id) in before.iter().enumerate() {
        let rank = wanted.iter().position(|wanted| wanted == id).unwrap();
        let at = tails.partition_point(|&tail| tail < rank);
        parents[index] = at.checked_sub(1).map(|previous| ends[previous]);
        if at == tails.len() {
            tails.push(rank);
            ends.push(index);
        } else {
            tails[at] = rank;
            ends[at] = index;
        }
    }
    let mut kept = Vec::new();
    let mut cursor = ends.last().copied();
    while let Some(index) = cursor {
        kept.push(before[index]);
        cursor = parents[index];
    }
    kept
}

struct Route<'a> {
    goal: &'a Layout,
    space: Space,
    current: Layout,
    motions: Vec<Compact>,
    payload_bytes: u128,
    actions: Vec<Action>,
    groups: Vec<Group>,
    /// Edges not yet compacted, so a move's alignment can still be hoisted before a
    /// column pivot that ends the edge before it.
    pending: Vec<(Group, Vec<super::Motion>)>,
    limit: u128,
    peak: u128,
    /// The bytes an attempt needed when it stopped at `limit`.
    over: &'a Cell<Option<u128>>,
}

impl Route<'_> {
    fn finish(mut self, before: &Layout) -> Option<Plan> {
        let align = self.space.motion.max_reorder_lag == u32::MAX
            && self.current.can_align_to(self.goal);
        if !align && !super::reaches_goal(&self.current, self.goal) {
            return None;
        }
        let group = Group::new(0, &self.current, self.goal);
        let mut terminal = Builder::new(self.current.clone(), self.space);
        terminal.resize(self.goal.clone());
        self.payload_bytes += terminal
            .moves
            .iter()
            .map(super::Motion::heap_bytes)
            .sum::<u128>();
        self.pending.push((group, terminal.moves));
        self.flush();
        let peak = self.peak.max(
            compact_bytes(&self.motions)
                + buffer_bytes(&self.actions)
                + groups_bytes(&self.groups),
        );
        if peak > self.limit {
            self.over.set(Some(peak));
            return None;
        }
        Some(Plan {
            lower_bound: order_bound::estimate(before, self.goal),
            limit_hit: None,
            primitives: super::depth::cost(&self.actions),
            motions: self.motions,
            expanded: 0,
            peak_bytes: peak,
            actions: self.actions,
            groups: self.groups,
        })
    }

    /// Compacts the pending edges, recounting their bytes as compacted.
    fn flush(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.payload_bytes -= pending
            .iter()
            .flat_map(|(_, moves)| moves)
            .map(super::Motion::heap_bytes)
            .sum::<u128>();
        let (first, groups) = (self.motions.len(), self.groups.len());
        super::compact_edges(pending, self.space, &mut self.motions, &mut self.groups);
        self.payload_bytes += self.motions[first..]
            .iter()
            .map(Compact::heap_bytes)
            .sum::<u128>()
            + self.groups[groups..]
                .iter()
                .map(Group::heap_bytes)
                .sum::<u128>();
    }

    /// Archives every tile absent from `wanted`; returns the tiles still to be
    /// born.
    fn archive_departing(
        &mut self,
        before: &Layout,
        wanted: &Slots,
    ) -> Option<Vec<usize>> {
        let departing: Vec<_> = before
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .filter(|id| !wanted.0.iter().flatten().any(|other| other == id))
            .collect();
        for id in departing {
            let slots = Slots::from_layout(&self.current);
            let column = slots.0.iter().position(|members| members.contains(&id))?;
            let row = slots.0[column].iter().position(|&member| member == id)?;
            self.apply(Action::Archive { column, row })?;
        }
        let survivors = Slots::from_layout(&self.current);
        let arriving = wanted.0.iter().flatten().copied();
        Some(
            arriving
                .filter(|id| !survivors.0.iter().flatten().any(|other| other == id))
                .collect(),
        )
    }

    fn make_room(&mut self) -> Option<()> {
        let builder = Builder::new(self.current.clone(), self.space);
        let count = self.current.tiles.iter().flatten().count();
        let capacity = (1..=count)
            .take_while(|&rows| {
                f64::from(u32::try_from(rows + 1).unwrap()) * builder.minimum()
                    <= builder.height()
            })
            .last()?;
        let slots = Slots::from_layout(&self.current);
        if slots.0.iter().all(|column| column.len() <= capacity) {
            return Some(());
        }
        #[cfg(test)]
        if std::env::var("CODESTRAND_CONSTRUCTIVE").as_deref() == Ok("1") {
            eprintln!(
                "CONSTRUCTIVE spare_lane capacity={capacity} field_height={} minimum={}",
                builder.height(),
                builder.minimum()
            );
        }
        let mut sizes: Vec<_> = slots
            .0
            .iter()
            .map(|column| column.len().min(capacity))
            .collect();
        let mut extra = count - sizes.iter().sum::<usize>();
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
        let flat: Vec<_> = slots.0.into_iter().flatten().collect();
        let mut cursor = 0;
        let safe = Slots(
            sizes
                .into_iter()
                .map(|size| {
                    let members = flat[cursor..cursor + size].to_vec();
                    cursor += size;
                    members
                })
                .collect(),
        );
        self.cuts(&safe)
    }

    fn append(&mut self, action: Action, edge: Builder) -> Option<()> {
        let retained = self.payload_bytes
            + buffer_bytes(&self.motions)
            + builder_bytes(&edge)
            + buffer_bytes(&self.actions)
            + buffer_bytes(&self.groups)
            + self.goal.heap_bytes();
        self.peak = self.peak.max(retained);
        if retained > self.limit {
            self.over.set(Some(retained));
            #[cfg(test)]
            if std::env::var("CODESTRAND_CONSTRUCTIVE").as_deref() == Ok("1") {
                eprintln!(
                    "CONSTRUCTIVE memory_limit retained={retained} limit={} actions={}",
                    self.limit,
                    self.actions.len()
                );
            }
            return None;
        }
        self.payload_bytes += edge
            .moves
            .iter()
            .map(super::Motion::heap_bytes)
            .sum::<u128>();
        self.pending
            .push((Group::new(0, &self.current, &edge.current), edge.moves));
        self.current = edge.current;
        self.actions.push(action);
        Some(())
    }

    fn apply(&mut self, action: Action) -> Option<()> {
        let edge = successors::construct(&self.current, self.goal, self.space, action)?;
        self.append(action, edge)
    }

    fn candidate(&self, action: Action) -> Option<(Action, Builder)> {
        if let Some(edge) =
            successors::construct(&self.current, self.goal, self.space, action)
        {
            return Some((action, edge));
        }
        let aligned = match action {
            Action::Insert { from, to } => Action::AlignedInsert { from, to },
            Action::Transfer {
                source,
                destination,
            } => Action::AlignedTransfer {
                source,
                destination,
            },
            _ => return None,
        };
        successors::construct(&self.current, self.goal, self.space, aligned)
            .map(|edge| (aligned, edge))
    }

    fn insert(
        &mut self,
        guest: usize,
        anchor: Option<usize>,
        across: bool,
    ) -> Option<()> {
        loop {
            let slots = Slots::from_layout(&self.current);
            let flat: Vec<_> = slots.0.iter().flatten().copied().collect();
            let from = flat.iter().position(|&id| id == guest)?;
            let to = anchor.map_or(flat.len() - 1, |anchor| {
                let at = flat.iter().position(|&id| id == anchor).unwrap();
                at - usize::from(from < at)
            });
            if from == to {
                return Some(());
            }
            let column_at = |rank| {
                slots
                    .0
                    .iter()
                    .scan(0, |offset, members| {
                        *offset += members.len();
                        Some(*offset)
                    })
                    .position(|end| rank < end)
                    .unwrap()
            };
            let source = column_at(from);
            let destinations: Vec<_> = if from > to {
                (to..from).collect()
            } else {
                (from + 1..=to).rev().collect()
            };
            let mut chosen = None;
            for next in destinations {
                let destination = column_at(next);
                if source.abs_diff(destination) > 1 {
                    continue;
                }
                let action = if from.abs_diff(next) == 1 {
                    Action::SettledSwap(flat[from.min(next)], flat[from.max(next)])
                } else if source == destination || across {
                    Action::Insert { from, to: next }
                } else {
                    continue;
                };
                if let Some(candidate) = self.candidate(action) {
                    chosen = Some(candidate);
                    break;
                }
            }
            if chosen.is_none() {
                let next = if from < to { from + 1 } else { from - 1 };
                let destination = column_at(next);
                if source.abs_diff(destination) > 1 {
                    self.step_into_empty_column(source, destination)?;
                    continue;
                }
                if source != destination
                    && self
                        .prepare_swap(flat[from], flat[next], source, destination)
                        .is_some()
                {
                    continue;
                }
                let previous = self.actions.len();
                if self.make_room().is_some() && self.actions.len() > previous {
                    continue;
                }
            }
            let (action, edge) = chosen?;
            self.append(action, edge)?;
        }
    }

    /// Swaps every batch of rows that cross a seam towards their goal columns in one
    /// move each, as the search would, before the guests are inserted one by one.
    fn seam_batches(&mut self) -> Option<()> {
        let wanted = Slots::from_layout(self.goal);
        loop {
            let slots = Slots::from_layout(&self.current);
            let Some((action, edge)) = slots
                .actions(&wanted)
                .into_iter()
                .filter(|action| matches!(action, Action::SeamSwap { .. }))
                .find_map(|action| self.candidate(action))
            else {
                return Some(());
            };
            self.append(action, edge)?;
        }
    }

    /// Moves the guest one column towards a neighbour that only empty columns
    /// separate it from, leaving the tile order unchanged.
    fn step_into_empty_column(&mut self, source: usize, towards: usize) -> Option<()> {
        let destination = if source < towards {
            source + 1
        } else {
            source - 1
        };
        self.apply(Action::Transfer {
            source,
            destination,
        })
    }

    fn prepare_swap(
        &mut self,
        first: usize,
        second: usize,
        source: usize,
        destination: usize,
    ) -> Option<()> {
        for (source, destination) in [(source, destination), (destination, source)] {
            let Some((action, edge)) = self.candidate(Action::Transfer {
                source,
                destination,
            }) else {
                continue;
            };
            let swap = Action::SettledSwap(first, second);
            let Some(swapped) =
                successors::construct(&edge.current, self.goal, self.space, swap)
            else {
                continue;
            };
            self.append(action, edge)?;
            self.append(swap, swapped)?;
            return Some(());
        }
        None
    }

    fn cuts(&mut self, wanted: &Slots) -> Option<()> {
        while self.current.columns.len() < wanted.0.len() {
            self.apply(Action::Open)?;
        }
        loop {
            let slots = Slots::from_layout(&self.current);
            if slots == *wanted {
                return Some(());
            }
            if slots.0.len() > wanted.0.len() && slots.0.last()?.is_empty() {
                self.apply(Action::Close)?;
                continue;
            }
            let mut actual: usize = slots.0.iter().map(Vec::len).sum();
            let mut desired: usize = wanted.0.iter().map(Vec::len).sum();
            let mut chosen = None;
            // The rightmost feasible transfer takes precedence.
            for seam in (0..slots.0.len() - 1).rev() {
                actual -= slots.0[seam + 1].len();
                desired -= wanted.0.get(seam + 1).map_or(0, Vec::len);
                let action = if actual > desired && !slots.0[seam].is_empty() {
                    Action::Transfer {
                        source: seam,
                        destination: seam + 1,
                    }
                } else if actual < desired && !slots.0[seam + 1].is_empty() {
                    Action::Transfer {
                        source: seam + 1,
                        destination: seam,
                    }
                } else {
                    continue;
                };
                if let Some(candidate) = self.candidate(action) {
                    chosen = Some(candidate);
                    break;
                }
            }
            #[cfg(test)]
            if chosen.is_none()
                && std::env::var("CODESTRAND_CONSTRUCTIVE").as_deref() == Ok("1")
            {
                eprintln!(
                    "CONSTRUCTIVE stuck_cuts actions={} actual={:?} wanted={:?}",
                    self.actions.len(),
                    slots.0.iter().map(Vec::len).collect::<Vec<_>>(),
                    wanted.0.iter().map(Vec::len).collect::<Vec<_>>()
                );
            }
            let (action, edge) = chosen?;
            self.append(action, edge)?;
        }
    }
}

pub(in super::super) fn plan(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
) -> Option<Plan> {
    reach(before, goal, space, limit, &Cell::new(None))
}

fn reach(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    over: &Cell<Option<u128>>,
) -> Option<Plan> {
    let before_slots = Slots::from_layout(before);
    let goal_slots = Slots::from_layout(goal);
    if before_slots
        .0
        .iter()
        .flatten()
        .any(|id| !goal_slots.0.iter().flatten().any(|other| id == other))
        || goal_slots
            .0
            .iter()
            .flatten()
            .any(|id| !before_slots.0.iter().flatten().any(|other| id == other))
    {
        return membership_plan(before, goal, space, limit, over);
    }
    let wanted = Slots::from_layout(goal);
    let order: Vec<_> = wanted.0.iter().flatten().copied().collect();
    for across in [true, false] {
        let mut route = Route {
            goal,
            space,
            current: before.clone(),
            motions: Vec::new(),
            payload_bytes: 0,
            actions: Vec::new(),
            groups: Vec::new(),
            pending: Vec::new(),
            limit,
            peak: 0,
            over,
        };
        if route.seam_batches().is_none() {
            continue;
        }
        let present: Vec<_> = route
            .current
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .collect();
        if present.len() != order.len() || present.iter().any(|id| !order.contains(id))
        {
            return None;
        }
        let kept = kept_members(&present, &order);
        let crosses_columns =
            present.iter().filter(|id| !kept.contains(id)).any(|&id| {
                route
                    .current
                    .columns
                    .iter()
                    .position(|column| column.members().any(|member| member == id))
                    != wanted.0.iter().position(|members| members.contains(&id))
            });
        if crosses_columns && route.make_room().is_none() {
            continue;
        }
        let succeeded = order
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, id)| !kept.contains(id))
            .try_for_each(|(position, &guest)| {
                route.insert(guest, order.get(position + 1).copied(), across)
            });
        if succeeded.is_none() || route.cuts(&wanted).is_none() {
            continue;
        }
        return route.finish(before);
    }
    None
}

/// Why a deferred reorder found no route.
#[derive(Debug)]
pub(in super::super) enum Stuck {
    /// No layout that keeps the order fits the field at the minimum tile side.
    Field,
    /// A route needed this many bytes, more than the limit.
    Memory(u128),
}

/// A deferred reorder's route: the event's archives and births only, ending at
/// the first layout from `hold::layouts` that the approved motions reach. It
/// tries aspect-capped layouts with titles and then with the minimum sides.
pub(in super::super) fn membership_only(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
) -> Result<(Layout, Plan), Stuck> {
    held_route(before, goal, space, limit, None, None)
}

pub(in super::super) fn held_route(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    weights: Option<&[f32]>,
    birth_ranks: Option<&[f32]>,
) -> Result<(Layout, Plan), Stuck> {
    let over = Cell::new(None);
    let untitled = Layout {
        allow_title_gap: true,
        ..before.clone()
    };
    let (held, plan) = [before, &untitled]
        .into_iter()
        .flat_map(|start| {
            let mut survivors = Route {
                goal,
                space,
                current: start.clone(),
                motions: Vec::new(),
                payload_bytes: 0,
                actions: Vec::new(),
                groups: Vec::new(),
                pending: Vec::new(),
                limit,
                peak: 0,
                over: &over,
            };
            let layouts = survivors
                .archive_departing(start, &Slots::from_layout(goal))
                .map_or_else(Default::default, |arriving| {
                    super::hold::layouts(
                        &survivors.current,
                        goal,
                        &arriving,
                        space,
                        weights,
                        birth_ranks,
                    )
                });
            layouts.into_iter().map(move |held| (start, held))
        })
        .find_map(|(start, held)| {
            reach(start, &held, space, limit, &over).map(|plan| (held, plan))
        })
        .ok_or_else(|| over.get().map_or(Stuck::Field, Stuck::Memory))?;
    if held.allow_title_gap && !before.allow_title_gap {
        eprintln!(
            "tile planning deferred_title_gap repositories={}",
            held.tiles.iter().flatten().count()
        );
    }
    Ok((held, plan))
}

fn membership_plan(
    before: &Layout,
    goal: &Layout,
    space: Space,
    limit: u128,
    over: &Cell<Option<u128>>,
) -> Option<Plan> {
    let mut route = Route {
        goal,
        space,
        current: before.clone(),
        motions: Vec::new(),
        payload_bytes: 0,
        actions: Vec::new(),
        groups: Vec::new(),
        pending: Vec::new(),
        limit,
        peak: 0,
        over,
    };
    let wanted = Slots::from_layout(goal);
    let arriving = route.archive_departing(before, &wanted)?;
    let mut collapsed = goal.clone();
    let mut births = Vec::new();
    for member in arriving {
        let slots = Slots::from_layout(&collapsed);
        let column = slots
            .0
            .iter()
            .position(|members| members.contains(&member))?;
        let row = slots.0[column].iter().position(|&id| id == member)?;
        collapsed = successors::construct(
            &collapsed,
            goal,
            space,
            Action::Archive { column, row },
        )?
        .current;
        births.push(Action::Birth {
            member,
            column,
            row,
        });
    }
    route.flush();
    let prefix_bytes = compact_bytes(&route.motions)
        + buffer_bytes(&route.actions)
        + buffer_bytes(&births)
        + groups_bytes(&route.groups);
    let rest = Cell::new(None);
    let middle = limit
        .checked_sub(prefix_bytes)
        .and_then(|limit| reach(&route.current, &collapsed, space, limit, &rest));
    let Some(middle) = middle else {
        if limit < prefix_bytes || rest.get().is_some() {
            over.set(Some(prefix_bytes + rest.get().unwrap_or(0)));
        }
        return None;
    };
    route.peak = route.peak.max(prefix_bytes + middle.peak_bytes);
    route.payload_bytes += middle.motions.iter().map(Compact::heap_bytes).sum::<u128>()
        + middle.groups.iter().map(Group::heap_bytes).sum::<u128>();
    let offset = route.motions.len();
    route
        .groups
        .extend(middle.groups.into_iter().map(|mut group| {
            group.end += offset;
            group
        }));
    route.motions.extend(middle.motions);
    route.actions.extend(middle.actions);
    route.current = collapsed;
    for action in births.into_iter().rev() {
        route.apply(action)?;
    }
    route.finish(before)
}
