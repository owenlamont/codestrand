use super::super::{
    columns::Column,
    construct::Builder,
    search::{Budget, Plan, builder_bytes, constructive::held_route},
    successors,
    topology::{Action, Slots},
};
use super::{
    CastPolicy, Event, Layout, Sequence, Space, after_archive_fade, clock::Clock,
    geometry_is_legal,
};

pub(super) struct Attempt<'a, 'services> {
    pub current: &'a Layout,
    pub target: &'a Layout,
    pub space: Space,
    pub clock: &'a Clock<'services>,
    pub events: &'a [Event],
    pub ready: usize,
    pub arrived: usize,
    pub layout: usize,
    pub remaining: u128,
}

#[cfg(test)]
thread_local! {
    static LIFECYCLE_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    pub counts_at: usize,
    pub forecast_at: usize,
    pub source_end: usize,
    pub next_layout: Option<usize>,
    pub next_change: Option<usize>,
}

pub(super) struct Debt {
    pub forecast: super::overdue::Forecast,
    first_commit: Vec<Option<usize>>,
    settled_at: Option<usize>,
    /// One rejected route for this program, whose space, speed and limits are fixed.
    ranked: Option<Box<Event>>,
    pub search: super::super::search::SearchCost,
}

impl Debt {
    pub fn new(repositories: usize) -> Self {
        Self {
            forecast: super::overdue::Forecast::default(),
            first_commit: vec![None; repositories],
            settled_at: None,
            ranked: None,
            search: super::super::search::SearchCost::default(),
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
        self.schedule_sequence(sequence, birth, plan.primitives)
    }

    fn schedule_sequence(
        &self,
        sequence: Sequence,
        birth: Option<usize>,
        primitives: usize,
    ) -> Event {
        let casts = if self.space.motion.max_reorder_lag != u32::MAX {
            CastPolicy::Reserve
        } else if sequence.resizes_in_place() {
            CastPolicy::ResizeInPlace
        } else if sequence.closes_in_place() {
            CastPolicy::ArchiveInPlace
        } else {
            CastPolicy::Reserve
        };
        let previous = self.events.last();
        // A held order can resize while its next exchange is still barred.
        let earliest = previous
            .filter(|event| {
                casts == CastPolicy::ResizeInPlace && self.layout == event.end
            })
            .map_or(self.layout, |event| {
                self.arrived.max(event.start + event.sequence.ticks)
            });
        let start = after_archive_fade(
            &sequence,
            previous,
            self.clock
                .drain(&sequence, earliest, casts == CastPolicy::ArchiveInPlace),
        );
        let mut event = Event::scheduled(
            self.ready,
            self.arrived,
            start,
            sequence,
            birth,
            primitives,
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
        Some(self.schedule_sequence(
            event.sequence,
            birth,
            usize::from(event.holds_order),
        ))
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
        #[cfg(test)]
        if LIFECYCLE_ONLY.get() {
            let arriving = lag == u32::MAX
                && self
                    .target
                    .tiles
                    .iter()
                    .zip(&self.current.tiles)
                    .any(|(after, before)| after.is_some() && before.is_none());
            let ranks = arriving.then(|| counts(window.forecast_at));
            let cached = debt.ranked.as_ref().map_or(0, |event| event.cache_bytes());
            if let Some(held) =
                self.mandatory(&current_counts, cached, ranks.as_deref())
            {
                let changed = held.sequence.before != held.sequence.after;
                return Ok((changed.then_some(held), None));
            }
        }
        let deadline = since.and_then(|since| self.clock.deadline(since, lag as usize));
        if since.is_some()
            && deadline.is_none_or(|tick| self.ready < tick)
            && self.ready < window.source_end
            && self.clock.next_service(self.arrived).is_some()
        {
            let arriving = lag == u32::MAX
                && self
                    .target
                    .tiles
                    .iter()
                    .zip(&self.current.tiles)
                    .any(|(after, before)| after.is_some() && before.is_none());
            let ranks = arriving.then(|| counts(window.forecast_at));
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
                return Ok((
                    event,
                    (retry > self.ready)
                        .then_some(retry.min(window.source_end))
                        .into_iter()
                        .chain(deadline)
                        .min(),
                ));
            }
        }
        let mut ranked = self.ranked(debt, birth, memory, budget)?;
        let retry = self.choose(
            &mut ranked,
            debt,
            &current_counts,
            window.next_layout,
            since,
            window.next_change,
        );
        Ok((ranked, retry))
    }

    /// The first discretionary move that brings the layout closer to the target and can
    /// start without delaying any commit: the whole route first, which batches disjoint
    /// moves, then single actions, best first.
    fn independent_move(
        &self,
        latest: usize,
        budget: Budget,
        remaining: u128,
        debt: &Debt,
    ) -> Option<(Event, bool)> {
        // Improving the route would spend the whole planning budget on each attempt.
        if let Some(plan) = super::super::search::constructive_route(
            self.current,
            self.target,
            self.space,
            remaining,
        ) && let Some(admitted) = self.admit(
            self.schedule(plan, self.target.clone(), None),
            latest,
            remaining,
            debt,
        ) {
            return Some(admitted);
        }
        let goal = Slots::from_layout(self.target);
        let present = Slots::from_layout(self.current);
        let disorder = present.disorder(&goal);
        let mut candidates: Vec<_> = present
            .actions(&goal)
            .into_iter()
            .filter(|action| action.is_discretionary())
            .filter_map(|action| {
                let after = present.apply(action).disorder(&goal);
                (after < disorder).then_some((after, vec![action]))
            })
            .collect();
        // A column opens only by a tile moving into it, so the opening rides with that move.
        if goal.0.len() > present.0.len() {
            let opened = present.apply(Action::Open);
            let last = present.0.len();
            candidates.extend(opened.actions(&goal).into_iter().filter_map(|action| {
                let into_last = matches!(
                    action,
                    Action::Transfer { destination, .. }
                        | Action::AlignedTransfer { destination, .. }
                        if destination == last
                );
                let after = opened.apply(action).disorder(&goal);
                (into_last && after < disorder)
                    .then_some((after, vec![Action::Open, action]))
            }));
        }
        candidates.sort_unstable();
        for (_, actions) in candidates {
            if budget
                .deadline
                .is_some_and(|limit| std::time::Instant::now() >= limit)
            {
                eprintln!(
                    "tile pacing event={} decision=defer-independent-move limit=planning-time",
                    self.ready
                );
                break;
            }
            let Some(step) = actions
                .iter()
                .try_fold(None, |step: Option<Builder>, &action| {
                    let from = step.as_ref().map_or(self.current, |step| &step.current);
                    let mut next =
                        successors::construct(from, self.target, self.space, action)?;
                    if let Some(step) = step {
                        next.moves.splice(0..0, step.moves);
                    }
                    Some(Some(next))
                })
                .flatten()
            else {
                continue;
            };
            if builder_bytes(&step) > remaining || !geometry_is_legal(&step.current) {
                continue;
            }
            let sequence =
                Sequence::new(self.current.clone(), step.current, step.moves);
            let event = self.schedule_sequence(sequence, None, 1);
            if let Some(admitted) = self.admit(event, latest, remaining, debt) {
                return Some(admitted);
            }
        }
        None
    }

    /// `event` moved to start when it delays no commit, at once or else behind an
    /// unrelated cast; `None` when no such start fits or its cache would not.
    fn admit(
        &self,
        mut event: Event,
        latest: usize,
        remaining: u128,
        debt: &Debt,
    ) -> Option<(Event, bool)> {
        let can_pause = self.can_pause(&event, debt);
        let delays = |event: &Event| self.clock.cost(event).0 > 0;
        if !can_pause
            && (delays(&event)
                || event.start + event.sequence.ticks
                    > latest + (self.arrived - self.ready))
        {
            let start =
                self.clock
                    .service_window(event.start, &event.sequence, latest)?;
            event.end += start - event.start;
            event.start = start;
            if delays(&event) {
                return None;
            }
        }
        if event.cache_bytes() > remaining {
            return None;
        }
        #[cfg(test)]
        {
            event.independent = true;
        }
        Some((event, can_pause))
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
            match self.independent_move(latest, budget, remaining, debt) {
                Some((step, can_pause)) if step.start == self.arrived || can_pause => {
                    let end = step.end;
                    (step, end)
                }
                Some((step, _)) => (held, step.start),
                None => {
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
            event.sequence.motions.iter().any(|motion| {
                !matches!(
                    motion.motion,
                    super::super::construct::Motion::Resize { .. }
                )
            })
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
                } else if self.can_pause(ranked, debt) {
                    Decision::Routine
                } else if let Some(mandatory) =
                    self.mandatory(counts, ranked.sequence.heap_bytes(), None)
                {
                    retry = self.clock.retry_after_conflict(
                        self.events,
                        ranked,
                        &mandatory,
                        next,
                        if self.space.motion.max_reorder_lag == u32::MAX {
                            ranked.start + ranked.sequence.ticks
                        } else {
                            ranked.end
                        },
                    );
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
    use super::Decision;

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
