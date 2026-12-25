//! Solves one repository's tree afresh as its history changes, and moves between solves.
use super::{
    Cell, Pose, Room, Slots, Target, Vec2,
    history::{Life, Roster},
    route::Route,
    schedule::{Resize, SAMPLE},
    track::{Leg, Mark, Track},
};
use crate::layout::{
    Layout,
    planner::{
        Arrangement, Branches, Effort, MAX_SEARCH_FILES, Trail, beside, crowding,
        expired, seated,
    },
};
use num_traits::ToPrimitive;
use rayon::prelude::*;
use std::{
    f32::consts::{PI, TAU},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Changes closer together than this many ticks share one solve.
const SHORTEST: usize = 300;
/// The shortest epoch while a tree is stuck, for time to fold it.
const STUCK: usize = 3_000;
/// The most ticks one solve stands for.
const LONGEST: usize = 3_600;
/// The gain in glyph size that earns a move nothing else forces.
const GAIN: f32 = 1.03;
/// A burst seated below this share of the best solve asks for more work.
const SEATED: f32 = 0.8;
/// The change in a tile's aspect, or in what is shown, that asks for a new solve, and
/// the lead in glyph size that keeps a base layout.
const CHANGE: f32 = 1.1;
/// Shrinking files on the way costs as much as showing them that small for this many
/// ticks.
const DIP: usize = 600;
/// Candidates routed, best first.
const ROUTED: usize = 48;
/// Files below this share of the best solve are as good as lost, so a way that folds
/// the tree costs little.
const LOST: f32 = 0.5;
/// Goals folded towards, best first.
const FOLDED: usize = 3;
/// Earlier epochs a badly seated burst may still take in past the time limit.
const JOINED: usize = 3;

/// Why a repository keeps its base layout for the whole playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    Size,
    Memory,
    /// No certified way seats what arrives at this tick.
    Unseated(usize),
    /// The base layout shows larger files over the whole playback.
    Smaller,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub(super) epochs: usize,
    pub(super) solves: usize,
    pub(super) legs: usize,
    pub(super) moves: usize,
    pub(super) merged: usize,
    pub(super) shrunk: usize,
    /// Solves the time limit cut short.
    pub(super) timed: usize,
    pub(super) longest: usize,
}

impl Stats {
    pub(super) fn include(&mut self, other: Self) {
        self.epochs += other.epochs;
        self.solves += other.solves;
        self.legs += other.legs;
        self.moves += other.moves;
        self.merged += other.merged;
        self.shrunk += other.shrunk;
        self.timed += other.timed;
        self.longest = self.longest.max(other.longest);
    }
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "epochs={} solves={} legs={} moves={} merged={} shrunk={} time_limits={} longest_ticks={}",
            self.epochs,
            self.solves,
            self.legs,
            self.moves,
            self.merged,
            self.shrunk,
            self.timed,
            self.longest,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct Planner<'a> {
    pub(super) layout: &'a Layout,
    pub(super) lives: &'a [Life],
    pub(super) tiles: &'a [Resize],
    /// The room the base layout takes while it shows anything, every [`SAMPLE`] ticks.
    pub(super) base: &'a [Option<Room>],
    /// Fits a pose to a tile, whose own tile is not used.
    pub(super) target: Target,
    /// The first tick after playback.
    pub(super) end: usize,
    /// The tick from which nothing may move.
    pub(super) exit: usize,
    /// The time each epoch may take, once it holds `turn`.
    pub(super) limit: Option<Duration>,
    /// Held while solving, which uses every core, so that no other repository's work
    /// counts towards the limit.
    pub(super) turn: &'a Mutex<()>,
    pub(super) bytes: u128,
}

/// The span of ticks one solve stands for: up to `stop`, exclusive.
#[derive(Clone, Copy)]
struct Epoch {
    start: usize,
    stop: usize,
    /// The first tick the solve need not hold.
    until: usize,
}

/// What a solve depends on, for telling when another would find much the same.
#[derive(Clone, Copy)]
struct Demand {
    aspect: f32,
    dirs: usize,
    files: usize,
}

impl Demand {
    fn near(&self, other: &Self) -> bool {
        let near = |a: f32, b: f32| a.max(b) <= CHANGE * a.min(b);
        let count = |n: usize| n.to_f32().expect("a bounded count");
        near(self.aspect, other.aspect)
            && near(count(self.dirs), count(other.dirs))
            && near(count(self.files), count(other.files))
    }
}

enum Step {
    /// Everything stays, with newcomers seated beside it.
    Hold(Pose),
    /// Newcomers sit beside the held pose, which leaves when it likes.
    Late {
        held: Pose,
        route: Route,
        to: Pose,
        depart: usize,
    },
    /// A move that lands before the epoch starts.
    Land {
        route: Route,
        to: Pose,
        depart: usize,
    },
}

struct Decision {
    step: Step,
    /// The glyph size it settles at.
    glyph: f32,
}

#[derive(Default)]
struct Chosen {
    decision: Option<Decision>,
    /// The largest glyph any solve reached, whether or not a move leads there.
    best: f32,
    /// Whether something arrives that the pose before has no room for.
    forced: bool,
    /// Whether the time limit cut the solve short.
    timed: bool,
}

impl Chosen {
    fn glyph(&self) -> f32 {
        self.decision
            .as_ref()
            .map_or(0.0, |decision| decision.glyph)
    }

    /// The share of the largest glyph size any solve reached that it shows.
    fn share(&self) -> f32 {
        self.glyph() / self.best.max(f32::MIN_POSITIVE)
    }

    fn seated(&self) -> bool {
        self.decision.is_some() && self.share() >= SEATED
    }
}

/// What an epoch must hold, and the tree it hangs on.
struct Scene {
    roster: Roster,
    children: Vec<Vec<usize>>,
    counts: Vec<usize>,
    target: Target,
    /// The tick up to which a pose taken now is likely to last.
    lasts: usize,
}

impl Scene {
    fn demand(&self) -> Demand {
        Demand {
            aspect: self.aspect(),
            dirs: self.counts.len(),
            files: self.counts.iter().sum(),
        }
    }

    fn aspect(&self) -> f32 {
        let size = self.target.size();
        size.x / size.y
    }

    fn pose(
        &self,
        points: impl Iterator<Item = Vec2>,
        offsets: Vec<Box<[Vec2]>>,
        scale: f32,
    ) -> Pose {
        let mut parents = vec![None; self.children.len()];
        for (parent, children) in self.children.iter().enumerate() {
            for &child in children {
                parents[child] = Some(parent);
            }
        }
        let cells = points.zip(offsets).zip(parents).zip(&self.roster.0);
        let cells = cells.map(|(((point, offsets), parent), (id, slots))| Cell {
            id: *id,
            parent,
            point,
            slots: Slots::listed(slots),
            offsets,
        });
        Pose::new(cells.collect(), scale)
    }

