use super::{
    Arc, Duration, Instant, Layout, Packing, Pose, Site, Slots, Target, Tile, Vec2,
    outline,
    search::{Route, Search},
};
use crate::layout::planner::{MAX_SEARCH_FILES, MAX_SEARCH_SITES};
use crate::model::Time;

#[derive(Default)]
struct Observation {
    latest: Vec<Site>,
    current: Vec<Site>,
    first: usize,
    scale: f32,
    busy: bool,
}

impl Observation {
    fn slot_bytes(files: usize) -> u128 {
        ((4 * files + 8) * size_of::<usize>()) as u128
    }

    fn discard_latest(&mut self, remaining: &mut u128, bytes: &mut u128) {
        // The survey owns all references until planning starts. A map still
        // shared with the current pose or a saved interval stays charged.
        for site in self.latest.drain(..) {
            if let Some(ids) = site.slots.0
                && Arc::strong_count(&ids) == 1
            {
                let cost = Self::slot_bytes(site.files);
                *remaining += cost;
                *bytes -= cost;
            }
        }
    }

    fn slots(
        &self,
        id: usize,
        dir: &super::Dir,
        remaining: &mut u128,
        bytes: &mut u128,
    ) -> Option<Slots> {
        if dir.slots.len() == dir.files {
            return Some(Slots::default());
        }
        if let Some(old) = self.current.get(self.latest.len())
            && old.id == id
            && old.slots.matches(dir)
        {
            return Some(old.slots.clone());
        }
        // Charge a changed map once. Observations and all poses
        // in a run share its allocation. Include the temporary Vec.
        let cost = Self::slot_bytes(dir.files);
        *remaining = remaining.checked_sub(cost)?;
        *bytes += cost;
        Some(Slots::capture(dir))
    }
}

struct Still {
    start: usize,
    end: usize,
    sites: Box<[Site]>,
    scale: f32,
}

pub(crate) struct Survey {
    observations: Vec<Observation>,
    runs: Vec<Vec<Still>>,
    bytes: u128,
    remaining: u128,
    minimum: usize,
    limited: bool,
}

fn ticks(seconds: f32) -> usize {
    usize::try_from(Time::seconds(seconds).ticks(true)).expect("bounded refit time")
}

impl Survey {
    pub(crate) fn new(layout: &Layout, memory: u128, batch_ticks: usize) -> Self {
        // Tile planning can use its entire allowance. Keep the observations
        // it inherits within the storage released by the final region batch.
        let batch =
            batch_ticks * crate::layout::RegionSample::bytes(layout.dir_count(), 0);
        let memory = memory.min(batch as u128);
        let repositories = layout.repositories.len();
        // Each directory occurs once per buffer. Include room for Vec growth
        // and the first allocation of small per-repository buffers.
        let bytes = (repositories
            * (size_of::<Observation>()
                + size_of::<Vec<Still>>()
                + 8 * size_of::<Site>())
            + 4 * layout.dir_count() * size_of::<Site>()) as u128;
        let limited = bytes > memory;
        let repositories = if limited { 0 } else { repositories };
        Self {
            observations: (0..repositories).map(|_| Observation::default()).collect(),
            runs: (0..repositories).map(|_| Vec::new()).collect(),
            bytes,
            remaining: memory.saturating_sub(bytes),
            minimum: ticks(crate::layout::slot_duration(0.0)),
            limited,
        }
    }

    // A resize must fit between changes to the live tree. Sample only directory
    // IDs, centres and occupied slots. The grid reconstructs every settled offset.
    pub(crate) fn observe(&mut self, layout: &Layout, tick: usize) {
        if self.limited {
            return;
        }
        for obs in &mut self.observations {
            obs.discard_latest(&mut self.remaining, &mut self.bytes);
            obs.busy = false;
        }
        for id in &layout.fading {
            let dir = layout.dir(layout.files[id].dir);
            self.observations[dir.repository].busy = true;
        }
        for (id, dir) in layout.dirs() {
            let obs = &mut self.observations[dir.repository];
            obs.busy |= (dir.files == 0 && dir.children == 0)
                || dir.shifting > 0
                || dir.file_scale <= 0.0;
            if obs.busy {
                continue;
            }
            let Some(slots) = obs.slots(id, dir, &mut self.remaining, &mut self.bytes)
            else {
                self.limited = true;
                return;
            };
            obs.latest.push(Site {
                slots,
                id,
                point: dir.position,
                files: dir.files,
            });
        }
        for (repo, obs) in self.observations.iter_mut().enumerate() {
            if obs.busy {
                obs.discard_latest(&mut self.remaining, &mut self.bytes);
            }
            let scale = obs
                .latest
                .first()
                .map_or(1.0, |site| layout.dir(site.id).file_scale);
            if obs.latest != obs.current || scale.to_bits() != obs.scale.to_bits() {
                if !Self::close(
                    obs,
                    tick,
                    self.minimum,
                    &mut self.runs[repo],
                    &mut self.remaining,
                    &mut self.bytes,
                ) {
                    self.limited = true;
                    break;
                }
                obs.first = tick;
                obs.scale = scale;
                std::mem::swap(&mut obs.current, &mut obs.latest);
            }
        }
    }

