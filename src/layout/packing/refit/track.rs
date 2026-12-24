//! One repository's poses over the whole playback, joined by certified legs.
use super::{
    Arc, Pose, Vec2,
    history::{Life, Roster},
};
use crate::layout::Layout;

/// A move between two poses, or a rest in one, over everything shown meanwhile.
#[derive(Clone, Debug)]
pub(super) struct Leg {
    pub(super) start: usize,
    pub(super) arrive: usize,
    /// Exclusive.
    pub(super) end: usize,
    pub(super) from: Arc<Pose>,
    pub(super) to: Arc<Pose>,
    /// The room the repository takes at each end, which outlasts what is shown.
    pub(super) bounds: [(Vec2, Vec2); 2],
}

impl Leg {
    pub(super) fn progress(&self, tick: usize) -> f32 {
        if tick >= self.arrive {
            return 1.0;
        }
        crate::tile_planner::timing::progress(
            tick - self.start,
            self.arrive - self.start,
        )
    }

    pub(super) fn apply(&self, layout: &mut Layout, tick: usize, files: bool) {
        self.from
            .apply(&self.to, self.progress(tick), files, layout);
    }
}

/// Poses under construction. Every leg leaves from the exact pose the last reached.
pub(super) struct Track<'a> {
    lives: &'a [Life],
    pad: Vec2,
    pub(super) legs: Vec<Leg>,
    /// Holds everything shown from its landing until the next leg lands.
    pub(super) pose: Arc<Pose>,
    pub(super) landed: usize,
}

/// A certified way out of the current pose.
#[derive(Clone, Debug)]
pub(super) struct Route {
    /// The poses it passes, the first being the one it leaves and the last where it
    /// lands, each holding what is shown during the whole route.
    pub(super) stops: Vec<Pose>,
    pub(super) ticks: usize,
}

impl Route {
    /// The route through `stops` when the motion proof certifies each part of it.
    pub(super) fn through(
        stops: Vec<Pose>,
        deadline: Option<super::Instant>,
    ) -> Option<Self> {
        let mut ticks = 0;
        for pair in stops.windows(2) {
            if !pair[0].reaches(&pair[1], deadline) {
                return None;
            }
            ticks += pair[0].span(&pair[1]);
        }
        Some(Self { stops, ticks })
    }
}

impl<'a> Track<'a> {
    pub(super) fn new(lives: &'a [Life], pad: Vec2, pose: Pose) -> Self {
        Self {
            lives,
            pad,
            legs: Vec::new(),
            pose: Arc::new(pose),
            landed: 0,
        }
    }

    /// Both ends of a leg to `to` over the ticks it may use, certified over
    /// everything shown then: arrivals, retirements and what comes and goes between.
    pub(super) fn ends(&self, to: &Pose, span: (usize, usize)) -> [Pose; 2] {
        let shown = Roster::during(self.lives, span.0..=span.1);
        [self.pose.restricted(&shown), to.restricted(&shown)]
    }

    /// Rests until `depart`, then follows `route` to `to`.
    pub(super) fn follow(&mut self, route: Route, to: Pose, depart: usize) {
        debug_assert!(depart >= self.landed);
        self.rest(depart);
        let outline = |pose: &Pose| pose.outline(self.pad);
        let (start, end) = (outline(&self.pose), outline(&to));
        let mut stops = route.stops.into_iter().map(Arc::new);
        let mut from = stops.next().expect("a route leaves a pose");
        let last = stops.len();
        let mut room = start;
        let mut at = depart;
        for (index, stop) in stops.enumerate() {
            let arrive = at + from.span(&stop);
            let next = if index + 1 == last {
                end
            } else {
                // Room for the stop and the share of the way it stands for.
                let share =
                    crate::tile_planner::timing::progress(arrive - depart, route.ticks);
                let (low, high) = outline(&stop);
                (
                    low.min(start.0.lerp(end.0, share)),
                    high.max(start.1.lerp(end.1, share)),
                )
            };
            if arrive > at {
                self.legs.push(Leg {
                    start: at,
                    arrive,
                    end: arrive,
                    from: from.clone(),
                    to: stop.clone(),
                    bounds: [room, next],
                });
            }
            (from, room, at) = (stop, next, arrive);
        }
        (self.pose, self.landed) = (Arc::new(to), at);
    }

