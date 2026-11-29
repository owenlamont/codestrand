use super::{
    Layout,
    birth::{Birth, BirthBatch},
    opening,
    retirement::Retirement,
    swap::Swap,
    timing,
};
use crate::{
    layout::packing::{Packing, Tile},
    model::{BIRTH_TICKS, framing},
};

#[cfg(test)]
pub(in crate::layout::packing) mod diagnostics;

#[derive(Clone, Copy)]
pub(in crate::layout::packing) struct ReflowTimes<'a> {
    pub live_files: &'a [Vec<f32>],
    pub writes: &'a [Vec<usize>],
}

#[derive(Debug)]
pub(in crate::layout::packing) struct Program {
    opening: Layout,
    phases: Vec<Phase>,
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
    Shift {
        before: Layout,
        after: Layout,
        history: bool,
    },
    Swap(Box<Swap>),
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
    exchange_weights_at: Option<usize>,
    #[cfg_attr(test, serde(default))]
    no_exchanges: bool,
}

impl Program {
    pub(in crate::layout::packing) fn stationary(opening: Layout) -> Self {
        Self {
            opening,
            phases: Vec::new(),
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
                * (std::mem::size_of::<Phase>() as u128 + 2 * layout)
            + (ticks / timing::reflow_ticks() as u128)
                * std::mem::size_of::<Swap>() as u128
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
        let reference_opening = opening.clone();
        let mut attempted = cursor;
        let candidate = Self::compile_unchecked(
            packing,
            opening,
            events,
            times,
            choice,
            &mut attempted,
            stop,
        );
        if attempted.next_exchange == cursor.next_exchange {
            return candidate;
        }
        let control_cursor = Cursor {
            no_exchanges: true,
            ..cursor
        };
        let control = || {
            Self::compile_unchecked(
                packing,
                reference_opening.clone(),
                events,
                times,
                choice,
                &mut { control_cursor },
                stop,
            )
        };
        #[cfg(test)]
        let reference = diagnostics::without_recording(control)?;
        #[cfg(not(test))]
        let reference = control()?;
        if candidate
            .as_ref()
            .is_some_and(|plan| plan.preserves_history(&reference))
        {
            return candidate;
        }
        drop(candidate);
        if let Some(last) = reference.phases.last()
            && last.end > cursor.next_exchange
            && last.end + timing::reflow_ticks() < stop.min(times.live_files.len())
        {
            // Defer a conflicting exchange until the history motion has finished.
            let mut deferred = Cursor {
                next_exchange: last.end,
                ..cursor
            };
            #[cfg(test)]
            diagnostics::restart_attempt(choice, events, &packing.labels);
            let retried = Self::compile_unchecked(
                packing,
                reference_opening.clone(),
                events,
                times,
                choice,
                &mut deferred,
                stop,
            );
            if retried
                .as_ref()
                .is_some_and(|plan| plan.preserves_history(&reference))
            {
                return retried;
            }
        }
        #[cfg(test)]
        if diagnostics::recording() {
            diagnostics::restart_attempt(choice, events, &packing.labels);
            return control();
        }
        Some(reference)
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
                return Some(Self { opening, phases });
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
            cursor.exchange_weights_at = None;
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
        Some(Self { opening, phases })
    }

    fn history_steps(&self) -> impl Iterator<Item = (&Phase, Layout, Layout)> {
        self.phases
            .iter()
            .scan(self.opening.clone(), |before, phase| {
                let after = phase.action.sample(1.0);
                Some((phase, std::mem::replace(before, after.clone()), after))
            })
            .filter(|(phase, _, _)| {
                !matches!(
                    phase.action,
                    Action::Swap(_) | Action::Shift { history: false, .. }
                )
            })
    }

    pub(crate) fn preserves_history(&self, reference: &Self) -> bool {
        let mut actual = self.history_steps();
        reference.history_steps().all(|(phase, before, after)| {
            actual.next().is_some_and(|(candidate, from, to)| {
                candidate.matches_history(phase, &from, &to, &before, &after)
            })
        }) && actual.next().is_none()
    }

    pub(in crate::layout::packing) fn seam_shifts(
        &self,
    ) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.phases
            .iter()
            .filter(|phase| matches!(phase.action, Action::Shift { .. }))
            .map(|phase| {
                (
                    u64::try_from(phase.start).expect("bounded shift tick"),
                    u64::try_from(phase.end).expect("bounded shift tick"),
                )
            })
    }