    fn close(
        obs: &Observation,
        end: usize,
        minimum: usize,
        runs: &mut Vec<Still>,
        remaining: &mut u128,
        bytes: &mut u128,
    ) -> bool {
        if obs.first + minimum >= end
            || obs.current.is_empty()
            || !obs.current.iter().any(|s| s.files > 0)
        {
            return true;
        }
        let cost = (std::mem::size_of_val(obs.current.as_slice())
            + 4 * size_of::<Still>()) as u128;
        if cost > *remaining {
            return false;
        }
        *remaining -= cost;
        *bytes += cost;
        runs.push(Still {
            start: obs.first,
            end,
            sites: obs.current.clone().into(),
            scale: obs.scale,
        });
        true
    }

    fn finish(&mut self, ticks: usize) {
        for (obs, runs) in self.observations.iter().zip(&mut self.runs) {
            if !self.limited {
                self.limited = !Self::close(
                    obs,
                    ticks,
                    self.minimum,
                    runs,
                    &mut self.remaining,
                    &mut self.bytes,
                );
            }
        }
        self.observations = Vec::new();
    }
}

#[derive(Clone, Debug)]
struct Move {
    first: usize,
    start: usize,
    arrive: usize,
    end: usize,
    from: Arc<Pose>,
    to: Arc<Pose>,
}

impl Move {
    fn append(
        output: &mut Vec<Self>,
        first: usize,
        start: usize,
        end: usize,
        from: Arc<Pose>,
        to: Arc<Pose>,
    ) -> usize {
        if output.len() > first {
            let prior = output.last_mut().expect("previous leg");
            debug_assert!(prior.arrive <= start);
            prior.end = start;
        }
        let arrive = start + from.duration(&to);
        output.push(Self {
            first,
            start,
            arrive,
            end,
            from,
            to,
        });
        arrive
    }

    fn return_to_base(
        output: &mut Vec<Self>,
        first: usize,
        end: usize,
        mut current: Arc<Pose>,
        via: Option<Arc<Pose>>,
        base: Arc<Pose>,
    ) {
        let arrive = end - 1;
        if let Some(mid) = via {
            let depart = arrive - mid.duration(&base) - current.duration(&mid);
            Self::append(output, first, depart, end, current, mid.clone());
            current = mid;
        }
        let back = current.duration(&base);
        if back > 0 {
            Self::append(output, first, arrive - back, end, current, base);
        }
    }

    // Change only held destinations. The opening, waypoints and mandatory
    // final return are fixed. Each neighbouring leg keeps its original clock.
    fn balance(moves: &mut [Self], last: bool, pad: Vec2, deadline: Option<Instant>) {
        for i in 0..moves.len() {
            let (upto, later) = moves.split_at_mut(i + 1);
            let incoming = &mut upto[i];
            let next = later.first_mut();
            if super::search::expired(deadline) {
                break;
            }
            if incoming.arrive >= incoming.end || (!last && next.is_none()) {
                continue;
            }
            let fits = |candidate: &Pose| {
                incoming.from.duration(candidate) <= incoming.arrive - incoming.start
                    && next
                        .as_ref()
                        .is_none_or(|m| candidate.duration(&m.to) <= m.arrive - m.start)
                    && incoming.from.reaches(candidate, deadline)
                    && next
                        .as_ref()
                        .is_none_or(|m| candidate.reaches(&m.to, deadline))
            };
            if let Some(pose) = incoming.to.balanced(pad, deadline, fits) {
                incoming.to = Arc::new(pose);
                if let Some(outgoing) = next {
                    outgoing.from = incoming.to.clone();
                }
            }
        }
    }

    fn progress(&self, tick: usize) -> f32 {
        if tick >= self.arrive {
            return 1.0;
        }
        crate::tile_planner::timing::progress(
            tick - self.start,
            self.arrive - self.start,
        )
    }
}

#[derive(Clone, Debug, Default)]
pub(in crate::layout::packing) struct Tracks {
    rows: Arc<[Vec<Move>]>,
    pub(in crate::layout::packing) bytes: u128,
}

