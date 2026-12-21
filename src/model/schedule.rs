use std::time::Duration;

use super::{LEAD_IN, TAIL, TICK_RATE, Time, tick_seconds, tick_time};
use crate::contributors::Key;
use crate::timeline::Event;

pub(crate) const BIRTH_TICKS: u64 = 90;
const MAX_ARCHIVE_RETRY_ROWS: usize = 1_000_000;

pub(super) fn arrival_ticks() -> u64 {
    u64::from(super::travel::seconds_ticks(super::ARRIVAL_SECONDS, true))
}

fn creates_arrivals(event: &Event) -> bool {
    use crate::timeline::Kind;
    event
        .changes
        .iter()
        .any(|change| matches!(change.kind, Kind::Added | Kind::Moved { .. }))
}

pub(super) fn padding_at(padding: &[(usize, u32)], index: usize) -> u32 {
    padding
        .iter()
        .find(|&&(event, _)| event == index)
        .map_or(0, |&(_, ticks)| ticks)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Schedule {
    pub(crate) starts: Vec<Time>,
    services: Vec<Service>,
    pub(super) birth_protections: Vec<(usize, usize)>,
    pub(super) walk_protections: Vec<(usize, usize)>,
    motion_protections: Vec<(usize, u64)>,
    ray_holds: Vec<(usize, usize, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Service {
    tick: u64,
    padding: u32,
    birth: bool,
    can_form_ring: bool,
    tile_floor: u64,
}

#[derive(Clone, Debug)]
pub(super) struct Clock {
    pub(super) history: Schedule,
    presentation: Schedule,
    rebalances: Vec<(u64, u64, u64)>,
    pacing: std::sync::Arc<crate::tile_planner::Pacing>,
}

impl Clock {
    #[cfg(test)]
    pub(super) fn inspect_mapping(&self, tick: u64) -> serde_json::Value {
        let next = self.presentation.applied(tick);
        let last = next.checked_sub(1).map(|last| {
            [
                self.history.services[last].tick,
                self.presentation.services[last].tick,
            ]
        });
        let upcoming = self.history.services.get(next).map(|service| service.tick);
        let (floor, running) =
            last.map_or((0, tick), |[source, shown]| (source, source + tick - shown));
        let content = upcoming.map_or(running, |limit| {
            running.min(limit.saturating_sub(1).max(floor))
        });
        serde_json::json!({"last": last, "next": upcoming,
            "pause": self.pacing.pause_at(usize::try_from(content).expect("bounded content tick"))})
    }

    pub(super) fn replay_bytes(&self) -> u128 {
        self.history.replay_bytes()
            + self.presentation.replay_bytes()
            + super::checkpoint_memory::buffer_bytes::<(u64, u64, u64)>(
                self.rebalances.capacity(),
            )
            + self.pacing.retained_bytes()
    }

    pub(super) fn new(history: Schedule, presentation: Schedule) -> Self {
        Self {
            history,
            presentation,
            rebalances: Vec::new(),
            pacing: std::sync::Arc::default(),
        }
    }

    pub(super) fn set_pacing(
        &mut self,
        pacing: crate::tile_planner::Pacing,
        intervals: impl Iterator<Item = (u64, u64)>,
    ) {
        self.pacing = std::sync::Arc::new(pacing);
        self.set_rebalances(intervals);
    }

    pub(super) fn paced(&self) -> bool {
        self.pacing.has_pauses()
    }

    pub(super) fn set_rebalances(
        &mut self,
        intervals: impl Iterator<Item = (u64, u64)>,
    ) {
        self.rebalances = intervals
            .map(|(start, end)| {
                let previous = self
                    .history
                    .services
                    .partition_point(|service| service.tick < start)
                    .min(self.presentation.services.len())
                    .checked_sub(1);
                let shown = previous.map_or(start, |index| {
                    start + self.presentation.services[index].tick
                        - self.history.services[index].tick
                });
                (start, end, shown)
            })
            .collect();
    }

    pub(super) fn rows(&self, tick: u64) -> (u64, u64) {
        let next = self.presentation.applied(tick);
        let (floor, running, tile_floor) =
            next.checked_sub(1).map_or((0, tick, 0), |last| {
                let floor = self.history.services[last].tick;
                let shown = &self.presentation.services[last];
                (floor, floor + tick - shown.tick, shown.tile_floor)
            });
        let (mut tiles, content) = self.history.services.get(next).map_or(
            (running.max(tile_floor), running),
            |service| {
                let limit = self.presentation.services.get(next).map_or(
                    service.tick,
                    |shown| {
                        let wait = self.presentation.motion_wait(&self.history, next);
                        service.tick + wait.saturating_sub(shown.tick - tick)
                    },
                );
                (
                    running.min(limit).max(tile_floor),
                    running.min(service.tick.saturating_sub(1).max(floor)),
                )
            },
        );
        let next_rebalance = self
            .rebalances
            .partition_point(|&(_, _, shown)| shown <= tick);
        if let Some(previous) = next_rebalance.checked_sub(1) {
            let (start, end, shown) = self.rebalances[previous];
            let running = start + tick - shown;
            tiles = if running <= end {
                running
            } else {
                tiles.clamp(end, running)
            };
        }
        if let Some(&(start, _, _)) = self.rebalances.get(next_rebalance) {
            tiles = tiles.min(start);
        }
        (
            tiles,
            self.pacing
                .source_tick(usize::try_from(content).expect("bounded content tick"))
                as u64,
        )
    }

    pub(super) fn present(&self, history: Time) -> Time {
        if history == Time::INFINITY {
            return history;
        }
        let source = usize::try_from(first_tick(history)).expect("bounded source tick");
        let history =
            history.after(tick_time((self.pacing.layout_tick(source) - source) as u64));
        self.present_layout(history)
    }

    pub(super) fn present_layout(&self, history: Time) -> Time {
        let next = self
            .history
            .starts
            .partition_point(|&start| start <= history);
        next.min(self.presentation.starts.len())
            .checked_sub(1)
            .map_or(history, |last| {
                history.after(
                    self.presentation.starts[last].since(self.history.starts[last]),
                )
            })
    }

    /// The presentation tick for a history sample after the final commit.
    pub(super) fn present_tail_tick(&self, history_tick: u64) -> u64 {
        let history_tick = self
            .pacing
            .layout_tick(usize::try_from(history_tick).expect("bounded source tick"))
            as u64;
        self.present_layout_tail_tick(history_tick)
    }

    pub(super) fn present_layout_tail_tick(&self, history_tick: u64) -> u64 {
        self.presentation
            .present_tail_tick(&self.history, history_tick)
    }
}

impl Schedule {
    pub(super) fn paced(&self, pacing: &crate::tile_planner::Pacing) -> Self {
        let mut result = self.clone();
        for (index, (start, service)) in result
            .starts
            .iter_mut()
            .zip(&mut result.services)
            .enumerate()
        {
            let source = usize::try_from(service.tick).expect("bounded service tick");
            let layout = pacing.service_tick(index, source);
            *start = start.after(tick_time((layout - source) as u64));
            service.tick = layout as u64;
            if first_tick(*start) != service.tick {
                *start = tick_time(service.tick);
            }
            service.tile_floor = 0;
        }
        result.birth_protections.clear();
        result.walk_protections.clear();
        result.motion_protections.clear();
        result.ray_holds.clear();
        result
    }

    pub(super) fn replay_bytes(&self) -> u128 {
        use super::checkpoint_memory::{buffer_bytes, retained_fields};

        let (
            starts,
            services,
            birth_protections,
            walk_protections,
            motion_protections,
            ray_holds,
        ) = retained_fields!(self, Schedule {
            starts, services, birth_protections, walk_protections, motion_protections, ray_holds;
        });
        buffer_bytes::<Time>(starts.capacity())
            + buffer_bytes::<Service>(services.capacity())
            + buffer_bytes::<(usize, usize)>(birth_protections.capacity())
            + buffer_bytes::<(usize, usize)>(walk_protections.capacity())
            + buffer_bytes::<(usize, u64)>(motion_protections.capacity())
            + buffer_bytes::<(usize, usize, u64)>(ray_holds.capacity())
    }

    pub(super) fn for_replay(events: &[Event], options: &super::Options) -> Self {
        let range = options.selected_range(events.len());
        let mut seen: std::collections::HashSet<_> = events[..range.start]
            .iter()
            .map(|event| event.repository)
            .collect();
        let selected = &events[range.clone()];
        let opening = seen.is_empty();
        let mut schedule = Self::build(
            selected,
            options.seconds_per_day,
            options.max_idle_seconds,
            |_| 0,
            |index| seen.insert(selected[index].repository) && !(opening && index == 0),
        );
        schedule.separate_births_from_archives(
            events,
            options,
            range,
            MAX_ARCHIVE_RETRY_ROWS,
        );
        let mut transmitters = std::collections::HashMap::new();
        let mut ring_members = std::collections::HashMap::new();
        let mut latest_arrival = None;
        let ray_ticks = arrival_ticks() + super::travel::FADE_TICKS;
        let ring_ticks =
            u64::from(super::travel::seconds_ticks(super::DISBAND, false)) + 1;
        let ring_settle = options
            .fragment_pace()
            .pulse_end(Time::ZERO)
            .ticks(true)
            .saturating_sub(ray_ticks)
            + 2;
        for (index, event) in selected.iter().enumerate() {
            let mut hold = latest_arrival
                .filter(|&earlier| schedule.birth_starts_after(index, earlier));
            let ring_hold = ring_predecessor(selected, index, &mut ring_members);
            for contributor in event.participants() {
                if let Some((repository, earlier)) =
                    transmitters.get(&contributor.key).copied()
                    && repository != event.repository
                {
                    hold = hold.max(Some(earlier));
                    transmitters.remove(&contributor.key);
                }
            }
            if let Some(author) = &event.contributor
                && creates_arrivals(event)
            {
                transmitters.insert(&author.key, (event.repository, index));
                latest_arrival = Some(index);
            }
            let landing = |earlier: usize, settle| {
                let prelude =
                    u64::from(schedule.services[earlier].can_form_ring) * ring_ticks;
                (index, earlier, ray_ticks + prelude + settle)
            };
            if let Some(earlier) = hold {
                let settle = if schedule.birth_starts_after(index, earlier) {
                    BIRTH_TICKS + 1
                } else {
                    0
                };
                schedule.ray_holds.push(landing(earlier, settle));
            }
            if let Some(earlier) = ring_hold {
                schedule.ray_holds.push(landing(earlier, ring_settle));
            }
        }
        schedule
    }

    fn separate_births_from_archives(
        &mut self,
        events: &[Event],
        options: &super::Options,
        selected: std::ops::Range<usize>,
        retry_rows: usize,
    ) {
        use super::lifecycle;

        if !options.repository_archived.contains(&true)
            && options.repository_ends.iter().all(Option::is_none)
        {
            return;
        }
        let endings = lifecycle::RepositoryEndings::index(events, options, selected);
        let exits = |schedule: &Self| {
            archive_windows(&lifecycle::repository_exits(
                &endings.times(schedule, options.fragment_pace()),
            ))
        };
        let cost = self
            .services
            .len()
            .saturating_add(options.repository_ends.len());
        let mut retries = retry_rows / cost.max(1);
        let mut current_exits = exits(self);
        let mut cursor = 0;
        while let Some((offset, birth)) = self.services[cursor..]
            .iter()
            .enumerate()
            .find(|(_, service)| service.birth)
        {
            let index = cursor + offset;
            cursor = index + 1;
            let service = birth.tick;
            let max_wait = lifecycle::MAX_BIRTH_ARCHIVE_WAIT;
            let wait_for = |tick: u64, exits: &[(u64, u64)]| {
                let end = tick.saturating_sub(1);
                let start = end.saturating_sub(BIRTH_TICKS);
                let next = exits.partition_point(|&(archive, _)| archive < end);
                exits[..next]
                    .last()
                    .map_or(0, |&(_, end)| end.saturating_sub(start))
            };
            let mut wait = wait_for(service, &current_exits);
            while (1..=max_wait).contains(&wait) {
                let Some(remaining) = retries.checked_sub(1) else {
                    eprintln!(
                        "archive separation reached its retry budget at selected commit {}",
                        index + 1
                    );
                    return;
                };
                retries = remaining;
                let ticks = u32::try_from(wait).expect("bounded birth wait");
                let candidate = self.with_travel(self.services.len(), |i| {
                    ticks * u32::from(i == index)
                });
                let candidate_exits = exits(&candidate);
                let further =
                    wait_for(candidate.services[index].tick, &candidate_exits);
                if further == 0 {
                    *self = candidate;
                    current_exits = candidate_exits;
                    break;
                }
                wait += further;
            }
        }
    }

    pub(super) fn protect_arrivals(&mut self, commit: usize, earlier: usize, gap: u64) {
        // The initial holds are sorted only by destination.
        let start = self.ray_holds.partition_point(|&(i, ..)| i < commit);
        let existing = self.ray_holds[start..]
            .iter_mut()
            .take_while(|(i, ..)| *i == commit)
            .find(|(_, j, _)| *j == earlier);
        if let Some((_, _, ticks)) = existing {
            *ticks = (*ticks).max(gap);
        } else {
            self.ray_holds.insert(start, (commit, earlier, gap));
        }
    }

    pub(super) fn protect_walk_after(&mut self, commit: usize) -> bool {
        let Some((birth, _)) = self.births().find(|&(index, _)| index > commit) else {
            return false;
        };
        match self
            .walk_protections
            .binary_search_by_key(&birth, |&(birth, _)| birth)
        {
            Ok(index) => {
                let earlier = &mut self.walk_protections[index].1;
                let changed = commit > *earlier;
                *earlier = (*earlier).max(commit);
                changed
            }
            Err(index) => {
                self.walk_protections.insert(index, (birth, commit));
                true
            }
        }
    }

    pub(super) fn needs_presentation(&self, padding: &[(usize, u32)]) -> bool {
        !self.birth_protections.is_empty()
            || !self.walk_protections.is_empty()
            || !self.motion_protections.is_empty()
            || !self.ray_holds.is_empty()
            || padding.iter().any(|&(_, ticks)| ticks > 0)
    }

    #[cfg(test)]
    pub(super) fn protect_tile_motion(
        &mut self,
        intervals: impl Iterator<Item = (u64, u64)>,
        events: &[Event],
        repository_ends: &[Time],
    ) {
        let mut intervals: Vec<_> =
            intervals.filter(|&(start, end)| start < end).collect();
        intervals.sort_unstable();
        let mut closing: Vec<(u64, u64)> = Vec::new();
        for (start, end) in intervals {
            if let Some(last) = closing.last_mut()
                && start < last.1
            {
                last.1 = last.1.max(end);
            } else {
                closing.push((start, end));
            }
        }
        self.motion_protections.clear();
        for (start, end) in closing {
            let first = self
                .services
                .partition_point(|service| service.tick < start);
            let last = self.services.partition_point(|service| service.tick < end);
            let tile_time = tick_time(end);
            let mut pending = first;
            for (commit, event) in events.iter().enumerate().take(last).skip(first) {
                if repository_ends
                    .get(event.repository)
                    .is_none_or(|&archive| archive > tile_time)
                {
                    continue;
                }
                // Serve a write before its own archive, then protect the
                // remaining motion from writes to repositories that can wait.
                if pending < commit {
                    self.motion_protections
                        .push((pending, self.services[commit].tick));
                }
                pending = commit + 1;
            }
            if pending < last {
                self.motion_protections.push((pending, end));
            }
        }
    }

    pub(super) fn with_travel(
        &self,
        len: usize,
        padding: impl Fn(usize) -> u32,
    ) -> Self {
        let mut extra = 0;
        let mut services: Vec<Service> = Vec::with_capacity(len);
        let mut protections = self.birth_protections.iter().peekable();
        let mut walks = self.walk_protections.iter().peekable();
        let mut motions = self.motion_protections.iter().peekable();
        let mut rays = self.ray_holds.iter().peekable();
        let mut tile_floor = 0;
        let starts = self.starts[..len]
            .iter()
            .enumerate()
            .map(|(index, &start)| {
                let wait = padding(index);
                extra += u64::from(wait);
                let service = &self.services[index];
                let mut tick = service.tick.saturating_add(extra);
                let write = protections.next_if(|&&(birth, _)| birth == index);
                let walk = walks.next_if(|&&(birth, _)| birth == index);
                if let Some(earlier) = write
                    .into_iter()
                    .chain(walk)
                    .map(|&(_, earlier)| earlier)
                    .max()
                {
                    let ready = services[earlier].tick.saturating_add(BIRTH_TICKS + 2);
                    let floor = ready.saturating_add(u64::from(wait));
                    extra += floor.saturating_sub(tick);
                    tick = tick.max(floor);
                }
                if let Some(&(_, end)) =
                    motions.next_if(|&&(commit, _)| commit == index)
                {
                    let motion = end.saturating_sub(tile_floor.max(service.tick));
                    let shared = if service.birth { 0 } else { u64::from(wait) };
                    let remaining = motion.saturating_sub(shared);
                    extra += remaining;
                    tick = tick.saturating_add(remaining);
                    tile_floor = tile_floor.max(end);
                }
                let mut ready = tick;
                while let Some(&(_, earlier, gap)) =
                    rays.next_if(|&&(commit, ..)| commit == index)
                {
                    ready = ready.max(services[earlier].tick.saturating_add(gap));
                }
                extra = extra.saturating_add(ready - tick);
                tick = ready;
                let start = start.after(tick_time(extra));
                services.push(Service {
                    tick,
                    padding: service.padding.saturating_add(wait),
                    birth: service.birth,
                    can_form_ring: service.can_form_ring,
                    tile_floor,
                });
                if first_tick(start) == tick || tick == u64::MAX {
                    start
                } else {
                    tick_time(tick)
                }
            })
            .collect();
        Self {
            starts,
            services,
            birth_protections: Vec::new(),
            walk_protections: Vec::new(),
            motion_protections: Vec::new(),
            ray_holds: Vec::new(),
        }
    }

    fn birth_starts_after(&self, birth: usize, earlier: usize) -> bool {
        let service = &self.services[birth];
        service.birth
            && self.services[earlier].tick.saturating_add(BIRTH_TICKS) < service.tick
    }

    pub(super) fn births(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        self.services
            .iter()
            .enumerate()
            .filter_map(|(index, service)| {
                service.birth.then_some((index, service.tick))
            })
    }

    pub(super) fn last_ring_service(&self) -> Option<Time> {
        let &latest = self.starts.last()?;
        self.starts
            .iter()
            .zip(&self.services)
            .rev()
            .take_while(|&(start, _)| {
                latest - *start <= 2.0 * super::DISBAND + tick_seconds()
            })
            .find(|(_, service)| service.can_form_ring)
            .map(|(&start, _)| start + super::DISBAND + tick_seconds())
    }

    pub(super) fn motion_wait(&self, history: &Self, index: usize) -> u64 {
        let earlier_floor = index
            .checked_sub(1)
            .map_or(0, |i| self.services[i].tile_floor);
        self.services[index]
            .tile_floor
            .saturating_sub(earlier_floor.max(history.services[index].tick))
    }

    pub(super) fn present_tail_tick(&self, history: &Self, history_tick: u64) -> u64 {
        self.services.last().map_or(history_tick, |last| {
            let history_last = history.services[self.services.len() - 1].tick;
            history_tick.saturating_add(last.tick - history_last)
        })
    }

    pub(super) fn commit_ticks(&self) -> impl Iterator<Item = u64> + '_ {
        self.services.iter().map(|service| service.tick)
    }

    pub(super) fn commit_tick(&self, index: usize) -> u64 {
        self.services[index].tick
    }

    pub(super) fn padding(&self, index: usize) -> u32 {
        self.services[index].padding
    }
    #[cfg(test)]
    pub(crate) fn new(events: &[Event], rate: f32, idle: f32) -> Self {
        Self::with_padding(events, rate, idle, |_| 0)
    }

    // Directory reservations must follow the same clock as the commits. Service
    // padding alone omits waits for earlier rays to land. For a selected range,
    // preserve the gaps in the unselected prefix and suffix.
    pub(super) fn layout_starts(
        &self,
        events: &[Event],
        options: &super::Options,
    ) -> Vec<Time> {
        if options.start == 0 && self.starts.len() == events.len() {
            return self.starts.clone();
        }
        let mut starts = Self::with_padding(
            events,
            options.seconds_per_day,
            options.max_idle_seconds,
            |_| 0,
        )
        .starts;
        let start = options.start.min(starts.len());
        let count = self.starts.len().min(starts.len() - start);
        if count > 0 {
            let origin = starts[start].since(Time::seconds(LEAD_IN));
            let end = start + count;
            let last = starts[end - 1];
            for (time, &shown) in starts[start..end].iter_mut().zip(&self.starts) {
                *time = shown.after(origin);
            }
            let delay = starts[end - 1].since(last);
            for time in &mut starts[end..] {
                *time = time.after(delay);
            }
        }
        starts
    }

    pub(crate) fn with_padding(
        events: &[Event],
        rate: f32,
        idle: f32,
        padding: impl Fn(usize) -> u32,
    ) -> Self {
        Self::build(events, rate, idle, padding, |_| false)
    }

    fn build(
        events: &[Event],
        rate: f32,
        idle: f32,
        padding: impl Fn(usize) -> u32,
        mut is_birth: impl FnMut(usize) -> bool,
    ) -> Self {
        let mut previous = events.first().map_or(0, |event| event.seconds);
        let mut now = Time::seconds(LEAD_IN);
        let mut extra = 0_u64;
        let mut earliest_birth = BIRTH_TICKS + 1;
        let mut next_service = 0;
        let mut has_birth = false;
        let mut services = Vec::with_capacity(events.len());
        let starts = events
            .iter()
            .enumerate()
            .map(|(index, event)| {
                if index > 0 {
                    let seconds = u64::try_from(event.seconds.saturating_sub(previous))
                        .unwrap_or(0);
                    let days = Duration::from_secs(seconds).as_secs_f32() / 86_400.0;
                    now += (days.max(0.1) * rate).min(idle).max(tick_seconds());
                }
                previous = event.seconds;
                let padding = padding(index);
                extra += u64::from(padding);
                let birth = is_birth(index);
                let mut start = now.after(tick_time(extra));
                let service = first_tick(start);
                let earliest = if birth { earliest_birth } else { 0 };
                let tick = service.max(earliest).max(next_service);
                let birth_wait = (tick - service) * u64::from(birth);
                extra += birth_wait;
                if tick != service {
                    start = tick_time(tick);
                }
                has_birth |= birth;
                if index == 0 {
                    earliest_birth = tick.saturating_add(BIRTH_TICKS + 1);
                }
                if has_birth {
                    next_service = tick.saturating_add(1);
                }
                services.push(Service {
                    tick,
                    padding: padding.saturating_add(
                        u32::try_from(birth_wait).expect("bounded birth wait"),
                    ),
                    birth,
                    can_form_ring: !event.co_authors.is_empty(),
                    tile_floor: 0,
                });
                start
            })
            .collect();
        Self {
            starts,
            services,
            birth_protections: Vec::new(),
            walk_protections: Vec::new(),
            motion_protections: Vec::new(),
            ray_holds: Vec::new(),
        }
    }

    pub(crate) fn start(&self, index: usize, tick: u64) -> Option<Time> {
        self.services
            .get(index)
            .filter(|service| service.tick <= tick)
            .map(|_| self.starts[index])
    }

    pub(crate) fn applied(&self, tick: u64) -> usize {
        self.services
            .partition_point(|service| service.tick <= tick)
    }

    pub(crate) fn duration(&self) -> Time {
        self.starts
            .last()
            .copied()
            .unwrap_or(Time::seconds(LEAD_IN))
            + TAIL
    }

    pub(crate) fn frame_tick(frame: u32, fps: u16) -> u64 {
        u64::from(frame) * u64::from(TICK_RATE) / u64::from(fps)
    }

    pub(crate) fn layout_time(&self, time: Time) -> Time {
        let next = self.starts.partition_point(|&start| start <= time);
        if next == 0 {
            return time;
        }
        let previous = self.starts[next - 1];
        // Preserve launch-timeline rounding so existing exports and quality reports stay identical.
        if next == self.starts.len() {
            return time.rounded_through(previous);
        }
        let gap = self.starts[next] - previous;
        previous + (time - previous) / gap * gap
    }
}

fn archive_windows(exits: &[Option<super::RepositoryExit>]) -> Vec<(u64, u64)> {
    let mut windows: Vec<_> = exits
        .iter()
        .flatten()
        .map(|exit| (exit.start, exit.end))
        .collect();
    windows.sort_unstable();
    let mut latest = 0;
    for (_, end) in &mut windows {
        latest = latest.max(*end);
        *end = latest;
    }
    windows
}

fn ring_predecessor(
    events: &[Event],
    index: usize,
    members: &mut std::collections::HashMap<Key, (usize, usize)>,
) -> Option<usize> {
    let event = &events[index];
    let mut candidates: Vec<_> = event
        .participants()
        .filter_map(|member| members.get(&member.key).copied())
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    let mut hold = None;
    for (formation, last) in candidates {
        let previous = &events[formation];
        let same_seats = previous.repository == event.repository
            && event.participants().all(|person| {
                previous
                    .participants()
                    .any(|member| member.key == person.key)
            });
        let changes_group = previous.co_contributors.len() == 1
            && event
                .contributor
                .as_ref()
                .is_some_and(|author| previous.co_contributors[0].key == author.key)
            && previous.contributor.as_ref().is_some_and(|lead| {
                event.participants().all(|member| member.key != lead.key)
            });
        let same_repository = previous.repository == event.repository;
        if same_repository && !same_seats && !changes_group {
            continue;
        }
        if same_repository && !same_seats {
            hold = hold.max(Some(last));
        }
        for member in previous.participants() {
            if members
                .get(&member.key)
                .is_some_and(|&(id, _)| id == formation)
            {
                if same_seats {
                    members.insert(member.key.clone(), (formation, index));
                } else {
                    members.remove(&member.key);
                }
            }
        }
    }
    if !event.co_authors.is_empty() {
        for member in event.participants() {
            members.entry(member.key.clone()).or_insert((index, index));
        }
    }
    hold
}

pub(super) fn first_tick(start: Time) -> u64 {
    let mut low = 0;
    let mut high = u64::from(u32::MAX) * u64::from(TICK_RATE);
    if start > tick_time(high) {
        return u64::MAX;
    }
    while low < high {
        let middle = low + (high - low) / 2;
        if tick_time(middle) < start {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_reservations_wait_for_a_ray_in_the_selected_range() {
        let events = vec![crate::timeline::synthetic().remove(0); 4];
        let options = super::super::Options {
            start: 1,
            commits: 2,
            ..Default::default()
        };
        let mut history = Schedule::for_replay(&events, &options);
        let before = history.layout_starts(&events, &options);
        history.ray_holds.push((1, 0, 120));
        let schedule = history.with_travel(2, |_| 0);
        let starts = schedule.layout_starts(&events, &options);
        assert_eq!(starts[..2], before[..2]);
        assert!(starts[2] > before[2]);
        assert!((starts[2] - starts[1] - 2.0).abs() < 1e-5);
        assert!((starts[3] - starts[2] - (before[3] - before[2])).abs() < 1e-5);
    }

    #[test]
    fn unrelated_travel_keeps_an_active_exchange_moving() {
        assert_unrelated_travel(62);
    }

    #[test]
    fn unrelated_travel_at_exchange_start_keeps_it_moving() {
        assert_unrelated_travel(61);
    }

    fn assert_unrelated_travel(service_tick: usize) {
        use crate::tile_planner::{Service as TileService, Services, Timeline};

        let mut counts = vec![vec![4.0, 5.0, 6.0, 3.0, 2.0, 1.0]; 400];
        counts[0] = vec![6.0, 5.0, 4.0, 3.0, 2.0, 1.0];
        let plan = crate::tile_planner::plan_with_services(
            Timeline {
                live_items: &counts,
                births: &[(0, 0); 6],
                archives: &[None; 6],
            },
            4.0,
            128 * 1024 * 1024,
            None,
            Services {
                commits: &[TileService {
                    tick: service_tick,
                    repository: 3,
                }],
                lifetime: 158,
                flight: 55,
            },
        )
        .unwrap()
        .plan;
        assert_eq!(
            plan.sample(service_tick).tiles[3],
            plan.sample(140).tiles[3]
        );
        assert_ne!(
            plan.sample(service_tick).tiles[0],
            plan.sample(140).tiles[0]
        );
        let service_tick = u64::try_from(service_tick).unwrap();
        let mut events = crate::timeline::synthetic();
        events.truncate(1);
        let mut source = Schedule::new(&events, 1.0, 1.0);
        source.starts[0] = tick_time(service_tick);
        source.services[0].tick = service_tick;
        let history = source.paced(&plan.pacing());
        let presentation = history.with_travel(1, |_| 90);
        let mut clock = Clock::new(history, presentation);
        clock.set_pacing(
            plan.pacing(),
            plan.motion_intervals().map(|(a, b)| (a as u64, b as u64)),
        );
        for tick in service_tick..=140 {
            assert_eq!(clock.rows(tick), (tick, service_tick - 1));
        }
        for tick in 0..500 {
            let before = clock.rows(tick);
            let after = clock.rows(tick + 1);
            assert!(
                (before.0..=before.0 + 1).contains(&after.0),
                "layout at {tick}"
            );
            assert!(
                (before.1..=before.1 + 1).contains(&after.1),
                "source at {tick}"
            );
        }
    }

    #[test]
    fn tile_padding_and_travel_waits_do_not_skip_either_clock() {
        let mut events = crate::timeline::synthetic();
        events.truncate(2);
        let source = Schedule::new(&events, 1.0, 1.0);
        let commit = source.services[1].tick;
        let hold = usize::try_from(commit - 1).unwrap();
        let pacing =
            crate::tile_planner::Pacing::new([(hold, hold, hold + 20)].into_iter());
        let layout = source.paced(&pacing);
        let shown =
            layout.with_travel(events.len(), |index| if index == 1 { 60 } else { 0 });
        let arrival = shown.services[1].tick;
        let mut clock = Clock::new(layout, shown);
        clock.set_pacing(pacing, std::iter::empty());
        assert_eq!(clock.present(Time::INFINITY), Time::INFINITY);
        for tick in 0..arrival + 10 {
            let before = clock.rows(tick);
            let after = clock.rows(tick + 1);
            assert!(
                (before.0..=before.0 + 1).contains(&after.0),
                "layout at {tick}"
            );
            assert!(
                (before.1..=before.1 + 1).contains(&after.1),
                "source at {tick}"
            );
        }
        assert_eq!(clock.rows(arrival - 1).1, commit - 1);
        assert_eq!(clock.rows(arrival).1, commit);
        assert_eq!(first_tick(clock.present(tick_time(commit))), arrival);
        for (&start, service) in
            clock.history.starts.iter().zip(&clock.history.services)
        {
            assert_eq!(first_tick(start), service.tick);
        }
    }

    #[test]
    fn a_retained_coauthor_keeps_the_original_rings_latest_cast() {
        use crate::timeline::Identity;

        let first = Identity::new("First", "first@example.invalid");
        let partner = Identity::new("Partner", "partner@example.invalid");
        let other = Identity::new("Other", "other@example.invalid");
        let newcomer = Identity::new("New", "new@example.invalid");
        let mut events = crate::timeline::synthetic();
        events.truncate(4);
        events[0].author = first.clone();
        events[0].co_authors = vec![partner.clone()];
        events[1].author = other;
        events[1].co_authors = vec![partner.clone()];
        events[2].author = first;
        events[2].co_authors.clear();
        events[3].author = partner;
        events[3].co_authors = vec![newcomer];
        crate::contributors::Mappings::default().apply(&mut events);

        let mut members = std::collections::HashMap::new();
        for index in 0..3 {
            assert_eq!(ring_predecessor(&events, index, &mut members), None);
        }
        assert_eq!(ring_predecessor(&events, 3, &mut members), Some(2));
    }

    #[test]
    fn a_dense_opening_shares_one_growth_interval() {
        let (events, _) = super::super::tests::short_repository_history(200);
        let options = super::super::Options {
            seconds_per_day: 0.1,
            max_idle_seconds: 0.1,
            ..Default::default()
        };
        let nominal =
            Schedule::new(&events, options.seconds_per_day, options.max_idle_seconds);
        let replay = Schedule::for_replay(&events, &options);
        let actual: Vec<_> = replay.commit_ticks().collect();
        assert_eq!(replay.births().count(), 199);
        assert_eq!(actual[0], nominal.commit_ticks().next().unwrap());
        assert_eq!(actual[1] - actual[0], BIRTH_TICKS + 1);
        assert!(actual.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            actual
                .iter()
                .copied()
                .zip(nominal.commit_ticks())
                .all(|(actual, nominal)| { actual - nominal <= BIRTH_TICKS })
        );
    }

    #[test]
    fn a_repository_birth_waits_for_an_archived_tiles_closure() {
        use super::super::{Options, lifecycle};

        let (mut events, _) = super::super::tests::short_repository_history(2);
        events.truncate(2);
        let mut options = Options {
            seconds_per_day: 5.0,
            max_idle_seconds: 5.0,
            repository_ends: vec![None; 2],
            ..Default::default()
        };
        let nominal = Schedule::for_replay(&events, &options);
        options.repository_archived = vec![true, false];
        let exits = |schedule: &Schedule| {
            lifecycle::repository_exits(&lifecycle::planned_repository_ends(
                &events,
                schedule,
                &options,
                0..2,
            ))
        };
        let archive = exits(&nominal)[0].unwrap();
        let nominal_birth = nominal.births().next().unwrap().1 - BIRTH_TICKS - 1;
        assert!(nominal_birth < archive.end);
        assert!(nominal_birth + BIRTH_TICKS > archive.start);

        let delayed = Schedule::for_replay(&events, &options);
        assert_eq!(delayed.starts[0], nominal.starts[0]);
        assert_eq!(exits(&delayed)[0].unwrap().end, archive.end);
        assert_eq!(
            delayed.births().next(),
            Some((1, archive.end + BIRTH_TICKS + 1))
        );
    }

    #[test]
    fn archive_separation_caps_work_across_births() {
        use super::super::Options;

        let (mut events, _) = super::super::tests::short_repository_history(4);
        events.truncate(4);
        for (event, day) in events.iter_mut().zip([0, 1, 4, 5]) {
            event.seconds = day * 86_400;
        }
        let options = Options {
            seconds_per_day: 5.0,
            max_idle_seconds: 20.0,
            repository_archived: vec![true, false, true, false],
            repository_ends: vec![None; 4],
            ..Default::default()
        };
        let nominal = Schedule::build(&events, 5.0, 20.0, |_| 0, |index| index > 0);
        let mut capped = nominal.clone();
        let mut complete = nominal;
        let one_retry = events.len() + options.repository_ends.len();
        capped.separate_births_from_archives(&events, &options, 0..4, one_retry);
        complete.separate_births_from_archives(&events, &options, 0..4, 2 * one_retry);
        assert_eq!(capped.services[1].padding, complete.services[1].padding);
        assert!(capped.services[1].padding > 0);
        assert_eq!(capped.services[3].padding, 0);
        assert!(complete.services[3].padding > 0);
    }

    #[test]
    fn an_expanding_neighbours_last_write_precedes_birth_motion() {
        let (events, _) = super::super::tests::short_repository_history(3);
        let options = super::super::Options {
            seconds_per_day: 0.1,
            max_idle_seconds: 0.1,
            ..Default::default()
        };
        let mut history = Schedule::for_replay(&events, &options);
        history.birth_protections.push((2, 1));
        let presentation =
            history.with_travel(3, |index| if index == 2 { 24 } else { 0 });
        let ticks: Vec<_> = presentation.commit_ticks().collect();
        assert_eq!(ticks[1] - ticks[0], BIRTH_TICKS + 1);
        assert_eq!(ticks[2] - 24 - ticks[1], BIRTH_TICKS + 2);
    }

    #[test]
    fn a_rebalance_finishes_while_a_commit_waits_for_travel() {
        let mut events = crate::timeline::synthetic();
        events.truncate(2);
        let history = Schedule::new(&events, 1.0, 1.0);
        let write = history.commit_ticks().nth(1).unwrap();
        let presentation =
            history.with_travel(2, |index| if index == 1 { 120 } else { 0 });
        let (start, end) = (write - 10, write + 40);
        let mut clock = Clock::new(history, presentation);
        assert!(clock.rows(end).0 < end);
        clock.set_rebalances(std::iter::once((start, end)));
        for tick in start..=end + 120 {
            assert_eq!(clock.rows(tick).0, tick.min(end), "tick {tick}");
        }
        assert!(clock.rows(end).1 < write);
        assert_eq!(clock.rows(end), (end, write - 1));
        assert_eq!(clock.inspect_mapping(end)["next"], write);
        assert_eq!(clock.rows(end + 121).0, end + 1);
    }

    #[test]
    fn a_protected_seam_cannot_skip_a_rebalance_or_its_waiting_write() {
        let mut events = crate::timeline::synthetic();
        events.truncate(2);
        events[1].repository = events[0].repository;
        let mut history = Schedule::new(&events, 1.0, 1.0);
        history.starts = [700, 725].map(tick_time).to_vec();
        for (service, tick) in history.services.iter_mut().zip([700, 725]) {
            service.tick = tick;
            service.birth = false;
        }
        history.protect_tile_motion(std::iter::once((720, 840)), &events, &[]);
        let presentation =
            history.with_travel(2, |index| if index == 1 { 60 } else { 0 });
        assert_eq!(presentation.services[1].tick, 840);
        let mut clock = Clock::new(history, presentation);
        clock.set_rebalances([(120, 250), (730, 820)].into_iter());
        let finish = (700..=1000)
            .find(|&tick| clock.rows(tick).0 >= 820)
            .unwrap();
        assert!((730..=820).contains(&clock.rows(finish).1));
        for tick in 700..1000 {
            let before = clock.rows(tick).0;
            let after = clock.rows(tick + 1).0;
            assert!(
                after >= before && after - before <= 1,
                "tick {tick}: {before}->{after}"
            );
        }
    }

    #[test]
    fn travel_and_reflow_share_the_same_write_pause() {
        let mut events = crate::timeline::synthetic();
        events.truncate(2);
        let mut history = Schedule::new(&events, 1.0, 1.0);
        let write = history.commit_ticks().nth(1).unwrap();
        history.protect_tile_motion(
            std::iter::once((write, write + 120)),
            &events,
            &[],
        );
        let presentation =
            history.with_travel(2, |index| if index == 1 { 24 } else { 0 });
        let service = presentation.commit_ticks().nth(1).unwrap();
        let clock = super::Clock::new(history, presentation);
        assert_eq!(service, write + 120);
        for tick in service - 120..=service {
            assert_eq!(clock.rows(tick).0, write + tick - (service - 120));
        }
    }

    #[test]
    fn a_later_wait_leaves_an_idle_gap_departure_unchanged() {
        let mut events = crate::timeline::synthetic();
        events.truncate(2);
        events[0].seconds = 0;
        events[1].seconds = 100 * 86_400;
        let history = Schedule::new(&events, 1.0, 100.0);
        let departure = crate::model::lifecycle::departures(
            &events,
            &history,
            30,
            crate::model::FragmentPace::new(1.0),
        )[0];
        let padded =
            Schedule::with_padding(
                &events,
                1.0,
                100.0,
                |i| if i == 1 { 600 } else { 0 },
            );
        let clock = Clock::new(history.clone(), padded);
        assert!((departure - Time::seconds(30.5)).abs() < 0.00001);
        assert_eq!(clock.present(departure), departure);
        let tick = first_tick(departure);
        assert_eq!(clock.rows(tick), (tick, tick));
        assert_eq!(clock.history, history);
    }

    #[test]
    fn accumulated_padding_remains_beyond_the_clock_range() {
        let mut event = crate::timeline::synthetic().remove(0);
        event.seconds = 0;
        let events = vec![event; 120];
        let padded = Schedule::with_padding(&events, 0.5, 1.0, |_| u32::MAX);
        let expected = 120.0 * f64::from(u32::MAX) / f64::from(TICK_RATE);
        assert!(padded.starts[119].as_secs_f64() >= expected);
        assert_eq!(padded.services[119].tick, u64::MAX);
        let clock_limit = u64::from(u32::MAX) * u64::from(TICK_RATE);
        assert_eq!(padded.applied(clock_limit), 59);
        assert!(padded.starts.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn zero_padding_preserves_legacy_seconds_and_application_ticks() {
        let mut events = crate::timeline::synthetic();
        for (event, seconds) in events.iter_mut().zip([0, 0, -1, 86_400, 1]) {
            event.seconds = seconds;
        }
        for (rate, idle) in [(0.01, 1.0), (0.5, 1.0), (2.0, 0.02), (86_400.0, 86_400.0)]
        {
            let schedule = Schedule::new(&events, rate, idle);
            let mut now = LEAD_IN;
            let mut previous = events[0].seconds;
            for (index, event) in events.iter().enumerate() {
                if index > 0 {
                    let seconds = u64::try_from(event.seconds.saturating_sub(previous))
                        .unwrap_or(0);
                    let days = Duration::from_secs(seconds).as_secs_f32() / 86_400.0;
                    now += (days.max(0.1) * rate).min(idle).max(tick_seconds());
                }
                previous = event.seconds;
                assert_eq!(schedule.starts[index], now);
                let tick = schedule.services[index].tick;
                assert!(tick_time(tick) >= Time::ZERO + now);
                assert!(tick_time(tick - 1) < Time::ZERO + now);
                assert_eq!(schedule.services[index].padding, 0);
            }
        }
    }

    #[test]
    fn commits_days_in_keep_their_order_and_tick_exact_starts() {
        let mut event = crate::timeline::synthetic().remove(0);
        event.seconds = 0;
        let mut events = vec![event; 10_000];
        let waits = [2, 8].map(|days| {
            let wait = days * 24 * 60 * 60 * TICK_RATE;
            Schedule::with_padding(&events, 0.5, tick_seconds(), |index| {
                if index == 0 { wait } else { 0 }
            })
        });
        // At a tenth of a second a day, this gap alone puts later commits 8 days in.
        for event in &mut events[1..] {
            event.seconds = 7_000_000 * 86_400;
        }
        let gap = Schedule::new(&events, 0.1, 86_400.0 * 30.0);
        let two_days = tick_time(u64::from(2 * 24 * 60 * 60 * TICK_RATE));
        for schedule in waits.iter().chain([&gap]) {
            assert!(schedule.starts[1] > two_days);
            for pair in schedule.starts[1..].windows(2) {
                assert!(pair[0] < pair[1]);
                assert!((pair[1] - pair[0] - tick_seconds()).abs() < 0.001);
            }
            for (&start, service) in schedule.starts.iter().zip(&schedule.services) {
                assert!(tick_time(service.tick) >= start);
                assert!(tick_time(service.tick - 1) < start);
            }
            assert!(
                schedule
                    .services
                    .windows(2)
                    .all(|pair| pair[0].tick <= pair[1].tick)
            );
        }
    }

    #[test]
    fn padding_shifts_only_the_selected_commit_and_its_successors() {
        let events = crate::timeline::synthetic();
        let base = Schedule::new(&events, 0.5, 1.0);
        let padded = Schedule::with_padding(&events, 0.5, 1.0, |index| {
            [0, 0, 60, 0, 30].get(index).copied().unwrap_or(0)
        });
        for (index, (&start, &original)) in
            padded.starts.iter().zip(&base.starts).enumerate()
        {
            let shift = match index {
                0..2 => 0.0,
                2..4 => 1.0,
                _ => 1.5,
            };
            assert_eq!(start, original + shift);
        }
        assert!(
            padded
                .services
                .windows(2)
                .all(|pair| pair[0].tick <= pair[1].tick)
        );
        assert_eq!(padded.duration(), base.duration() + 1.5);
        assert_eq!(Schedule::new(&[], 0.5, 1.0).duration(), LEAD_IN + TAIL);
    }

    #[test]
    fn tick_search_matches_float_boundaries_and_stops_beyond_clock_range() {
        for tick in [1, 29, 30, 59, 60, 61, 1000, 1_000_000, 1_000_000_000] {
            let time = tick_time(tick);
            for start in [time.next_down(), time, time.next_up()] {
                let applied = first_tick(start);
                assert!(tick_time(applied) >= start);
                assert!(tick_time(applied - 1) < start);
            }
        }
        assert_eq!(first_tick(Time::INFINITY), u64::MAX);
        let span = 16_384 * u64::from(TICK_RATE);
        for boundary in [span, 11 * span, 40 * span] {
            for tick in boundary - 300..boundary + 300 {
                assert_eq!(first_tick(tick_time(tick)), tick);
            }
        }
    }
}