    pub(in crate::layout::packing) fn exchanges(
        &self,
        tick: usize,
        repository: usize,
    ) -> bool {
        let index = self.phases.partition_point(|phase| phase.start <= tick);
        self.phases[..index].last().is_some_and(|phase| {
            tick < phase.end && matches!(&phase.action, Action::Swap(swap) if swap.repositories().contains(&repository))
        })
    }

    pub(in crate::layout::packing) fn swap_gaps(
        &self,
    ) -> impl Iterator<Item = (usize, usize, [usize; 2], f32, usize)> + '_ {
        self.phases.iter().filter_map(|phase| {
            let Action::Swap(swap) = &phase.action else {
                return None;
            };
            Some((
                phase.start,
                phase.end,
                swap.repositories(),
                swap.peak_gap,
                swap.uncovered_ticks,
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
                && matches!(phase.action, Action::Shift { .. } | Action::Swap(_))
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
                Action::Shift { .. } | Action::Swap(_) => (births, archives),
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

impl Phase {
    fn matches_history(
        &self,
        reference: &Self,
        from: &Layout,
        to: &Layout,
        before: &Layout,
        after: &Layout,
    ) -> bool {
        let Some(delay) = self.start.checked_sub(reference.start) else {
            return false;
        };
        if delay > timing::MAX_EXCHANGE_HISTORY_DELAY_TICKS
            || self.end.checked_sub(reference.end) != Some(delay)
            || std::mem::discriminant(&self.action)
                != std::mem::discriminant(&reference.action)
        {
            return false;
        }
        let same_motion = |from: &[Option<Tile>],
                           to: &[Option<Tile>],
                           before: &[Option<Tile>],
                           after: &[Option<Tile>]| {
            from.iter().zip(to).zip(before.iter().zip(after)).all(
                |((from, to), (before, after))| {
                    (from == to && before == after) || (from == before && to == after)
                },
            )
        };
        same_motion(&from.tiles, &to.tiles, &before.tiles, &after.tiles)
            && same_motion(&from.gutters, &to.gutters, &before.gutters, &after.gutters)
    }
}

impl Action {
    fn sample(&self, progress: f32) -> Layout {
        match self {
            Self::Birth(birth) => birth.sample(progress),
            Self::Births(batch) => batch.settled(),
            Self::Swap(swap) => swap.settled(),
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
        if excess > 1e-6
            || cursor
                .exchange_weights_at
                .is_some_and(|tick| &times.live_files[tick] != weights)
        {
            cursor.exchange_weights_at = None;
        }
        let after = if cursor
            .settled_at
            .is_some_and(|tick| &times.live_files[tick] == weights)
        {
            None
        } else {
            #[cfg(test)]
            diagnostics::repair_opportunity(start, current, space, weights, duration);
            opening::plan_shift(space, current, weights, duration)
        };
        if let Some(after) = after {
            let before = std::mem::replace(current, after.clone());
            phases.push(Phase {
                start,
                end,
                action: Action::Shift {
                    before,
                    after,
                    history: cursor.exchange_weights_at.is_none(),
                },
            });
            cursor.settled_at = None;
            cursor.tick = end;
            continue;
        }
        cursor.settled_at = Some(end);
        cursor.tick = end;
        let starts = start.max(cursor.next_exchange)..end;
        if excess <= 1e-6
            && !cursor.no_exchanges
            && let Some((start, swap)) =
                plan_exchange(packing, times, current, starts, end, horizon)
        {
            let swap_end = start + swap.duration();
            let history =
                exchange_horizon(space, current, times.live_files, end, horizon);
            // Keep the seam grid except when an already-due resize can begin now.
            if history < horizon && swap_end > history {
                cursor.tick = swap_end;
            } else {
                cursor.tick += swap_end.saturating_sub(end).div_ceil(idle) * idle;
            }
            cursor.next_exchange = swap_end + idle;
            let action = Action::Swap(Box::new(swap));
            *current = action.sample(1.0);
            phases.push(Phase {
                start,
                end: swap_end,
                action,
            });
            cursor.settled_at = None;
            cursor.exchange_weights_at = Some(end);
        }
    }
    #[cfg(test)]
    diagnostics::checkpoint(*cursor, current);
    cursor.settled_at = None;
}

fn plan_exchange(
    packing: &Packing,
    times: ReflowTimes<'_>,
    current: &Layout,
    starts: std::ops::Range<usize>,
    end: usize,
    horizon: usize,
) -> Option<(usize, Swap)> {
    #[cfg(test)]
    if !diagnostics::exchanges_enabled() {
        return None;
    }
    let space = packing.space();
    if space.gap < super::MOVING_GUTTER_PX {
        return None;
    }
    exchange_slot(times.live_files, [&[], &[]], starts.clone(), horizon)?;
    let horizon = exchange_horizon(space, current, times.live_files, end, horizon)
        .saturating_add(timing::MAX_EXCHANGE_HISTORY_DELAY_TICKS)
        .min(horizon);
    let weights = &times.live_files[end];
    let glyphs = std::cell::OnceCell::new();
    let acceptable = |candidate: &Layout| {
        if packing.inputs.is_empty() {
            return true;
        }
        let (retained, best, baseline) = glyphs.get_or_init(|| {
            let retained = opening::glyph_scales(packing, end);
            let best = opening::exchange_glyph_scales(packing, end);
            let baseline = [
                opening::glyph_spreads(current, weights, &retained),
                opening::glyph_spreads(current, weights, &best),
            ];
            (retained, best, baseline)
        });
        [
            opening::glyph_spreads(candidate, weights, retained),
            opening::glyph_spreads(candidate, weights, best),
        ]
        .into_iter()
        .flatten()
        .zip(baseline.iter().flatten())
        .all(|(candidate, &baseline)| candidate <= baseline * (1.0 + 1e-6))
    };
    Swap::plan(
        current,
        packing.space(),
        weights,
        |pair| {
            let writes =
                pair.map(|repo| times.writes.get(repo).map_or(&[][..], Vec::as_slice));
            exchange_slot(times.live_files, writes, starts.clone(), horizon)
        },
        acceptable,
    )
}

const MAX_EXCHANGE_WINDOWS: usize = 2;

fn exchange_horizon(
    space: super::Space,
    current: &Layout,
    live_files: &[Vec<f32>],
    end: usize,
    horizon: usize,
) -> usize {
    let duration = timing::reflow_ticks();
    (end..end + MAX_EXCHANGE_WINDOWS * duration)
        .step_by(duration)
        .take_while(|&start| start + duration <= horizon)
        .find(|&start| {
            let weights = &live_files[start + duration];
            live_files[start] != *weights
                && opening::plan_shift(space, current, weights, duration).is_some()
        })
        .unwrap_or(horizon)
}
fn exchange_slot(
    live_files: &[Vec<f32>],
    writes: [&[usize]; 2],
    starts: std::ops::Range<usize>,
    end: usize,
) -> Option<(usize, usize)> {
    let duration = timing::reflow_ticks();
    let mut start = starts.start;
    while start < starts.end && end.saturating_sub(start) >= duration {
        let latest = end.min(start + MAX_EXCHANGE_WINDOWS * duration);
        let write = writes
            .iter()
            .filter_map(|ticks| ticks.get(ticks.partition_point(|&tick| tick < start)))
            .copied()
            .min()
            .unwrap_or(latest + 1);
        if write <= start + duration {
            start = write + 1;
            continue;
        }
        let latest = latest.min(write - 1);
        let counts = &live_files[start.saturating_sub(1)];
        let blocked = live_files[start..=latest]
            .iter()
            .position(|row| row != counts)
            .map_or(latest + 1, |offset| start + offset);
        if blocked > start + duration {
            return Some((start, blocked - start - 1));
        }
        start = blocked + 1;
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
    fn exchange_scoring_fits_wide_outlines_in_both_orientations() {
        let half = Vec2::new(200.0, 560.0) / framing::VIEWPORT;
        let tile = Tile {
            low: -half,
            high: half,
        };
        let input = Input {
            low: Vec2::new(-4.0, -0.5),
            high: Vec2::new(4.0, 0.5),
            outline: outline::rectangle(Vec2::new(-4.0, -0.5), Vec2::new(4.0, 0.5))
                .into_boxed_slice(),
            height: 0.0,
            live: true,
        };
        let mut packing = Packing {
            growth: 1.0,
            inputs: vec![vec![input]].into(),
            rotated: vec![false],
            ..Packing::default()
        };
        let unturned = opening::glyph_scales(&packing, 0)(0, tile);
        let predicted = opening::exchange_glyph_scales(&packing, 0)(0, tile);
        packing.rotated[0] = true;
        let turned = opening::glyph_scales(&packing, 0)(0, tile);
        assert!(turned > 2.0 * unturned);
        assert!((predicted - turned).abs() < 1e-6);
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
    fn discretionary_exchange_waits_for_its_idle_gap_and_stops_before_a_write() {
        let mut files = vec![vec![3.0, 4.0]; 501];
        let writes = [&[1, 123][..], &[][..]];
        assert_eq!(exchange_slot(&files, writes, 0..120, 500), Some((2, 120)));
        assert_eq!(exchange_slot(&files, writes, 3..120, 500), None);
        assert_eq!(
            exchange_slot(&files, writes, 120..240, 500),
            Some((124, 240))
        );
        assert_eq!(
            exchange_slot(&files, [&[], &[]], 0..120, 500),
            Some((0, 240))
        );
        files[150..].fill(vec![4.0, 4.0]);
        assert_eq!(
            exchange_slot(&files, [&[], &[]], 0..120, 500),
            Some((0, 149))
        );
    }

    fn assert_history_timing(compile: impl Fn() -> Program) -> Program {
        let control = diagnostics::without_exchanges(&compile);
        let actual = compile();
        assert_eq!(
            diagnostics::history_motion(&actual),
            diagnostics::history_motion(&control)
        );
        actual
    }

    fn off_grid_exchange_program(
        grown_files: f32,
        certify: bool,
    ) -> impl Fn() -> Program {
        let field = Tile {
            low: Vec2::new(-180.0, -280.0) * 2.0 / framing::VIEWPORT,
            high: Vec2::new(180.0, 280.0) * 2.0 / framing::VIEWPORT,
        };
        let mut cells = [field, field];
        cells[0].high.x = -0.028_123_43;
        cells[1].low.x = cells[0].high.x;
        let padding = Vec2::splat(4.0) / framing::VIEWPORT;
        let opening = Layout {
            tiles: cells
                .map(|cell| Some(glass_in_cell(cell, field, field, padding)))
                .into(),
            gutters: cells.map(Some).into(),
        };
        let packing = Packing {
            gutter_scale: 4.0,
            growth: 1.0,
            ..Packing::default()
        };
        let mut live_files = vec![vec![1.0, 4.0]; 423];
        live_files[180..].fill(vec![grown_files, 4.0]);
        move || {
            let times = ReflowTimes {
                live_files: &live_files,
                writes: &[vec![25, 180], vec![]],
            };
            let choice = CompileChoice {
                policy: CompilePolicy::Serial,
                archive_limit: usize::MAX,
                strips: true,
            };
            let mut cursor = Cursor {
                tick: 2,
                available: 2,
                ..Cursor::default()
            };
            if certify {
                Program::compile_from(
                    &packing,
                    opening.clone(),
                    &[],
                    times,
                    choice,
                    cursor,
                    usize::MAX,
                )
            } else {
                Program::compile_unchecked(
                    &packing,
                    opening.clone(),
                    &[],
                    times,
                    choice,
                    &mut cursor,
                    usize::MAX,
                )
            }
            .unwrap()
        }
    }

    #[test]
    fn off_grid_delay_preserves_a_seam_only_when_its_motion_is_unchanged() {
        let compile = off_grid_exchange_program(4.0, true);
        let control = diagnostics::without_exchanges(&compile);
        let mut delayed = diagnostics::without_exchanges(&compile);
        assert_eq!(delayed.seam_shifts().next(), Some((122, 242)));
        for phase in &mut delayed.phases {
            phase.start += 24;
            phase.end += 24;
        }
        assert!(delayed.preserves_history(&control));
        for phase in &mut delayed.phases {
            phase.start += timing::MAX_EXCHANGE_HISTORY_DELAY_TICKS + 1 - 24;
            phase.end += timing::MAX_EXCHANGE_HISTORY_DELAY_TICKS + 1 - 24;
        }
        assert!(!delayed.preserves_history(&control));
        let exchanged = off_grid_exchange_program(4.0, false)();
        assert_eq!(exchanged.seam_shifts().next(), Some((146, 266)));
        assert!(!exchanged.preserves_history(&control));
        assert!(compile().preserves_history(&control));
    }

    #[test]
    fn file_growth_after_an_exchange_is_checked_against_the_new_layout() {
        let compile = off_grid_exchange_program(2.0, false);
        let control = diagnostics::without_exchanges(&compile);
        assert!(control.seam_shifts().next().is_none());

        let plan = compile();
        assert_eq!(
            plan.swap_gaps().next().map(|(start, end, ..)| (start, end)),
            Some((26, 146))
        );
        assert_eq!(plan.seam_shifts().collect::<Vec<_>>(), [(242, 362)]);
        let settled = plan.sample(362, &[]);
        let areas = settled.tiles.iter().map(|tile| tile.unwrap().area());
        let share = settled.tiles[0].unwrap().area() / areas.sum::<f32>();
        assert!(
            (share - 1.0 / 3.0).abs() < 1e-6,
            "A's settled share: {share}"
        );
    }
    #[test]
    fn unrelated_exchange_cannot_replace_a_resize_after_file_growth() {
        let pixels = framing::VIEWPORT * 0.5;
        let cell = |low, high| Tile {
            low: Vec2::from_array(low) / pixels,
            high: Vec2::from_array(high) / pixels,
        };
        let field = cell([-180.0, -280.0], [180.0, 400.0]);
        let cells = [
            cell([-180.0, -280.0], [0.0, 280.0]),
            cell([0.0, -280.0], [180.0, 280.0]),
            cell([-180.0, 280.0], [0.0, 400.0]),
            cell([0.0, 280.0], [180.0, 400.0]),
        ];
        let padding = Vec2::splat(4.0) / framing::VIEWPORT;
        let opening = Layout {
            tiles: cells
                .map(|cell| Some(glass_in_cell(cell, field, field, padding)))
                .into(),
            gutters: cells.map(Some).into(),
        };
        let packing = Packing {
            gutter_scale: 4.0,
            growth: 1.0,
            ..Packing::default()
        };
        let start = 2;
        let end = start + timing::reflow_ticks();
        let mut live_files = vec![vec![1.0, 8.0, 1.0, 4.0]; end + 1];
        live_files[0][3] = 1.0;
        for a_writes in [vec![], vec![start]] {
            let writes = [a_writes, vec![], vec![], vec![1]];
            let plan = assert_history_timing(|| {
                Program::compile_from(
                    &packing,
                    opening.clone(),
                    &[],
                    ReflowTimes {
                        live_files: &live_files,
                        writes: &writes,
                    },
                    CompileChoice {
                        policy: CompilePolicy::Serial,
                        archive_limit: usize::MAX,
                        strips: true,
                    },
                    Cursor {
                        tick: start,
                        available: start,
                        ..Cursor::default()
                    },
                    usize::MAX,
                )
                .unwrap()
            });
            assert_eq!(plan.seam_shifts().collect::<Vec<_>>(), [(2, 122)]);
            assert!(plan.swap_gaps().next().is_none());
            let settled = plan.sample(end, &[]);
            assert_eq!(settled.tiles[..2], opening.tiles[..2]);
            assert!(
                settled.tiles[3].unwrap().area() > opening.tiles[3].unwrap().area()
            );
        }
    }

    #[test]
    fn exchange_cannot_delay_growth_after_a_commit() {
        let pixels = framing::VIEWPORT * 0.5;
        let field = Tile {
            low: Vec2::new(-700.0, -235.0) / pixels,
            high: Vec2::new(700.0, 235.0) / pixels,
        };
        let mut cells = [field, field];
        cells[0].high.x = 322.0 / pixels.x;
        cells[1].low.x = cells[0].high.x;
        let padding = Vec2::splat(4.0) / framing::VIEWPORT;
        let opening = Layout {
            tiles: cells
                .map(|cell| Some(glass_in_cell(cell, field, field, padding)))
                .into(),
            gutters: cells.map(Some).into(),
        };
        let start = 2;
        let deadline = start + timing::reflow_ticks();
        let horizon = deadline + timing::reflow_ticks();
        let input = |extent: f32| {
            let low = Vec2::splat(-extent);
            let high = Vec2::splat(extent);
            crate::layout::packing::Input {
                low,
                high,
                outline: [
                    low,
                    Vec2::new(high.x, low.y),
                    high,
                    Vec2::new(low.x, high.y),
                ]
                .into(),
                height: 0.1,
                live: true,
            }
        };
        let packing = Packing {
            gutter_scale: 4.0,
            growth: 1.0,
            inputs: vec![vec![input(0.3), input(2.0)]; horizon + 1].into(),
            rotated: vec![false; 2],
            ..Packing::default()
        };
        let mut live_files = vec![vec![1.0, 7.0]; horizon + 1];
        live_files[0][1] = 1.0;
        let compile = |writes| {
            Program::compile_from(
                &packing,
                opening.clone(),
                &[],
                ReflowTimes {
                    live_files: &live_files,
                    writes,
                },
                CompileChoice {
                    policy: CompilePolicy::Serial,
                    archive_limit: usize::MAX,
                    strips: true,
                },
                Cursor {
                    tick: start,
                    available: start,
                    ..Cursor::default()
                },
                usize::MAX,
            )
            .unwrap()
        };
        let fenced_writes = [vec![start], vec![1]];
        let fenced = compile(&fenced_writes);
        let actual_writes = [vec![], vec![1]];
        let actual = assert_history_timing(|| compile(&actual_writes));
        assert_eq!(fenced.seam_shifts().next(), Some((2, 122)));
        for tick in start..=deadline {
            let expected = fenced.sample(tick, &[]).tiles[1].unwrap().area();
            let actual = actual.sample(tick, &[]).tiles[1].unwrap().area();
            assert!(
                actual + 1e-6 >= expected,
                "tick {tick}: area {actual} fell below {expected}"
            );
        }
        assert_eq!(actual.seam_shifts().next(), Some((2, 122)));
    }
    #[test]
    fn an_exchange_that_shrinks_the_growing_tile_waits_for_its_seam() {
        let pixels = framing::VIEWPORT * 0.5;
        let field = Tile {
            low: Vec2::new(-180.0, -280.0) / pixels,
            high: Vec2::new(180.0, 280.0) / pixels,
        };
        let mut cells = [field, field];
        cells[0].high.x = 0.0;
        cells[1].low.x = 0.0;
        let padding = Vec2::splat(4.0) / framing::VIEWPORT;
        let opening = Layout {
            tiles: cells
                .map(|cell| Some(glass_in_cell(cell, field, field, padding)))
                .into(),
            gutters: cells.map(Some).into(),
        };
        let packing = Packing {
            gutter_scale: 4.0,
            growth: 1.0,
            ..Packing::default()
        };
        let files = vec![1.0, 4.0];
        let ticks = timing::reflow_ticks();
        let without =
            opening::plan_shift(packing.space(), &opening, &files, ticks).unwrap();
        let (area, count) = super::super::totals(&opening.tiles, &files);
        let target = area * files[1] / count;
        assert!(without.tiles[1].unwrap().area() < target);
        let plan = Program::compile(
            &packing,
            opening,
            &[],
            ReflowTimes {
                live_files: &vec![files.clone(); ticks + 1],
                writes: &[],
            },
            CompilePolicy::Serial,
            usize::MAX,
            true,
        )
        .unwrap();
        assert_eq!(plan.seam_shifts().next(), Some((0, 120)));
        assert!(plan.swap_gaps().next().is_none());
        assert_eq!(plan.sample(ticks, &[]).tiles, without.tiles);

        let delayed = Program::compile(
            &packing,
            without,
            &[],
            ReflowTimes {
                live_files: &vec![files; ticks + 4],
                writes: &[vec![1, ticks + 3], vec![]],
            },
            CompilePolicy::Serial,
            usize::MAX,
            true,
        )
        .unwrap();
        let (start, end, ..) = delayed.swap_gaps().next().unwrap();
        assert_eq!((start, end), (2, ticks + 2));
        assert!(delayed.seam_shifts().next().is_none());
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
        use super::super::{retirement, swap};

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