impl Tracks {
    pub(in crate::layout::packing) fn apply(&self, layout: &mut Layout, tick: usize) {
        for (repo, moves) in self.rows.iter().enumerate() {
            let index = moves.partition_point(|m| m.end <= tick);
            let Some(motion) = moves.get(index).filter(|m| tick >= m.start) else {
                continue;
            };
            if layout.skipped_refits.get(repo) == Some(&Some(motion.first)) {
                continue;
            }
            // A delayed landing or retirement can leave an extra site in the
            // paced tree. Every leg, including the return, shares one proof.
            // Joining midway would jump when that site finally disappears.
            let base = &moves[motion.first].from;
            let start = base.cells[0].id;
            let end = layout
                .plan
                .parts
                .get(repo + 1)
                .map_or(layout.dir_count(), |p| p.0);
            let live = layout.dirs[start..end].iter().filter(|d| d.live).count();
            if live == base.cells.len()
                && base.cells.iter().all(|cell| {
                    let dir = layout.dir(cell.id);
                    dir.live
                        && dir.position == cell.point
                        && dir.file_scale.to_bits() == base.scale.to_bits()
                        && dir.shifting == 0
                        && dir.files == cell.offsets.len()
                        && cell.slots.matches(dir)
                })
            {
                motion.from.apply(&motion.to, motion.progress(tick), layout);
            } else {
                layout.skipped_refits.resize(self.rows.len(), None);
                layout.skipped_refits[repo] = Some(motion.first);
            }
        }
    }

    pub(in crate::layout::packing) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    attempts: usize,
    accepted: usize,
    opening: usize,
    resize: usize,
    timed: usize,
    storage: usize,
    size: usize,
    short: usize,
    longest: usize,
    warm: usize,
    improved: usize,
    staged: usize,
}

impl Counts {
    fn include(&mut self, other: &Self) {
        self.attempts += other.attempts;
        self.accepted += other.accepted;
        self.opening += other.opening;
        self.resize += other.resize;
        self.timed += other.timed;
        self.storage += other.storage;
        self.size += other.size;
        self.short += other.short;
        self.warm += other.warm;
        self.improved += other.improved;
        self.staged += other.staged;
        self.longest = self.longest.max(other.longest);
    }

    fn record(&mut self, travel: usize, opening: bool) {
        self.accepted += 1;
        self.longest = self.longest.max(travel);
        if opening {
            self.opening += 1;
        } else {
            self.resize += 1;
        }
    }

    fn report(&self) {
        eprintln!(
            "directory refits attempts={} accepted={} opening={} resizes={} short={} time_limits={} memory_limits={} size_limits={} longest_ticks={} warm={} improved={} staged={}",
            self.attempts,
            self.accepted,
            self.opening,
            self.resize,
            self.short,
            self.timed,
            self.storage,
            self.size,
            self.longest,
            self.warm,
            self.improved,
            self.staged,
        );
    }
}

#[derive(Clone, Copy)]
struct Resize {
    tick: usize,
    tile: Tile,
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

struct Allowance {
    duration: Option<Duration>,
    bytes: u128,
    stats: Counts,
}

// Resizes in a still interval depend on the previous destination. Separate
// intervals always start at their own captured pose, even within one repository.
struct Job<'a> {
    run: Still,
    targets: &'a [Resize],
    target: Target,
    repo: usize,
    last: bool,
    exit: usize,
    moves: Vec<Move>,
    budget: Allowance,
    reserved: u128,
}

impl Job<'_> {
    fn solve(&mut self, layout: &Layout, ticks: usize) {
        self.run.plan(
            layout,
            self.targets,
            self.target,
            &mut self.moves,
            &mut self.budget,
            self.last,
        );
        if self.last
            && self.exit < ticks
            && let Some(last) = self.moves.last_mut()
            && last.end == self.exit
        {
            last.end = ticks;
        }
    }

    fn commit(self, rows: &mut [Vec<Move>], budget: &mut Allowance) {
        budget.bytes -= self.reserved - self.budget.bytes;
        budget.stats.include(&self.budget.stats);
        let row = &mut rows[self.repo];
        let first = row.len();
        row.extend(self.moves.into_iter().map(|mut m| {
            m.first += first;
            m
        }));
    }
}

fn flush(
    jobs: &mut Vec<Job<'_>>,
    layout: &Layout,
    ticks: usize,
    rows: &mut [Vec<Move>],
    budget: &mut Allowance,
) {
    use rayon::prelude::*;
    jobs.par_iter_mut().for_each(|job| job.solve(layout, ticks));
    for job in jobs.drain(..) {
        job.commit(rows, budget);
    }
}

