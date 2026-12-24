//! Scripted moves for one repository, to test playback on routes no history forces.
use super::{
    Cell, Layout, Packing, Pose, Slots, Vec2,
    history::{Life, Roster},
    track::Leg,
    track::Track,
};
use std::{cell::Cell as Shared, ops::Range};

/// A turn of the whole tree with its files resized, under way as a commit applies.
#[derive(Clone, Copy)]
pub(crate) struct Turn {
    pub(crate) commit: usize,
    /// How many ticks before the commit it departs.
    pub(crate) lead: usize,
    pub(crate) angle: f32,
    pub(crate) scale: f32,
}

thread_local! {
    static SCRIPT: Shared<Option<&'static [Turn]>> = const { Shared::new(None) };
}

/// Turns the first repository of the next simulation this thread plans.
pub(crate) fn turn_next(script: &'static [Turn]) {
    SCRIPT.set(Some(script));
}

impl Packing {
    /// The scripted moves, each checked to change legs while its commit's files fly.
    pub(super) fn scripted(&self, layout: &Layout, pad: Vec2) -> Option<Vec<Leg>> {
        let script = SCRIPT.take()?;
        let opening = whole(layout);
        let lives: Vec<_> = opening
            .cells
            .iter()
            .flat_map(|cell| {
                let slots = (0..cell.offsets.len()).map(|k| Some(cell.slots.index(k)));
                std::iter::once(None).chain(slots).map(|slot| Life {
                    dir: cell.id,
                    slot,
                    from: 0,
                    until: usize::MAX,
                })
            })
            .collect();
        let mut track = Track::new(&lives, pad, opening.clone());
        for turn in script {
            let commit = usize::try_from(self.commits[turn.commit]).unwrap();
            let depart = commit - turn.lead;
            let mut cells = opening.cells.clone();
            for cell in &mut cells {
                cell.point = Vec2::from_angle(turn.angle).rotate(cell.point);
            }
            let to = Pose::new(cells, opening.scale * turn.scale);
            let shown = Roster::during(track.lives, depart..=depart + 2_000);
            let route = track
                .pose
                .restricted(&shown)
                .way(&to.restricted(&shown), 2_000, None)
                .expect("a certified turn");
            let before = track.legs.len();
            track.follow(route, to, depart, self.inputs.len());
            let flight: Range<usize> = commit + 5..commit + 40;
            assert!(
                track.legs[before..]
                    .iter()
                    .any(|leg| flight.contains(&leg.end)),
                "no leg ends in {flight:?}: {:?}",
                track.legs[before..]
                    .iter()
                    .map(|leg| leg.end)
                    .collect::<Vec<_>>()
            );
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
        let slots = Slots::capture(dir);
        let offsets = (0..dir.files).map(|k| dir.grid.offset(slots.index(k)));
        Cell {
            id,
            parent: dir.parent.map(place),
            point: dir.position,
            offsets: offsets.collect(),
            slots,
        }
    });
    Pose::new(cells.collect(), dirs[0].1.file_scale)
}
