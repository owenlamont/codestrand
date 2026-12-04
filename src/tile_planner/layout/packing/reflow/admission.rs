use super::super::{
    columns::Column,
    search::{Plan, constructive::held_route},
};
use super::{
    Event, Layout, Sequence, Space, after_archive_fade, clock::Clock,
    coverage_compatible, geometry_is_legal,
};

pub(super) struct Attempt<'a, 'services> {
    pub current: &'a Layout,
    pub target: &'a Layout,
    pub space: Space,
    pub clock: &'a Clock<'services>,
    pub events: &'a [Event],
    pub changed: usize,
    pub ready: usize,
    pub arrived: usize,
    pub layout: usize,
    pub remaining: u128,
}

pub(super) struct Debt {
    first_commit: Vec<Option<usize>>,
    settled_at: Option<usize>,
}

impl Debt {
    pub fn new(repositories: usize) -> Self {
        Self {
            first_commit: vec![None; repositories],
            settled_at: None,
        }
    }

    pub fn advance(&mut self, arrived: usize) {
        if self.settled_at.is_some_and(|end| end <= arrived) {
            self.first_commit.fill(None);
            self.settled_at = None;
        }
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
        let start = after_archive_fade(
            &sequence,
            self.events.last(),
            self.clock.drain(&sequence, self.layout),
        );
        Event::scheduled(
            self.ready,
            self.arrived,
            start,
            sequence,
            birth,
            plan.primitives,
        )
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
            || !coverage_compatible(&held, self.target, counts)
        {
            return None;
        }
        Some(self.schedule(plan, held, None))
    }

    fn oldest(
        &self,
        debt: &mut [Option<usize>],
        desired: &[Option<usize>],
    ) -> Option<usize> {
        let survivors = self
            .current
            .columns
            .iter()
            .flat_map(Column::members)
            .filter(|&id| self.target.tiles[id].is_some());
        let arriving = self
            .target
            .columns
            .iter()
            .flat_map(Column::members)
            .filter(|&id| self.current.tiles[id].is_none());
        let kept = ranks(survivors.chain(arriving), self.current.tiles.len());
        let mut oldest = None;
        for ((since, rank), wanted) in debt.iter_mut().zip(kept).zip(desired) {
            if rank.is_some() && wanted.is_some() && rank != *wanted {
                let since =
                    *since.get_or_insert_with(|| self.clock.through(self.changed));
                oldest = Some(oldest.map_or(since, |old: usize| old.min(since)));
            } else {
                *since = None;
            }
        }
        oldest
    }

    pub fn choose(
        &self,
        event: &mut Option<Event>,
        debt: &mut Debt,
        counts: &[f32],
        next: Option<usize>,
        source_end: usize,
    ) -> Option<usize> {
        let desired = ranks(
            self.target.columns.iter().flat_map(Column::members),
            self.target.tiles.len(),
        );
        let since = self.oldest(&mut debt.first_commit, &desired);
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
        let age = since.map_or(0, |since| {
            self.clock.due_commits(self.ready).saturating_sub(since)
        });
        let deadline = since
            .and_then(|since| {
                self.clock
                    .deadline(since, self.space.motion.max_reorder_lag as usize)
            })
            .unwrap_or(source_end);
        let mut retry = None;
        let decision = match event.as_ref() {
            Some(ranked) if ranked.sequence.after.columns == self.target.columns => {
                if self.ready >= deadline {
                    "forced"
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
                        *event = (mandatory.sequence.after != *self.current)
                            .then_some(mandatory);
                        "deferred"
                    } else {
                        "admitted"
                    }
                } else {
                    "required"
                }
            }
            _ => {
                retry = self.clock.next_commit(self.ready).or(Some(source_end));
                "bounded_search_miss"
            }
        };
        eprintln!(
            "tile pacing event={} age={age} decision={decision}",
            self.ready
        );
        if let Some(retry) = retry.filter(|_| self.ready < source_end) {
            Some(
                if deadline > self.ready {
                    retry.min(deadline)
                } else {
                    retry
                }
                .min(source_end),
            )
        } else {
            debt.settled_at = event
                .as_ref()
                .map(|event| event.start + event.sequence.ticks);
            None
        }
    }
}
