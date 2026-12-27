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
    /// The room at each tick, or none where it eases between the ends.
    rooms: Arc<[Room]>,
}

/// The least room round both.
pub(super) fn around(a: Room, b: Room) -> Room {
    (a.0.min(b.0), a.1.max(b.1))
}

pub(super) fn between(a: Room, b: Room, eased: f32) -> Room {
    (a.0.lerp(b.0, eased), a.1.lerp(b.1, eased))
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

    pub(super) fn room(&self, tick: usize) -> Room {
        let [room, next] = self.bounds;
        let own = self.rooms.get(tick - self.start).copied();
        own.unwrap_or_else(|| between(room, next, self.eased(tick)))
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
        let rooms = legs
            .iter()
            .map(|leg| size_of_val(&*leg.rooms))
            .sum::<usize>();
        poses + (size_of_val(legs) + flights + rooms) as u128
    }
}

/// Poses under construction. Every leg leaves from the exact pose the last reached.
#[derive(Clone)]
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
#[derive(Clone)]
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
    /// others beside it. [`ramp`] ticks before it departs, the track widens to the first
    /// of `rooms`, and gives up what it had besides in as many ticks after.
    pub(super) fn fly(
        &mut self,
        flights: Vec<Flight>,
        mut rooms: Vec<Room>,
        [from, to]: [Pose; 2],
        landing: Pose,
        ticks: Range<usize>,
    ) {
        self.rest(ticks.start - ramp());
        let first = rooms[0];
        let wide = around(first, self.room);
        for (tick, room) in rooms.iter_mut().enumerate().take(ramp()) {
            let progress = crate::tile_planner::timing::progress(tick, ramp());
            *room = around(*room, between(wide, first, flight::ease(progress)));
        }
        let last = rooms[rooms.len() - 1];
        self.push(self.pose.clone(), self.pose.clone(), ticks.start, wide);
        self.push(Arc::new(from), Arc::new(to), ticks.end, last);
        let leg = self.legs.last_mut().expect("a flight");
        leg.flights = Some(flights.into());
        leg.rooms = rooms.into();
        self.pose = Arc::new(landing);
    }

    /// Gives up the room that nothing in the current pose needs, if that ends before
    /// `stop`.
    pub(super) fn settle(&mut self, stop: usize) {
        let room = self.pose.outline(self.pad);
        let end = self.landed + ramp();
        if room != self.room && end < stop {
            self.push(self.pose.clone(), self.pose.clone(), end, room);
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
                rooms: Arc::default(),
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
    use crate::layout::{FileMotion, NOWHERE, Release, reaching};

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
        let rooms = way.rooms(&flights, ticks, |_, _| 0);
        let ends = [from.clone(), to.clone()];
        track.fly(flights, rooms, ends, to.clone(), DEPART..DEPART + ticks);
        track.rest(400);
        track.legs
    }

    #[test]
    fn a_move_takes_no_room_for_a_directory_until_it_arrives() {
        let near = cell(0, None, 0.0, &row(1));
        let far = cell(1, Some(0), 50.0, &row(1));
        let pose = |cells: &[Cell]| Pose::new(cells.into(), 1.0);
        let [alone, both] = [pose(std::slice::from_ref(&near)), pose(&[near, far])];
        let way = |pose: &Pose, arrives: usize| {
            let flights = straight(pose, pose);
            let way = Move {
                from: pose,
                to: pose,
                pad: Vec2::ONE,
            };
            way.rooms(&flights, 100, |i, _| i * arrives)
        };
        let [without, with, late] = [way(&alone, 0), way(&both, 0), way(&both, 60)];
        assert_eq!(late[..=60 - ramp()], without[..=60 - ramp()]);
        assert_eq!(late[60..], with[60..]);
        let widths: Vec<_> = late.iter().map(|room| room.1.x).collect();
        assert!(widths.is_sorted() && widths[59] < widths[60]);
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
    fn a_resting_drawing_keeps_its_files_where_showing_them_again_would_put_them() {
        let pose =
            |offsets: &[Vec2]| Pose::new([cell(0, None, 0.0, offsets)].into(), 1.0);
        let legs = moved(&pose(&row(3)), &pose(&column(3)));
        let mut kept = holds(&["a", "b", "c"]);
        let mut again = kept.clone();
        let b = kept.file_identity("b").unwrap();
        for tick in 0..400 {
            for layout in [&mut kept, &mut again] {
                layout.begin_tick(1.0 / 60.0, 1.0, FileMotion::Glide);
                if tick == 300 {
                    layout.follow_releases(vec![(0, Release::File(b))].into());
                    layout.release_through(0);
                }
                if tick == 310 {
                    layout.add("b", 0.0, 0);
                }
            }
            again.dirs[0].unsettle();
            let leg = legs.iter().find(|leg| tick < leg.end).unwrap();
            for layout in [&mut kept, &mut again] {
                leg.apply(layout, tick, true);
                layout.leave_drawings();
            }
            assert_eq!(kept.exact_state(), again.exact_state(), "tick {tick}");
            let offsets = kept.files().map(|(_, file)| file.offset());
            let reach = offsets.fold(NOWHERE, reaching);
            assert_eq!(kept.dirs[0].drawn.as_ref().unwrap().reach, reach);
        }
        kept.begin_tick(1.0 / 60.0, 1.0, FileMotion::Glide);
        kept.leave_drawings();
        assert!(kept.dirs[0].drawn.is_none());
        for (id, file) in kept.files() {
            assert_eq!(Some(file.position), kept.target(id));
        }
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