    /// Each directory's cell in `pose`, where that has one.
    fn cells<'p>(&self, pose: &'p Pose) -> Vec<Option<&'p Cell>> {
        let cell = |(id, _): &(usize, Vec<usize>)| {
            let index = pose.cells.binary_search_by_key(id, |cell| cell.id).ok()?;
            Some(&pose.cells[index])
        };
        self.roster.0.iter().map(cell).collect()
    }

    /// Whether something has no seat in `held`, or files there are far smaller than the
    /// solve it came from allowed.
    fn owed(&self, held: Option<&Pose>) -> bool {
        held.is_some_and(|pose| pose.scale < SEATED || self.newborn(pose))
    }

    /// Puts the branches of each directory in the turning order they have in `pose`, and
    /// new ones in the widest gaps between those.
    fn turn_like(&mut self, pose: &Pose) {
        let sites: Vec<_> = self
            .cells(pose)
            .into_iter()
            .map(|cell| cell.map(|cell| cell.point))
            .collect();
        let mut stems = vec![None; sites.len()];
        for parent in 0..sites.len() {
            let Some(at) = sites[parent] else { continue };
            let angle = |i: usize| Some((sites[i]? - at).to_angle());
            let axis = stems[parent].and_then(angle).unwrap_or(-PI);
            let turn = |i| Some((angle(i)? - axis).rem_euclid(TAU));
            let children = &mut self.children[parent];
            for &child in &*children {
                stems[child] = Some(parent);
            }
            let (mut ring, new): (Vec<_>, Vec<_>) =
                children.iter().partition(|&&child| sites[child].is_some());
            ring.sort_by(|&a, &b| turn(a).partial_cmp(&turn(b)).expect("angles"));
            // Without a stem, the last gap runs on to the first branch.
            let last = match ring.first().and_then(|&i| turn(i)) {
                Some(first) if stems[parent].is_none() => TAU + first,
                _ => TAU,
            };
            let mut ends: Vec<_> = ring.iter().filter_map(|&i| turn(i)).collect();
            ends.push(last);
            let mut gaps: Vec<(f32, Vec<usize>)> = Vec::new();
            let mut from = 0.0;
            for end in ends {
                gaps.push((end - from, Vec::new()));
                from = end;
            }
            if stems[parent].is_none() && !ring.is_empty() {
                gaps[0].0 = 0.0;
            }
            for child in new {
                let share = |(gap, new): &(f32, Vec<usize>)| {
                    gap / (new.len() + 1).to_f32().expect("a bounded count")
                };
                let widest =
                    gaps.iter_mut().max_by(|a, b| share(a).total_cmp(&share(b)));
                widest.expect("a gap").1.push(child);
            }
            *children = gaps
                .into_iter()
                .enumerate()
                .flat_map(|(i, (_, new))| new.into_iter().chain(ring.get(i).copied()))
                .collect();
        }
    }

    fn newborn(&self, pose: &Pose) -> bool {
        self.cells(pose).iter().any(Option::is_none)
    }

    /// `pose` with everything new seated where there is room, its files shrunk until
    /// all stand clear. `None` when no size of file would do.
    fn held(&self, pose: &Pose) -> Option<Pose> {
        if pose.holds(&self.roster) {
            return Some(pose.restricted(&self.roster));
        }
        let cells = self.cells(pose);
        let points: Vec<_> = cells
            .iter()
            .map(|cell| cell.map(|cell| cell.point / pose.scale))
            .collect();
        let points = seated(&self.children, &points);
        let slots: Vec<Vec<Vec2>> = cells
            .iter()
            .zip(&self.roster.0)
            .map(|(cell, (_, slots))| {
                let settled = cell.map_or(&[][..], |cell| &cell.offsets);
                let known: Vec<_> = slots.iter().map(|&s| (*cell)?.offset(s)).collect();
                let missing = known.iter().filter(|slot| slot.is_none()).count();
                let mut free = beside(settled, missing).into_iter();
                known
                    .into_iter()
                    .map(|slot| slot.or_else(|| free.next()).expect("a free slot"))
                    .collect()
            })
            .collect();
        let arrangement = Arrangement {
            points,
            slots,
            trail: Trail::new(),
        };
        let crowding = crowding(&self.children, &arrangement);
        let sites = arrangement.points.iter().map(|&point| point * pose.scale);
        // Clearance already leaves this much to spare.
        let factor = if crowding > 1.001 { crowding } else { 1.0 };
        let offsets = arrangement.slots.into_iter().map(Vec::into).collect();
        let held = self.pose(sites, offsets, pose.scale / factor);
        held.reaches(&held, None).then_some(held)
    }

    /// A way for all that `shown` names, past `trail` where nothing more direct is clear.
    fn way(
        &self,
        from: &Pose,
        (to, trail): (&Pose, &[Arc<[Vec2]>]),
        shown: &Roster,
        limit: usize,
        deadline: Option<Instant>,
    ) -> Option<Route> {
        if !to.holds(shown) || !from.holds(shown) {
            return None;
        }
        let [from, to] = [from, to].map(|pose| pose.restricted(shown));
        let direct = from.way(&to, limit, deadline);
        let shallow = |route: &Route| route.dip() >= LOST;
        if direct.as_ref().is_some_and(shallow) || trail.is_empty() {
            return direct;
        }
        let row = |(id, _): &(usize, Vec<usize>)| {
            let row = self.roster.0.binary_search_by_key(id, |row| row.0);
            row.expect("a directory shown on the way")
        };
        let rows: Vec<_> = shown.0.iter().map(row).collect();
        let sites = |step: &Arc<[Vec2]>| rows.iter().map(|&i| step[i]).collect();
        let trail: Vec<Vec<Vec2>> = trail.iter().map(sites).collect();
        let along = from.along(&to, &trail, limit, deadline);
        let ways = direct.into_iter().chain(along);
        ways.max_by(|a, b| a.dip().total_cmp(&b.dip()))
    }

    /// `arrangement` brought nearest `held`, each file of which keeps its slot.
    fn goal(&self, arrangement: Arrangement, held: Option<&Pose>) -> Pose {
        let Some(held) = held else {
            let offsets = arrangement.slots.into_iter().map(Vec::into).collect();
            return self.pose(arrangement.points.into_iter(), offsets, 1.0);
        };
        let cells = self.cells(held);
        let both = || {
            cells
                .iter()
                .zip(&arrangement.points)
                .filter_map(|(cell, &point)| Some((cell.as_ref()?.point, point)))
        };
        let shift = both().map(|(from, to)| from - to).sum::<Vec2>()
            / both().map(|_| 1.0).sum::<f32>().max(1.0);
        let offsets = arrangement
            .slots
            .iter()
            .zip(&cells)
            .zip(&self.roster.0)
            .map(|((offers, cell), (_, slots))| {
                let known: Vec<_> =
                    slots.iter().map(|&s| cell.as_ref()?.offset(s)).collect();
                super::search::matched(&known, offers)
            })
            .collect();
        let points = arrangement.points.iter().map(|&point| point + shift);
        self.pose(points, offsets, 1.0)
    }
}

