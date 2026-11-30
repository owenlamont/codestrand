use super::{
    Layout,
    birth::{Birth, BirthBatch},
    opening,
    retirement::Retirement,
    swap::Swap,
    timing,
};
use crate::tile_planner::{
    layout::packing::{Packing, Tile},
    model::{BIRTH_TICKS, framing},
};

#[cfg(test)]
#[path = "lifecycle/checks.rs"]
pub(crate) mod checks;

#[path = "lifecycle/quality.rs"]
mod quality;

const SORT_TOLERANCE: f32 = 0.15;
const SORT_DWELL_TICKS: usize = 180;
const BIRTH_RANK_FORECAST_TICKS: usize = 120;
const MAX_BIRTH_PREPARATION_TICKS: usize = 480;

#[derive(Clone, Copy)]
pub(crate) struct ReflowTimes<'a> {
    pub live_files: &'a [Vec<f32>],
}

#[derive(Debug)]
pub struct Program {
    opening: Layout,
    opening_start: usize,
    phases: Vec<Phase>,
    service_shifts: Option<Vec<(u64, u64)>>,
}

#[derive(Clone, Copy)]
pub struct AspectEpisode {
    pub repository: usize,
    pub start: usize,
    pub end: usize,
    pub peak: f32,
}

#[derive(Debug)]
struct Phase {
    start: usize,
    end: usize,
    action: Action,
}

#[derive(Clone, Copy)]
struct LifecycleEvent {
    start: usize,
    end: usize,
    repository: usize,
    birth: bool,
}

#[derive(Debug)]
enum Action {
    Birth(Birth),
    Births(BirthBatch),
    Archive(Retirement),
    Shift { before: Layout, after: Layout },
    Swap(Box<Swap>),
    Fallback(super::fallback::Motion),
}

#[derive(Clone, Copy, Debug)]
enum CompilePolicy {
    Serial,
    SharedArchives,
    SharedLifecycle,
    JointBirths,
    ArchiveAspect,
    JointBirthsWithArchiveAspect,
}

