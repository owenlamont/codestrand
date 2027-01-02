//! Draws one repository's tree afresh as its history changes, and moves between drawings.
use super::{
    Cell, Pose, Room, Slots, Target, Vec2,
    flight::{self, Flight, Move},
    history::{Life, Roster},
    schedule::{Field, Resize},
    seats,
    track::{self, Leg, Mark, Track},
};
use crate::{
    layout::{
        Layout, Pace, Search,
        planner::{Arrangement, Branches, expired},
    },
    tile_planner::{Error, timing},
};
use num_traits::ToPrimitive;
use std::{
    collections::HashMap,
    ops::Range,
    sync::{PoisonError, RwLock},
    time::{Duration, Instant},
};

/// The most ticks before a change that a move for it lands or leaves.
const LEAD: usize = 240;
/// The share of the time limit that drawing takes, leaving the rest to the move.
const DRAWING: f32 = 0.7;
/// What a move costs, in seconds of files shown at a factor e below their best.
const PRICE: f64 = 2.0;
/// The room a directory takes in a tree, in file slots.
const SITE: f64 = 2.0;
/// The seconds the last drawing counts for after playback, which stays on its last frame.
const HELD: f64 = 10.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub(super) drawings: usize,
    pub(super) legs: usize,
    pub(super) merged: usize,
    /// Changes the time limit cut short.
    pub(super) timed: usize,
    /// The starts of the spans that show the drawing every search starts from, as nothing
    /// better was found in time.
    pub(super) plain: Vec<usize>,
    /// The longest move, in ticks.
    pub(super) longest: usize,
    /// The most time a change took to plan, with every span it took in.
    pub(super) slowest: Duration,
}

impl Stats {
    pub(super) fn include(&mut self, other: Self) {
        self.drawings += other.drawings;
        self.legs += other.legs;
        self.merged += other.merged;
        self.timed += other.timed;
        self.plain.extend(other.plain);
        self.longest = self.longest.max(other.longest);
        self.slowest = self.slowest.max(other.slowest);
    }
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "drawings={} legs={} merged={} time_limits={} unimproved={} \
             longest_ticks={} \
             slowest_change_s={:.2}",
            self.drawings,
            self.legs,
            self.merged,
            self.timed,
            self.plain.len(),
            self.longest,
            self.slowest.as_secs_f32(),
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct Planner<'a> {
    pub(super) layout: &'a Layout,
    pub(super) lives: &'a [Life],
    pub(super) tiles: &'a [Resize],
    pub(super) field: &'a Field,
    /// Fits a pose to a tile, whose own tile is not used.
    pub(super) target: Target,
    /// The first tick after playback.
    pub(super) end: usize,
    /// The tick from which nothing may move.
    pub(super) exit: usize,
    /// The time a change may take: its drawings, and the moves tried to them.
    pub(super) limit: Option<Duration>,
    pub(super) search: Search,
    /// The most memory the poses may keep.
    pub(super) bytes: u128,
    /// Held to read while a change shares the machine with those of other repositories.
    pub(super) others: Option<&'a RwLock<()>>,
}

/// The span of ticks one drawing stands for: up to `stop`, exclusive.
#[derive(Clone, Copy)]
struct Epoch {
    start: usize,
    stop: usize,
    /// The first tick the drawing need not hold.
    until: usize,
}

/// The poses so far, and the epochs they are for.
#[derive(Clone)]
struct Journey {
    track: Track,
    past: Vec<Entry>,
}

/// An epoch that has its drawing.
#[derive(Clone)]
struct Entry {
    start: usize,
    /// The track before it, for a later epoch to take it in.
    before: Option<Mark>,
    /// Whether its drawing is the one the search starts from.
    plain: bool,
}

/// A journey taken one change further.
struct Change {
    journey: Journey,
    merged: usize,
    /// Whether the time limit cut it short.
    timed: bool,
    took: Duration,
}

/// What an epoch must hold, and the tree it hangs on.
struct Scene {
    roster: Roster,
    children: Vec<Vec<usize>>,
    counts: Vec<usize>,
    target: Target,
}

impl Scene {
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

    /// `held` with only what this shows, if it holds all of that.
    fn kept(&self, held: &Pose) -> Option<Pose> {
        let cells: Option<Vec<_>> = self.cells(held).into_iter().collect();
        let cells = cells?;
        let offsets = cells.iter().zip(&self.roster.0).map(|(cell, (_, slots))| {
            slots.iter().map(|&slot| cell.offset(slot)).collect()
        });
        let offsets = offsets.collect::<Option<Vec<_>>>()?;
        Some(self.pose(cells.iter().map(|cell| cell.point), offsets, held.scale))
    }

    fn goal(&self, arrangement: Arrangement) -> Pose {
        let offsets = arrangement.slots.into_iter().map(Vec::into).collect();
        self.pose(arrangement.points.into_iter(), offsets, 1.0)
    }

    /// Gives each file of `pose` the place in its directory nearest to where `held` has it.
    fn seat(&self, pose: &mut Pose, held: &Pose, deadline: Option<Instant>) {
        let cells = pose.cells.iter_mut().zip(self.cells(held));
        for ((cell, before), (_, slots)) in cells.zip(&self.roster.0) {
            let known = slots.iter().map(|&slot| before?.offset(slot));
            let known: Vec<_> = known.collect();
            cell.offsets = seats::matched(&known, &cell.offsets, deadline);
        }
    }
}