    /// Holds the current pose until `end`.
    pub(super) fn rest(&mut self, end: usize) {
        if end > self.landed {
            let bounds = self.pose.outline(self.pad);
            self.legs.push(Leg {
                start: self.landed,
                arrive: self.landed,
                end,
                from: self.pose.clone(),
                to: self.pose.clone(),
                bounds: [bounds; 2],
            });
            self.landed = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cell, Slots};
    use super::*;
    use crate::layout::MAX_SPEED;

    fn cell(id: usize, parent: Option<usize>, x: f32, offsets: &[Vec2]) -> Cell {
        Cell {
            id,
            parent,
            point: Vec2::new(x, 0.0),
            slots: Slots::default(),
            offsets: offsets.into(),
        }
    }

    fn life(dir: usize, slot: Option<usize>, from: usize, until: usize) -> Life {
        Life {
            dir,
            slot,
            from,
            until,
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

    fn moved(lives: &[Life], from: Pose, to: Pose) -> Vec<Leg> {
        let mut track = Track::new(lives, Vec2::ZERO, from);
        let ends = track.ends(&to, (DEPART, 200));
        let route = Route::through(ends.into(), None).expect("a certified leg");
        assert!(DEPART + route.ticks < 200);
        track.follow(route, to, DEPART);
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
                    position.distance(file.position) <= MAX_SPEED / 60.0 + 1e-5,
                    "file {id} jumped at tick {tick}"
                );
            }
            before = layout.files().map(|(id, f)| (id, f.position)).collect();
        }
    }

    #[test]
    fn a_file_landing_late_in_a_leg_is_part_of_its_proof_and_its_duration() {
        let pose = |y: f32, x: f32| {
            let mut offsets = row(1);
            offsets.push(Vec2::new(x, y));
            Pose::new([cell(0, None, 0.0, &offsets)].into(), 1.0)
        };
        let known = [life(0, None, 0, 999), life(0, Some(0), 0, 999)];
        let late = [&known[..], &[life(0, Some(1), DEPART + 5, 999)]].concat();
        let (from, to) = (pose(0.7, 0.0), pose(0.7, 4.0));
        let ticks = |lives: &[Life]| {
            let ends = Track::new(lives, Vec2::ZERO, from.clone());
            Route::through(ends.ends(&to, (DEPART, 200)).into(), None)
                .unwrap()
                .ticks
        };
        assert_eq!(ticks(&known), 0);
        assert!(ticks(&late) > 60);

        let mut layout = Layout::planned_paths(&["a", "late"], 0);
        layout.add("a", 0.0, 0);
        layout.settle(1, 1.0 / 60.0);
        play(&mut layout, &moved(&late, from, to), |layout, tick| {
            if tick == DEPART + 5 {
                layout.add("late", 0.0, 0);
            }
        });
    }

    #[test]
    fn a_leg_may_not_pull_a_retiring_directory_through_its_parent() {
        let pose = |x| {
            Pose::new(
                [cell(0, None, 0.0, &[]), cell(1, Some(0), x, &row(1))].into(),
                1.0,
            )
        };
        let lives = [
            life(0, None, 0, 999),
            life(1, None, 0, DEPART + 5),
            life(1, Some(0), 0, DEPART + 5),
        ];
        let track = Track::new(&lives, Vec2::ZERO, pose(3.0));
        let leg = |to: &Pose, span| Route::through(track.ends(to, span).into(), None);
        assert!(leg(&pose(-3.0), (DEPART, 200)).is_none());
        // Once it has gone, nothing shown crosses.
        assert!(leg(&pose(-3.0), (DEPART + 6, 200)).is_some());

        let mut layout = holds(&["old/a"]);
        let legs = moved(&lives, pose(3.0), pose(6.0));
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
                assert!(position.distance(last) <= MAX_SPEED / 60.0 + 1e-5);
            }
            last = position;
        }
        assert!(last.x > 3.0, "the release tick follows the leg");
    }

    #[test]
    fn a_row_turns_into_a_column_at_a_legal_speed() {
        let pose =
            |offsets: &[Vec2]| Pose::new([cell(0, None, 0.0, offsets)].into(), 1.0);
        let lives = [
            life(0, None, 0, 999),
            life(0, Some(0), 0, 999),
            life(0, Some(1), 0, 999),
        ];
        let legs = moved(&lives, pose(&row(2)), pose(&column(2)));
        assert!(Arc::ptr_eq(&legs[0].from, &legs[0].to));
        assert!(legs[1].arrive - legs[1].start > 1);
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
        let lives = [
            life(0, None, 0, 999),
            life(0, Some(0), 0, gone),
            life(0, Some(1), 0, gone),
            life(0, Some(2), 0, 999),
        ];
        let legs = moved(&lives, from, to);
        let mut layout = holds(&["a", "b", "c"]);
        let survivor = layout.file_identity("c").unwrap();
        play(&mut layout, &legs, |layout, tick| {
            if tick == gone {
                let ids = ["a", "b"].map(|path| layout.file_identity(path).unwrap());
                let ids = ids.map(|id| (0, crate::layout::Release::File(id)));
                layout.follow_releases(ids.to_vec().into());
                layout.release_through(0);
            }
            layout.compact_slots();
        });
        let file = layout.file(survivor).unwrap();
        assert_eq!((file.slot, file.slot_offset), (2, Vec2::ZERO));
    }
}
