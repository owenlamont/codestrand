use super::{
    Arc, Duration, Instant, Layout, Packing, Pose, Site, Slots, Target, Tile, Vec2,
    outline,
    search::{Route, Search},
};
use crate::layout::planner::{MAX_SEARCH_FILES, MAX_SEARCH_SITES};
use crate::model::Time;

/// Seconds between retained samples of a drifting base.
const CADENCE: f32 = 0.5;
/// Factors a pose's files shrink by, in turn, until a newcomer finds room.
const SHRINKS: [f32; 8] = [1.5, 2.0, 3.0, 4.0, 8.0, 16.0, 32.0, 64.0];
/// The sampled bases, latest first, that a pose tries to return to.
const LANDINGS: usize = 3;
/// The poses a resting pose remembers of its way from the base.
const TRAIL: usize = 6;
/// Seconds before a drifting base gets another departure attempt.
const RETRY: f32 = 2.0;
/// The largest gap between playback and a departing pose that reads as no jump.
const SEAM: f32 = 1e-4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Claim {
    tick: usize,
    site: usize,
    slot: usize,
}

#[derive(Default)]
struct Observation {
    latest: Vec<Site>,
    current: Vec<Site>,
    claims: Vec<Claim>,
    first: usize,
    kept: usize,
    scale: f32,
    // The file scale of the latest sample.
    sampled: f32,
    busy: bool,
    // Whether any tick of the run being observed was busy.
    restless: bool,
    link: Link,
}

/// How the run being observed follows the last kept one.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Link {
    /// A different tree.
    #[default]
    Fresh,
    /// The same tree across a directory birth or retirement.
    Graft,
    /// The same directories.
    Linked,
}

impl Observation {
    const CLAIM_BYTES: u128 = (2 * size_of::<Claim>()) as u128;

    fn slot_bytes(files: usize) -> u128 {
        ((4 * files + 8) * size_of::<usize>()) as u128
    }

    fn discard_latest(&mut self, remaining: &mut u128, bytes: &mut u128) {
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
        let cost = Self::slot_bytes(dir.files);
        *remaining = remaining.checked_sub(cost)?;
        *bytes += cost;
        Some(Slots::capture(dir))
    }

    fn unlink(&mut self, remaining: &mut u128, bytes: &mut u128) {
        let cost = self.claims.len() as u128 * Self::CLAIM_BYTES;
        *remaining += cost;
        *bytes -= cost;
        self.claims.clear();
        self.link = Link::Fresh;
    }

    /// Records the slots that `latest` fills and `current` leaves empty, in the
    /// directories both hold.
    fn claim(&mut self, tick: usize, remaining: &mut u128, bytes: &mut u128) {
        for (site, new) in self.latest.iter().enumerate() {
            let Ok(old) = self.current.binary_search_by_key(&new.id, |s| s.id) else {
                continue;
            };
            let old = &self.current[old];
            if old.files == new.files && old.slots == new.slots {
                continue;
            }
            for slot in (0..new.files).map(|i| new.slots.index(i)) {
                if old.slots.position(old.files, slot).is_ok() {
                    continue;
                }
                if Self::CLAIM_BYTES > *remaining {
                    return self.unlink(remaining, bytes);
                }
                *remaining -= Self::CLAIM_BYTES;
                *bytes += Self::CLAIM_BYTES;
                self.claims.push(Claim { tick, site, slot });
            }
        }
    }
}

struct Still {
    start: usize,
    end: usize,
    sites: Box<[Site]>,
    scale: f32,
    // Whether the directories match the previous sample's, and the slots filled since.
    linked: bool,
    // Whether an unlinked sample follows the previous one at once, its directories
    // born or retired between them; its claims then cover the survivors.
    graft: bool,
    // Whether the base is unfit to leave: a directory waits for its first file, or
    // the files have no size yet.
    busy: bool,
    claims: Box<[Claim]>,
}

impl Still {
    /// The tick its first new file arrives, which may precede a sparse sample.
    fn due(&self) -> usize {
        self.claims.first().map_or(self.start, |claim| claim.tick)
    }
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
        let batch =
            batch_ticks * crate::layout::RegionSample::bytes(layout.dir_count(), 0);
        let memory = memory.min(batch as u128);
        let repositories = layout.repositories.len();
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

    pub(crate) fn observe(&mut self, layout: &Layout, tick: usize) {
        self.sample(layout);
        self.mark(tick);
    }