impl Planner<'_> {
    /// The poses for all of playback. `done` hears how many more ticks have theirs.
    pub(super) fn plan(
        &self,
        stats: &mut Stats,
        done: impl Fn(usize),
    ) -> Result<Vec<Leg>, Error> {
        let files = self.lives.iter().filter(|life| life.slot.is_some());
        let born = files.map(|life| life.from).min();
        let Some(born) = born.filter(|&born| born < self.exit) else {
            return Ok(Vec::new());
        };
        if self.tiles.is_empty() {
            return Ok(Vec::new());
        }
        let share = || {
            let others = self.others?;
            Some(others.read().unwrap_or_else(PoisonError::into_inner))
        };
        // The first change pays for the choice of all of them.
        let (mut opens, mut spent) = {
            let _sharing = share();
            let started = Instant::now();
            (self.spans(born), started.elapsed())
        };
        opens.push(self.exit);
        let mut journey: Option<Journey> = None;
        for window in opens.windows(2) {
            let mut change = {
                let _sharing = share();
                self.change(journey.clone(), window, spent)
            };
            if change.timed
                && let Some(others) = self.others
            {
                // The others may have cost it the time, so it goes again without them.
                let _alone = others.write().unwrap_or_else(PoisonError::into_inner);
                change = self.change(journey, window, spent);
            }
            spent = Duration::ZERO;
            stats.merged += change.merged;
            stats.timed += usize::from(change.timed);
            stats.slowest = stats.slowest.max(change.took);
            journey = Some(change.journey);
            done(window[1] - window[0]);
            let retained = journey.as_ref().map_or(0, |journey| journey.track.bytes());
            if retained > self.bytes {
                return Err(Error::MemoryLimit {
                    source_tick: window[0],
                    retained,
                    limit: self.bytes,
                });
            }
        }
        let Journey { mut track, past } = journey.expect("an opening pose");
        track.rest(self.end);
        stats.drawings = past.len();
        let plain = past.iter().filter(|entry| entry.plain);
        stats.plain = plain.map(|entry| entry.start).collect();
        stats.legs = track.legs.len();
        let moves = track.legs.iter().filter(|leg| leg.flights.is_some());
        stats.longest = moves.map(|leg| leg.end - leg.start).max().unwrap_or(0);
        Ok(track.legs)
    }

    /// Takes `journey` through the change that opens `window`, with `spent` of its time
    /// gone.
    fn change(
        &self,
        mut journey: Option<Journey>,
        window: &[usize],
        spent: Duration,
    ) -> Change {
        let started = Instant::now();
        let deadline = self
            .limit
            .map(|limit| started + limit.saturating_sub(spent));
        let (mut cut, mut merged, mut from) = (false, 0, window[0]);
        // A move that does not fit in the time before a span takes the span before that
        // in, and so on back to the opening.
        while !self.enter(
            &mut journey,
            self.epoch(from, window[1]),
            deadline,
            &mut cut,
        ) {
            let mut before = journey.expect("the opening always fits");
            let last = before.past.pop().expect("an epoch before");
            merged += 1;
            from = last.start;
            journey = last.before.map(|mark| Journey {
                track: before.track.rewound(&mark),
                past: before.past,
            });
        }
        Change {
            journey: journey.expect("an opening pose"),
            merged,
            timed: cut || expired(deadline),
            took: spent + started.elapsed(),
        }
    }

    /// The most working memory planning takes, beside the poses it keeps: one batch of
    /// drawings, or the move that follows them.
    pub(super) fn scratch(&self) -> u128 {
        // An edge crosses at most 513 squares of each of two grids, and a file weighs
        // four places of a lattice in turn.
        const DIRECTORY: usize = 2 * 513 * size_of::<u32>() + 1_024;
        const FILE: usize = 256;
        let mut seats: Vec<_> = self.lives.iter().map(|l| (l.dir, l.slot)).collect();
        seats.sort_unstable();
        seats.dedup();
        let dirs = seats.iter().filter(|(_, slot)| slot.is_none()).count();
        let drawing = (1 << 20) + dirs * DIRECTORY + (seats.len() - dirs) * FILE;
        (self.search.batch() * drawing + flight::SCRATCH) as u128
    }

    fn epoch(&self, start: usize, stop: usize) -> Epoch {
        let until = if stop >= self.exit { self.end } else { stop };
        Epoch { start, stop, until }
    }

    fn scene(&self, epoch: Epoch) -> Scene {
        let roster = Roster::during(self.lives, epoch.start..=epoch.until - 1);
        let counts: Vec<_> = roster.0.iter().map(|(_, slots)| slots.len()).collect();
        let mut children = vec![Vec::new(); counts.len()];
        for (index, &(id, _)) in roster.0.iter().enumerate() {
            if let Some(parent) = self.layout.dir(id).parent {
                let parent = roster.0.binary_search_by_key(&parent, |row| row.0);
                children[parent.expect("a shown directory's parent")].push(index);
            }
        }
        Scene {
            roster,
            children,
            counts,
            target: Target {
                tile: self.tile(epoch),
                ..self.target
            },
        }
    }

    /// When a move leaves for a span that starts at `start`: to land by then, or if the
    /// tile changes there, when files lose the least size, but no later than `latest`. Tick
    /// by tick, it takes the first of `rooms` before `start` and the second from then on.
    fn depart(
        &self,
        start: usize,
        latest: usize,
        rooms: &[Vec<Room>; 2],
        way: &Move<'_>,
    ) -> usize {
        // Bounds the work on a slow change; at the usual speed every tick is tried.
        const TRIES: usize = 256;
        let ticks = rooms[0].len() - 1;
        let resize = self.tiles.windows(2).find(|pair| {
            pair[1].start <= start && start <= pair[1].tick + Pace::least()
        });
        let Some([before, after]) = resize else {
            return start.saturating_sub(ticks);
        };
        let sides = [before, after].map(|resize| (resize.tile.low, resize.tile.high));
        let first = after.start.saturating_sub(ticks);
        let every = (after.tick - first).div_ceil(TRIES).max(1);
        let targets: Vec<_> = (first..=after.tick + ticks)
            .step_by(every)
            .map(|tick| {
                // History can stand still while a tile changes.
                let changed = if tick < after.start {
                    0.0
                } else {
                    timing::progress(tick - after.start, after.tick - after.start)
                };
                let changed = flight::ease(changed);
                let (low, high) = track::between(sides[0], sides[1], changed);
                Target {
                    tile: super::Tile { low, high },
                    ..self.target
                }
            })
            .collect();
        let lost = |depart: usize| -> f32 {
            let each = targets.iter().enumerate().map(|(index, target)| {
                let tick = first + index * every;
                let gone = tick.saturating_sub(depart).min(ticks);
                let rooms = &rooms[usize::from(tick >= start)];
                let scale = way.scale(timing::progress(gone, ticks));
                -(scale * target.fit(rooms[gone])).ln()
            });
            each.sum()
        };
        let departs = (first..=after.tick.min(latest)).step_by(every);
        let least = departs.min_by(|&a, &b| lost(a).total_cmp(&lost(b)));
        least.expect("a tick to leave at")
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

    /// The ticks at which to have a new drawing: the split of the playback that loses the
    /// least size over time plus [`PRICE`] a move. A drawing seats all its span shows.
    fn spans(&self, born: usize) -> Vec<usize> {
        // Changes closer together than the shortest move share one drawing, and so many
        // rows bound the work.
        const ROWS: usize = 4_096;
        let apart = Pace::least().max((self.exit - born).div_ceil(ROWS));
        let mut changes: Vec<usize> = self
            .lives
            .iter()
            .flat_map(|life| [life.from, life.until.saturating_add(1)])
            .chain(self.tiles.iter().map(|resize| resize.tick))
            .filter(|&tick| tick > born && tick < self.exit)
            .collect();
        changes.sort_unstable();
        let mut ticks = vec![born];
        for tick in changes {
            if tick >= ticks[ticks.len() - 1] + apart {
                ticks.push(tick);
            }
        }
        let n = ticks.len();
        ticks.push(self.exit);
        let mut lives: Vec<_> = self
            .lives
            .iter()
            .map(|life| {
                let until = life.until.saturating_add(1).min(self.exit);
                (life.dir, life.slot, life.from.max(born), until)
            })
            .filter(|&(_, _, from, until)| until > from)
            .collect();
        lives.sort_unstable();
        let (mut comes, mut change) = (vec![0.0; n], vec![0.0; n + 1]);
        let mut last_child = 0;
        // What comes back takes no more room in a span that showed it before: by where it
        // last left, what came back by then.
        let mut again = vec![Vec::new(); n];
        let last = |until: usize| ticks.partition_point(|&tick| tick < until);
        for (i, &(dir, slot, from, until)) in lives.iter().enumerate() {
            let mut first = ticks.partition_point(|&tick| tick <= from) - 1;
            let stop = last(until);
            let room = if slot.is_some() { 1.0 } else { SITE };
            match i.checked_sub(1).map(|before| lives[before]) {
                Some((d, s, _, end)) if (d, s) == (dir, slot) => {
                    let left = last(end);
                    again[first].push((left, room));
                    // The previous stay can already cover the row of the return.
                    first = first.max(left);
                }
                _ => comes[first] += room,
            }
            change[first] += room;
            change[stop] -= room;
            if slot.is_none() && self.layout.dir(dir).parent.is_some() {
                last_child = last_child.max(stop);
            }
        }
        for back in &mut again {
            back.sort_unstable_by_key(|&(left, _)| left);
            let mut all = 0.0;
            for (_, room) in back {
                all += *room;
                *room = all;
            }
        }
        let live = change[..n].iter().scan(0.0, |now, x| {
            *now += x;
            Some(f64::max(*now, 1.0))
        });
        let live: Vec<f64> = live.collect();
        // Changes that share a row come at its start, so its last tile is the one it shows.
        let aspect = |&end: &usize| {
            let tile = self.tiles.partition_point(|resize| resize.tick < end);
            let target = Target {
                tile: self.tiles[tile.max(1) - 1].tile,
                ..self.target
            };
            f64::from(target.size().x / target.size().y).ln()
        };
        let aspect: Vec<f64> = ticks[1..].iter().map(aspect).collect();
        let mut seconds: Vec<f64> = ticks
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).to_f64().expect("ticks") / 60.0)
            .collect();
        let tail = if self.exit == self.end {
            seconds[n - 1] += HELD;
            last_child
        } else {
            // An archive fades away instead of holding its last drawing on screen.
            n
        };
        let more = |a: usize, b: usize| {
            let back = again[b].partition_point(|&(left, _)| left <= a);
            comes[b] + back.checked_sub(1).map_or(0.0, |k| again[b][k].1)
        };
        let starts = split(&seconds, &live, &aspect, tail, more);
        starts.into_iter().map(|k| ticks[k]).collect()
    }

    /// The ticks between which a move into `epoch` that starts by `begin` may go, after
    /// `track`: the room widens before anything leaves, and after it lands the room
    /// settles before that for the next one widens.
    fn gap(&self, track: &Track, epoch: Epoch, begin: usize) -> Range<usize> {
        let latest = epoch.stop.min(self.exit).saturating_sub(2 * track::ramp());
        begin.max(track.landed + track::ramp())..latest
    }

    /// Draws what `epoch` shows and moves there. False when no move is short enough. Sets
    /// `cut` when the time for a search in it runs out.
    fn enter(
        &self,
        journey: &mut Option<Journey>,
        epoch: Epoch,
        deadline: Option<Instant>,
        cut: &mut bool,
    ) -> bool {
        if let Some(Journey { track, .. }) = journey {
            let begin = epoch.start.saturating_sub(LEAD);
            // Not even the shortest move fits, so there is no use for a drawing.
            if self.gap(track, epoch, begin).len() < Pace::least() {
                return false;
            }
        }
        let scene = self.scene(epoch);
        let held = journey.as_ref().map(|journey| journey.track.pose.clone());
        let points = held.as_deref().map(|pose| -> Vec<_> {
            let place = |cell: Option<&Cell>| cell.map(|cell| cell.point / pose.scale);
            scene.cells(pose).into_iter().map(place).collect()
        });
        let now = Instant::now();
        let left = deadline.map(|end| end.saturating_duration_since(now));
        let branches = Branches {
            children: &scene.children,
            counts: &scene.counts,
            aspect: scene.aspect(),
            deadline: left.map(|left| now + left.mul_f32(DRAWING)),
            limit: self.limit,
            search: self.search.shared(
                self.field.attention(self.tiles, epoch.start..epoch.stop),
                scene.counts.len(),
                scene.counts.iter().sum(),
            ),
        };
        let points = points.filter(|points| points.iter().any(Option::is_some));
        let drawn = branches.drawn(points.as_deref());
        // One directory has nothing to search for.
        let searched = scene.counts.len() > 1;
        *cut |= searched && expired(branches.deadline);
        let goals = drawn.into_iter().map(|found| {
            let pose = scene.goal(found);
            (scene.target.glyph(&pose), pose)
        });
        let goals: Vec<_> = goals.collect();
        let best = goals.iter().map(|goal| goal.0).fold(0.0, f32::max);
        let plain = searched && goals.len() == 1;
        let Some((journey, held)) = journey.as_mut().zip(held) else {
            let largest = goals.into_iter().max_by(|a, b| a.0.total_cmp(&b.0));
            let (_, pose) = largest.expect("a drawing of any tree");
            *journey = Some(Journey {
                track: Track::new(self.target.pad, pose),
                past: vec![Entry {
                    start: epoch.start,
                    before: None,
                    plain,
                }],
            });
            return true;
        };
        // A smaller drawing is worth it where its files have less far to go.
        let lasts = (epoch.stop - epoch.start).to_f32().expect("ticks") / 60.0;
        let to = goals.iter().flat_map(|(glyph, pose)| {
            let to = held.matched(pose, scene.target);
            let over = to.turned_over();
            [to, over].map(|to| {
                let way = held.pace(&to).seconds(held.farthest(&to));
                (lasts * (best / glyph).ln() + way, to, plain)
            })
        });
        let kept = scene.kept(&held).map(|pose| {
            let loss = (best / scene.target.glyph(&pose)).ln();
            (lasts * loss, pose, false)
        });
        let to = to.chain(kept).min_by(|a, b| a.0.total_cmp(&b.0));
        let (_, mut to, plain) = to.expect("a drawing of any tree");
        scene.seat(&mut to, &held, deadline);
        let before = Some(journey.track.mark());
        let flies = self.fly(&mut journey.track, epoch, to, deadline, cut);
        if flies {
            journey.past.push(Entry {
                start: epoch.start,
                before,
                plain,
            });
        }
        flies
    }

    /// Moves from the last pose to `landing`, if that fits into `epoch`: early, among
    /// what goes before the epoch, or once that has gone, whichever covers fewer files.
    fn fly(
        &self,
        track: &mut Track,
        epoch: Epoch,
        landing: Pose,
        deadline: Option<Instant>,
        cut: &mut bool,
    ) -> bool {
        let early = epoch.start.saturating_sub(LEAD).max(track.landed);
        let gone = self.lives.iter().map(|life| life.until.saturating_add(1));
        let gone = gone
            .filter(|tick| (early..=epoch.start).contains(tick))
            .max();
        let begins: Vec<_> = gone.into_iter().chain([early]).collect();
        let mut left = begins.len().to_u32().expect("two ways");
        let trips = begins.into_iter().filter_map(|begin| {
            let now = Instant::now();
            let share = |end: Instant| now + end.saturating_duration_since(now) / left;
            let deadline = deadline.map(share);
            left -= 1;
            self.trip(track, epoch, &landing, begin, deadline, cut)
        });
        let Some(trip) = trips.min_by(|a, b| a.cost.total_cmp(&b.cost)) else {
            return false;
        };
        track.fly(trip.flights, trip.rooms, trip.ends, landing, trip.ticks);
        track.settle(epoch.stop.min(self.exit).saturating_sub(track::ramp()));
        true
    }

    /// The best way found from the last pose to `landing` that leaves at `begin` or later.
    fn trip(
        &self,
        track: &Track,
        epoch: Epoch,
        landing: &Pose,
        begin: usize,
        deadline: Option<Instant>,
        cut: &mut bool,
    ) -> Option<Trip> {
        let shown = Roster::during(self.lives, begin..=epoch.until - 1);
        let to = landing.carrying(&track.pose, &shown);
        let from = track.pose.joined(&to);
        let Range {
            start: earliest,
            end: latest,
        } = self.gap(track, epoch, begin);
        let mut spans = HashMap::<(usize, Option<usize>), (usize, usize)>::new();
        let shown = self.lives.iter();
        for life in shown.filter(|l| l.until >= begin && l.from < epoch.until) {
            let span = spans
                .entry((life.dir, life.slot))
                .or_insert((life.from, life.until));
            *span = (span.0.min(life.from), span.1.max(life.until));
        }
        let seated = |pose: &Pose, (id, slot): (usize, Option<usize>)| {
            let cell = pose.cell(id);
            cell.is_some_and(|c| slot.is_none_or(|slot| c.offset(slot).is_some()))
        };
        // What the last pose has no seat for must not come before the move leaves.
        let comes = spans
            .iter()
            .filter(|(seat, _)| !seated(&track.pose, **seat));
        let born = comes.map(|(_, span)| span.0).min().unwrap_or(usize::MAX);
        if born < earliest {
            return None;
        }
        // What `landing` has no seat for must have gone by the time the move lands.
        let goes = spans.iter().filter(|(seat, _)| !seated(landing, **seat));
        let clear = goes.map(|(_, span)| span.1.saturating_add(1)).max();
        let clear = clear.unwrap_or(0);
        if clear > latest {
            return None;
        }
        // The ticks after `depart` between which each file shows.
        let live = |depart: usize| -> Vec<Vec<[f32; 2]>> {
            let after =
                |tick: usize| tick.saturating_sub(depart).to_f32().expect("ticks");
            let file = |cell: &Cell, k: usize| {
                let span = spans.get(&(cell.id, Some(cell.slots.index(k))));
                span.map_or([f32::INFINITY; 2], |&(a, b)| {
                    [after(a), after(b.saturating_add(1))]
                })
            };
            let files = |cell: &Cell| {
                let files = 0..cell.offsets.len();
                files.map(|k| file(cell, k)).collect()
            };
            to.cells.iter().map(files).collect()
        };
        let way = Move {
            from: &from,
            to: &to,
            pad: self.target.pad,
        };
        // Half the time finds how long the move takes, and half its paths.
        let now = Instant::now();
        let half = deadline.map(|end| now + end.saturating_duration_since(now) / 2);
        let most = latest.saturating_sub(earliest);
        let planned = way.planned(&live(earliest), most, half);
        *cut |= expired(half);
        let (mut cost, mut flights, ticks) = planned?;
        let arrival = |i: usize, k: Option<usize>| {
            let cell = &to.cells[i];
            let slot = k.map(|k| cell.slots.index(k));
            spans.get(&(cell.id, slot)).map_or(0, |span| span.0)
        };
        // What shows before the span, and everything.
        let rooms = [epoch.start, usize::MAX].map(|end| {
            let arrives = |i, k| if arrival(i, k) < end { 0 } else { usize::MAX };
            way.rooms(&flights, ticks, arrives)
        });
        let depart = self.depart(epoch.start, born, &rooms, &way);
        let earliest_landing = clear.max(earliest + ticks);
        let depart = depart.max(earliest_landing - ticks).min(latest - ticks);
        if depart > earliest {
            // Leaving later changes who is shown on the way.
            (cost, flights) = way.over(ticks, &live(depart), deadline);
            *cut |= expired(deadline);
        }
        Some(Trip {
            cost,
            // Once it lands, the track holds room for all that the span shows.
            rooms: way.rooms(&flights, ticks, |i, k| {
                arrival(i, k).saturating_sub(depart).min(ticks)
            }),
            flights,
            ends: [from, to],
            ticks: depart..depart + ticks,
        })
    }
}

