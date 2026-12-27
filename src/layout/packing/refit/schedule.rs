//! Plans every repository's poses and shows them during playback.
use super::{
    Packing, Target, Tile,
    epoch::{Planner, Stats},
    history::Survey,
    track::Leg,
};
use crate::{
    layout::{Layout, Search, outline},
    progress::{Progress, Stage},
    tile_planner::Error,
};
use std::{
    cell::Cell,
    cmp::Reverse,
    collections::VecDeque,
    ops::Range,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc, RwLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

/// Each repository's legs, in time order and without a gap, or none where it never
/// shows.
#[derive(Clone, Debug, Default)]
pub(in crate::layout::packing) struct Tracks {
    rows: Arc<[Vec<Leg>]>,
    pub(in crate::layout::packing) bytes: u128,
}

impl Tracks {
    fn apply(&self, layout: &mut Layout, tick: usize, files: bool) {
        for legs in &*self.rows {
            if let Some(leg) = legs.get(legs.partition_point(|leg| leg.end <= tick)) {
                leg.apply(layout, tick, files);
            }
        }
        if files {
            layout.leave_drawings();
            layout.glide_files();
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Resize {
    /// When the tile starts to change, and when it has.
    pub(super) start: usize,
    pub(super) tick: usize,
    pub(super) tile: Tile,
}

impl Resize {
    fn collect(
        program: &crate::tile_planner::MotionPlan,
        ticks: usize,
        width: usize,
        available: &mut u128,
    ) -> Option<Vec<Vec<Self>>> {
        let mut targets = vec![Vec::<Resize>::new(); width];
        let opening = (0..width).map(|repository| (0, 0, repository));
        let mut motions: Vec<_> = opening.chain(program.member_motions()).collect();
        motions.sort_unstable();
        for together in motions.chunk_by(|a, b| a.0 == b.0) {
            let tiles = program.sample(together[0].0).tiles;
            for &(end, start, repository) in together {
                let [start, tick] =
                    [start, end].map(|tick| program.source_tick(tick).min(ticks - 1));
                let row = &mut targets[repository];
                let Some(tile) = tiles[repository] else {
                    continue;
                };
                if let Some(previous) =
                    row.last_mut().filter(|previous| previous.tick == tick)
                {
                    previous.tile = tile;
                    continue;
                }
                if row
                    .last()
                    .is_some_and(|previous| previous.tile.pixels() == tile.pixels())
                {
                    continue;
                }
                let cost = (4 * size_of::<Resize>()) as u128;
                if cost > *available {
                    return None;
                }
                *available -= cost;
                row.push(Resize { start, tick, tile });
            }
        }

        Some(targets)
    }

    /// The area of the tile that makes the changes `tiles`, and the part of `ticks` that
    /// has it. A change counts from its start.
    fn areas(
        tiles: &[Self],
        ticks: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, f64)> {
        let ends = tiles.iter().skip(1).map(|resize| resize.start);
        let ends = ends.chain([usize::MAX]);
        tiles.iter().zip(ends).filter_map(move |(resize, end)| {
            let shown = resize.start.max(ticks.start)..end.min(ticks.end);
            let size = resize.tile.high - resize.tile.low;
            (!shown.is_empty()).then(|| (shown, f64::from(size.element_product())))
        })
    }
}

/// The area of all tiles on show at each tick.
pub(super) struct Field(Vec<f64>);

impl Field {
    /// For the changes of each tile and the tick from which it goes, up to `end`.
    pub(super) fn new(tiles: &[(&[Resize], usize)], end: usize) -> Self {
        let mut areas = vec![0.0; end];
        for (tiles, exit) in tiles {
            for (ticks, area) in Resize::areas(tiles, 0..*exit) {
                for all in &mut areas[ticks] {
                    *all += area;
                }
            }
        }
        Self(areas)
    }

    /// The seconds of `ticks`, each by the share that the tile of `tiles` has of all.
    pub(super) fn attention(&self, tiles: &[Resize], ticks: Range<usize>) -> f64 {
        let shares = Resize::areas(tiles, ticks)
            .flat_map(|(ticks, area)| self.0[ticks].iter().map(move |all| area / all));
        shares.sum::<f64>() * f64::from(crate::model::tick_seconds())
    }
}

struct Job<'a> {
    repo: usize,
    planner: Planner<'a>,
}

impl Job<'_> {
    /// The repository's legs within `memory` bytes. `done` counts ticks planned over all
    /// jobs.
    fn run(
        &self,
        memory: u128,
        others: Option<&RwLock<()>>,
        done: &AtomicUsize,
        report: impl Fn(usize),
    ) -> Result<(Vec<Leg>, Stats), Error> {
        let scratch = self.planner.scratch();
        let planner = Planner {
            bytes: memory.checked_sub(scratch).ok_or(Error::WorkingMemory {
                needed: scratch,
                limit: memory,
            })?,
            others,
            ..self.planner
        };
        let mut stats = Stats::default();
        let counted = Cell::new(0);
        let count = |ticks| {
            counted.set(counted.get() + ticks);
            report(done.fetch_add(ticks, Ordering::Relaxed) + ticks);
        };
        let legs = planner.plan(&mut stats, count);
        if legs.is_ok() {
            done.fetch_add(planner.exit - counted.get(), Ordering::Relaxed);
        } else {
            done.fetch_sub(counted.get(), Ordering::Relaxed);
        }
        Ok((legs?, stats))
    }
}

/// How many repositories to plan at once after one whose slowest change took `slowest`:
/// as many as could share its time and stay within `limit`, up to `most`.
fn room(limit: Option<Duration>, slowest: Duration, most: usize) -> usize {
    let times = limit.map_or(u128::MAX, |limit| {
        limit.as_nanos() / slowest.as_nanos().max(1)
    });
    usize::try_from(times).unwrap_or(most).clamp(1, most)
}

/// Each repository's legs, at most `most` planned at once.
fn solve(
    jobs: &[Job<'_>],
    width: usize,
    available: &mut u128,
    most: usize,
    progress: &Progress,
) -> Result<Vec<Vec<Leg>>, Error> {
    let mut rows = vec![Vec::new(); width];
    let mut stats = vec![Stats::default(); width];
    let total: usize = jobs.iter().map(|job| job.planner.exit).sum();
    let done = AtomicUsize::new(0);
    let report = |done: usize| {
        progress.report(Stage::DirectoryPacking, done as u64, total as u64);
    };
    // The largest trees have the slowest changes, so those get the machine to themselves.
    let mut waiting: Vec<_> = jobs.iter().collect();
    waiting.sort_by_cached_key(|job| Reverse(job.planner.scratch()));
    let mut waiting = VecDeque::from(waiting);
    let turns = RwLock::new(());
    std::thread::scope(|scope| {
        let (sender, finished) = mpsc::channel();
        let (mut at_once, mut running) = (1, 0);
        loop {
            while running < at_once
                && let Some(job) = waiting.pop_front()
            {
                let memory = *available / (at_once - running) as u128;
                *available -= memory;
                running += 1;
                let others = (at_once > 1).then_some(&turns);
                let (sender, done) = (sender.clone(), &done);
                // A thread outside rayon's pool waits for its own work without taking on
                // more, so no change is held up by another whole repository.
                scope.spawn(move || {
                    let run = || job.run(memory, others, done, report);
                    let plan = catch_unwind(AssertUnwindSafe(run));
                    sender
                        .send((job, memory, plan))
                        .expect("a waiting receiver");
                });
            }
            if running == 0 {
                return Ok(());
            }
            let (job, memory, plan) = finished.recv().expect("a sender kept here");
            running -= 1;
            let had_all = running == 0 && *available == 0;
            *available += memory;
            match plan.unwrap_or_else(|panic| resume_unwind(panic)) {
                Ok((legs, own)) => {
                    *available -= Leg::total(&legs);
                    at_once = room(job.planner.limit, own.slowest, most);
                    rows[job.repo] = legs;
                    stats[job.repo] = own;
                }
                Err(error) if had_all => return Err(error),
                // What does not fit in a share of the memory gets all that is left.
                Err(_) => {
                    waiting.push_front(job);
                    at_once = 1;
                }
            }
        }
    })?;
    let mut all = Stats::default();
    for (repo, own) in stats.into_iter().enumerate() {
        if !own.plain.is_empty() {
            eprintln!(
                "directory drawings left unimproved repository={repo} source_ticks={:?}",
                own.plain
            );
        }
        all.include(own);
    }
    eprintln!("directory epochs repositories={} {all}", jobs.len());
    Ok(rows)
}

impl Packing {
    /// Whether the directories of `repository` fly at content tick `tick`.
    #[cfg(test)]
    pub(crate) fn flies(&self, repository: usize, tick: u64) -> bool {
        let tick = usize::try_from(tick).expect("bounded source tick");
        let legs = self.refits.rows.get(repository);
        let mut legs = legs.into_iter().flatten();
        legs.any(|leg| (leg.start..leg.end).contains(&tick) && leg.flights.is_some())
    }

    /// The most units anything in `repository` may go in the tick up to content tick
    /// `tick`.
    #[cfg(test)]
    pub(crate) fn step(&self, repository: usize, tick: u64) -> f32 {
        let tick = usize::try_from(tick).expect("bounded source tick");
        let legs = self.refits.rows.get(repository).into_iter().flatten();
        let near = legs.filter(|leg| leg.start <= tick && tick <= leg.end);
        near.map(|leg| leg.pace().step()).fold(0.0, f32::max)
    }

    pub(crate) fn has_refits(&self) -> bool {
        !self.refits.rows.is_empty()
    }

    /// Records the content tick each commit applies at.
    pub(crate) fn set_commits(&mut self, ticks: Arc<[u64]>) {
        self.commits = ticks;
    }

    /// The content tick shown at content tick `content` while commit `next` has yet
    /// to apply: a commit that waits holds the layout on the tick before its own.
    pub(crate) fn shown(&self, content: u64, next: usize) -> u64 {
        let due = self.commits.get(next);
        due.map_or(content, |due| content.min(due.saturating_sub(1)))
    }

    pub(crate) fn apply_refits(
        &self,
        layout: &mut Layout,
        tick: u64,
        files: crate::layout::FileMotion,
    ) {
        if self.has_refits() {
            let tick = usize::try_from(tick).expect("bounded source tick");
            let files = files != crate::layout::FileMotion::Hold;
            self.refits
                .apply(layout, tick.min(self.inputs.len() - 1), files);
        }
    }

    pub(crate) fn plan_refits(
        &mut self,
        survey: &Survey,
        layout: &Layout,
        geometry: crate::theme::Geometry,
        (search, limit): (Search, Option<Duration>),
        memory: u128,
        progress: &Progress,
    ) -> Result<(), Error> {
        let Some(program) = &self.lifecycle else {
            return Ok(());
        };
        let end = self.inputs.len();
        let width = self.rotated.len();
        #[cfg(test)]
        if let Some(legs) = self.scripted(layout, Target::padding(geometry)) {
            let mut rows = vec![Vec::new(); width];
            rows[0] = legs;
            self.show(rows, 0);
            return Ok(());
        }
        let mut available = memory.saturating_sub(survey.bytes);
        let targets = (!survey.limited)
            .then(|| Resize::collect(program, end, width, &mut available))
            .flatten();
        let targets = targets.ok_or(Error::MemoryLimit {
            source_tick: 0,
            retained: survey.bytes,
            limit: memory,
        })?;
        let granted = available;
        let field = self.shown_areas(&targets);
        let shown = (survey, &targets[..], &field);
        let jobs = self.jobs(shown, layout, geometry, (search, limit));
        // One repository keeps more than half of a small machine's threads busy.
        let most = (rayon::current_num_threads() / 2).max(1);
        let rows = solve(&jobs, width, &mut available, most, progress)?;
        if rows.iter().any(|legs| !legs.is_empty()) {
            self.show(rows, granted - available);
        }
        Ok(())
    }

    /// The tick from which `repository` leaves.
    fn exit(&self, repository: usize) -> usize {
        let end = self.inputs.len();
        let exit = self.exits.get(repository).copied().flatten();
        exit.map_or(end, |exit| {
            usize::try_from(exit.start)
                .expect("bounded archive")
                .min(end)
        })
    }

    fn shown_areas(&self, targets: &[Vec<Resize>]) -> Field {
        let rows = targets.iter().enumerate();
        let rows: Vec<_> = rows
            .map(|(repo, tiles)| (&tiles[..], self.exit(repo)))
            .collect();
        Field::new(&rows, self.inputs.len())
    }

    fn jobs<'a>(
        &self,
        (survey, targets, field): (&'a Survey, &'a [Vec<Resize>], &'a Field),
        layout: &'a Layout,
        geometry: crate::theme::Geometry,
        (search, limit): (Search, Option<Duration>),
    ) -> Vec<Job<'a>> {
        let end = self.inputs.len();
        let rows = survey.lives.iter().zip(targets).enumerate();
        rows.filter(|(_, (lives, tiles))| !lives.is_empty() && !tiles.is_empty())
            .map(|(repo, (lives, tiles))| {
                let first = lives.iter().map(|life| life.from).min().unwrap_or(0);
                let target = Target::new(
                    tiles[0].tile,
                    self.rotated[repo],
                    geometry,
                    self.inputs[first][repo].height / self.overview_growth(),
                );
                let planner = Planner {
                    layout,
                    lives,
                    tiles,
                    field,
                    target,
                    end,
                    exit: self.exit(repo),
                    limit,
                    search,
                    bytes: 0,
                    others: None,
                };
                Job { repo, planner }
            })
            .collect()
    }

    /// Plays `rows` and gives each repository the room its legs take.
    fn show(&mut self, rows: Vec<Vec<Leg>>, bytes: u128) {
        let inputs =
            Arc::get_mut(&mut self.inputs).expect("unshared packing during planning");
        for (repo, legs) in rows.iter().enumerate() {
            for leg in legs {
                for (tick, row) in (leg.start..).zip(&mut inputs[leg.start..leg.end]) {
                    let input = &mut row[repo];
                    (input.low, input.high) = leg.room(tick);
                    input.outline =
                        outline::rectangle(input.low, input.high).into_boxed_slice();
                }
            }
        }
        self.refits = Tracks {
            rows: rows.into(),
            bytes,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::super::history::Life;
    use super::*;
    use crate::layout::packing::{RepositoryRegion, Vec2, outline};
    use num_traits::ToPrimitive;

    #[test]
    fn repositories_planned_at_once_come_out_as_in_turn() {
        const END: usize = 4_000;
        let paths = ["a/1", "a/2", "b/1", "b/c/1"];
        let layout = Layout::planned_paths(&paths, 0);
        // A later repository has more of the tree arrive, so that they differ in size.
        let lives: Vec<Vec<_>> = (0..6)
            .map(|repo| {
                let life = |dir, slot, from| Life {
                    dir,
                    slot,
                    from,
                    until: END,
                };
                let dirs = (0..layout.dirs.len()).map(|dir| life(dir, None, 0));
                let files = (1..layout.dirs.len()).flat_map(|dir| {
                    let late = move |k| if k == 0 { 0 } else { 1_000 + 100 * repo };
                    (0..2 + repo).map(move |k| life(dir, Some(k), late(k)))
                });
                dirs.chain(files).collect()
            })
            .collect();
        let tiles = [Resize {
            start: 0,
            tick: 0,
            tile: Tile {
                low: Vec2::ZERO,
                high: Vec2::new(2.0, 1.0),
            },
        }];
        let field = Field::new(&[(&tiles, END)], END);
        let geometry = crate::theme::Theme::neon().geometry();
        let jobs: Vec<_> = lives
            .iter()
            .enumerate()
            .map(|(repo, lives)| Job {
                repo,
                planner: Planner {
                    layout: &layout,
                    lives,
                    tiles: &tiles,
                    field: &field,
                    target: Target::new(
                        tiles[0].tile,
                        false,
                        geometry,
                        geometry.file_max.y,
                    ),
                    end: END,
                    exit: END,
                    limit: None,
                    search: Search::default(),
                    bytes: 0,
                    others: None,
                },
            })
            .collect();
        let planned = |most, mut memory: u128| {
            let all = memory;
            let quiet = Progress::default();
            let rows = solve(&jobs, jobs.len(), &mut memory, most, &quiet)?;
            let kept: u128 = rows.iter().map(|legs| Leg::total(legs)).sum();
            assert_eq!(all - memory, kept);
            Ok::<_, Error>(format!("{rows:?}"))
        };
        let in_turn = planned(1, 1 << 40).unwrap();
        assert!(in_turn.contains("flights: Some"), "nothing moves");
        let scratch = jobs.iter().map(|job| job.planner.scratch()).max().unwrap();
        // The second leaves no memory to share.
        for memory in [1 << 40, scratch + (1 << 20)] {
            for most in [2, 4] {
                let rows = planned(most, memory).unwrap();
                assert!(rows == in_turn, "{most} at once in {memory} bytes differ");
            }
        }
        let refused = planned(4, scratch - 1);
        assert!(matches!(refused, Err(Error::WorkingMemory { .. })));

        // No time at all cuts every change short, on any machine.
        let Job { repo, planner } = jobs[5];
        let limit = Some(Duration::ZERO);
        let hurried = Job {
            repo,
            planner: Planner { limit, ..planner },
        };
        let turns = RwLock::new(());
        let [alone, again] = [None, Some(&turns)].map(|others| {
            let run = hurried.run(1 << 40, others, &AtomicUsize::new(0), |_| ());
            let (legs, stats) = run.unwrap();
            assert!(stats.timed > 0);
            (format!("{legs:?}"), stats.timed, stats.merged)
        });
        assert!(alone == again, "the second attempt differs");
    }

    #[test]
    fn more_repositories_share_the_machine_the_quicker_the_last_was() {
        let limit = Some(Duration::from_secs(5));
        let at_once = |millis| room(limit, Duration::from_millis(millis), 8);
        assert_eq!([0, 100, 2_000, 5_000, 6_000].map(at_once), [8, 8, 2, 1, 1]);
        assert_eq!(room(None, Duration::from_secs(9), 8), 8);
    }

    #[test]
    fn every_second_is_shared_out_once_among_the_tiles_on_show() {
        let end = 600;
        let changes = |i: usize| -> Vec<_> {
            let resize = |start: usize| Resize {
                start,
                tick: start + 20,
                tile: Tile {
                    low: Vec2::ZERO,
                    high: Vec2::new(1.0 + (start + i).to_f32().unwrap(), 2.0),
                },
            };
            [0, 7 * i + 1, 9 * i + 2].map(resize).into()
        };
        for tiles in [1, 9, 40] {
            let rows: Vec<_> = (0..tiles).map(|i| (changes(i), end - 5 * i)).collect();
            let each: Vec<_> =
                rows.iter().map(|(row, exit)| (&row[..], *exit)).collect();
            let field = Field::new(&each, end);
            let spans = |&(row, exit): &(&[Resize], usize)| {
                let half = [0..exit / 2, exit / 2..exit];
                half.map(|span| field.attention(row, span))
                    .iter()
                    .sum::<f64>()
            };
            let all: f64 = each.iter().map(spans).sum();
            assert!((all - 10.0).abs() < 1e-3, "{all} of 10 seconds");
        }
    }

    #[test]
    fn each_tile_changes_only_during_its_own_motions() {
        let row = |live: [f32; 5]| -> Vec<_> {
            let region = |(i, items)| RepositoryRegion {
                label: format!("Repository {i}"),
                low: -Vec2::ONE,
                high: Vec2::ONE,
                live: true,
                items,
                tile: None,
                gutter: None,
                outline: outline::rectangle(-Vec2::ONE, Vec2::ONE),
                height: 0.105,
                rotated: false,
            };
            live.into_iter().enumerate().map(region).collect()
        };
        let mut rows = vec![row([50.0, 40.0, 30.0, 20.0, 10.0]); 600];
        rows.extend(vec![row([10.0, 40.0, 30.0, 20.0, 50.0]); 1_400]);
        let packing = Packing::before_service(&rows);
        let program = packing.lifecycle.as_deref().unwrap();
        let mut memory = u128::MAX;
        let tiles = Resize::collect(program, rows.len(), 5, &mut memory).unwrap();
        let mut late = 0;
        for (repository, resizes) in tiles.iter().enumerate() {
            let at = |tick: usize| program.sample(tick).tiles[repository].unwrap();
            for pair in resizes.windows(2) {
                let [before, after] = [pair[0], pair[1]];
                assert_eq!(at(after.start).pixels(), before.tile.pixels());
                assert_eq!(at(after.tick).pixels(), after.tile.pixels());
                let mut events = program.motion_intervals();
                late += usize::from(events.all(|(start, _)| start != after.start));
            }
            let last = resizes[resizes.len() - 1].tile;
            assert_eq!(at(rows.len() - 1).pixels(), last.pixels());
        }
        assert!(late > 0, "no tile starts to move after its event does");
    }
}