impl CompilePolicy {
    fn allows_overlap(self) -> bool {
        !matches!(self, Self::Serial | Self::SharedArchives)
    }
    fn distinct_for(self, births: usize, archives: usize) -> bool {
        match self {
            Self::Serial => true,
            Self::SharedArchives => archives > 1,
            Self::SharedLifecycle | Self::JointBirths => births > 0,
            Self::ArchiveAspect => archives > 0,
            Self::JointBirthsWithArchiveAspect => births > 0 && archives > 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CompileChoice {
    policy: CompilePolicy,
    archive_limit: usize,
    strips: bool,
}

#[derive(Clone, Copy)]
struct BirthPreparation {
    event: LifecycleEvent,
    next: Option<LifecycleEvent>,
    choice: CompileChoice,
}

impl BirthPreparation {
    fn for_event(
        event: LifecycleEvent,
        next: Option<LifecycleEvent>,
        choice: CompileChoice,
    ) -> Option<Self> {
        event.birth.then_some(Self {
            event,
            next: next.filter(|next| next.birth && next.start < event.end),
            choice,
        })
    }
    fn ready(
        self,
        from: &Layout,
        finish: usize,
        packing: &Packing,
        live: &[Vec<f32>],
    ) -> bool {
        let mut events = self.next.into_iter().peekable();
        let mut current = from.clone();
        let mut event = self.event;
        let mut available = finish;
        loop {
            event.start = event.start.max(available);
            if event.start >= event.end {
                return false;
            }
            let Some(phase) = birth_phase(
                &current,
                &mut events,
                event,
                packing,
                self.choice.policy,
                live,
                self.choice.strips,
            ) else {
                return false;
            };
            current = phase.action.sample(1.0);
            available = phase.end;
            let Some(next) = events.next() else {
                return true;
            };
            event = next;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    available: usize,
    tick: usize,
    next_exchange: usize,
    settled_at: Option<usize>,
    no_exchanges: bool,
}

impl Program {
    pub fn report_quality(
        &self,
        timeline: crate::tile_planner::Timeline<'_>,
        gutter: f32,
    ) {
        let report = crate::tile_planner::budget::run(|| {
            quality::measure(self, gutter, timeline.live_files, Some(timeline))
        });
        eprintln!(
            "tile fallback quality: {report:?}; total_ticks={} complete={}",
            timeline.live_files.len(),
            report.samples == timeline.live_files.len()
        );
    }
    #[cfg(test)]
    pub(crate) fn has_fallback_motion(&self) -> bool {
        self.phases
            .iter()
            .any(|phase| matches!(phase.action, Action::Fallback(_)))
    }

    pub(crate) fn minimum_side_exempt(&self, tick: usize, repository: usize) -> bool {
        self.phases
            .iter()
            .rev()
            .find(|phase| phase.start <= tick)
            .is_some_and(|phase| {
                phase.start <= tick
                    && tick < phase.end
                    && match &phase.action {
                        Action::Birth(birth) => birth.guest == repository,
                        Action::Births(batch) => batch.entering(repository, tick),
                        Action::Archive(archive) => {
                            archive.departing().contains(&repository)
                        }
                        Action::Fallback(motion) => motion.exempt(repository),
                        Action::Shift { .. } | Action::Swap(_) => false,
                    }
            })
    }

    #[cfg(test)]
    pub(crate) fn archiving(&self, tick: usize) -> bool {
        self.phases
            .iter()
            .rev()
            .find(|phase| phase.start <= tick)
            .is_some_and(|phase| {
                tick < phase.end
                    && match &phase.action {
                        Action::Archive(_) => true,
                        Action::Fallback(motion) => motion.archives(),
                        _ => false,
                    }
            })
    }

    pub(crate) fn atomic_change(&self, tick: usize) -> bool {
        self.phases
            .iter()
            .any(|phase| phase.start == tick && phase.end == tick)
    }

    pub(crate) fn minimum_sides(&self, ticks: usize) -> bool {
        (0..ticks).all(|tick| {
            crate::tile_planner::budget::available()
                && self
                    .sample(tick, &[])
                    .tiles
                    .iter()
                    .enumerate()
                    .all(|(id, tile)| {
                        tile.is_none_or(|tile| {
                            tile.low.is_finite()
                                && tile.high.is_finite()
                                && (self.minimum_side_exempt(tick, id)
                                    || tile.pixels().min_element() >= 16.0)
                        })
                    })
        })
    }
    pub(super) fn fallback(
        opening: Layout,
        motions: Vec<(usize, usize, super::fallback::Motion)>,
    ) -> Self {
        let phases = motions
            .into_iter()
            .map(|(start, end, motion)| Phase {
                start,
                end,
                action: Action::Fallback(motion),
            })
            .collect();
        Self {
            opening,
            opening_start: 0,
            phases,
            service_shifts: Some(Vec::new()),
        }
    }

    pub(crate) fn stationary(opening: Layout) -> Self {
        Self {
            opening,
            opening_start: 0,
            phases: Vec::new(),
            service_shifts: None,
        }
    }

    pub(crate) fn with_opening_start(mut self, tick: usize) -> Self {
        self.opening_start = tick;
        self
    }

    pub fn retained_bytes(repositories: u128, ticks: u128) -> u128 {
        let layout = Layout::heap_bytes(repositories);
        (std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>()) as u128
            + layout
            + repositories * std::mem::size_of::<usize>() as u128
            + (2 * repositories + ticks / timing::reflow_ticks() as u128)
                * (std::mem::size_of::<Phase>() as u128 + 2 * layout + 32)
            + (ticks / super::swap::MIN_SWAP_TICKS as u128 + 1)
                * Swap::retained_bytes(repositories)
    }

    pub(crate) fn plan(
        packing: &Packing,
        mut opening: Layout,
        windows: &[(usize, usize)],
        times: ReflowTimes<'_>,
    ) -> Option<Self> {
        let mut events = lifecycle_events(packing, windows)?;
        if events.is_empty()
            && times.live_files.windows(2).all(|rows| rows[0] == rows[1])
        {
            return Some(Self::stationary(opening));
        }
        events.sort_unstable_by_key(|event| {
            let LifecycleEvent {
                start,
                end,
                repository,
                birth,
            } = *event;
            (if birth { start } else { end }, start, end, repository)
        });
        if packing.labels.len() > 1 {
            clip_gutters(packing, &mut opening)?;
        }
        if events.is_empty() {
            return Self::compile(
                packing,
                opening,
                &events,
                times,
                CompilePolicy::Serial,
                usize::MAX,
                false,
            );
        }
        let fields = [Some(opening)];
        let archives = events.iter().filter(|event| !event.birth).count();
        let births = events.len() - archives;
        // Smaller groups can preserve shared seams when a joint closure cannot.
        let batches = [usize::MAX, 4]
            .into_iter()
            .filter(|&limit| limit == usize::MAX || archives > limit);
        let candidates = [true, false]
            .into_iter()
            .filter(|&strips| !strips || archives < events.len())
            .flat_map(|strips| {
                let fields = &fields;
                batches.clone().flat_map(move |limit| {
                    fields
                        .iter()
                        .flatten()
                        .map(move |opening| (opening, limit, strips))
                })
            });
        let policy_groups: [&[_]; 2] = [
            &[
                CompilePolicy::Serial,
                CompilePolicy::SharedArchives,
                CompilePolicy::SharedLifecycle,
                CompilePolicy::JointBirths,
            ],
            &[
                CompilePolicy::ArchiveAspect,
                CompilePolicy::JointBirthsWithArchiveAspect,
            ],
        ];
        policy_groups.into_iter().find_map(|policies| {
            candidates.clone().find_map(|(opening, limit, strips)| {
                policies
                    .iter()
                    .filter(|&&policy| policy.distinct_for(births, archives))
                    .find_map(|&policy| {
                        Self::compile(
                            packing,
                            opening.clone(),
                            &events,
                            times,
                            policy,
                            limit,
                            strips,
                        )
                    })
            })
        })
    }

    fn compile(
        packing: &Packing,
        opening: Layout,
        events: &[LifecycleEvent],
        times: ReflowTimes<'_>,
        policy: CompilePolicy,
        archive_limit: usize,
        strips: bool,
    ) -> Option<Self> {
        let choice = CompileChoice {
            policy,
            archive_limit,
            strips,
        };
        Self::compile_from(
            packing,
            opening,
            events,
            times,
            choice,
            Cursor::default(),
            usize::MAX,
        )
    }

    fn compile_from(
        packing: &Packing,
        opening: Layout,
        events: &[LifecycleEvent],
        times: ReflowTimes<'_>,
        choice: CompileChoice,
        cursor: Cursor,
        stop: usize,
    ) -> Option<Self> {
        let service_shifts = if cursor.no_exchanges {
            None
        } else {
            let control = Self::compile_unchecked(
                packing,
                opening.clone(),
                events,
                times,
                choice,
                &mut Cursor {
                    no_exchanges: true,
                    ..cursor
                },
                stop,
            )?;
            Some(control.seam_shifts().collect())
        };
        let mut program = Self::compile_unchecked(
            packing,
            opening,
            events,
            times,
            choice,
            &mut { cursor },
            stop,
        )?;
        program.service_shifts = service_shifts;
        Some(program)
    }

    fn compile_unchecked(
        packing: &Packing,
        opening: Layout,
        events: &[LifecycleEvent],
        times: ReflowTimes<'_>,
        choice: CompileChoice,
        cursor: &mut Cursor,
        stop: usize,
    ) -> Option<Self> {
        let live_files = times.live_files;
        let mut current = opening.clone();
        let mut phases = Vec::with_capacity(events.len());
        let mut events = events.iter().copied().peekable();
        while let Some(event) = events.next() {
            if !crate::tile_planner::budget::available() {
                return None;
            }
            let LifecycleEvent {
                start,
                end,
                repository,
                birth,
            } = event;
            insert_shifts(
                packing,
                times,
                start,
                stop,
                BirthPreparation::for_event(event, events.peek().copied(), choice),
                PlanState {
                    cursor,
                    current: &mut current,
                    phases: &mut phases,
                },
            )?;
            if start.max(cursor.available) >= stop {
                return Some(Self {
                    opening,
                    opening_start: 0,
                    phases,
                    service_shifts: None,
                });
            }
            if birth && start == 0 && current.tiles[repository].is_some() {
                continue;
            }
            let unavailable =
                birth && cursor.available > start && !choice.policy.allows_overlap();
            let start = start.max(cursor.available);
            if unavailable || start >= end {
                return None;
            }
            let phase = if birth {
                birth_phase(
                    &current,
                    &mut events,
                    LifecycleEvent { start, ..event },
                    packing,
                    choice.policy,
                    live_files,
                    choice.strips,
                )
            } else {
                archive_phase(
                    packing,
                    &current,
                    &mut events,
                    event,
                    start,
                    choice,
                    live_files,
                )
            };
            let phase = phase?;
            current = phase.action.sample(1.0);
            cursor.available = phase.end;
            cursor.tick = phase.end;
            cursor.settled_at = None;
            phases.push(phase);
        }
        insert_shifts(
            packing,
            times,
            live_files.len() - 1,
            stop,
            None,
            PlanState {
                cursor,
                current: &mut current,
                phases: &mut phases,
            },
        )?;
        Some(Self {
            opening,
            opening_start: 0,
            phases,
            service_shifts: None,
        })
    }

    pub fn seam_shifts(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.service_shifts.iter().flatten().copied().chain(
            self.phases
                .iter()
                .filter(|_| self.service_shifts.is_none())
                .filter(|phase| matches!(phase.action, Action::Shift { .. }))
                .map(|phase| {
                    (
                        u64::try_from(phase.start).expect("bounded shift tick"),
                        u64::try_from(phase.end).expect("bounded shift tick"),
                    )
                }),
        )
    }

    pub fn rebalances(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.phases
            .iter()
            .filter(|phase| matches!(phase.action, Action::Swap(_)))
            .map(|phase| (phase.start as u64, phase.end as u64))
    }

    pub fn exchanges(&self, tick: usize, repository: usize) -> bool {
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        self.phases[..index].last().is_some_and(|phase| {
            if tick < phase.end
                && let Action::Swap(swap) = &phase.action
            {
                return swap.contains(repository);
            }
            false
        })
    }

    pub fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        if tick < self.opening_start {
            return Vec::new();
        }
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        self.phases[..index].last().map_or_else(Vec::new, |phase| {
            if let Action::Swap(swap) = &phase.action {
                swap.trails(tick - phase.start)
            } else {
                Vec::new()
            }
        })
    }

    pub fn swap_gaps(
        &self,
    ) -> impl Iterator<Item = (usize, usize, Vec<usize>, f32, usize)> + '_ {
        self.phases.iter().filter_map(|phase| {
            let Action::Swap(swap) = &phase.action else {
                return None;
            };
            Some((phase.start, phase.end, swap.repositories(), 0.0, 0))
        })
    }

    pub fn last_tick(&self) -> usize {
        self.phases.last().map_or(0, |phase| phase.end)
    }

    pub fn aspect_episodes(&self, end: usize) -> Vec<AspectEpisode> {
        let mut eligible = vec![false; self.opening.tiles.len()];
        let mut active = vec![None::<AspectEpisode>; eligible.len()];
        let mut episodes = Vec::new();
        for phase in self.phases.iter().take_while(|phase| phase.start <= end) {
            if let Action::Archive(archive) = &phase.action {
                episodes.extend(archive.departing().iter().filter_map(|&repo| {
                    eligible[repo] = false;
                    active[repo].take().map(|entry| AspectEpisode {
                        end: phase.start,
                        ..entry
                    })
                }));
                for repo in archive.over_cap_survivors() {
                    eligible[repo] = true;
                }
            }
            if !eligible.iter().any(|&tracked| tracked) {
                continue;
            }
            for tick in phase.start..=phase.end.min(end) {
                observe_aspects(
                    &self.sample(tick, &[]),
                    tick,
                    end,
                    &mut eligible,
                    &mut active,
                    &mut episodes,
                );
            }
        }
        episodes.extend(active.into_iter().flatten());
        episodes
    }

    pub fn shifting(&self, tick: usize) -> bool {
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        self.phases[..index].last().is_some_and(|phase| {
            tick < phase.end
                && matches!(phase.action, Action::Shift { .. } | Action::Swap(_))
        })
    }

    pub fn expanding_neighbours(&self, repository: usize) -> Vec<bool> {
        let phase = self.phases.iter().find(|phase| match &phase.action {
            Action::Birth(birth) => birth.guest == repository,
            Action::Births(batch) => batch.has_guest(repository),
            Action::Fallback(motion) => motion.entering(repository),
            _ => false,
        });
        let Some(phase) = phase else {
            return vec![false; self.opening.tiles.len()];
        };
        self.sample(phase.start, &[])
            .tiles
            .into_iter()
            .zip(phase.action.sample(1.0).tiles)
            .map(|(before, after)| {
                before
                    .zip(after)
                    .is_some_and(|(a, b)| b.area() > a.area() + 1e-6)
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn field(&self) -> Tile {
        super::retirement::gutter_bounds(&self.opening).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn settled_glass_error_px(&self, space: super::Space) -> f32 {
        std::iter::once(self.opening.clone())
            .chain(self.phases.iter().map(|phase| phase.action.sample(1.0)))
            .map(|layout| settled_glass_error_px(&self.opening, &layout, space))
            .fold(0.0, f32::max)
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        if self
            .phases
            .iter()
            .any(|phase| matches!(phase.action, Action::Fallback(_)))
        {
            let mut births = vec![false; self.opening.tiles.len()];
            let mut archives = births.clone();
            for phase in &self.phases {
                let Action::Fallback(motion) = &phase.action else {
                    continue;
                };
                for (id, (birth, archive)) in
                    births.iter_mut().zip(&mut archives).enumerate()
                {
                    *birth |= motion.entering(id);
                    *archive |= motion.departing(id);
                }
            }
            return (
                births.into_iter().filter(|&born| born).count(),
                archives.into_iter().filter(|&archived| archived).count(),
            );
        }
        self.phases
            .iter()
            .fold((0, 0), |(births, archives), phase| match phase.action {
                Action::Birth(_) => (births + 1, archives),
                Action::Births(ref batch) => (births + batch.count(), archives),
                Action::Archive(ref archive) => (births, archives + archive.count()),
                Action::Shift { .. } | Action::Swap(_) | Action::Fallback(_) => {
                    (births, archives)
                }
            })
    }

    #[cfg(test)]
    pub(crate) fn strip_birth_count(&self) -> usize {
        self.phases.iter().filter(|phase| {
            matches!(&phase.action, Action::Birth(birth) if birth.trace_cut().0 == "strip_birth")
        }).count()
    }

    pub fn sample(&self, tick: usize, births: &[(usize, u64)]) -> Layout {
        if tick < self.opening_start {
            return Layout {
                tiles: vec![None; self.opening.tiles.len()],
                gutters: vec![None; self.opening.gutters.len()],
                columns: Vec::new(),
            };
        }
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        if !births.is_empty()
            && let Some(phase) = self.phases[..index].last().or(self.phases.get(index))
            && let Action::Fallback(motion) = &phase.action
        {
            let progress = if tick <= phase.start {
                0.0
            } else if tick >= phase.end {
                1.0
            } else {
                timing::progress(tick - phase.start, phase.end - phase.start)
            };
            return motion
                .sample_births(progress, births, |id| self.fallback_target(id, tick));
        }
        if !births.is_empty()
            && let Some(batch) = self.phases[..index].iter().find_map(|phase| {
                let Action::Births(batch) = &phase.action else {
                    return None;
                };
                batch
                    .has_override(births, |elapsed| elapsed < BIRTH_TICKS)
                    .then_some(batch)
            })
        {
            return batch.sample(tick, births);
        }
        if let Some(Phase {
            action: Action::Births(batch),
            ..
        }) = self.phases.get(index)
            && self.phases[..index]
                .last()
                .is_none_or(|prior| tick >= prior.end)
            && batch.has_override(births, |elapsed| elapsed > 0)
        {
            return batch.sample(tick, births);
        }
        if let Some((birth, elapsed)) = self.overridden_birth(tick, index, births) {
            let elapsed = usize::try_from(elapsed).expect("bounded birth");
            let duration = usize::try_from(BIRTH_TICKS).expect("bounded birth");
            return birth.sample(birth.progress(elapsed, duration));
        }
        let Some(phase) = self.phases[..index].last() else {
            return self.opening.clone();
        };
        if let Action::Births(batch) = &phase.action {
            return if tick >= phase.end && births.is_empty() {
                batch.settled()
            } else {
                batch.sample(tick, births)
            };
        }
        if let Action::Swap(swap) = &phase.action {
            return swap.sample(tick - phase.start);
        }
        let progress = if tick >= phase.end {
            1.0
        } else {
            let elapsed = tick.saturating_sub(phase.start);
            let duration = phase.end - phase.start;
            match &phase.action {
                Action::Birth(birth) => birth.progress(elapsed, duration),
                Action::Births(_) | Action::Swap(_) => {
                    unreachable!("sampled at its own phase ticks")
                }
                Action::Archive(_) | Action::Shift { .. } | Action::Fallback(_) => {
                    timing::progress(elapsed, duration)
                }
            }
        };
        phase.action.sample(progress)
    }
    fn fallback_target(
        &self,
        repository: usize,
        tick: usize,
    ) -> Option<(glam::Vec2, f32)> {
        self.phases.iter().find_map(|phase| {
            let Action::Fallback(motion) = &phase.action else {
                return None;
            };
            motion
                .birth_reference(repository, phase.end - phase.start)
                .map(|reference| {
                    (
                        reference,
                        timing::birth_ease(
                            tick.saturating_sub(phase.start).min(90),
                            90,
                        ),
                    )
                })
        })
    }

    fn overridden_birth(
        &self,
        tick: usize,
        next: usize,
        births: &[(usize, u64)],
    ) -> Option<(&Birth, u64)> {
        if births.is_empty() {
            return None;
        }
        self.phases.iter().enumerate().find_map(|(index, phase)| {
            let Action::Birth(birth) = &phase.action else {
                return None;
            };
            let &(_, elapsed) =
                births.iter().find(|&&(repo, _)| repo == birth.guest)?;
            let early = index == next
                && elapsed > 0
                && self.phases[..next]
                    .last()
                    .is_none_or(|prior| tick >= prior.end);
            let delayed =
                index + 1 == next && (elapsed < BIRTH_TICKS || tick < phase.end);
            (early || delayed).then_some((birth, elapsed))
        })
    }
}

fn observe_aspects(
    layout: &Layout,
    tick: usize,
    end: usize,
    eligible: &mut [bool],
    active: &mut [Option<AspectEpisode>],
    episodes: &mut Vec<AspectEpisode>,
) {
    for (repo, (tracked, entry)) in eligible.iter_mut().zip(active).enumerate() {
        if !*tracked {
            continue;
        }
        let peak = layout.tiles[repo].map_or(1.0, |tile| {
            let aspect = tile.ground_aspect();
            aspect.max(aspect.recip())
        });
        if peak > super::super::BOUND + 1e-6 {
            let entry = entry.get_or_insert(AspectEpisode {
                repository: repo,
                start: tick,
                end,
                peak,
            });
            entry.peak = entry.peak.max(peak);
        } else if let Some(finished) = entry.take() {
            episodes.push(AspectEpisode {
                end: tick,
                ..finished
            });
            *tracked = false;
        }
    }
}

fn birth_phase(
    current: &Layout,
    events: &mut std::iter::Peekable<impl Iterator<Item = LifecycleEvent> + Clone>,
    event: LifecycleEvent,
    packing: &Packing,
    policy: CompilePolicy,
    live_files: &[Vec<f32>],
    strips: bool,
) -> Option<Phase> {
    let snake = super::columns::snake_layout(current);
    let current = &snake;
    let LifecycleEvent {
        start,
        end: ready,
        repository,
        ..
    } = event;
    let empty = current.tiles.iter().all(Option::is_none);
    let next = events.peek().filter(|next| next.birth);
    let plan = |end: usize| {
        let ticks = end.checked_sub(start).filter(|&ticks| ticks > 0)?;
        let weights = birth_weights(live_files, ready);
        let space = packing.space();
        let forecast =
            &live_files[(ready + BIRTH_RANK_FORECAST_TICKS).min(live_files.len() - 1)];
        let birth = if strips
            && ticks == usize::try_from(BIRTH_TICKS).expect("bounded birth")
        {
            Birth::with_neighbours(current, space, repository, weights, forecast, ticks)
        } else {
            Birth::plan(current, space, repository, weights, forecast, ticks)
        }?;
        let action = Action::Birth(birth);
        Some(Phase { start, end, action })
    };
    if !empty
        && !matches!(
            policy,
            CompilePolicy::Serial | CompilePolicy::SharedArchives
        )
        && next.is_some_and(|next| next.start < ready)
    {
        if !matches!(
            policy,
            CompilePolicy::JointBirths | CompilePolicy::JointBirthsWithArchiveAspect
        ) && !current.columns.is_empty()
            && let Some(phase) = next.and_then(|next| plan(next.start))
        {
            return Some(phase);
        }
        return batch_births(
            packing,
            current.clone(),
            events,
            event,
            policy,
            live_files,
        );
    }
    let end = if empty {
        ready
    } else {
        next.map_or(ready, |next| ready.min(next.start))
    };
    plan(end)
}

fn batch_births(
    packing: &Packing,
    opening: Layout,
    events: &mut std::iter::Peekable<impl Iterator<Item = LifecycleEvent> + Clone>,
    LifecycleEvent {
        start,
        mut end,
        repository,
        ..
    }: LifecycleEvent,
    policy: CompilePolicy,
    live_files: &[Vec<f32>],
) -> Option<Phase> {
    let mut group = vec![(start, end, repository)];
    let mut probe = (*events).clone();
    while probe
        .peek()
        .is_some_and(|next| next.birth && next.start < end)
    {
        let LifecycleEvent {
            start: begin,
            end: ready,
            repository: guest,
            ..
        } = probe.next()?;
        end = end.max(ready);
        group.push((begin.max(start), ready, guest));
    }
    let weights = |tick| Some(birth_weights(live_files, tick));
    let space = packing.space();
    let (batch, consumed, end) = if matches!(
        policy,
        CompilePolicy::JointBirths | CompilePolicy::JointBirthsWithArchiveAspect
    ) {
        BirthBatch::plan(opening.clone(), space, &group, weights, false)
            .filter(|&(_, consumed, _)| consumed == group.len())
            .or_else(|| {
                BirthBatch::plan_together(opening.clone(), space, &group, weights)
            })
            .or_else(|| {
                BirthBatch::plan(opening.clone(), space, &group, weights, true)
                    .filter(|&(_, consumed, _)| consumed == group.len())
            })?
    } else {
        BirthBatch::plan(opening, space, &group, weights, false)?
    };
    for _ in 1..consumed {
        events.next()?;
    }
    Some(Phase {
        start,
        end,
        action: Action::Births(batch),
    })
}

fn birth_weights(live_files: &[Vec<f32>], ready: usize) -> &[f32] {
    &live_files[ready.saturating_add(1).min(live_files.len() - 1)]
}

fn archive_phase(
    packing: &Packing,
    current: &Layout,
    events: &mut std::iter::Peekable<impl Iterator<Item = LifecycleEvent>>,
    event: LifecycleEvent,
    start: usize,
    choice: CompileChoice,
    live_files: &[Vec<f32>],
) -> Option<Phase> {
    let CompileChoice {
        policy,
        archive_limit,
        ..
    } = choice;
    let LifecycleEvent {
        end, repository, ..
    } = event;
    let (start, departing) = archive_members(
        events,
        event,
        start,
        !matches!(policy, CompilePolicy::Serial),
        archive_limit,
    );
    let space = packing.space();
    let ticks = end - start;
    let fit = opening::count_scales(&live_files[start]);
    let motion = if current.tiles.iter().flatten().count() == departing.len() {
        Retirement::close_all(current, &departing, ticks)?
    } else if departing.len() == 1 {
        Retirement::plan(current.clone(), repository, space, ticks, fit).or_else(
            || {
                matches!(
                    policy,
                    CompilePolicy::ArchiveAspect
                        | CompilePolicy::JointBirthsWithArchiveAspect
                )
                .then(|| Retirement::lowest_peak(current, repository, space, ticks))
                .flatten()
            },
        )?
    } else {
        Retirement::together(current, &departing, space, ticks, fit).or_else(|| {
            matches!(
                policy,
                CompilePolicy::ArchiveAspect
                    | CompilePolicy::JointBirthsWithArchiveAspect
            )
            .then(|| {
                Retirement::together_lowest_peak(current, &departing, space, ticks)
            })
            .flatten()
        })?
    };
    let motion = if events.peek().is_none() {
        motion.finish_in_field(space, ticks)
    } else {
        motion
    };
    Some(Phase {
        start,
        end,
        action: Action::Archive(motion),
    })
}

fn archive_members(
    events: &mut std::iter::Peekable<impl Iterator<Item = LifecycleEvent>>,
    LifecycleEvent {
        start: requested,
        end,
        repository,
        ..
    }: LifecycleEvent,
    mut start: usize,
    share_windows: bool,
    limit: usize,
) -> (usize, Vec<usize>) {
    let mut departing = vec![repository];
    while events.peek().is_some_and(
        |&LifecycleEvent {
             start: other_start,
             end: other_end,
             birth,
             ..
         }| {
            let overlap = end.saturating_sub(start.max(other_start));
            !birth
                && ((other_start, other_end) == (requested, end)
                    || (share_windows
                        && departing.len() < limit
                        && other_end.abs_diff(end) <= 60
                        && overlap > 0
                        && overlap >= other_end - end))
        },
    ) {
        let other = events.next().unwrap();
        start = start.max(other.start);
        departing.push(other.repository);
    }
    (start, departing)
}

impl Action {
    fn sample(&self, progress: f32) -> Layout {
        match self {
            Self::Birth(birth) => birth.sample(progress),
            Self::Births(batch) => batch.settled(),
            Self::Swap(swap) => swap.sample(swap.duration()),
            Self::Archive(archive) => archive.sample(1.0 - progress),
            Self::Fallback(motion) => motion.sample(progress),
            Self::Shift { before, after, .. } => {
                if progress >= 1.0 {
                    after.clone()
                } else {
                    before.blend_edges(after, progress)
                }
            }
        }
    }
}

fn lifecycle_events(
    packing: &Packing,
    windows: &[(usize, usize)],
) -> Option<Vec<LifecycleEvent>> {
    let mut events = Vec::new();
    for (repo, &(start, end)) in windows.iter().enumerate() {
        if start < end {
            events.push(LifecycleEvent {
                start,
                end,
                repository: repo,
                birth: true,
            });
        }
    }
    for (repo, &exit) in packing.exits.iter().enumerate() {
        if let Some(exit) = exit
            && exit.start < exit.end
        {
            events.push(LifecycleEvent {
                start: usize::try_from(exit.start).ok()?,
                end: usize::try_from(exit.end).ok()?,
                repository: repo,
                birth: false,
            });
        }
    }
    Some(events)
}

struct PlanState<'a> {
    cursor: &'a mut Cursor,
    current: &'a mut Layout,
    phases: &'a mut Vec<Phase>,
}

fn insert_shifts(
    packing: &Packing,
    times: ReflowTimes<'_>,
    horizon: usize,
    stop: usize,
    next_birth: Option<BirthPreparation>,
    state: PlanState<'_>,
) -> Option<()> {
    let PlanState {
        cursor,
        current,
        phases,
    } = state;
    let idle = timing::reflow_ticks();
    while cursor.tick < stop {
        if !crate::tile_planner::budget::available() {
            return None;
        }
        let limit = motion_deadline(packing, times, current, *cursor, phases, stop)?;
        if let Some(event) = next_birth
            && let Some(route) = prepare_route(
                packing,
                times,
                current,
                cursor.tick,
                limit,
                PreparationGoal::Birth(event),
            )
        {
            extend_route(route, current, cursor, phases);
            continue;
        }
        let excess = opening::aspect_excess(current);
        let duration = (if excess > 1e-6 { idle / 2 } else { idle })
            .min(limit - cursor.tick)
            .min(horizon.saturating_sub(cursor.tick));
        if duration == 0 {
            break;
        }
        let (start, end) = (cursor.tick, cursor.tick + duration);
        let after = seam_target(packing, times, current, cursor, duration);
        let recovering = excess > 1e-6
            && after
                .as_ref()
                .is_some_and(|after| excess - opening::aspect_excess(after) > 1e-6);
        if !recovering
            && start >= cursor.next_exchange
            && (!cursor.no_exchanges || !current.columns.is_empty())
            && let Some(swap) =
                plan_rebalance(packing, times, current, start, horizon.min(limit))
        {
            let end = start + swap.duration();
            cursor.next_exchange = end;
            *current = swap.sample(swap.duration());
            phases.push(Phase {
                start,
                end,
                action: Action::Swap(Box::new(swap)),
            });
            cursor.tick = end;
            cursor.available = end;
            cursor.settled_at = None;
            continue;
        }
        if after.is_none()
            && let Some(route) = prepare_route(
                packing,
                times,
                current,
                start,
                horizon.min(limit),
                PreparationGoal::Settled,
            )
        {
            extend_route(route, current, cursor, phases);
            continue;
        }
        if let Some(after) = after {
            let before = std::mem::replace(current, after.clone());
            phases.push(Phase {
                start,
                end,
                action: Action::Shift { before, after },
            });
            cursor.settled_at = None;
            cursor.tick = end;
            continue;
        }
        wait_for_change(packing, times, current, cursor, phases, end)?;
    }
    cursor.settled_at = None;
    Some(())
}

fn count_changed_at(times: ReflowTimes<'_>, tick: usize) -> usize {
    times.live_files[..=tick]
        .windows(2)
        .rposition(|rows| rows[0] != rows[1])
        .map_or(0, |index| index + 1)
}

fn motion_deadline(
    packing: &Packing,
    times: ReflowTimes<'_>,
    current: &Layout,
    cursor: Cursor,
    phases: &[Phase],
    stop: usize,
) -> Option<usize> {
    let limit = if !cursor.no_exchanges
        && current.tiles.iter().any(Option::is_some)
        && !PreparationGoal::Settled.ready(current, cursor.tick, packing, times)
    {
        let changed = count_changed_at(times, cursor.tick);
        let lifecycle_grace = phases
            .iter()
            .rev()
            .find_map(|phase| {
                matches!(
                    phase.action,
                    Action::Birth(_) | Action::Births(_) | Action::Archive(_)
                )
                .then_some(phase.end + 150)
            })
            .unwrap_or(0);
        stop.min((changed + 600).max(lifecycle_grace))
    } else {
        stop
    };
    if cursor.tick >= limit {
        return None;
    }
    Some(limit)
}

fn wait_for_change(
    packing: &Packing,
    times: ReflowTimes<'_>,
    current: &Layout,
    cursor: &mut Cursor,
    phases: &[Phase],
    mut end: usize,
) -> Option<()> {
    let start = cursor.tick;
    if !cursor.no_exchanges
        && current.tiles.iter().any(Option::is_some)
        && opening::aspect_excess(current) <= 1e-6
        && !PreparationGoal::Settled.ready(current, start, packing, times)
    {
        let changed = count_changed_at(times, start);
        let last_phase = phases.last();
        let deadline = (changed + 150)
            .max(last_phase.map_or(0, |phase| phase.end + 150))
            .min(changed.max(last_phase.map_or(0, |phase| phase.start)) + 600);
        if start >= deadline {
            return None;
        }
        end = end.min(deadline);
        cursor.settled_at = None;
    } else {
        cursor.settled_at = Some(start);
    }
    cursor.tick = times.live_files[start + 1..=end]
        .iter()
        .position(|row| row != &times.live_files[start])
        .map_or(end, |offset| start + 1 + offset);
    Some(())
}

fn seam_target(
    packing: &Packing,
    times: ReflowTimes<'_>,
    current: &Layout,
    cursor: &Cursor,
    duration: usize,
) -> Option<Layout> {
    let start = cursor.tick;
    let end = start + duration;
    let weights = &times.live_files[end];
    let space = packing.space();
    if cursor
        .settled_at
        .is_some_and(|tick| &times.live_files[tick] == weights)
    {
        None
    } else if current.columns.is_empty() {
        opening::plan_shift(space, current, weights, duration).filter(|after| {
            opening::aspect_excess(current) > 1e-6
                || super::partition::admits_window(
                    current,
                    after,
                    &times.live_files[start..=end],
                    packing.gutter_scale,
                )
        })
    } else {
        fit_columns(packing, times, current, start, end).filter(|after| {
            after.tiles != current.tiles
                && super::swap::edge_travel(current, after)
                    <= super::swap::MAX_EDGE_STEP_PX
                        * timing::REFLOW_LINEAR_FRACTION
                        * crate::tile_planner::model::count(duration)
        })
    }
}

fn extend_route(
    route: Vec<Phase>,
    current: &mut Layout,
    cursor: &mut Cursor,
    phases: &mut Vec<Phase>,
) {
    for phase in route {
        *current = phase.action.sample(1.0);
        cursor.tick = phase.end;
        cursor.available = phase.end;
        phases.push(phase);
    }
    cursor.settled_at = None;
}
struct BirthNode {
    layout: Layout,
    parent: usize,
    motion: Option<Swap>,
    elapsed: usize,
    rounds: usize,
    visited: bool,
}

#[derive(Clone, Copy)]
enum PreparationGoal {
    Birth(BirthPreparation),
    Settled,
}

impl PreparationGoal {
    fn deadline(self, horizon: usize) -> usize {
        match self {
            Self::Birth(birth) => birth.event.end,
            Self::Settled => horizon.saturating_add(1),
        }
    }

    fn ready(
        self,
        layout: &Layout,
        tick: usize,
        packing: &Packing,
        times: ReflowTimes<'_>,
    ) -> bool {
        match self {
            Self::Birth(birth) => birth.ready(layout, tick, packing, times.live_files),
            Self::Settled => {
                super::partition::admits_window(
                    layout,
                    layout,
                    &times.live_files[tick..=tick],
                    packing.gutter_scale,
                ) && layout
                    .tiles
                    .iter()
                    .flatten()
                    .all(|tile| tile.is_settled_shape())
            }
        }
    }
}

fn fit_columns(
    packing: &Packing,
    times: ReflowTimes<'_>,
    from: &Layout,
    start: usize,
    end: usize,
) -> Option<Layout> {
    super::columns::fit(from, &times.live_files[start..=end], packing.gutter_scale)
}
fn prepare_route(
    packing: &Packing,
    times: ReflowTimes<'_>,
    from: &Layout,
    start: usize,
    horizon: usize,
    preparation: PreparationGoal,
) -> Option<Vec<Phase>> {
    if from.columns.is_empty() || !from.within_search_limit() {
        return None;
    }
    let deadline = preparation.deadline(horizon);
    if preparation.ready(from, start, packing, times) {
        return None;
    }
    let mut nodes = vec![BirthNode {
        layout: from.clone(),
        parent: 0,
        motion: None,
        elapsed: 0,
        rounds: 0,
        visited: false,
    }];
    let mut expansions = 0;
    for _ in 0..128 {
        if !crate::tile_planner::budget::available() {
            return None;
        }
        let index = nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| !node.visited)
            .min_by_key(|(_, node)| (node.rounds, node.elapsed))
            .map(|(index, _)| index)?;
        nodes[index].visited = true;
        let elapsed = nodes[index].elapsed;
        let rounds = nodes[index].rounds;
        let tick = start + elapsed;
        let completion = complete_preparation(
            packing,
            times,
            from,
            start,
            horizon,
            preparation,
            &nodes[index],
        );
        if let Some(completion) = completion {
            let mut route = preparation_route(&mut nodes, index, start)?;
            if let PreparationCompletion::Shift(phase) = completion {
                route.push(*phase);
            }
            if !route.is_empty() {
                return Some(route);
            }
        }
        if rounds == 4 || expansions == 64 || nodes.len() == 128 {
            continue;
        }
        expansions += 1;
        for motion in super::columns::birth_preparations(
            &nodes[index].layout,
            &times.live_files[tick],
            packing.gutter_scale,
            false,
        )
        .into_iter()
        .chain(qualified_rank_swaps(
            &nodes[index].layout,
            times,
            tick,
            packing.gutter_scale,
        )) {
            let finish = elapsed + motion.duration();
            if finish > MAX_BIRTH_PREPARATION_TICKS
                || start + finish >= deadline
                || start + finish > horizon
                || start + finish >= times.live_files.len()
            {
                continue;
            }
            let target = motion.sample(motion.duration());
            if nodes.iter().any(|node| {
                node.layout.columns == target.columns
                    && node.elapsed <= finish
                    && node.rounds <= rounds + 1
            }) {
                continue;
            }
            if nodes.len() == 128 {
                break;
            }
            nodes.push(BirthNode {
                layout: target,
                parent: index,
                motion: Some(motion),
                elapsed: finish,
                rounds: rounds + 1,
                visited: false,
            });
        }
    }
    None
}
fn preparation_route(
    nodes: &mut [BirthNode],
    index: usize,
    start: usize,
) -> Option<Vec<Phase>> {
    let mut route = Vec::new();
    let mut cursor = index;
    while cursor != 0 {
        let motion = nodes[cursor].motion.take()?;
        let parent = nodes[cursor].parent;
        route.push(Phase {
            start: start + nodes[parent].elapsed,
            end: start + nodes[cursor].elapsed,
            action: Action::Swap(Box::new(motion)),
        });
        cursor = parent;
    }
    route.reverse();
    Some(route)
}

enum PreparationCompletion {
    Ready,
    Shift(Box<Phase>),
}

fn complete_preparation(
    packing: &Packing,
    times: ReflowTimes<'_>,
    from: &Layout,
    start: usize,
    horizon: usize,
    preparation: PreparationGoal,
    node: &BirthNode,
) -> Option<PreparationCompletion> {
    let tick = start + node.elapsed;
    let deadline = preparation.deadline(horizon);
    [0, timing::reflow_ticks()].into_iter().find_map(|settle| {
        let finish = tick + settle;
        if finish >= deadline
            || finish > horizon
            || finish >= times.live_files.len()
            || finish - start > MAX_BIRTH_PREPARATION_TICKS
        {
            return None;
        }
        let target = if settle == 0 {
            node.layout.clone()
        } else {
            let mut seed = from.clone();
            seed.columns.clone_from(&node.layout.columns);
            match preparation {
                PreparationGoal::Birth(_) => super::columns::fit(
                    &seed,
                    &times.live_files[start..=finish],
                    packing.gutter_scale,
                )?,
                PreparationGoal::Settled => {
                    fit_columns(packing, times, &seed, start, finish)?
                }
            }
        };
        if !super::partition::admits_window(
            from,
            &target,
            &times.live_files[start..=finish],
            packing.gutter_scale,
        ) {
            return None;
        }
        if settle != 0 {
            let before = &node.layout;
            let field = super::retirement::gutter_bounds(before)?;
            if super::swap::edge_travel(before, &target)
                > super::swap::MAX_EDGE_STEP_PX
                    * timing::REFLOW_LINEAR_FRACTION
                    * crate::tile_planner::model::count(settle)
                || !super::compatible(&before.gutters, &target.gutters)
                || !(1..=settle).all(|offset| {
                    let frame =
                        before.blend_edges(&target, timing::progress(offset, settle));
                    super::retirement::fills_field(&frame, field)
                        && super::retirement::contained(&frame)
                        && frame
                            .tiles
                            .iter()
                            .flatten()
                            .all(|tile| tile.is_settled_shape())
                })
            {
                return None;
            }
        }
        if !preparation.ready(&target, finish, packing, times) {
            return None;
        }
        if settle == 0 {
            return Some(PreparationCompletion::Ready);
        }
        Some(PreparationCompletion::Shift(Box::new(Phase {
            start: tick,
            end: finish,
            action: Action::Shift {
                before: node.layout.clone(),
                after: target,
            },
        })))
    })
}

fn qualified_rank_swaps(
    from: &Layout,
    times: ReflowTimes<'_>,
    start: usize,
    gap: f32,
) -> Vec<Swap> {
    let Some(since) = start.checked_sub(SORT_DWELL_TICKS) else {
        return Vec::new();
    };
    let order: Vec<_> = from
        .columns
        .iter()
        .flat_map(super::columns::Column::members)
        .collect();
    let mut candidates = Vec::new();
    let mut pairs: Vec<[usize; 2]> = Vec::new();
    for neighbours in order.windows(2) {
        let pair = [neighbours[0], neighbours[1]];
        if !times.live_files[since..=start]
            .iter()
            .all(|row| row[pair[1]] > row[pair[0]] * (1.0 + SORT_TOLERANCE))
        {
            continue;
        }
        if let Some(motion) = Swap::exchange(from, &[pair], gap) {
            candidates.push(motion);
            if !pairs.iter().flatten().any(|id| pair.contains(id)) {
                pairs.push(pair);
            }
        }
    }
    if pairs.len() > 1
        && let Some(round) = Swap::exchange(from, &pairs, gap)
    {
        candidates.push(round);
    }
    candidates
}
fn column_rebalance(
    packing: &Packing,
    times: ReflowTimes<'_>,
    from: &Layout,
    start: usize,
    horizon: usize,
    since: usize,
) -> Option<Swap> {
    let order: Vec<_> = from
        .columns
        .iter()
        .flat_map(super::columns::Column::members)
        .collect();
    let mut pairs: Vec<[usize; 2]> = Vec::new();
    let mut round = None;
    for neighbours in order.windows(2) {
        let [leader, trailing] = [neighbours[0], neighbours[1]];
        if pairs
            .iter()
            .flatten()
            .any(|&id| id == leader || id == trailing)
            || !times.live_files[since..=start]
                .iter()
                .all(|row| row[trailing] > row[leader] * (1.0 + SORT_TOLERANCE))
        {
            continue;
        }
        pairs.push([leader, trailing]);
        let candidate =
            Swap::exchange(from, &pairs, packing.gutter_scale).filter(|swap| {
                let end = start + swap.duration();
                end <= horizon
                    && end < times.live_files.len()
                    && super::partition::admits_window(
                        from,
                        &swap.sample(swap.duration()),
                        &times.live_files[start..=end],
                        packing.gutter_scale,
                    )
            });
        if candidate.is_some() {
            round = candidate;
        } else {
            pairs.pop();
        }
    }
    round
}

fn plan_rebalance(
    packing: &Packing,
    times: ReflowTimes<'_>,
    from: &Layout,
    start: usize,
    horizon: usize,
) -> Option<Swap> {
    #[cfg(test)]
    if from.columns.is_empty() && !crate::tile_planner::diagnostics::exchanges_enabled()
    {
        return None;
    }
    if packing.gutter_scale < super::MOVING_GUTTER_PX || packing.labels.is_empty() {
        return None;
    }
    if !from.within_search_limit() {
        return None;
    }
    let since = start.checked_sub(SORT_DWELL_TICKS)?;
    if !from.columns.is_empty() {
        return column_rebalance(packing, times, from, start, horizon, since);
    }
    let active: Vec<_> = from
        .gutters
        .iter()
        .enumerate()
        .filter_map(|(i, cell)| cell.map(|cell| (i, cell)))
        .take(super::super::MAX_REBALANCE_TILES + 1)
        .collect();
    if active.len() > super::super::MAX_REBALANCE_TILES {
        return None;
    }
    for (index, &(a, first)) in active.iter().enumerate() {
        for &(b, second) in &active[index + 1..] {
            let axis = if (first.low.y - second.low.y).abs() < 1e-6
                && (first.high.y - second.high.y).abs() < 1e-6
            {
                0
            } else if (first.low.x - second.low.x).abs() < 1e-6
                && (first.high.x - second.high.x).abs() < 1e-6
            {
                1
            } else {
                continue;
            };
            let forward = if axis == 0 {
                first.low.x < second.low.x
            } else {
                first.low.y > second.low.y
            };
            let [leader, trailing] = if forward { [a, b] } else { [b, a] };
            if !times.live_files[since..=start]
                .iter()
                .all(|row| row[trailing] > row[leader] * (1.0 + SORT_TOLERANCE))
            {
                continue;
            }
            let to = from.swapped(a, b);
            let Some(swap) = Swap::plan(from, &to, packing.gutter_scale) else {
                continue;
            };
            let end = start + swap.duration();
            if end > horizon || end >= times.live_files.len() {
                continue;
            }
            if super::partition::admits_window(
                from,
                &swap.sample(swap.duration()),
                &times.live_files[start..=end],
                packing.gutter_scale,
            ) {
                return Some(swap);
            }
        }
    }
    None
}

fn clip_gutters(packing: &Packing, layout: &mut Layout) -> Option<()> {
    use super::retirement::{contained, fills_field};
    use glam::Vec2;
    let space = packing.space();
    let field = space.field(framing::MARGIN);
    let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
    for (tile, cell) in layout.tiles.iter_mut().zip(&mut layout.gutters) {
        *cell = cell.map(|cell| Tile {
            low: cell.low.max(field.low),
            high: cell.high.min(field.high),
        });
        *tile = cell.map(|cell| glass_in_cell(cell, field, field, padding));
    }
    (fills_field(layout, field)
        && contained(layout)
        && layout
            .tiles
            .iter()
            .flatten()
            .copied()
            .all(Tile::is_settled_shape))
    .then_some(())
}

pub(super) fn glass_in_cell(
    cell: Tile,
    field: Tile,
    glass: Tile,
    gap: glam::Vec2,
) -> Tile {
    use glam::Vec2;

    Tile {
        low: Vec2::select(cell.low.cmpeq(field.low), glass.low, cell.low + gap),
        high: Vec2::select(cell.high.cmpeq(field.high), glass.high, cell.high - gap),
    }
}

#[cfg(test)]
pub(crate) fn settled_glass_error_px(
    before: &Layout,
    after: &Layout,
    space: super::Space,
) -> f32 {
    use super::retirement::{fills_field, gutter_bounds, rectangle_bounds};
    use glam::Vec2;

    let Some(field) = gutter_bounds(after) else {
        return if after.tiles.iter().any(Option::is_some) {
            f32::INFINITY
        } else {
            0.0
        };
    };
    if !fills_field(after, field) {
        return f32::INFINITY;
    }
    let visible = if Some(field) == gutter_bounds(before) {
        rectangle_bounds(&before.tiles).unwrap()
    } else if field == space.field(super::super::GUTTER_MARGIN) {
        space.field(framing::MARGIN)
    } else {
        return f32::INFINITY;
    };
    let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
    let pixels = framing::VIEWPORT * 0.5;
    after
        .tiles
        .iter()
        .zip(&after.gutters)
        .map(|(&glass, &cell)| match (glass, cell) {
            (Some(glass), Some(cell)) => {
                let expected = glass_in_cell(cell, field, visible, padding);
                let error = (glass.low - expected.low)
                    .abs()
                    .max((glass.high - expected.high).abs());
                (error * pixels).max_element()
            }
            (None, None) => 0.0,
            _ => f32::INFINITY,
        })
        .fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile_planner::layout::packing::Space;
    use glam::Vec2;

    fn rank_swap(live_files: &[Vec<f32>], start: usize) -> Option<Swap> {
        let cells = [-240.0, 0.0].map(|x| {
            super::super::swap::Rect {
                low: glam::DVec2::new(x, -120.0),
                high: glam::DVec2::new(x + 240.0, 120.0),
            }
            .tile()
        });
        let from = Layout {
            columns: Vec::new(),
            tiles: vec![None, Some(cells[0]), Some(cells[1])],
            gutters: vec![None, Some(cells[0]), Some(cells[1])],
        };
        let packing = Packing {
            gutter_scale: 4.0,
            labels: vec!["absent".into(), "leader".into(), "trailing".into()],
            ..Packing::default()
        };
        plan_rebalance(
            &packing,
            ReflowTimes { live_files },
            &from,
            start,
            live_files.len() - 1,
        )
    }

    #[test]
    fn rank_swap_requires_strict_tolerance_and_unbroken_dwell() {
        let mut counts = vec![vec![0.0, 100.0, 116.0]; 901];
        assert!(rank_swap(&counts, 179).is_none());
        assert!(rank_swap(&counts, 180).is_some());
        counts[100][2] = 115.0;
        assert!(rank_swap(&counts, 180).is_none());
        assert!(rank_swap(&counts, 281).is_some());
        assert!(rank_swap(&vec![vec![0.0, 100.0, 115.0]; 901], 180).is_none());
    }

    #[test]
    fn rank_swap_rejects_an_unfair_fixed_slot_endpoint() {
        assert!(rank_swap(&vec![vec![0.0, 100.0, 200.0]; 901], 180).is_none());
    }

    #[test]
    fn local_aspect_recovery_precedes_reordering() {
        let pixels = framing::VIEWPORT * 0.5;
        let cells =
            [(-725.0, 175.0), (175.0, 475.0), (475.0, 725.0)].map(|(low, high)| {
                Some(Tile {
                    low: Vec2::new(low, -100.0) / pixels,
                    high: Vec2::new(high, 100.0) / pixels,
                })
            });
        let mut current = Layout {
            columns: Vec::new(),
            tiles: cells
                .iter()
                .map(|cell| {
                    cell.map(|cell| Tile {
                        low: cell.low + Vec2::splat(2.0) / pixels,
                        high: cell.high - Vec2::splat(2.0) / pixels,
                    })
                })
                .collect(),
            gutters: cells.into(),
        };
        let packing = Packing {
            growth: 1.5,
            gutter_scale: 4.0,
            labels: vec!["a".into(), "b".into(), "c".into()],
            ..Packing::default()
        };
        let live_files = vec![vec![1.0; 3]; 901];
        let times = ReflowTimes {
            live_files: &live_files,
        };
        let mut cursor = Cursor {
            tick: 240,
            ..Cursor::default()
        };
        let mut phases = Vec::new();
        insert_shifts(
            &packing,
            times,
            900,
            900,
            None,
            PlanState {
                cursor: &mut cursor,
                current: &mut current,
                phases: &mut phases,
            },
        );
        let Action::Shift { before, after } = &phases[0].action else {
            panic!("local repair must precede discretionary relocation");
        };
        assert!(opening::aspect_excess(after) < opening::aspect_excess(before));
    }

    #[test]
    fn single_host_birth_wins_when_a_strip_prevents_a_capped_archive() {
        let half = Vec2::new(480.0, 209.6) / framing::VIEWPORT;
        let field = Tile {
            low: -half,
            high: half,
        };
        let mut donors = [field; 2];
        donors[0].high.x = 0.0;
        donors[1].low.x = 0.0;
        let space = Space::new(4.0, 1.0);
        let padding = Vec2::splat(space.gap) / framing::VIEWPORT;
        let donor_tiles = donors.map(|cell| glass_in_cell(cell, field, field, padding));
        let opening = Layout {
            columns: Vec::new(),
            tiles: vec![Some(donor_tiles[0]), Some(donor_tiles[1]), None],
            gutters: vec![Some(donors[0]), Some(donors[1]), None],
        };
        let ready = [10.0, 10.0, 1.0];
        let single = Birth::plan(&opening, space, 2, &ready, &ready, 90)
            .unwrap()
            .sample(1.0);
        let departing = donor_tiles
            .iter()
            .enumerate()
            .find(|&(index, &tile)| single.tiles[index] == Some(tile))
            .unwrap()
            .0;
        let mut exits = vec![None; 3];
        exits[departing] = Some(crate::tile_planner::model::RepositoryExit {
            start: 90,
            end: 330,
        });
        let packing = Packing {
            growth: 1.0,
            gutter_scale: 4.0,
            exits,
            ..Packing::default()
        };
        let windows = [(0, 0), (0, 0), (0, 90)];
        let mut files = vec![ready.to_vec(); 331];
        files[210..].fill(vec![10.0, 10.0, 80.0]);
        let times = ReflowTimes { live_files: &files };
        let events = lifecycle_events(&packing, &windows).unwrap();
        assert!(
            Program::compile(
                &packing,
                opening.clone(),
                &events,
                times,
                CompilePolicy::Serial,
                usize::MAX,
                true,
            )
            .is_none()
        );
        let plan = Program::plan(&packing, opening, &windows, times).unwrap();
        assert_eq!(plan.sample(90, &[]).tiles, single.tiles);
        assert!(plan.sample(330, &[]).tiles[departing].is_none());
        assert!(plan.aspect_episodes(330).is_empty());
    }

    #[test]
    fn left_tile_exits_beside_two_stacked_tiles() {
        let half = Vec2::new(800.0, 400.0) / framing::VIEWPORT;
        let field = Tile {
            low: -half,
            high: half,
        };
        let cells = [
            Tile {
                high: Vec2::new(0.0, half.y),
                ..field
            },
            Tile {
                low: Vec2::new(0.0, -half.y),
                high: Vec2::new(half.x, 0.0),
            },
            Tile {
                low: Vec2::ZERO,
                ..field
            },
        ];
        let opening = Layout {
            columns: Vec::new(),
            tiles: cells.map(Some).into(),
            gutters: cells.map(Some).into(),
        };
        let counts = vec![1.0; 3];
        let packing = Packing {
            growth: 1.0,
            ..Packing::default()
        };
        let plan = Program::compile(
            &packing,
            opening,
            &[LifecycleEvent {
                start: 0,
                end: 240,
                repository: 0,
                birth: false,
            }],
            ReflowTimes {
                live_files: &vec![counts; 241],
            },
            CompilePolicy::ArchiveAspect,
            usize::MAX,
            true,
        )
        .unwrap();
        assert_eq!(plan.counts(), (0, 1));
        assert!(plan.sample(120, &[]).tiles[0].unwrap().area() < cells[0].area());
        assert!(plan.sample(240, &[]).tiles[0].is_none());
        let episodes = plan.aspect_episodes(240);
        assert_eq!(episodes.len(), 2);
        assert!(episodes.iter().all(|episode| {
            episode.start < 240
                && episode.end == 240
                && (episode.peak - 4.0).abs() < 0.01
        }));
    }

    #[test]
    fn joint_birth_opens_both_tiles_by_the_first_service() {
        let space = Space::new(4.0, 1.0);
        let field = Tile {
            low: Vec2::new(-0.4, -0.3),
            high: Vec2::new(0.4, 0.3),
        };
        let opening = Layout {
            columns: Vec::new(),
            tiles: vec![Some(field), None, None],
            gutters: vec![Some(field), None, None],
        };
        let weights = [1.0; 3];
        let (batch, guests, end) = BirthBatch::plan_together(
            opening,
            space,
            &[(59, 149, 1), (67, 157, 2)],
            |_| Some(&weights),
        )
        .unwrap();
        assert_eq!((guests, end), (2, 149));
        assert_eq!(batch.sample(59, &[]).tiles, vec![Some(field), None, None]);
        assert!(batch.sample(end, &[]).tiles.iter().all(Option::is_some));
    }

    #[test]
    fn opposite_opening_cuts_accept_independent_presentation_progress() {
        use super::super::{retirement, swap};

        let space = Space::new(4.0, 1.0);
        let field = space.field(framing::MARGIN);
        let opening = Layout {
            columns: Vec::new(),
            tiles: vec![Some(field), None, None],
            gutters: vec![Some(field), None, None],
        };
        let weights = vec![1.0; 3];
        let packing = Packing {
            gutter_scale: space.gap,
            growth: space.growth,
            ..Packing::default()
        };
        let events = [
            LifecycleEvent {
                start: 59,
                end: 149,
                repository: 1,
                birth: true,
            },
            LifecycleEvent {
                start: 67,
                end: 157,
                repository: 2,
                birth: true,
            },
        ];
        let plan = Program::compile(
            &packing,
            opening,
            &events,
            ReflowTimes {
                live_files: &vec![weights; 158],
            },
            CompilePolicy::SharedLifecycle,
            usize::MAX,
            true,
        )
        .unwrap();
        assert_eq!(plan.counts(), (2, 0));
        assert_eq!(
            plan.sample(149, &[]).tiles[1],
            plan.sample(157, &[]).tiles[1]
        );
        for presentation in [false, true] {
            let mut previous = plan.sample(59, &[]);
            for tick in 60_usize..=157 {
                let early = [(2, u64::try_from(tick.saturating_sub(63)).unwrap())];
                let overrides = if presentation { &early[..] } else { &[] };
                let current = plan.sample(tick, overrides);
                assert!(swap::edge_travel(&previous, &current) <= 8.0, "{tick}");
                assert!(retirement::fills_field(&current, field), "{tick}");
                assert!(retirement::contained(&current), "{tick}");
                previous = current;
            }
        }
    }

    #[test]
    fn a_late_birth_compiles_after_a_large_opening_cohort() {
        const OPENING: usize = 193;
        const READY: usize = 130;
        let weights = vec![1.0; OPENING + 1];
        let mut births = vec![0; OPENING + 1];
        births[OPENING] = usize::MAX;
        let (opening, space) =
            opening::bands(Space::new(4.0, 1.0), &weights, &births).unwrap();
        let packing = Packing {
            gutter_scale: space.gap,
            growth: space.growth,
            labels: (0..=OPENING).map(|repo| repo.to_string()).collect(),
            ..Packing::default()
        };
        let mut windows = vec![(0, 1); OPENING];
        windows.push((2, READY));
        let live_files = vec![weights; READY + 1];
        let plan = Program::plan(
            &packing,
            opening,
            &windows,
            ReflowTimes {
                live_files: &live_files,
            },
        )
        .unwrap();
        assert_eq!(plan.counts(), (1, 0));
        assert!(plan.sample(0, &[]).tiles[OPENING].is_none());
        let settled = plan.sample(READY, &[]);
        assert!(settled.tiles.iter().all(Option::is_some));
        assert!(super::super::retirement::fills_field(
            &settled,
            plan.field()
        ));
    }

    #[test]
    fn flat_allocation_catches_up_after_a_bulk_import_in_view() {
        let (initial, settled) = bulk_import_shares(1_220);
        assert!(initial < 0.72, "initial share {initial:.3}");
        assert!(
            (settled - 2.0 / 3.0).abs() < 0.05,
            "import share {settled:.3}"
        );
    }

    #[test]
    fn a_later_import_grows_a_birth_without_reserving_its_future_files() {
        let (initial, settled) = bulk_import_shares(1_400);
        assert!(initial < 0.18, "initial share {initial:.3}");
        assert!(settled > 1.0 / 3.0, "import share {settled:.3}");
    }

    fn bulk_import_shares(import: usize) -> (f32, f32) {
        const BIRTH: usize = 1_120;
        const END: usize = 2_600;
        let packing = Packing {
            gutter_scale: 4.0,
            growth: 1.0,
            labels: (0..3).map(|id| id.to_string()).collect(),
            ..Packing::default()
        };
        let (mut opening, _) =
            opening::bands(packing.space(), &[25.0, 25.0, 1.0], &[0, 0, usize::MAX])
                .unwrap();
        clip_gutters(&packing, &mut opening).unwrap();
        let events = [LifecycleEvent {
            start: BIRTH - 90,
            end: BIRTH,
            repository: 2,
            birth: true,
        }];
        let live_files: Vec<_> = (0..=END)
            .map(|tick| vec![25.0, 25.0, if tick < import { 1.0 } else { 100.0 }])
            .collect();
        let plan = Program::compile(
            &packing,
            opening,
            &events,
            ReflowTimes {
                live_files: &live_files,
            },
            CompilePolicy::Serial,
            usize::MAX,
            true,
        )
        .unwrap();
        let arrival = plan.sample(BIRTH, &[]);
        let final_layout = plan.sample(END, &[]);
        let share = |layout: Layout| {
            let area = layout.tiles[2].unwrap().area();
            area / layout
                .tiles
                .into_iter()
                .flatten()
                .map(Tile::area)
                .sum::<f32>()
        };
        (share(arrival), share(final_layout))
    }

    #[test]
    fn nearly_simultaneous_archives_can_share_their_overlapping_window() {
        let packing = Packing {
            gutter_scale: 4.0,
            growth: 1.0,
            labels: (0..3).map(|id| id.to_string()).collect(),
            ..Packing::default()
        };
        let gap = Vec2::splat(4.0) / framing::VIEWPORT;
        let edges = [-0.9, -0.3, 0.3, 0.9];
        let cells: Vec<_> = edges
            .windows(2)
            .map(|pair| Tile {
                low: Vec2::new(pair[0], -0.6),
                high: Vec2::new(pair[1], 0.6),
            })
            .collect();
        let opening = Layout {
            columns: Vec::new(),
            tiles: cells
                .iter()
                .map(|cell| {
                    Some(Tile {
                        low: cell.low + gap,
                        high: cell.high - gap,
                    })
                })
                .collect(),
            gutters: cells.into_iter().map(Some).collect(),
        };
        let events = [
            LifecycleEvent {
                start: 20,
                end: 260,
                repository: 0,
                birth: false,
            },
            LifecycleEvent {
                start: 23,
                end: 263,
                repository: 2,
                birth: false,
            },
        ];
        let live_files = vec![vec![20.0; 3]; 264];
        assert!(
            Program::compile(
                &packing,
                opening.clone(),
                &events,
                ReflowTimes {
                    live_files: &live_files,
                },
                CompilePolicy::Serial,
                usize::MAX,
                true,
            )
            .is_none()
        );
        let plan = Program::compile(
            &packing,
            opening,
            &events,
            ReflowTimes {
                live_files: &live_files,
            },
            CompilePolicy::SharedArchives,
            usize::MAX,
            true,
        )
        .unwrap();
        assert_eq!(plan.counts(), (0, 2));
        assert_eq!(plan.phases.len(), 1);
        let phase = &plan.phases[0];
        assert_eq!((phase.start, phase.end), (23, 260));
        assert!(plan.sample(259, &[]).tiles.iter().all(Option::is_some));
        assert_eq!(
            plan.sample(260, &[])
                .tiles
                .iter()
                .filter(|tile| tile.is_some())
                .count(),
            1
        );
    }
}