    /// Reads the layout, replacing a sample that `mark` gave no tick.
    pub(crate) fn sample(&mut self, layout: &Layout) {
        if self.limited {
            return;
        }
        for obs in &mut self.observations {
            obs.discard_latest(&mut self.remaining, &mut self.bytes);
            obs.busy = false;
        }
        for (id, dir) in layout.dirs() {
            let obs = &mut self.observations[dir.repository];
            obs.busy |= (dir.files == 0 && dir.children == 0)
                || dir.shifting > 0
                || dir.file_scale <= 0.0;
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
        for obs in &mut self.observations {
            let root = obs.latest.first();
            obs.sampled = root.map_or(1.0, |site| layout.dir(site.id).file_scale);
        }
    }

    /// Records the last sample as the layout at `tick`.
    pub(crate) fn mark(&mut self, tick: usize) {
        if self.limited {
            return;
        }
        for (repo, obs) in self.observations.iter_mut().enumerate() {
            let scale = obs.sampled;
            if scale.to_bits() == obs.scale.to_bits() && obs.latest == obs.current {
                obs.restless |= obs.busy;
                continue;
            }
            let same = !obs.latest.is_empty()
                && obs.latest.len() == obs.current.len()
                && obs
                    .latest
                    .iter()
                    .zip(&obs.current)
                    .all(|(a, b)| a.id == b.id);
            if !Self::close(
                obs,
                tick,
                self.minimum,
                !same,
                &mut self.runs[repo],
                &mut self.remaining,
                &mut self.bytes,
            ) {
                self.limited = true;
                break;
            }
            if !same {
                obs.unlink(&mut self.remaining, &mut self.bytes);
                // A tree that keeps its root across a birth or retirement can keep
                // a pose.
                let root = obs.latest.first().map(|s| s.id);
                if root.is_some()
                    && root == obs.current.first().map(|s| s.id)
                    && self.runs[repo].last().is_some_and(|run| run.end == tick)
                {
                    obs.link = Link::Graft;
                }
            }
            if obs.link != Link::Fresh {
                obs.claim(tick, &mut self.remaining, &mut self.bytes);
            }
            obs.first = tick;
            obs.scale = scale;
            obs.restless = obs.busy;
            std::mem::swap(&mut obs.current, &mut obs.latest);
        }
    }

    /// Keeps the finished run when it is long, due as a sample or `forced`.
    fn close(
        obs: &mut Observation,
        end: usize,
        minimum: usize,
        forced: bool,
        runs: &mut Vec<Still>,
        remaining: &mut u128,
        bytes: &mut u128,
    ) -> bool {
        // A grafted run starts where the pose changes hands, so it is kept.
        if !obs.current.iter().any(|s| s.files > 0)
            || obs.first >= end
            || !(forced
                || obs.link == Link::Graft
                || obs.first + minimum < end
                || obs.first >= obs.kept + ticks(CADENCE))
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
            linked: obs.link == Link::Linked,
            graft: obs.link == Link::Graft,
            busy: obs.restless,
            claims: std::mem::take(&mut obs.claims).into(),
        });
        obs.link = Link::Linked;
        obs.kept = end;
        true
    }

    fn finish(&mut self, ticks: usize) {
        for (obs, runs) in self.observations.iter_mut().zip(&mut self.runs) {
            if !self.limited {
                self.limited = !Self::close(
                    obs,
                    ticks,
                    self.minimum,
                    true,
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
pub(super) struct Move {
    first: usize,
    start: usize,
    arrive: usize,
    end: usize,
    from: Arc<Pose>,
    to: Arc<Pose>,
}

#[cfg(test)]
impl From<&super::track::Leg> for Move {
    fn from(leg: &super::track::Leg) -> Self {
        Self {
            first: 0,
            start: leg.start,
            arrive: leg.arrive,
            end: leg.end,
            from: leg.from.clone(),
            to: leg.to.clone(),
        }
    }
}

impl Move {
    fn append(
        output: &mut Vec<Self>,
        first: usize,
        start: usize,
        end: usize,
        [from, to]: [Arc<Pose>; 2],
    ) -> usize {
        if output.len() > first {
            let prior = output.last_mut().expect("previous leg");
            debug_assert!(prior.arrive <= start);
            prior.end = start;
        }
        let arrive = start + from.span(&to);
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
    pub(in crate::layout::packing) fn apply(
        &self,
        layout: &mut Layout,
        tick: usize,
        files: bool,
    ) {
        for (repo, moves) in self.rows.iter().enumerate() {
            let index = moves.partition_point(|m| m.end <= tick);
            let Some(motion) = moves.get(index).filter(|m| tick >= m.start) else {
                continue;
            };
            if layout.skipped_refits.get(repo) == Some(&Some(motion.first)) {
                continue;
            }
            // Every leg since the base shares one proof, so joining midway would
            // jump once a late site disappears.
            let pose = &motion.from;
            // Playback animates through commit pauses, so its tile may not have
            // reached the pose a refit departs from.
            let departs = moves[motion.first].start == tick;
            if departs
                && pose.cells.iter().any(|cell| {
                    let dir = layout.dir(cell.id);
                    dir.live
                        && (dir.position.distance(cell.point) > SEAM
                            || (dir.file_scale - pose.scale).abs() > SEAM)
                })
            {
                layout.skipped_refits.resize(self.rows.len(), None);
                layout.skipped_refits[repo] = Some(motion.first);
                continue;
            }
            // A directory the pose just gave up fades where the pose held it.
            let ended = moves[..index].iter().rev().take_while(|m| m.end == tick);
            let held =
                ended.flat_map(|m| m.to.cells.iter().map(|cell| (cell, m.to.scale)));
            for (cell, scale) in held {
                let dir = &mut layout.dirs[cell.id];
                if !dir.live {
                    (dir.position, dir.file_scale) = (cell.point, scale);
                }
            }
            let progress = motion.progress(tick);
            motion.from.apply(&motion.to, progress, files, layout);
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
    placed: usize,
    carried: usize,
    shrunk: usize,
    returned: usize,
    dropped: usize,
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
        self.placed += other.placed;
        self.carried += other.carried;
        self.shrunk += other.shrunk;
        self.returned += other.returned;
        self.dropped += other.dropped;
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
            "directory refits attempts={} accepted={} opening={} resizes={} short={} time_limits={} memory_limits={} size_limits={} longest_ticks={} warm={} improved={} staged={} placed={} carried={} shrunk={} returned={} dropped={}",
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
            self.placed,
            self.carried,
            self.shrunk,
            self.returned,
            self.dropped,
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

/// One chain of a job with the tiles it plans under.
struct Leg<'a> {
    chain: Chain,
    targets: &'a [Resize],
    target: Target,
    last: bool,
}

/// Chains of one repository that follow each other at once, so a pose passes from
/// each to the next.
struct Job<'a> {
    legs: Vec<Leg<'a>>,
    repo: usize,
    exit: usize,
    moves: Vec<Move>,
    budget: Allowance,
    reserved: u128,
}

impl Leg<'_> {
    /// The leg's tile at `tick`, for work that no planning time limit cuts short.
    fn scene<'a>(&'a self, layout: &'a Layout, tick: usize) -> Scene<'a> {
        let resize = self.targets.partition_point(|r| r.tick <= tick);
        let tile = self.targets[resize.saturating_sub(1)].tile;
        Scene {
            layout,
            targets: self.targets,
            target: Target {
                tile,
                ..self.target
            },
            deadline: None,
        }
    }
}

#[cfg(test)]
impl Leg<'_> {
    fn plan(
        &self,
        layout: &Layout,
        output: &mut Vec<Move>,
        budget: &mut Allowance,
        entry: Option<Carry>,
    ) -> Option<Carry> {
        let legs = std::slice::from_ref(self);
        self.chain.plan(layout, legs, output, budget, entry)
    }
}

/// Whether `pose` has a future with no jump: it takes each newcomer as it stands
/// until a gap in which it has a proven return to the base, or until playback ends.
/// It came from the base by way of `trail`, last changed at `since` and covers sample
/// `covered` of the first leg. A pose that must take its `next` newcomer first finds
/// no return before that one.
fn secure(
    layout: &Layout,
    legs: &[Leg<'_>],
    (pose, mut trail): (&Pose, &[&Pose]),
    (unit, mut since, mut covered): (f32, usize, usize),
    next: bool,
) -> bool {
    let mut pose = std::borrow::Cow::Borrowed(pose);
    let mut gap = !next;
    for (index, leg) in legs.iter().enumerate() {
        let chain = &leg.chain;
        if index > 0 {
            let start = chain.stills[0].start;
            let before = &legs[index - 1];
            let scene = before.scene(layout, start);
            let route = (&*pose, trail);
            let landing = before.chain.landing(&scene, route, covered, (since, start));
            if gap && landing.is_some() {
                return true;
            }
            let seated = chain
                .receives(leg.targets)
                .then(|| chain.seat(&leg.scene(layout, start), &pose, unit));
            let Some(seated) = seated.flatten() else {
                return false;
            };
            (pose, since, covered) = (std::borrow::Cow::Owned(seated), start, 0);
            (gap, trail) = (true, &[]);
        }
        let Some(newcomer) = chain.stills.get(covered + 1) else {
            continue;
        };
        let at = newcomer.due();
        let scene = leg.scene(layout, at);
        let lands = |pose: &Pose, covered, gap| {
            chain.landing(&scene, (pose, trail), covered, gap).is_some()
        };
        if gap && lands(&pose, covered, (since, at)) {
            return true;
        }
        let Some(mut choice) = chain.cover(&scene, &[&*pose], at, covered, &mut 0)
        else {
            return false;
        };
        let filled = choice.poses.pop().expect("held pose");
        let claimed = (covered + 1..=choice.covered)
            .rev()
            .find(|&still| !chain.stills[still].claims.is_empty());
        since = claimed.map_or(at, |still| chain.stills[still].start.max(at));
        (pose, covered) = (std::borrow::Cow::Owned(filled), choice.covered);
        gap = true;
        if let Some(blocked) = chain.stills.get(covered + 1) {
            return lands(&pose, covered, (since, blocked.due()));
        }
    }
    true
}

impl Job<'_> {
    fn solve(&mut self, layout: &Layout, ticks: usize) {
        let mut carry = None;
        for index in 0..self.legs.len() {
            let legs = &self.legs[index..];
            let (moves, budget) = (&mut self.moves, &mut self.budget);
            carry = legs[0]
                .chain
                .plan(layout, legs, moves, budget, carry.take());
        }
        if self.legs[self.legs.len() - 1].last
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

/// Reaches from a parent to try for a new directory whose base ray is `ray`, shortest
/// first and then nearest its base direction.
fn fan(ray: Vec2) -> impl Iterator<Item = Vec2> {
    const LENGTHS: [f32; 10] = [0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0];
    let turns = (0..24_u8).map(|step| {
        let side = if step % 2 == 0 { 1.0 } else { -1.0 };
        side * f32::from(step.div_ceil(2)) * std::f32::consts::PI / 12.0
    });
    LENGTHS.into_iter().flat_map(move |length| {
        turns
            .clone()
            .map(move |turn| Vec2::from_angle(turn).rotate(ray) * length)
    })
}

/// Reaches from cell `around` for the unseated cell `new`, between the branches
/// `settled` there in the turn it holds in `base`. The first keep its base share of
/// that gap at `reach` and multiples of it, so cells born together keep the room the
/// base gave them; the rest split the gap at lengths that follow the nearest branch.
fn sector(
    pose: &Pose,
    base: &Pose,
    (around, new): (usize, usize),
    settled: &[bool],
    reach: f32,
) -> Vec<Vec2> {
    use std::f32::consts::TAU;
    const SHARES: [f32; 7] = [0.5, 0.25, 0.75, 0.125, 0.875, 0.375, 0.625];
    const NEAR: [f32; 6] = [1.0, 1.5, 2.0, 0.75, 3.0, 0.5];
    const FAR: [f32; 8] = [0.5, 0.25, 0.75, 1.0, 0.125, 1.5, 2.0, 3.0];
    let angle = |pose: &Pose, i: usize| {
        let ray = pose.cells[i].point - pose.cells[around].point;
        ray.y.atan2(ray.x)
    };
    let turn = angle(base, new);
    let after = |i: usize| (angle(base, i) - turn).rem_euclid(TAU);
    let branches = || {
        let children = (0..pose.cells.len())
            .filter(|&i| settled[i] && pose.cells[i].parent == Some(around));
        pose.cells[around].parent.into_iter().chain(children)
    };
    let next = branches().min_by(|&a, &b| after(a).total_cmp(&after(b)));
    let previous = branches().max_by(|&a, &b| after(a).total_cmp(&after(b)));
    let (from, width, share) = match (previous, next) {
        (Some(previous), Some(next)) if previous != next => {
            let gap = |pose: &Pose| {
                (angle(pose, next) - angle(pose, previous)).rem_euclid(TAU)
            };
            let share = (turn - angle(base, previous)).rem_euclid(TAU) / gap(base);
            (angle(pose, previous), gap(pose), share)
        }
        (Some(only), _) => {
            let share = (turn - angle(base, only)).rem_euclid(TAU) / TAU;
            (angle(pose, only), TAU, share)
        }
        _ => (turn, TAU, 0.0),
    };
    let nearest = branches()
        .map(|i| pose.cells[i].point.distance(pose.cells[around].point))
        .min_by(f32::total_cmp)
        .unwrap_or(reach);
    let kept = Vec2::from_angle(from + share.clamp(0.0, 1.0) * width) * reach;
    let split = FAR.into_iter().flat_map(|length| {
        SHARES
            .into_iter()
            .map(move |share| Vec2::from_angle(from + share * width) * nearest * length)
    });
    NEAR.into_iter()
        .map(|length| kept * length)
        .chain(split)
        .collect()
}

/// `route` with each placed file on every pose.
fn filled(route: &[&Pose], claims: &[(usize, usize, Vec2)]) -> Vec<Pose> {
    let fill = |pose: &&Pose| {
        let mut pose = (*pose).clone();
        for &(site, slot, offset) in claims {
            pose.insert(site, slot, offset);
        }
        pose
    };
    route.iter().map(fill).collect()
}

/// The next resize or opening after `now`.
fn wake(targets: &[Resize], openings: &[usize], now: usize) -> usize {
    let resize = targets.get(targets.partition_point(|r| r.tick <= now));
    let opening = openings.get(openings.partition_point(|&t| t <= now));
    resize
        .map(|r| r.tick)
        .into_iter()
        .chain(opening.copied())
        .min()
        .unwrap_or(usize::MAX)
}

/// A chain's planning position.
struct Cursor {
    now: usize,
    /// The first move of the group that the resting pose belongs to.
    first: usize,
    resting: Option<Hold>,
    /// The resize, sample and tick of the last decision that found nothing.
    tried: Option<(usize, usize, usize)>,
    /// The resize under which a decision last ran out of planning time.
    limited: Option<usize>,
    /// The resize of the last full solve.
    solved: Option<usize>,
}

impl Cursor {
    /// Records a decision under `resize`: whether it solved in full and ran out of time.
    fn solve(&mut self, resize: usize, warm: bool, timed: bool) {
        self.limited = timed.then_some(resize).or(self.limited);
        self.solved = warm.then_some(resize).or(self.solved);
    }

    fn new(now: usize, first: usize) -> Self {
        Self {
            now,
            first,
            resting: None,
            tried: None,
            limited: None,
            solved: None,
        }
    }

    /// Rests from `start` in `pose`, seated from the one the chain before handed over.
    fn enter(
        &mut self,
        output: &mut Vec<Move>,
        carry: &Carry,
        pose: Pose,
        (start, end): (usize, usize),
    ) {
        let pose = Arc::new(pose);
        let rest = [pose.clone(), pose.clone()];
        Move::append(output, carry.first, start, end, rest);
        self.first = carry.first;
        self.now = start;
        self.resting = Some(Hold {
            pose,
            arrive: start,
            wake: start,
            covered: 0,
            unit: carry.unit,
            since: start,
            ahead: None,
            trail: Vec::new(),
        });
    }

    /// Ends the chain, passing a resting pose to the next one.
    fn leave(self) -> Option<Carry> {
        let held = self.resting?;
        Some(Carry {
            first: self.first,
            pose: held.pose,
            unit: held.unit,
        })
    }

    /// Returns the resting pose to the base along `route`; the base shows from
    /// `shown`.
    fn land(
        &mut self,
        output: &mut Vec<Move>,
        shown: usize,
        route: Vec<Arc<Pose>>,
        stats: &mut Counts,
    ) {
        let held = self.resting.take().expect("resting pose");
        eprintln!(
            "directory refit return tick={} sites={}",
            self.now,
            held.pose.cells.len()
        );
        let mut from = held.pose;
        let mut arrive = self.now;
        for to in route {
            let leg = [from, to.clone()];
            arrive = Move::append(output, self.first, arrive, shown, leg);
            from = to;
        }
        debug_assert!(arrive < shown);
        stats.returned += 1;
        self.tried = None;
        self.now = shown;
    }

    /// Gives up a pose that nothing could keep legal: the base jumps in at `now`.
    fn drop_pose(&mut self, output: &mut [Move], stats: &mut Counts, cause: &str) {
        let held = self.resting.take().expect("resting pose");
        if let Some(last) = output.last_mut() {
            last.end = last.end.min(self.now.max(last.start + 1));
        }
        stats.dropped += 1;
        eprintln!(
            "directory refit limit tick={} sites={} reason={cause}",
            self.now,
            held.pose.cells.len()
        );
        self.tried = None;
    }

    /// Appends the legs of `choice` from the current tick and rests at their end,
    /// returning the travel ticks.
    fn depart(
        &mut self,
        output: &mut Vec<Move>,
        choice: Choice,
        (wake, end): (usize, usize),
    ) -> usize {
        let mut poses = choice.poses.into_iter().map(Arc::new);
        let mut from = poses.next().expect("route start");
        let mut arrive = self.now;
        let mut trail = self.resting.take().map_or_else(Vec::new, |held| held.trail);
        for to in poses {
            let leg = [from.clone(), to.clone()];
            arrive = Move::append(output, self.first, arrive, end, leg);
            trail.push(from);
            from = to;
        }
        let kept = trail.len().saturating_sub(TRAIL);
        trail.drain(..kept);
        let travel = arrive - self.now;
        self.resting = Some(Hold {
            unit: from.scale,
            pose: from,
            arrive,
            wake,
            covered: choice.covered,
            since: arrive,
            ahead: None,
            trail,
        });
        self.tried = None;
        self.now = arrive;
        travel
    }
}

/// A resting pose handed to the next chain, in the group that starts at `first`.
struct Carry {
    first: usize,
    pose: Arc<Pose>,
    unit: f32,
}

/// A route, the tick it rests and the last sample whose files all have a slot on it.
struct Choice {
    poses: Vec<Pose>,
    rest: usize,
    covered: usize,
}

struct Hold {
    pose: Arc<Pose>,
    arrive: usize,
    // When to look for a better pose again.
    wake: usize,
    // The last sample whose files all have a slot.
    covered: usize,
    // The file size that seats are measured in: the pose's when it last travelled.
    unit: f32,
    // The tick the pose last changed.
    since: usize,
    // The start of the move that makes way for the next newcomer.
    ahead: Option<(usize, Ahead)>,
    // The poses it came by since its directories last changed, the base first.
    trail: Vec<Arc<Pose>>,
}

/// What a resting pose does before a newcomer it has no room for.
enum Ahead {
    /// Its files shrink by this factor, ending as the newcomer arrives.
    Shrink(f32),
    /// It returns to the base along this route, and the base shows from this tick.
    Land(usize, Vec<Arc<Pose>>),
}

/// Samples of one repository's base between which only files come and go.
struct Chain {
    stills: Vec<Still>,
}

struct Scene<'a> {
    layout: &'a Layout,
    targets: &'a [Resize],
    target: Target,
    deadline: Option<Instant>,
}

impl Chain {
    fn size(&self) -> (usize, usize) {
        let files = |still: &Still| still.sites.iter().map(|s| s.files).sum::<usize>();
        let claims = self.stills.iter().map(|s| s.claims.len()).sum::<usize>();
        let most = self.stills.iter().map(files).max().unwrap_or(0);
        (self.stills[0].sites.len(), most + claims)
    }

    /// Start ticks of the samples that follow a deletion or end a drift, either of
    /// which may leave room for a better pose.
    fn openings(&self) -> Vec<usize> {
        let files = |still: &Still| still.sites.iter().map(|s| s.files).sum::<usize>();
        let rests = |still: &Still| still.end > still.start + 1;
        self.stills
            .windows(2)
            .filter(|pair| {
                files(&pair[0]) + pair[1].claims.len() > files(&pair[1])
                    || (rests(&pair[1]) && !rests(&pair[0]))
            })
            .map(|pair| pair[1].start)
            .collect()
    }

    /// `pose` without the slots emptied by sample `index` that no later file takes
    /// before sample `until`.
    fn pruned(&self, pose: &Pose, index: usize, until: usize) -> Option<Pose> {
        let still = &self.stills[index];
        let later = || {
            self.stills[index + 1..=until]
                .iter()
                .flat_map(|s| &*s.claims)
        };
        let keep = |site: usize, slot| {
            let live = &still.sites[site];
            live.slots.position(live.files, slot).is_ok()
                || later().any(|claim| (claim.site, claim.slot) == (site, slot))
        };
        pose.pruned(keep)
    }

    fn space(cells: usize, files: usize) -> (u128, u128) {
        let retained = (size_of::<Pose>()
            + 2 * size_of::<usize>()
            + size_of::<super::Cell>() * cells
            + size_of::<Vec2>() * files
            + 2 * size_of::<Move>()) as u128;
        let scratch = retained * 4 + super::search::working_bytes(cells, files);
        (retained, scratch)
    }

    fn reservation(&self, resizes: usize) -> u128 {
        let (cells, files) = self.size();
        if cells > MAX_SEARCH_SITES || files > MAX_SEARCH_FILES {
            return 0;
        }
        let (retained, scratch) = Self::space(cells, files);
        let poses = (3 * (resizes + self.stills.len()) + 7) as u128;
        scratch
            + super::search::cache_bytes(cells, files)
            + super::search::warm_bytes(cells, files)
            + poses * (retained + 2 * size_of::<Move>() as u128)
    }

    /// A free lattice slot for a file joining `site` at `tick`, clear for the rest
    /// of the route and widening the outline least.
    fn place(
        scene: &Scene<'_>,
        poses: &[Pose],
        times: &[usize],
        tick: usize,
        site: usize,
    ) -> Option<Vec2> {
        let end = poses.last().expect("route end");
        let cell = &end.cells[site];
        let (low, high) = end.outline(scene.target.pad);
        let reach = scene.target.pad * end.scale;
        let mut best: Option<(f32, Vec2)> = None;
        let lattice = scene
            .layout
            .dir(cell.id)
            .grid
            .candidates(cell.offsets.len() + 1);
        for (index, offset) in lattice.enumerate() {
            if index.is_multiple_of(128) && super::search::expired(scene.deadline) {
                return None;
            }
            if cell
                .offsets
                .iter()
                .any(|&o| (o - offset).abs().max_element() < 2.0 * super::HALF)
            {
                continue;
            }
            let point = cell.point + offset * end.scale;
            let growth = (low - (point - reach))
                .max(point + reach - high)
                .max(Vec2::ZERO)
                .element_sum();
            if best.is_some_and(|(least, _)| least <= growth) {
                continue;
            }
            let moving = poses.windows(2).zip(times.windows(2)).all(|(pair, span)| {
                tick >= span[1] || {
                    let progress = crate::tile_planner::timing::progress(
                        tick.saturating_sub(span[0]),
                        span[1] - span[0],
                    );
                    pair[0].admits(&pair[1], progress, site, offset)
                }
            });
            if moving && end.admits(end, 1.0, site, offset) {
                best = Some((growth, offset));
                if growth == 0.0 {
                    break;
                }
            }
        }
        best.map(|(_, offset)| offset)
    }

    /// Places each file `still` adds on every pose; false when one finds no slot.
    fn join(
        scene: &Scene<'_>,
        still: &Still,
        poses: &mut [Pose],
        times: &[usize],
        claims: &mut Vec<(usize, usize, Vec2)>,
    ) -> bool {
        for claim in &*still.claims {
            let end = &poses[poses.len() - 1];
            let cell = &end.cells[claim.site];
            if cell.slots.position(cell.offsets.len(), claim.slot).is_ok() {
                continue;
            }
            let files = end.cells.iter().map(|c| c.offsets.len()).sum::<usize>();
            if files >= MAX_SEARCH_FILES {
                return false;
            }
            let Some(offset) = Self::place(scene, poses, times, claim.tick, claim.site)
            else {
                return false;
            };
            for pose in &mut *poses {
                pose.insert(claim.site, claim.slot, offset);
            }
            claims.push((claim.site, claim.slot, offset));
        }
        true
    }

    /// `route`, leaving at `start` from a pose that covers sample `covered`, with a
    /// slot for every file that arrives before it rests and for as many later ones
    /// as find one. A route still moving when its chain ends has none.
    fn cover(
        &self,
        scene: &Scene<'_>,
        route: &[&Pose],
        start: usize,
        covered: usize,
        placed: &mut usize,
    ) -> Option<Choice> {
        let mut times = vec![start];
        for (leg, pair) in route.windows(2).enumerate() {
            times.push(times[leg] + pair[0].span(pair[1]));
        }
        let rest = times[times.len() - 1];
        if rest >= self.stills[self.stills.len() - 1].end {
            return None;
        }
        // A tile that resizes before the route ends must not leave it worse off.
        let arrival = scene.targets.partition_point(|r| r.tick <= rest) - 1;
        let ahead = Target {
            tile: scene.targets[arrival].tile,
            ..scene.target
        };
        if ahead.score(route[route.len() - 1]) < ahead.score(route[0]) {
            return None;
        }
        let mut poses = filled(route, &[]);
        let mut claims = Vec::new();
        let mut reached = covered;
        for (index, still) in self.stills.iter().enumerate().skip(covered + 1) {
            if super::search::expired(scene.deadline) {
                return None;
            }
            if !Self::join(scene, still, &mut poses, &times, &mut claims) {
                if still.due() <= rest {
                    return None;
                }
                break;
            }
            reached = index;
        }
        *placed += claims.len();
        Some(Choice {
            poses,
            rest,
            covered: reached,
        })
    }

    /// `pose` over the directories of `first`: each survivor where it stands, each
    /// new directory at a certified site in its parent's branch order, and each file
    /// that arrived with them in a free slot. A `tight` seat is where the tree fits its tile best; otherwise it is the nearest
    /// to the base direction that leaves the base's room.
    fn graft(
        scene: &Scene<'_>,
        pose: &Pose,
        first: &Still,
        (tight, unit): (bool, f32),
    ) -> Option<Pose> {
        let base = Pose::capture(scene.layout, &first.sites, first.scale);
        let mut cells = base.cells.to_vec();
        let mut seated = vec![false; cells.len()];
        let mut seats = Vec::with_capacity(pose.cells.len());
        for cell in &pose.cells {
            let seat = first.sites.binary_search_by_key(&cell.id, |s| s.id).ok();
            seats.push(seat);
            let Some(seat) = seat else { continue };
            let parent = cells[seat].parent;
            if parent.map(|p| cells[p].id) != cell.parent.map(|p| pose.cells[p].id) {
                return None;
            }
            cells[seat] = super::Cell {
                parent,
                ..cell.clone()
            };
            seated[seat] = true;
        }
        let mut grafted = Pose::new(cells.into(), pose.scale);
        let settled = seated.clone();
        // The base spreads its sites for its own file size, so a seat is measured
        // in files of size `unit`, which stays as the pose's files shrink.
        let scaled = if first.scale > 0.0 {
            unit / first.scale
        } else {
            unit
        };
        let reach = |cell: &super::Cell| {
            let files = cell.offsets.iter().map(|o| o.length());
            files.fold(super::NODE_RADIUS, f32::max) + super::HALF
        };
        let room = if tight { 1.0 } else { 2.0 };
        // A parent takes its seat before its children.
        while let Some(new) = (0..seated.len())
            .find(|&i| !seated[i] && grafted.cells[i].parent.is_some_and(|p| seated[p]))
        {
            if super::search::expired(scene.deadline) {
                return None;
            }
            let parent = grafted.cells[new].parent?;
            let towards = base.cells[new].point - base.cells[parent].point;
            let span = reach(&grafted.cells[new]) + reach(&grafted.cells[parent]);
            let ray = towards.normalize_or(Vec2::X) * span * unit * room;
            let origin = grafted.cells[parent].point;
            seated[new] = true;
            let mut best: Option<(f32, Vec2)> = None;
            let kept = towards.length() * scaled * room;
            let turns = sector(&grafted, &base, (parent, new), &settled, kept);
            for reach in turns.into_iter().chain(fan(ray)) {
                grafted.cells[new].point = origin + reach;
                if !grafted.seats(new, &seated)
                    || !grafted.ordered(&base, parent, &seated)
                {
                    continue;
                }
                let fit = scene
                    .target
                    .score(&Pose::new(grafted.cells.clone(), pose.scale));
                if best.is_none_or(|(score, _)| fit > score) {
                    best = Some((fit, reach));
                }
                if !tight {
                    break;
                }
            }
            grafted.cells[new].point = origin + best?.1;
        }
        if seated.contains(&false) {
            return None;
        }
        let mut grafted = Pose::new(grafted.cells, pose.scale);
        let start = [first.start];
        for claim in &*first.claims {
            let cell = &grafted.cells[claim.site];
            if cell.slots.position(cell.offsets.len(), claim.slot).is_ok() {
                continue;
            }
            let files = grafted.cells.iter().map(|c| c.offsets.len()).sum::<usize>();
            if files >= MAX_SEARCH_FILES {
                return None;
            }
            let poses = std::slice::from_ref(&grafted);
            let offset = Self::place(scene, poses, &start, claim.tick, claim.site)?;
            grafted.insert(claim.site, claim.slot, offset);
        }
        grafted.reaches(&grafted, scene.deadline).then_some(grafted)
    }

    /// The best certified route from `current` at tick `at`.
    #[expect(clippy::too_many_arguments, reason = "one decision's whole context")]
    fn decide(
        &self,
        scene: &Scene<'_>,
        offsets: &[super::search::Offsets],
        at: usize,
        base: &Pose,
        current: &Pose,
        (covered, secured): (usize, &dyn Fn(&Choice) -> bool),
        warm: bool,
        stats: &mut Counts,
    ) -> Option<Choice> {
        let search = Search {
            offsets,
            layout: scene.layout,
            base,
            current,
            target: scene.target,
            deadline: scene.deadline,
        };
        let mut choice = None;
        let mut placed = 0;
        let mut accept = |route: &[&Pose]| {
            let mut count = 0;
            // A pose that could not take its next newcomers is no place to rest.
            let found = self
                .cover(scene, route, at, covered, &mut count)
                .filter(|choice| secured(choice));
            let fits = found.is_some();
            if fits {
                choice = found;
                placed = count;
            }
            fits
        };
        stats.attempts += 1;
        let mut best = search
            .improve(|candidate| accept(&[current, candidate]))
            .map(|end| Route { via: None, end });
        let warm = warm && !super::search::expired(scene.deadline);
        stats.warm += usize::from(warm);
        let score = scene
            .target
            .score(best.as_ref().map_or(current, |r| &r.end));
        let limit = ticks(crate::model::WINDOW_SECONDS);
        if warm
            && let Some(route) =
                search.quiet(score, limit, |route| accept(&route.poses(current)))
        {
            stats.improved += 1;
            stats.staged += usize::from(route.via.is_some());
            best = Some(route);
        }
        // Secondary choices spend only the time the primary solve left over.
        if let Some(route) = &best
            && current.cells.len() > 2
            && !super::search::expired(scene.deadline)
        {
            let poses = route.poses(current);
            let lead = &poses[..poses.len() - 1];
            let from = lead[lead.len() - 1];
            let travel = from.span(&route.end);
            // An accepted pose replaces the choice, whether or not the clock then ends.
            let balance = |pose: &Pose| {
                from.span(pose) <= travel
                    && from.reaches(pose, scene.deadline)
                    && accept(&[lead, &[pose]].concat())
            };
            route
                .end
                .balanced(scene.target.pad, scene.deadline, balance);
        }
        if super::search::expired(scene.deadline) {
            stats.timed += 1;
            eprintln!(
                "directory refit planning limit tick={at} sites={} files={}",
                current.cells.len(),
                current.cells.iter().map(|c| c.offsets.len()).sum::<usize>()
            );
        }
        stats.short += usize::from(best.is_none());
        stats.placed += placed;
        best.and(choice)
    }

    /// Moves `index` to the cursor's sample, then the cursor to the next tick at
    /// which something can change: true when it moved, none when nothing is left.
    fn seek(
        &self,
        targets: &[Resize],
        cursor: &mut Cursor,
        index: &mut usize,
    ) -> Option<bool> {
        let now = cursor.now;
        while self.stills.get(*index + 1).is_some_and(|s| s.start <= now) {
            *index += 1;
        }
        let still = &self.stills[*index];
        let later = self.stills.get(*index + 1).map(|s| s.start);
        let resize = targets.partition_point(|r| r.tick <= now) - 1;
        let next = if let Some(held) = &cursor.resting {
            // Nothing changes for a resting pose until it wakes or a file needs a slot.
            let uncovered = self.stills.get(held.covered + 1);
            let next = held.wake.min(uncovered.map_or(usize::MAX, Still::due));
            let next =
                next.min(held.ahead.as_ref().map_or(usize::MAX, |(start, _)| *start));
            if now >= next {
                return Some(false);
            }
            (next < usize::MAX).then_some(next.max(held.arrive))
        } else if now >= still.end {
            later
        } else if cursor.tried.is_none_or(|(r, s, tick)| {
            r != resize || (s != *index && now >= tick + ticks(RETRY))
        }) {
            return Some(false);
        } else {
            let upcoming = targets.get(resize + 1).map(|r| r.tick);
            let upcoming = upcoming.filter(|&tick| tick < still.end);
            upcoming.into_iter().chain(later).min()
        };
        cursor.now = next?;
        Some(true)
    }

    /// Gives the files of the next samples a slot on the resting pose; false when
    /// the first of them finds none.
    fn extend(
        &self,
        scene: &Scene<'_>,
        cursor: &mut Cursor,
        output: &mut Vec<Move>,
        (end, retained): (usize, u128),
        budget: &mut Allowance,
    ) -> bool {
        let (now, first) = (cursor.now, cursor.first);
        let Some(held) = cursor.resting.as_mut() else {
            return false;
        };
        let mut placed = 0;
        let route = [&*held.pose];
        let Some(mut choice) =
            self.cover(scene, &route, now, held.covered, &mut placed)
        else {
            return false;
        };
        held.covered = choice.covered;
        if placed == 0 {
            return true;
        }
        budget.stats.placed += placed;
        budget.bytes = budget.bytes.saturating_sub(retained);
        let pose = Arc::new(choice.poses.pop().expect("held pose"));
        Move::append(output, first, now, end, [pose.clone(), pose.clone()]);
        held.pose = pose;
        held.since = now;
        true
    }

    /// `pose` seated on this chain's first sample, in files of size `unit`.
    fn seat(&self, scene: &Scene<'_>, pose: &Pose, unit: f32) -> Option<Pose> {
        // The tightest seats come first; roomier ones leave space to grow.
        [true, false]
            .into_iter()
            .find_map(|tight| Self::graft(scene, pose, &self.stills[0], (tight, unit)))
    }

    /// Whether a pose can enter this chain: it is small enough to prove, and its
    /// tile exists by the first sample.
    fn receives(&self, targets: &[Resize]) -> bool {
        let (cells, files) = self.size();
        cells <= MAX_SEARCH_SITES
            && files <= MAX_SEARCH_FILES
            && targets[0].tick <= self.stills[0].start
    }

    /// Schedules what the resting pose does before a newcomer it cannot take as it
    /// stands: a shrink of its files, or else its return to the base.
    fn prepare(&self, layout: &Layout, legs: &[Leg<'_>], held: &mut Hold, now: usize) {
        held.ahead = None;
        let next = self.stills.get(held.covered + 1).map(Still::due);
        let handover = legs.get(1).map(|leg| leg.chain.stills[0].start);
        let Some(at) = next.or(handover) else {
            return;
        };
        let trail: Vec<&Pose> = held.trail.iter().map(|pose| &**pose).collect();
        let state = (held.unit, held.since, held.covered);
        if secure(layout, legs, (&held.pose, &trail), state, true) {
            return;
        }
        let from = now.max(held.arrive);
        let shrink = SHRINKS.into_iter().find_map(|factor| {
            let smaller = held.pose.shrunk(factor);
            let start = at.checked_sub(held.pose.span(&smaller))?;
            let state = (held.unit, at, held.covered);
            let proven = start >= from
                && smaller.reaches(&smaller, None)
                && held.pose.reaches(&smaller, None)
                && secure(layout, legs, (&smaller, &trail), state, true);
            proven.then_some((start, Ahead::Shrink(factor)))
        });
        let scene = legs[0].scene(layout, at);
        let route = (&*held.pose, &trail[..]);
        let land = || self.landing(&scene, route, held.covered, (from, at));
        held.ahead = shrink.or_else(|| {
            let (start, shown, route) = land()?;
            Some((start, Ahead::Land(shown, route)))
        });
    }

    /// A proven return of `pose` to a sampled base, leaving at `from` or later and
    /// landing before tick `at`: when it leaves, the tick the base shows from and
    /// the route. The latest samples come first, then the earliest. A pose that
    /// cannot move straight back retraces `trail`, the poses it came by from the
    /// base, or else takes one new waypoint.
    fn landing(
        &self,
        scene: &Scene<'_>,
        (pose, trail): (&Pose, &[&Pose]),
        covered: usize,
        (from, at): (usize, usize),
    ) -> Option<(usize, usize, Vec<Arc<Pose>>)> {
        let gap = |still: &&Still| still.end <= at && still.end > from;
        let stills: Vec<_> = self.stills[..=covered].iter().filter(gap).collect();
        let latest = stills.iter().rev().take(LANDINGS);
        let earliest = stills.first().filter(|_| stills.len() > LANDINGS);
        latest.chain(earliest).find_map(|still| {
            let travel = still.end - 1 - from;
            let base = pose.rebased(scene.layout, &still.sites, still.scale);
            if pose.span(&base) > travel {
                return None;
            }
            let mut route = if pose.reaches(&base, None) {
                Vec::new()
            } else {
                Self::retraced(pose, trail, &base).or_else(|| {
                    let target = scene.target;
                    let mid = super::search::detour(pose, &base, target, travel, None);
                    Some(vec![mid?])
                })?
            };
            route.push(base);
            let mut back = 0;
            let mut last = pose;
            for stop in &route {
                back += last.span(stop);
                last = stop;
            }
            let start = (still.end - 1).checked_sub(back).filter(|&s| s >= from)?;
            Some((start, still.end, route.into_iter().map(Arc::new).collect()))
        })
    }

    /// The waypoints of `trail`, last first and holding the slots of `pose`, when
    /// each leg from `pose` through them to `base` is proven.
    fn retraced(pose: &Pose, trail: &[&Pose], base: &Pose) -> Option<Vec<Pose>> {
        let mut route: Vec<Pose> = Vec::with_capacity(trail.len());
        for stop in trail.iter().rev().map(|stop| stop.like(pose)) {
            let last = route.last().unwrap_or(pose);
            if last.span(&stop) == 0 {
                continue;
            }
            if !last.reaches(&stop, None) {
                return None;
            }
            route.push(stop);
        }
        let last = route.last()?;
        (last.span(base) == 0 || last.reaches(base, None)).then_some(route)
    }

    /// Seats the pose the chain before handed over, or logs that it found no seat.
    fn receive(
        &self,
        layout: &Layout,
        legs: &[Leg<'_>],
        cursor: &mut Cursor,
        output: &mut Vec<Move>,
        carry: &Carry,
        budget: &mut Allowance,
    ) {
        let (leg, start) = (&legs[0], cursor.now);
        let (cells, files) = self.size();
        let seated = self
            .receives(leg.targets)
            .then(|| self.seat(&leg.scene(layout, start), &carry.pose, carry.unit));
        let Some(pose) = seated.flatten() else {
            budget.stats.dropped += 1;
            eprintln!("directory refit limit tick={start} sites={cells} reason=seat");
            return;
        };
        let end = self.stills[self.stills.len() - 1].end;
        cursor.enter(output, carry, pose, (start, end));
        budget.stats.carried += 1;
        budget.bytes = budget.bytes.saturating_sub(Self::space(cells, files).0);
        let held = cursor.resting.as_mut().expect("entered pose");
        self.prepare(layout, legs, held, start);
    }

    /// Runs what the resting pose has due at the cursor's tick: the move scheduled
    /// ahead of a newcomer, or the newcomer itself. False when nothing is due.
    fn serve(
        &self,
        layout: &Layout,
        legs: &[Leg<'_>],
        cursor: &mut Cursor,
        output: &mut Vec<Move>,
        openings: &[usize],
        budget: &mut Allowance,
    ) -> bool {
        let (now, first, leg) = (cursor.now, cursor.first, &legs[0]);
        let end = self.stills[self.stills.len() - 1].end;
        let (cells, files) = self.size();
        let retained = Self::space(cells, files).0;
        let Some(held) = cursor.resting.as_mut() else {
            return false;
        };
        match held.ahead.take_if(|(start, _)| *start <= now) {
            Some((_, Ahead::Shrink(factor))) => {
                // The files shrink before the newcomers land, never under them.
                let smaller = Arc::new(held.pose.shrunk(factor));
                let shrink = [held.pose.clone(), smaller.clone()];
                let arrive = Move::append(output, first, now, end, shrink);
                held.pose = smaller;
                (held.arrive, held.since) = (arrive, arrive);
                held.wake = wake(leg.targets, openings, arrive);
                cursor.now = arrive;
                budget.stats.shrunk += 1;
                budget.bytes = budget.bytes.saturating_sub(retained);
                return true;
            }
            Some((_, Ahead::Land(shown, route))) => {
                let bytes = retained * route.len() as u128;
                budget.bytes = budget.bytes.saturating_sub(bytes);
                cursor.land(output, shown, route, &mut budget.stats);
                return true;
            }
            None => {}
        }
        let next = self.stills.get(held.covered + 1);
        if next.is_none_or(|still| still.due() > now) {
            return false;
        }
        let scene = leg.scene(layout, now);
        if !self.extend(&scene, cursor, output, (end, retained), budget) {
            cursor.drop_pose(output, &mut budget.stats, "slot");
            return true;
        }
        let held = cursor.resting.as_mut().expect("extended pose");
        self.prepare(layout, legs, held, now);
        true
    }

    /// The pose a decision at sample `index` starts from, the base under it, the
    /// last sample the pose already covers and whether it shed emptied slots.
    fn origin(
        &self,
        layout: &Layout,
        resting: Option<&Hold>,
        index: usize,
    ) -> (Arc<Pose>, Arc<Pose>, usize, bool) {
        let still = &self.stills[index];
        let Some(held) = resting else {
            let base = Arc::new(Pose::capture(layout, &still.sites, still.scale));
            return (base.clone(), base, index, false);
        };
        let until = held.covered.max(index);
        let pruned = self.pruned(&held.pose, index, until);
        let shed = pruned.is_some();
        let pose = pruned.map_or_else(|| held.pose.clone(), Arc::new);
        let base = Arc::new(pose.rebased(layout, &still.sites, pose.scale));
        (pose, base, held.covered, shed)
    }

    /// The bytes one pose keeps and one decision needs, if the chain is small enough
    /// to search within the budget.
    fn admitted(&self, budget: &mut Allowance) -> Option<(u128, u128)> {
        let (cells, files) = self.size();
        if cells > MAX_SEARCH_SITES || files > MAX_SEARCH_FILES {
            budget.stats.size += 1;
            return None;
        }
        let (retained, scratch) = Self::space(cells, files);
        if scratch > budget.bytes {
            budget.stats.storage += 1;
            return None;
        }
        Some((retained, scratch))
    }

    /// Plans the moves of this chain, the first of `legs`, from the pose `entry`
    /// carries in, if any, and returns the pose it hands on.
    fn plan(
        &self,
        layout: &Layout,
        legs: &[Leg<'_>],
        output: &mut Vec<Move>,
        budget: &mut Allowance,
        entry: Option<Carry>,
    ) -> Option<Carry> {
        let leg = &legs[0];
        let (targets, mut target) = (leg.targets, leg.target);
        let (cells, files) = self.size();
        let end = self.stills[self.stills.len() - 1].end;
        let start = self.stills[0].start.max(targets[0].tick);
        let mut cursor = Cursor::new(start, output.len());
        let limit = budget.duration;
        let (retained, scratch) = Self::space(cells, files);
        if let Some(carry) = entry {
            self.receive(layout, legs, &mut cursor, output, &carry, budget);
        }
        // Without memory to search, a resting pose still takes each newcomer.
        let mut searching = self.admitted(budget).is_some();
        if !searching && cursor.resting.is_none() {
            return None;
        }
        let cached = self.reservation(targets.len()) <= budget.bytes;
        let warm_bytes = super::search::warm_bytes(cells, files);
        let mut offsets = Vec::new();
        let mut cache = usize::MAX;
        let mut index = 0;
        let openings = self.openings();
        while let Some(moved) = self.seek(targets, &mut cursor, &mut index) {
            if moved {
                continue;
            }
            let now = cursor.now;
            let resize = targets.partition_point(|r| r.tick <= now) - 1;
            target.tile = targets[resize].tile;
            if self.serve(layout, legs, &mut cursor, output, &openings, budget) {
                continue;
            }
            if searching && scratch + retained * 6 > budget.bytes {
                budget.stats.storage += 1;
                searching = false;
            }
            if !searching || (cursor.resting.is_none() && self.stills[index].busy) {
                match &mut cursor.resting {
                    Some(held) => held.wake = usize::MAX,
                    None if searching => cursor.tried = Some((resize, index, now)),
                    None => break,
                }
                continue;
            }
            let scene = Scene {
                layout,
                targets,
                target,
                deadline: limit.and_then(|d| Instant::now().checked_add(d)),
            };
            let (current, base, covered, shed) =
                self.origin(layout, cursor.resting.as_ref(), index);
            if cursor.resting.is_none() {
                cursor.first = output.len();
            }
            let count = current.cells.iter().map(|c| c.offsets.len()).sum::<usize>();
            if cached && cache != count {
                offsets = vec![super::search::Offsets::new(); cells];
                cache = count;
            }
            // Each tile size gets one full solve, and one that ran out of time waits
            // for the next size.
            let warm = (cursor.solved != Some(resize) || shed)
                && cursor.limited != Some(resize)
                && cells > 1
                && scratch + retained * 6 + warm_bytes <= budget.bytes;
            let held = cursor.resting.as_ref();
            let held = held.map_or_else(Vec::new, |held| held.trail.clone());
            let secured = |choice: &Choice| {
                let (end, way) = choice.poses.split_last().expect("route end");
                let trail: Vec<&Pose> = held.iter().map(|p| &**p).chain(way).collect();
                let state = (end.scale, choice.rest, choice.covered);
                secure(layout, legs, (end, &trail), state, false)
            };
            let stats = &mut budget.stats;
            let timed = stats.timed;
            let future = (covered, &secured as &dyn Fn(&Choice) -> bool);
            let choice = self
                .decide(&scene, &offsets, now, &base, &current, future, warm, stats);
            cursor.solve(resize, warm, stats.timed > timed);
            let Some(choice) = choice else {
                match &mut cursor.resting {
                    Some(held) => held.wake = wake(targets, &openings, now),
                    None => cursor.tried = Some((resize, index, now)),
                }
                continue;
            };
            budget.bytes -= retained * choice.poses.len() as u128;
            let rest = (wake(targets, &openings, now), end);
            let travel = cursor.depart(output, choice, rest);
            let arrived = cursor.now;
            let held = cursor.resting.as_mut().expect("departed pose");
            self.prepare(layout, legs, held, arrived);
            budget.stats.record(travel, now <= self.stills[0].start);
        }
        cursor.leave()
    }
}

impl Packing {
    pub(crate) fn has_refits(&self) -> bool {
        !self.refits.is_empty()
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
        #[cfg(test)]
        if let Some(moves) = self.scripted(layout, pad) {
            rows[0] = moves;
            self.reserve_paths(&rows, pad);
            self.refits.rows = rows.into();
            return;
        }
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

    fn chains(&self, runs: Vec<Vec<Still>>) -> Vec<(usize, usize, Chain)> {
        let mut chains = Vec::new();
        for (repo, runs) in runs.into_iter().enumerate() {
            let exit = self
                .exits
                .get(repo)
                .copied()
                .flatten()
                .map_or(self.inputs.len(), |e| {
                    usize::try_from(e.start).expect("bounded archive")
                });
            let mut stills = Vec::new();
            for mut run in runs {
                if run.start >= exit {
                    break;
                }
                if !run.linked && !stills.is_empty() {
                    let stills = std::mem::take(&mut stills);
                    chains.push((repo, exit, Chain { stills }));
                }
                run.end = run.end.min(exit);
                stills.push(run);
            }
            if !stills.is_empty() {
                chains.push((repo, exit, Chain { stills }));
            }
        }
        chains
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
        // A chain that follows the one before at once joins its job.
        let mut grouped: Vec<Job<'_>> = Vec::new();
        let mut before = None;
        for (repo, exit, chain) in self.chains(runs) {
            let resizes = &targets[repo];
            let start = chain.stills[0].start;
            let end = chain.stills[chain.stills.len() - 1].end;
            let last = end == ticks || end >= exit;
            let first = resizes
                .partition_point(|r| r.tick <= start)
                .saturating_sub(1);
            let until = resizes.partition_point(|r| r.tick < end);
            if until <= first {
                before = None;
                continue;
            }
            let target = Target::new(
                resizes[first].tile,
                self.rotated[repo],
                geometry,
                self.inputs[start][repo].height / self.overview_growth(),
            );
            let targets = &resizes[first..until];
            let reserved = chain.reservation(targets.len());
            let graft = chain.stills[0].graft;
            let leg = Leg {
                chain,
                targets,
                target,
                last,
            };
            match grouped.last_mut() {
                Some(job) if graft && job.repo == repo && before == Some(start) => {
                    job.legs.push(leg);
                    job.reserved += reserved;
                }
                _ => grouped.push(Job {
                    legs: vec![leg],
                    repo,
                    exit,
                    moves: Vec::new(),
                    budget: Allowance {
                        duration: budget.duration,
                        bytes: 0,
                        stats: Counts::default(),
                    },
                    reserved,
                }),
            }
            before = Some(end);
        }
        let mut jobs = Vec::new();
        let mut queued = 0;
        for mut job in grouped {
            let reserved = job.reserved;
            if jobs.len() == capacity || queued + reserved + job_bytes > budget.bytes {
                flush(&mut jobs, layout, ticks, rows, budget);
                queued = 0;
            }
            let serial = reserved + job_bytes > budget.bytes;
            job.budget.bytes = if serial { budget.bytes } else { reserved };
            job.reserved = job.budget.bytes;
            if serial {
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
        flush(&mut jobs, layout, ticks, rows, budget);
    }

    fn reserve_paths(&mut self, rows: &[Vec<Move>], pad: Vec2) {
        let inputs =
            Arc::get_mut(&mut self.inputs).expect("unshared packing during planning");
        for (repo, moves) in rows.iter().enumerate() {
            let mut shown = 0;
            let ramp = ticks(crate::layout::slot_duration(0.0));
            for m in moves {
                let start = m.start.max(shown);
                shown = m.end;
                let (next_low, next_high) = m.to.outline(pad);
                // A pose that gains or sheds slots where it rests still eases its outline,
                // and a base that grew since the tick before is already at full size.
                let (mut low, mut high) = m.from.outline(pad);
                if let Some(before) = start.checked_sub(1) {
                    low = low.min(inputs[before][repo].low);
                    high = high.max(inputs[before][repo].high);
                }
                // Only a pose that changes where it rests eases apart from its move.
                let span = if m.arrive == m.start {
                    ramp
                } else {
                    m.arrive - m.start
                };
                for (dt, row) in inputs[start..m.end].iter_mut().enumerate() {
                    let t = crate::tile_planner::timing::progress(
                        (start + dt - m.start).min(span),
                        span,
                    );
                    let eased = t * t * (3.0 - 2.0 * t);
                    // Support of linearly moving corners is convex, so interpolated
                    // endpoint bounds enclose every sample.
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
impl Pose {
    /// The poses one quiet interval settles into after a resize to each tile in turn,
    /// planned without a time limit.
    pub(in crate::layout::packing) fn resized(
        layout: &Layout,
        tiles: [Tile; 2],
    ) -> [Arc<Self>; 2] {
        let sites: Box<[_]> = layout
            .dirs()
            .map(|(id, dir)| Site {
                id,
                point: dir.position,
                files: dir.files,
                slots: Slots::capture(dir),
            })
            .collect();
        let window = ticks(crate::model::WINDOW_SECONDS);
        let still = Still {
            start: 0,
            end: 2 * window + 1,
            scale: layout.dir(sites[0].id).file_scale,
            sites,
            linked: false,
            graft: false,
            busy: false,
            claims: Box::default(),
        };
        let resizes = [0, window].map(|tick| Resize {
            tick,
            tile: tiles[usize::from(tick > 0)],
        });
        let geometry = crate::theme::Theme::neon().geometry();
        let target = Target::new(tiles[0], false, geometry, geometry.file_max.y);
        let mut moves = Vec::new();
        let mut budget = Allowance {
            duration: None,
            bytes: u128::MAX,
            stats: Counts::default(),
        };
        let chain = Chain {
            stills: vec![still],
        };
        let leg = Leg {
            chain,
            targets: &resizes,
            target,
            last: true,
        };
        leg.plan(layout, &mut moves, &mut budget, None);
        let still = &leg.chain.stills[0];
        let base = Arc::new(Self::capture(layout, &still.sites, still.scale));
        let settled = |until: usize| {
            moves
                .iter()
                .rev()
                .find(|m| m.start < until)
                .map_or_else(|| base.clone(), |m| m.to.clone())
        };
        [settled(window), settled(usize::MAX)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::framing, theme::Theme};
    use std::collections::BTreeMap;

    fn box_at(size: Vec2) -> Tile {
        Tile {
            low: -size / framing::VIEWPORT,
            high: size / framing::VIEWPORT,
        }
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
        let route = search
            .quiet(score, 600, |_| true)
            .expect("shorter certified branch");
        assert!(target.score(&route.end) > score);
        let travel = |pair: &[&Pose]| pair[0].span(pair[1]);
        assert!(route.poses(&base).windows(2).map(travel).sum::<usize>() <= 600);
        assert!(search.quiet(score, 1, |_| true).is_none());
    }

    #[test]
    fn repeated_sparse_samples_do_not_exhaust_the_survey() {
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
        layout.dirs[1].shifting = 1;
        survey.observe(&layout, 0);
        let available = survey.remaining;
        for tick in 1..100 {
            survey.observe(&layout, tick);
        }
        assert_eq!(survey.remaining, available);
        survey.finish(200);
        assert!(!survey.limited);
        let run = &survey.runs[0][0];
        assert_eq!((run.start, run.busy), (0, true));
        assert!(run.sites[0].slots.0.is_some());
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
        base.apply(&new, 1.0, true, &mut layout);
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
    fn a_directory_retired_as_a_move_ends_stays_where_the_pose_held_it() {
        let mut layout = Layout::planned_paths(&["a", "old/b"], 0);
        layout.add("a", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let kept = Arc::new(Pose::settled(&layout));
        layout.add("old/b", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let mut both = Pose::settled(&layout);
        both.cells[1].point += Vec2::X;
        let held = both.cells[1].point;
        let both = Arc::new(both);
        let step = |start, end, pose: &Arc<Pose>| Move {
            first: 0,
            start,
            arrive: end,
            end,
            from: pose.clone(),
            to: pose.clone(),
        };
        let tracks = Tracks {
            rows: vec![vec![step(1, 9, &both), step(9, 20, &kept)]].into(),
            bytes: 0,
        };

        layout.dirs[1].live = false;
        tracks.apply(&mut layout, 9, true);
        assert_eq!(layout.dir(1).position, held);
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
                let chain = Chain {
                    stills: vec![Still {
                        start,
                        end: start + 600,
                        sites: Box::new([Site {
                            id: 0,
                            point: layout.dir(0).position,
                            files: 8,
                            slots: Slots::default(),
                        }]),
                        scale: layout.dir(0).file_scale,
                        linked: false,
                        graft: false,
                        busy: false,
                        claims: Box::default(),
                    }],
                };
                let reserved = chain.reservation(1);
                Job {
                    legs: vec![Leg {
                        chain,
                        targets: &targets,
                        target,
                        last: false,
                    }],
                    repo: 0,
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
            job.legs[0].plan(&layout, &mut serial, &mut expected, None);
        }
        let mut rows = [Vec::new()];
        let mut budget = allowance(1 << 20);
        flush(&mut jobs, &layout, 1200, &mut rows, &mut budget);
        assert_eq!(budget.bytes, expected.bytes);
        assert_eq!(budget.stats, expected.stats);
        assert_eq!(rows[0].len(), 2);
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

    fn site(layout: &Layout) -> Box<[Site]> {
        let dir = layout.dir(0);
        Box::new([Site {
            id: 0,
            point: dir.position,
            files: dir.files,
            slots: Slots::capture(dir),
        }])
    }

    #[test]
    fn a_commit_landing_mid_refit_joins_the_moving_layout() {
        let paths = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut layout = Layout::planned_paths(&[&paths[..], &["late"]].concat(), 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let mut grown = layout.clone();
        grown.add("late", 0.0, 0);
        let scale = layout.dir(0).file_scale;
        let still = |start, end, layout: &Layout, claims: &[Claim]| Still {
            start,
            end,
            sites: site(layout),
            scale,
            linked: start > 0,
            graft: false,
            busy: false,
            claims: claims.into(),
        };
        let born = 5;
        let claim = Claim {
            tick: born,
            site: 0,
            slot: 8,
        };
        let chain = Chain {
            stills: vec![
                still(0, born, &layout, &[]),
                still(born, 600, &grown, &[claim]),
            ],
        };
        let tile = box_at(Vec2::new(500.0, 100.0));
        let geometry = Theme::neon().geometry();
        let target = Target::new(tile, false, geometry, geometry.file_max.y);
        let mut output = Vec::new();
        let mut budget = Allowance {
            duration: None,
            bytes: 1 << 20,
            stats: Counts::default(),
        };
        let resizes = [Resize { tick: 0, tile }];
        let leg = Leg {
            chain,
            targets: &resizes,
            target,
            last: false,
        };
        leg.plan(&layout, &mut output, &mut budget, None);
        let [outward] = output.as_slice() else {
            panic!("expected one move that holds its pose")
        };
        assert!(outward.start < born && born < outward.arrive);
        assert_eq!((budget.stats.placed, outward.end), (1, 600));
        assert_eq!(outward.to.cells[0].offsets.len(), 9);
        let tracks = Tracks {
            rows: vec![output].into(),
            bytes: 0,
        };
        let mut previous = BTreeMap::new();
        for tick in 0..600 {
            layout.restore_refits();
            if tick == born {
                layout.add("late", 0.0, 0);
            }
            tracks.apply(&mut layout, tick, true);
            assert_ne!(layout.refitted.len(), 0);
            for (id, file) in layout.files() {
                let before =
                    previous.insert(id, file.position).unwrap_or(file.position);
                assert!(
                    before.distance(file.position)
                        <= crate::layout::MAX_SPEED / 60.0 + 1e-5
                );
            }
            let files: Vec<_> = layout.files().map(|(_, f)| f.slot_offset).collect();
            for (i, a) in files.iter().enumerate() {
                for b in &files[..i] {
                    assert!((*a - *b).abs().max_element() >= 2.0 * super::super::HALF);
                }
            }
        }
        layout.restore_refits();
        for (_, file) in layout.files() {
            assert_eq!(
                file.slot_offset,
                layout.dir(file.dir).grid.offset(file.slot)
            );
        }
    }

    const ROOT: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];

    /// One repository planned for the `ROOT` files and `path`, with the root files
    /// settled and `path` too when `present`.
    fn tree(path: &str, present: bool) -> Layout {
        let mut layout = Layout::planned_paths(&[&ROOT[..], &[path]].concat(), 0);
        for path in ROOT.iter().chain(present.then_some(&path)) {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["repo".into()], Theme::neon().geometry());
        layout
    }

    /// Surveys `layout` while `change` edits it at tick `at`, plans the samples for
    /// a wide tile, and plays the plan back. Returns the moves, the planning counts
    /// and the ticks a pose was shown.
    fn carried_across(
        layout: &Layout,
        at: usize,
        change: impl Fn(&mut Layout),
    ) -> (Vec<Move>, Counts, Vec<usize>) {
        const TICKS: usize = 1200;
        let mut replay = layout.clone();
        let mut survey = Survey::new(&replay, 1 << 20, 1024);
        for tick in 0..TICKS {
            if tick == at {
                change(&mut replay);
            }
            replay.step(1.0 / 60.0);
            survey.observe(&replay, tick);
        }
        survey.finish(TICKS);
        let tile = box_at(Vec2::new(500.0, 100.0));
        let geometry = Theme::neon().geometry();
        let targets = [Resize { tick: 0, tile }];
        let mut legs: Vec<Leg<'_>> = Vec::new();
        for run in std::mem::take(&mut survey.runs[0]) {
            match legs.last_mut() {
                Some(leg) if run.linked => leg.chain.stills.push(run),
                _ => legs.push(Leg {
                    chain: Chain { stills: vec![run] },
                    targets: &targets,
                    target: Target::new(tile, false, geometry, geometry.file_max.y),
                    last: false,
                }),
            }
        }
        let mut job = Job {
            legs,
            repo: 0,
            exit: TICKS,
            moves: Vec::new(),
            budget: Allowance {
                duration: None,
                bytes: 1 << 20,
                stats: Counts::default(),
            },
            reserved: 0,
        };
        job.solve(&replay, TICKS);
        let tracks = Tracks {
            rows: vec![job.moves.clone()].into(),
            bytes: 0,
        };
        let mut played = layout.clone();
        let mut previous = BTreeMap::new();
        let mut shown = Vec::new();
        for tick in 0..TICKS {
            played.restore_refits();
            if tick == at {
                change(&mut played);
            }
            played.step(1.0 / 60.0);
            tracks.apply(&mut played, tick, true);
            if !played.refitted.is_empty() {
                shown.push(tick);
            }
            for (id, file) in played.files() {
                let before =
                    previous.insert(id, file.position).unwrap_or(file.position);
                assert!(
                    before.distance(file.position)
                        <= crate::layout::MAX_SPEED / 60.0 + 1e-5,
                    "file {id} jumped at tick {tick}"
                );
            }
        }
        (job.moves, job.budget.stats, shown)
    }

    #[test]
    fn a_directory_born_mid_refit_takes_a_site_in_the_held_layout() {
        let layout = tree("new/late", false);
        let born = 600;
        let (moves, counts, shown) = carried_across(&layout, born, |layout| {
            layout.add("new/late", 0.0, 0);
        });
        assert_eq!((counts.carried, counts.dropped), (1, 0));
        let (first, last) = (shown[0], shown[shown.len() - 1]);
        assert!(first < born && born < last);
        assert_eq!(shown.len(), last - first + 1, "the pose returned to base");
        let held = moves.iter().find(|m| m.start == born).expect("handover");
        assert_eq!((held.first, held.to.cells.len()), (0, 2));
    }

    #[test]
    fn glyphs_hold_while_file_counts_hold() {
        let layout = tree("new/late", false);
        let born = 600;
        let (moves, counts, shown) = carried_across(&layout, born, |layout| {
            layout.add("new/late", 0.0, 0);
        });
        assert_eq!((counts.shrunk, counts.dropped), (0, 0));
        assert_eq!(shown.last(), Some(&1199), "the pose left before the end");
        let settled = moves[0].to.scale;
        for motion in &moves {
            assert!(
                motion.to.scale >= settled,
                "files shrank at {}",
                motion.start
            );
        }
    }

    #[test]
    fn files_with_no_free_slot_shrink_the_held_pose() {
        const BORN: usize = 300;
        let ring = ["r", "a/f", "a/wall/f", "b/f", "b/wall/f", "d/f", "d/wall/f"];
        let late = ["l0", "l1", "l2", "l3", "l4", "l5"];
        let mut layout = Layout::planned_paths(&[&ring[..], &late[..]].concat(), 0);
        for path in ring {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let geometry = Theme::neon().geometry();
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["repo".into()], geometry);
        let mut survey = Survey::new(&layout, 1 << 20, 1024);
        for tick in 0..2 * BORN {
            if tick == BORN {
                for path in late {
                    layout.add(path, 0.0, 0);
                }
            }
            layout.step(1.0 / 60.0);
            survey.observe(&layout, tick);
        }
        survey.finish(2 * BORN);
        let stills = std::mem::take(&mut survey.runs[0]);
        let base = Pose::capture(&layout, &stills[0].sites, stills[0].scale);

        // Six neighbours ring the root as closely as its one file allows.
        let radius = 7.0 * super::super::HALF * base.scale;
        let mut cells = base.cells.to_vec();
        let mut turn = 0.0_f32;
        for neighbour in &mut cells[1..] {
            neighbour.point = Vec2::from_angle(turn.to_radians()) * radius;
            turn += 60.0;
        }
        let pose = Arc::new(Pose::new(cells.into(), base.scale));
        assert!(pose.reaches(&pose, None));

        let tile = box_at(Vec2::new(500.0, 100.0));
        let targets = [Resize { tick: 0, tile }];
        let leg = Leg {
            chain: Chain { stills },
            targets: &targets,
            target: Target::new(tile, false, geometry, geometry.file_max.y),
            last: false,
        };
        let (cells, files) = leg.chain.size();
        // Too little memory to search, so the pose that entered is the one that rests.
        let mut budget = Allowance {
            duration: None,
            bytes: Chain::space(cells, files).1,
            stats: Counts::default(),
        };
        let carry = Carry {
            first: 0,
            unit: pose.scale,
            pose,
        };
        let mut output = Vec::new();
        leg.plan(&layout, &mut output, &mut budget, Some(carry));
        let [before, shrink, after] = output.as_slice() else {
            panic!("expected a rest, the shrink and a rest with the new files")
        };
        assert_eq!((before.to.scale, before.end), (base.scale, shrink.start));
        assert_eq!((shrink.arrive, shrink.end, after.start), (BORN, BORN, BORN));
        assert!(after.to.scale < base.scale);
        assert_eq!(after.to.scale, shrink.to.scale);
        assert_eq!(after.to.cells[0].offsets.len(), 1 + late.len());
        let stats = budget.stats;
        assert_eq!((stats.placed, stats.shrunk, stats.dropped), (6, 1, 0));
    }

    #[test]
    fn a_directory_retired_mid_refit_leaves_the_held_layout() {
        let layout = tree("old/gone", true);
        let emptied = 600;
        let (moves, counts, shown) = carried_across(&layout, emptied, |layout| {
            layout.remove("old/gone", 0.0, 0);
        });
        assert_eq!((counts.carried, counts.dropped), (1, 0));
        let (first, last) = (shown[0], shown[shown.len() - 1]);
        assert!(first < emptied && emptied < last);
        assert_eq!(shown.len(), last - first + 1, "the pose returned to base");
        let held = moves.iter().find(|m| m.start > emptied).expect("handover");
        assert_eq!((held.first, held.to.cells.len()), (0, 1));
    }

    #[test]
    fn the_survey_links_samples_across_a_new_file() {
        let mut layout = Layout::planned_paths(&["a", "b", "late"], 0);
        layout.add("a", 0.0, 0);
        layout.add("b", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        let geometry = Theme::neon().geometry();
        layout.repositories = layout
            .region_sample(&[true])
            .regions(&["repo".into()], geometry);
        let mut survey = Survey::new(&layout, 1 << 20, 1024);
        for tick in 0..40 {
            if tick == 20 {
                layout.add("late", 0.0, 0);
            }
            survey.observe(&layout, tick);
        }
        survey.finish(40);
        let [first, second] = survey.runs[0].as_slice() else {
            panic!("expected a sample on each side of the new file")
        };
        assert_eq!((first.start, first.end, first.linked), (0, 20, false));
        assert_eq!((second.start, second.end, second.linked), (20, 40, true));
        assert_eq!(
            &*second.claims,
            &[Claim {
                tick: 20,
                site: 0,
                slot: 2
            }]
        );
    }

    #[test]
    fn a_wider_tile_refills_the_grid_and_holds_the_pose() {
        let paths = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut layout = Layout::planned_paths(&paths, 0);
        for path in paths {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let chain = Chain {
            stills: vec![Still {
                start: 0,
                end: 600,
                sites: Box::new([Site {
                    id: 0,
                    point: layout.dir(0).position,
                    files: 8,
                    slots: Slots::default(),
                }]),
                scale: layout.dir(0).file_scale,
                linked: false,
                graft: false,
                busy: false,
                claims: Box::default(),
            }],
        };
        let base = Pose::settled(&layout);
        let tile = box_at(Vec2::new(500.0, 100.0));
        let resizes = [Resize { tick: 60, tile }];
        let geometry = Theme::neon().geometry();
        let target = Target::new(tile, false, geometry, geometry.file_max.y);
        let leg = Leg {
            chain,
            targets: &resizes,
            target,
            last: false,
        };
        let still = &leg.chain.stills[0];
        let mut output = Vec::new();
        let mut budget = Allowance {
            duration: None,
            bytes: 1 << 20,
            stats: Counts::default(),
        };
        leg.plan(&layout, &mut output, &mut budget, None);
        assert_eq!(budget.stats.resize, 1);
        let [outward] = output.as_slice() else {
            panic!("expected one move that holds its pose")
        };
        assert_eq!((outward.start, outward.end), (60, still.end));
        assert!(target.score(&outward.to) > target.score(&base));
        let tracks = Tracks {
            rows: vec![output].into(),
            bytes: 0,
        };
        let mut previous: Vec<_> = layout.files().map(|(_, f)| f.position).collect();
        for tick in 0..still.end {
            layout.restore_refits();
            tracks.apply(&mut layout, tick, true);
            assert_eq!(layout.refitted.is_empty(), tick < 60);
            for (before, (_, file)) in previous.iter_mut().zip(layout.files()) {
                assert!(
                    before.distance(file.position)
                        <= crate::layout::MAX_SPEED / 60.0 + 1e-5
                );
                *before = file.position;
            }
        }
        layout.restore_refits();
        for (_, file) in layout.files() {
            assert_eq!(
                file.slot_offset,
                layout.dir(file.dir).grid.offset(file.slot)
            );
        }
        budget.duration = Some(Duration::ZERO);
        let mut fallback = Vec::new();
        leg.plan(&layout, &mut fallback, &mut budget, None);
        assert!(fallback.is_empty());
        assert_eq!(budget.stats.timed, 1);
        budget.bytes = 0;
        leg.plan(&layout, &mut fallback, &mut budget, None);
        assert!(fallback.is_empty());
        assert_eq!(budget.stats.storage, 1);
    }
}