impl Still {
    fn space(cells: usize, files: usize) -> (u128, u128) {
        // A retained pose owns one point per file and a slice for every cell.
        // Search also holds the ranked candidates, indices and swept edges.
        let retained = (size_of::<Pose>()
            + 2 * size_of::<usize>()
            + size_of::<super::Cell>() * cells
            + size_of::<Vec2>() * files
            + 2 * size_of::<Move>()) as u128;
        let scratch = retained * 4 + super::search::working_bytes(cells, files);
        (retained, scratch)
    }

    // One destination per resize and at most one opening waypoint. Allow
    // space for the base, the five-pose warm search and the temporary row.
    fn reservation(&self, resizes: usize) -> u128 {
        let cells = self.sites.len();
        let files = self.sites.iter().map(|s| s.files).sum::<usize>();
        if cells > MAX_SEARCH_SITES || files > MAX_SEARCH_FILES {
            return 0;
        }
        let (retained, scratch) = Self::space(cells, files);
        scratch
            + super::search::cache_bytes(cells, files)
            + super::search::warm_bytes(cells, files)
            + (resizes as u128 + 7) * retained
            + (resizes as u128 + 4) * 2 * size_of::<Move>() as u128
    }

    fn choose(
        &self,
        search: &Search<'_>,
        start: usize,
        last: bool,
        warm: bool,
        stats: &mut Counts,
    ) -> Option<Route> {
        let available = (self.end - 1 - start).min(ticks(crate::model::WINDOW_SECONDS));
        let mut short = false;
        stats.attempts += 1;
        let (next, _) = search.improve(|candidate| {
            let travel = search.current.duration(candidate);
            let back = if last {
                0
            } else {
                candidate.duration(search.base)
            };
            let ok = travel + back <= available;
            short |= !ok;
            ok
        });
        let mut best = next.map(|end| Route { via: None, end });
        let travel = if last { available } else { available / 2 };
        if warm
            && travel >= ticks(crate::layout::slot_duration(0.0))
            && !super::search::expired(search.deadline)
        {
            stats.warm += 1;
            let score = search
                .target
                .score(best.as_ref().map_or(search.current, |r| &r.end));
            if let Some(route) = search.quiet(score, travel) {
                stats.improved += 1;
                stats.staged += usize::from(route.via.is_some());
                best = Some(route);
            }
        }
        if super::search::expired(search.deadline) {
            stats.timed += 1;
            eprintln!(
                "directory refit planning limit tick={start} sites={} files={}",
                self.sites.len(),
                self.sites.iter().map(|s| s.files).sum::<usize>()
            );
        }
        stats.short += usize::from(short && best.is_none());
        best
    }

    fn plan(
        &self,
        layout: &Layout,
        targets: &[Resize],
        mut target: Target,
        output: &mut Vec<Move>,
        budget: &mut Allowance,
        last: bool,
    ) {
        let files = self.sites.iter().map(|s| s.files).sum::<usize>();
        if self.sites.len() > MAX_SEARCH_SITES || files > MAX_SEARCH_FILES {
            budget.stats.size += 1;
            return;
        }
        let cells = self.sites.len();
        let (retained, scratch) = Self::space(cells, files);
        if scratch > budget.bytes {
            budget.stats.storage += 1;
            return;
        }
        let base = Arc::new(Pose::capture(layout, &self.sites, self.scale));
        let mut current = base.clone();
        let first_move = output.len();
        let mut free = self.start;
        let mut via = None;
        let mut deadline = None;
        let offsets = if self.reservation(targets.len()) <= budget.bytes {
            vec![super::search::Offsets::new(); cells]
        } else {
            Vec::new()
        };
        for (index, resize) in targets.iter().enumerate() {
            let start = resize.tick.max(free);
            // Coalesce resizes during an earlier move. Refit its most recent
            // destination once the shared motion clock is free.
            if start >= self.end
                || targets
                    .get(index + 1)
                    .is_some_and(|next| next.tick <= start)
            {
                continue;
            }
            if scratch + retained * 2 > budget.bytes {
                budget.stats.storage += 1;
                break;
            }
            deadline = budget.duration.and_then(|d| Instant::now().checked_add(d));
            target.tile = resize.tile;
            let search = Search {
                offsets: &offsets,
                layout,
                base: &base,
                current: &current,
                target,
                deadline,
            };
            // A quiet solve starts only from the original settled pose. Later
            // resizes may replace it with a direct route back to that pose.
            let mut warm = index == 0 && cells > 1;
            if warm
                && scratch + retained * 5 + super::search::warm_bytes(cells, files)
                    > budget.bytes
            {
                budget.stats.storage += 1;
                warm = false;
            }
            let Some(next) = self.choose(&search, start, last, warm, &mut budget.stats)
            else {
                continue;
            };
            let travel = next.duration(&current);
            let cost = 1
                + u128::from(next.via.is_some())
                + u128::from(output.len() == first_move);
            budget.bytes -= retained * cost;
            via = next.via.map(Arc::new);
            let to = Arc::new(next.end);
            free = start + travel;
            let mut at = start;
            if let Some(mid) = &via {
                at = Move::append(
                    output,
                    first_move,
                    at,
                    self.end,
                    current,
                    mid.clone(),
                );
                current = mid.clone();
            }
            Move::append(output, first_move, at, self.end, current, to.clone());
            current = to;
            budget.stats.record(travel, resize.tick <= self.start);
        }
        if !last && output.len() > first_move {
            Move::return_to_base(output, first_move, self.end, current, via, base);
        }
        // Only spend time left over from the last search. Secondary choices
        // must never change the starting geometry of a later primary solve.
        if cells > 2 && output.len() > first_move && !super::search::expired(deadline) {
            Move::balance(&mut output[first_move..], last, target.pad, deadline);
            if super::search::expired(deadline) {
                budget.stats.timed += 1;
                eprintln!(
                    "directory balance planning limit tick={} sites={cells} files={files}",
                    self.start
                );
            }
        }
    }
}