/// Where to start a new drawing among rows that last `seconds` and show `live` room
/// on a tile of shape `aspect`. A held ending with just the root starts at `tail`.
/// `more` gives the room row `b` adds to a drawing that starts at row `a`.
fn split(
    seconds: &[f64],
    live: &[f64],
    aspect: &[f64],
    tail: usize,
    more: impl Fn(usize, usize) -> f64,
) -> Vec<usize> {
    let n = seconds.len();
    let logged: Vec<f64> = live.iter().map(|x| x.ln()).collect();
    // After the last child leaves, a new drawing can use a grid with no separate site.
    let mut tree = logged.clone();
    for (row, log) in tree.iter_mut().enumerate().skip(tail) {
        *log = (live[row] - SITE).max(1.0).ln();
    }
    let mut best = vec![f64::INFINITY; n + 1];
    let mut from = vec![0; n + 1];
    best[0] = 0.0;
    for a in 0..n {
        let mut area = live[a];
        let demand = if a < tail { &tree } else { &logged };
        let (mut time, mut ideal, mut skew, mut square) = (0.0, 0.0, 0.0, 0.0);
        for b in a..n {
            if b > a {
                area += more(a, b);
            }
            let lasts = seconds[b];
            time += lasts;
            ideal += lasts * demand[b];
            skew += lasts * (aspect[b] - aspect[a]);
            square += lasts * (aspect[b] - aspect[a]).powi(2);
            let spread = (square * time - skew * skew).max(0.0).sqrt();
            let loss = f64::midpoint(time * area.ln() - ideal, spread);
            let total = best[a] + loss + PRICE;
            if total < best[b + 1] {
                best[b + 1] = total;
                from[b + 1] = a;
            }
            // A split here is no worse for any longer span.
            if best[a] + loss > best[b + 1] + PRICE {
                break;
            }
        }
    }
    let starts = std::iter::successors(Some(from[n]), |&k| (k > 0).then(|| from[k]));
    let mut starts: Vec<_> = starts.collect();
    starts.reverse();
    starts
}