/// A pose to move to.
struct Goal {
    /// Its glyph size on the epoch's tile.
    glyph: f32,
    pose: Pose,
    /// The sites passed on a way there from the pose before, if one is known.
    trail: Trail,
}

/// The goals one solve found, for a later start with the same things to hold.
struct Solved {
    roster: Roster,
    rested: bool,
    goals: Vec<Goal>,
}

impl<'a> Planner<'a> {
    pub(super) fn plan(&self, stats: &mut Stats) -> Result<Vec<Leg>, Cause> {
        let files = self.lives.iter().filter(|life| life.slot.is_some());
        let Some(born) = files.map(|life| life.from).min() else {
            return Ok(Vec::new());
        };
        if self.tiles.is_empty() || born >= self.exit {
            return Ok(Vec::new());
        }
        let mut start = born;
        let mut track: Option<Track<'a>> = None;
        // Each epoch's start and the track before it, for a later one to take it in.
        let mut past: Vec<(usize, Option<Mark>)> = Vec::new();
        // What the last solve that seated everything well stood for.
        let mut solved: Option<Demand> = None;
        let mut share = 1.0;
        while start < self.exit {
            let shortest = if share < LOST { STUCK } else { SHORTEST };
            let epoch = self.epoch(start, self.stop(start, shortest));
            if let (Some(current), Some(last)) = (&mut track, &solved) {
                let begin = self.begin(start, current.landed, 0);
                let scene = self.scene(begin, epoch)?;
                if scene.demand().near(last) && current.pose.holds(&scene.roster) {
                    past.push((start, Some(current.mark())));
                    let held = current.pose.restricted(&scene.roster);
                    current.take(Step::Hold(held), epoch, stats);
                    start = epoch.stop;
                    continue;
                }
            }
            let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
            let deadline = self.limit.map(|limit| Instant::now() + limit);
            if let Some(current) = &mut track {
                share = self.enter(current, &mut past, epoch, deadline, stats)?;
                let demand = self.scene(epoch.start, epoch)?.demand();
                solved = (share >= SEATED).then_some(demand);
                if current.bytes() > self.bytes {
                    return Err(Cause::Memory);
                }
            } else {
                track = Some(self.open(epoch, deadline, stats)?);
                past.push((start, None));
            }
            drop(turn);
            start = epoch.stop;
        }
        let mut track = track.expect("an opening pose");
        track.rest(self.end);
        stats.epochs = past.len();
        stats.legs = track.legs.len();
        // Poses close up after deletions, which a base layout never does, so they win
        // near ties.
        if self.gain(&track.legs, born) * CHANGE < 1.0 {
            return Err(Cause::Smaller);
        }
        Ok(track.legs)
    }

    /// How much larger `legs` show files than the base layout from tick `born` on: the
    /// geometric mean of their ratio over the sampled ticks, or 1 without any.
    fn gain(&self, legs: &[Leg], born: usize) -> f32 {
        let first = born.div_ceil(SAMPLE);
        let ticks = (first..).map(|index| index * SAMPLE);
        let ticks = ticks.take_while(|&tick| tick < self.exit);
        let gains = ticks.zip(&self.base[first.min(self.base.len())..]);
        let gains = gains.filter_map(|(tick, base)| {
            let leg = &legs[legs.partition_point(|leg| leg.end <= tick)];
            let tile = self.tiles.partition_point(|resize| resize.tick <= tick);
            let target = Target {
                tile: self.tiles[tile.saturating_sub(1)].tile,
                ..self.target
            };
            let shown = target.fit(leg.room(tick)) * leg.scale(tick);
            base.map(|base| (shown / target.fit(base)).ln())
        });
        let gains: Vec<f32> = gains.collect();
        let count = gains.len().max(1).to_f32().expect("bounded samples");
        (gains.iter().sum::<f32>() / count).exp()
    }

    /// The most working memory planning takes: every candidate of one epoch at once,
    /// over all the directories and slots the repository ever shows.
    pub(super) fn scratch(&self) -> u128 {
        const CANDIDATES: usize = 200;
        // Gradient pairs and pairwise turns of the energy solves run on every thread.
        let site = 24 * size_of::<Vec2>() * 16;
        let each = size_of::<Cell>() + 4 * size_of::<Vec2>();
        (self.lives.len() * (CANDIDATES * each / 4 + site)) as u128
    }

    fn epoch(&self, start: usize, stop: usize) -> Epoch {
        let until = if stop >= self.exit { self.end } else { stop };
        Epoch { start, stop, until }
    }

    /// The first change at least [`SHORTEST`] ticks after `start`, within [`LONGEST`].
    fn stop(&self, start: usize, shortest: usize) -> usize {
        let dirs = self.lives.iter().filter(|life| life.slot.is_none());
        dirs.flat_map(|life| [life.from, life.until.saturating_add(1)])
            .chain(self.tiles.iter().map(|resize| resize.tick))
            .filter(|&tick| tick >= start + shortest)
            .fold(start + LONGEST, usize::min)
            .min(self.exit)
    }

    /// The earliest tick from which a move into `start` meets nothing more than one
    /// leaving `lead` ticks before.
    fn begin(&self, start: usize, landed: usize, lead: usize) -> usize {
        let begin = start.saturating_sub(lead).max(landed);
        let gone = self.lives.iter().filter(|life| life.until < begin);
        gone.map(|life| life.until + 1)
            .max()
            .unwrap_or(0)
            .max(landed)
    }

