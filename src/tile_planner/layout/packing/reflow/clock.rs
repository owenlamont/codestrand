use std::borrow::Cow;

use super::{Event, Sequence};
use crate::tile_planner::{Pacing, Service, Services, Timeline};

pub(super) struct Clock<'a> {
    services: Cow<'a, [Service]>,
    cursor: usize,
    lifetime: usize,
    flight: usize,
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
                    .live_items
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
            flight: services.flight,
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

    /// First unserved commit at or after this layout tick.
    pub fn next_service(&self, layout: usize) -> Option<usize> {
        let pending = &self.services[self.cursor..];
        pending
            .get(
                pending.partition_point(|service| service.tick + self.padding < layout),
            )
            .map(|service| service.tick + self.padding)
    }

    /// Layout tick by which every cast of the visit under way at `layout`, or else of the
    /// next visit, has landed.
    pub fn visit_released(&self, layout: usize) -> Option<usize> {
        let pending = &self.services[self.cursor..];
        let first = pending.partition_point(|service| {
            service.tick + self.padding + self.lifetime < layout
        });
        let visit = pending[first..]
            .chunk_by(|a, b| {
                a.repository == b.repository && b.tick - a.tick <= self.flight
            })
            .next()?;
        Some(visit.last()?.tick + self.padding + self.lifetime)
    }

    /// Start a move behind an unrelated cast. Staying within a single repository
    /// visit avoids a gap while the contributor departs for a different tile.
    pub fn service_window(
        &self,
        earliest: usize,
        sequence: &Sequence,
        latest: usize,
    ) -> Option<usize> {
        let pending = &self.services[self.cursor.saturating_sub(1)..];
        let end = pending.partition_point(|service| service.tick <= latest);
        let pending = &pending[..end];
        let first = pending
            .partition_point(|service| service.tick + self.padding + 1 < earliest);
        let mut visits = pending[first..]
            .chunk_by(|a, b| {
                a.repository == b.repository && b.tick - a.tick <= self.flight
            })
            .peekable();
        let mut touched = pending
            .iter()
            .filter(|service| sequence.touches(service.repository))
            .peekable();
        let mut clear_at = earliest;
        while let Some(visit) = visits.next() {
            if sequence.touches(visit[0].repository) {
                continue;
            }
            let limit = visits
                .peek()
                .map_or(latest, |next| next[0].tick)
                .min(visit.last()?.tick.saturating_add(self.flight))
                + self.padding;
            for cast in visit {
                // The presentation clock includes travel before this commit when
                // mapping the tick immediately after service to the displayed move.
                let start = cast.tick + self.padding + 1;
                let end = start + sequence.ticks;
                if end > limit {
                    break;
                }
                while let Some(service) =
                    touched.next_if(|s| s.tick + self.padding < end)
                {
                    clear_at =
                        clear_at.max(service.tick + self.padding + self.lifetime);
                }
                if start >= clear_at {
                    return Some(start);
                }
            }
        }
        None
    }

    pub fn services(&self) -> &[Service] {
        &self.services
    }

    pub fn displays_since(&self, from: usize) -> impl Iterator<Item = (usize, usize)> {
        self.scheduled[from..]
            .iter()
            .enumerate()
            .map(move |(i, &tick)| (from + i, tick))
    }

    pub fn cost(&self, event: &Event) -> (usize, usize) {
        let end = event.start + event.sequence.ticks;
        let mut delay = 0;
        let mut completed = self.cursor;
        for service in &self.services[self.cursor..] {
            let arrival = service.tick + self.padding + delay;
            if arrival > end {
                break;
            }
            let served = event
                .service_ready(service.repository)
                .unwrap_or(arrival)
                .max(arrival);
            delay += served - arrival;
            completed += usize::from(served <= end);
        }
        (delay, completed)
    }

    pub fn through(&self, tick: usize) -> usize {
        self.services
            .partition_point(|service| service.tick <= tick)
    }

    pub fn busy_during(&self, repository: usize, start: usize, end: usize) -> bool {
        let first = self
            .services
            .partition_point(|s| s.tick.saturating_add(self.lifetime) < start);
        self.services[first..]
            .iter()
            .take_while(|s| s.tick < end)
            .any(|s| s.repository == repository)
    }

    pub fn deadline(&self, since: usize, lag: usize) -> Option<usize> {
        self.services
            .get(since.saturating_add(lag))
            .map(|service| service.tick)
    }

    pub fn last_service_at(&self, tick: usize) -> bool {
        self.services
            .last()
            .is_some_and(|service| service.tick == tick)
    }

    pub fn layout_ready(&self, layout: usize, source: usize, end: usize) -> usize {
        if source > end {
            self.landings.iter().copied().fold(layout, usize::max)
        } else {
            layout
        }
    }

    pub fn displayed(&self) -> usize {
        self.cursor
    }

    pub fn retry_after_conflict(
        &self,
        events: &[Event],
        ranked: &Event,
        mandatory: &Event,
        next_event: Option<usize>,
        blocking_end: usize,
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
        next_event
            .filter(|tick| blocking_end > (tick + self.padding).max(mandatory.end))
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

    /// Whether a commit scheduled from index `served` on starts after its limit.
    pub fn starts_later(&self, served: usize, limits: &[usize]) -> bool {
        self.scheduled[served..]
            .iter()
            .zip(&limits[served..])
            .any(|(start, limit)| start > limit)
    }

    pub fn drain(
        &self,
        sequence: &Sequence,
        earliest: usize,
        archive_in_place: bool,
    ) -> usize {
        if sequence.resizes_in_place() {
            return earliest;
        }
        sequence
            .motions
            .iter()
            .flat_map(|motion| {
                motion
                    .members
                    .iter()
                    .enumerate()
                    .filter_map(move |(local, &id)| {
                        (!archive_in_place || sequence.touches_closure(motion, local))
                            .then_some(self.landings[id])
                    })
            })
            .max()
            .unwrap_or(earliest)
            .max(earliest)
    }

    /// The pacing, and the source tick that playback ends on: `source_end`, or `rest`
    /// ticks after the last tile lands where that is later. Longer waits between those
    /// moves hold the source clock.
    pub fn finish(
        mut self,
        source_end: usize,
        rest: usize,
        events: &[Event],
    ) -> (Pacing, usize) {
        self.advance(source_end + 1, events);
        let mut settled = source_end + self.padding;
        for event in events {
            self.pause(settled - self.padding, settled, event.start);
            settled = settled.max(event.start + event.sequence.ticks + rest);
        }
        let end = settled - self.padding;
        let pacing = Pacing::new(self.pauses.into_iter());
        (pacing.with_services(self.scheduled), end)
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