impl Packing {
    pub(crate) fn has_refits(&self) -> bool {
        !self.refits.is_empty()
    }

    pub(crate) fn apply_refits(&self, layout: &mut Layout, tick: u64) {
        if self.has_refits() {
            let tick = usize::try_from(tick).expect("bounded source tick");
            self.refits.apply(layout, tick.min(self.inputs.len() - 1));
        }
    }

    pub(crate) fn plan_refits(
        &mut self,
        mut survey: Survey,
        layout: &Layout,
        geometry: crate::theme::Geometry,
        limit: Option<Duration>,
        memory: u128,
    ) {
        let Some(program) = &self.lifecycle else {
            return;
        };
        survey.finish(self.inputs.len());
        let width = self.rotated.len();
        let mut available = memory.saturating_sub(survey.bytes);
        let overhead =
            (width * (size_of::<Vec<Move>>() + size_of::<Vec<Resize>>())) as u128;
        // An exhausted survey still has complete intervals. Each one
        // returns to the base pose before its recorded end.
        let mut stats = Counts {
            storage: usize::from(survey.limited),
            ..Default::default()
        };
        if overhead > available {
            stats.storage += 1;
            stats.report();
            return;
        }
        available -= overhead;
        let Some(targets) =
            Resize::collect(program, self.inputs.len(), width, &mut available)
        else {
            stats.storage += 1;
            stats.report();
            return;
        };
        let pad = Target::padding(geometry);
        let mut rows = vec![Vec::new(); width];
        let mut budget = Allowance {
            duration: limit,
            bytes: available,
            stats,
        };
        self.plan_intervals(
            survey.runs,
            &targets,
            layout,
            geometry,
            &mut rows,
            &mut budget,
        );
        budget.stats.report();
        if budget.stats.accepted == 0 {
            return;
        }
        self.reserve_paths(&rows, pad);
        self.refits = Tracks {
            rows: rows.into(),
            bytes: available - budget.bytes + overhead,
        };
    }

