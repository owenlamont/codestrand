use super::super::{
    columns::Column,
    search::{Plan, constructive::held_route},
};
use super::{
    Event, Layout, Sequence, Space, after_archive_fade, clock::Clock, geometry_is_legal,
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

pub(super) struct Debt {
    first_commit: Vec<Option<usize>>,
    settled_at: Option<usize>,
    /// One rejected route for this program, whose space, speed and limits are fixed.
    ranked: Option<Box<Event>>,
}

impl Debt {
    pub fn new(repositories: usize) -> Self {
        Self {
            first_commit: vec![None; repositories],
            settled_at: None,
            ranked: None,
        }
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

fn ranks(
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
        let mut before = self.current.clone();
        before.allow_title_gap |= target.allow_title_gap;
        let sequence = Sequence::grouped(before, target, plan.motions, plan.groups);
        self.schedule_sequence(sequence, birth, plan.primitives)
    }

    fn schedule_sequence(
        &self,
        sequence: Sequence,
        birth: Option<usize>,
        primitives: usize,
    ) -> Event {
        let concurrent_resize = self.space.motion.max_reorder_lag == u32::MAX
            && sequence.resizes_in_place();
        let previous = self.events.last();
        // A held order can resize while its next exchange is still barred.
        let earliest = previous
            .filter(|event| concurrent_resize && self.layout == event.end)
            .map_or(self.layout, |event| {
                self.arrived.max(event.start + event.sequence.ticks)
            });
        let start = after_archive_fade(
            &sequence,
            previous,
            self.clock.drain(&sequence, earliest),
        );
        let mut event = Event::scheduled(
            self.ready,
            self.arrived,
            start,
            sequence,
            birth,
            primitives,
        );
        event.concurrent_resize = concurrent_resize;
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

    fn mandatory(&self, counts: &[f32], retained: u128) -> Option<Event> {
        let (held, plan) = held_route(
            self.current,
            self.target,
            self.space,
            self.remaining.saturating_sub(retained),
            Some(counts),
        )
        .ok()?;
        if !geometry_is_legal(&held)
            || (held.allow_title_gap && !self.target.allow_title_gap)
        {
            return None;
        }
        Some(self.schedule(plan, held, None))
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
                } else if let Some(mandatory) =
                    self.mandatory(counts, ranked.sequence.heap_bytes())
                {
                    retry = self.clock.retry_after_conflict(
                        self.events,
                        ranked,
                        &mandatory,
                        next,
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