    fn scene(&self, begin: usize, epoch: Epoch) -> Result<Scene, Cause> {
        let roster = Roster::during(self.lives, begin..=epoch.until - 1);
        let counts: Vec<_> = roster.0.iter().map(|(_, slots)| slots.len()).collect();
        if counts.iter().sum::<usize>() > MAX_SEARCH_FILES {
            return Err(Cause::Size);
        }
        let mut children = vec![Vec::new(); counts.len()];
        for (index, &(id, _)) in roster.0.iter().enumerate() {
            if let Some(parent) = self.layout.dir(id).parent {
                let parent = roster.0.binary_search_by_key(&parent, |row| row.0);
                children[parent.expect("a shown directory's parent")].push(index);
            }
        }
        // A pose outlives its epoch until something arrives that it has no room for.
        let arrivals = self.lives.iter().filter(|life| life.slot.is_none());
        let lasts = arrivals
            .map(|life| life.from)
            .filter(|&tick| tick >= epoch.stop)
            .fold(epoch.start + 2 * LONGEST, usize::min)
            .max(epoch.start + LONGEST);
        Ok(Scene {
            lasts,
            roster,
            children,
            counts,
            target: Target {
                tile: self.tile(epoch),
                ..self.target
            },
        })
    }

    /// The tile the repository has for most of `epoch`.
    fn tile(&self, epoch: Epoch) -> super::Tile {
        let shown = |index: usize| {
            let next = self
                .tiles
                .get(index + 1)
                .map_or(epoch.stop, |next| next.tick);
            let from = self.tiles[index].tick.max(epoch.start);
            next.min(epoch.stop).saturating_sub(from)
        };
        let longest = (0..self.tiles.len()).max_by_key(|&index| shown(index));
        self.tiles[longest.expect("a tile")].tile
    }

    fn open(
        &self,
        epoch: Epoch,
        deadline: Option<Instant>,
        stats: &mut Stats,
    ) -> Result<Track<'a>, Cause> {
        let mut scene = self.scene(0, epoch)?;
        // A large tree may never find a way to another shape, so it opens in the one
        // its longest tile asks for.
        scene.target.tile = self.tile(self.epoch(epoch.start, scene.lasts));
        let goals = scene.solve(None, None, Effort::Usual, deadline);
        stats.solves += 1;
        stats.timed += usize::from(expired(deadline));
        let goal = goals
            .into_iter()
            .next()
            .ok_or(Cause::Unseated(epoch.start))?;
        Ok(Track::new(self.lives, self.target.pad, goal.pose))
    }

    /// Moves `current` into `epoch`, with the epochs before it where that is too short.
    /// Returns its share of the largest glyph size any solve reached.
    fn enter(
        &self,
        current: &mut Track<'a>,
        past: &mut Vec<(usize, Option<Mark>)>,
        epoch: Epoch,
        deadline: Option<Instant>,
        stats: &mut Stats,
    ) -> Result<f32, Cause> {
        let mut chosen = Chosen::default();
        for effort in [(Effort::Usual, deadline), (Effort::Most, deadline)] {
            let next = self.decide(current, epoch, effort, stats)?;
            if chosen.decision.is_none() || next.glyph() > chosen.glyph() {
                chosen = next;
            }
            // Only what a pose has no room for is worth more than that.
            if chosen.seated() || !chosen.forced && expired(deadline) {
                break;
            }
            if chosen.forced && effort.0 != Effort::Most {
                if let Some((index, sooner)) =
                    self.sooner(current, past, epoch, effort, SEATED, stats)?
                {
                    past.truncate(index + 1);
                    past[index].0 = epoch.start;
                    *current = sooner;
                    return Ok(1.0);
                }
                if let Some((index, from, joined)) =
                    self.join(current, past, epoch, effort, stats)?
                {
                    past.truncate(index + 1);
                    past[index].0 = from;
                    *current = joined;
                    return Ok(1.0);
                }
            }
            if expired(deadline) {
                break;
            }
        }
        let share = chosen.share();
        let Some(decision) = chosen.decision else {
            // Any seat keeps the repository's poses; files as good as lost recover.
            let effort = (Effort::Usual, deadline);
            let (index, sooner) = self
                .sooner(current, past, epoch, effort, 0.0, stats)?
                .ok_or(Cause::Unseated(epoch.start))?;
            past.truncate(index + 1);
            past[index].0 = epoch.start;
            *current = sooner;
            return Ok(0.0);
        };
        past.push((epoch.start, Some(current.mark())));
        current.take(decision.step, epoch, stats);
        Ok(share)
    }

    /// Gives up the moves of as few earlier epochs as let `epoch` seat its newcomers at
    /// `least` of the best solve's glyph size, to leave for it sooner. Returns the first
    /// of those and the track through `epoch`.
    fn sooner(
        &self,
        current: &Track<'a>,
        past: &[(usize, Option<Mark>)],
        epoch: Epoch,
        effort: (Effort, Option<Instant>),
        least: f32,
        stats: &mut Stats,
    ) -> Result<Option<(usize, Track<'a>)>, Cause> {
        let mut tried = epoch.start.saturating_sub(current.landed);
        for (index, (_, mark)) in past.iter().enumerate().rev() {
            let Some(mut track) = mark.as_ref().map(|mark| current.rewound(mark))
            else {
                break;
            };
            let time = epoch.start - track.landed;
            let shown = Roster::during(self.lives, track.landed..=epoch.start - 1);
            if time > 2 * LONGEST || !track.pose.holds(&shown) {
                break;
            }
            // Doubling the time bounds the tries, which may run past the time limit.
            if time < 2 * tried {
                continue;
            }
            tried = time;
            let chosen = self.decide(&track, epoch, effort, stats)?;
            if chosen.share() >= least
                && let Some(decision) = chosen.decision
            {
                stats.merged += 1;
                track.take(decision.step, epoch, stats);
                return Ok(Some((index, track)));
            }
        }
        Ok(None)
    }

    /// Takes in as few earlier epochs as let `epoch` seat its newcomers, for more time
    /// to move. Returns the index of the earliest one given up or taken in, the tick the
    /// joined epoch starts at and the track through `epoch`.
    fn join(
        &self,
        current: &Track<'a>,
        past: &[(usize, Option<Mark>)],
        epoch: Epoch,
        effort: (Effort, Option<Instant>),
        stats: &mut Stats,
    ) -> Result<Option<(usize, usize, Track<'a>)>, Cause> {
        let mut late = 0;
        for (index, (start, mark)) in past.iter().enumerate().rev() {
            late += usize::from(expired(effort.1));
            if epoch.stop - start > LONGEST || late > JOINED {
                break;
            }
            let joined = self.epoch(*start, epoch.stop);
            let Some(mark) = mark else {
                stats.merged += 1;
                let opened = self.open(joined, effort.1, stats)?;
                return Ok(Some((index, *start, opened)));
            };
            let mut track = current.rewound(mark);
            let chosen = self.decide(&track, joined, effort, stats)?;
            if chosen.seated()
                && let Some(decision) = chosen.decision
            {
                stats.merged += 1;
                track.take(decision.step, joined, stats);
                return Ok(Some((index, *start, track)));
            }
            let before = &past[..index];
            if let Some((index, sooner)) =
                self.sooner(&track, before, joined, effort, SEATED, stats)?
            {
                return Ok(Some((index, *start, sooner)));
            }
        }
        Ok(None)
    }

    /// How to enter `epoch`. Each retry looks further back for time to move; the
    /// most effort looks back all the way.
    fn decide(
        &self,
        track: &Track<'_>,
        epoch: Epoch,
        (effort, deadline): (Effort, Option<Instant>),
        stats: &mut Stats,
    ) -> Result<Chosen, Cause> {
        let leads = [0, SHORTEST, 3 * SHORTEST, 9 * SHORTEST, usize::MAX];
        let leads = &leads[if effort == Effort::Most {
            leads.len() - 1
        } else {
            0
        }..];
        let mut begins: Vec<_> = leads
            .iter()
            .map(|&lead| self.begin(epoch.start, track.landed, lead))
            .collect();
        begins.dedup();
        let mut chosen = Chosen::default();
        let mut solved = None;
        let first = begins[begins.len() - 1];
        for begin in begins {
            // Out of time, only the one that leaves the most time to move is worth it.
            if chosen.decision.is_some() && expired(deadline) && begin != first {
                continue;
            }
            let mut scene = self.scene(begin, epoch)?;
            scene.turn_like(&track.pose);
            let work = (effort, deadline, &mut solved);
            let next = weigh(track, &scene, begin, epoch, work);
            stats.solves += 1;
            stats.timed += usize::from(next.timed);
            chosen.best = chosen.best.max(next.best);
            chosen.forced |= next.forced;
            if chosen.decision.is_none() || next.glyph() > chosen.glyph() {
                chosen.decision = next.decision;
            }
            if chosen.seated() || expired(deadline) && !chosen.forced {
                break;
            }
        }
        Ok(chosen)
    }
}

