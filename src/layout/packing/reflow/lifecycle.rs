use super::{
    Layout,
    birth::{Birth, BirthBatch},
    glide::Glide,
    opening,
    retirement::Retirement,
    timing,
};
use crate::{
    layout::packing::{Packing, Tile},
    model::{BIRTH_TICKS, framing},
};

#[cfg(test)]
pub(in crate::layout::packing) mod diagnostics;

const MIN_REBALANCE_INTERVAL_TICKS: usize = 10 * 60;

#[derive(Clone, Copy)]
pub(in crate::layout::packing) struct ReflowTimes<'a> {
    pub live_files: &'a [Vec<f32>],
    #[cfg(test)]
    pub writes: &'a [Vec<usize>],
}

#[derive(Debug)]
pub(in crate::layout::packing) struct Program {
    opening: Layout,
    phases: Vec<Phase>,
    service_shifts: Option<Vec<(u64, u64)>>,
}

#[derive(Clone, Copy)]
pub(in crate::layout::packing) struct AspectEpisode {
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
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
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
    Glide(Box<Glide>),
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
enum CompilePolicy {
    Serial,
    SharedArchives,
    SharedLifecycle,
    JointBirths,
    ArchiveAspect,
    JointBirthsWithArchiveAspect,
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
struct CompileChoice {
    policy: CompilePolicy,
    archive_limit: usize,
    strips: bool,
}

#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
struct Cursor {
    available: usize,
    tick: usize,
    next_exchange: usize,
    settled_at: Option<usize>,
    #[cfg_attr(test, serde(default))]
    no_exchanges: bool,
    #[cfg_attr(test, serde(default))]
    imbalance_since: Option<usize>,
}

impl Program {
    pub(in crate::layout::packing) fn stationary(opening: Layout) -> Self {
        Self {
            opening,
            phases: Vec::new(),
            service_shifts: None,
        }
    }

    pub(in crate::layout::packing) fn retained_bytes(
        repositories: u128,
        ticks: u128,
    ) -> u128 {
        let layout = repositories * (2 * std::mem::size_of::<Option<Tile>>()) as u128;
        (std::mem::size_of::<Self>() + 2 * std::mem::size_of::<usize>()) as u128
            + layout
            + repositories * std::mem::size_of::<usize>() as u128
            + (2 * repositories + ticks / timing::reflow_ticks() as u128)
                * (std::mem::size_of::<Phase>() as u128 + 2 * layout + 32)
            + (ticks / MIN_REBALANCE_INTERVAL_TICKS as u128 + 1)
                * Glide::retained_bytes(repositories)
    }

    pub(in crate::layout::packing) fn plan(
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
        let mut inset = opening.clone();
        let fields = if packing.labels.len() > 1 {
            [
                clip_gutters(packing, &mut opening).map(|()| opening),
                inset_field(packing, &mut inset).map(|()| inset),
            ]
        } else {
            [Some(opening), None]
        };
        let archives = events.iter().filter(|event| !event.birth).count();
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
                policies.iter().find_map(|&policy| {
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
        #[cfg(test)]
        diagnostics::attempt(choice, events, &packing.labels);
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
        #[cfg(test)]
        let event_count = events.len();
        let mut events = events.iter().copied().peekable();
        while let Some(event) = events.next() {
            let LifecycleEvent {
                start,
                end,
                repository,
                birth,
            } = event;
            #[cfg(test)]
            diagnostics::pending_event(event_count - events.len() - 1);
            insert_shifts(
                packing,
                times,
                start,
                stop,
                cursor,
                &mut current,
                &mut phases,
            );
            if start.max(cursor.available) >= stop {
                return Some(Self {
                    opening,
                    phases,
                    service_shifts: None,
                });
            }
            if birth && start == 0 && current.tiles[repository].is_some() {
                continue;
            }
            let overlap = matches!(
                choice.policy,
                CompilePolicy::SharedLifecycle
                    | CompilePolicy::JointBirths
                    | CompilePolicy::ArchiveAspect
                    | CompilePolicy::JointBirthsWithArchiveAspect
            );
            if birth && cursor.available > start && !overlap {
                return None;
            }
            let start = start.max(cursor.available);
            if start >= end {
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
                )?
            } else {
                archive_phase(
                    packing,
                    &current,
                    &mut events,
                    event,
                    start,
                    choice.policy,
                    choice.archive_limit,
                )?
            };
            current = phase.action.sample(1.0);
            cursor.available = phase.end;
            cursor.tick = phase.end;
            cursor.settled_at = None;
            phases.push(phase);
        }
        #[cfg(test)]
        diagnostics::pending_event(event_count);
        insert_shifts(
            packing,
            times,
            live_files.len() - 1,
            stop,
            cursor,
            &mut current,
            &mut phases,
        );
        Some(Self {
            opening,
            phases,
            service_shifts: None,
        })
    }

    pub(in crate::layout::packing) fn seam_shifts(
        &self,
    ) -> impl Iterator<Item = (u64, u64)> + '_ {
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

    pub(in crate::layout::packing) fn rebalances(
        &self,
    ) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.phases
            .iter()
            .filter(|phase| matches!(phase.action, Action::Glide(_)))
            .map(|phase| (phase.start as u64, phase.end as u64))
    }

