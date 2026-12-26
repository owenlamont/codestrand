//! One repository's poses over the whole playback.
use super::{
    Arc, Pose, Room, Vec2,
    flight::{self, Flight},
};
use crate::layout::{Layout, Pace};
use std::ops::Range;

/// A move between two poses, or a rest in one, over everything shown meanwhile.
#[derive(Clone, Debug)]
pub(super) struct Leg {
    pub(super) start: usize,
    /// Exclusive: the tick it lands, which the next leg shows.
    pub(super) end: usize,
    pub(super) from: Arc<Pose>,
    pub(super) to: Arc<Pose>,
    /// The room the repository takes at each end, which outlasts what is shown.
    pub(super) bounds: [Room; 2],
    /// How each directory travels, or none where all go together.
    pub(super) flights: Option<Arc<[Flight]>>,
}

impl Leg {
    /// How fast anything may go during it.
    #[cfg(test)]
    pub(super) fn pace(&self) -> Pace {
        self.from.pace(&self.to)
    }

    pub(super) fn progress(&self, tick: usize) -> f32 {
        crate::tile_planner::timing::progress(tick - self.start, self.end - self.start)
    }

    pub(super) fn apply(&self, layout: &mut Layout, tick: usize, files: bool) {
        self.from.show_between(
            &self.to,
            self.flights.as_deref(),
            self.progress(tick),
            files,
            layout,
        );
    }

    fn eased(&self, tick: usize) -> f32 {
        flight::ease(self.progress(tick))
    }

    /// The room at `tick`, eased like the move.
    pub(super) fn room(&self, tick: usize) -> Room {
        let eased = self.eased(tick);
        let [(low, high), (next_low, next_high)] = self.bounds;
        (low.lerp(next_low, eased), high.lerp(next_high, eased))
    }

    pub(super) fn total(legs: &[Self]) -> u128 {
        let mut last = std::ptr::null();
        let mut poses = 0;
        // Neighbouring legs share the pose between them.
        for pose in legs.iter().flat_map(|leg| [&leg.from, &leg.to]) {
            if !std::ptr::eq(last, Arc::as_ptr(pose)) {
                last = Arc::as_ptr(pose);
                poses += pose.bytes();
            }
        }
        let flights = legs.iter().filter_map(|leg| leg.flights.as_deref());
        let flights = flights.map(size_of_val).sum::<usize>();
        poses + (size_of_val(legs) + flights) as u128
    }
}

/// Poses under construction. Every leg leaves from the exact pose the last reached.
pub(super) struct Track {
    pad: Vec2,
    pub(super) legs: Vec<Leg>,
    /// Holds everything shown from its landing until the next leg lands.
    pub(super) pose: Arc<Pose>,
    pub(super) landed: usize,
    /// The bounds shown when the last leg ends.
    room: Room,
}

/// How far a [`Track`] had come, to drop what followed.
pub(super) struct Mark {
    legs: usize,
    pose: Arc<Pose>,
    landed: usize,
    room: Room,
}

impl Track {
    pub(super) fn new(pad: Vec2, pose: Pose) -> Self {
        Self {
            pad,
            legs: Vec::new(),
            room: pose.outline(pad),
            pose: Arc::new(pose),
            landed: 0,
        }
    }

    pub(super) fn mark(&self) -> Mark {
        Mark {
            legs: self.legs.len(),
            pose: self.pose.clone(),
            landed: self.landed,
            room: self.room,
        }
    }

    /// This track as it stood at `mark`.
    pub(super) fn rewound(&self, mark: &Mark) -> Self {
        Self {
            legs: self.legs[..mark.legs].to_vec(),
            pose: mark.pose.clone(),
            landed: mark.landed,
            room: mark.room,
            ..*self
        }
    }

    pub(super) fn bytes(&self) -> u128 {
        Leg::total(&self.legs)
    }