impl Scene {
    /// What a solve finds, or `known` when it holds the same directories and files.
    fn solved<'s>(
        &self,
        known: &'s mut Option<Solved>,
        held: &Pose,
        rest: Option<&Pose>,
        (effort, deadline): (Effort, Option<Instant>),
    ) -> &'s [Goal] {
        let rested = rest.is_some();
        let same = |s: &Solved| s.rested == rested && s.roster == self.roster;
        if !known.as_ref().is_some_and(same) {
            *known = Some(Solved {
                roster: self.roster.clone(),
                rested,
                goals: self.solve(Some(held), rest, effort, deadline),
            });
        }
        known.as_ref().map_or(&[], |solved| &solved.goals)
    }

    /// Certified poses near `held`, largest glyphs first. `rest` is a legal pose
    /// that already holds everything.
    fn solve(
        &self,
        held: Option<&Pose>,
        rest: Option<&Pose>,
        effort: Effort,
        deadline: Option<Instant>,
    ) -> Vec<Goal> {
        let points = held.map(|pose| -> Vec<_> {
            let cells = self.cells(pose).into_iter();
            cells
                .map(|cell| cell.map(|cell| cell.point / pose.scale))
                .collect()
        });
        let branches = Branches {
            children: &self.children,
            counts: &self.counts,
            aspect: self.aspect(),
            deadline,
            owed: self.owed(held),
        };
        let measured = |pose: Pose, trail| Goal {
            glyph: self.target.glyph(&pose),
            pose,
            trail,
        };
        let largest = |goals: &mut Vec<Goal>| {
            goals.sort_by(|a, b| b.glyph.total_cmp(&a.glyph));
        };
        let mut goals: Vec<_> = branches
            .arrange(points.as_deref(), effort)
            .into_iter()
            .map(|mut found| {
                let trail = std::mem::take(&mut found.trail);
                measured(self.goal(found, rest.or(held)), trail)
            })
            .collect();
        largest(&mut goals);
        let polished: Vec<_> = goals
            .iter()
            .take(2)
            .map(|goal| (&goal.pose, &goal.trail[..]))
            .chain(rest.map(|rest| (rest, &[][..])))
            .collect::<Vec<_>>()
            .into_par_iter()
            .filter_map(|(pose, trail)| {
                let polished = pose.polished(self.target, deadline)?;
                let mut trail = trail.to_vec();
                if !trail.is_empty() {
                    let sites = pose.cells.iter().map(|cell| cell.point / pose.scale);
                    trail.push(sites.collect());
                }
                Some(measured(polished, trail))
            })
            .collect();
        goals.extend(polished);
        largest(&mut goals);
        let best = goals.first().map_or(0.0, |goal| goal.glyph);
        for goal in &mut goals {
            // Files that must stand far apart look the same as smaller ones that do
            // not, which have less far to go.
            goal.pose = goal.pose.about_middle(goal.glyph / best);
        }
        goals
    }
}

fn halfway(end: Instant) -> Instant {
    let now = Instant::now();
    now + end.saturating_duration_since(now) / 2
}

/// A way for all that `shown` names that folds the tree.
fn fold(from: &Pose, to: &Pose, shown: &Roster, limit: usize) -> Option<Route> {
    let both = from.holds(shown) && to.holds(shown);
    let ends = both.then(|| [from, to].map(|pose| pose.restricted(shown)));
    ends.and_then(|[from, to]| from.folded(&to, limit))
}

