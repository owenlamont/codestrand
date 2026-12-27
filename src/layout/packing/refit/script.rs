//! Scripted moves for one repository, to test playback on moves no history forces.
use super::{
    Cell, Layout, Packing, Pose, Slots, Vec2,
    flight::{Move, straight},
    track::{self, Leg, Track},
};
use crate::layout::planner;
use std::cell::Cell as Shared;

/// A turn of the whole tree with its files resized, which lands while the files of a
/// commit fly.
#[derive(Clone, Copy)]
pub(crate) struct Turn {
    pub(crate) commit: usize,
    pub(crate) angle: f32,
    pub(crate) scale: f32,
}

/// The size of the turning tree at a scale of one.
pub(crate) const SIZE: f32 = 0.25;

thread_local! {
    static SCRIPT: Shared<Option<&'static [Turn]>> = const { Shared::new(None) };
}

/// Turns the first repository of the next simulation this thread plans.
pub(crate) fn turn_next(script: &'static [Turn]) {
    SCRIPT.set(Some(script));
}

impl Packing {
    /// The scripted moves.
    pub(super) fn scripted(&self, layout: &Layout, pad: Vec2) -> Option<Vec<Leg>> {
        let script = SCRIPT.take()?;
        // Small, so that a turn is short.
        let opening = whole(layout).resized(SIZE);
        let mut track = Track::new(pad, opening.clone());
        for turn in script {
            let commit = usize::try_from(self.commits[turn.commit]).unwrap();
            let mut cells = opening.cells.clone();
            for cell in &mut cells {
                cell.point = Vec2::from_angle(turn.angle).rotate(cell.point);
            }
            let to = Pose::new(cells, opening.scale * turn.scale);
            let ticks = track.pose.pace(&to).ticks(track.pose.widest(&to));
            let depart = commit + 20 - ticks;
            assert!(depart >= track.landed + track::ramp());
            let from = Pose::clone(&track.pose);
            let flights = straight(&from, &to);
            let way = Move {
                from: &from,
                to: &to,
                pad,
            };
            let rooms = way.rooms(&flights, ticks, |_, _| 0);
            let ends = [from, to.clone()];
            track.fly(flights, rooms, ends, to, depart..depart + ticks);
        }
        track.rest(self.inputs.len());
        Some(track.legs)
    }
}

/// The first repository as it stands.
fn whole(layout: &Layout) -> Pose {
    let dirs: Vec<_> = layout
        .dirs()
        .filter(|(_, dir)| dir.repository == 0)
        .collect();
    let place = |id| dirs.binary_search_by_key(&id, |(id, _)| *id).unwrap();
    let cells = dirs.iter().map(|&(id, dir)| {
        // The slots of deleted files too, as playback shows them.
        let last = dir
            .files
            .checked_sub(1)
            .map(|k| Slots::capture(dir).index(k));
        let slots: Vec<_> = (0..last.map_or(0, |last| last + 1)).collect();
        let offsets = slots.iter().map(|&slot| planner::offset(slot));
        Cell {
            id,
            parent: dir.parent.map(place),
            point: dir.position,
            offsets: offsets.collect(),
            slots: Slots::listed(&slots),
        }
    });
    Pose::new(cells.collect(), dirs[0].1.file_scale)
}
