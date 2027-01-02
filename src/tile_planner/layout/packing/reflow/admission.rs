use super::super::{
    columns::Column,
    construct::{Builder, fold_share_resizes},
    order_bound::Target,
    search::{Budget, Plan, builder_bytes, constructive::held_route, hold},
    sequence::Group,
    successors,
    topology::{Action, CountRanks, Slots},
};
use super::{
    CastPolicy, Event, Layout, Sequence, Space, after_archive_fade, clock::Clock,
    geometry_is_legal,
};
use crate::tile_planner::timing::Move;

pub(super) struct Attempt<'a, 'services> {
    pub current: &'a Layout,
    pub target: &'a Layout,
    pub space: Space,
    pub clock: &'a Clock<'services>,
    pub events: &'a [Event],
    pub archives: &'a [Option<crate::tile_planner::RepositoryExit>],
    pub horizon: usize,
    pub ready: usize,
    pub arrived: usize,
    pub layout: usize,
    pub remaining: u128,
}

#[cfg(test)]
thread_local! {
    pub(super) static LIFECYCLE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Plans on this thread with births, archives and share changes only, never a
/// discretionary reorder: the schedule a discretionary move must not delay.
#[cfg(test)]
pub(crate) fn lifecycle_only<T>(run: impl FnOnce() -> T) -> T {
    LIFECYCLE_ONLY.set(true);
    let result = run();
    LIFECYCLE_ONLY.set(false);
    result
}

pub(super) struct Window {
    pub hold: bool,
    pub release: Option<usize>,
    pub counts_at: usize,
    pub forecast_at: usize,
    pub source_end: usize,
    pub next_layout: Option<usize>,
    pub next_change: Option<usize>,
}

struct Opportunity {
    /// A move to schedule now, or just a retry tick if only a later slot fits.
    step: Option<Event>,
    retry: usize,
    /// A transfer can pass a pending retry only if it relieves more crowding.
    retry_error: f64,
}

/// Rank breaks ties within the area of a strip one reference pixel wide.
fn more_relief(before: f64, after: f64, space: Space) -> bool {
    let width = space.field(super::super::super::GUTTER_MARGIN).pixels().x;
    (before - after) * f64::from(width) > 1.0
}

fn transfer(slots: &Slots, action: Action) -> bool {
    matches!(
        action,
        Action::Transfer { source, destination }
            | Action::AlignedTransfer { source, destination }
            if !slots.needs_pivot(source, destination)
    )
}

struct MoveChoices {
    ready: Option<Opportunity>,
    deferred: Option<Opportunity>,
    /// A transfer must improve on both the ordinary resize and any ready winner.
    error: Option<f64>,
}

impl MoveChoices {
    fn new(
        held: &Layout,
        counts: &[f32],
        deferred: Option<Opportunity>,
        compare_area: bool,
    ) -> Self {
        // Compare against the ordinary resize so no move earns credit for it.
        let error = if compare_area {
            hold::area_error(held, counts)
                .filter(|error| error.crowded)
                .map(|error| error.fraction)
        } else {
            None
        };
        Self {
            ready: None,
            deferred,
            error,
        }
    }

    fn reserved(&self, first_end: usize) -> bool {
        self.ready.is_some()
            || self
                .deferred
                .as_ref()
                .is_some_and(|pending| pending.retry < first_end)
    }

    fn retained_bytes(&self) -> u128 {
        self.ready
            .as_ref()
            .and_then(|choice| choice.step.as_ref())
            .map_or(0, Event::cache_bytes)
    }

    /// Tries an admitted move in rank order. A ready winner needs no second
    /// attempt without its resize.
    fn consider(
        &mut self,
        choice: Opportunity,
        transfer: bool,
        counts: &[f32],
        space: Space,
    ) -> bool {
        let Some(step) = &choice.step else {
            // Don't sleep past a transfer that clears sooner and frees more.
            if self.ready.is_none()
                && self.deferred.as_ref().is_none_or(|pending| {
                    transfer
                        && choice.retry < pending.retry
                        && self.error.is_some_and(|now| {
                            more_relief(
                                now.min(pending.retry_error),
                                choice.retry_error,
                                space,
                            )
                        })
                })
            {
                self.deferred = Some(choice);
            }
            return false;
        };
        let pending = self
            .deferred
            .as_ref()
            .filter(|later| step.end > later.retry);
        let ranked = self.ready.is_none() && pending.is_none();
        if let Some(before) = self.error {
            let after = hold::area_error(&step.sequence.after, counts)
                .map_or(f64::INFINITY, |e| e.fraction);
            let relief = transfer
                && more_relief(before, after, space)
                && pending
                    .is_none_or(|later| more_relief(later.retry_error, after, space));
            if !ranked && !relief {
                return false;
            }
            self.error = Some(before.min(after));
        } else if !ranked {
            return false;
        }
        self.ready = Some(choice);
        true
    }
}

pub(super) struct Debt {
    pub forecast: super::overdue::Forecast,
    first_commit: Vec<Option<usize>>,
    settled_at: Option<usize>,
    /// One rejected route for this program, whose space, speed and limits are fixed.
    ranked: Option<Box<Event>>,
    pub search: super::super::search::SearchCost,
    /// An optional route or retry could have changed a later service time.
    pub check_starts: bool,
    optional_retry: Option<usize>,
}

impl Debt {
    pub fn new(repositories: usize) -> Self {
        Self {
            forecast: super::overdue::Forecast::default(),
            first_commit: vec![None; repositories],
            settled_at: None,
            ranked: None,
            search: super::super::search::SearchCost::default(),
            check_starts: false,
            optional_retry: None,
        }
    }

    pub fn prepare_forecast(
        &mut self,
        timeline: crate::tile_planner::Timeline<'_>,
        clock: &Clock<'_>,
        space: Space,
        retained: u128,
        limit: u128,
    ) -> u128 {
        if space.motion.max_reorder_lag > 0 && space.motion.pause_ticks > 0 {
            self.forecast = super::overdue::Forecast::new(
                timeline,
                clock.services(),
                limit.saturating_sub(retained),
            )
            .unwrap_or_else(|error| {
                eprintln!("overdue tile pauses disabled: {error}");
                super::overdue::Forecast::default()
            });
        }
        self.forecast.bytes()
    }

    pub fn advance_clock(
        &mut self,
        clock: &mut Clock<'_>,
        ready: usize,
        events: &[Event],
        opening: &Layout,
    ) -> usize {
        let displayed = clock.displayed();
        let arrived = clock.advance(ready, events);
        self.forecast
            .update(clock.displays_since(displayed), events, opening);
        self.advance(arrived);
        arrived
    }

    pub fn advance(&mut self, arrived: usize) {
        if self.settled_at.is_some_and(|end| end <= arrived) {
            self.first_commit.fill(None);
            self.settled_at = None;
        }
    }

    /// A retry can truncate a queued event even when it adds no move.
    pub fn retrying(&mut self, ready: usize, arrived: usize, events: &[Event]) -> bool {
        let retry = self.optional_retry.take() == Some(ready);
        self.check_starts |=
            retry && events.last().is_some_and(|e| e.motion_end() > arrived);
        retry
    }

    pub(super) fn first_inversion(
        &mut self,
        states: &[(usize, Vec<bool>)],
        current: &Layout,
        target: &Layout,
        space: Space,
        clock: &Clock<'_>,
        counts: &impl Fn(usize) -> Vec<f32>,
    ) -> Option<usize> {
        if self.first_commit.is_empty() {
            return None;
        }
        let ((tick, _), earlier) =
            states.split_last().expect("at least the selected state");
        // Without a possible deadline only the current inversion matters.
        if space.motion.max_reorder_lag as usize >= clock.services().len() {
            return self.observe(current, target, clock.through(*tick));
        }
        for (tick, active) in earlier {
            let previous_target =
                super::endpoint::select(space, &counts(*tick), active, current);
            self.observe(current, &previous_target, clock.through(*tick));
        }
        self.observe(current, target, clock.through(*tick))
    }

    fn observe(
        &mut self,
        current: &Layout,
        target: &Layout,
        through: usize,
    ) -> Option<usize> {
        let desired = ranks(
            target.columns.iter().flat_map(Column::members),
            current.tiles.len(),
        );
        let survivors = current
            .columns
            .iter()
            .flat_map(Column::members)
            .filter(|&id| target.tiles[id].is_some());
        let arriving = target
            .columns
            .iter()
            .flat_map(Column::members)
            .filter(|&id| current.tiles[id].is_none());
        let kept = ranks(survivors.chain(arriving), current.tiles.len());
        let mut oldest = None;
        for ((since, rank), wanted) in
            self.first_commit.iter_mut().zip(kept).zip(desired)
        {
            if rank.is_some() && wanted.is_some() && rank != wanted {
                let since = *since.get_or_insert(through);
                oldest = Some(oldest.map_or(since, |old: usize| old.min(since)));
            } else {
                *since = None;
            }
        }
        oldest
    }
}

pub(super) fn ranks(
    members: impl Iterator<Item = usize>,
    repositories: usize,
) -> Vec<Option<usize>> {
    let mut ranks = vec![None; repositories];
    for (rank, id) in members.enumerate() {
        ranks[id] = Some(rank);
    }
    ranks
}

impl Attempt<'_, '_> {
    pub fn schedule(&self, plan: Plan, target: Layout, birth: Option<usize>) -> Event {
        let sequence =
            Sequence::grouped(self.current.clone(), target, plan.motions, plan.groups);
        self.schedule_sequence(sequence, birth, plan.primitives > 0)
    }

    fn schedule_sequence(
        &self,
        sequence: Sequence,
        birth: Option<usize>,
        reorders: bool,
    ) -> Event {
        let lag = self.space.motion.max_reorder_lag;
        let casts = if lag != u32::MAX {
            CastPolicy::Reserve
        } else if sequence.closes_in_place() {
            CastPolicy::ArchiveInPlace
        } else if sequence.before.same_membership(&sequence.after)
            || sequence.resizes_in_place()
        {
            CastPolicy::InPlace
        } else {
            CastPolicy::Reserve
        };
        let previous = self.events.last();
        // A held order can resize while its next exchange is still barred.
        let earliest = previous
            .filter(|event| {
                lag > 0 && self.layout == event.end && sequence.only_resizes()
            })
            .map_or(self.layout, |event| self.arrived.max(event.motion_end()));
        let start = after_archive_fade(
            &sequence,
            self.events,
            self.clock.drain(&sequence, earliest, casts),
        );
        let mut event = Event::scheduled(
            self.ready,
            self.arrived,
            start,
            sequence,
            birth,
            usize::from(reorders) * self.space.motion.order_hold_ticks,
        );
        event.casts = casts;
        if let Some(previous) = previous {
            event.end = event.end.max(previous.end);
        }
        event
    }

    pub(super) fn ranked(
        &self,
        debt: &mut Debt,
        birth: Option<usize>,
        memory: (u128, u128),
        budget: super::super::search::Budget,
    ) -> Result<Option<Event>, crate::tile_planner::Error> {
        if let Some(saved) = debt.ranked.take()
            && let Some(event) = self.reuse(*saved, birth)
        {
            return Ok(Some(event));
        }
        let ranked = super::search_event(
            self.current,
            self.target,
            self.space,
            memory,
            self.ready,
            budget,
        )?;
        debt.search.record(ranked.as_ref().map(|(plan, _)| plan));
        Ok(ranked.map(|(plan, target)| self.schedule(plan, target, birth)))
    }

    pub(super) fn reuse(&self, event: Event, birth: Option<usize>) -> Option<Event> {
        if event.sequence.before != *self.current
            || event.sequence.after != *self.target
            || event.cache_bytes() > self.remaining
        {
            return None;
        }
        Some(self.schedule_sequence(event.sequence, birth, event.holds_order))
    }

    fn mandatory(
        &self,
        counts: &[f32],
        retained: u128,
        birth_ranks: Option<&[f32]>,
    ) -> Option<Event> {
        let (held, plan) = held_route(
            self.current,
            self.target,
            self.space,
            self.remaining.saturating_sub(retained),
            Some(counts),
            birth_ranks,
        )
        .ok()?;
        if !geometry_is_legal(&held) {
            return None;
        }
        Some(self.schedule(plan, held, None))
    }

    pub(super) fn plan(
        &self,
        debt: &mut Debt,
        since: Option<usize>,
        birth: Option<usize>,
        window: &Window,
        (memory, budget): ((u128, u128), Budget),
        counts: &impl Fn(usize) -> Vec<f32>,
    ) -> Result<(Option<Event>, Option<usize>), crate::tile_planner::Error> {
        let lag = self.space.motion.max_reorder_lag;
        if lag == 0 {
            return Ok((self.ranked(debt, birth, memory, budget)?, None));
        }
        let current_counts = counts(window.counts_at);
        // Only u32::MAX uses forecast birth placement since finite lag forces a reorder.
        let arriving = lag == u32::MAX
            && self
                .target
                .tiles
                .iter()
                .zip(&self.current.tiles)
                .any(|(after, before)| after.is_some() && before.is_none());
        let ranks = arriving.then(|| counts(window.forecast_at));
        let mut deadline =
            since.and_then(|since| self.clock.deadline(since, lag as usize));
        #[cfg(test)]
        if LIFECYCLE_ONLY.get() {
            deadline = None;
        }
        let forced = deadline.is_some_and(|due| self.ready >= due);
        let resize = since.is_none()
            && lag != u32::MAX
            && self.clock.next_service(self.arrived).is_some();
        if resize || (window.hold && !forced) {
            let cached = debt.ranked.as_ref().map_or(0, |event| event.cache_bytes());
            if let Some(held) =
                self.mandatory(&current_counts, cached, ranks.as_deref())
            {
                let changed = held.sequence.before != held.sequence.after;
                let release = window.release.filter(|&tick| tick <= window.source_end);
                // Holding a discretionary move cannot postpone a required one.
                let retry = deadline.into_iter().chain(release).min();
                return Ok((changed.then_some(held), retry));
            }
        }
        // Retrying inside a batch of count changes can force an extra resize.
        let coalesce_retry = |retry: Option<usize>, deadline: Option<usize>| {
            let tick = retry?;
            if lag != u32::MAX
                && window.next_change.is_some_and(|change| change <= tick)
            {
                deadline.filter(|&due| due > self.ready)
            } else {
                Some(tick)
            }
        };
        // A new cut can move survivors even when their snake order already matches.
        if (since.is_some()
            || (lag == u32::MAX && !self.current.same_membership(self.target)))
            && deadline.is_none_or(|tick| self.ready < tick)
            && self.ready < window.source_end
            && self.clock.next_service(self.arrived).is_some()
        {
            let latest = window
                .next_layout
                .into_iter()
                .chain(deadline)
                .fold(window.forecast_at, usize::min);
            if let Some((event, retry)) = self.opportunity(
                &current_counts,
                ranks.as_deref(),
                latest,
                budget,
                debt,
            ) {
                // A return swap after the hold can make a resize during the hold needless.
                let event = event.filter(|step| {
                    lag != u32::MAX
                        || self.layout <= self.arrived
                        || step.holds_order
                        || !step.sequence.before.same_membership(&step.sequence.after)
                        || !step.sequence.only_resizes()
                });
                if deadline.is_some()
                    && let Some(step) = &event
                    && step.sequence.after.order().eq(self.target.order())
                {
                    debt.settled_at = Some(step.start + step.sequence.ticks);
                    debt.check_starts = true;
                    deadline = None;
                }
                let retry = (retry > self.ready)
                    .then_some(retry.min(window.source_end))
                    .into_iter()
                    .chain(deadline)
                    .min();
                let retry = coalesce_retry(retry, deadline);
                debt.check_starts |= lag == u32::MAX;
                debt.optional_retry = retry.filter(|&tick| Some(tick) != deadline);
                return Ok((event, retry));
            }
        }
        debt.check_starts |= !forced && self.clock.next_service(self.arrived).is_some();
        let mut ranked = self.ranked(debt, birth, memory, budget)?;
        let retry = self.choose(
            &mut ranked,
            debt,
            &current_counts,
            window.next_layout,
            since,
            window.next_change,
        );
        Ok((ranked, coalesce_retry(retry, deadline)))
    }

    fn route_to(
        &self,
        goal: &Layout,
        counts: &[f32],
        latest: usize,
        remaining: u128,
        debt: &Debt,
    ) -> Option<Opportunity> {
        // Improving the route would spend the whole planning budget on each attempt.
        let plan = super::super::search::constructive_route(
            self.current,
            goal,
            self.space,
            remaining,
        )?;
        self.admit(
            self.schedule(plan, goal.clone(), None),
            counts,
            latest,
            remaining,
            debt,
        )
    }

    /// Opens or folds the last column in one event that can start now.
    fn recut(
        &self,
        held: &Layout,
        counts: &[f32],
        latest: usize,
        remaining: u128,
        debt: &Debt,
    ) -> Option<Opportunity> {
        hold::recuts(held, self.target, self.space, counts)
            .iter()
            .find_map(|goal| {
                self.route_to(goal, counts, latest, remaining, debt)
                    .filter(|choice| choice.step.is_some())
            })
    }

    fn independent_move(
        &self,
        held: &Layout,
        counts: &[f32],
        latest: usize,
        budget: Budget,
        remaining: u128,
        debt: &Debt,
    ) -> Option<Opportunity> {
        let unlimited = self.space.motion.max_reorder_lag == u32::MAX;
        let goal = Slots::from_layout(self.target);
        let mut present = Slots::from_layout(self.current);
        let mut route = if hold::oversizes(self.current, self.target, counts) {
            None
        } else {
            self.route_to(self.target, counts, latest, remaining, debt)
        };
        let mut ranks = CountRanks::new(&present, counts);
        let before = ranks.distances(&present);
        let mut deferred = None;
        // A width-constrained endpoint can still miss a count rank.
        if goal.rank_distances(counts) <= before {
            if route
                .as_ref()
                .is_some_and(|choice| !unlimited || choice.step.is_some())
            {
                return route;
            }
            deferred = route.take();
        }
        let order = Target::new(self.target);
        // Each tile's columns, then ranks, from its goal, the largest tile leading: a big
        // tile can't reach its share of the field while its column is too deep.
        let disorder = |slots: &Slots, distances| {
            let (_, within, snake) = order.disorder(slots);
            let ties = if unlimited {
                (snake, within)
            } else {
                (within, snake)
            };
            let columns = order.column_distances(slots).into_iter();
            (columns.zip(distances).collect::<Vec<_>>(), ties)
        };
        let now = disorder(&present, before.clone());
        let mut candidates = Vec::new();
        let mut flat = Vec::new();
        for action in present.discretionary_actions(&goal, self.current) {
            let undo = present.apply_mut(action, &mut flat);
            let distances = ranks.distances(&present);
            if distances <= before {
                let score = disorder(&present, distances);
                if score < now {
                    candidates.push((score, action));
                }
            }
            present.apply_mut(undo, &mut flat);
        }
        candidates.sort_unstable();
        let compare_area =
            unlimited && candidates.iter().any(|&(_, a)| transfer(&present, a));
        let mut choices = MoveChoices::new(held, counts, deferred, compare_area);
        let first_end = self.first_end(&present);
        'candidates: for (_, action) in candidates {
            let relief = transfer(&present, action);
            for resized in [true, false] {
                // Once a rank winner or an imminent retry rules out lesser moves,
                // only a transfer that frees more space can still win.
                let reserved = choices.reserved(first_end);
                if reserved && choices.error.is_none() {
                    break 'candidates;
                }
                if reserved && !relief {
                    break;
                }
                if budget
                    .deadline
                    .is_some_and(|limit| std::time::Instant::now() >= limit)
                {
                    eprintln!(
                        "tile pacing event={} decision=defer-independent-move limit=planning-time",
                        self.ready
                    );
                    break 'candidates;
                }
                let Some(choice) = self.single_move(
                    action,
                    counts,
                    resized,
                    latest,
                    remaining.saturating_sub(choices.retained_bytes()),
                    debt,
                ) else {
                    continue;
                };
                if choices.consider(choice, relief, counts, self.space) {
                    break;
                }
            }
            if !unlimited && choices.deferred.is_some() {
                break;
            }
        }
        // Only fall back to a worse count rank when no better move or retry fits.
        choices.ready.or(choices.deferred).or(route)
    }

    /// A tick that no [`Self::single_move`] from `present` can end before. A tile
    /// renamed into an empty column only resizes, so it can start in the current hold.
    fn first_end(&self, present: &Slots) -> usize {
        if present.0.iter().any(Vec::is_empty) {
            self.layout
        } else {
            self.layout + self.space.motion.order_hold_ticks
        }
    }

    /// `action` as one admitted event, resized to the shares of `counts` if `resized`.
    fn single_move(
        &self,
        action: Action,
        counts: &[f32],
        resized: bool,
        latest: usize,
        remaining: u128,
        debt: &Debt,
    ) -> Option<Opportunity> {
        let mut step =
            successors::construct(self.current, self.target, self.space, action)?;
        if (resized && !self.carry_shares(&mut step, counts))
            || builder_bytes(&step) > remaining
            || hold::oversizes(self.current, &step.current, counts)
            || !geometry_is_legal(&step.current)
        {
            return None;
        }
        let sequence = Sequence::new(self.current.clone(), step.current, step.moves);
        self.admit(
            self.schedule_sequence(sequence, None, true),
            counts,
            latest,
            remaining,
            debt,
        )
    }

    /// Resizes `step`'s end to the shares `counts` give its order, inside its last move
    /// where that move can carry them; `false` when there is nothing to resize.
    fn carry_shares(&self, step: &mut Builder, counts: &[f32]) -> bool {
        let Some(shares) = hold::layouts(
            &step.current,
            self.target,
            &[],
            self.space,
            Some(counts),
            None,
        )
        .into_iter()
        .next()
        .filter(|shares| {
            *shares != step.current
                && Slots::from_layout(shares) == Slots::from_layout(&step.current)
        }) else {
            return false;
        };
        step.resize(shares);
        let group = Group::new(step.moves.len(), self.current, &step.current);
        let mut edges = [(group, std::mem::take(&mut step.moves))];
        fold_share_resizes(&mut edges);
        let [(_, moves)] = edges;
        step.moves = moves;
        true
    }

    /// Whether `event` only changes shares and would restart an archive's fade.
    pub fn restarts_fade(&self, event: &Event) -> bool {
        let sequence = &event.sequence;
        self.space.motion.max_reorder_lag == u32::MAX
            && sequence.only_resizes()
            && sequence.before.same_membership(&sequence.after)
            && self.blocks_archive(event)
    }

    fn blocks_archive(&self, event: &Event) -> bool {
        let fade = super::archive_fade_ticks();
        let sequence = &event.sequence;
        let closes = self.space.motion.speed.ticks(Move::ArchiveClose);
        let exit = |id: usize| {
            self.archives[id].and_then(|exit| usize::try_from(exit.start).ok())
        };
        sequence.after.columns.iter().any(|column| {
            column.members().any(|id| {
                let Some(tick) = exit(id).filter(|&tick| tick > self.ready) else {
                    return false;
                };
                if (sequence.only_resizes() || sequence.touches(id))
                    && event.motion_end() + fade
                        > tick.saturating_add(self.arrived - self.ready)
                {
                    return true;
                }
                // Closing one gap can leave a different survivor to fill the next.
                if self.space.motion.max_reorder_lag != u32::MAX
                    || (tick > self.horizon
                        && !column.members().any(|other| {
                            other != id
                                && exit(other)
                                    .is_some_and(|at| at.abs_diff(tick) <= fade)
                        }))
                {
                    return false;
                }
                let present = |member| exit(member).is_none_or(|at| at >= tick);
                let Some(other) = column.archive_neighbour(id, present) else {
                    return false;
                };
                self.clock
                    .busy_during(other, tick, tick.saturating_add(fade + closes))
                    && sequence
                        .before
                        .columns
                        .iter()
                        .find_map(|before| before.archive_neighbour(id, present))
                        != Some(other)
            })
        })
    }

    /// `event` moved to start when it delays no commit, at once or else behind an
    /// unrelated cast; `None` when no such start fits or its cache would not.
    fn admit(
        &self,
        mut event: Event,
        counts: &[f32],
        latest: usize,
        remaining: u128,
        debt: &Debt,
    ) -> Option<Opportunity> {
        let can_pause = self.can_pause(&event, debt);
        let delays = |event: &Event| self.clock.cost(event).0 > 0;
        let limit = latest + (self.arrived - self.ready);
        if !can_pause && (delays(&event) || event.motion_end() > limit) {
            let start = self.clock.service_window(&event, latest)?;
            event.end += start - event.start;
            event.start = start;
            if delays(&event) {
                return None;
            }
        }
        if self.blocks_archive(&event)
            || (!can_pause && self.blocks_resize(&event, limit))
        {
            return None;
        }
        if event.cache_bytes() > remaining {
            return None;
        }
        if event.start != self.arrived && !can_pause {
            return Some(Opportunity {
                step: None,
                retry: event.start,
                retry_error: hold::area_error(&event.sequence.after, counts)
                    .map_or(0.0, |error| error.fraction),
            });
        }
        #[cfg(test)]
        {
            event.independent = true;
        }
        Some(Opportunity {
            retry: event.end,
            step: Some(event),
            retry_error: 0.0,
        })
    }

    fn blocks_resize(&self, event: &Event, limit: usize) -> bool {
        if self.space.motion.max_reorder_lag == u32::MAX {
            return false;
        }
        if event.end > limit {
            return true;
        }
        // A partial move can leave a share change pending until the retry.
        let landing = event.start + event.sequence.ticks;
        let resized = event.end + self.space.motion.speed.ticks(Move::Resize);
        event.sequence.after != *self.target
            && self
                .clock
                .next_service(landing)
                .is_some_and(|due| due < resized)
    }

    fn can_pause(&self, event: &Event, debt: &Debt) -> bool {
        if debt.forecast.is_empty() {
            return false;
        }
        let (delay, completed) = self.clock.cost(event);
        delay > 0
            && delay <= self.space.motion.pause_ticks
            && debt.forecast.corrects(
                &event.sequence,
                self.clock.displayed(),
                completed,
                self.space.motion,
            )
    }

    fn opportunity(
        &self,
        counts: &[f32],
        birth_ranks: Option<&[f32]>,
        latest: usize,
        budget: Budget,
        debt: &mut Debt,
    ) -> Option<(Option<Event>, usize)> {
        let cached = debt.ranked.as_ref().map_or(0, |event| event.cache_bytes());
        let held = self.mandatory(counts, cached, birth_ranks)?;
        let keeps_members = held.sequence.before.same_membership(&held.sequence.after);
        let (event, retry) = if !keeps_members || self.layout > self.arrived {
            let retry = self.layout.max(held.end);
            (held, retry)
        } else {
            let remaining = self.remaining.saturating_sub(cached + held.cache_bytes());
            let choice = self
                .recut(&held.sequence.after, counts, latest, remaining, debt)
                .or_else(|| {
                    self.independent_move(
                        &held.sequence.after,
                        counts,
                        latest,
                        budget,
                        remaining,
                        debt,
                    )
                });
            if let Some(choice) = choice {
                debt.check_starts |= choice.step.is_some();
                (choice.step.unwrap_or(held), choice.retry)
            } else {
                // A move a busy tile blocks can start once that tile's casts land.
                let released = self
                    .clock
                    .visit_released(self.arrived)
                    .map(|tick| self.ready + tick.saturating_sub(self.arrived));
                let retry = debt
                    .forecast
                    .next_overdue(self.current, self.clock, self.space.motion)
                    .into_iter()
                    .chain(released)
                    .fold(latest, usize::min);
                (held, self.arrived + retry.saturating_sub(self.ready).max(1))
            }
        };
        let changed = event.sequence.before != event.sequence.after;
        if changed {
            debt.ranked = None;
        }
        Some((
            changed.then_some(event),
            self.ready + retry.saturating_sub(self.arrived),
        ))
    }

    fn defer(&self, event: &mut Option<Event>, debt: &mut Debt, mandatory: Event) {
        if mandatory.sequence.after != *self.current {
            *event = Some(mandatory);
            return;
        }
        let available = self.remaining.saturating_sub(
            self.clock.record_growth_bytes() + mandatory.sequence.heap_bytes(),
        );
        debt.ranked = event
            .take()
            .filter(|ranked| ranked.cache_bytes() <= available)
            .map(Box::new);
    }

    pub fn choose(
        &self,
        event: &mut Option<Event>,
        debt: &mut Debt,
        counts: &[f32],
        next: Option<usize>,
        since: Option<usize>,
        next_change: Option<usize>,
    ) -> Option<usize> {
        debt.settled_at = None;
        let discretionary = event.as_ref().is_some_and(|event| {
            !event.sequence.resizes_in_place() && !event.sequence.closes_in_place()
        });
        if since.is_none() && !discretionary {
            return None;
        }
        let age = since.map_or(0, |since| self.clock.displayed().saturating_sub(since));
        let deadline = since.and_then(|since| {
            self.clock
                .deadline(since, self.space.motion.max_reorder_lag as usize)
        });
        let mut retry = None;
        let decision = match event.as_ref() {
            Some(ranked) if ranked.sequence.after.columns == self.target.columns => {
                if deadline.is_some_and(|tick| self.ready >= tick) {
                    Decision::Forced
                } else if self.can_pause(ranked, debt) && !self.blocks_archive(ranked) {
                    Decision::Routine
                } else if let Some(mandatory) =
                    self.mandatory(counts, ranked.sequence.heap_bytes(), None)
                {
                    let blocking_end = if self.space.motion.max_reorder_lag == u32::MAX
                    {
                        ranked.motion_end()
                    } else {
                        ranked.end
                    };
                    retry = self
                        .clock
                        .retry_after_conflict(
                            self.events,
                            ranked,
                            &mandatory,
                            next,
                            blocking_end,
                        )
                        .or_else(|| next.filter(|_| self.blocks_archive(ranked)));
                    if retry.is_some() {
                        self.defer(event, debt, mandatory);
                    }
                    Decision::Routine
                } else {
                    Decision::Routine
                }
            }
            _ => {
                retry = next_change
                    .into_iter()
                    .chain(deadline.filter(|tick| *tick > self.ready))
                    .min();
                Decision::BoundedSearchMiss
            }
        };
        if let Some((name, limit)) = decision.diagnostic() {
            eprintln!(
                "tile pacing event={} age={age} decision={name} limit={limit}",
                self.ready
            );
        }
        if let Some(retry) = retry {
            Some(
                deadline
                    .filter(|tick| *tick > self.ready)
                    .map_or(retry, |tick| retry.min(tick)),
            )
        } else {
            debt.settled_at = event
                .as_ref()
                .map(|event| event.start + event.sequence.ticks);
            None
        }
    }
}