/// The best step into `epoch` that leaves from `begin` on.
fn weigh(
    track: &Track<'_>,
    scene: &Scene,
    begin: usize,
    epoch: Epoch,
    (effort, deadline, solved): (Effort, Option<Instant>, &mut Option<Solved>),
) -> Chosen {
    let Epoch { start, stop, .. } = epoch;
    let held = scene.held(&track.pose);
    let ramp = held.as_ref().map_or(0, |held| track.ramp(held));
    let (rest, crowded) = match held {
        Some(held) if held.scale >= track.pose.scale && begin + ramp <= start => {
            (Some(held), None)
        }
        held => (None, held),
    };
    let newborn = scene.newborn(&track.pose);
    let forced = newborn || rest.is_none();
    if rest.is_none() && begin >= start {
        return Chosen {
            forced,
            ..Chosen::default()
        };
    }
    // The other half of the time that is left finds a way to one of them.
    let halfway = deadline.map(halfway);
    let goals = scene.solved(solved, &track.pose, rest.as_ref(), (effort, halfway));
    let timed = expired(halfway);
    // With nothing to compare, files that had to shrink count as badly seated.
    let unknown = crowded.as_ref().map_or(0.0, |_| f32::INFINITY);
    let best = goals.first().map_or(unknown, |goal| goal.glyph);
    let from = rest.as_ref().unwrap_or(&track.pose).clone();
    let held_glyph = scene.target.glyph(&from);
    let lost = held_glyph < LOST * best;
    // Only a pose that seats the newcomers itself may still be moving among them.
    let (leave, land) = if rest.is_some() {
        // What arrives next needs time to be let in.
        let half = (stop - start) / 2;
        let rest = if lost { half.min(SHORTEST) } else { half };
        (begin + ramp, stop - rest)
    } else {
        (begin, start)
    };
    let shown = Roster::during(track.lives, begin..=land.saturating_sub(1).max(begin));
    let limit = land - leave;
    let way = |to: &Pose, trail: &[Arc<[Vec2]>], deadline| {
        scene.way(&from, (to, trail), &shown, limit, deadline)
    };
    let depart = |route: &Route| start.saturating_sub(route.ticks).max(leave);
    let spans = Spans {
        target: scene.target,
        leave,
        start,
        stop: scene.lasts,
        held: held_glyph,
    };
    let crowded = crowded.and_then(|to| {
        let route = way(&to, &[], None)?;
        Some((scene.target.glyph(&to), route, to))
    });
    let crowded_glyph = crowded.as_ref().map_or(0.0, |(glyph, ..)| *glyph);
    let least = match &rest {
        Some(_) if newborn => spans.hold(1.0),
        Some(_) => spans.hold(GAIN),
        None => crowded
            .as_ref()
            .map_or(f32::NEG_INFINITY, |(glyph, route, _)| {
                spans.follow(route, *glyph).1
            }),
    };
    let goal = spans.reach(
        goals,
        least,
        (
            // Newcomers that fit in as they are never need files to vanish.
            lost || rest.is_none() && crowded_glyph < LOST * best,
            rest.is_none() || scene.owed(Some(&track.pose)),
        ),
        deadline,
        (way, |goal: &Goal| fold(&from, &goal.pose, &shown, limit)),
    );
    let decision = match (rest, goal, crowded) {
        (Some(held), Some((glyph, route, to)), _) => Some(Decision {
            glyph,
            step: Step::Late {
                depart: depart(&route),
                held,
                route,
                to,
            },
        }),
        (Some(held), None, _) => Some(Decision {
            glyph: held_glyph,
            step: Step::Hold(held),
        }),
        (None, goal, crowded) => goal.or(crowded).map(|(glyph, route, to)| Decision {
            glyph,
            step: Step::Land {
                depart: depart(&route),
                route,
                to,
            },
        }),
    };
    Chosen {
        decision,
        best,
        forced,
        timed,
    }
}

/// A goal's glyph size, the way there and its pose.
type Found = (f32, Route, Pose);

/// Weighs steps into an epoch by the glyph size shown from `leave` to `stop`: the sum
/// of its logarithm over those ticks.
struct Spans {
    target: Target,
    leave: usize,
    start: usize,
    stop: usize,
    held: f32,
}

impl Spans {
    fn sum(glyph: f32, ticks: usize) -> f32 {
        glyph.max(f32::MIN_POSITIVE).ln() * ticks.to_f32().expect("bounded ticks")
    }

    /// Holding files `gain` times their present size.
    fn hold(&self, gain: f32) -> f32 {
        Self::sum(self.held * gain, self.stop - self.leave)
    }

    /// Whether `route` keeps files above [`LOST`] of the smaller size at its ends, and
    /// the sum for following it.
    fn follow(&self, route: &Route, glyph: f32) -> (bool, f32) {
        let depart = self.start.saturating_sub(route.ticks).max(self.leave);
        let way: f32 = route
            .stops
            .windows(2)
            .map(|pair| {
                let ends = [&pair[0], &pair[1]].map(|pose| self.target.glyph(pose));
                Self::sum((ends[0] * ends[1]).sqrt(), pair[0].span(&pair[1]))
            })
            .sum();
        let least = |poses: &[Pose]| {
            let glyphs = poses.iter().map(|pose| self.target.glyph(pose));
            glyphs.fold(f32::INFINITY, f32::min)
        };
        let ends = [&route.stops[..1], &route.stops[route.stops.len() - 1..]];
        let dip = least(&route.stops)
            / ends.map(least).into_iter().fold(f32::INFINITY, f32::min);
        let sum = Self::sum(dip, DIP)
            + Self::sum(self.held, depart - self.leave)
            + way
            + Self::sum(glyph, self.stop.saturating_sub(depart + route.ticks));
        (dip >= LOST, sum)
    }

    /// The goal that shows the largest files by a way that `ways` finds, the second of
    /// which folds the tree. Only files as good as `gone` may fold or shrink below
    /// [`LOST`] on the way; those `owed` a good seat let the first run past `deadline`.
    fn reach(
        &self,
        goals: &[Goal],
        least: f32,
        (gone, owed): (bool, bool),
        deadline: Option<Instant>,
        (way, fold): (
            impl Fn(&Pose, &[Arc<[Vec2]>], Option<Instant>) -> Option<Route> + Sync,
            impl Fn(&Goal) -> Option<Route> + Sync,
        ),
    ) -> Option<Found> {
        let all: Vec<_> = goals.iter().collect();
        let deadline = deadline.filter(|_| !owed);
        let direct = |goal: &Goal| way(&goal.pose, &goal.trail, deadline);
        let mut found = self.choose(&all, least, gone, direct);
        let best = goals.first().map_or(0.0, |goal| goal.glyph);
        if gone && found.as_ref().map_or(0.0, |found| found.0) < LOST * best {
            let few = &all[..all.len().min(FOLDED)];
            found = self.choose(few, least, true, fold).or(found);
        }
        found
    }

