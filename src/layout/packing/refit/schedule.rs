use super::{
    Arc, Duration, Ghost, Instant, Layout, Packing, Pose, Site, Slots, Target, Tile,
    Vec2, outline,
    search::{Route, Search},
};
use crate::layout::planner::{MAX_SEARCH_FILES, MAX_SEARCH_SITES};
use crate::model::Time;

/// Seconds between retained samples of a drifting base.
const CADENCE: f32 = 0.5;
/// Seconds a landing may lie beyond the earliest one that fits.
const HORIZON: f32 = 5.0;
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
    busy: bool,
    link: Link,
}

/// How the run being observed follows the last kept one.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Link {
    /// A different tree, or one seen after a busy spell.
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
    claims: Box<[Claim]>,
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
            if scale.to_bits() == obs.scale.to_bits() && obs.latest == obs.current {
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
struct Move {
    first: usize,
    start: usize,
    arrive: usize,
    end: usize,
    from: Arc<Pose>,
    to: Arc<Pose>,
    ghosts: Arc<[Ghost]>,
}

impl Move {
    fn append(
        output: &mut Vec<Self>,
        first: usize,
        start: usize,
        end: usize,
        [from, to]: [Arc<Pose>; 2],
        ghosts: Arc<[Ghost]>,
    ) -> usize {
        if output.len() > first {
            let prior = output.last_mut().expect("previous leg");
            debug_assert!(prior.arrive <= start);
            prior.end = start;
        }
        let arrive = start + from.span(&to, &ghosts);
        output.push(Self {
            first,
            start,
            arrive,
            end,
            from,
            to,
            ghosts,
        });
        arrive
    }

    /// Lands on `base` one tick before `end`, each ghost riding to its `home` slot.
    fn return_to_base(
        output: &mut Vec<Self>,
        first: usize,
        end: usize,
        [mut current, base]: [Arc<Pose>; 2],
        via: Option<Arc<Pose>>,
        [ghosts, home]: [Arc<[Ghost]>; 2],
    ) {
        let arrive = end - 1;
        if let Some(mid) = via {
            let depart = arrive - mid.span(&base, &home) - current.span(&mid, &ghosts);
            Self::append(output, first, depart, end, [current, mid.clone()], ghosts);
            current = mid;
        }
        let back = current.span(&base, &home);
        if back > 0 {
            Self::append(output, first, arrive - back, end, [current, base], home);
        }
        // A pose already on its base has no leg to end it.
        if let Some(rest) = output[first..].last_mut() {
            rest.end = end;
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
            let ghosts = &motion.ghosts;
            let start = pose.cells[0].id;
            let end = layout
                .plan
                .parts
                .get(repo + 1)
                .map_or(layout.dir_count(), |p| p.0);
            let live = layout.dirs[start..end].iter().filter(|d| d.live).count();
            // Playback animates through commit pauses, so its tile may not have
            // reached the pose a refit departs from.
            let departs = moves[motion.first].start == tick;
            // A directory may retire early, and a deleted file may leave late.
            let mut shown = 0;
            if pose.cells.iter().enumerate().all(|(site, cell)| {
                let dir = layout.dir(cell.id);
                shown += usize::from(dir.live);
                if departs
                    && dir.live
                    && (dir.position.distance(cell.point) > SEAM
                        || (dir.file_scale - pose.scale).abs() > SEAM)
                {
                    return false;
                }
                let files = cell.offsets.len();
                let covered = |(slot, file): (usize, &Option<u64>)| {
                    file.is_none()
                        || cell.slots.position(files, slot).is_ok()
                        || ghosts.iter().any(|g| (g.site, g.slot) == (site, slot))
                };
                !dir.live
                    || (dir.shifting == 0 && dir.slots.iter().enumerate().all(covered))
            }) && shown == live
            {
                let progress = motion.progress(tick);
                motion.from.apply(
                    &motion.to,
                    progress,
                    (&motion.ghosts, files),
                    layout,
                );
            } else {
                layout.skipped_refits.resize(self.rows.len(), None);
                layout.skipped_refits[repo] = Some(motion.first);
            }
        }
    }

    /// Marks the repositories whose refit is in flight at `tick`.
    fn hold(&self, layout: &mut Layout, tick: usize) {
        layout.held_refits.clear();
        layout
            .held_refits
            .extend(self.rows.iter().enumerate().map(|(repo, moves)| {
                let index = moves.partition_point(|m| m.end <= tick);
                moves.get(index).is_some_and(|m| {
                    tick >= m.start
                        && layout.skipped_refits.get(repo) != Some(&Some(m.first))
                })
            }));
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
    renewed: usize,
    placed: usize,
    returned: usize,
    carried: usize,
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
        self.renewed += other.renewed;
        self.placed += other.placed;
        self.returned += other.returned;
        self.carried += other.carried;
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
            "directory refits attempts={} accepted={} opening={} resizes={} short={} time_limits={} memory_limits={} size_limits={} longest_ticks={} warm={} improved={} staged={} renewed={} placed={} returned={} carried={}",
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
            self.renewed,
            self.placed,
            self.returned,
            self.carried,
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

/// Chains of one repository that follow each other at once, so a pose may pass from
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
    fn plan(
        &self,
        layout: &Layout,
        output: &mut Vec<Move>,
        budget: &mut Allowance,
        relay: (Option<Carry>, Option<&Leg<'_>>),
    ) -> Option<Carry> {
        self.chain.plan(layout, self, output, budget, relay)
    }
}

impl Job<'_> {
    fn solve(&mut self, layout: &Layout, ticks: usize) {
        let mut carry = None;
        for (index, leg) in self.legs.iter().enumerate() {
            let relay = (carry.take(), self.legs.get(index + 1));
            carry = leg.plan(layout, &mut self.moves, &mut self.budget, relay);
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

/// Each ghost's way back from its directory centre to the slot it left.
fn homes(layout: &Layout, pose: &Pose, ghosts: &[Ghost]) -> Vec<Ghost> {
    let grid = |ghost: &Ghost| &layout.dir(pose.cells[ghost.site].id).grid;
    ghosts
        .iter()
        .map(|ghost| Ghost {
            from: ghost.to,
            to: grid(ghost).offset(ghost.slot),
            ..*ghost
        })
        .collect()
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

    fn due(&self) -> usize {
        self.resting
            .as_ref()
            .map_or(0, |h| h.exit.tick.saturating_sub(h.exit.back))
    }

    /// Rests in the pose `carry` hands over from the chain before, from `start`.
    fn enter(
        &mut self,
        output: &mut Vec<Move>,
        carry: Carry,
        (start, end): (usize, usize),
    ) {
        let Relay { mut choice, ghosts } = *carry.relay;
        let pose = Arc::new(choice.poses.pop().expect("carried pose"));
        let ghosts: Arc<[Ghost]> = ghosts.into();
        let rest = [pose.clone(), pose.clone()];
        Move::append(output, carry.first, start, end, rest, ghosts.clone());
        self.first = carry.first;
        self.now = start;
        self.resting = Some(Hold {
            pose,
            arrive: start,
            wake: start,
            exit: choice.exit,
            ghosts,
        });
    }

    /// Ends the chain: a pose still due to land does so, and one certified for the
    /// next chain passes to it.
    fn leave(
        mut self,
        layout: &Layout,
        output: &mut Vec<Move>,
        stats: &mut Counts,
    ) -> Option<Carry> {
        if self.resting.as_ref()?.exit.base.is_some() {
            self.land(layout, output, stats);
            return None;
        }
        let relay = self.resting?.exit.relay?;
        Some(Carry {
            first: self.first,
            relay,
        })
    }

    /// Returns the resting pose to its base and resumes after the landing.
    fn land(&mut self, layout: &Layout, output: &mut Vec<Move>, stats: &mut Counts) {
        let held = self.resting.take().expect("resting pose");
        self.now = held.exit.tick + 1;
        Chain::land(layout, output, self.first, held, stats);
        self.tried = None;
    }

    /// Appends the legs of `choice` from the current tick and rests at their end,
    /// returning the travel ticks.
    fn depart(
        &mut self,
        output: &mut Vec<Move>,
        choice: Choice,
        ghosts: Vec<Ghost>,
        (wake, end): (usize, usize),
    ) -> usize {
        let mut poses = choice.poses.into_iter().map(Arc::new);
        let mut from = poses.next().expect("route start");
        let mut arrive = self.now;
        let mut ghosts: Arc<[Ghost]> = ghosts.into();
        for to in poses {
            let leg = [from, to.clone()];
            arrive = Move::append(output, self.first, arrive, end, leg, ghosts.clone());
            // A ghost rests at its directory centre after the first leg.
            ghosts = ghosts
                .iter()
                .map(|ghost| Ghost {
                    from: ghost.to,
                    ..*ghost
                })
                .collect();
            from = to;
        }
        let travel = arrive - self.now;
        self.resting = Some(Hold {
            pose: from,
            arrive,
            wake,
            exit: choice.exit,
            ghosts,
        });
        self.tried = None;
        self.now = arrive;
        travel
    }
}

/// Where a pose away from its base is certified to return.
struct Exit {
    still: usize,
    tick: usize,
    back: usize,
    via: Option<Arc<Pose>>,
    // A pose that outlives its chain never lands.
    base: Option<Arc<Pose>>,
    // Where the next chain takes the pose over.
    relay: Option<Box<Relay>>,
}

impl Exit {
    /// The exit of a pose that rests past the end of its chain from sample `still`.
    fn outliving(still: usize) -> Self {
        Self {
            still,
            tick: usize::MAX,
            back: 0,
            via: None,
            base: None,
            relay: None,
        }
    }
}

/// A pose over the next chain's directories, with its ghosts and its certified exit
/// there.
struct Relay {
    choice: Choice,
    ghosts: Vec<Ghost>,
}

/// A resting pose handed to the next chain, in the group that starts at `first`.
struct Carry {
    first: usize,
    relay: Box<Relay>,
}

/// A route over every slot filled before its landing, and that landing.
struct Choice {
    poses: Vec<Pose>,
    exit: Exit,
}

struct Hold {
    pose: Arc<Pose>,
    arrive: usize,
    // When to look for a better pose again.
    wake: usize,
    exit: Exit,
    // Resting at their directories.
    ghosts: Arc<[Ghost]>,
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
    last: bool,
    next: Option<&'a Leg<'a>>,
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
    fn pruned(
        &self,
        pose: &Pose,
        index: usize,
        until: usize,
        ghosts: &mut Vec<Ghost>,
    ) -> Option<Pose> {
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
        pose.pruned(keep, ghosts)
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

    /// The latest certified landing for a route that leaves at `start`, after tick
    /// `after`, with every slot filled on the way placed.
    fn exit(
        &self,
        scene: &Scene<'_>,
        (route, ghosts): (&[&Pose], &[Ghost]),
        start: usize,
        covered: usize,
        after: usize,
        placed: &mut usize,
    ) -> Option<Choice> {
        // Each ghost reaches its directory on the first leg and rests there.
        let carried = route.windows(2).enumerate().all(|(leg, pair)| {
            ghosts.iter().all(|ghost| {
                let from = if leg == 0 { ghost.from } else { ghost.to };
                pair[0].carries(pair[1], ghost.site, [from, ghost.to])
            })
        });
        if !carried {
            return None;
        }
        let home = homes(scene.layout, route[0], ghosts);
        let mut times = vec![start];
        for (leg, pair) in route.windows(2).enumerate() {
            let riding = if leg == 0 { ghosts } else { &[] };
            times.push(times[leg] + pair[0].span(pair[1], riding));
        }
        let rest = times[times.len() - 1];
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
        let mut landings = Vec::new();
        let mut earliest = None;
        // Whether every later sample's files found a slot.
        let mut whole = false;
        for (index, still) in self.stills.iter().enumerate().skip(covered) {
            if super::search::expired(scene.deadline) {
                return None;
            }
            if index > covered
                && !Self::join(scene, still, &mut poses, &times, &mut claims)
            {
                break;
            }
            whole = index + 1 == self.stills.len();
            if scene.last && index + 1 == self.stills.len() && rest < still.end {
                *placed += claims.len();
                let exit = Exit::outliving(index);
                return Some(Choice { poses, exit });
            }
            let end = &poses[poses.len() - 1];
            let tick = still.end - 1;
            if tick <= after {
                continue;
            }
            let base = end.rebased(scene.layout, &still.sites, still.scale);
            if rest + end.span(&base, &home) <= tick {
                landings.push((index, claims.len()));
                earliest.get_or_insert(still.start);
            }
            if earliest.is_some_and(|tick| still.end > tick + ticks(HORIZON)) {
                break;
            }
        }
        for &(index, count) in landings.iter().rev().take(3) {
            let still = &self.stills[index];
            let poses = filled(route, &claims[..count]);
            let end = &poses[poses.len() - 1];
            let base = end.rebased(scene.layout, &still.sites, still.scale);
            if scene.target.glyph(end) < scene.target.glyph(&base) {
                continue;
            }
            let tick = still.end - 1;
            let Some((via, back)) =
                Self::landing(scene, [end, &base], &home, tick - rest)
            else {
                continue;
            };
            if super::search::expired(scene.deadline) {
                return None;
            }
            *placed += count;
            let exit = Exit {
                still: index,
                tick,
                back,
                via,
                base: Some(Arc::new(base)),
                relay: None,
            };
            return Some(Choice { poses, exit });
        }
        // No landing fits, so the pose may only pass to the next chain.
        let last = self.stills.len() - 1;
        let next = scene
            .next
            .filter(|_| whole && rest < self.stills[last].end)?;
        let relay = Self::relay(scene, next, &poses[poses.len() - 1], ghosts)?;
        *placed += claims.len();
        let exit = Exit {
            relay: Some(Box::new(relay)),
            ..Exit::outliving(last)
        };
        Some(Choice { poses, exit })
    }

    /// `end` over the directories of the chain in `next`, with a certified exit there.
    fn relay(
        scene: &Scene<'_>,
        next: &Leg<'_>,
        end: &Pose,
        ghosts: &[Ghost],
    ) -> Option<Relay> {
        let first = &next.chain.stills[0];
        let (cells, files) = next.chain.size();
        if cells > MAX_SEARCH_SITES
            || files > MAX_SEARCH_FILES
            || next.targets[0].tick > first.start
        {
            return None;
        }
        let arrival = next.targets.partition_point(|r| r.tick <= first.start) - 1;
        let scene = Scene {
            layout: scene.layout,
            targets: next.targets,
            target: Target {
                tile: next.targets[arrival].tile,
                ..next.target
            },
            deadline: scene.deadline,
            last: next.last,
            next: None,
        };
        // The tightest seats come first; roomier ones keep the way back to base simple.
        [true, false].into_iter().find_map(|tight| {
            let (pose, ghosts) = Self::graft(&scene, end, first, ghosts, tight)?;
            let route = (&[&pose][..], &*ghosts);
            let choice = next.chain.exit(&scene, route, first.start, 0, 0, &mut 0)?;
            Some(Relay { choice, ghosts })
        })
    }

    /// `pose` over the directories of `first`: each survivor where it stands, each
    /// new directory at a certified site in its parent's branch order, and each file
    /// that arrived with them in a free slot. Ghosts rest at their directories. A
    /// `tight` seat is where the tree fits its tile best; otherwise it is the nearest
    /// to the base direction that leaves the base's room.
    fn graft(
        scene: &Scene<'_>,
        pose: &Pose,
        first: &Still,
        ghosts: &[Ghost],
        tight: bool,
    ) -> Option<(Pose, Vec<Ghost>)> {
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
        let room = if tight || first.scale <= 0.0 {
            1.0
        } else {
            2.0 * (pose.scale / first.scale).max(1.0)
        };
        // A parent takes its seat before its children.
        while let Some(new) = (0..seated.len())
            .find(|&i| !seated[i] && grafted.cells[i].parent.is_some_and(|p| seated[p]))
        {
            if super::search::expired(scene.deadline) {
                return None;
            }
            let parent = grafted.cells[new].parent?;
            let ray = (base.cells[new].point - base.cells[parent].point) * room;
            let origin = grafted.cells[parent].point;
            seated[new] = true;
            let mut best: Option<(f32, Vec2)> = None;
            for reach in fan(ray) {
                grafted.cells[new].point = origin + reach;
                if !(grafted.seats(new, &seated)
                    && grafted.ordered(&base, parent, &seated))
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
        let ghosts = ghosts
            .iter()
            .filter_map(|ghost| {
                Some(Ghost {
                    site: seats[ghost.site]?,
                    from: ghost.to,
                    ..*ghost
                })
            })
            .collect();
        grafted
            .reaches(&grafted, scene.deadline)
            .then_some((grafted, ghosts))
    }

    /// A certified return from `end` to `base` within `travel` ticks, each ghost riding
    /// `home`: its waypoint, if it needs one, and its ticks.
    fn landing(
        scene: &Scene<'_>,
        [end, base]: [&Pose; 2],
        home: &[Ghost],
        travel: usize,
    ) -> Option<(Option<Arc<Pose>>, usize)> {
        let (via, back) = if end.reaches(base, scene.deadline) {
            (None, end.span(base, home))
        } else {
            let mid =
                super::search::detour(end, base, scene.target, travel, scene.deadline)?;
            let back = end.duration(&mid) + mid.span(base, home);
            (Some(Arc::new(mid)), back)
        };
        let last = via.as_deref().unwrap_or(end);
        let returns = home.iter().all(|ghost| {
            via.as_ref()
                .is_none_or(|mid| end.carries(mid, ghost.site, [ghost.from; 2]))
                && last.carries(base, ghost.site, [ghost.from, ghost.to])
        });
        (returns && back <= travel).then_some((via, back))
    }

    /// The earliest certified return of a resting `held` pose, from `now`, to a base
    /// whose glyphs are larger than `reached`.
    fn rebase(
        &self,
        scene: &Scene<'_>,
        held: &Hold,
        index: usize,
        now: usize,
        reached: f32,
    ) -> Option<Exit> {
        let pose = &*held.pose;
        let home = homes(scene.layout, pose, &held.ghosts);
        let mut tries = 0;
        for (index, still) in self.stills.iter().enumerate().skip(index) {
            let last = still.end - 1;
            if last < now {
                continue;
            }
            let base = pose.rebased(scene.layout, &still.sites, still.scale);
            if tries == 3
                || super::search::expired(scene.deadline)
                || scene.target.glyph(&base) <= reached
            {
                break;
            }
            if now + pose.span(&base, &home) > last {
                continue;
            }
            tries += 1;
            if let Some((via, back)) =
                Self::landing(scene, [pose, &base], &home, last - now)
            {
                return Some(Exit {
                    still: index,
                    tick: (now + back).max(still.start),
                    back,
                    via,
                    base: Some(Arc::new(base)),
                    relay: None,
                });
            }
        }
        None
    }

    /// The best certified route from `current` at tick `at`, with its landing.
    #[expect(clippy::too_many_arguments, reason = "one decision's whole context")]
    fn decide(
        &self,
        scene: &Scene<'_>,
        offsets: &[super::search::Offsets],
        at: usize,
        base: &Pose,
        (current, ghosts): (&Pose, &[Ghost]),
        covered: usize,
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
            let found = self.exit(scene, (route, ghosts), at, covered, 0, &mut count);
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
            let travel = from.duration(&route.end);
            // An accepted pose replaces the choice, whether or not the clock then ends.
            let balance = |pose: &Pose| {
                from.duration(pose) <= travel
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
            // Nothing changes for a resting pose until it wakes or returns.
            let next = held.wake.min(cursor.due());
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

    /// Extends a resting pose's stay past its due return; true when it stays.
    fn renew(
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
        let route = (&[&*held.pose][..], &*held.ghosts);
        let (covered, after) = (held.exit.still, held.exit.tick);
        // With no later landing left, the pose may still pass to the next chain.
        let Some(mut choice) = self
            .exit(scene, route, now, covered, after, &mut budget.stats.placed)
            .or_else(|| {
                let placed = &mut budget.stats.placed;
                self.exit(scene, route, now, covered, usize::MAX, placed)
            })
        else {
            return false;
        };
        budget.stats.renewed += 1;
        let pose = choice.poses.pop().expect("held pose");
        let grew =
            |(a, b): (&super::Cell, &super::Cell)| a.offsets.len() != b.offsets.len();
        if pose.cells.iter().zip(&held.pose.cells).any(grew) {
            let pose = Arc::new(pose);
            budget.bytes -= retained;
            let rest = [pose.clone(), pose.clone()];
            Move::append(output, first, now, end, rest, held.ghosts.clone());
            held.pose = pose;
        }
        held.exit = choice.exit;
        true
    }

    /// The pose a decision at sample `index` starts from, the base under it and the
    /// last sample the pose already covers; slots emptied since join `ghosts`.
    fn origin(
        &self,
        layout: &Layout,
        resting: Option<&Hold>,
        index: usize,
        ghosts: &mut Vec<Ghost>,
    ) -> (Arc<Pose>, Arc<Pose>, usize) {
        let still = &self.stills[index];
        let Some(held) = resting else {
            let base = Arc::new(Pose::capture(layout, &still.sites, still.scale));
            return (base.clone(), base, index);
        };
        let until = held.exit.still.max(index);
        let pruned = self.pruned(&held.pose, index, until, ghosts);
        let pose = pruned.map_or_else(|| held.pose.clone(), Arc::new);
        let base = Arc::new(pose.rebased(layout, &still.sites, pose.scale));
        (pose, base, held.exit.still)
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

    /// Plans this chain's moves from the pose `entry` carries in, if any, and returns
    /// the pose it hands to `next`.
    fn plan(
        &self,
        layout: &Layout,
        leg: &Leg<'_>,
        output: &mut Vec<Move>,
        budget: &mut Allowance,
        (entry, next): (Option<Carry>, Option<&Leg<'_>>),
    ) -> Option<Carry> {
        let Leg {
            targets,
            mut target,
            last,
            ..
        } = *leg;
        let (cells, files) = self.size();
        let end = self.stills[self.stills.len() - 1].end;
        let start = self.stills[0].start.max(targets[0].tick);
        let mut cursor = Cursor::new(start, output.len());
        if let Some(carry) = entry {
            cursor.enter(output, carry, (self.stills[0].start, end));
            budget.stats.carried += 1;
            budget.bytes = budget.bytes.saturating_sub(Self::space(cells, files).0);
        }
        let Some((retained, scratch)) = self.admitted(budget) else {
            return cursor.leave(layout, output, &mut budget.stats);
        };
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
            let due = cursor.due();
            if scratch + retained * 6 > budget.bytes {
                budget.stats.storage += 1;
                break;
            }
            let scene = Scene {
                layout,
                targets,
                target,
                deadline: budget.duration.and_then(|d| Instant::now().checked_add(d)),
                last,
                next,
            };
            if now >= due
                && self.renew(&scene, &mut cursor, output, (end, retained), budget)
            {
                continue;
            }
            let settled = cursor.resting.as_ref().map(|held| held.ghosts.to_vec());
            let mut ghosts = settled.clone().unwrap_or_default();
            let (current, base, covered) =
                self.origin(layout, cursor.resting.as_ref(), index, &mut ghosts);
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
            let warm = (now >= due
                || cursor.solved != Some(resize)
                || settled.map(|g| g.len()) != Some(ghosts.len()))
                && cursor.limited != Some(resize)
                && cells > 1
                && scratch + retained * 6 + warm_bytes <= budget.bytes;
            let route = (&*current, &*ghosts);
            let stats = &mut budget.stats;
            let timed = stats.timed;
            let choice =
                self.decide(&scene, &offsets, now, &base, route, covered, warm, stats);
            cursor.solve(resize, warm, stats.timed > timed);
            // A resize can leave a pose with smaller glyphs than the base it left.
            let reached = choice
                .as_ref()
                .map_or(&*current, |c| &c.poses[c.poses.len() - 1]);
            let reached = target.glyph(reached);
            if let Some(held) = &mut cursor.resting
                && let Some(exit) = self.rebase(&scene, held, index, now, reached)
            {
                held.exit = exit;
                cursor.land(layout, output, stats);
                continue;
            }
            let Some(choice) = choice else {
                match &mut cursor.resting {
                    Some(_) if now >= due => cursor.land(layout, output, stats),
                    Some(held) => held.wake = wake(targets, &openings, now),
                    None => cursor.tried = Some((resize, index, now)),
                }
                continue;
            };
            // Each leg keeps its own copy of the ghosts.
            let carried = size_of::<Ghost>() * ghosts.len() * choice.poses.len();
            budget.bytes -= retained * choice.poses.len() as u128;
            budget.bytes = budget.bytes.saturating_sub(carried as u128);
            let rest = (wake(targets, &openings, now), end);
            let travel = cursor.depart(output, choice, ghosts, rest);
            budget.stats.record(travel, now <= self.stills[0].start);
        }
        cursor.leave(layout, output, &mut budget.stats)
    }

    fn land(
        layout: &Layout,
        output: &mut Vec<Move>,
        first: usize,
        held: Hold,
        stats: &mut Counts,
    ) {
        let base = held.exit.base.expect("landing base");
        stats.returned += 1;
        let home = homes(layout, &base, &held.ghosts).into();
        Move::return_to_base(
            output,
            first,
            held.exit.tick + 1,
            [held.pose, base],
            held.exit.via,
            [held.ghosts, home],
        );
    }
}

impl Packing {
    pub(crate) fn has_refits(&self) -> bool {
        !self.refits.is_empty()
    }

    /// Keeps the directories of each refit in flight at `tick` from repacking slots.
    pub(crate) fn hold_refits(&self, layout: &mut Layout, tick: u64) {
        if self.has_refits() {
            let tick = usize::try_from(tick).expect("bounded source tick");
            self.refits.hold(layout, tick.min(self.inputs.len() - 1));
        }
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
            for (index, m) in moves.iter().enumerate() {
                let start = m.start.max(shown);
                shown = m.end;
                // Slots emptied while away widen a returning pose beyond its base.
                let lands = m.arrive + 1 == m.end
                    && moves
                        .get(index + 1)
                        .is_none_or(|next| next.first != m.first);
                let (next_low, next_high) = match inputs.get(m.end) {
                    Some(base) if lands => (base[repo].low, base[repo].high),
                    _ => m.to.outline(pad),
                };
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
        leg.plan(layout, &mut moves, &mut budget, (None, None));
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
            [pose(Vec2::Y), pose(Vec2::ZERO)],
            Some(pose(Vec2::X)),
            [Arc::default(), Arc::default()],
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
        let route = search
            .quiet(score, 600, |_| true)
            .expect("shorter certified branch");
        assert!(target.score(&route.end) > score);
        let travel = |pair: &[&Pose]| pair[0].duration(pair[1]);
        assert!(route.poses(&base).windows(2).map(travel).sum::<usize>() <= 600);
        assert!(search.quiet(score, 1, |_| true).is_none());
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
        base.apply(&new, 1.0, (&[], true), &mut layout);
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
                ghosts: Arc::default(),
            }]]
            .into(),
            bytes: 0,
        };

        // The empty branch is visible for longer than the survey predicted.
        layout.dirs[1].live = true;
        tracks.apply(&mut layout, 1, true);
        assert_eq!(layout.refitted, [] as [(usize, Vec2, f32); 0]);
        layout.dirs[1].live = false;
        tracks.apply(&mut layout, 16, true);
        assert_eq!(layout.refitted, [] as [(usize, Vec2, f32); 0]);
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
            job.legs[0].plan(&layout, &mut serial, &mut expected, (None, None));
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
        leg.plan(&layout, &mut output, &mut budget, (None, None));
        let [outward, back] = output.as_slice() else {
            panic!("expected outward and return moves")
        };
        assert!(outward.start < born && born < outward.arrive);
        assert_eq!((budget.stats.placed, back.arrive), (1, 599));
        assert_eq!(outward.to.cells[0].offsets.len(), 9);
        let tracks = Tracks {
            rows: vec![output].into(),
            bytes: 0,
        };
        let mut previous = BTreeMap::new();
        for tick in 0..=600 {
            layout.restore_refits();
            if tick == born {
                layout.add("late", 0.0, 0);
            }
            tracks.apply(&mut layout, tick, true);
            assert_eq!(layout.refitted.is_empty(), tick == 600);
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
    /// a wide tile, and plays the plan back. Returns the moves, how many poses passed
    /// between chains, and the ticks a pose was shown.
    fn carried_across(
        layout: &Layout,
        at: usize,
        change: impl Fn(&mut Layout),
    ) -> (Vec<Move>, usize, Vec<usize>) {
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
        (job.moves, job.budget.stats.carried, shown)
    }

    #[test]
    fn a_directory_born_mid_refit_takes_a_site_in_the_held_layout() {
        let layout = tree("new/late", false);
        let born = 600;
        let (moves, carried, shown) = carried_across(&layout, born, |layout| {
            layout.add("new/late", 0.0, 0);
        });
        assert_eq!(carried, 1);
        let (first, last) = (shown[0], shown[shown.len() - 1]);
        assert!(first < born && born < last);
        assert_eq!(shown.len(), last - first + 1, "the pose returned to base");
        let held = moves.iter().find(|m| m.start == born).expect("handover");
        assert_eq!((held.first, held.to.cells.len()), (0, 2));
    }

    #[test]
    fn a_directory_retired_mid_refit_leaves_the_held_layout() {
        let layout = tree("old/gone", true);
        let emptied = 600;
        let (moves, carried, shown) = carried_across(&layout, emptied, |layout| {
            layout.remove("old/gone", 0.0, 0);
        });
        assert_eq!(carried, 1);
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
    fn a_wider_tile_refills_the_grid_and_returns_before_the_next_birth() {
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
        leg.plan(&layout, &mut output, &mut budget, (None, None));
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
            tracks.apply(&mut layout, tick, true);
            for (before, (_, file)) in previous.iter_mut().zip(layout.files()) {
                assert!(
                    before.distance(file.position)
                        <= crate::layout::MAX_SPEED / 60.0 + 1e-5
                );
                *before = file.position;
            }
        }
        assert_eq!(layout.refitted, [] as [(usize, Vec2, f32); 0]);
        for (_, file) in layout.files() {
            assert_eq!(
                file.slot_offset,
                layout.dir(file.dir).grid.offset(file.slot)
            );
        }
        budget.duration = Some(Duration::ZERO);
        let mut fallback = Vec::new();
        leg.plan(&layout, &mut fallback, &mut budget, (None, None));
        assert!(fallback.is_empty());
        assert_eq!(budget.stats.timed, 1);
        budget.bytes = 0;
        leg.plan(&layout, &mut fallback, &mut budget, (None, None));
        assert!(fallback.is_empty());
        assert_eq!(budget.stats.storage, 1);
    }
}