    pub(in crate::layout::packing) fn exchanges(
        &self,
        tick: usize,
        repository: usize,
    ) -> bool {
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        self.phases[..index].last().is_some_and(|phase| {
            if tick < phase.end
                && let Action::Glide(glide) = &phase.action
            {
                return glide.contains(repository);
            }
            false
        })
    }

    pub(in crate::layout::packing) fn swap_gaps(
        &self,
    ) -> impl Iterator<Item = (usize, usize, Vec<usize>, f32, usize)> + '_ {
        self.phases.iter().filter_map(|phase| {
            let Action::Glide(glide) = &phase.action else {
                return None;
            };
            let (peak, uncovered) = glide.gaps();
            Some((
                phase.start,
                phase.end,
                glide.repositories(),
                peak,
                uncovered,
            ))
        })
    }

    pub(in crate::layout::packing) fn last_tick(&self) -> usize {
        self.phases.last().map_or(0, |phase| phase.end)
    }

    pub(in crate::layout::packing) fn aspect_episodes(
        &self,
        end: usize,
    ) -> Vec<AspectEpisode> {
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

    pub(in crate::layout::packing) fn shifting(&self, tick: usize) -> bool {
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        self.phases[..index].last().is_some_and(|phase| {
            tick < phase.end
                && matches!(phase.action, Action::Shift { .. } | Action::Glide(_))
        })
    }

    pub(in crate::layout::packing) fn expanding_neighbours(
        &self,
        repository: usize,
    ) -> Vec<bool> {
        let phase = self.phases.iter().find(|phase| match &phase.action {
            Action::Birth(birth) => birth.guest == repository,
            Action::Births(batch) => batch.has_guest(repository),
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
    pub(in crate::layout::packing) fn field(&self) -> Tile {
        super::retirement::gutter_bounds(&self.opening).unwrap()
    }

    #[cfg(test)]
    pub(in crate::layout::packing) fn settled_glass_error_px(
        &self,
        space: super::Space,
    ) -> f32 {
        std::iter::once(self.opening.clone())
            .chain(self.phases.iter().map(|phase| phase.action.sample(1.0)))
            .map(|layout| settled_glass_error_px(&self.opening, &layout, space))
            .fold(0.0, f32::max)
    }

    #[cfg(test)]
    pub(in crate::layout::packing) fn counts(&self) -> (usize, usize) {
        self.phases
            .iter()
            .fold((0, 0), |(births, archives), phase| match phase.action {
                Action::Birth(_) => (births + 1, archives),
                Action::Births(ref batch) => (births + batch.count(), archives),
                Action::Archive(ref archive) => (births, archives + archive.count()),
                Action::Shift { .. } | Action::Glide(_) => (births, archives),
            })
    }

    #[cfg(test)]
    pub(in crate::layout::packing) fn strip_birth_count(&self) -> usize {
        self.phases.iter().filter(|phase| {
            matches!(&phase.action, Action::Birth(birth) if birth.trace_cut().0 == "strip_birth")
        }).count()
    }

    pub(in crate::layout::packing) fn sample(
        &self,
        tick: usize,
        births: &[(usize, u64)],
    ) -> Layout {
        let index = self.phases.partition_point(|phase| phase.start <= tick);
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
        if let Action::Glide(glide) = &phase.action {
            return glide.sample(tick - phase.start);
        }
        let progress = if tick >= phase.end {
            1.0
        } else {
            let elapsed = tick.saturating_sub(phase.start);
            let duration = phase.end - phase.start;
            match &phase.action {
                Action::Birth(birth) => birth.progress(elapsed, duration),
                Action::Births(_) | Action::Glide(_) => {
                    unreachable!("sampled at its own phase ticks")
                }
                Action::Archive(_) | Action::Shift { .. } => {
                    timing::progress(elapsed, duration)
                }
            }
        };
        phase.action.sample(progress)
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
    let LifecycleEvent {
        start,
        end: ready,
        repository,
        ..
    } = event;
    let empty = current.tiles.iter().all(Option::is_none);
    let next = events.peek().filter(|next| next.birth);
    if !empty
        && !matches!(
            policy,
            CompilePolicy::Serial | CompilePolicy::SharedArchives
        )
        && next.is_some_and(|next| next.start < ready)
    {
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
    let ticks = end.checked_sub(start).filter(|&ticks| ticks > 0)?;
    let weights = birth_weights(live_files, ready);
    let space = packing.space();
    let forecast =
        &live_files[(end + timing::reflow_ticks()).min(live_files.len() - 1)];
    let birth =
        if strips && ticks == usize::try_from(BIRTH_TICKS).expect("bounded birth") {
            Birth::with_neighbours(current, space, repository, weights, forecast, ticks)
        } else {
            Birth::plan(current, space, repository, weights, forecast, ticks)
        }?;
    let action = Action::Birth(birth);
    Some(Phase { start, end, action })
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
    policy: CompilePolicy,
    archive_limit: usize,
) -> Option<Phase> {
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
    let fit = opening::glyph_scales(packing, start.min(packing.samples.len() - 1));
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
            Self::Glide(glide) => glide.sample(glide.duration()),
            Self::Archive(archive) => archive.sample(1.0 - progress),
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

fn insert_shifts(
    packing: &Packing,
    times: ReflowTimes<'_>,
    horizon: usize,
    stop: usize,
    cursor: &mut Cursor,
    current: &mut Layout,
    phases: &mut Vec<Phase>,
) {
    let idle = timing::reflow_ticks();
    let space = packing.space();
    while cursor.tick < stop {
        let excess = opening::aspect_excess(current);
        let duration = if excess > 1e-6 { idle / 2 } else { idle };
        if horizon.saturating_sub(cursor.tick) < duration {
            break;
        }
        #[cfg(test)]
        diagnostics::checkpoint(*cursor, current);
        let (start, end) = (cursor.tick, cursor.tick + duration);
        let weights = &times.live_files[end];
        let after = if cursor
            .settled_at
            .is_some_and(|tick| &times.live_files[tick] == weights)
        {
            None
        } else {
            opening::plan_shift(space, current, weights, duration)
        };
        let recovering = excess > 1e-6
            && after
                .as_ref()
                .is_some_and(|after| excess - opening::aspect_excess(after) > 1e-6);
        let imbalanced =
            super::partition::needed(current, &times.live_files[start], packing.growth);
        if !imbalanced {
            cursor.imbalance_since = None;
        }
        if imbalanced
            && !recovering
            && start >= *cursor.imbalance_since.get_or_insert(start) + idle
            && start >= cursor.next_exchange
            && !cursor.no_exchanges
            && let Some(glide) =
                plan_rebalance(packing, times, current, start, horizon.min(stop))
        {
            cursor.next_exchange = start + MIN_REBALANCE_INTERVAL_TICKS;
            let end = start + glide.duration();
            *current = glide.sample(glide.duration());
            phases.push(Phase {
                start,
                end,
                action: Action::Glide(Box::new(glide)),
            });
            cursor.tick = end;
            cursor.available = end;
            cursor.settled_at = None;
            cursor.imbalance_since = None;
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
        cursor.settled_at = Some(end);
        cursor.tick = end;
    }
    #[cfg(test)]
    diagnostics::checkpoint(*cursor, current);
    cursor.settled_at = None;
}

fn plan_rebalance(
    packing: &Packing,
    times: ReflowTimes<'_>,
    from: &Layout,
    start: usize,
    horizon: usize,
) -> Option<Glide> {
    #[cfg(test)]
    if !diagnostics::exchanges_enabled() {
        return None;
    }
    if packing.gutter_scale < super::MOVING_GUTTER_PX || packing.labels.is_empty() {
        return None;
    }
    let mut remaining = super::glide::Budget::default();
    let mut settlement = start;
    for _ in 0..3 {
        let mut retry = None;
        for to in super::partition::candidates(
            from,
            &times.live_files[start..=settlement],
            &packing.labels,
            packing.gutter_scale,
        ) {
            let Some(glide) = Glide::plan(from, &to, &mut remaining) else {
                continue;
            };
            let end = start + glide.duration();
            if end > horizon || end >= times.live_files.len() {
                continue;
            }
            if super::partition::admits_window(
                from,
                &glide.sample(glide.duration()),
                &times.live_files[start..=end],
            ) {
                return Some(glide);
            }
            retry = Some(end);
        }
        let next = retry?;
        if next == settlement {
            break;
        }
        settlement = next;
    }
    None
}

fn inset_field(packing: &Packing, layout: &mut Layout) -> Option<()> {
    use super::retirement::{gutter_bounds, rectangle_bounds};
    use bevy::math::Vec2;

    let outer = gutter_bounds(layout)?;
    let glass = rectangle_bounds(&layout.tiles)?;
    let space = packing.space();
    let field = space.field(framing::MARGIN);
    let scale = ((field.high - field.low) / (outer.high - outer.low)).min_element();
    let origin = outer.low.midpoint(outer.high);
    let centre = field.low.midpoint(field.high);
    let inset = |rect: Tile| Tile {
        low: (centre + (rect.low - origin) * scale).max(field.low),
        high: (centre + (rect.high - origin) * scale).min(field.high),
    };
    let (outer, glass) = (inset(outer), inset(glass));
    let gap = Vec2::splat(space.gap) / framing::VIEWPORT;
    for (tile, cell) in layout.tiles.iter_mut().zip(&mut layout.gutters) {
        *cell = cell.map(inset);
        *tile = cell.map(|cell| glass_in_cell(cell, outer, glass, gap));
    }
    layout
        .tiles
        .iter()
        .flatten()
        .copied()
        .all(Tile::is_settled_shape)
        .then_some(())
}

fn clip_gutters(packing: &Packing, layout: &mut Layout) -> Option<()> {
    use super::retirement::{contained, fills_field};
    use bevy::math::Vec2;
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
    gap: bevy::math::Vec2,
) -> Tile {
    use bevy::math::Vec2;

    Tile {
        low: Vec2::select(cell.low.cmpeq(field.low), glass.low, cell.low + gap),
        high: Vec2::select(cell.high.cmpeq(field.high), glass.high, cell.high - gap),
    }
}

#[cfg(test)]
pub(in crate::layout::packing) fn settled_glass_error_px(
    before: &Layout,
    after: &Layout,
    space: super::Space,
) -> f32 {
    use super::retirement::{fills_field, gutter_bounds, rectangle_bounds};
    use bevy::math::Vec2;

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
    use crate::layout::{
        RepositoryRegion, outline,
        packing::{Input, Inputs, Sample, Space},
    };
    use bevy::math::Vec2;

    #[test]
    fn local_aspect_recovery_precedes_an_available_rebalance() {
        let pixels = framing::VIEWPORT * 0.5;
        let cells =
            [(-725.0, 175.0), (175.0, 475.0), (475.0, 725.0)].map(|(low, high)| {
                Some(Tile {
                    low: Vec2::new(low, -100.0) / pixels,
                    high: Vec2::new(high, 100.0) / pixels,
                })
            });
        let mut current = Layout {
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
            labels: vec!["a".into(), "b".into(), "c".into()].into(),
            ..Packing::default()
        };
        let live_files = vec![vec![1.0; 3]; 901];
        let times = ReflowTimes {
            live_files: &live_files,
            writes: &[],
        };
        assert!(plan_rebalance(&packing, times, &current, 240, 900).is_some());
        let mut cursor = Cursor {
            tick: 240,
            imbalance_since: Some(0),
            ..Cursor::default()
        };
        let mut phases = Vec::new();
        insert_shifts(
            &packing,
            times,
            900,
            900,
            &mut cursor,
            &mut current,
            &mut phases,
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
        exits[departing] = Some(crate::model::RepositoryExit {
            start: 90,
            end: 330,
        });
        let input = Input {
            low: -Vec2::ONE,
            high: Vec2::ONE,
            outline: outline::rectangle(-Vec2::ONE, Vec2::ONE).into_boxed_slice(),
            height: 0.1,
            live: true,
        };
        let packing = Packing {
            growth: 1.0,
            gutter_scale: 4.0,
            exits: exits.into(),
            inputs: vec![vec![input; 3]].into(),
            samples: vec![Sample {
                items: ready.into(),
                presence: vec![1.0; 3],
            }]
            .into(),
            rotated: vec![false; 3],
            ..Packing::default()
        };
        let windows = [(0, 0), (0, 0), (0, 90)];
        let mut files = vec![ready.to_vec(); 331];
        files[210..].fill(vec![10.0, 10.0, 80.0]);
        let times = ReflowTimes {
            live_files: &files,
            writes: &[],
        };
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
            tiles: cells.map(Some).into(),
            gutters: cells.map(Some).into(),
        };
        let input = Input {
            low: -Vec2::ONE,
            high: Vec2::ONE,
            outline: outline::rectangle(-Vec2::ONE, Vec2::ONE).into_boxed_slice(),
            height: 0.1,
            live: true,
        };
        let counts = vec![1.0; 3];
        let packing = Packing {
            growth: 1.0,
            inputs: vec![vec![input; 3]].into(),
            samples: vec![Sample {
                items: counts.clone(),
                presence: counts.clone(),
            }]
            .into(),
            rotated: vec![false; 3],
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
                writes: &[],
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
        use super::super::{glide, retirement};

        let space = Space::new(4.0, 1.0);
        let field = space.field(framing::MARGIN);
        let opening = Layout {
            tiles: vec![Some(field), None, None],
            gutters: vec![Some(field), None, None],
        };
        let weights = vec![1.0; 3];
        let row = Sample {
            items: weights.clone(),
            presence: vec![1.0; 3],
        };
        let packing = Packing {
            gutter_scale: space.gap,
            growth: space.growth,
            samples: vec![row; 158].into(),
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
                writes: &[],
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
                assert!(glide::edge_travel(&previous, &current) <= 8.0, "{tick}");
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
        let row = Sample {
            items: weights.clone(),
            presence: vec![1.0; OPENING + 1],
        };
        let packing = Packing {
            gutter_scale: space.gap,
            growth: space.growth,
            labels: (0..=OPENING).map(|repo| repo.to_string()).collect(),
            samples: vec![row; READY + 1].into(),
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
                writes: &[],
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
        let mut inputs = Inputs::new(END + 1);
        for tick in 0..=END {
            inputs.push(
                [25.0, 25.0, if tick < import { 1.0 } else { 100.0 }]
                    .into_iter()
                    .enumerate()
                    .map(|(repo, items)| RepositoryRegion {
                        label: format!("repo {repo}"),
                        low: -Vec2::ONE,
                        high: Vec2::ONE,
                        live: repo < 2 || tick > BIRTH,
                        items,
                        tile: None,
                        gutter: None,
                        outline: outline::rectangle(-Vec2::ONE, Vec2::ONE),
                        height: 0.1,
                        rotated: false,
                        stretch: Vec2::ONE,
                    })
                    .collect(),
            );
        }
        let packing = Packing::from_inputs(inputs, vec![None; 3].into(), 4.0).unwrap();
        let mut opening = packing.layout_at(0, &[]);
        inset_field(&packing, &mut opening).unwrap();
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
                writes: &[],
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
        let mut inputs = Inputs::new(264);
        for _ in 0..264 {
            inputs.push(
                (0..3)
                    .map(|index| RepositoryRegion {
                        label: format!("repository {index}"),
                        low: -Vec2::ONE,
                        high: Vec2::ONE,
                        live: true,
                        items: 20.0,
                        tile: None,
                        gutter: None,
                        outline: outline::rectangle(-Vec2::ONE, Vec2::ONE),
                        height: 0.1,
                        rotated: false,
                        stretch: Vec2::ONE,
                    })
                    .collect(),
            );
        }
        let packing = Packing::from_inputs(inputs, vec![None; 3].into(), 4.0).unwrap();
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
                    writes: &[]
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
                writes: &[],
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