    /// Flies from `from` to `to` during `ticks`, and goes on from `landing`: the same
    /// without what has gone by then. `from` stands where the current pose does, with
    /// others beside it. [`ramp`] ticks before it departs, the track widens to `room`.
    pub(super) fn fly(
        &mut self,
        flights: Vec<Flight>,
        room: Room,
        [from, to]: [Pose; 2],
        landing: Pose,
        ticks: Range<usize>,
    ) {
        self.rest(ticks.start - ramp());
        let room = (room.0.min(self.room.0), room.1.max(self.room.1));
        self.push(self.pose.clone(), self.pose.clone(), ticks.start, room);
        self.push(Arc::new(from), Arc::new(to), ticks.end, room);
        let leg = self.legs.last_mut().expect("a flight");
        leg.flights = Some(flights.into());
        self.pose = Arc::new(landing);
    }

    /// Gives up the room that nothing in the current pose needs, and then brings an
    /// enlarged pose back to its own size, which looks still on the tile and leaves less
    /// way for the next move: each if it ends before `stop`.
    pub(super) fn settle(&mut self, stop: usize) {
        let room = self.pose.outline(self.pad);
        let end = self.landed + ramp();
        if room != self.room && end < stop {
            self.push(self.pose.clone(), self.pose.clone(), end, room);
        }
        let factor = self.pose.scale.recip();
        if factor >= 1.0 {
            return;
        }
        let small = Arc::new(self.pose.resized(factor));
        let end = self.landed + self.pose.pace(&small).ticks(self.pose.widest(&small));
        if end < stop {
            let room = (self.room.0 * factor, self.room.1 * factor);
            self.push(self.pose.clone(), small.clone(), end, room);
            self.pose = small;
        }
    }

    /// Holds the current pose until `end`.
    pub(super) fn rest(&mut self, end: usize) {
        self.push(self.pose.clone(), self.pose.clone(), end, self.room);
    }

    fn push(&mut self, from: Arc<Pose>, to: Arc<Pose>, end: usize, room: Room) {
        if end > self.landed {
            self.legs.push(Leg {
                start: self.landed,
                end,
                from,
                to,
                bounds: [self.room, room],
                flights: None,
            });
            self.landed = end;
            self.room = room;
        }
    }
}

/// The ticks that ease a repository's room when nothing in it moves.
pub(super) fn ramp() -> usize {
    Pace::least()
}

#[cfg(test)]
mod tests {
    use super::super::{
        Cell, Slots,
        flight::{Move, straight},
    };
    use super::*;

    fn cell(id: usize, parent: Option<usize>, x: f32, offsets: &[Vec2]) -> Cell {
        Cell {
            id,
            parent,
            point: Vec2::new(x, 0.0),
            slots: Slots::default(),
            offsets: offsets.into(),
        }
    }

    fn row(count: usize) -> Vec<Vec2> {
        std::iter::successors(Some(Vec2::ZERO), |p| Some(p + Vec2::X * 0.69))
            .take(count)
            .collect()
    }

    fn column(count: usize) -> Vec<Vec2> {
        row(count).into_iter().map(Vec2::perp).collect()
    }

    fn holds(files: &[&str]) -> Layout {
        let mut layout = Layout::planned_paths(files, 0);
        for path in files {
            layout.add(path, 0.0, 0);
        }
        layout.settle(1, 1.0 / 60.0);
        layout
    }

    const DEPART: usize = 20;

    fn moved(from: &Pose, to: &Pose) -> Vec<Leg> {
        let ticks = from.pace(to).ticks(from.widest(to));
        assert!(DEPART + ticks < 200);
        let mut track = Track::new(Vec2::ZERO, from.clone());
        let way = Move {
            from,
            to,
            pad: Vec2::ZERO,
        };
        let flights = straight(from, to);
        let room = way.room(&flights, ticks);
        let ends = [from.clone(), to.clone()];
        track.fly(flights, room, ends, to.clone(), DEPART..DEPART + ticks);
        track.rest(400);
        track.legs
    }

