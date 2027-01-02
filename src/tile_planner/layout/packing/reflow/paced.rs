use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use super::{Layout, Space, construct::Builder, endpoint, sequence::Sequence};
use crate::tile_planner::Timeline;

#[path = "admission.rs"]
mod admission;
#[path = "clock.rs"]
mod clock;
#[path = "overdue.rs"]
mod overdue;

const COALESCE_TICKS: usize = 60;
const MEMBERSHIP_LOOK_AHEAD_TICKS: usize = 600;
/// How long playback runs once the last tile lands, for directories to fit their tiles.
const REST_TICKS: usize = 180;
/// How far before a late commit to hold discretionary moves, tried in order.
const HOLD_TICKS: [usize; 2] =
    [MEMBERSHIP_LOOK_AHEAD_TICKS, 2 * MEMBERSHIP_LOOK_AHEAD_TICKS];
/// Late commits to plan around, each at the cost of up to three whole plans.
const MAX_LATE_COMMITS: usize = 16;

/// Which tiles of an event must land every cast before it, and take none during it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CastPolicy {
    /// Every tile that moves or resizes.
    Reserve,
    /// Arriving tiles and those that change place, not the ones resizing around them.
    InPlace,
    /// Tiles whose sweep touches a closing one.
    ArchiveInPlace,
}

impl CastPolicy {
    fn reserves(
        self,
        sequence: &Sequence,
        motion: &super::sequence::Scheduled,
        local: usize,
    ) -> bool {
        let id = motion.members[local];
        match self {
            Self::Reserve => true,
            Self::InPlace => {
                sequence.before.tiles[id].is_none() || !sequence.preserves_slot(id)
            }
            Self::ArchiveInPlace => sequence.touches_closure(motion, local),
        }
    }
}

#[derive(Debug)]
pub(super) struct Event {
    #[cfg(test)]
    pub source: usize,
    #[cfg(test)]
    pub padding_start: usize,
    casts: CastPolicy,
    #[cfg(test)]
    independent: bool,
    holds_order: bool,
    pub start: usize,
    pub end: usize,
    pub sequence: Sequence,
    #[cfg(test)]
    pending_birth: Option<usize>,
}

impl Event {
    fn scheduled(
        source: usize,
        padding_start: usize,
        start: usize,
        sequence: Sequence,
        pending_birth: Option<usize>,
        hold_ticks: usize,
    ) -> Self {
        #[cfg(not(test))]
        let _ = (source, padding_start, pending_birth);
        Self {
            #[cfg(test)]
            source,
            #[cfg(test)]
            padding_start,
            casts: CastPolicy::Reserve,
            #[cfg(test)]
            independent: false,
            holds_order: hold_ticks > 0,
            start,
            end: start + sequence.ticks + hold_ticks,
            sequence,
            #[cfg(test)]
            pending_birth,
        }
    }

    fn motion_end(&self) -> usize {
        self.start + self.sequence.ticks
    }

    fn retain(
        self,
        events: &mut Vec<Self>,
        bytes: &mut u128,
        limit: u128,
        ready: usize,
    ) -> Result<(), crate::tile_planner::Error> {
        *bytes += self.sequence.heap_bytes();
        events.push(self);
        check_memory(ready, *bytes + super::buffer_bytes(events), limit)
    }

    fn reserves(&self, repository: usize) -> bool {
        self.sequence.motions.iter().any(|motion| {
            motion
                .members
                .binary_search(&repository)
                .is_ok_and(|local| self.casts.reserves(&self.sequence, motion, local))
        })
    }

    fn cache_bytes(&self) -> u128 {
        std::mem::size_of::<Self>() as u128 + self.sequence.heap_bytes()
    }

    fn service_ready(&self, repository: usize) -> Option<usize> {
        self.sequence
            .motions
            .iter()
            .filter(|motion| {
                motion
                    .members
                    .binary_search(&repository)
                    .is_ok_and(|local| {
                        motion.keeps(local)
                            && self.casts.reserves(&self.sequence, motion, local)
                    })
            })
            .map(|motion| self.start + motion.end)
            .chain(
                self.birth_intervals()
                    .filter(|&(id, ..)| id == repository)
                    .map(|(.., end)| end),
            )
            .max()
    }

    fn fade_started(&self, arrived: usize) -> bool {
        self.casts == CastPolicy::ArchiveInPlace
            && arrived >= self.start.saturating_sub(archive_fade_ticks())
    }

    #[cfg(test)]
    fn archive_cells(&self, tick: usize) -> impl Iterator<Item = super::Tile> + '_ {
        self.sequence
            .motions
            .iter()
            .filter(move |motion| tick < self.start + motion.end)
            .flat_map(move |motion| {
                motion
                    .members
                    .iter()
                    .enumerate()
                    .filter_map(move |(local, &id)| {
                        if !motion.lifecycle(local).1
                            || self.sequence.after.tiles[id].is_some()
                        {
                            return None;
                        }
                        if tick < self.start + motion.start {
                            self.sequence.before.gutters[id]
                        } else {
                            motion.motion.source().gutters[local]
                        }
                    })
            })
    }

    fn finish_started(&mut self, arrived: usize) -> bool {
        let target = self.sequence.after.clone();
        let hold_ticks = self.end - (self.start + self.sequence.ticks);
        if !self
            .sequence
            .finish_started(arrived.saturating_sub(self.start))
        {
            return false;
        }
        self.holds_order &= self.sequence.after == target;
        self.end = self.start
            + self.sequence.ticks
            + usize::from(self.holds_order) * hold_ticks;
        true
    }

    /// Each repository this event adds, with the ticks its tile starts and
    /// finishes appearing; a tile with no motion of its own appears when the
    /// event's motion ends.
    pub(super) fn birth_intervals(
        &self,
    ) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.sequence
            .before
            .tiles
            .iter()
            .zip(&self.sequence.after.tiles)
            .enumerate()
            .filter_map(|(id, (before, after))| {
                if before.is_some() || after.is_none() {
                    return None;
                }
                let motion = self.sequence.motions.iter().find(|motion| {
                    motion.members.binary_search(&id).is_ok_and(|local| {
                        motion.motion.target().tiles[local].is_some()
                    })
                });
                let settled = self.start + self.sequence.ticks;
                Some(motion.map_or((id, settled, settled), |motion| {
                    (id, self.start + motion.start, self.start + motion.end)
                }))
            })
    }
}

impl Event {
    fn displayed_order(
        &self,
        tick: usize,
        mut growing: impl FnMut(usize),
    ) -> Vec<usize> {
        let seq = &self.sequence;
        if tick >= self.start + seq.ticks {
            return seq.after.order().collect();
        }
        let mut order: Vec<_> = seq.before.order().collect();
        for (id, _, end) in self
            .birth_intervals()
            .filter(|&(_, start, _)| start <= tick)
        {
            if tick < end {
                growing(id);
            }
            let position = seq
                .after
                .order()
                .skip_while(|&next| next != id)
                .find_map(|next| order.iter().position(|&present| present == next))
                .unwrap_or(order.len());
            order.insert(position, id);
        }
        order
    }

    /// Whether this event, started by `tick`, swaps `repository` in an exchange there.
    #[cfg(test)]
    fn exchanges(&self, tick: usize, repository: usize) -> bool {
        tick < self.end
            && self.sequence.motions.iter().any(|motion| {
                motion.start <= tick - self.start
                    && tick - self.start < motion.end
                    && motion.members.contains(&repository)
                    && matches!(motion.motion, super::construct::Motion::Exchange(_))
            })
    }
}

#[cfg(test)]
thread_local! {
    static EVENTS_VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Planned tile events in start order. Under test, `iter` counts the events it
/// yields, so a test can show that per-frame reads never scan the remaining history.
#[derive(Debug, Default)]
pub(super) struct Events(Vec<Event>);

#[cfg(test)]
type EventIter<'a> = std::iter::Inspect<std::slice::Iter<'a, Event>, fn(&&Event)>;
#[cfg(not(test))]
type EventIter<'a> = std::slice::Iter<'a, Event>;

impl Events {
    pub(super) fn iter(&self) -> EventIter<'_> {
        self.iter_before(self.0.len())
    }

    fn iter_before(&self, end: usize) -> EventIter<'_> {
        #[cfg(test)]
        return self.0[..end]
            .iter()
            .inspect(|_| EVENTS_VISITED.set(EVENTS_VISITED.get() + 1));
        #[cfg(not(test))]
        self.0[..end].iter()
    }
}

impl<'a> IntoIterator for &'a Events {
    type Item = &'a Event;
    type IntoIter = EventIter<'a>;

    fn into_iter(self) -> EventIter<'a> {
        self.iter()
    }
}

impl std::ops::Deref for Events {
    type Target = Vec<Event>;

    fn deref(&self) -> &Vec<Event> {
        &self.0
    }
}

impl std::ops::DerefMut for Events {
    fn deref_mut(&mut self) -> &mut Vec<Event> {
        &mut self.0
    }
}

/// Events yielded by `Events::iter` on this thread so far.
#[cfg(test)]
pub(crate) fn events_visited() -> usize {
    EVENTS_VISITED.get()
}

#[derive(Debug)]
pub struct Program {
    opening: Layout,
    pub(super) events: Events,
    /// Fade interval of each repository's first archive, read once per file per frame.
    archive_fades: Vec<Option<(usize, usize)>>,
    /// The last tick that any event up to each index still covers, so a lookup at a
    /// tick walks back only over events that can be in progress there.
    reach: Vec<usize>,
    pub source_end: usize,
    pub worst_planning: Duration,
    pub search_cost: super::search::SearchCost,
    pacing: crate::tile_planner::Pacing,
    #[cfg(test)]
    space: Space,
    #[cfg(test)]
    held: Vec<RangeInclusive<usize>>,
    /// Latest start planned for each commit, accepted waits included; empty without a retry.
    #[cfg(test)]
    limits: Vec<usize>,
}

struct PlanningWindow<'a> {
    states: &'a [(usize, Vec<bool>)],
    look_ahead: usize,
    /// Source ticks, both ends inclusive, whose decisions make no discretionary move.
    held: &'a [RangeInclusive<usize>],
    /// Planning stops once a commit starts after its limit here.
    limits: Option<&'a [usize]>,
}

impl PlanningWindow<'_> {
    fn holds(&self, ready: usize) -> bool {
        self.held.iter().any(|held| held.contains(&ready))
    }

    /// When a retry can reconsider the order its windows hold at `ready`.
    fn release(&self, ready: usize) -> Option<usize> {
        self.limits?;
        let windows = self.held.iter().filter(|held| held.contains(&ready));
        windows.map(|held| held.end().saturating_add(1)).max()
    }

    /// Whether a commit scheduled from index `served` on starts too late.
    fn is_late(&self, clock: &clock::Clock<'_>, served: usize) -> bool {
        self.limits
            .is_some_and(|limits| clock.starts_later(served, limits))
    }
}

fn ready_event(
    states: &[(usize, Vec<bool>)],
    cursor: usize,
    source_end: usize,
) -> usize {
    let ready = (states[cursor].0 + COALESCE_TICKS).min(source_end);
    let membership = &states[cursor - 1].1;
    states[cursor..]
        .iter()
        .take_while(|(tick, _)| *tick <= ready)
        .find(|(_, next)| next != membership)
        .map_or(ready, |(barrier, _)| *barrier)
}
fn next_event(
    states: &[(usize, Vec<bool>)],
    cursor: usize,
    source_end: usize,
    wake: Option<usize>,
    clock: &clock::Clock<'_>,
    lag: usize,
) -> usize {
    let changed = states.get(cursor).map(|(tick, _)| {
        let ready = ready_event(states, cursor, source_end);
        if lag == 0 {
            return ready;
        }
        clock
            .deadline(clock.through(*tick), lag)
            .map_or(ready, |deadline| ready.min(deadline))
    });
    changed
        .into_iter()
        .chain(wake)
        .min()
        .expect("pending event")
}

fn archive_fade_ticks() -> usize {
    usize::try_from(crate::tile_planner::REPOSITORY_FADE_TICKS).expect("bounded fade")
}

fn membership_changes(
    states: &[(usize, Vec<bool>)],
) -> impl Iterator<Item = (usize, &[bool])> {
    states
        .array_windows()
        .filter_map(|[(_, before), (tick, after)]| {
            (before != after).then_some((*tick, after.as_slice()))
        })
}

fn changed_states(timeline: Timeline<'_>) -> Vec<(usize, Vec<bool>)> {
    let mut states = vec![(0, active(timeline, 0))];
    for tick in 1..timeline.live_items.len() {
        let membership = active(timeline, tick);
        if membership != states.last().expect("initial state").1
            || timeline.live_items[tick] != timeline.live_items[tick - 1]
        {
            states.push((tick, membership));
        }
    }
    states
}

fn event_target(
    current: &Layout,
    states: &[(usize, Vec<bool>)],
    cursor: usize,
    space: Space,
    horizon: usize,
    landed_counts: &impl Fn(usize) -> Vec<f32>,
) -> (Layout, Option<usize>) {
    let (selected, membership) = &states[cursor];
    let mut target =
        endpoint::select(space, &landed_counts(*selected), membership, current);
    let mut pending_birth = None;
    if let Some((next_tick, next_membership)) = states[cursor + 1..]
        .iter()
        .take_while(|(tick, _)| *tick <= horizon)
        .find(|(_, next)| next != membership)
        .filter(|(_, next)| {
            membership
                .iter()
                .zip(next)
                .all(|(&live, &later)| !live || later)
        })
    {
        let future = endpoint::select(
            space,
            &landed_counts(*next_tick),
            next_membership,
            current,
        );
        if let Some(collapsed) =
            prepare_birth(current, &target, future, membership, space)
        {
            target = collapsed;
            pending_birth.replace(*next_tick);
        }
    }
    (target, pending_birth)
}

fn current_target(
    opening: &Layout,
    events: &mut [Event],
    arrived: usize,
    retained: &mut u128,
    target_for: impl Fn(&Layout) -> (Layout, Option<usize>),
) -> (Layout, usize, Layout, Option<usize>) {
    let (mut current, mut layout) = events.last().map_or_else(
        || (opening.clone(), arrived),
        |event| (event.sequence.after.clone(), arrived.max(event.end)),
    );
    let (mut target, mut pending_birth) = target_for(&current);
    if target != current
        && let Some((previous, earlier)) = events.split_last_mut()
        && !previous.fade_started(arrived)
        && arrived < previous.start + previous.sequence.ticks
    {
        let bytes = previous.sequence.heap_bytes();
        if previous.finish_started(arrived) {
            if let Some(prior) = earlier.last() {
                previous.end = previous.end.max(prior.end);
            }
            *retained = *retained - bytes + previous.sequence.heap_bytes();
            // Both endpoint selection and birth preparation depend on the cuts,
            // so a truncated resize with the same columns can reuse the target.
            if current.columns != previous.sequence.after.columns {
                (target, pending_birth) = target_for(&previous.sequence.after);
            }
            current = previous.sequence.after.clone();
            layout = arrived.max(previous.end);
        }
    }
    (current, layout, target, pending_birth)
}

fn active(timeline: Timeline<'_>, tick: usize) -> Vec<bool> {
    timeline
        .births
        .iter()
        .zip(timeline.archives)
        .map(|(&(start, _), exit)| {
            start <= tick
                && exit.is_none_or(|exit| {
                    exit.start > u64::try_from(tick).expect("bounded tick")
                })
        })
        .collect()
}

fn geometry_is_legal(layout: &Layout) -> bool {
    layout.tiles.iter().any(Option::is_some) && layout.settled_geometry_fits()
}

fn settled_layout_is_legal(layout: &Layout, space: Space) -> bool {
    if !geometry_is_legal(layout) {
        return false;
    }
    let ordered: Vec<_> = layout
        .columns
        .iter()
        .flat_map(super::columns::Column::members)
        .filter_map(|id| layout.tiles[id])
        .collect();
    if !ordered
        .windows(2)
        .all(|pair| pair[0].area() + 1e-6 >= pair[1].area())
    {
        return false;
    }
    let largest = ordered.first().expect("nonempty settled layout");
    let field = space.field(super::super::GUTTER_MARGIN);
    let inset =
        glam::Vec2::splat(space.gap) / crate::tile_planner::model::framing::VIEWPORT;
    (largest.low.x - field.low.x - inset.x).abs() < 1e-5
        && (largest.high.y - field.high.y + inset.y).abs() < 1e-5
}