    /// The goal that shows the largest files, above `least`, by the route from `way`,
    /// and one that shrinks them below [`LOST`] only if `deep` and no other does.
    fn choose(
        &self,
        goals: &[&Goal],
        least: f32,
        deep: bool,
        way: impl Fn(&Goal) -> Option<Route> + Sync,
    ) -> Option<Found> {
        let mut most = (false, least);
        let mut best = None;
        let goals = &goals[..goals.len().min(ROUTED)];
        for batch in goals.chunks(rayon::current_num_threads().clamp(1, 8)) {
            // No route shows more than both of its ends throughout.
            let bound = batch[0].glyph.max(self.held);
            let beaten = if most.0 { most.1 } else { least };
            if Self::sum(bound, self.stop - self.leave) <= beaten {
                break;
            }
            let ways: Vec<_> = batch
                .par_iter()
                .filter_map(|goal| {
                    let route = way(goal)?;
                    Some((self.follow(&route, goal.glyph), route, goal))
                })
                .collect();
            for (value, route, goal) in ways {
                if value.1 > least && (value.0 || deep) && value > most {
                    most = value;
                    best = Some((route, goal));
                }
            }
        }
        best.map(|(route, goal)| (goal.glyph, route, goal.pose.clone()))
    }
}

impl Track<'_> {
    fn take(
        &mut self,
        step: Step,
        Epoch { start, stop, .. }: Epoch,
        stats: &mut Stats,
    ) {
        let (route, to, depart) = match step {
            Step::Hold(held) => {
                self.extend(held, start);
                self.settle(stop);
                return;
            }
            Step::Late {
                held,
                route,
                to,
                depart,
            } => {
                self.extend(held, depart);
                (route, to, depart)
            }
            Step::Land { route, to, depart } => (route, to, depart),
        };
        stats.moves += 1;
        stats.shrunk += usize::from(to.scale < self.pose.scale);
        stats.longest = stats.longest.max(route.ticks);
        self.follow(route, to, depart, stop);
    }
}

