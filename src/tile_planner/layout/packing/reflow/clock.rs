use std::borrow::Cow;

use super::{Event, Sequence};
use crate::tile_planner::{Pacing, Service, Services, Timeline};

pub(super) struct Clock<'a> {
    services: Cow<'a, [Service]>,
    cursor: usize,
    lifetime: usize,
    padding: usize,
    landings: Vec<usize>,
    pauses: Vec<(usize, usize, usize)>,
    scheduled: Vec<usize>,
}

impl<'a> Clock<'a> {
    pub fn new(timeline: Timeline<'_>, services: Services<'a>) -> Self {
        let commits = if services.commits.is_empty() {
            Cow::Owned(
                timeline
                    .live_files
                    .windows(2)
                    .enumerate()
                    .flat_map(|(tick, rows)| {
                        rows[0].iter().zip(&rows[1]).enumerate().filter_map(
                            move |(repository, (a, b))| {
                                (a.to_bits() != b.to_bits()).then_some(Service {
                                    tick: tick + 1,
                                    repository,
                                })
                            },
                        )
                    })
                    .collect(),
            )
        } else {
            Cow::Borrowed(services.commits)
        };
        Self {
            services: commits,
            cursor: 0,
            lifetime: services.lifetime,
            padding: 0,
            landings: vec![0; timeline.births.len()],
            pauses: Vec::new(),
            scheduled: Vec::new(),
        }
    }

    fn pause(&mut self, source: usize, start: usize, end: usize) {
        if start >= end {
            return;
        }
        if let Some(last) = self.pauses.last_mut().filter(|last| last.0 == source) {
            last.2 = end;
        } else {
            self.pauses.push((source, start, end));
        }
        self.padding += end - start;
    }

    fn settled(
        events: &[Event],
        candidate: Option<&Event>,
        repository: usize,
        arrival: usize,
    ) -> usize {
        let first = events
            .partition_point(|event| event.start + event.sequence.ticks <= arrival);
        events[first..]
            .iter()
            .chain(candidate)
            .filter_map(|event| event.service_ready(repository))
            .fold(arrival, usize::max)
    }

    pub fn through(&self, tick: usize) -> usize {
        self.services
            .partition_point(|service| service.tick <= tick)
    }

    pub fn deadline(&self, since: usize, lag: usize) -> Option<usize> {
        self.services
            .get(since.saturating_add(lag).checked_sub(1)?)
            .map(|service| service.tick)
    }

    pub fn next_commit(&self, after: usize) -> Option<usize> {
        let remaining = &self.services[self.cursor..];
        remaining
            .get(remaining.partition_point(|service| service.tick <= after))
            .map(|service| service.tick)
    }

    pub fn due_commits(&self, tick: usize) -> usize {
        self.cursor
            + self.services[self.cursor..]
                .partition_point(|service| service.tick == tick)
    }

    pub fn retry_after_conflict(
        &self,
        events: &[Event],
        ranked: &Event,
        mandatory: &Event,
        next_event: Option<usize>,
    ) -> Option<usize> {
        let mut ranked_padding = self.padding;
        let mut held_padding = self.padding;
        for service in &self.services[self.cursor..] {
            let early = service.tick + ranked_padding.min(held_padding);
            if early >= ranked.end.max(mandatory.end) {
                break;
            }
            let arrival = service.tick + ranked_padding;
            let baseline = service.tick + held_padding;
            let served =
                Self::settled(events, Some(ranked), service.repository, arrival);
            let held =
                Self::settled(events, Some(mandatory), service.repository, baseline);
            if served > held {
                return Some(service.tick.saturating_add(1));
            }
            ranked_padding += served - arrival;
            held_padding += held - baseline;
        }
        next_event.filter(|tick| ranked.end > (tick + self.padding).max(mandatory.end))
    }

    pub fn advance(&mut self, source: usize, events: &[Event]) -> usize {
        while let Some(&service) = self
            .services
            .get(self.cursor)
            .filter(|service| service.tick < source)
        {
            let arrival = service.tick + self.padding;
            let settled = Self::settled(events, None, service.repository, arrival);
            self.pause(service.tick, arrival, settled);
            self.landings[service.repository] = settled + self.lifetime;
            self.scheduled.push(settled);
            self.cursor += 1;
        }
        source + self.padding
    }

    pub fn drain(&self, sequence: &Sequence, earliest: usize) -> usize {
        if sequence.resizes_in_place() {
            return earliest;
        }
        sequence
            .motions
            .iter()
            .flat_map(|motion| &motion.members)
            .map(|&id| self.landings[id])
            .max()
            .unwrap_or(earliest)
            .max(earliest)
    }

    pub fn finish(mut self, source_end: usize, events: &[Event]) -> Pacing {
        self.advance(source_end + 1, events);
        let end = source_end + self.padding;
        let settled = events.last().map_or(end, |event| event.end.max(end));
        self.pause(source_end, end, settled);
        Pacing::new(self.pauses.into_iter()).with_services(self.scheduled)
    }

    /// Reserve room for remaining service and pause records while keeping a retry route.
    pub fn record_growth_bytes(&self) -> u128 {
        let capacity = self
            .services
            .len()
            .saturating_add(1)
            .max(4)
            .next_power_of_two();
        ((capacity.saturating_sub(self.pauses.capacity()) as u128) * 3
            + capacity.saturating_sub(self.scheduled.capacity()) as u128)
            * std::mem::size_of::<usize>() as u128
    }

    pub fn retained_bytes(&self) -> u128 {
        let services = match &self.services {
            Cow::Owned(services) => super::super::buffer_bytes(services),
            Cow::Borrowed(_) => 0,
        };
        services
            + super::super::buffer_bytes(&self.landings)
            + super::super::buffer_bytes(&self.pauses)
            + super::super::buffer_bytes(&self.scheduled)
    }
}