fn landed_counts(timeline: Timeline<'_>) -> impl Fn(usize) -> Vec<f32> + '_ {
    let first_counts: Vec<_> = (0..timeline.births.len())
        .map(|id| {
            timeline
                .live_items
                .iter()
                .enumerate()
                .find_map(|(tick, row)| (row[id] > 0.0).then_some((tick, row[id])))
        })
        .collect();
    move |tick: usize| {
        timeline.live_items[tick]
            .iter()
            .enumerate()
            .map(|(id, &count)| {
                first_counts[id]
                    .filter(|&(first, _)| tick < first)
                    .map_or(count, |(_, first)| first)
            })
            .collect::<Vec<_>>()
    }
}

fn prepare_birth(
    current: &Layout,
    target: &Layout,
    future: Layout,
    membership: &[bool],
    space: Space,
) -> Option<Layout> {
    let mut collapsed = Builder::new(future, space);
    for (id, &live) in membership.iter().enumerate() {
        if !live && collapsed.current.tiles[id].is_some() {
            collapsed.archive(id);
        }
    }
    let mut survivors = Builder::new(current.clone(), space);
    for (id, &live) in membership.iter().enumerate() {
        if !live && survivors.current.tiles[id].is_some() {
            survivors.archive(id);
        }
    }
    (collapsed.members() == survivors.members()
        && collapsed.current.columns.len() != target.columns.len()
        && settled_layout_is_legal(&collapsed.current, space))
    .then_some(collapsed.current)
}
#[cfg(test)]
thread_local! {
    /// Events whose reorder was deferred, counted beside the log line.
    static DEFERRED_REORDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The event's plan and the layout it reaches, or `None` when a deferred
/// reorder leaves nothing to move.
fn search_event(
    current: &Layout,
    target: &Layout,
    space: Space,
    memory: (u128, u128),
    ready: usize,
    budget: super::search::Budget,
) -> Result<Option<(super::search::Plan, Layout)>, crate::tile_planner::Error> {
    use super::search::constructive::{Stuck, membership_only};
    use crate::tile_planner::Error;
    let (baseline, limit) = memory;
    let route = super::search::plan_with_budget(
        current,
        target,
        space,
        limit.saturating_sub(baseline),
        ready,
        budget,
    )
    .map_err(|error| match error {
        Error::MemoryLimit {
            source_tick,
            retained,
            ..
        } => Error::MemoryLimit {
            source_tick,
            retained: baseline + retained,
            limit,
        },
        other => other,
    })?;
    let Some(plan) = route else {
        eprintln!(
            "tile planning reorder_deferred event={ready} repositories={} gap={}",
            target.tiles.iter().flatten().count(),
            super::order_bound::estimate(current, target),
        );
        #[cfg(test)]
        DEFERRED_REORDERS.set(DEFERRED_REORDERS.get() + 1);
        let within = limit.saturating_sub(baseline);
        let (held, plan) = membership_only(current, target, space, within).map_err(
            |stuck| match stuck {
                Stuck::Field => Error::InvalidTimeline(
                    "the field cannot fit another repository column at the minimum tile side",
                ),
                Stuck::Memory(retained) => Error::MemoryLimit {
                    source_tick: ready,
                    retained: baseline + retained,
                    limit,
                },
            },
        )?;
        return Ok((held != *current).then_some((plan, held)));
    };
    if let Some(limit) = plan.limit_hit {
        eprintln!(
            "tile planning limit={limit:?} event={ready} repositories={} count={} bound={} gap={}",
            target.tiles.iter().flatten().count(),
            plan.primitives,
            plan.lower_bound,
            plan.primitives - plan.lower_bound,
        );
    }
    Ok(Some((plan, target.clone())))
}
fn check_memory(
    source_tick: usize,
    retained: u128,
    limit: u128,
) -> Result<(), crate::tile_planner::Error> {
    if retained > limit {
        return Err(crate::tile_planner::Error::MemoryLimit {
            source_tick,
            retained,
            limit,
        });
    }
    Ok(())
}

fn opening_layout(space: Space, counts: &[f32], active: &[bool]) -> Layout {
    endpoint::select(space, counts, active, &Layout::default())
}

fn after_archive_fade(sequence: &Sequence, events: &[Event], earliest: usize) -> usize {
    let fade = archive_fade_ticks();
    sequence
        .before
        .tiles
        .iter()
        .zip(&sequence.after.tiles)
        .enumerate()
        .filter(|(_, (before, after))| before.is_some() && after.is_none())
        .map(|(id, _)| {
            // A closure cut back to zero motion cannot restart the fade.
            let stationary = events
                .iter()
                .rev()
                .take_while(|event| event.motion_end() + fade > earliest)
                .find(|event| {
                    event.sequence.ticks > 0
                        && (event.sequence.only_resizes() || event.sequence.touches(id))
                })
                .map_or(0, Event::motion_end);
            stationary + fade
        })
        .fold(earliest, usize::max)
}

impl Program {
    pub fn retained_bytes(&self) -> u128 {
        std::mem::size_of::<Self>() as u128
            + self.opening.heap_bytes()
            + self.pacing.retained_bytes()
            + super::buffer_bytes(&self.events)
            + super::buffer_bytes(&self.archive_fades)
            + super::buffer_bytes(&self.reach)
            + self
                .events
                .iter()
                .map(|event| event.sequence.heap_bytes())
                .sum::<u128>()
    }
    #[cfg(test)]
    pub(crate) fn sample_source(
        &self,
        source: usize,
        births: &[(usize, usize)],
    ) -> Layout {
        let tick = self.layout_tick(source);
        let tick =
            self.birth_intervals()
                .iter()
                .fold(tick, |tick, &(id, start, end)| {
                    let Some(&(_, elapsed)) =
                        births.iter().find(|&&(member, _)| member == id)
                    else {
                        return tick;
                    };
                    if elapsed < end - start {
                        tick.min(start + elapsed)
                    } else {
                        tick
                    }
                });
        eprintln!(
            "SOURCE_BOUNDARY source={source} layout={tick} births={:?} events={:?}",
            self.birth_intervals(),
            self.events
                .iter()
                .map(|event| (event.source, event.start, event.end))
                .collect::<Vec<_>>()
        );
        self.sample(tick)
    }

    #[cfg(test)]
    pub(crate) fn minimum_side_exempt(&self, tick: usize, id: usize) -> bool {
        self.events.iter().any(|event| {
            event.start <= tick
                && tick < event.end
                && event.sequence.lifecycle_at(tick - event.start, id)
        })
    }

    #[cfg(test)]
    pub(crate) fn archive_cells(&self, tick: usize) -> Vec<super::Tile> {
        self.events
            .iter()
            .filter(|event| {
                event.start.saturating_sub(archive_fade_ticks()) <= tick
                    && tick < event.start + event.sequence.ticks
            })
            .flat_map(|event| event.archive_cells(tick))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn moving_tile(&self, tick: usize, id: usize) -> bool {
        self.reaching(tick).any(|event| {
            tick < event.start + event.sequence.ticks && event.sequence.touches(id)
        })
    }

    #[cfg(test)]
    pub(crate) fn gutter_cells(&self, tick: usize) -> Vec<(super::Tile, glam::Vec2)> {
        self.events
            .iter()
            .filter(|event| event.start <= tick && tick < event.end)
            .flat_map(|event| event.sequence.gutter_cells(tick - event.start))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn occupied_transfer_heads(space: Space) -> Vec<[super::Tile; 3]> {
        let mut builder = Builder::new(Layout::default(), space);
        let mut layout = Layout {
            tiles: vec![None; 4],
            gutters: vec![None; 4],
            columns: Vec::new(),
        };
        let columns = vec![vec![0, 1], vec![2], vec![3]];
        let left = builder.field.low.x;
        builder.column(&mut layout, &columns[0], 0, left, left + 88.0, None);
        builder.column(&mut layout, &columns[1], 1, left + 88.0, left + 176.0, None);
        builder.column(
            &mut layout,
            &columns[2],
            2,
            left + 176.0,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut layout, &columns);
        builder.current = layout;
        builder.transfer_member(0, 1);
        builder
            .moves
            .iter()
            .flat_map(|motion| {
                (0..=motion.duration()).map(|tick| {
                    let frame = motion.sample(tick);
                    [0, 1, 2].map(|id| frame.tiles[id].unwrap())
                })
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn opening_transfer_heads(
        space: Space,
        members: usize,
        width: f64,
    ) -> Vec<super::Tile> {
        let mut builder = Builder::new(Layout::default(), space);
        let mut layout = Layout {
            tiles: vec![None; members + 1],
            gutters: vec![None; members + 1],
            columns: Vec::new(),
        };
        let columns = vec![vec![0], (1..=members).collect()];
        let split = builder.field.high.x - width;
        builder.column(
            &mut layout,
            &columns[0],
            0,
            builder.field.low.x,
            split,
            None,
        );
        builder.column(
            &mut layout,
            &columns[1],
            1,
            split,
            builder.field.high.x,
            None,
        );
        Builder::columns(&mut layout, &columns);
        builder.current = layout;
        builder.open_column(1);
        builder
            .moves
            .iter()
            .flat_map(|motion| {
                (0..=motion.duration())
                    .map(|tick| motion.sample(tick).tiles[members].unwrap())
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn exact_state(&self) -> String {
        format!(
            "{:?}{:?}{:?}{:?}",
            self.opening, self.events, self.source_end, self.space
        )
    }

    #[cfg(test)]
    pub fn compile(timeline: Timeline<'_>, space: Space) -> Self {
        Self::compile_with_look_ahead(timeline, space, MEMBERSHIP_LOOK_AHEAD_TICKS)
    }

    #[cfg(test)]
    fn compile_with_look_ahead(
        timeline: Timeline<'_>,
        space: Space,
        look_ahead: usize,
    ) -> Self {
        Self::compile_bounded(
            timeline,
            space,
            look_ahead,
            2 * 1024 * 1024 * 1024,
            None,
            crate::tile_planner::Services::default(),
        )
        .expect("test plan fits RAM budget")
    }

    #[cfg(test)]
    pub fn compile_with_memory_limit(
        timeline: Timeline<'_>,
        space: Space,
        memory_limit: u128,
    ) -> Result<Self, crate::tile_planner::Error> {
        Self::compile_with_limits(timeline, space, memory_limit, None)
    }

    #[cfg(test)]
    pub fn compile_with_limits(
        timeline: Timeline<'_>,
        space: Space,
        memory_limit: u128,
        planning_time: Option<Duration>,
    ) -> Result<Self, crate::tile_planner::Error> {
        Self::compile_with_services(
            timeline,
            space,
            memory_limit,
            planning_time,
            crate::tile_planner::Services::default(),
        )
    }

    pub fn compile_with_services(
        timeline: Timeline<'_>,
        space: Space,
        memory_limit: u128,
        planning_time: Option<Duration>,
        services: crate::tile_planner::Services<'_>,
    ) -> Result<Self, crate::tile_planner::Error> {
        Self::compile_bounded(
            timeline,
            space,
            MEMBERSHIP_LOOK_AHEAD_TICKS,
            memory_limit,
            planning_time,
            services,
        )
    }

    fn compile_bounded(
        timeline: Timeline<'_>,
        space: Space,
        look_ahead: usize,
        memory_limit: u128,
        planning_time: Option<Duration>,
        services: crate::tile_planner::Services<'_>,
    ) -> Result<Self, crate::tile_planner::Error> {
        let counts = landed_counts(timeline);
        let opening = opening_layout(space, &counts(0), &active(timeline, 0));
        let states = changed_states(timeline);
        let build =
            |held: &[RangeInclusive<usize>], limits: Option<&[usize]>, limit| {
                let mut program = Self {
                    opening: opening.clone(),
                    events: Events::default(),
                    archive_fades: Vec::new(),
                    reach: Vec::new(),
                    source_end: timeline.live_items.len() - 1,
                    worst_planning: Duration::ZERO,
                    search_cost: super::search::SearchCost::default(),
                    pacing: crate::tile_planner::Pacing::default(),
                    #[cfg(test)]
                    space,
                    #[cfg(test)]
                    held: held.to_vec(),
                    #[cfg(test)]
                    limits: limits.unwrap_or_default().to_vec(),
                };
                let check_starts = program.plan_events(
                    timeline,
                    space,
                    &PlanningWindow {
                        states: &states,
                        look_ahead,
                        held,
                        limits,
                    },
                    (limit, planning_time),
                    clock::Clock::new(timeline, services),
                    &counts,
                )?;
                Ok::<_, crate::tile_planner::Error>((program, check_starts))
            };
        let hold_through = |tick| {
            build(&[RangeInclusive::new(0, tick)], None, memory_limit)
                .map(|(plan, _)| plan)
        };
        #[cfg(test)]
        if admission::LIFECYCLE_ONLY.get() {
            return hold_through(usize::MAX);
        }
        let (plan, check_starts) = build(&[], None, memory_limit)?;
        // An explicit overdue pause authorises a wait for a lasting rank.
        if !check_starts || space.motion.pause_ticks != 0 {
            return Ok(plan);
        }
        let commits = services.commits;
        let Some(last) = commits.last() else {
            return Ok(plan);
        };
        if commits.iter().enumerate().all(|(index, commit)| {
            plan.pacing.service_tick(index, commit.tick) == commit.tick
        }) {
            return Ok(plan);
        }
        // A move can change who closes a gap several births later, so compare
        // actual starts with those of a plan that makes no discretionary move.
        let available = memory_limit.saturating_sub(plan.retained_bytes());
        let everything = [RangeInclusive::new(0, usize::MAX)];
        let Ok(latest) =
            build(&everything, None, available).map(|(lifecycle, _)| lifecycle.pacing)
        else {
            drop(plan);
            return hold_through(last.tick);
        };
        let starts = commits
            .iter()
            .enumerate()
            .map(|(index, commit)| latest.service_tick(index, commit.tick));
        let Some(late) = plan.first_late(commits, starts.clone()) else {
            return Ok(plan);
        };
        drop(plan);
        let limits: Vec<_> = starts.collect();
        drop(latest);
        let available =
            memory_limit.saturating_sub(std::mem::size_of_val(&limits[..]) as u128);
        let retry = |held: &[RangeInclusive<usize>], limits: &[usize]| {
            build(held, Some(limits), available).map(|(plan, _)| plan)
        };
        Self::plan_around(late, commits, limits, retry).or_else(|_| {
            eprintln!("tile pacing decision=hold-every-reorder limit=memory");
            hold_through(last.tick)
        })
    }

    /// Holds moves before each late commit, or accepts its wait where that never helps.
    fn plan_around(
        mut late: (usize, usize),
        commits: &[crate::tile_planner::Service],
        mut limits: Vec<usize>,
        plan: impl Fn(
            &[RangeInclusive<usize>],
            &[usize],
        ) -> Result<Self, crate::tile_planner::Error>,
    ) -> Result<Self, crate::tile_planner::Error> {
        let mut held = Vec::new();
        'late: for _ in 0..MAX_LATE_COMMITS {
            let (index, wait) = late;
            let tick = commits[index].tick;
            let holds = HOLD_TICKS.map(|width| Some(tick.saturating_sub(width)..=tick));
            let earlier = held.len();
            for hold in holds.into_iter().chain([None]) {
                held.truncate(earlier);
                if hold.is_none() {
                    // Settled order alone can cause this wait, beside an archive say.
                    eprintln!(
                        "tile pacing commit_tick={tick} decision=accept-wait ticks={wait}"
                    );
                    limits[index..].iter_mut().for_each(|limit| *limit += wait);
                }
                held.extend(hold);
                let retry = plan(&held, &limits)?;
                let Some(next) = retry.first_late(commits, limits.iter().copied())
                else {
                    return Ok(retry);
                };
                if next.0 > index {
                    late = next;
                    continue 'late;
                }
            }
        }
        eprintln!("tile pacing decision=accept-waits limit=late-commits");
        limits.fill(usize::MAX);
        plan(&held, &limits)
    }

    /// Index of the first commit that starts after its limit, and by how many ticks.
    fn first_late(
        &self,
        commits: &[crate::tile_planner::Service],
        limits: impl Iterator<Item = usize>,
    ) -> Option<(usize, usize)> {
        let starts = commits
            .iter()
            .enumerate()
            .map(|(index, commit)| self.pacing.service_tick(index, commit.tick));
        starts
            .zip(limits)
            .enumerate()
            .find(|(_, (start, limit))| start > limit)
            .map(|(index, (start, limit))| (index, start - limit))
    }

    fn plan_events(
        &mut self,
        timeline: Timeline<'_>,
        space: Space,
        window: &PlanningWindow<'_>,
        (memory_limit, planning_time): (u128, Option<Duration>),
        mut clock: clock::Clock<'_>,
        landed_counts: impl Fn(usize) -> Vec<f32>,
    ) -> Result<bool, crate::tile_planner::Error> {
        let states = window.states;
        let opening = &self.opening;
        let mut retained = std::mem::size_of::<Self>() as u128 + opening.heap_bytes();
        check_memory(0, retained, memory_limit)?;
        let (source_end, events) = (self.source_end, &mut self.events);
        let mut cursor = 1;
        let lag = space.motion.max_reorder_lag as usize;
        let mut debt =
            admission::Debt::new(if lag == 0 { 0 } else { opening.tiles.len() });
        retained +=
            debt.prepare_forecast(timeline, &clock, space, retained, memory_limit);
        let mut wake: Option<usize> = None;
        let mut memberships = membership_changes(states).peekable();
        while cursor < states.len() || wake.is_some() {
            let ready =
                next_event(states, cursor, source_end, wake.take(), &clock, lag);
            let first = cursor;
            cursor += states[cursor..].partition_point(|(tick, _)| *tick <= ready);
            let selected = cursor - 1;
            let served = clock.displayed();
            let arrived = debt.advance_clock(&mut clock, ready, events, opening);
            if window.is_late(&clock, served) {
                break;
            }
            let retrying = debt.retrying(ready, arrived, events);
            let began = Instant::now();
            let horizon = ready.saturating_add(window.look_ahead);
            let target_for = |layout: &Layout| {
                event_target(layout, states, selected, space, horizon, &landed_counts)
            };
            let (current, layout, target, pending_birth) =
                current_target(opening, events, arrived, &mut retained, target_for);
            let debt_since = debt.first_inversion(
                &states[first.min(selected)..=selected],
                &current,
                &target,
                space,
                &clock,
                &landed_counts,
            );
            if ready == source_end
                && clock.last_service_at(ready)
                && debt_since.is_some_and(|since| clock.deadline(since, lag).is_none())
                && current.same_membership(&target)
            {
                wake = Some(ready + 1);
                continue;
            }
            if target == current {
                continue;
            }
            let baseline =
                retained + super::buffer_bytes(events) + clock.retained_bytes();
            let memory = (baseline, memory_limit);
            let budget = super::search::Budget::event(planning_time, began);
            while memberships.next_if(|(tick, _)| *tick <= ready).is_some() {}
            let attempt = admission::Attempt {
                current: &current,
                target: &target,
                space,
                clock: &clock,
                events,
                archives: timeline.archives,
                horizon,
                ready,
                arrived,
                layout: clock.layout_ready(layout, ready, source_end),
                remaining: memory_limit.saturating_sub(baseline),
            };
            let next_layout = if lag == u32::MAX as usize {
                memberships.peek().map(|(tick, _)| *tick)
            } else {
                (cursor < states.len())
                    .then(|| next_event(states, cursor, source_end, None, &clock, lag))
            };
            let window = admission::Window {
                hold: window.holds(ready),
                release: window.release(ready),
                counts_at: states[selected].0,
                forecast_at: horizon.min(source_end),
                source_end,
                next_layout,
                next_change: states.get(cursor).map(|state| state.0),
            };
            let (event, retry) = attempt.plan(
                &mut debt,
                debt_since,
                pending_birth,
                &window,
                (memory, budget),
                &landed_counts,
            )?;
            wake = retry;
            self.worst_planning = self.worst_planning.max(began.elapsed());
            if let Some(event) = event.filter(|step| !attempt.restarts_fade(step)) {
                debt.check_starts |= retrying;
                event.retain(events, &mut retained, memory_limit, ready)?;
            }
        }
        self.finish_pacing(clock, debt, retained, memory_limit)
    }

    fn finish_pacing(
        &mut self,
        clock: clock::Clock<'_>,
        debt: admission::Debt,
        retained: u128,
        memory_limit: u128,
    ) -> Result<bool, crate::tile_planner::Error> {
        self.search_cost = debt.search;
        let check_starts = debt.check_starts;
        let retained = retained - debt.forecast.bytes();
        drop(debt);
        let (pacing, end) = clock.finish(self.source_end, REST_TICKS, &self.events);
        self.source_end = end;
        self.archive_fades = (0..self.opening.tiles.len())
            .map(|repository| self.archive_fade_interval(repository))
            .collect();
        self.reach = self
            .events
            .iter()
            .scan(0, |reach, event| {
                *reach = (*reach)
                    .max(event.end)
                    .max(event.start + event.sequence.ticks);
                Some(*reach)
            })
            .collect();
        check_memory(
            self.source_end,
            retained
                + super::buffer_bytes(&self.events)
                + super::buffer_bytes(&self.archive_fades)
                + super::buffer_bytes(&self.reach)
                + pacing.retained_bytes(),
            memory_limit,
        )?;
        self.pacing = pacing;
        Ok(check_starts)
    }

    pub fn layout_tick(&self, source: usize) -> usize {
        self.pacing.layout_tick(source)
    }

    pub fn source_tick(&self, layout: usize) -> usize {
        self.pacing.source_tick(layout)
    }

    /// The last event started by `tick`, whose sequence draws the layout there.
    fn latest_started(&self, tick: usize) -> Option<&Event> {
        let index = self.events.partition_point(|event| event.start <= tick);
        index.checked_sub(1).map(|index| &self.events[index])
    }

    pub(crate) fn displayed_order(&self, tick: usize) -> Vec<usize> {
        self.latest_started(tick).map_or_else(
            || self.opening.order().collect(),
            |event| event.displayed_order(tick, |_| {}),
        )
    }

    pub(crate) fn moving_members(&self, tick: usize) -> impl Iterator<Item = usize> {
        self.latest_started(tick)
            .into_iter()
            .flat_map(move |event| {
                let sequence = &event.sequence;
                sequence
                    .active(tick - event.start)
                    .into_iter()
                    .flat_map(move |index| {
                        sequence.motions[index].members.iter().copied()
                    })
            })
    }

    pub(crate) fn order_held(&self, tick: usize) -> bool {
        self.reaching(tick).any(|event| {
            event.holds_order
                && event.start + event.sequence.ticks <= tick
                && tick < event.end
        })
    }

    pub fn sample(&self, tick: usize) -> Layout {
        self.latest_started(tick).map_or_else(
            || self.opening.clone(),
            |event| event.sequence.sample(tick - event.start),
        )
    }

    pub fn last_tick(&self) -> usize {
        self.layout_tick(self.source_end)
    }

    #[cfg(test)]
    pub(crate) fn inspect(&self, tick: usize) -> serde_json::Value {
        let index = self.events.partition_point(|event| event.start <= tick);
        let event = index.checked_sub(1).map(|index| &self.events[index]);
        let bounds = |layout: &Layout| {
            layout
                .tiles
                .iter()
                .map(|tile| {
                    tile.map(|tile| [tile.low.x, tile.low.y, tile.high.x, tile.high.y])
                })
                .collect::<Vec<_>>()
        };
        serde_json::json!({
            "source": self.source_tick(tick),
            "field": [self.field().low.x, self.field().low.y, self.field().high.x, self.field().high.y],
            "heads": bounds(&self.sample(tick)),
            "archive_fades": (0..self.opening.tiles.len()).filter_map(|repository| {
                self.archive_fades[repository].map(|(start, end)| [repository, start, end])
            }).collect::<Vec<_>>(),
            "archive_regions": self.events.iter().filter(|event| {
                event.start.saturating_sub(archive_fade_ticks()) <= tick
                    && tick < event.start + event.sequence.ticks
            }).flat_map(|event| event.sequence.before.tiles.iter().enumerate().filter_map(|(id, tile)| {
                tile.filter(|_| event.sequence.after.tiles[id].is_none()).map(|tile| {
                    serde_json::json!({"id": id, "rect": [tile.low.x, tile.low.y, tile.high.x, tile.high.y]})
                })
            })).collect::<Vec<_>>(),
            "target": bounds(event.map_or(&self.opening, |event| &event.sequence.after)),
            "event": event.map(|event| [event.source, event.padding_start, event.start, event.start + event.sequence.ticks, event.end]),
            "pending_birth": event.and_then(|event| event.pending_birth),
            "active": event.map(|event| event.sequence.motions.iter().filter(|motion| {
                event.start + motion.start <= tick && tick < event.start + motion.end
            }).map(|motion| serde_json::json!({
                "members": motion.members, "start": event.start + motion.start,
                "end": event.start + motion.end,
                "primitive": match &motion.motion {
                    super::construct::Motion::Exchange(swap) => swap.inspect(&motion.members),
                    super::construct::Motion::Insert(insert) => insert.inspect(&motion.members, tick - event.start - motion.start),
                    super::construct::Motion::Across(insert) => insert.inspect(&motion.members),
                    super::construct::Motion::Resize { before, after, .. } => serde_json::json!({
                        "births": motion.members.iter().enumerate().filter_map(|(local, &id)| {
                            let absent = |cell: Option<super::Tile>| cell.is_none_or(|cell| !cell.high.cmpgt(cell.low).all());
                            (absent(before.gutters[local]) && !absent(after.gutters[local])).then_some(id)
                        }).collect::<Vec<_>>(),
                        "archives": motion.members.iter().enumerate().filter_map(|(local, &id)| {
                            after.gutters[local].is_none_or(|cell| !cell.high.cmpgt(cell.low).all()).then_some(id)
                        }).collect::<Vec<_>>(),
                    }),
                },
                "target": bounds(motion.motion.target()),
            })).collect::<Vec<_>>()),
            "trails": self.trails(tick).iter().map(|(id, tile)| serde_json::json!({"id": id, "bounds": [tile.low.x, tile.low.y, tile.high.x, tile.high.y]})).collect::<Vec<_>>()
        })
    }

    #[cfg(test)]
    pub fn independent_move_at(&self, tick: usize) -> bool {
        let index = self.events.partition_point(|event| event.start <= tick);
        index.checked_sub(1).is_some_and(|i| {
            let event = &self.events[i];
            event.independent && tick - event.start < event.sequence.ticks
        })
    }

    pub fn trails(&self, tick: usize) -> Vec<(usize, super::Tile)> {
        self.latest_started(tick)
            .map_or_else(Vec::new, |event| event.sequence.trails(tick - event.start))
    }

    /// Events started by `tick` that may still run there, latest first.
    fn reaching(&self, tick: usize) -> impl Iterator<Item = &Event> {
        let started = self.events.partition_point(|event| event.start <= tick);
        self.events
            .iter_before(started)
            .zip(&self.reach[..started])
            .rev()
            .take_while(move |&(_, &reach)| tick < reach)
            .map(|(event, _)| event)
    }

    pub fn shifting(&self, tick: usize) -> bool {
        self.reaching(tick)
            .any(|event| tick < event.start + event.sequence.ticks)
    }

    #[cfg(test)]
    pub fn exchanges(&self, tick: usize, repository: usize) -> bool {
        self.reaching(tick)
            .any(|event| event.exchanges(tick, repository))
    }

    /// Whether `shifting` and `exchanges` match a scan of every event at `tick`.
    #[cfg(test)]
    pub(crate) fn lookups_match_scan(&self, tick: usize) -> bool {
        let started = || self.events.0.iter().filter(|event| event.start <= tick);
        let shifting = started().any(|event| tick < event.start + event.sequence.ticks);
        shifting == self.shifting(tick)
            && (0..self.opening.tiles.len()).all(|repository| {
                started().any(|event| event.exchanges(tick, repository))
                    == self.exchanges(tick, repository)
            })
    }

    pub fn motion_intervals(&self) -> impl Iterator<Item = (usize, usize)> {
        self.events
            .iter()
            .filter(|event| event.sequence.ticks > 0)
            .map(|event| (event.start, event.start + event.sequence.ticks))
    }

    /// The end, start and member of each motion that a tile takes part in.
    pub fn member_motions(&self) -> impl Iterator<Item = (usize, usize, usize)> {
        self.events.iter().flat_map(|event| {
            let motions = event.sequence.motions.iter();
            motions.flat_map(|motion| {
                let ticks = (event.start + motion.end, event.start + motion.start);
                motion.members.iter().map(move |&id| (ticks.0, ticks.1, id))
            })
        })
    }

    #[cfg(test)]
    pub fn primitive_intervals(&self) -> impl Iterator<Item = (usize, usize)> {
        self.events.iter().flat_map(|event| {
            event
                .sequence
                .motions
                .iter()
                .map(|motion| (event.start + motion.start, event.start + motion.end))
        })
    }

    #[cfg(test)]
    pub fn field(&self) -> super::Tile {
        self.space.field(super::super::GUTTER_MARGIN)
    }

    pub fn pacing(&self) -> crate::tile_planner::Pacing {
        self.pacing.clone()
    }

    pub fn birth_intervals(&self) -> Vec<(usize, usize, usize)> {
        self.events
            .iter()
            .flat_map(Event::birth_intervals)
            .collect()
    }
    pub fn archive_fade(&self, tick: usize, repository: usize) -> Option<f32> {
        let (start, end) = self.archive_fades.get(repository).copied().flatten()?;
        Some(super::timing::progress(
            tick.saturating_sub(start),
            end - start,
        ))
    }

    fn archive_fade_interval(&self, repository: usize) -> Option<(usize, usize)> {
        let event = self.events.iter().find(|event| {
            event.sequence.before.tiles[repository].is_some()
                && event.sequence.after.tiles[repository].is_none()
        })?;
        let end = event.start;
        let start = end.saturating_sub(archive_fade_ticks());
        Some((start, end))
    }

    #[cfg(test)]
    pub fn archive_progress(&self, tick: usize, repository: usize) -> Option<f32> {
        let event = self.events.iter().find(|event| {
            event.sequence.before.tiles[repository].is_some()
                && event.sequence.after.tiles[repository].is_none()
        })?;
        let motion = event
            .sequence
            .motions
            .iter()
            .find(|motion| {
                motion
                    .members
                    .binary_search(&repository)
                    .is_ok_and(|local| {
                        motion.motion.target().gutters[local]
                            .is_none_or(|cell| !cell.high.cmpgt(cell.low).all())
                    })
            })
            .expect("archive has a closing motion");
        let start = event.start + motion.start;
        let end = event.start + motion.end;
        Some(super::timing::progress(
            tick.saturating_sub(start),
            end - start,
        ))
    }

    pub fn swap_gaps(
        &self,
    ) -> impl Iterator<Item = (usize, usize, Vec<usize>, f32, usize)> {
        self.events.iter().flat_map(|event| {
            event
                .sequence
                .motions
                .iter()
                .filter(|&motion| {
                    matches!(motion.motion, super::construct::Motion::Exchange(_))
                })
                .map(|motion| {
                    (
                        event.start + motion.start,
                        event.start + motion.end,
                        motion.members.clone(),
                        0.0,
                        0,
                    )
                })
        })
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let archives = self
            .events
            .iter()
            .map(|event| {
                event
                    .sequence
                    .before
                    .tiles
                    .iter()
                    .zip(&event.sequence.after.tiles)
                    .filter(|(before, after)| before.is_some() && after.is_none())
                    .count()
            })
            .sum();
        (self.birth_intervals().len(), archives)
    }

    #[cfg(test)]
    pub(crate) fn settled_glass_error_px(&self, space: Space) -> f32 {
        std::iter::once(&self.opening)
            .chain(self.events.iter().map(|event| &event.sequence.after))
            .map(|layout| super::geometry::settled_glass_error_px(layout, space))
            .fold(0.0, f32::max)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tile_planner::{Service, Services};
    use proptest::prelude::*;

    #[test]
    fn an_android_template_tile_accepts_subpixel_rounding_at_five_to_one() {
        let height = 32.0;
        for (ratio, expected) in [(5.000_001_4, true), (5.0001, false)] {
            let pixels = glam::Vec2::new(height * ratio, height);
            let layout = Layout {
                tiles: vec![Some(super::super::Tile {
                    low: glam::Vec2::ZERO,
                    high: pixels * 2.0 / crate::tile_planner::model::framing::VIEWPORT,
                })],
                ..Layout::default()
            };
            assert_eq!(geometry_is_legal(&layout), expected);
        }
    }

    #[test]
    fn a_retry_needs_matching_geometry_and_room_for_the_ranked_route() {
        let mut rows = vec![vec![11.0, 10.0]; 90];
        rows[1..].fill(vec![10.0, 11.0]);
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); 2],
            archives: &[None; 2],
        };
        let space = Space::new(4.0, 1.0);
        let clock = clock::Clock::new(timeline, Services::default());
        for (same_target, fits, expected) in [
            (true, true, true),
            (false, true, false),
            (true, false, false),
        ] {
            let mut plan = Program::compile(timeline, space);
            let event = plan.events.pop().unwrap();
            let current = event.sequence.before.clone();
            let target = if same_target {
                &event.sequence.after
            } else {
                &current
            }
            .clone();
            let attempt = admission::Attempt {
                current: &current,
                target: &target,
                space,
                clock: &clock,
                events: &[],
                archives: timeline.archives,
                horizon: 0,
                ready: 80,
                arrived: 110,
                layout: 120,
                remaining: event.cache_bytes() - u128::from(!fits),
            };
            let reused = attempt.reuse(event, None);
            assert_eq!(
                reused.map(|event| (event.source, event.start)),
                expected.then_some((80, 120))
            );
        }
    }

    #[test]
    fn a_reorder_uses_idle_time_or_waits_for_two_busy_commits_then_pauses_the_third() {
        let mut rows = vec![vec![11.0, 10.0]; 1200];
        rows[1..].fill(vec![10.0, 11.0]);
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); 2],
            archives: &[None; 2],
        };
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = 2;
        for (busy, expected) in [(true, 64), (false, 61)] {
            let commits = if busy {
                [62, 63, 64]
            } else {
                [1000, 1001, 1002]
            }
            .map(|tick| Service {
                tick,
                repository: 0,
            });
            let plan = Program::compile_with_services(
                timeline,
                space,
                128 << 20,
                None,
                Services {
                    commits: &commits,
                    lifetime: 12,
                    flight: 12,
                },
            )
            .unwrap();
            let reordered = plan
                .events
                .iter()
                .find(|event| {
                    event
                        .sequence
                        .before
                        .columns
                        .iter()
                        .flat_map(super::super::columns::Column::members)
                        .ne(event
                            .sequence
                            .after
                            .columns
                            .iter()
                            .flat_map(super::super::columns::Column::members))
                })
                .expect("both histories regain rank");
            assert_eq!(reordered.source, expected);
            let pacing = plan.pacing();
            if busy {
                assert_eq!(plan.search_cost.searches, 1);
                assert!(pacing.service_tick(1, 63) < reordered.start);
                assert!(reordered.start >= pacing.service_tick(1, 63) + 12);
                assert!(
                    pacing.service_tick(2, 64)
                        >= reordered.start + reordered.sequence.ticks
                );
            } else {
                assert!(reordered.independent);
                assert_eq!(pacing.service_tick(0, 1000), 1000);
            }
        }
    }

    #[test]
    fn a_swap_hold_cannot_push_the_next_resize_past_a_commit() {
        // The swap would land at 121, hold until 301 and delay a resize until 317.
        for (lag, change, tick, swap) in [
            (100, 121, 262, false),
            (100, 285, 315, true),
            (1, 285, 320, true),
        ] {
            let mut rows = vec![vec![10.0, 11.0]; 500];
            rows[0] = vec![11.0, 10.0];
            rows[change..].fill(vec![9.0, 11.0]);
            let plan = inversion_with_services(lag, &rows, &[change, tick]);
            assert_eq!(plan.pacing.service_tick(0, change), change);
            assert_eq!(plan.pacing.service_tick(1, tick), tick);
            assert_eq!(plan.independent_move_at(61), swap);
        }
    }

    #[test]
    fn a_partial_reorder_must_leave_time_to_resize_the_remaining_tiles() {
        let mut rows = vec![vec![8.0, 14.0, 13.0]; 800];
        rows[0] = vec![10.0, 16.0, 13.0];
        let plan = inversion_with_services(100, &rows, &[335]);
        assert_eq!(plan.pacing.service_tick(0, 335), 335);
    }

    #[test]
    fn a_pending_return_swap_does_not_resize_during_the_hold() {
        let mut rows = vec![vec![4.0, 2.0]; 201];
        rows[1..100].fill(vec![1.0, 2.0]);
        let plan = inversion_with_services(u32::MAX, &rows, &[200]);
        let swap = &plan.events[0];
        assert!(swap.independent && swap.holds_order);
        for tick in swap.motion_end()..swap.end {
            assert!(!plan.shifting(tick), "unexpected resize at tick {tick}");
        }
    }

    #[test]
    fn a_share_change_can_use_the_hold_after_a_birth() {
        let mut rows = vec![vec![11.0, 10.0]; 350];
        rows[0][1] = 0.0;
        rows[61..].fill(vec![12.0, 10.0]);
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = 100;
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0), (1, 1)],
                archives: &[None; 2],
            },
            space,
        );
        let (birth, resize) = (&plan.events[0], &plan.events[1]);
        assert!(resize.start < birth.end);
        assert_eq!(resize.end, birth.end);
    }

    /// Eight repositories whose sizes reverse after the opening, with a two-tick lag.
    fn reversal() -> Program {
        let opening: Vec<f32> = (1..=8_u8).rev().map(f32::from).collect();
        let reversed: Vec<f32> = opening.iter().rev().copied().collect();
        let mut rows = vec![reversed; 12];
        rows[0] = opening;
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = 2;
        Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 8],
                archives: &[None; 8],
            },
            space,
        )
    }

    /// The reversal's inserts alternate direction. A reversed insert starts from the
    /// cells its passed rows hold, so none needs a resize first and each takes the
    /// table's one duration; a resize there moved the rows only for the crossing to
    /// move them straight back.
    #[test]
    fn reversed_inserts_take_one_insert_duration() {
        let plan = reversal();
        let ticks = Space::new(4.0, 1.0)
            .motion
            .speed
            .ticks(crate::tile_planner::timing::Move::CrossColumnInsert);
        let durations: Vec<_> = plan
            .events
            .iter()
            .flat_map(|event| &event.sequence.motions)
            .filter(|motion| {
                matches!(motion.motion, super::super::construct::Motion::Across(_))
            })
            .map(|motion| motion.end - motion.start)
            .collect();
        assert!(durations.len() >= 4, "{durations:?}");
        assert!(
            durations.iter().all(|&duration| duration == ticks),
            "{durations:?}"
        );
    }

    #[test]
    fn search_cost_is_the_same_on_one_thread_and_many() {
        let cost = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| reversal().search_cost)
        };
        let serial = cost(1);
        assert!(serial.expanded > 0);
        assert_eq!(serial, cost(8));
    }

    pub(crate) fn four_tile_reorder(
        lag: u32,
        recover: bool,
        targets: &[usize],
    ) -> Program {
        four_tile_budget(
            crate::tile_planner::MotionOptions {
                max_reorder_lag: lag,
                ..Default::default()
            },
            recover,
            targets,
        )
    }

    fn four_tile_budget(
        motion: crate::tile_planner::MotionOptions,
        recover: bool,
        targets: &[usize],
    ) -> Program {
        let mut rows = vec![vec![12.0, 11.0, 9.0, 10.0]; targets.len() + 1];
        rows[0].swap(2, 3);
        if recover {
            let opening = rows[0].clone();
            rows[5..].fill(opening);
        }
        let commits: Vec<_> = targets
            .iter()
            .enumerate()
            .map(|(index, &repository)| Service {
                tick: index + 1,
                repository,
            })
            .collect();
        let mut space = Space::new(4.0, 1.0);
        space.motion = motion;
        Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            space,
            128 << 20,
            None,
            Services {
                commits: &commits,
                lifetime: 12,
                flight: 12,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_zero_order_hold_releases_the_tiles_on_landing() {
        let motion = crate::tile_planner::MotionOptions {
            order_hold_ticks: 0,
            ..Default::default()
        };
        let plan = four_tile_budget(motion, false, &[3; 256]);
        let event = &plan.events[0];
        let landing = event.start + event.sequence.ticks;
        assert!(plan.moving_members(landing - 1).next().is_some());
        assert_eq!(event.end, landing);
        assert!(!plan.order_held(landing));
    }

    #[test]
    fn an_overdue_tile_can_pause_only_for_a_lasting_rank() {
        let run = |pause_ticks, stable_commits| {
            let motion = crate::tile_planner::MotionOptions {
                max_reorder_lag: u32::MAX,
                overdue_commits: 64,
                stable_commits,
                pause_ticks,
                ..Default::default()
            };
            let plan = four_tile_budget(motion, false, &[3; 256]);
            plan.pacing().service_tick(255, 256) - 256
        };
        let delay = run(120, 65);
        assert!((1..=120).contains(&delay), "delay {delay}");
        assert_eq!(run(delay, 65), delay);
        assert_eq!(run(0, 65), 0);
        assert_eq!(run(120, 256), 0);
    }

    #[test]
    fn a_forced_reorder_reserves_moving_tiles_while_their_rays_land() {
        for next_target in [0, 3] {
            let mut targets = [0; 14];
            targets[..3].fill(3);
            targets[7] = next_target;
            let plan = four_tile_reorder(2, false, &targets);
            let (start, end) = plan.motion_intervals().next().unwrap();
            assert_eq!(start, plan.pacing().service_tick(2, 3) + 12);
            for tick in 4..8 {
                assert_eq!(plan.pacing().service_tick(tick - 1, tick), tick);
            }
            if next_target == 3 {
                assert!(plan.pacing().service_tick(7, 8) >= end);
            } else {
                assert_eq!(plan.pacing().service_tick(13, 14), 14);
            }
        }
        let busy = four_tile_reorder(2, false, &[3; 128]);
        let (start, end) = busy.motion_intervals().next().unwrap();
        assert_eq!(start, 15);
        assert_eq!(busy.pacing().service_tick(3, 4), end);
    }

    #[test]
    fn recovered_rank_cancels_a_reorder_before_its_first_move() {
        let mut targets = [0; 14];
        targets[..3].fill(3);
        targets[7] = 3;
        let plan = four_tile_reorder(2, true, &targets);
        assert_eq!(plan.motion_intervals().next(), None);
        assert_eq!(plan.pacing().service_tick(7, 8), 8);
    }

    const TWO_INVERSIONS: [[f32; 4]; 2] =
        [[13.0, 12.0, 11.0, 10.0], [12.0, 13.0, 10.0, 11.0]];

    fn independent_layout_during_casts(
        [opening, next]: [[f32; 4]; 2],
        flight: usize,
        commits: &[Service],
    ) -> Layout {
        let mut rows = vec![next.to_vec(); 201];
        rows[0] = opening.to_vec();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            space,
            128 << 20,
            None,
            Services {
                commits,
                lifetime: 12,
                flight,
            },
        )
        .unwrap();
        for (index, service) in commits.iter().enumerate() {
            assert_eq!(
                plan.pacing().service_tick(index, service.tick),
                service.tick
            );
        }
        plan.sample(190)
    }

    #[test]
    fn the_largest_tile_takes_first_place_before_the_column_cut_is_fixed() {
        let counts = [[4.0, 3.0, 2.0, 1.0], [12.0, 13.0, 11.0, 10.0]];
        let commits = [Service {
            tick: 71,
            repository: 3,
        }];
        let held = independent_layout_during_casts(counts, 12, &commits);
        let columns = held.columns.iter().map(|column| column.members().collect());
        assert_eq!(
            columns.collect::<Vec<Vec<_>>>(),
            [vec![1], vec![0], vec![2, 3]]
        );
    }

    /// The pair away from the served tile sorts while its rays land, whether the casts
    /// form one visit or separate ones, since the move delays no commit.
    #[test]
    fn a_busy_inversion_leaves_an_independent_pair_free_to_sort() {
        let commits: Vec<_> = (1..200)
            .step_by(10)
            .map(|tick| Service {
                tick,
                repository: 0,
            })
            .collect();
        for flight in [1, 12] {
            assert_eq!(
                independent_layout_during_casts(TWO_INVERSIONS, flight, &commits)
                    .order()
                    .collect::<Vec<_>>(),
                [0, 1, 3, 2]
            );
        }
    }

    /// Repository 0 commits too often to give up its place when its count falls, so
    /// only the pair below it in its column can swap when their counts part.
    fn swap_below_a_busy_tile(pair: [f32; 2]) -> Program {
        let mut rows = vec![vec![190.0, 1000.0, pair[0], pair[1]]; 641];
        rows[0] = vec![250.0, 1000.0, 200.0, 200.0];
        rows[1..101].fill(vec![190.0, 1000.0, 200.0, 200.0]);
        let commits: Vec<_> = (1..=601).step_by(40).collect();
        let plan = inversion_with_services(u32::MAX, &rows, &commits);
        let after = &plan.events[1].sequence.after;
        assert_eq!(after.order().collect::<Vec<_>>(), [1, 0, 3, 2]);
        plan
    }

    fn area_ratio(layout: &Layout) -> f32 {
        layout.tiles[3].unwrap().area() / layout.tiles[2].unwrap().area()
    }

    #[test]
    fn a_swap_beside_a_busy_tile_lands_in_its_resized_cells() {
        // The busy tile resizes too in the second case, where the pair's total grows.
        for pair in [[120.0, 280.0], [120.0, 600.0]] {
            let plan = swap_below_a_busy_tile(pair);
            assert!(area_ratio(&plan.sample(plan.events[1].motion_end())) > 2.0);
        }
    }

    /// Each row of counts lasts until its tick, exclusive.
    fn rows_until<const N: usize>(rows: &[(usize, [f32; N])]) -> Vec<Vec<f32>> {
        let mut live_items = Vec::new();
        for (end, row) in rows {
            live_items.resize(*end, row.to_vec());
        }
        live_items
    }

    /// When `archived` starts to close if it leaves at `tick` while tile 0 commits
    /// every 40 ticks.
    fn closure_start<const N: usize>(
        rows: &[(usize, [f32; N])],
        archived: usize,
        tick: usize,
    ) -> usize {
        let live_items = rows_until(rows);
        let mut exits = [None; N];
        exits[archived] = Some(exit_at(tick));
        let commits: Vec<_> = (1..live_items.len())
            .step_by(40)
            .map(|tick| Service {
                tick,
                repository: 0,
            })
            .collect();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &live_items,
                births: &[(0, 0); N],
                archives: &exits,
            },
            space,
            128 << 20,
            None,
            Services {
                commits: &commits,
                lifetime: 12,
                flight: 12,
            },
        )
        .unwrap();
        plan.events
            .iter()
            .find(|event| event.sequence.after.tiles[archived].is_none())
            .unwrap()
            .start
    }

    #[test]
    fn a_resize_after_the_hold_does_not_delay_an_archive() {
        let rows = [
            (1, [250.0, 1000.0, 200.0, 200.0]),
            (101, [190.0, 1000.0, 200.0, 200.0]),
            (641, [190.0, 1000.0, 120.0, 600.0]),
        ];
        assert_eq!(closure_start(&rows, 2, 400), 400);
    }

    #[test]
    fn a_resize_after_a_swap_that_completes_the_order_does_not_delay_an_archive() {
        let rows = [(101, [1000.0, 200.0, 200.0]), (741, [1000.0, 140.0, 560.0])];
        assert_eq!(closure_start(&rows, 1, 500), 500);
    }

    #[test]
    fn a_resize_with_every_reorder_held_does_not_delay_an_archive() {
        let rows = [(341, [1000.0, 200.0, 200.0]), (741, [1000.0, 140.0, 560.0])];
        let start = admission::lifecycle_only(|| closure_start(&rows, 1, 500));
        assert_eq!(start, 500);
    }

    /// At tick 61 the first pair must wait for a ray until tick 63. The second pair could
    /// swap at once, but its hold would delay the larger tiles.
    #[test]
    fn a_lesser_swap_waits_for_the_largest_tiles() {
        let commits =
            [(51, 0), (131, 2)].map(|(tick, repository)| Service { tick, repository });
        assert_eq!(
            independent_layout_during_casts(TWO_INVERSIONS, 12, &commits)
                .order()
                .collect::<Vec<_>>(),
            [1, 0, 2, 3]
        );
    }

    #[test]
    fn a_tail_birth_does_not_make_a_commit_wait_for_a_transfer() {
        let mut rows = vec![vec![3.0, 2.0, 1.0]; 101];
        rows[0][2] = 0.0;
        let commits =
            [(2, 0), (91, 2)].map(|(tick, repository)| Service { tick, repository });
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0), (0, 0), (1, 1)],
                archives: &[None; 3],
            },
            space,
            128 << 20,
            None,
            Services {
                commits: &commits,
                lifetime: 12,
                flight: 12,
            },
        )
        .unwrap();
        assert!(plan.events[0].sequence.resizes_in_place());
        for (index, commit) in commits.iter().enumerate() {
            assert_eq!(plan.pacing.service_tick(index, commit.tick), commit.tick);
        }
    }

    fn steady_births<const TILES: usize>(
        spacing: usize,
    ) -> (Vec<Vec<f32>>, [(usize, usize); TILES]) {
        let mut counts = [80.0; TILES];
        counts[0] = 120.0;
        counts[1] = 40.0;
        let mut rows = Vec::new();
        let mut live = vec![0.0; TILES];
        let births = std::array::from_fn(|id| {
            let tick = rows.len();
            live[id] = counts[id];
            rows.extend(std::iter::repeat_n(live.clone(), spacing));
            (tick, tick)
        });
        (rows, births)
    }

    #[test]
    fn steady_births_at_unlimited_lag_spread_tiles_across_columns() {
        const TILES: usize = 64;
        let (rows, births) = steady_births::<TILES>(60);
        let counts = rows.last().unwrap();
        let timeline = Timeline {
            live_items: &rows,
            births: &births,
            archives: &[None; TILES],
        };
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let plan = admission::lifecycle_only(|| Program::compile(timeline, space));

        let mut spreads = Vec::new();
        for event in &plan.events {
            let held = &event.sequence.after;
            let tiles = held.order().count();
            let depth = held.column_depth();
            if tiles == 7 {
                // A 3/4 split fits the shares a full-height seventh tile would miss.
                assert!(depth <= 4);
                assert_eq!(endpoint::width_inversions(held), 0);
                let area = |id: usize| held.tiles[id].unwrap().area();
                let mean = held.order().map(area).sum::<f32>()
                    / held.order().map(|id| counts[id]).sum::<f32>();
                for id in held.order() {
                    let error = (area(id) / counts[id] / mean - 1.0).abs();
                    assert!(f64::from(error) <= endpoint::SHARE_TOLERANCE);
                }
            } else if depth * 2 > tiles {
                let goal = endpoint::select(
                    space,
                    counts,
                    &active(timeline, event.source),
                    &event.sequence.before,
                );
                assert!(
                    goal.column_depth() * 2 > tiles,
                    "{depth} of {tiles} tiles in one column"
                );
            }

            let mut smallest = f32::INFINITY;
            let mut largest = 0.0_f32;
            for id in held.order() {
                let per_item = held.tiles[id].unwrap().area() / counts[id];
                smallest = smallest.min(per_item);
                largest = largest.max(per_item);
            }
            spreads.push(largest / smallest);
        }
        assert_eq!(spreads.len(), TILES - 1);
        spreads.sort_unstable_by(f32::total_cmp);
        let median = spreads[spreads.len() / 2];
        // Births join a column rather than open one for a single small tile, so near-equal
        // tiles spread to about 2, beyond the 1.5 that shares within 20% would give.
        assert!(median <= 2.05, "median area per item spread {median}");
    }

    #[test]
    fn reorders_between_steady_births_add_no_commit_wait_at_unlimited_lag() {
        const TILES: usize = 24;
        let (rows, births) = steady_births::<TILES>(300);
        let commits: Vec<_> = births
            .iter()
            .enumerate()
            .flat_map(|(id, &(tick, _))| [(tick + 60, id), (tick + 240, 0)])
            .map(|(tick, repository)| Service { tick, repository })
            .collect();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let compile = || {
            Program::compile_with_services(
                Timeline {
                    live_items: &rows,
                    births: &births,
                    archives: &[None; TILES],
                },
                space,
                128 << 20,
                None,
                Services {
                    commits: &commits,
                    lifetime: 12,
                    flight: 12,
                },
            )
            .unwrap()
        };
        let full = compile();
        let lifecycle = admission::lifecycle_only(compile);
        assert!(full.events.iter().any(|event| event.independent));
        for (index, commit) in commits.iter().enumerate() {
            assert_eq!(
                full.pacing().service_tick(index, commit.tick),
                lifecycle.pacing().service_tick(index, commit.tick),
                "commit {index}"
            );
        }
    }

    /// With eighty tiles, as in real histories, a discretionary move tried while rays
    /// land must not search for an improved route: each try would spend the event's
    /// whole planning time, and the tries repeat on every retry tick.
    #[test]
    fn discretionary_tries_among_eighty_tiles_search_only_for_ranked_events() {
        let sorted: Vec<f32> =
            (0..80u8).map(|tile| f32::from(200 - 2 * tile)).collect();
        let mut inverted = sorted.clone();
        inverted.swap(78, 79);
        let mut rows = vec![inverted; 201];
        rows[0] = sorted;
        let commits: Vec<_> = (1..200)
            .step_by(10)
            .map(|tick| Service {
                tick,
                repository: 0,
            })
            .collect();
        let mut space = Space::new(16.0, 9.0);
        space.motion.max_reorder_lag = u32::MAX;
        super::super::search::ROUTE_SEARCHES.set(0);
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 80],
                archives: &[None; 80],
            },
            space,
            1 << 30,
            Some(Duration::from_millis(50)),
            Services {
                commits: &commits,
                lifetime: 12,
                flight: 12,
            },
        )
        .unwrap();
        assert_eq!(
            super::super::search::ROUTE_SEARCHES.get(),
            plan.search_cost.searches
        );
    }

    pub(crate) fn inversion_with_services(
        lag: u32,
        rows: &[Vec<f32>],
        ticks: &[usize],
    ) -> Program {
        let commits: Vec<_> = ticks
            .iter()
            .map(|&tick| Service {
                tick,
                repository: 0,
            })
            .collect();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = lag;
        Program::compile_with_services(
            Timeline {
                live_items: rows,
                births: &vec![(0, 0); rows[0].len()],
                archives: &vec![None; rows[0].len()],
            },
            space,
            128 << 20,
            None,
            Services {
                commits: &commits,
                lifetime: 12,
                flight: 12,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_width_constrained_route_lands_straight_in_its_goal() {
        use super::super::topology::Slots;

        let counts = [1.0, 2.0, 2.0];
        let mut rows = vec![counts.to_vec(); 2201];
        rows[0] = vec![3.0, 2.0, 1.0];
        rows[901..1801].fill(vec![2.0, 3.0, 3.0]);
        let ticks = [700, 1400, 2100];
        for lag in [1, u32::MAX] {
            let plan = inversion_with_services(lag, &rows, &ticks);
            let goal = endpoint::select(plan.space, &counts, &[true; 3], &plan.opening);
            assert_eq!(Slots::from_layout(&goal).rank_distances(&counts), [0, 1, 1]);
            assert!(
                plan.events
                    .iter()
                    .all(|event| event.sequence.after.columns == goal.columns)
            );
            for (index, tick) in ticks.into_iter().enumerate() {
                assert_eq!(plan.pacing().service_tick(index, tick), tick);
            }
        }
    }

    #[test]
    fn a_finite_lag_seam_swap_keeps_serving_the_snake_turn() {
        let mut rows = vec![vec![11.0, 12.0, 10.0, 13.0]; 801];
        rows[0] = vec![12.0, 13.0, 11.0, 10.0];
        let ticks = [70, 90, 700];
        let plan = inversion_with_services(2, &rows, &ticks);
        let swap = &plan.events[0].sequence;
        assert_eq!(swap.before.order().collect::<Vec<_>>(), [1, 0, 2, 3]);
        assert_eq!(swap.after.order().collect::<Vec<_>>(), [3, 0, 2, 1]);
        for &tick in &ticks[..2] {
            assert!(plan.independent_move_at(tick));
        }
        for (index, tick) in ticks.into_iter().enumerate() {
            assert_eq!(plan.pacing().service_tick(index, tick), tick);
        }
    }

    #[test]
    fn a_coalesced_count_change_keeps_the_first_inversion() {
        let mut rows = vec![vec![11.0, 10.0]; 13];
        rows[1..].fill(vec![10.0, 11.0]);
        rows[3..].fill(vec![10.0, 12.0]);
        let plan = inversion_with_services(2, &rows, &(1..=12).collect::<Vec<_>>());
        assert_eq!(plan.pacing().service_tick(2, 3), 3);
        let reorder = plan
            .events
            .iter()
            .find(|event| event.sequence.before.columns != event.sequence.after.columns)
            .unwrap();
        assert_eq!(reorder.source, 4);
        assert!(
            plan.pacing().service_tick(3, 4) >= reorder.start + reorder.sequence.ticks
        );
    }

    #[test]
    fn the_last_service_and_its_rays_finish_before_an_unexpired_reorder() {
        let mut rows = vec![vec![11.0, 10.0]; 41];
        rows[1..].fill(vec![10.0, 11.0]);
        let plan = inversion_with_services(2, &rows, &[40]);
        assert_eq!(plan.pacing().service_tick(0, 40), 40);
        let reorder = plan.events.last().unwrap();
        assert_ne!(
            reorder.sequence.before.columns,
            reorder.sequence.after.columns
        );
        assert!(reorder.start >= 52);
    }

    #[test]
    fn a_ranked_search_miss_only_retries_at_the_deadline_or_next_change() {
        let mut rows = vec![vec![11.0, 10.0]; 120];
        rows[1..].fill(vec![10.0, 11.0]);
        let commits: Vec<_> = (62..=80)
            .map(|tick| Service {
                tick,
                repository: 0,
            })
            .collect();
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); 2],
            archives: &[None; 2],
        };
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = 5;
        let clock = clock::Clock::new(
            timeline,
            Services {
                commits: &commits,
                lifetime: 12,
                flight: 12,
            },
        );
        let plan = Program::compile(timeline, space);
        let attempt = admission::Attempt {
            current: &plan.opening,
            target: &plan.events.last().unwrap().sequence.after,
            space,
            clock: &clock,
            events: &[],
            archives: timeline.archives,
            horizon: 0,
            ready: 61,
            arrived: 61,
            layout: 61,
            remaining: 128 << 20,
        };
        for (next, expected) in [(Some(65), Some(65)), (None, Some(67))] {
            let mut debt = admission::Debt::new(2);
            assert_eq!(
                attempt.choose(&mut None, &mut debt, &rows[1], next, Some(0), next),
                expected
            );
        }
    }

    #[test]
    fn a_late_birth_does_not_settle_an_out_of_aspect_reorder_stage() {
        use super::super::{sequence::Group, topology::Slots};

        let space = Space::new(4.0, 1.0);
        let counts = [10.0, 20.0, 1.0];
        let empty = Layout {
            tiles: vec![None; 3],
            gutters: vec![None; 3],
            ..Layout::default()
        };
        let before = endpoint::select(space, &counts, &[true, true, false], &empty);
        let mut builder = Builder::new(before.clone(), space);
        let mut stage = before.clone();
        let split = builder.field.low.x + 100.0;
        builder.column(&mut stage, &[1], 0, builder.field.low.x, split, None);
        builder.column(&mut stage, &[0], 1, split, builder.field.high.x, None);
        assert!(!geometry_is_legal(&stage));
        builder.resize(stage.clone());
        let first = Group::new(builder.moves.len(), &before, &stage);
        let after =
            endpoint::select(space, &[20.0, 10.0, 1.0], &[true, true, false], &before);
        assert_ne!(Slots::from_layout(&after), Slots::from_layout(&stage));
        let reorder = super::super::successors::construct(
            &stage,
            &after,
            space,
            super::super::topology::Action::SettledSwap(0, 1),
        )
        .unwrap();
        builder.moves.extend(reorder.moves);
        let mut end = Builder::new(reorder.current, space);
        end.resize(after.clone());
        builder.moves.extend(end.moves);
        let groups = vec![first, Group::new(builder.moves.len(), &stage, &after)];
        let sequence = Sequence::grouped(
            before.clone(),
            after,
            builder
                .moves
                .into_iter()
                .filter_map(super::super::sequence::Compact::new)
                .collect(),
            groups,
        );
        let mut events = [Event::scheduled(
            1,
            1,
            1,
            sequence,
            None,
            space.motion.order_hold_ticks,
        )];
        let (current, _, target, _) =
            current_target(&before, &mut events, 2, &mut 100_000_000, |current| {
                (endpoint::select(space, &counts, &[true; 3], current), None)
            });
        assert!(geometry_is_legal(&current));
        assert!(current.tiles[2].is_none());
        assert!(target.tiles[2].is_some());
    }

    #[test]
    fn ranking_eight_tiles_preserves_cover_during_alignment() {
        let rows = [
            vec![17.0, 34.0, 30.0, 77.0, 96.0, 29.0, 82.0, 20.0],
            vec![39.0, 42.0, 82.0, 2.0, 71.0, 47.0, 10.0, 3.0],
        ];
        let space = super::Space::new(4.0, 1.0);
        let plan = super::Program::compile(
            super::Timeline {
                live_items: &rows,
                births: &[(0, 0); 8],
                archives: &[None; 8],
            },
            space,
        );
        for event in &plan.events {
            event.sequence.audit(space);
        }
    }
    #[test]
    fn archive_fade_lookup_is_charged_to_the_planning_budget() {
        let mut counts = vec![vec![1.0, 1.0]; 11];
        counts[10][1] = 0.0;
        let timeline = crate::tile_planner::Timeline {
            live_items: &counts,
            births: &[(0, 0), (0, 0)],
            archives: &[
                None,
                Some(crate::tile_planner::RepositoryExit { start: 10, end: 10 }),
            ],
        };
        let space = crate::tile_planner::Space::new(4.0, 1.0);
        let full = super::Program::compile(timeline, space);
        assert!(full.archive_fades[1].is_some());
        let limit = full.retained_bytes();
        super::Program::compile_with_memory_limit(timeline, space, limit)
            .expect("the program fits the bytes it reports");
        super::Program::compile_with_memory_limit(timeline, space, limit - 1)
            .expect_err("the fade lookup counts towards the limit");
    }

    #[test]
    fn retained_motion_memory_reports_the_event_that_exceeds_the_limit() {
        let mut counts = vec![vec![1.0, 0.0]; 11];
        counts[10][1] = 1.0;
        let timeline = crate::tile_planner::Timeline {
            live_items: &counts,
            births: &[(0, 0), (10, 10)],
            archives: &[None; 2],
        };
        let space = crate::tile_planner::Space::new(4.0, 1.0);
        let full = super::Program::compile(timeline, space);
        let limit =
            std::mem::size_of::<super::Program>() as u128 + full.opening.heap_bytes();
        let error = super::Program::compile_with_memory_limit(timeline, space, limit)
            .expect_err("the opening fits, but the birth must exceed the tiny budget");
        assert!(matches!(error, crate::tile_planner::Error::MemoryLimit {
            source_tick: 10, retained, limit: reported,
        } if retained > limit && reported == limit));
    }

    fn check_service_history(
        space: Space,
        timeline: Timeline<'_>,
        commits: &[Service],
    ) -> Program {
        check_added_wait(space, timeline, commits, 0)
    }

    /// Checks that no commit starts over `added` ticks later than it would if tiles
    /// never made a discretionary move.
    fn check_added_wait(
        space: Space,
        timeline: Timeline<'_>,
        commits: &[Service],
        added: usize,
    ) -> Program {
        check_starts(space, timeline, commits, |_, start| start + added)
    }

    /// Checks each commit's start against `latest`, given the plan's limit for the commit
    /// and its start in a plan without discretionary moves.
    fn check_starts(
        space: Space,
        timeline: Timeline<'_>,
        commits: &[Service],
        latest: impl Fn(Option<usize>, usize) -> usize,
    ) -> Program {
        let compile = || {
            Program::compile_with_services(
                timeline,
                space,
                512 << 20,
                None,
                Services {
                    commits,
                    lifetime: 158,
                    flight: 55,
                },
            )
            .unwrap()
        };
        let full = compile();
        let lifecycle = admission::lifecycle_only(compile);
        for event in &full.events {
            event.sequence.audit(space);
        }
        for (index, commit) in commits.iter().enumerate() {
            let actual = full.pacing.service_tick(index, commit.tick);
            let expected = latest(
                full.limits.get(index).copied(),
                lifecycle.pacing.service_tick(index, commit.tick),
            );
            assert!(
                actual <= expected,
                "lag {} commit {index} at {} started at {actual} vs {expected}",
                space.motion.max_reorder_lag,
                commit.tick
            );
        }
        full
    }

    fn check_third_tile_birth<const N: usize>(
        rows: &[Vec<f32>],
        birth: usize,
        commits: [(usize, usize); N],
    ) -> Program {
        let timeline = Timeline {
            live_items: rows,
            births: &[(0, 0), (0, 0), (birth, birth)],
            archives: &[None; 3],
        };
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let commits = commits.map(|(tick, repository)| Service { tick, repository });
        check_service_history(space, timeline, &commits)
    }

    #[test]
    fn retrying_a_late_birth_releases_moves_before_the_next_commit() {
        let birth = 175;
        let next = 225;
        let mut rows = vec![vec![4.0, 2.0, 0.0]; 70];
        rows[0][0] = 3.0;
        rows.resize(110, vec![4.0, 5.0, 0.0]);
        rows.resize(birth, vec![4.0, 6.0, 0.0]);
        rows.resize(next + 1, vec![4.0, 6.0, 2.0]);
        let commits = [(70, 1), (birth, 2), (next, 2)];
        let plan = check_third_tile_birth(&rows, birth, commits);
        assert_eq!(plan.held, [RangeInclusive::new(0, birth)]);
    }

    #[test]
    fn a_late_final_birth_falls_back_to_holding_discretionary_moves() {
        let last = 100;
        let mut rows = vec![vec![6.0, 5.0, 0.0]; last];
        rows[0][0] = 7.0;
        rows.push(vec![6.0, 5.0, 7.0]);
        let plan = check_third_tile_birth(&rows, last, [(last, 2)]);
        assert_eq!(plan.held, [RangeInclusive::new(0, last)]);
    }

    fn exit_at(archive: usize) -> crate::tile_planner::RepositoryExit {
        let start = u64::try_from(archive).unwrap();
        crate::tile_planner::RepositoryExit {
            start,
            end: start + 240,
        }
    }

    #[test]
    fn a_swap_leaves_time_for_the_archive_before_the_next_birth() {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        for hold in [space.motion.order_hold_ticks, 3600] {
            space.motion.order_hold_ticks = hold;
            // Landing at 121 leaves exactly 150 stationary ticks before closure at 271.
            for (archive, gap, fits) in
                [(270, 20, false), (271, 20, true), (271, 0, true)]
            {
                let birth = archive + gap;
                let mut rows = vec![vec![10.0, 11.0, 0.0]; 500];
                rows[0] = vec![11.0, 10.0, 0.0];
                rows[archive..birth].fill(vec![0.0, 11.0, 0.0]);
                rows[birth..].fill(vec![0.0, 11.0, 2.0]);
                let timeline = Timeline {
                    live_items: &rows,
                    births: &[(0, 0), (0, 0), (birth, birth)],
                    archives: &[Some(exit_at(archive)), None, None],
                };
                let commits = [Service {
                    tick: birth,
                    repository: 2,
                }];
                let plan = check_service_history(space, timeline, &commits);
                assert_eq!(plan.independent_move_at(61), fits);
                assert_eq!(plan.archive_fades[0].unwrap().1, archive);
            }
        }
    }

    fn plan_third_archive<const N: usize>(
        opening: [f32; N],
        mut next: [f32; N],
        archive: usize,
        commit: Service,
        added_wait: usize,
    ) -> Program {
        let mut rows = vec![next.to_vec(); archive];
        rows[0] = opening.to_vec();
        next[2] = 0.0;
        rows.resize(archive + 400, next.to_vec());
        let mut archives = [None; N];
        archives[2] = Some(exit_at(archive));
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); N],
            archives: &archives,
        };
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        check_added_wait(space, timeline, &[commit], added_wait)
    }

    fn archive_third_tile<const N: usize>(
        opening: [f32; N],
        next: [f32; N],
        archive: usize,
        commit: Service,
    ) -> Program {
        let plan = plan_third_archive(opening, next, archive, commit, 0);
        assert!(plan.held.is_empty(), "refuse the swap at admission");
        plan
    }

    #[test]
    fn a_distant_cause_needs_a_wider_hold() {
        // The swap near tick 61 is over 600 ticks before the closure it delays.
        let plan = plan_third_archive(
            [20.0, 19.0, 18.0, 17.0, 16.0],
            [19.0, 20.0, 18.0, 17.0, 16.0],
            900,
            Service {
                tick: 900,
                repository: 0,
            },
            0,
        );
        assert_eq!(plan.held, [RangeInclusive::new(0, 900)]);
    }

    /// Growth puts busy tile 4 beside tile 2, which archives long after that reorder.
    #[test]
    fn a_wait_beside_an_archive_keeps_a_distant_reorder() {
        let archive = 3000;
        let plan = plan_third_archive(
            [19.0, 18.0, 20.0, 17.0, 4.0],
            [19.0, 18.0, 20.0, 17.0, 19.5],
            archive,
            Service {
                tick: archive,
                repository: 4,
            },
            20,
        );
        assert_eq!(plan.held, []);
        assert_eq!(plan.pacing.service_tick(0, archive), archive + 20);
        assert!(plan.independent_move_at(61));
    }

    /// Tiles 0 and 1 trade places from tick 60. Tile 3 is born at tick 300 beside tile
    /// 2, which archives at 320 while tile 3 commits.
    fn check_birth_beside_an_archive<const N: usize>(
        births: [usize; N],
        rows: &[(usize, [f32; N])],
        late_commits: &[usize],
    ) -> Program {
        let live_items = rows_until(rows);
        let mut archives = [None; N];
        archives[2] = Some(exit_at(320));
        let commits: Vec<_> = [320, 340, 360]
            .map(|tick| (tick, 3))
            .into_iter()
            .chain(late_commits.iter().map(|&tick| (tick, 4)))
            .map(|(tick, repository)| Service { tick, repository })
            .collect();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let timeline = Timeline {
            live_items: &live_items,
            births: &births.map(|tick| (tick, tick)),
            archives: &archives,
        };
        check_service_history(space, timeline, &commits)
    }

    #[test]
    fn a_birth_beside_an_archive_holds_the_swap_before_it() {
        let plan = check_birth_beside_an_archive(
            [0, 0, 0, 300],
            &[
                (60, [3.0, 2.0, 1.0, 0.0]),
                (300, [2.0, 3.0, 1.0, 0.0]),
                (320, [2.0, 3.0, 1.0, 2.0]),
                (720, [2.0, 3.0, 0.0, 2.0]),
            ],
            &[],
        );
        assert_eq!(plan.held, [RangeInclusive::new(0, 320)]);
        let last = &plan.events.last().unwrap().sequence.after;
        assert_eq!(last.order().next(), Some(1), "the swap follows the hold");
    }

    #[test]
    fn successive_transfers_share_space_across_two_seams_while_commits_run() {
        let counts = [16., 13., 13., 2., 13., 8., 3., 2., 2., 2.];
        let mut rows = vec![counts.to_vec(); 641];
        rows[0] = vec![10.; 10];
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); 10],
            archives: &[None; 10],
        };
        let commits: Vec<_> = (1..rows.len())
            .step_by(40)
            .map(|tick| Service {
                tick,
                repository: 5,
            })
            .collect();
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let plan = check_service_history(space, timeline, &commits);
        let first = &plan.events[0];
        let second = &plan.events[1];
        assert_eq!(
            first.end,
            first.motion_end() + space.motion.order_hold_ticks
        );
        assert!(second.start >= first.end);
        assert!(second.motion_end() < commits.last().unwrap().tick);
        for (event, depths) in [(first, [4, 3, 3]), (second, [3, 4, 3])] {
            let landed = &event.sequence.after;
            let columns: Vec<_> =
                landed.columns.iter().map(|c| c.members().count()).collect();
            assert_eq!(columns, depths);
            assert!(landed.order().eq(0..10));
        }
        super::super::motion_checks::width_then_area_order(
            &plan.sample(plan.last_tick()),
        )
        .unwrap();
    }

    #[test]
    fn a_reorder_between_two_distant_conflicts_survives() {
        let plan = check_birth_beside_an_archive(
            [0, 0, 0, 300, 2300],
            &[
                (60, [3.0, 2.0, 1.0, 0.0, 0.0]),
                (300, [2.0, 3.0, 1.0, 0.0, 0.0]),
                (320, [2.0, 3.0, 1.0, 2.0, 0.0]),
                (1000, [2.0, 3.0, 0.0, 2.0, 0.0]),
                (2060, [4.0, 3.0, 0.0, 2.0, 0.0]),
                (2300, [4.0, 9.0, 0.0, 2.0, 0.0]),
                (2700, [4.0, 9.0, 0.0, 2.0, 1.0]),
            ],
            &[2300, 2320, 2340],
        );
        assert_eq!(plan.held, [0..=320, 1700..=2300]);
        assert!(plan.events.iter().any(|event| {
            let (before, after) = (&event.sequence.before, &event.sequence.after);
            (320..1100).contains(&event.source)
                && before.same_membership(after)
                && before.order().eq([0, 3, 1])
                && after.order().eq([1, 0, 3])
        }));
    }

    #[test]
    fn changing_columns_without_changing_rank_still_leaves_time_to_fade() {
        let plan = archive_third_tile(
            [97.0, 95.0, 14.0],
            [63.0, 57.0, 49.0],
            230,
            Service {
                tick: 230,
                repository: 0,
            },
        );
        assert_eq!(plan.archive_fades[2], Some((80, 230)));
    }

    #[test]
    fn other_tiles_can_swap_while_a_stationary_tile_fades() {
        let plan = archive_third_tile(
            [3.0, 2.0, 1.0],
            [2.0, 3.0, 1.0],
            230,
            Service {
                tick: 290,
                repository: 1,
            },
        );
        assert!(plan.independent_move_at(80));
        assert_eq!(plan.archive_fades[2], Some((80, 230)));
        let frozen = plan.sample(80).tiles[2].unwrap();
        for tick in 81..230 {
            assert_eq!(plan.sample(tick).tiles[2], Some(frozen));
        }
    }

    #[test]
    fn a_seam_swap_cannot_make_a_busy_tile_close_the_gap() {
        archive_third_tile(
            [3.0, 2.0, 1.0],
            [2.0, 3.0, 1.0],
            230,
            Service {
                tick: 230,
                repository: 0,
            },
        );
    }

    #[test]
    fn a_swap_before_the_fade_cannot_change_the_busy_neighbour_in_a_column() {
        archive_third_tile(
            [20.0, 19.0, 18.0, 17.0, 16.0],
            [19.0, 20.0, 18.0, 17.0, 16.0],
            450,
            Service {
                tick: 450,
                repository: 0,
            },
        );
    }

    #[test]
    fn replanning_a_pending_closure_does_not_restart_the_fade() {
        let mut rows = vec![vec![20.0, 19.0, 18.0]; 150];
        rows.resize(230, vec![20.0, 19.0, 28.0]);
        rows.resize(250, vec![20.0, 0.0, 28.0]);
        rows.resize(260, vec![0.0, 0.0, 28.0]);
        rows.resize(700, vec![0.0, 0.0, 31.0]);
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); 3],
            archives: &[Some(exit_at(250)), Some(exit_at(230)), None],
        };
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let commits = [150, 620].map(|tick| Service {
            tick,
            repository: 2,
        });
        let plan = check_service_history(space, timeline, &commits);
        let first = plan
            .events
            .iter()
            .find(|event| event.sequence.closes_in_place())
            .unwrap();
        assert_eq!(plan.archive_fades[0].unwrap().0, first.motion_end());
    }

    type CountChanges = (Vec<u8>, Vec<(usize, usize, i16)>);

    fn count_changes() -> impl Strategy<Value = CountChanges> {
        (3_usize..=8).prop_flat_map(|repositories| {
            (
                prop::collection::vec(1_u8..100, repositories),
                prop::collection::vec(
                    (1_usize..80, 0..repositories, -30_i16..50),
                    1..40,
                ),
            )
        })
    }

    /// Count rows and commits for 3 to 8 repositories whose counts change only at
    /// commits, which arrive 1 to 79 ticks apart.
    fn count_history() -> impl Strategy<Value = (Vec<Vec<f32>>, Vec<Service>)> {
        count_changes().prop_map(|(initial, changes)| {
            let mut counts: Vec<f32> = initial.into_iter().map(f32::from).collect();
            let mut rows = vec![counts.clone()];
            let mut commits = Vec::new();
            for (gap, repository, delta) in changes {
                rows.extend(std::iter::repeat_n(counts.clone(), gap - 1));
                counts[repository] = (counts[repository] + f32::from(delta)).max(1.0);
                commits.push(Service {
                    tick: rows.len(),
                    repository,
                });
                rows.push(counts.clone());
            }
            rows.extend(std::iter::repeat_n(counts, 600));
            (rows, commits)
        })
    }

    fn mixed_history() -> impl Strategy<Value = (CountChanges, Vec<(usize, usize)>)> {
        count_changes().prop_flat_map(|changes| {
            let temporary = changes.0.len() - 2;
            (
                Just(changes),
                prop::collection::vec((1_usize..1200, 160_usize..1500), temporary),
            )
        })
    }

    fn check_mixed_history((initial, changes): CountChanges, lives: &[(usize, usize)]) {
        let mut births = vec![(0, 0); initial.len()];
        let mut archives = vec![None; initial.len()];
        let mut marks = Vec::new();
        let mut end = 0;
        for (id, &(birth, life)) in (2..).zip(lives) {
            births[id] = (birth, birth);
            archives[id] = Some(exit_at(birth + life));
            marks.push((birth, id, 0));
            end = end.max(birth + life);
        }
        let mut tick = 0;
        for (gap, id, delta) in changes {
            tick += gap;
            if tick >= births[id].0
                && archives[id].is_none_or(|exit| {
                    u64::try_from(tick + archive_fade_ticks()).unwrap() <= exit.start
                })
            {
                marks.push((tick, id, delta));
            }
        }
        marks.sort_by_key(|&(tick, ..)| tick);
        let mut counts: Vec<_> = initial.into_iter().map(f32::from).collect();
        let mut rows = Vec::new();
        let mut commits = Vec::new();
        for (tick, repository, delta) in marks {
            rows.resize(tick, counts.clone());
            counts[repository] = (counts[repository] + f32::from(delta)).max(1.0);
            commits.push(Service { tick, repository });
        }
        // Three states exercise both orders even if the first counts already match.
        let quiet = rows.len().max(end) + 600;
        rows.resize(quiet, counts.clone());
        for (tick, size) in [(quiet, 1.0), (quiet + 600, 3.0), (quiet + 1200, 1.0)] {
            counts[..2].copy_from_slice(&[size, 2.0]);
            commits.push(Service {
                tick,
                repository: 0,
            });
            rows.resize(tick + 600, counts.clone());
        }
        commits.push(Service {
            tick: rows.len() - 1,
            repository: 1,
        });
        for (id, &(birth, life)) in (2..).zip(lives) {
            for row in &mut rows[..birth] {
                row[id] = 0.0;
            }
            for row in &mut rows[birth + life..] {
                row[id] = 0.0;
            }
        }
        let timeline = Timeline {
            live_items: &rows,
            births: &births,
            archives: &archives,
        };
        for lag in [u32::MAX, 100] {
            let mut space = Space::new(4.0, 1.0);
            space.motion.max_reorder_lag = lag;
            // The planner may accept a wait that the settled order itself causes.
            let full = check_starts(space, timeline, &commits, Option::unwrap_or);
            assert!(
                full.events
                    .iter()
                    .any(|event| event.independent && event.sequence.ticks > 0),
                "no discretionary move at lag {lag}"
            );
        }
    }

    /// The longest run of ticks over which `disordered` holds for the sampled layout.
    fn longest_run(plan: &Program, disordered: impl Fn(&Layout) -> bool) -> usize {
        let (mut run, mut longest) = (0, 0);
        for tick in 0..=plan.last_tick() {
            run = if disordered(&plan.sample(tick)) {
                run + 1
            } else {
                0
            };
            longest = longest.max(run);
        }
        longest
    }

    proptest! {
        #![proptest_config(crate::tile_planner::property_config(4))]

        #[test]
        fn count_changes_add_no_wait((rows, commits) in count_history()) {
            let repositories = rows[0].len();
            let timeline = Timeline {
                live_items: &rows,
                births: &vec![(0, 0); repositories],
                archives: &vec![None; repositories],
            };
            let mut space = Space::new(4.0, 1.0);
            space.motion.max_reorder_lag = u32::MAX;
            let full = check_service_history(space, timeline, &commits);
            let width = longest_run(&full, |layout| endpoint::width_inversions(layout) > 0);
            let area = longest_run(&full, |layout| {
                super::super::motion_checks::width_then_area_order(layout).is_err()
            });
            eprintln!("longest width inversion {width} ticks, width or area {area} ticks");
        }

        #[test]
        fn discretionary_moves_add_only_accepted_waits((changes, lives) in mixed_history()) {
            check_mixed_history(changes, &lives);
        }

        #[test]
        fn a_return_swap_leaves_room_for_the_fade(
            archive in 556_usize..=630,
            gap in 20_usize..=120,
            offset in 0_usize..20,
            size in 1_u8..100,
        ) {
            let birth = archive + gap;
            let mut rows = vec![vec![11.0, 10.0, 0.0]; archive];
            // A 150-tick fade allows closure at 556 after the resize ends at 406
            // or at 600 after the return swap ends at 450.
            rows[1..330].fill(vec![10.0, 11.0, 0.0]);
            rows.resize(birth, vec![0.0, 10.0, 0.0]);
            rows.resize(birth + 92, vec![0.0, 10.0, f32::from(size)]);
            let commits = [
                Service { tick: 150, repository: 1 },
                Service { tick: archive + offset, repository: 1 },
                Service { tick: birth, repository: 1 },
                Service { tick: birth + 91, repository: 2 },
            ];
            let timeline = Timeline {
                live_items: &rows,
                births: &[(0, 0), (0, 0), (birth, birth + 90)],
                archives: &[Some(exit_at(archive)), None, None],
            };
            for lag in [u32::MAX, 100] {
                let mut space = Space::new(4.0, 1.0);
                space.motion.max_reorder_lag = lag;
                let full = check_service_history(space, timeline, &commits);
                let moved = full.events.iter()
                    .any(|event| event.independent && event.start < archive);
                prop_assert!(moved, "no independent move before the archive at lag {}", lag);
                prop_assert_eq!(full.archive_fades[0].unwrap().1, archive, "lag {}", lag);
            }
        }
    }

    #[test]
    fn nearby_archive_and_birth_do_not_move_survivors_out_and_back() {
        let mut rows = vec![vec![8.0, 4.0, 2.0, 0.0]; 101];
        for row in &mut rows[10..] {
            row[2] = 0.0;
        }
        rows[100][3] = 2.0;
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0), (0, 0), (0, 0), (100, 100)],
                archives: &[
                    None,
                    None,
                    Some(crate::tile_planner::RepositoryExit { start: 9, end: 10 }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
        );
        assert!(
            plan.events
                .iter()
                .all(
                    |event| event.sequence.motions.iter().all(|motion| !matches!(
                        motion.motion,
                        super::super::construct::Motion::Exchange(_)
                    ))
                )
        );
        assert!(settled_layout_is_legal(
            &plan.events[0].sequence.after,
            Space::new(4.0, 1.0)
        ));
        assert!(settled_layout_is_legal(
            &plan.events.last().unwrap().sequence.after,
            Space::new(4.0, 1.0)
        ));
        for event in &plan.events {
            event.sequence.audit(Space::new(4.0, 1.0));
        }
        let bounded = Program::compile_with_look_ahead(
            Timeline {
                live_items: &rows,
                births: &[(0, 0), (0, 0), (0, 0), (100, 100)],
                archives: &[
                    None,
                    None,
                    Some(crate::tile_planner::RepositoryExit { start: 9, end: 10 }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
            89,
        );
        assert!(
            bounded
                .events
                .iter()
                .all(|event| event.pending_birth.is_none())
        );
        for tick in 0..plan.last_tick() {
            if plan.source_tick(tick) < 100 {
                assert!(plan.sample(tick).tiles[3].is_none());
            }
        }
    }

    #[test]
    fn settled_layout_accepts_a_smallest_tile_at_the_top_right() {
        let space = Space::new(4.0, 1.0);
        let layout =
            endpoint::select(space, &[8.0, 4.0, 2.0], &[true; 3], &Layout::default());
        assert_eq!(layout.columns.len(), 2);
        assert!(settled_layout_is_legal(&layout, space));
    }

    #[test]
    fn settled_layout_rejects_oversized_aspect_and_short_sides() {
        let space = Space::new(4.0, 1.0);
        let layout =
            endpoint::select(space, &[8.0, 4.0, 2.0], &[true; 3], &Layout::default());
        let mut builder = Builder::new(layout, space);
        builder.archive(2);
        let legal = builder.current.clone();
        let right = builder.current.tiles[1].as_mut().unwrap();
        right.low.x = right.high.x - 0.1;
        assert!(!settled_layout_is_legal(&builder.current, space));
        builder.current = legal;
        let right = builder.current.tiles[1].as_mut().unwrap();
        right.low.x = right.high.x - 0.001;
        assert!(!settled_layout_is_legal(&builder.current, space));
    }

    #[test]
    fn settled_layout_rejects_a_largest_tile_on_the_right() {
        let space = Space::new(4.0, 1.0);
        let layout =
            endpoint::select(space, &[8.0, 4.0, 2.0], &[true; 3], &Layout::default());
        let mut builder = Builder::new(layout, space);
        builder.archive(2);
        for tile in builder.current.tiles.iter_mut().flatten() {
            let low = tile.low.x;
            tile.low.x = -tile.high.x;
            tile.high.x = -low;
        }
        assert!(!settled_layout_is_legal(&builder.current, space));
    }

    #[test]
    #[ignore = "bounded external count-history membership sweep"]
    fn membership_look_ahead_history_probe() {
        #[derive(serde::Deserialize)]
        struct Counts {
            live_items: Vec<Vec<f32>>,
            births: Vec<(usize, usize)>,
            archives: Vec<Option<crate::tile_planner::RepositoryExit>>,
            gutter: f32,
        }
        let input = std::env::var_os("CODESTRAND_COUNT_WITNESS").unwrap();
        let output = std::env::var_os("CODESTRAND_LOOK_AHEAD_OUTPUT").unwrap();
        let window: usize = std::env::var("CODESTRAND_LOOK_AHEAD")
            .unwrap()
            .parse()
            .unwrap();
        let data: Counts = serde_json::from_reader(std::io::BufReader::new(
            std::fs::File::open(input).unwrap(),
        ))
        .unwrap();
        let peak = data
            .live_items
            .iter()
            .map(|row| row.iter().sum::<f32>())
            .fold(1.0, f32::max);
        let area = peak * 100.0
            + crate::tile_planner::model::count(data.births.len()) * 96.0_f32.powi(2);
        let growth = (area / super::super::Tile::viewport().pixels().element_product())
            .sqrt()
            .max(1.0);
        let began = Instant::now();
        let plan = Program::compile_with_look_ahead(
            Timeline {
                live_items: &data.live_items,
                births: &data.births,
                archives: &data.archives,
            },
            Space::new(data.gutter, growth),
            window,
        );
        let elapsed = began.elapsed();
        let events: Vec<_> = plan.events.iter().map(|event| {
            let motions: Vec<_> = event.sequence.motions.iter().map(|motion| {
                let primitive = match &motion.motion {
                    super::super::construct::Motion::Exchange(swap) => swap.inspect(&motion.members),
                    super::super::construct::Motion::Insert(insert) => insert.inspect(&motion.members, 0),
                    super::super::construct::Motion::Across(insert) => insert.inspect(&motion.members),

                    super::super::construct::Motion::Resize { .. } => serde_json::json!({"resize": true}),
                };
                serde_json::json!({"start": event.start + motion.start, "end": event.start + motion.end,
                    "members": motion.members, "primitive": primitive,
                    "target": motion.motion.target().tiles.iter().map(|tile| tile.map(|tile| [tile.low.x, tile.low.y, tile.high.x, tile.high.y])).collect::<Vec<_>>()})
            }).collect();
            serde_json::json!({"source": event.source, "start": event.start, "end": event.end,
                "pending_birth": event.pending_birth, "motions": motions,
                "live": event.sequence.after.tiles.iter().filter(|tile| tile.is_some()).count()})
        }).collect();
        let report = serde_json::json!({"window": window, "source_ticks": plan.source_end,
            "layout_ticks": plan.last_tick(), "seconds": elapsed.as_secs_f64(),
            "worst_event_seconds": plan.worst_planning.as_secs_f64(), "growth": growth,
            "pending_intervals": plan.events.iter().filter(|event| event.pending_birth.is_some()).count(), "events": events});
        serde_json::to_writer(
            std::io::BufWriter::new(std::fs::File::create(output).unwrap()),
            &report,
        )
        .unwrap();
        eprintln!(
            "membership window={window}, elapsed={elapsed:?}, worst={:?}",
            plan.worst_planning
        );
    }

    fn profile_search(
        opening: &Layout,
        target: &Layout,
        space: Space,
    ) -> Result<super::super::search::Plan, crate::tile_planner::Error> {
        let mut budget = super::super::search::Budget::default();
        if let Ok(seconds) = std::env::var("CODESTRAND_BUDGET_SECONDS") {
            budget.work = usize::MAX;
            budget.deadline = Some(
                Instant::now() + Duration::from_secs_f64(seconds.parse().unwrap()),
            );
        }
        super::super::search::plan_with_budget(
            opening,
            target,
            space,
            128 * 1024 * 1024,
            1,
            budget,
        )
        .map(|route| route.expect("route within the profiling budget"))
    }
    fn profile_constructive(opening: Layout, target: Layout, space: Space) {
        let began = Instant::now();
        let plan = super::super::search::constructive::plan(
            &opening,
            &target,
            space,
            128 * 1024 * 1024,
        );
        if let Some(plan) = plan {
            eprintln!(
                "CONSTRUCTIVE time={:?} bound={} count={} peak_bytes={} actions={:?}",
                began.elapsed(),
                super::super::order_bound::estimate(&opening, &target),
                plan.primitives,
                plan.peak_bytes,
                plan.actions
            );
            let serial_ticks: usize = plan
                .motions
                .iter()
                .map(super::super::sequence::Compact::duration)
                .sum();
            let sequence = Sequence::from_compact(opening, target, plan.motions);
            eprintln!(
                "CONSTRUCTIVE serial_ticks={serial_ticks} scheduled_ticks={}",
                sequence.ticks
            );
            sequence.audit(space);
            eprintln!("CONSTRUCTIVE audit=passed");
        } else {
            eprintln!("CONSTRUCTIVE time={:?} no_route", began.elapsed());
        }
    }

    fn profile_incremental_counts(rows: &[Vec<f32>], space: Space) {
        let mut history = vec![rows[0].clone()];
        for (id, &value) in rows[1].iter().enumerate() {
            if history.last().unwrap()[id].to_bits() != value.to_bits() {
                let mut next = history.last().unwrap().clone();
                next[id] = value;
                history.push(next);
            }
        }
        let births = vec![(0, 0); rows[0].len()];
        let archives = vec![None; rows[0].len()];
        eprintln!("PROFILE incremental_commits={}", history.len() - 1);
        let result = Program::compile_with_memory_limit(
            Timeline {
                live_items: &history,
                births: &births,
                archives: &archives,
            },
            space,
            128 * 1024 * 1024,
        );
        eprintln!(
            "PROFILE incremental_result={:?}",
            result.as_ref().map(|program| program.events.len())
        );
    }

    fn audit_reference_route(opening: &Layout, target: &Layout, space: Space) {
        let mut witness = Builder::new(opening.clone(), space);
        witness.construct(target);
        let mut primitive_count = 0;
        for motion in &witness.moves {
            let from = super::super::topology::Slots::from_layout(motion.source());
            let to = super::super::topology::Slots::from_layout(motion.target());
            match motion {
                super::super::construct::Motion::Resize { .. } => assert_eq!(from, to),
                super::super::construct::Motion::Exchange(swap) => {
                    let info =
                        swap.inspect(&(0..opening.tiles.len()).collect::<Vec<_>>());
                    let mut expected = from.clone();
                    for pair in info["swaps"].as_array().unwrap() {
                        let a = usize::try_from(pair[0].as_u64().unwrap()).unwrap();
                        let b = usize::try_from(pair[1].as_u64().unwrap()).unwrap();
                        let flat: Vec<_> =
                            expected.0.iter().flatten().copied().collect();
                        assert_eq!(
                            flat.iter()
                                .position(|&id| id == a)
                                .unwrap()
                                .abs_diff(flat.iter().position(|&id| id == b).unwrap()),
                            1
                        );
                        expected =
                            expected.apply(super::super::topology::Action::Swap(a, b));
                        primitive_count += 1;
                    }
                    if let Some(guest) = info["transfer"].as_u64() {
                        let guest = usize::try_from(guest).unwrap();
                        let source = expected
                            .0
                            .iter()
                            .position(|column| column.contains(&guest))
                            .unwrap();
                        let destination =
                            to.0.iter()
                                .position(|column| column.contains(&guest))
                                .unwrap();
                        assert_eq!(source.abs_diff(destination), 1);
                        expected =
                            expected.apply(super::super::topology::Action::Transfer {
                                source,
                                destination,
                            });
                        primitive_count += 1;
                    }
                    assert_eq!(expected, to);
                }
                _ => unreachable!("reference constructor uses exchanges and resizes"),
            }
        }
        let serial_duration: usize = witness
            .moves
            .iter()
            .map(super::super::construct::Motion::duration)
            .sum();
        Sequence::new(opening.clone(), target.clone(), witness.moves).audit(space);
        eprintln!(
            "PROFILE legal_upper_count={primitive_count} legal_upper_duration={serial_duration}"
        );
    }

    #[test]
    #[ignore = "profiles an external two-row count witness"]
    fn profile_count_witness() {
        let path =
            std::env::var_os("CODESTRAND_COUNT_WITNESS").expect("count witness path");
        let rows: Vec<Vec<f32>> =
            serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
        assert_eq!(rows.len(), 2);
        let active = vec![true; rows[0].len()];
        let space = Space::new(4.0, 1.0);
        let opening = endpoint::select(space, &rows[0], &active, &Layout::default());
        if std::env::var("CODESTRAND_PROVENANCE").is_ok_and(|value| value == "1") {
            profile_incremental_counts(&rows, space);
            return;
        }
        let began = Instant::now();
        let target = endpoint::select(space, &rows[1], &active, &opening);
        eprintln!("PROFILE endpoint={:?}", began.elapsed());
        if std::env::var("CODESTRAND_CONSTRUCTIVE").as_deref() == Ok("1") {
            profile_constructive(opening, target, space);
            return;
        }
        if std::env::var_os("CODESTRAND_BOUNDED").is_none() {
            audit_reference_route(&opening, &target, space);
        }
        let began = Instant::now();
        let plan = profile_search(&opening, &target, space);
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                eprintln!("PROFILE search={:?} error={error:?}", began.elapsed());
                return;
            }
        };
        eprintln!(
            "PROFILE search={:?} primitives={} bound={} gap={} limit={:?} serial_ticks={} expanded={} peak_bytes={}",
            began.elapsed(),
            plan.primitives,
            plan.lower_bound,
            plan.primitives - plan.lower_bound,
            plan.limit_hit,
            plan.motions
                .iter()
                .map(super::super::sequence::Compact::duration)
                .sum::<usize>(),
            plan.expanded,
            plan.peak_bytes
        );
        let began = Instant::now();
        if std::env::var_os("CODESTRAND_AUDIT_ACTIONS").is_some() {
            let mut current = opening.clone();
            for action in &plan.actions {
                eprintln!("AUDIT_ACTION {action:?}");
                let edge = super::super::successors::construct(
                    &current, &target, space, *action,
                )
                .unwrap();
                Sequence::new(current, edge.current.clone(), edge.moves).audit(space);
                current = edge.current;
            }
        }
        let sequence = Sequence::from_compact(opening, target, plan.motions);
        eprintln!(
            "PROFILE schedule={:?} ticks={} retained_cells={}",
            began.elapsed(),
            sequence.ticks,
            sequence
                .motions
                .iter()
                .map(|motion| motion.motion.target().tiles.len())
                .sum::<usize>()
        );
        let began = Instant::now();
        sequence.audit(space);
        eprintln!("PROFILE audit={:?}", began.elapsed());
    }

    #[test]
    fn birth_targets_first_landed_counts_before_the_content_arrives() {
        let mut rows = vec![vec![8.0, 4.0, 0.0]; 101];
        rows[100][2] = 20.0;
        let space = Space::new(4.0, 1.0);
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0), (0, 0), (10, 99)],
                archives: &[None; 3],
            },
            space,
        );
        let birth = &plan.events[0].sequence;
        let order: Vec<_> = birth
            .after
            .columns
            .iter()
            .flat_map(super::super::columns::Column::members)
            .collect();
        assert_eq!(order, [2, 0, 1]);
        assert!(birth.preserves_slot(2));
        birth.audit(space);
        assert_eq!(plan.events.len(), 1);
    }

    #[test]
    fn history_runs_on_until_directories_can_fit_the_last_tiles() {
        let rows = vec![vec![4.0, 3.0, 2.0, 1.0], vec![1.0, 2.0, 3.0, 4.0]];
        let mut space = Space::new(4.0, 1.0);
        space.motion.order_hold_ticks = 10 * REST_TICKS;
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            space,
        );
        assert_eq!(plan.events.len(), 1);
        let event = &plan.events[0];
        let landed = event.start + event.sequence.ticks;
        for tick in event.start..=landed {
            assert_eq!(plan.source_tick(tick), 1);
        }
        assert_eq!(plan.last_tick(), landed + REST_TICKS);
        for tick in landed..=plan.last_tick() {
            assert_eq!(plan.source_tick(tick), 1 + tick - landed);
        }
    }

    #[test]
    fn a_long_hold_before_the_last_move_adds_no_history() {
        let mut rows = vec![vec![4.0, 3.0, 2.0, 1.0]; 501];
        rows[1..62].fill(vec![3.0, 4.0, 2.0, 1.0]);
        rows[62..].fill(vec![3.0, 4.0, 1.0, 2.0]);
        let mut space = Space::new(4.0, 1.0);
        space.motion.order_hold_ticks = 100_000;
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            space,
        );
        let last = plan.events.last().unwrap();
        assert!(last.start > 100_000);
        assert_eq!(plan.source_tick(last.start), 500);
        assert_eq!(plan.source_end, 500 + last.sequence.ticks + REST_TICKS);
        assert_eq!(
            plan.last_tick(),
            last.start + last.sequence.ticks + REST_TICKS
        );
    }

    #[test]
    fn a_target_change_during_the_last_primitive_keeps_the_settled_hold() {
        let mut rows = vec![vec![4.0, 3.0, 2.0, 1.0]; 501];
        for row in &mut rows[1..62] {
            *row = vec![3.0, 4.0, 2.0, 1.0];
        }
        for row in &mut rows[62..] {
            *row = vec![3.0, 4.0, 1.0, 2.0];
        }
        let services =
            [(1, 0), (62, 2)].map(|(tick, repository)| Service { tick, repository });
        let mut space = Space::new(4.0, 1.0);
        space.motion.order_hold_ticks = 45;
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            space,
            128 * 1024 * 1024,
            None,
            Services {
                commits: &services,
                lifetime: 0,
                flight: 0,
            },
        )
        .unwrap();
        let first = &plan.events[0];
        let moving_end = first.start + first.sequence.ticks;
        assert!(first.start < 122 && 122 < moving_end);
        assert_eq!(first.end, moving_end + 45);
        assert!(plan.events[1].start >= first.end);
        assert!(plan.moving_members(moving_end - 1).next().is_some());
        assert!(!plan.order_held(moving_end - 1));
        assert!(plan.moving_members(moving_end).next().is_none());
        assert!(plan.order_held(moving_end));
        assert!(plan.order_held(first.end - 1));
        assert!(!plan.order_held(first.end));
        assert_eq!(plan.source_tick(moving_end + 30), moving_end + 30);
    }
    #[test]
    fn an_unaffected_service_advances_and_a_new_target_replans_in_flight() {
        // Half speed keeps the original route's second move unstarted when the target
        // changes.
        let mut space = Space::new(4.0, 1.0);
        space.motion.speed = crate::tile_planner::MotionSpeed(0.5);
        let mut rows = vec![vec![6.0, 5.0, 4.0, 3.0, 2.0, 0.0]; 501];
        for row in &mut rows[1..62] {
            *row = vec![5.0, 6.0, 3.0, 4.0, 2.0, 0.0];
        }
        for row in &mut rows[62..123] {
            *row = vec![5.0, 6.0, 3.0, 4.0, 2.0, 1.0];
        }
        for row in &mut rows[123..] {
            *row = vec![5.0, 6.0, 3.0, 4.0, 1.0, 2.0];
        }
        let services = [(1, 0), (62, 5), (123, 5), (184, 0), (185, 5)]
            .map(|(tick, repository)| Service { tick, repository });
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 6],
                archives: &[None; 6],
            },
            space,
            128 * 1024 * 1024,
            None,
            Services {
                commits: &services,
                lifetime: 0,
                flight: 0,
            },
        )
        .unwrap();
        assert_eq!(plan.events.len(), 2);
        let first = &plan.events[0];
        let second = &plan.events[1];
        let original_goal =
            endpoint::select(space, &rows[61], &[true; 6], &plan.opening);
        let original = super::super::search::plan(
            &plan.opening,
            &original_goal,
            space,
            128 * 1024 * 1024,
            61,
        )
        .unwrap();
        eprintln!(
            "CLOCK first={}..{} second={}..{} original={} retained={} source62={}",
            first.start,
            first.end,
            second.start,
            second.end,
            original.motions.len(),
            first.sequence.motions.len(),
            plan.layout_tick(62)
        );
        assert_eq!(plan.layout_tick(62), 62);
        assert!(first.start < 183 && 183 < first.start + first.sequence.ticks);
        assert!(first.sequence.motions.len() < original.motions.len());
        assert_eq!(first.sequence.after.tiles, second.sequence.before.tiles);
        assert_eq!(first.sequence.after.columns, second.sequence.before.columns);
        let remaining = super::super::search::plan(
            &second.sequence.before,
            &second.sequence.after,
            space,
            128 * 1024 * 1024,
            183,
        )
        .unwrap();
        assert_eq!(
            remaining.primitives,
            super::super::search::breadth_first(
                &second.sequence.before,
                &second.sequence.after,
                space
            )
            .0
        );
        assert!(plan.layout_tick(184) > 184);
        assert!(plan.layout_tick(185) >= plan.layout_tick(184));
        for event in &plan.events {
            event.sequence.audit(space);
        }
        for tick in 0..plan.last_tick() {
            assert!(plan.source_tick(tick + 1) - plan.source_tick(tick) <= 1);
        }
    }
    #[test]
    fn a_full_reversal_plays_within_any_planning_time() {
        let mut rows = vec![vec![4.0, 3.0, 2.0, 1.0]; 91];
        rows[90] = vec![1.0, 2.0, 3.0, 4.0];
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0); 4],
            archives: &[None; 4],
        };
        let space = Space::new(4.0, 1.0);
        for nanoseconds in [1, 1_000_000] {
            let plan = Program::compile_with_services(
                timeline,
                space,
                2 * 1024 * 1024 * 1024,
                Some(std::time::Duration::from_nanos(nanoseconds)),
                Services::default(),
            )
            .unwrap();
            super::super::motion_checks::hard(&plan, plan.field(), 4.0, rows.len())
                .unwrap();
            assert_eq!(plan.events.len(), 1);
            let reversed = &plan.events[0].sequence.after;
            assert!(
                super::super::search::constructive::plan(
                    &plan.opening,
                    reversed,
                    space,
                    u128::MAX
                )
                .is_some(),
                "baseline across the emptied middle column"
            );
        }
    }

    /// Plans a reversal of `tiles` equal columns with the constructive baseline
    /// skipped and `work` allowed to search for a route.
    fn reversal_through_the_backstop(tiles: u8, work: usize) -> Program {
        let descending: Vec<_> = (1..=tiles).rev().map(f32::from).collect();
        let mut rows = vec![descending.clone(); 91];
        rows[90].reverse();
        let births = vec![(0, 0); descending.len()];
        let archives = vec![None; descending.len()];
        super::super::search::BACKSTOP_WORK.set(Some(work));
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &births,
                archives: &archives,
            },
            Space::new(4.0, 1.0),
            2 * 1024 * 1024 * 1024,
            None,
            Services::default(),
        );
        super::super::search::BACKSTOP_WORK.set(None);
        let plan = plan.unwrap();
        super::super::motion_checks::hard(&plan, plan.field(), 4.0, rows.len())
            .unwrap();
        plan
    }

    #[test]
    fn the_search_backstop_finds_a_route_without_a_baseline() {
        let work = super::super::search::Budget::default().work;
        assert_eq!(reversal_through_the_backstop(4, work).events.len(), 1);
        let mut rows = vec![(1..=16_u8).rev().map(f32::from).collect::<Vec<_>>(); 91];
        rows[90].swap(7, 8);
        super::super::search::BACKSTOP_WORK.set(Some(work));
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 16],
                archives: &[None; 16],
            },
            Space::new(4.0, 1.0),
        );
        super::super::search::BACKSTOP_WORK.set(None);
        assert_eq!(plan.events.len(), 1);
        super::super::motion_checks::hard(&plan, plan.field(), 4.0, rows.len())
            .unwrap();
    }

    /// Two columns of two whose top tiles have traded places but kept their own widths,
    /// leaving each column with two widths.
    fn staggered_columns(space: Space) -> Layout {
        let mut aligned = Layout {
            tiles: vec![None; 5],
            gutters: vec![None; 5],
            ..Layout::default()
        };
        let builder = Builder::new(aligned.clone(), space);
        let (left, right) = (builder.field.low.x, builder.field.high.x);
        builder.column(&mut aligned, &[0, 1], 0, left, left + 500.0, None);
        builder.column(&mut aligned, &[2, 3], 1, left + 500.0, right, None);
        Builder::columns(&mut aligned, &[vec![0, 1], vec![2, 3]]);
        let staggered = super::super::swap::Swap::exchange(
            &aligned,
            &[[0, 3]],
            space,
            crate::tile_planner::timing::Move::Swap,
        )
        .unwrap()
        .target()
        .clone();
        assert!(!staggered.aligned_columns());
        staggered
    }

    #[test]
    fn a_deferred_archive_and_birth_from_staggered_columns_keep_tiles_apart() {
        let space = Space::new(4.0, 1.0);
        let staggered = staggered_columns(space);
        let target = endpoint::select(
            space,
            &[10.0; 5],
            &[true, true, true, false, true],
            &staggered,
        );
        let (held, route) = super::super::search::constructive::membership_only(
            &staggered,
            &target,
            space,
            u128::MAX,
        )
        .unwrap();
        assert_eq!(held.tiles[3], None);
        assert!(held.tiles[4].is_some());
        Sequence::grouped(staggered, held, route.motions, route.groups).audit(space);
    }

    #[test]
    fn a_count_falling_as_its_repository_leaves_does_not_hold_history() {
        let mut rows = vec![vec![10.0, 0.0]; 400];
        rows[200..320].fill(vec![0.0, 0.0]);
        rows[320..].fill(vec![0.0, 10.0]);
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0), (200, 300)],
            archives: &[
                Some(crate::tile_planner::RepositoryExit {
                    start: 200,
                    end: 350,
                }),
                None,
            ],
        };
        let plan = Program::compile(timeline, Space::new(4.0, 1.0));
        assert_eq!(plan.layout_tick(201), 201);
        super::super::motion_checks::history_timing(&plan, timeline).unwrap();
    }

    #[test]
    fn a_commit_at_the_start_of_a_birth_holds_history_while_the_only_tile_closes() {
        let mut rows = vec![vec![10.0, 0.0]; 400];
        rows[200..].fill(vec![0.0, 10.0]);
        let timeline = Timeline {
            live_items: &rows,
            births: &[(0, 0), (200, 300)],
            archives: &[
                Some(crate::tile_planner::RepositoryExit {
                    start: 200,
                    end: 350,
                }),
                None,
            ],
        };
        let plan = Program::compile(timeline, Space::new(4.0, 1.0));
        let closing = plan.events[0].start;
        assert_eq!(closing, 200, "closure waits for the exit start");
        let fading = closing
            - usize::try_from(crate::tile_planner::REPOSITORY_FADE_TICKS).unwrap();
        assert_eq!(plan.archive_fade(fading, 0), Some(0.0));
        assert_eq!(plan.archive_fade(closing, 0), Some(1.0));
        for tick in fading..=closing {
            assert_eq!(plan.sample(tick).tiles[0], plan.opening.tiles[0], "{tick}");
        }
        for tick in fading..closing {
            assert!(plan.archive_fade(tick, 0) < plan.archive_fade(tick + 1, 0));
        }
        assert_ne!(plan.sample(closing + 1).tiles[0], plan.opening.tiles[0]);
        let closed = closing + plan.events[0].sequence.ticks;
        assert_eq!(plan.sample(closed - 1).tiles[1], None);
        assert!(plan.sample(closed).tiles[1].is_some());
        assert_eq!(plan.pacing().service_tick(1, 200), closed);
        super::super::motion_checks::hard(&plan, plan.field(), 4.0, rows.len())
            .unwrap();
        // The old tile is gone before its exit ends on the source clock, which the
        // history check allows once the exit has started.
        super::super::motion_checks::history_timing(&plan, timeline).unwrap();
    }

    #[test]
    fn a_deferred_archive_settles_inside_the_aspect_caps() {
        let mut rows = vec![vec![100.0, 12.0, 10.0]; 400];
        rows[200..].fill(vec![100.0, 0.0, 10.0]);
        let exit = crate::tile_planner::RepositoryExit {
            start: 200,
            end: 200,
        };
        super::super::search::BACKSTOP_WORK.set(Some(0));
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 3],
                archives: &[None, Some(exit), None],
            },
            Space::new(4.0, 1.0),
        );
        super::super::search::BACKSTOP_WORK.set(None);
        let settled = plan.sample(plan.last_tick());
        assert_eq!(settled.tiles[1], None);
        for tile in settled.tiles.iter().flatten() {
            assert!((0.5..=5.0).contains(&tile.ground_aspect()), "{tile:?}");
        }
        super::super::motion_checks::hard(&plan, plan.field(), 4.0, rows.len())
            .unwrap();
    }

    #[test]
    fn a_deferred_route_over_the_memory_limit_reports_the_limit() {
        let space = Space::new(4.0, 1.0);
        let staggered = staggered_columns(space);
        let target = endpoint::select(
            space,
            &[10.0; 5],
            &[true, true, true, false, true],
            &staggered,
        );
        let needed = super::super::search::constructive::membership_only(
            &staggered,
            &target,
            space,
            u128::MAX,
        )
        .unwrap()
        .1
        .peak_bytes;
        let early_limit = needed / 2;
        super::super::search::BACKSTOP_WORK.set(Some(0));
        let stopped = search_event(
            &staggered,
            &target,
            space,
            (0, early_limit),
            17,
            super::super::search::Budget::default(),
        );
        super::super::search::BACKSTOP_WORK.set(None);
        assert!(matches!(
            stopped,
            Err(crate::tile_planner::Error::MemoryLimit {
                source_tick: 17,
                retained,
                limit,
            }) if limit == early_limit && (limit + 1..needed).contains(&retained)
        ));
    }

    #[test]
    fn a_tile_replacing_the_only_one_is_born_once_the_field_has_closed() {
        let mut rows = vec![vec![10.0, 0.0]; 400];
        rows[200..].fill(vec![0.0, 10.0]);
        let commit = Service {
            tick: 201,
            repository: 1,
        };
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0), (200, 200)],
                archives: &[
                    Some(crate::tile_planner::RepositoryExit {
                        start: 200,
                        end: 200,
                    }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
            2 * 1024 * 1024 * 1024,
            None,
            Services {
                commits: &[commit],
                lifetime: 0,
                flight: 0,
            },
        )
        .unwrap();
        let event = &plan.events[0];
        let closed = event.start + event.sequence.ticks;
        assert!(event.sequence.ticks > 0, "the old tile closes first");
        assert_eq!(plan.birth_intervals(), [(1, closed, closed)]);
        assert_eq!(plan.sample(closed - 1).tiles[1], None);
        assert!(plan.sample(closed).tiles[1].is_some());
        assert!(plan.pacing().service_tick(0, commit.tick) >= closed);
    }

    #[test]
    fn a_reorder_with_no_route_in_the_work_bound_keeps_its_order() {
        DEFERRED_REORDERS.set(0);
        let plan = reversal_through_the_backstop(4, 0);
        assert_eq!(DEFERRED_REORDERS.get(), 1, "one logged deferral");
        assert!(
            plan.events.is_empty(),
            "the reversal waits for a later event"
        );
        assert_eq!(plan.sample(plan.last_tick()).tiles, plan.opening.tiles);
    }

    #[test]
    fn rays_drain_before_motion_and_unchanged_count_services_survive() {
        let mut rows = vec![vec![4.0, 3.0, 2.0, 1.0]; 91];
        rows[90] = vec![1.0, 2.0, 3.0, 4.0];
        let services = [0, 30, 60, 90].map(|tick| Service {
            tick,
            repository: 0,
        });
        let plan = Program::compile_with_services(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 4],
                archives: &[None; 4],
            },
            Space::new(4.0, 1.0),
            2 * 1024 * 1024 * 1024,
            None,
            Services {
                commits: &services,
                lifetime: 158,
                flight: 55,
            },
        )
        .unwrap();

        let event = &plan.events[0];
        assert_eq!(event.start, 60 + 158);
        for tick in event.padding_start..event.start {
            assert_eq!(plan.sample(tick).tiles, plan.opening.tiles);
            assert_eq!(plan.source_tick(tick), 90);
        }
        assert_eq!(
            services.map(|service| plan.layout_tick(service.tick)),
            [0, 30, 60, event.start + event.sequence.ticks]
        );
        for tick in 0..plan.layout_tick(91) {
            assert!(plan.source_tick(tick + 1) - plan.source_tick(tick) <= 1);
        }
    }

    #[test]
    fn a_new_count_during_a_visible_archive_preserves_its_closure() {
        let rows = vec![vec![4.0, 1.0]; 301];
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let mut plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 2],
                archives: &[
                    None,
                    Some(crate::tile_planner::RepositoryExit { start: 29, end: 30 }),
                ],
            },
            space,
        );
        let closure = &plan.events[0];
        assert_eq!(closure.casts, super::CastPolicy::ArchiveInPlace);
        let arrived = closure.start - 1;
        assert!(plan.archive_fade(arrived, 1).is_some());
        let mut retained = closure.sequence.heap_bytes();
        let opening = &plan.opening;
        let (current, _, _, _) = super::current_target(
            opening,
            &mut plan.events[..1],
            arrived,
            &mut retained,
            |_| (opening.clone(), None),
        );
        assert!(current.tiles[1].is_none());
        assert!(plan.events[0].sequence.after.tiles[1].is_none());
    }

    #[test]
    fn archive_fades_at_full_size_before_closure() {
        let rows = vec![vec![4.0, 1.0]; 301];
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 2],
                archives: &[
                    Some(crate::tile_planner::RepositoryExit { start: 29, end: 30 }),
                    None,
                ],
            },
            Space::new(4.0, 1.0),
        );
        let event = &plan.events[0];
        let fade_start = event.start
            - usize::try_from(crate::tile_planner::REPOSITORY_FADE_TICKS).unwrap();
        assert_eq!(plan.archive_fade(fade_start, 0), Some(0.0));
        let original = plan.sample(fade_start).tiles[0];
        for tick in fade_start..=event.start {
            assert_eq!(plan.sample(tick).tiles[0], original, "tick {tick}");
        }
        let middle = usize::midpoint(fade_start, event.start);
        assert_eq!(plan.source_tick(middle), middle);
        let progress = plan.archive_fade(middle, 0).unwrap();
        assert!((0.0..1.0).contains(&progress));
        assert!(plan.sample(middle).tiles[0].is_some());
        assert_eq!(plan.archive_fade(event.start, 0), Some(1.0));
        assert_eq!(plan.archive_fade(event.end, 0), Some(1.0));
        assert!(plan.sample(event.end).tiles[0].is_none());
    }

    #[test]
    #[ignore = "exports the deterministic profiling ladder"]
    fn export_seed34_ladder() {
        use proptest::test_runner::{Config, RngSeed, TestRunner};
        let directory = std::path::PathBuf::from(
            std::env::var_os("CODESTRAND_LADDER_OUT").unwrap(),
        );
        for count in [4, 8, 16, 32, 64, 128, 256] {
            let mut runner = TestRunner::new(Config {
                rng_seed: RngSeed::Fixed(34),
                cases: 1,
                failure_persistence: None,
                ..Config::default()
            });
            let fork_rng = runner.new_rng();
            let mut runner =
                TestRunner::new_with_rng(runner.config().clone(), fork_rng);
            runner
                .run(&prop::collection::vec(1u16..100, 2 * count), |values| {
                    let rows: Vec<_> = values.chunks(count).collect();
                    std::fs::write(
                        directory.join(format!("seed34-{count}.json")),
                        serde_json::to_vec(&rows).unwrap(),
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
    }

    /// Plans the jump from the first row of counts to the second and audits it.
    fn audited_jump(rows: &[Vec<f32>]) -> Program {
        let births = vec![(0, 0); rows[0].len()];
        let archives = vec![None; rows[0].len()];
        let space = Space::new(4.0, 1.0);
        let plan = Program::compile(
            Timeline {
                live_items: rows,
                births: &births,
                archives: &archives,
            },
            space,
        );
        for event in &plan.events {
            event.sequence.audit(space);
        }
        plan
    }

    #[test]
    fn jumps_from_a_run_of_equal_counts_settle_sorted_inside_the_aspect_caps() {
        let counts: [u8; 32] = [
            1, 1, 1, 1, 1, 67, 97, 16, 26, 81, 13, 29, 92, 44, 9, 24, 84, 59, 46, 58,
            93, 36, 66, 7, 23, 52, 67, 68, 33, 8, 19, 5,
        ];
        for repositories in [4, 8, 16] {
            let rows: Vec<Vec<f32>> = counts[..2 * repositories]
                .chunks(repositories)
                .map(|row| row.iter().copied().map(f32::from).collect())
                .collect();
            let plan = audited_jump(&rows);
            let settled = plan.sample(plan.layout_tick(plan.source_end));
            super::super::motion_checks::width_then_area_order(&settled).unwrap();
            for tile in settled.tiles.iter().flatten() {
                assert!((0.5 - 1e-5..=5.0 + 1e-5).contains(&tile.ground_aspect()));
            }
        }
    }

    #[test]
    fn a_jump_between_unrelated_orders_of_32_tiles_keeps_every_event_legal() {
        let counts: [u8; 64] = [
            4, 11, 13, 84, 2, 76, 47, 77, 35, 47, 52, 1, 38, 86, 77, 39, 91, 50, 70,
            56, 39, 8, 34, 92, 90, 93, 9, 68, 80, 63, 12, 66, 29, 24, 53, 89, 34, 29,
            16, 69, 33, 78, 78, 63, 31, 16, 33, 44, 9, 22, 41, 94, 70, 67, 87, 57, 26,
            49, 45, 80, 35, 89, 55, 28,
        ];
        let rows: Vec<Vec<f32>> = counts
            .chunks(32)
            .map(|row| row.iter().copied().map(f32::from).collect())
            .collect();
        audited_jump(&rows);
    }

    fn audit_256_weights(weights: &[u16]) {
        let rows: Vec<Vec<_>> = weights
            .as_chunks::<256>()
            .0
            .iter()
            .map(|row| row.iter().copied().map(f32::from).collect())
            .collect();
        let space = Space::new(4.0, 1.0);
        let plan = Program::compile(
            Timeline {
                live_items: &rows,
                births: &[(0, 0); 256],
                archives: &[None; 256],
            },
            space,
        );
        eprintln!(
            "256 repositories worst construction {:?}",
            plan.worst_planning
        );
        for event in &plan.events {
            event.sequence.audit(space);
        }
    }

    #[test]
    #[ignore = "256-repository soak replay"]
    fn slow_256_repository_reorder_finishes_with_certified_geometry() {
        use proptest::test_runner::{Config, RngSeed, TestRunner};

        let config = Config {
            rng_seed: RngSeed::Fixed(271_000),
            test_name: Some(concat!(
                module_path!(),
                "::slow_256_repository_reorder_finishes_with_certified_geometry"
            )),
            ..crate::tile_planner::tests::configuration()
        };
        TestRunner::new(config)
            .run(&prop::collection::vec(1u16..100, 512), |weights| {
                audit_256_weights(&weights);
                Ok(())
            })
            .unwrap();
    }
}