    /// Plays `legs`, checking each tick's step, and calls `change` before each tick.
    fn play(
        layout: &mut Layout,
        legs: &[Leg],
        mut change: impl FnMut(&mut Layout, usize),
    ) {
        for pair in legs.windows(2) {
            assert_eq!(pair[0].bounds[1], pair[1].bounds[0], "the room jumps");
        }
        let mut before: Vec<(u64, Vec2)> = Vec::new();
        for tick in 0..400 {
            layout.restore_refits();
            change(layout, tick);
            let leg = legs.iter().find(|leg| tick < leg.end).expect("covered");
            assert!(leg.start <= tick);
            leg.apply(layout, tick, true);
            for (id, position) in before {
                let Some(file) = layout.file(id) else {
                    continue;
                };
                assert!(
                    position.distance(file.position) <= leg.pace().step(),
                    "file {id} jumped at tick {tick}"
                );
            }
            before = layout.files().map(|(id, f)| (id, f.position)).collect();
        }
    }

    #[test]
    fn a_file_that_lands_during_a_leg_rides_it() {
        let pose = |x: f32| {
            let offsets = [Vec2::ZERO, Vec2::new(x, 0.7)];
            Pose::new([cell(0, None, 0.0, &offsets)].into(), 1.0)
        };
        let mut layout = Layout::planned_paths(&["a", "late"], 0);
        layout.add("a", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        play(
            &mut layout,
            &moved(&pose(0.0), &pose(4.0)),
            |layout, tick| {
                if tick == DEPART + 5 {
                    layout.add("late", 0.0, 0);
                }
            },
        );
    }

    #[test]
    fn a_directory_follows_its_leg_to_the_tick_that_releases_it() {
        let pose = |x| {
            Pose::new(
                [cell(0, None, 0.0, &[]), cell(1, Some(0), x, &row(1))].into(),
                1.0,
            )
        };
        let mut layout = holds(&["old/a"]);
        let legs = moved(&pose(3.0), &pose(6.0));
        let mut last = layout.dir(1).position;
        for tick in 0..=DEPART + 5 {
            layout.restore_refits();
            if tick == DEPART + 5 {
                let id = layout.file_identity("old/a").unwrap();
                layout.follow_releases(
                    vec![
                        (0, crate::layout::Release::File(id)),
                        (0, crate::layout::Release::Dir(1)),
                    ]
                    .into(),
                );
                layout.release_through(0);
                assert!(!layout.dir(1).live);
            }
            let leg = legs.iter().find(|leg| tick < leg.end).unwrap();
            leg.apply(&mut layout, tick, true);
            let position = layout.dir(1).position;
            if tick > 0 {
                assert!(position.distance(last) <= leg.pace().step());
            }
            last = position;
        }
        assert!(last.x > 3.0, "the release tick follows the leg");
    }

    #[test]
    fn a_row_turns_into_a_column_at_a_legal_speed() {
        let pose =
            |offsets: &[Vec2]| Pose::new([cell(0, None, 0.0, offsets)].into(), 1.0);
        let legs = moved(&pose(&row(2)), &pose(&column(2)));
        assert!(Arc::ptr_eq(&legs[0].from, &legs[0].to));
        assert!(legs[1].end - legs[1].start > 1);
        play(&mut holds(&["a", "b"]), &legs, |_, _| ());
    }

    #[test]
    fn a_deletion_mid_leg_leaves_the_survivor_on_its_own_path() {
        // The next epoch keeps only the third file and stands it in the first place.
        let from = Pose::new([cell(0, None, 0.0, &row(3))].into(), 1.0);
        let mut offsets = row(3);
        offsets.rotate_left(1);
        let to = Pose::new([cell(0, None, 0.0, &offsets)].into(), 1.0);
        let gone = DEPART + 8;
        let legs = moved(&from, &to);
        let mut layout = holds(&["a", "b", "c"]);
        let survivor = layout.file_identity("c").unwrap();
        play(&mut layout, &legs, |layout, tick| {
            if tick == gone {
                let ids = ["a", "b"].map(|path| layout.file_identity(path).unwrap());
                let ids = ids.map(|id| (0, crate::layout::Release::File(id)));
                layout.follow_releases(ids.to_vec().into());
                layout.release_through(0);
            }
        });
        let file = layout.file(survivor).unwrap();
        assert_eq!((file.slot, file.slot_offset), (2, Vec2::ZERO));
    }
}