    fn plan_intervals(
        &self,
        runs: Vec<Vec<Still>>,
        targets: &[Vec<Resize>],
        layout: &Layout,
        geometry: crate::theme::Geometry,
        rows: &mut [Vec<Move>],
        budget: &mut Allowance,
    ) {
        let ticks = self.inputs.len();
        let capacity = rayon::current_num_threads().saturating_mul(8);
        let job_bytes = (capacity * size_of::<Job<'_>>()) as u128;
        let mut jobs = Vec::new();
        let mut queued = 0;
        for (repo, runs) in runs.into_iter().enumerate() {
            let resizes = &targets[repo];
            let exit = self
                .exits
                .get(repo)
                .copied()
                .flatten()
                .map_or(self.inputs.len(), |e| {
                    usize::try_from(e.start).expect("bounded archive")
                });
            for mut run in runs {
                if run.start >= exit {
                    break;
                }
                let last = run.end == self.inputs.len() || run.end >= exit;
                let end = run.end.min(exit);
                let first = resizes
                    .partition_point(|r| r.tick <= run.start)
                    .saturating_sub(1);
                let until = resizes.partition_point(|r| r.tick < end);
                if until <= first {
                    continue;
                }
                let target = Target::new(
                    resizes[first].tile,
                    self.rotated[repo],
                    geometry,
                    self.inputs[run.start][repo].height / self.overview_growth(),
                );
                if last && exit < run.end {
                    run.end = exit;
                }
                let targets = &resizes[first..until];
                let reserved = run.reservation(targets.len());
                if jobs.len() == capacity
                    || queued + reserved + job_bytes > budget.bytes
                {
                    flush(&mut jobs, layout, ticks, rows, budget);
                    queued = 0;
                }
                let serial = reserved + job_bytes > budget.bytes;
                let bytes = if serial { budget.bytes } else { reserved };
                let mut job = Job {
                    run,
                    targets,
                    target,
                    repo,
                    last,
                    exit,
                    moves: Vec::new(),
                    budget: Allowance {
                        duration: budget.duration,
                        bytes,
                        stats: Counts::default(),
                    },
                    reserved: bytes,
                };
                if serial {
                    // Give one large interval the entire remaining allowance,
                    // exactly as in serial planning. No worker reserves it twice.
                    jobs = Vec::new();
                    job.solve(layout, ticks);
                    job.commit(rows, budget);
                    continue;
                }
                if jobs.capacity() == 0 {
                    jobs.reserve_exact(capacity);
                }
                jobs.push(job);
                queued += reserved;
            }
        }
        flush(&mut jobs, layout, ticks, rows, budget);
    }

    fn reserve_paths(&mut self, rows: &[Vec<Move>], pad: Vec2) {
        let inputs =
            Arc::get_mut(&mut self.inputs).expect("unshared packing during planning");
        for (repo, moves) in rows.iter().enumerate() {
            for m in moves {
                let (low, high) = m.from.outline(pad);
                let (next_low, next_high) = m.to.outline(pad);
                for (dt, row) in inputs[m.start..m.end].iter_mut().enumerate() {
                    let t = m.progress(m.start + dt);
                    let eased = t * t * (3.0 - 2.0 * t);
                    // Support of a set of linearly moving corners is convex. The
                    // interpolation of its endpoint bounds encloses every sample.
                    let input = &mut row[repo];
                    input.low = low.lerp(next_low, eased);
                    input.high = high.lerp(next_high, eased);
                    input.outline =
                        outline::rectangle(input.low, input.high).into_boxed_slice();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::framing, theme::Theme};

    fn box_at(size: Vec2) -> Tile {
        Tile {
            low: -size / framing::VIEWPORT,
            high: size / framing::VIEWPORT,
        }
    }

    #[test]
    fn balancing_a_hold_preserves_both_legs_and_the_final_return() {
        let cell = |id, point| super::super::Cell {
            id,
            point,
            parent: (id > 0).then_some(0),
            slots: Slots::default(),
            offsets: Box::new([Vec2::ZERO]),
        };
        let pose = |height| {
            Arc::new(Pose::new(
                Box::new([
                    cell(0, Vec2::new(-4.0, -2.0)),
                    cell(1, Vec2::new(4.0, 2.0)),
                    cell(2, Vec2::new(-3.0, height)),
                ]),
                1.0,
            ))
        };
        let base = pose(0.0);
        let target = pose(1.0);
        let pad = Vec2::splat(0.34);
        assert!(target.balanced(pad, None, |_| false).is_none());
        let mut moves = Vec::new();
        let out = Move::append(&mut moves, 0, 0, 600, base.clone(), target.clone());
        Move::return_to_base(&mut moves, 0, 600, target.clone(), None, base.clone());
        Move::balance(&mut moves, false, pad, None);
        let improved = &moves[0].to;
        assert!(improved.cells[2].point.y < 1.0);
        assert_eq!(improved.outline(pad), target.outline(pad));
        assert_eq!((improved.low, improved.high), (target.low, target.high));
        assert!(Arc::ptr_eq(improved, &moves[1].from));
        assert!(Arc::ptr_eq(&base, &moves[1].to));
        assert_eq!((moves[0].arrive, moves[1].start), (out, 599 - out));
        for leg in moves {
            assert!(leg.from.reaches(&leg.to, None));
            assert!(leg.from.duration(&leg.to) <= leg.arrive - leg.start);
        }
    }

    #[test]
    fn a_two_leg_return_reaches_its_waypoint_before_turning() {
        let mut layout = Layout::planned_paths(&["a"], 0);
        layout.add("a", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let pose = |point| {
            let mut p = Pose::settled(&layout);
            p.cells[0].point = point;
            Arc::new(p)
        };
        let mut moves = Vec::new();
        Move::return_to_base(
            &mut moves,
            0,
            600,
            pose(Vec2::Y),
            Some(pose(Vec2::X)),
            pose(Vec2::ZERO),
        );
        assert_eq!(moves[0].arrive, moves[1].start);
        assert_eq!(moves[1].arrive, 599);
    }

    #[test]
    fn a_quiet_interval_can_shorten_an_edge_when_the_trip_fits() {
        let paths = ["root", "other/file"];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        layout.dirs[0].position = Vec2::ZERO;
        layout.dirs[1].position = Vec2::new(12.0, 0.0);
        let base = Pose::settled(&layout);
        let geometry = Theme::neon().geometry();
        let target = Target::new(
            box_at(Vec2::new(400.0, 200.0)),
            false,
            geometry,
            geometry.file_max.y,
        );
        let search = Search {
            offsets: &[],
            layout: &layout,
            base: &base,
            current: &base,
            target,
            deadline: None,
        };
        let score = target.score(&base);
        let route = search.quiet(score, 600).expect("shorter certified branch");
        assert!(target.score(&route.end) > score);
        assert!(route.duration(&base) <= 600);
        assert!(search.quiet(score, 1).is_none());
    }

    #[test]
    fn discarded_sparse_samples_do_not_exhaust_the_survey() {
        let mut layout = Layout::planned_paths(&["a", "b", "c", "other/file"], 0);
        for path in ["a", "b", "c", "other/file"] {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        layout.remove("b", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let geometry = Theme::neon().geometry();
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["repo".into()], geometry);
        let mut survey = Survey::new(&layout, 4096, 1024);
        let available = survey.remaining;
        layout.dirs[1].shifting = 1;
        for tick in 0..100 {
            survey.observe(&layout, tick);
        }
        assert_eq!(survey.remaining, available);
        layout.dirs[1].shifting = 0;
        survey.observe(&layout, 100);
        survey.observe(&layout, 101);
        survey.finish(200);
        assert!(!survey.limited);
        assert_eq!(survey.runs[0][0].start, 100);
        assert!(survey.runs[0][0].sites[0].slots.0.is_some());
    }

    #[test]
    fn a_refit_uses_the_occupied_slots_on_both_sides_of_a_gap() {
        let paths = ["first", "removed", "last"];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        layout.remove("removed", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let geometry = Theme::neon().geometry();
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["repo".into()], geometry);
        let mut survey = Survey::new(&layout, 1 << 20, 1024);
        survey.observe(&layout, 0);
        survey.observe(&layout, 1);
        survey.finish(120);
        let run = &survey.runs[0][0];
        let base = Pose::capture(&layout, &run.sites, run.scale);
        let dir = layout.dir(0);
        assert_eq!(
            &*base.cells[0].offsets,
            &[dir.grid.offset(0), dir.grid.offset(2)]
        );
        let mut new = base.clone();
        new.cells[0].offsets.swap(0, 1);
        base.apply(&new, 1.0, &mut layout);
        let last = layout.file_identity("last").unwrap();
        assert_eq!(
            layout.file(last).unwrap().slot_offset,
            base.cells[0].offsets[0]
        );
        layout.restore_refits();
        assert_eq!(layout.file(last).unwrap().slot, 2);
        assert_eq!(
            layout.file(last).unwrap().slot_offset,
            base.cells[0].offsets[1]
        );
        let file = layout.add("replacement", 0.0, 0);
        assert_eq!(layout.file(file).unwrap().slot, 1);
        assert!(!base.cells[0].slots.matches(layout.dir(0)));
    }

    #[test]
    fn a_late_branch_retirement_skips_the_whole_refit() {
        let mut layout = Layout::planned_paths(&["a", "old/b"], 0);
        layout.add("a", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let base = Pose::settled(&layout);
        let mut next = base.clone();
        next.cells[0].point += Vec2::X;
        let tracks = Tracks {
            rows: vec![vec![Move {
                first: 0,
                start: 1,
                arrive: 31,
                end: 32,
                from: Arc::new(base),
                to: Arc::new(next),
            }]]
            .into(),
            bytes: 0,
        };

        // The empty branch is visible for longer than the survey predicted.
        layout.dirs[1].live = true;
        tracks.apply(&mut layout, 1);
        assert_eq!(layout.refitted, [] as [(usize, Vec2); 0]);
        layout.dirs[1].live = false;
        tracks.apply(&mut layout, 16);
        assert_eq!(layout.refitted, [] as [(usize, Vec2); 0]);
    }

    #[test]
    fn two_intervals_commit_in_order_with_the_serial_budget_and_offsets() {
        let paths = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let tile = box_at(Vec2::new(500.0, 100.0));
        let geometry = Theme::neon().geometry();
        let target = Target::new(tile, false, geometry, geometry.file_max.y);
        let targets = [Resize { tick: 0, tile }];
        let allowance = |bytes| Allowance {
            duration: None,
            bytes,
            stats: Counts::default(),
        };
        let mut jobs: Vec<_> = [0, 600]
            .map(|start| {
                let run = Still {
                    start,
                    end: start + 600,
                    sites: Box::new([Site {
                        id: 0,
                        point: layout.dir(0).position,
                        files: 8,
                        slots: Slots::default(),
                    }]),
                    scale: layout.dir(0).file_scale,
                };
                let reserved = run.reservation(1);
                Job {
                    run,
                    targets: &targets,
                    target,
                    repo: 0,
                    last: false,
                    exit: 1200,
                    moves: Vec::new(),
                    budget: allowance(reserved),
                    reserved,
                }
            })
            .into();
        let mut serial = Vec::new();
        let mut expected = allowance(1 << 20);
        for job in &jobs {
            job.run
                .plan(&layout, &targets, target, &mut serial, &mut expected, false);
        }
        let mut rows = [Vec::new()];
        let mut budget = allowance(1 << 20);
        flush(&mut jobs, &layout, 1200, &mut rows, &mut budget);
        assert_eq!(budget.bytes, expected.bytes);
        assert_eq!(budget.stats, expected.stats);
        assert_eq!(rows[0].len(), 4);
        assert_eq!(rows[0].len(), serial.len());
        for (actual, expected) in rows[0].iter().zip(&serial) {
            assert_eq!(
                (actual.first, actual.start, actual.arrive, actual.end),
                (
                    expected.first,
                    expected.start,
                    expected.arrive,
                    expected.end
                )
            );
            assert_eq!(actual.to.cells[0].offsets, expected.to.cells[0].offsets);
        }
    }

    #[test]
    fn a_wider_tile_refills_the_grid_and_returns_before_the_next_birth() {
        let paths = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let still = Still {
            start: 0,
            end: 600,
            sites: Box::new([Site {
                id: 0,
                point: layout.dir(0).position,
                files: 8,
                slots: Slots::default(),
            }]),
            scale: layout.dir(0).file_scale,
        };
        let base = Pose::settled(&layout);
        let tile = box_at(Vec2::new(500.0, 100.0));
        let resizes = [Resize { tick: 60, tile }];
        let geometry = Theme::neon().geometry();
        let target = Target::new(tile, false, geometry, geometry.file_max.y);
        let mut output = Vec::new();
        let mut budget = Allowance {
            duration: None,
            bytes: 1 << 20,
            stats: Counts::default(),
        };
        still.plan(&layout, &resizes, target, &mut output, &mut budget, false);
        assert_eq!(budget.stats.resize, 1);
        let [outward, back] = output.as_slice() else {
            panic!("expected outward and return moves")
        };
        assert_eq!(outward.start, 60);
        assert!(outward.arrive <= back.start);
        assert_eq!(back.arrive, still.end - 1);
        assert!(target.score(&outward.to) > target.score(&base));
        let tracks = Tracks {
            rows: vec![output].into(),
            bytes: 0,
        };
        let mut previous: Vec<_> = layout.files().map(|(_, f)| f.position).collect();
        for tick in 0..=still.end {
            layout.restore_refits();
            tracks.apply(&mut layout, tick);
            for (before, (_, file)) in previous.iter_mut().zip(layout.files()) {
                assert!(
                    before.distance(file.position)
                        <= crate::layout::MAX_SPEED / 60.0 + 1e-5
                );
                *before = file.position;
            }
        }
        assert_eq!(layout.refitted, [] as [(usize, Vec2); 0]);
        for (_, file) in layout.files() {
            assert_eq!(
                file.slot_offset,
                layout.dir(file.dir).grid.offset(file.slot)
            );
        }
        budget.duration = Some(Duration::ZERO);
        let mut fallback = Vec::new();
        still.plan(&layout, &resizes, target, &mut fallback, &mut budget, false);
        assert!(fallback.is_empty());
        assert_eq!(budget.stats.timed, 1);
        budget.bytes = 0;
        still.plan(&layout, &resizes, target, &mut fallback, &mut budget, false);
        assert!(fallback.is_empty());
        assert_eq!(budget.stats.storage, 1);
    }
}
