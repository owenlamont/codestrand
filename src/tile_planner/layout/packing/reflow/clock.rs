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

    pub fn advance(&mut self, source: usize, events: &[Event]) -> usize {
        while let Some(&service) = self
            .services
            .get(self.cursor)
            .filter(|service| service.tick < source)
        {
            let arrival = service.tick + self.padding;
            let first = events
                .partition_point(|event| event.start + event.sequence.ticks <= arrival);
            let settled = events[first..]
                .iter()
                .flat_map(|event| {
                    event
                        .sequence
                        .motions
                        .iter()
                        .filter(|motion| {
                            motion
                                .members
                                .binary_search(&service.repository)
                                .is_ok_and(|local| motion.keeps(local))
                        })
                        .map(|motion| event.start + motion.end)
                        .chain(
                            event
                                .birth_intervals()
                                .filter(|&(id, ..)| id == service.repository)
                                .map(|(.., end)| end),
                        )
                })
                .max()
                .unwrap_or(arrival)
                .max(arrival);
            self.pause(service.tick, arrival, settled);
            self.landings[service.repository] = settled + self.lifetime;
            self.scheduled.push(settled);
            self.cursor += 1;
        }
        source + self.padding
    }

    pub fn drain(&self, sequence: &Sequence, earliest: usize) -> usize {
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