#[cfg(test)]
impl Pose {
    /// The poses a settled layout rests in on each of two tiles in turn.
    pub(in crate::layout::packing) fn resized(
        layout: &Layout,
        tiles: [super::Tile; 2],
    ) -> [super::Arc<Self>; 2] {
        let shown = |dir: usize, slot| Life {
            dir,
            slot,
            from: 0,
            until: usize::MAX,
        };
        let lives: Vec<_> = layout
            .dirs()
            .flat_map(|(id, dir)| {
                let slots = (0..dir.files).map(Some);
                std::iter::once(None)
                    .chain(slots)
                    .map(move |slot| shown(id, slot))
            })
            .collect();
        let geometry = crate::theme::Theme::neon().geometry();
        let tiles = [0, LONGEST].map(|tick| Resize {
            tick,
            tile: tiles[usize::from(tick > 0)],
        });
        let planner = Planner {
            layout,
            lives: &lives,
            tiles: &tiles,
            base: &[],
            target: Target::new(tiles[0].tile, false, geometry, geometry.file_max.y),
            end: 2 * LONGEST,
            exit: 2 * LONGEST,
            limit: None,
            turn: &Mutex::new(()),
            bytes: u128::MAX,
        };
        let legs = planner
            .plan(&mut Stats::default())
            .expect("a settled layout");
        [&legs[0], &legs[legs.len() - 1]].map(|leg| leg.to.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: usize = 8_000;

    fn life(dir: usize, slot: Option<usize>, from: usize, until: usize) -> Life {
        Life {
            dir,
            slot,
            from,
            until,
        }
    }

    /// What `run` finds for `lives` of the directories that hold `files` on one small tile.
    fn on_tile<T>(
        files: &[&str],
        lives: &[Life],
        base: &[Option<Room>],
        (limit, bytes): (Option<Duration>, u128),
        run: impl FnOnce(&Planner<'_>) -> T,
    ) -> T {
        let geometry = crate::theme::Theme::neon().geometry();
        let tile = super::super::Tile {
            low: Vec2::ZERO,
            high: Vec2::new(2.0, 1.0),
        };
        run(&Planner {
            layout: &Layout::planned_paths(files, 0),
            lives,
            tiles: &[Resize { tick: 0, tile }],
            base,
            target: Target::new(tile, false, geometry, geometry.file_max.y),
            end: END,
            exit: END,
            limit,
            turn: &Mutex::new(()),
            bytes,
        })
    }

    fn plan(
        files: &[&str],
        lives: &[Life],
        base: &[Option<Room>],
        limit: Option<Duration>,
        bytes: u128,
    ) -> (Result<Vec<Leg>, Cause>, Stats, Target) {
        let mut stats = Stats::default();
        let run = |planner: &Planner<'_>| (planner.plan(&mut stats), planner.target);
        let (legs, target) = on_tile(files, lives, base, (limit, bytes), run);
        if let Ok(legs) = &legs {
            for pair in legs.windows(2) {
                assert_eq!(pair[0].end, pair[1].start);
                let shown =
                    Roster::during(lives, pair[1].start..=pair[1].end.min(END) - 1);
                assert!(pair[1].to.holds(&shown));
            }
        }
        (legs, stats, target)
    }

    #[test]
    fn a_burst_that_finds_no_time_left_takes_back_the_moves_before_it() {
        on_tile(&FILES, &burst_below(0), &[], (None, u128::MAX), |planner| {
            let mut stats = Stats::default();
            let opening = planner.epoch(0, 300);
            let mut track = planner.open(opening, None, &mut stats).unwrap();
            let mut past = vec![(300, Some(track.mark()))];
            track.rest(700);
            let epoch = planner.epoch(700, 1_400);
            let alone =
                planner.decide(&track, epoch, (Effort::Usual, None), &mut stats);
            assert!(alone.unwrap().decision.is_none());
            let share = planner.enter(&mut track, &mut past, epoch, None, &mut stats);
            assert_eq!(share, Ok(1.0));
            let shown = Roster::during(planner.lives, 700..=1_399);
            assert!(track.pose.holds(&shown));
        });
    }

    const CROWD: [&str; 6] = ["r", "a/f", "a/b/f", "a/c/f", "a/d/f", "a/e/f"];

    /// The tree of [`CROWD`] with nine files each, of which all below `a` arrives at tick
    /// 700, too much to seat well within a few ticks.
    fn crowd() -> Vec<Life> {
        let layout = Layout::planned_paths(&CROWD, 0);
        let rows = layout.dirs.iter().enumerate().map(|(id, dir)| {
            let from = if dir.depth > 1 { 700 } else { 0 };
            let slots = std::iter::once(None).chain((0..9).map(Some));
            slots.map(move |slot| life(id, slot, from, END))
        });
        rows.flatten().collect()
    }

    #[test]
    fn a_burst_with_no_good_seat_in_reach_takes_any() {
        on_tile(&CROWD, &crowd(), &[], (None, u128::MAX), |planner| {
            let mut stats = Stats::default();
            let opening = planner.epoch(0, 675);
            let mut track = planner.open(opening, None, &mut stats).unwrap();
            track.rest(675);
            let mut past = vec![(675, Some(track.mark()))];
            track.rest(700);
            let epoch = planner.epoch(700, 1_400);
            let share = planner.enter(&mut track, &mut past, epoch, None, &mut stats);
            assert_eq!(share, Ok(0.0));
            let shown = Roster::during(planner.lives, 700..=1_399);
            assert!(track.pose.holds(&shown));
        });
    }

    #[test]
    fn a_burst_is_seated_well_from_before_a_file_that_arrives_just_ahead_of_it() {
        let mut lives = crowd();
        lives.push(life(0, Some(9), 650, END));
        on_tile(&CROWD, &lives, &[], (None, u128::MAX), |planner| {
            let mut stats = Stats::default();
            let opening = planner.epoch(0, 300);
            let mut track = planner.open(opening, None, &mut stats).unwrap();
            let mut past = vec![(300, Some(track.mark()))];
            track.rest(625);
            let mut enter =
                |epoch| planner.enter(&mut track, &mut past, epoch, None, &mut stats);
            enter(planner.epoch(650, 700)).unwrap();
            assert_eq!(enter(planner.epoch(700, 1_400)), Ok(1.0));
            assert_eq!(past.len(), 1);
            assert_eq!(past[0].0, 650);
        });
    }

    #[test]
    fn files_close_up_after_deletions_and_keep_their_slots() {
        let kept = [0, 13, 26, 39];
        let files: Vec<_> = (0..40).map(|file| format!("f{file:02}")).collect();
        let files: Vec<_> = files.iter().map(String::as_str).collect();
        let slots = (0..files.len()).map(|slot| {
            let until = if kept.contains(&slot) { END } else { 2_000 };
            life(0, Some(slot), 0, until)
        });
        let lives: Vec<_> = std::iter::once(life(0, None, 0, END))
            .chain(slots)
            .collect();
        let (legs, _, target) = plan(&files, &lives, &[], None, u128::MAX);
        let legs = legs.unwrap();
        let last = &legs[legs.len() - 1].to;
        assert_eq!(last.cells[0].slots, Slots::listed(&kept));
        let sizes = [&legs[0].from, last].map(|pose| target.glyph(pose));
        assert!(sizes[1] > 2.0 * sizes[0], "{sizes:?}");
    }

    const FILES: [&str; 8] = [
        "r", "a/f", "b/f", "c/f", "a/d/f", "a/d/e/f", "a/d/g/f", "b/h/f",
    ];

    /// The tree of [`FILES`], whose nested directories arrive at tick 700.
    fn burst() -> Vec<Life> {
        burst_below(1)
    }

    /// The tree of [`FILES`], of which all deeper than `depth` arrives at tick 700.
    fn burst_below(depth: u16) -> Vec<Life> {
        let layout = Layout::planned_paths(&FILES, 0);
        layout
            .dirs
            .iter()
            .enumerate()
            .flat_map(|(id, dir)| {
                let from = if dir.depth > depth { 700 } else { 0 };
                [life(id, None, from, END), life(id, Some(0), from, END)]
            })
            .collect()
    }

    #[test]
    fn a_burst_is_seated_well_even_with_no_time_left() {
        let smallest = |limit| {
            let (legs, stats, target) = plan(&FILES, &burst(), &[], limit, u128::MAX);
            let glyphs = legs.unwrap().into_iter().map(|leg| target.glyph(&leg.to));
            (glyphs.fold(f32::INFINITY, f32::min), stats)
        };
        let (free, stats) = smallest(None);
        assert_eq!(stats.timed, 0);
        let (hurried, stats) = smallest(Some(Duration::ZERO));
        assert!(stats.timed > 0);
        assert!(hurried > 0.3 * free, "{hurried} against {free}");
    }

    #[test]
    fn a_repository_past_a_bound_keeps_its_base_layout_and_says_why() {
        let (legs, ..) = plan(&FILES, &burst(), &[], None, 0);
        assert_eq!(legs.unwrap_err(), Cause::Memory);
        let mut lives = burst();
        lives.extend((1..=MAX_SEARCH_FILES).map(|slot| life(0, Some(slot), 0, END)));
        let (legs, ..) = plan(&FILES, &lives, &[], None, u128::MAX);
        assert_eq!(legs.unwrap_err(), Cause::Size);
    }

    #[test]
    fn only_a_base_layout_with_larger_files_overall_is_kept() {
        let room = |size: f32| Some((Vec2::ZERO, Vec2::splat(size)));
        let base = |larger: usize| -> Vec<_> {
            let samples = 0..END.div_ceil(SAMPLE);
            samples
                .map(|index| room(if index < larger { 0.1 } else { 1000.0 }))
                .collect()
        };
        let planned = |base: &[_]| plan(&FILES, &burst(), base, None, u128::MAX).0;
        assert_eq!(planned(&base(END)).unwrap_err(), Cause::Smaller);
        assert!(planned(&base(10)).is_ok());
        let mut unshown = base(60);
        unshown[..50].fill(None);
        assert!(planned(&unshown).is_ok());
    }

    #[test]
    fn a_move_shrinks_files_below_half_only_when_nothing_else_leads_out() {
        let file = |scale| {
            let cell = Cell {
                id: 0,
                parent: None,
                point: Vec2::ZERO,
                slots: Slots::listed(&[0]),
                offsets: Box::new([Vec2::ZERO]),
            };
            Pose::new([cell].into(), scale)
        };
        let target = plan(&FILES, &burst(), &[], None, u128::MAX).2;
        let from = file(0.1);
        let spans = Spans {
            target,
            leave: 0,
            start: 0,
            stop: END,
            held: target.glyph(&from),
        };
        let goals = [0.3, 0.2].map(|scale| Goal {
            glyph: target.glyph(&from) * scale * 10.0,
            pose: file(scale),
            trail: Trail::default(),
        });
        let chosen = |dips: [f32; 2], deep| {
            let way = |goal: &Goal| {
                let dip = dips[usize::from(goal.pose.scale < 0.25)];
                let stops = vec![from.clone(), file(0.1 * dip), goal.pose.clone()];
                Some(Route { stops, ticks: 100 })
            };
            let goals: Vec<_> = goals.iter().collect();
            let found = spans.choose(&goals, spans.hold(1.0), deep, way);
            found.map(|(_, _, pose)| pose.scale)
        };
        assert_eq!(chosen([0.9, 0.9], false), Some(0.3));
        assert_eq!(chosen([0.3, 0.9], true), Some(0.2));
        assert_eq!(chosen([0.3, 0.3], true), Some(0.3));
        assert_eq!(chosen([0.3, 0.3], false), None);
    }
}
