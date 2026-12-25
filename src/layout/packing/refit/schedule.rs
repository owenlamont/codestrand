//! Plans every repository's poses and shows them during playback.
use super::{
    Packing, Room, Target, Tile,
    epoch::{Cause, Planner, Stats},
    history::Survey,
    track::Leg,
};
use crate::layout::{Layout, outline};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// Each repository's legs, in time order and without a gap, or none where it keeps
/// its base layout.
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
    }
}

#[derive(Clone, Copy)]
pub(super) struct Resize {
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
        let events =
            std::iter::once(0).chain(program.motion_intervals().map(|(_, end)| end));
        for end in events {
            let tick = program.source_tick(end).min(ticks - 1);
            for (row, tile) in targets.iter_mut().zip(program.sample(end).tiles) {
                let Some(tile) = tile else { continue };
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
                row.push(Resize { tick, tile });
            }
        }

        Some(targets)
    }
}

/// Ticks between the moments at which a plan is compared with the base layout.
pub(super) const SAMPLE: usize = 60;

/// The room one repository takes at each of those moments that shows it.
type Rooms = Vec<Option<Room>>;

struct Job<'a> {
    repo: usize,
    planner: Planner<'a>,
}

/// Each repository's legs. Plans run together while their working memory fits side by
/// side in `available`, which pays for the poses they keep.
fn solve(jobs: &[Job<'_>], width: usize, available: &mut u128) -> Vec<Vec<Leg>> {
    let mut rows = vec![Vec::new(); width];
    let mut stats = Stats::default();
    let mut baseline = 0;
    let mut rest = jobs;
    while !rest.is_empty() {
        let mut reserved = 0;
        let mut batch = 0;
        for job in rest.iter().take(rayon::current_num_threads()) {
            let scratch = job.planner.scratch();
            if reserved + scratch > *available {
                break;
            }
            reserved += scratch;
            batch += 1;
        }
        let (now, later) = rest.split_at(batch.max(1));
        rest = later;
        let share = (*available - reserved) / now.len() as u128;
        // Waiting on a shared pool can run another repository's whole plan inside this
        // one's time limit, so each has its own thread.
        let plans: Vec<_> = std::thread::scope(|scope| {
            let plan = |&Job { repo, planner }: &Job<'_>| {
                let mut stats = Stats::default();
                let planner = Planner {
                    bytes: share,
                    ..planner
                };
                let legs = if batch == 0 {
                    Err(Cause::Memory)
                } else {
                    planner.plan(&mut stats)
                };
                (repo, legs, stats)
            };
            let threads: Vec<_> = now
                .iter()
                .map(|job| scope.spawn(move || plan(job)))
                .collect();
            let plans = threads.into_iter().map(std::thread::ScopedJoinHandle::join);
            plans.map(|plan| plan.expect("a plan")).collect()
        });
        for (repo, legs, spent) in plans {
            stats.include(spent);
            match legs {
                Ok(legs) => {
                    *available -= Leg::total(&legs);
                    rows[repo] = legs;
                }
                Err(cause) => {
                    baseline += 1;
                    eprintln!(
                        "directory epochs limit repository={repo} baseline=true reason={cause:?}"
                    );
                }
            }
        }
    }
    eprintln!(
        "directory epochs repositories={} baseline={baseline} {stats}",
        jobs.len()
    );
    rows
}

impl Packing {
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
        limit: Option<Duration>,
        memory: u128,
    ) {
        let Some(program) = &self.lifecycle else {
            return;
        };
        let end = self.inputs.len();
        let width = self.rotated.len();
        #[cfg(test)]
        if let Some(legs) = self.scripted(layout, Target::padding(geometry)) {
            let mut rows = vec![Vec::new(); width];
            rows[0] = legs;
            self.show(rows, 0);
            return;
        }
        let mut available = memory.saturating_sub(survey.bytes);
        let targets = (!survey.limited)
            .then(|| Resize::collect(program, end, width, &mut available))
            .flatten();
        let Some(targets) = targets else {
            eprintln!(
                "directory epochs limit repository=all baseline=true reason=Memory"
            );
            return;
        };
        let granted = available;
        let turn = Mutex::new(());
        let base: Vec<Rooms> = (0..width)
            .map(|repo| {
                let sampled = self.inputs.iter().step_by(SAMPLE);
                let inputs = sampled.map(|row| &row[repo]);
                let room = |input: &super::super::Input| (input.low, input.high);
                inputs
                    .map(|input| input.live.then(|| room(input)))
                    .collect()
            })
            .collect();
        let known = (survey, &targets[..], &base[..]);
        let jobs = self.jobs(known, layout, geometry, (limit, &turn));
        let rows = solve(&jobs, width, &mut available);
        if rows.iter().any(|legs| !legs.is_empty()) {
            self.show(rows, granted - available);
        }
    }

    fn jobs<'a>(
        &self,
        (survey, targets, base): (&'a Survey, &'a [Vec<Resize>], &'a [Rooms]),
        layout: &'a Layout,
        geometry: crate::theme::Geometry,
        (limit, turn): (Option<Duration>, &'a Mutex<()>),
    ) -> Vec<Job<'a>> {
        let end = self.inputs.len();
        let rows = survey.lives.iter().zip(targets).enumerate();
        rows.filter(|(_, (lives, tiles))| !lives.is_empty() && !tiles.is_empty())
            .map(|(repo, (lives, tiles))| {
                let exit = self.exits.get(repo).copied().flatten();
                let exit = exit.map_or(end, |exit| {
                    usize::try_from(exit.start).expect("bounded archive")
                });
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
                    base: &base[repo],
                    target,
                    end,
                    exit: exit.min(end),
                    limit,
                    turn,
                    bytes: 0,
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