/// One way to make a move.
struct Trip {
    /// How long files cover each other, in seconds.
    cost: f32,
    flights: Vec<Flight>,
    rooms: Vec<Room>,
    ends: [Pose; 2],
    ticks: Range<usize>,
}

#[cfg(test)]
impl Pose {
    /// The poses a settled layout rests in on each of two tiles in turn.
    pub(in crate::layout::packing) fn resting_on(
        layout: &Layout,
        tiles: [super::Tile; 2],
    ) -> [super::Arc<Self>; 2] {
        const TURN: usize = 2_000;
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
        let tiles = [0, TURN].map(|tick| Resize {
            start: tick,
            tick,
            tile: tiles[usize::from(tick > 0)],
        });
        let planner = Planner {
            layout,
            lives: &lives,
            tiles: &tiles,
            field: &Field::new(&[(&tiles, 2 * TURN)], 2 * TURN),
            target: Target::new(tiles[0].tile, false, geometry, geometry.file_max.y),
            end: 2 * TURN,
            exit: 2 * TURN,
            limit: None,
            search: Search::default(),
            bytes: u128::MAX,
            others: None,
        };
        let legs = planner.plan(&mut Stats::default(), |_| ());
        let legs = legs.expect("a settled layout");
        [&legs[0], &legs[legs.len() - 1]].map(|leg| leg.to.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::NODE_RADIUS;

    const END: usize = 8_000;

    fn life(dir: usize, slot: Option<usize>, from: usize, until: usize) -> Life {
        Life {
            dir,
            slot,
            from,
            until,
        }
    }

    fn seats(pose: &Pose, shown: &Roster) -> bool {
        shown.0.iter().all(|(dir, slots)| {
            let cell = pose.cell(*dir);
            cell.is_some_and(|cell| slots.iter().all(|&s| cell.offset(s).is_some()))
        })
    }

    /// Whether no two files of a directory that `leg` finds there would have a shorter way
    /// with each other's seat.
    fn goes_straight(leg: &Leg, lives: &[Life]) -> bool {
        let there = Roster::during(lives, leg.start..=leg.start);
        leg.from.cells.iter().all(|from| {
            let Some(to) = leg.to.cell(from.id) else {
                return true;
            };
            let slots = there.0.iter().filter(|(id, _)| *id == from.id);
            let ways = slots
                .flat_map(|(_, slots)| slots)
                .filter_map(|&slot| Some((from.offset(slot)?, to.offset(slot)?)));
            let ways: Vec<(Vec2, Vec2)> = ways.collect();
            ways.iter().enumerate().all(|(i, (a, to_a))| {
                ways[i + 1..].iter().all(|(b, to_b)| {
                    let crossed = a.distance_squared(*to_b) + b.distance_squared(*to_a);
                    let own = a.distance_squared(*to_a) + b.distance_squared(*to_b);
                    own <= crossed + 1e-3
                })
            })
        })
    }

    /// The legs for `lives` of the directories that hold `files` on one small tile.
    fn plan(
        files: &[&str],
        lives: &[Life],
        limit: Option<Duration>,
        bytes: u128,
    ) -> (Result<Vec<Leg>, Error>, Stats, Target) {
        let tile = resize(0, 0, Vec2::new(2.0, 1.0));
        plan_on(&[tile], files, lives, limit, bytes)
    }

    fn resize(start: usize, tick: usize, high: Vec2) -> Resize {
        let low = Vec2::ZERO;
        let tile = super::super::Tile { low, high };
        Resize { start, tick, tile }
    }

    /// The same on a tile that changes.
    fn plan_on(
        tiles: &[Resize],
        files: &[&str],
        lives: &[Life],
        limit: Option<Duration>,
        bytes: u128,
    ) -> (Result<Vec<Leg>, Error>, Stats, Target) {
        plan_until(tiles, files, lives, limit, bytes, END)
    }

    fn plan_until(
        tiles: &[Resize],
        files: &[&str],
        lives: &[Life],
        limit: Option<Duration>,
        bytes: u128,
        exit: usize,
    ) -> (Result<Vec<Leg>, Error>, Stats, Target) {
        let geometry = crate::theme::Theme::neon().geometry();
        let target = Target::new(tiles[0].tile, false, geometry, geometry.file_max.y);
        let planner = Planner {
            layout: &Layout::planned_paths(files, 0),
            lives,
            tiles,
            field: &Field::new(&[(tiles, exit)], END),
            target,
            end: END,
            exit,
            limit,
            search: Search::default(),
            bytes,
            others: None,
        };
        let mut stats = Stats::default();
        let legs = planner.plan(&mut stats, |_| ());
        if let Ok(legs) = &legs {
            assert_eq!((legs[0].start, legs[legs.len() - 1].end), (0, END));
            for pair in legs.windows(2) {
                assert_eq!(pair[0].end, pair[1].start);
            }
            for leg in legs {
                let shown = Roster::during(lives, leg.start..=leg.end - 1);
                assert!(seats(&leg.from, &shown) && seats(&leg.to, &shown));
                assert!(
                    limit.is_some() || goes_straight(leg, lives),
                    "{}",
                    leg.start
                );
            }
        }
        (legs, stats, target)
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
        let (legs, _, target) = plan(&files, &lives, None, u128::MAX);
        let legs = legs.unwrap();
        let last = &legs[legs.len() - 1].to;
        assert_eq!(last.cells[0].slots, Slots::listed(&kept));
        let sizes = [&legs[0].from, last].map(|pose| target.glyph(pose));
        assert!(sizes[1] > 2.0 * sizes[0], "{sizes:?}");
    }

    #[test]
    fn the_root_can_wait_for_a_child_without_moving() {
        let lives = [
            life(0, None, 0, END),
            life(0, Some(0), 0, END),
            life(1, None, 240, END),
            life(1, Some(0), 240, END),
        ];
        let (_, stats, _) = plan(&["r", "a/f"], &lives, None, u128::MAX);
        assert_eq!(stats.drawings, 1);
    }

    #[test]
    fn a_child_that_returns_soon_keeps_its_place() {
        let lives = [
            life(0, None, 0, END),
            life(0, Some(0), 0, END),
            life(1, None, 0, 999),
            life(1, Some(0), 0, 999),
            life(1, None, 1_480, END),
            life(1, Some(0), 1_480, END),
        ];
        let (_, stats, _) = plan(&["r", "a/f"], &lives, None, u128::MAX);
        assert_eq!(stats.drawings, 1);
    }

    #[test]
    fn a_root_about_to_be_archived_keeps_its_drawing() {
        let tiles = [resize(0, 0, Vec2::new(2.0, 1.0))];
        let lives = [
            life(0, None, 0, END),
            life(0, Some(0), 0, END),
            life(1, None, 0, 999),
            life(1, Some(0), 0, 999),
        ];
        let (_, stats, _) =
            plan_until(&tiles, &["r", "a/f"], &lives, None, u128::MAX, 1_240);
        assert_eq!(stats.drawings, 1);
    }

    #[test]
    fn refilling_a_slot_does_not_hide_the_room_a_new_file_needs() {
        let lives = [
            life(0, None, 0, END),
            life(0, Some(0), 0, END),
            life(0, Some(1), 0, 1_502),
            life(0, Some(1), 1_504, END),
            life(0, Some(2), 1_500, END),
        ];
        let (_, stats, _) = plan(&["a", "b", "c"], &lives, None, u128::MAX);
        assert_eq!(stats.drawings, 2);
    }

    const FILES: [&str; 8] = [
        "r", "a/f", "b/f", "c/f", "a/d/f", "a/d/e/f", "a/d/g/f", "b/h/f",
    ];

    /// The tree of [`FILES`], whose nested directories arrive at tick `at`.
    fn burst(at: usize) -> Vec<Life> {
        let layout = Layout::planned_paths(&FILES, 0);
        let rows = layout.dirs.iter().enumerate().flat_map(|(id, dir)| {
            let from = if dir.depth > 1 { at } else { 0 };
            [life(id, None, from, END), life(id, Some(0), from, END)]
        });
        rows.collect()
    }

    #[test]
    fn a_burst_that_leaves_no_time_to_move_is_there_from_the_opening() {
        let (legs, stats, _) = plan(&FILES, &burst(15), None, u128::MAX);
        assert_eq!((stats.drawings, stats.merged), (1, 0));
        assert_eq!(legs.unwrap().len(), 1);
    }

    #[test]
    fn a_plan_with_no_time_left_still_shows_every_file() {
        let smallest = |limit| {
            let (legs, stats, target) = plan(&FILES, &burst(700), limit, u128::MAX);
            let glyphs = legs.unwrap().into_iter().map(|leg| target.glyph(&leg.to));
            (glyphs.fold(f32::INFINITY, f32::min), stats)
        };
        let (free, stats) = smallest(None);
        assert_eq!(stats.timed, 0);
        assert_eq!(stats.plain.len(), 0);
        let (hurried, stats) = smallest(Some(Duration::ZERO));
        assert!(stats.timed > 0);
        assert_eq!(stats.plain, [0, 700]);
        assert!(0.0 < hurried && hurried < free, "{hurried} against {free}");
    }

    #[test]
    fn a_change_whose_time_other_work_took_still_gets_a_drawing() {
        let tiles = [resize(0, 0, Vec2::new(2.0, 1.0))];
        let geometry = crate::theme::Theme::neon().geometry();
        let limit = Duration::from_secs(1);
        let planner = Planner {
            layout: &Layout::planned_paths(&FILES, 0),
            lives: &burst(0),
            tiles: &tiles,
            field: &Field::new(&[(&tiles, END)], END),
            target: Target::new(tiles[0].tile, false, geometry, geometry.file_max.y),
            end: END,
            exit: END,
            limit: Some(limit),
            search: Search::default(),
            bytes: u128::MAX,
            others: None,
        };
        let change = planner.change(None, &[0, END], limit);
        assert!(change.timed);
        assert!(!change.journey.past[0].plain);
    }

    #[test]
    fn a_search_that_stops_for_the_move_counts_as_cut_short() {
        let files: Vec<_> = (0..400).map(|i| format!("{}/{i}/f", i % 20)).collect();
        let files: Vec<_> = files.iter().map(String::as_str).collect();
        let layout = Layout::planned_paths(&files, 0);
        let slots = |id: usize| (layout.dirs[id].depth == 2).then_some(Some(0));
        let lives: Vec<_> = (0..layout.dirs.len())
            .flat_map(|id| std::iter::once(None).chain(slots(id)).map(move |s| (id, s)))
            .map(|(id, slot)| life(id, slot, 0, END))
            .collect();
        let limit = Duration::from_millis(100);
        let (_, stats, _) = plan(&files, &lives, Some(limit), u128::MAX);
        assert_eq!(stats.timed, 1, "{stats}");
    }

    #[test]
    fn files_go_straight_to_a_drawing_that_is_turned_over() {
        let mut lives = vec![life(0, None, 0, END), life(0, Some(0), 0, END)];
        for (dir, files, from) in [(1, 6, 0), (2, 12, 2_000)] {
            let rows = std::iter::once(None).chain((0..files).map(Some));
            lives.extend(rows.map(|slot| life(dir, slot, from, END)));
        }
        let (legs, ..) = plan(&["r", "a/f", "b/f"], &lives, None, u128::MAX);
        assert!(legs.unwrap().iter().any(|leg| leg.flights.is_some()));
    }

    #[test]
    fn a_tile_that_grows_a_little_just_before_the_end_gets_a_new_drawing() {
        let tiles = [
            resize(0, 0, Vec2::new(2.0, 0.5)),
            resize(END - 240, END - 180, Vec2::new(2.0, 0.6)),
        ];
        let (_, stats, _) = plan_on(&tiles, &FILES, &burst(0), None, u128::MAX);
        assert_eq!(stats.drawings, 2);
    }

    #[test]
    fn a_long_tile_change_takes_little_time_to_plan() {
        let tiles = [
            resize(0, 0, Vec2::new(2.0, 0.5)),
            resize(500, 7_500, Vec2::new(0.5, 2.0)),
        ];
        let started = Instant::now();
        let (legs, ..) = plan_on(&tiles, &FILES, &burst(0), None, u128::MAX);
        assert!(legs.unwrap().iter().any(|leg| leg.flights.is_some()));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    proptest::proptest! {
        #![proptest_config(crate::tile_planner::property_config(24))]
        /// Files shrink on the way into a new shape, but leaving at any other time would
        /// not save them as much as two ticks at a factor e larger: a move of over 256
        /// ticks is timed on every second one.
        #[test]
        fn a_move_into_a_new_shape_leaves_when_it_loses_the_least_size(
            parents in proptest::collection::vec(0_usize..8, 1..12),
            shapes in proptest::array::uniform2((0.5_f32..2.0, 0.5_f32..2.0)),
            lasts in 16_usize..=60,
        ) {
            let mut dirs = vec![String::new()];
            for (k, parent) in parents.iter().enumerate() {
                dirs.push(format!("{}d{k}/", dirs[parent % dirs.len()]));
            }
            let paths: Vec<_> = dirs.iter().map(|dir| format!("{dir}f")).collect();
            let paths: Vec<_> = paths.iter().map(String::as_str).collect();
            let lives: Vec<_> = (0..dirs.len())
                .flat_map(|dir| {
                    let slots = (0..=dir % 4).map(Some);
                    let seats = std::iter::once(None).chain(slots);
                    seats.map(move |slot| life(dir, slot, 0, END))
                })
                .collect();
            let [before, after] = shapes.map(Vec2::from);
            let tiles =
                [resize(0, 0, before), resize(3_000, 3_000 + lasts, after)];
            let (legs, _, target) = plan_on(&tiles, &paths, &lives, None, u128::MAX);
            let legs = legs.unwrap();
            let leaves = legs.iter().find(|leg| leg.flights.is_some());
            proptest::prop_assume!(leaves.is_some());
            let Range { start, end } = leaves.map(|leg| leg.start..leg.end).unwrap();
            let lost = |later: isize| -> f32 {
                let size = |tick: usize| {
                    let changed = tick.saturating_sub(3_000).min(lasts);
                    let changed = flight::ease(timing::progress(changed, lasts));
                    let high = before.lerp(after, changed);
                    let tile = resize(0, 0, high).tile;
                    let tick = tick.checked_add_signed(-later).unwrap();
                    let leg = legs.iter().find(|leg| tick < leg.end).unwrap();
                    let eased = flight::ease(leg.progress(tick));
                    let scale = leg.from.scale + (leg.to.scale - leg.from.scale) * eased;
                    Target { tile, ..target }.fit(leg.room(tick)) * scale
                };
                (2_600..3_500).map(|tick| -size(tick).ln()).sum()
            };
            let own = lost(0);
            // From landing as the tile starts to change to leaving once it has.
            for depart in 3_000 - (end - start)..=3_000 + lasts {
                let other = lost(depart.checked_signed_diff(start).unwrap());
                proptest::prop_assert!(own <= other + 2.0, "{own}, {other} at {depart}");
            }
        }
    }

    #[test]
    fn a_tile_that_changes_twice_in_a_moment_gets_a_drawing_for_what_it_becomes() {
        let tiles = [
            resize(0, 0, Vec2::new(2.0, 1.0)),
            resize(2_000, 2_000, Vec2::new(2.0, 1.01)),
            resize(2_000, 2_006, Vec2::new(0.5, 2.0)),
        ];
        let (_, stats, _) = plan_on(&tiles, &FILES, &burst(0), None, u128::MAX);
        assert_eq!(stats.drawings, 2);
    }

    #[test]
    fn a_file_keeps_its_seat_until_it_has_gone_as_the_tile_changes() {
        let tiles = [
            resize(0, 0, Vec2::new(2.0, 0.5)),
            resize(1_000, 1_240, Vec2::new(0.5, 2.0)),
        ];
        // Two bursts close together leave little time to move once the first files go.
        for gone in (1_180..1_240).step_by(10) {
            let mut lives = burst(1_240);
            for id in [1, 2, 3] {
                lives.extend((1..4).map(|k| life(id, Some(k), 0, gone)));
                lives.extend((4..20).map(|k| life(id, Some(k), 1_240, END)));
                lives.extend((20..300).map(|k| life(id, Some(k), 1_350, END)));
            }
            let (legs, _, _) = plan_on(&tiles, &FILES, &lives, None, u128::MAX);
            let landed = legs.unwrap().iter().any(|leg| leg.flights.is_some());
            assert!(landed, "no move with files gone at {gone}");
        }
    }

    #[test]
    fn what_arrives_as_the_tile_changes_has_its_seat_from_then_on() {
        let tiles = [
            resize(0, 0, Vec2::new(2.0, 1.0)),
            resize(1_000, 1_060, Vec2::new(2.2, 1.1)),
        ];
        for at in (1_000..1_060).step_by(10) {
            let (legs, _, _) = plan_on(&tiles, &FILES, &burst(at), None, u128::MAX);
            let moves = legs.unwrap().iter().any(|leg| leg.flights.is_some());
            assert!(moves, "no move for arrivals at {at}");
        }
    }

    #[test]
    fn everything_stays_in_its_room_on_the_way_into_a_growing_tile() {
        let sizes = [Vec2::new(2.0, 0.3), Vec2::new(2.0, 1.5)];
        let tiles = [resize(0, 0, sizes[0]), resize(3_000, 3_060, sizes[1])];
        let mut layout = Layout::planned_paths(&FILES, 0);
        for path in FILES {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        let depths: Vec<_> = layout.dirs().map(|(_, dir)| dir.depth).collect();
        // Files that arrive just before the tile grows, and then only the tile.
        for arrival in [2_990, 0] {
            let (legs, _, target) =
                plan_on(&tiles, &FILES, &burst(arrival), None, u128::MAX);
            let legs = legs.unwrap();
            assert!(legs.iter().any(|leg| leg.flights.is_some()));
            for tick in 2_600..3_400 {
                let leg = legs.iter().find(|leg| tick < leg.end).unwrap();
                let shown = |dir: usize| arrival <= tick || depths[dir] < 2;
                layout.restore_refits();
                leg.apply(&mut layout, tick, true);
                let (low, high) = leg.room(tick);
                let holds = |p: Vec2, pad: Vec2| {
                    (p - pad).cmpge(low - 1e-4).all()
                        && (p + pad).cmple(high + 1e-4).all()
                };
                for (id, dir) in layout.dirs().filter(|&(id, _)| shown(id)) {
                    let radius = Vec2::splat(NODE_RADIUS * dir.file_scale);
                    assert!(holds(dir.position, radius), "directory {id} at {tick}");
                }
                for (id, file) in layout.files().filter(|(_, file)| shown(file.dir)) {
                    let pad = target.pad * layout.dir(file.dir).file_scale;
                    assert!(holds(file.position, pad), "file {id} at {tick}");
                }
            }
        }
    }

    #[test]
    fn poses_past_the_memory_limit_stop_planning() {
        let (legs, ..) = plan(&FILES, &burst(700), None, 0);
        assert!(matches!(legs, Err(Error::MemoryLimit { limit: 0, .. })));
    }

    #[test]
    fn a_plan_is_the_same_on_any_number_of_threads() {
        let files: Vec<_> = (0..40)
            .map(|i| format!("{}/{}/{i}", i % 5, i % 3))
            .collect();
        let files: Vec<_> = files.iter().map(String::as_str).collect();
        let layout = Layout::planned_paths(&files, 0);
        let lives: Vec<_> = layout
            .dirs
            .iter()
            .enumerate()
            .flat_map(|(id, dir)| {
                let slots = if dir.depth == 2 { 2 + id % 2 } else { 0 };
                let slots = (0..slots).map(move |k| {
                    let from = (id + k) % 3 * 1_500;
                    life(id, Some(k), from, END)
                });
                std::iter::once(life(id, None, 0, END)).chain(slots)
            })
            .collect();
        let planned = |threads: usize| {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads);
            let run = || plan(&files, &lives, None, u128::MAX).0.unwrap();
            format!("{:?}", pool.build().unwrap().install(run))
        };
        let alone = planned(1);
        assert!(alone.contains("flights: Some"), "nothing moves");
        // No count of threads stands for every core.
        for threads in [4, 0] {
            assert!(alone == planned(threads), "{threads} threads differ");
        }
    }

    /// ruff as it stood on 2025-03-20: no fixed speed in a drawing's own units let it move.
    #[test]
    fn a_large_repository_opened_late_can_move() {
        let files: Vec<_> = (1..=745).map(|i| format!("{}/{i}/f", i % 27)).collect();
        let files: Vec<_> = files.iter().map(String::as_str).collect();
        let layout = Layout::planned_paths(&files, 0);
        let lives: Vec<_> = (0..layout.dirs.len())
            .flat_map(|id| {
                let late = layout.dirs[id].depth == 2 && id % 5 == 0;
                let from = if late { 3_400 } else { 0 };
                let slots = if layout.dirs[id].depth == 2 { 12 } else { 0 };
                let slots = (0..slots).map(move |k| life(id, Some(k), from, END));
                std::iter::once(life(id, None, from, END)).chain(slots)
            })
            .collect();
        let limit = Some(Duration::from_secs(1));
        let (_, stats, _) = plan(&files, &lives, limit, u128::MAX);
        assert_eq!((stats.drawings, stats.merged), (2, 0));
        assert!(stats.longest < 400, "{stats}");
    }

    #[test]
    fn a_plan_of_a_large_tree_ends_soon_after_its_time() {
        let files: Vec<_> = (0..5_000).map(|i| format!("{i}/f")).collect();
        let files: Vec<_> = files.iter().map(String::as_str).collect();
        let lives: Vec<_> = (0..=files.len())
            .flat_map(|id| {
                let from = if id % 3 == 1 { 3_000 } else { 0 };
                [life(id, None, from, END), life(id, Some(0), from, END)]
            })
            .collect();
        let started = Instant::now();
        let limit = Duration::from_secs(1);
        let (legs, stats, _) = plan(&files, &lives, Some(limit), u128::MAX);
        let moves = legs
            .unwrap()
            .iter()
            .filter(|leg| leg.flights.is_some())
            .count();
        assert_eq!((stats.drawings, moves), (2, 1));
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