enum Decision {
    Routine,
    Forced,
    BoundedSearchMiss,
}

impl Decision {
    fn diagnostic(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Routine => None,
            Self::Forced => Some(("forced", "max_reorder_lag")),
            Self::BoundedSearchMiss => {
                Some(("bounded_search_miss", "ranked_route_work"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::endpoint;
    use super::{
        Attempt, Budget, Clock, Debt, Decision, Layout, Opportunity, Slots, Space,
    };
    use crate::tile_planner::{MotionSpeed, Service, Services, Timeline};

    fn during_casts<const N: usize>(
        opening: [f32; N],
        next: [f32; N],
        busy: &[usize],
        latest: usize,
    ) -> Option<Opportunity> {
        during_casts_at_lag(u32::MAX, opening, next, busy, latest)
    }

    fn during_casts_at_lag<const N: usize>(
        lag: u32,
        opening: [f32; N],
        next: [f32; N],
        busy: &[usize],
        latest: usize,
    ) -> Option<Opportunity> {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = lag;
        attempt(space, opening, next, busy, |attempt| {
            let held = super::hold::layouts(
                attempt.current,
                attempt.target,
                &[],
                space,
                Some(&next),
                None,
            );
            attempt.independent_move(
                &held[0],
                &next,
                latest,
                Budget::default(),
                attempt.remaining,
                &Debt::new(N),
            )
        })
    }

    fn attempt<const N: usize, T>(
        space: Space,
        opening: [f32; N],
        next: [f32; N],
        busy: &[usize],
        run: impl FnOnce(&Attempt) -> T,
    ) -> T {
        let commits: Vec<_> = busy
            .iter()
            .map(|&repository| Service {
                tick: repository + 1,
                repository,
            })
            .collect();
        during_services(space, opening, next, &commits, run)
    }

    fn during_services<const N: usize, T>(
        space: Space,
        opening: [f32; N],
        next: [f32; N],
        commits: &[Service],
        run: impl FnOnce(&Attempt) -> T,
    ) -> T {
        let current = endpoint::select(space, &opening, &[true; N], &Layout::default());
        let target = endpoint::select(space, &next, &[true; N], &current);
        let mut clock = Clock::new(
            Timeline {
                live_items: &[],
                births: &[(0, 0); N],
                archives: &[None; N],
            },
            Services {
                commits,
                lifetime: 100,
                flight: 100,
            },
        );
        let arrived = clock.advance(20, &[]);
        run(&Attempt {
            current: &current,
            target: &target,
            space,
            clock: &clock,
            events: &[],
            archives: &[None; N],
            horizon: 0,
            ready: 20,
            arrived,
            layout: 20,
            remaining: 128 << 20,
        })
    }

    fn columns(layout: &Layout) -> Vec<Vec<usize>> {
        Slots::from_layout(layout).0
    }

    /// Asserts that nothing starts before the better move that can start at `retry`.
    fn assert_waits(choice: Option<Opportunity>, retry: usize) {
        let choice = choice.unwrap();
        assert!(choice.step.is_none());
        assert_eq!(choice.retry, retry);
    }

    #[test]
    fn two_idle_tiles_wait_for_six_busy_ones_that_must_move_further() {
        let opening = [30.0, 29.0, 28.0, 27.0, 26.0, 25.0, 24.0, 23.0];
        let mut next = opening;
        next.reverse();
        let choice = during_casts(opening, next, &[0, 1, 2, 5, 6, 7], 1000);
        assert_waits(choice, 108);
    }

    const TWO_PAIRS: [f32; 4] = [13.0, 12.0, 11.0, 10.0];
    const SHIFT_RIGHT: [f32; 4] = [20.0, 1.0, 8.0, 2.0];

    #[test]
    fn a_tile_leaves_a_crowded_column_past_a_busy_neighbour() {
        for (next, busy) in [(SHIFT_RIGHT, 0), ([20.0, 8.0, 1.0, 2.0], 3)] {
            let choice = during_casts(TWO_PAIRS, next, &[busy], 100).unwrap();
            let event = choice.step.unwrap();
            assert_eq!(event.start, 20);
            assert_eq!(columns(&event.sequence.after), [vec![0], vec![1, 2, 3]]);
        }
    }

    /// The ends of every single move from `attempt`, with and without new shares.
    fn single_move_ends(attempt: &Attempt, counts: &[f32]) -> Vec<usize> {
        let present = Slots::from_layout(attempt.current);
        let goal = Slots::from_layout(attempt.target);
        let (memory, debt) = (attempt.remaining, Debt::new(counts.len()));
        present
            .discretionary_actions(&goal, attempt.current)
            .into_iter()
            .flat_map(|action| [(action, true), (action, false)])
            .filter_map(|(action, resized)| {
                attempt.single_move(action, counts, resized, 2000, memory, &debt)
            })
            .filter_map(|choice| Some(choice.step?.end))
            .collect()
    }

    #[test]
    fn no_move_ends_before_its_bound_at_any_speed_or_hold() {
        let next = [2.0, 4.0, 3.0, 5.0];
        for (speed, hold) in [(1.0, 180), (4.0, 180), (0.25, 45), (4.0, 600), (4.0, 0)]
        {
            let mut space = Space::new(4.0, 1.0);
            space.motion.max_reorder_lag = u32::MAX;
            space.motion.speed = MotionSpeed(speed);
            space.motion.order_hold_ticks = hold;
            attempt(space, TWO_PAIRS, next, &[0], |attempt| {
                let bound = attempt.first_end(&Slots::from_layout(attempt.current));
                assert_eq!(bound, attempt.layout + hold);
                let first = single_move_ends(attempt, &next).into_iter().min();
                assert!(first.unwrap() >= bound);
            });
        }
    }

    #[test]
    fn renaming_an_empty_column_can_end_before_a_full_hold() {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let hold = space.motion.order_hold_ticks;
        attempt(space, [2.0, 1.0], [1.0, 2.0], &[], |attempt| {
            let mut current = attempt.current.clone();
            super::Builder::columns(&mut current, &[vec![0], vec![], vec![1]]);
            let still =
                super::Sequence::new(current.clone(), current.clone(), Vec::new());
            let previous = [super::Event::scheduled(0, 0, 0, still, None, hold)];
            let attempt = Attempt {
                current: &current,
                events: &previous,
                layout: hold,
                ..*attempt
            };
            let bound = attempt.first_end(&Slots::from_layout(&current));
            let first = single_move_ends(&attempt, &[1.0, 2.0]).into_iter().min();
            assert!((bound..hold + hold).contains(&first.unwrap()));
        });
    }

    const CROWDED: [f32; 10] = [16., 2., 3., 13., 8., 13., 13., 3., 2., 2.];

    #[test]
    fn a_transfer_retries_when_its_cast_lands_before_the_rank_move() {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        let commits =
            [(4, 7), (18, 3)].map(|(tick, repository)| Service { tick, repository });
        during_services(space, [10.; 10], CROWDED, &commits, |attempt| {
            let (_, retry) = attempt
                .opportunity(&CROWDED, None, 200, Budget::default(), &mut Debt::new(10))
                .unwrap();
            assert_eq!(retry, 104);
        });
    }

    #[test]
    fn a_tiny_area_gain_leaves_the_rank_move_first() {
        let space = Space::new(4.0, 1.0);
        assert!(!super::more_relief(0.196, 0.1959, space));
        assert!(super::more_relief(0.196, 0.1053, space));
    }

    #[test]
    fn a_transfer_frees_space_before_a_large_tile_climbs() {
        let mut space = Space::new(4.0, 1.0);
        space.motion.max_reorder_lag = u32::MAX;
        // A cast on tile 3 blocks the climb, while a cast on tile 7 blocks the transfer.
        for (busy, latest) in [(0, 100), (3, 200), (7, 100)] {
            attempt(space, [10.; 10], CROWDED, &[busy], |attempt| {
                let held = super::hold::layouts(
                    attempt.current,
                    attempt.target,
                    &[],
                    space,
                    Some(&CROWDED),
                    None,
                );
                let attempt = Attempt {
                    current: &held[0],
                    ..*attempt
                };
                let (choice, _) = attempt
                    .opportunity(
                        &CROWDED,
                        None,
                        latest,
                        Budget::default(),
                        &mut Debt::new(10),
                    )
                    .unwrap();
                let step = choice.unwrap();
                step.sequence.audit(space);
                assert_eq!(attempt.clock.cost(&step).0, 0);
                assert_eq!(step.start, attempt.arrived);
                let after = &step.sequence.after;
                if busy == 7 {
                    assert_eq!(columns(after)[1], [4, 5, 6, 7]);
                } else {
                    assert_eq!(
                        columns(after),
                        [vec![0, 1, 2, 3], vec![4, 5, 6], vec![7, 8, 9]]
                    );
                    assert_eq!(step.sequence.ticks, 48);
                }
            });
        }
    }

    #[test]
    fn a_large_tile_climbs_its_column_before_a_smaller_one_leaves_another() {
        let next = [13.0, 10.0, 11.0, 12.0];
        let choice = during_casts(TWO_PAIRS, next, &[0], 100).unwrap();
        let after = choice.step.unwrap().sequence.after;
        assert_eq!(columns(&after), [[0, 1], [3, 2]]);
    }

    /// The swap alone could start now, but its hold would delay the same swap landing in
    /// resized cells, which needs the busy first tile.
    #[test]
    fn a_swap_waits_to_land_in_its_resized_cells_at_finite_lag() {
        let next = [20.0, 12.0, 13.0, 13.0];
        let choice = during_casts_at_lag(100, TWO_PAIRS, next, &[0], 400);
        assert_waits(choice, 101);
    }

    #[test]
    fn a_small_tile_cannot_push_the_largest_down_the_ranks() {
        let next = [8.0, 20.0, 2.0, 1.0];
        assert!(during_casts(TWO_PAIRS, next, &[1], 100).is_none());
    }

    #[test]
    fn a_longer_window_lands_the_tile_in_its_final_row() {
        let choice = during_casts(TWO_PAIRS, SHIFT_RIGHT, &[0], 1000).unwrap();
        let event = choice.step.unwrap();
        assert_eq!(event.start, 20);
        assert_eq!(columns(&event.sequence.after), [vec![0], vec![2, 3, 1]]);
    }

    #[test]
    fn touching_heads_swap_across_the_seam_while_the_snake_turn_is_busy() {
        let next = [12.0, 11.0, 10.0, 13.0];
        let choice = during_casts(TWO_PAIRS, next, &[1, 2], 100).unwrap();
        let event = choice.step.unwrap();
        assert_eq!((event.start, event.sequence.ticks), (20, 80));
        assert_eq!(
            event.sequence.after.order().collect::<Vec<_>>(),
            [3, 1, 2, 0]
        );
    }

    #[test]
    fn a_row_swap_waits_for_the_largest_tiles_column_move() {
        let next = [2.0, 4.0, 3.0, 5.0];
        assert_waits(during_casts(TWO_PAIRS, next, &[0, 1], 230), 101);
    }

    #[test]
    fn only_forced_and_bounded_search_decisions_have_diagnostics() {
        assert_eq!(Decision::Routine.diagnostic(), None);
        assert_eq!(
            Decision::Forced.diagnostic(),
            Some(("forced", "max_reorder_lag"))
        );
        assert_eq!(
            Decision::BoundedSearchMiss.diagnostic(),
            Some(("bounded_search_miss", "ranked_route_work"))
        );
    }
}
