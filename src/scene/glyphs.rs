use bevy::prelude::*;

use crate::{
    layout::{GOLDEN_ANGLE, Presence},
    model::{Simulation, count},
};

#[derive(Clone, Copy)]
pub(super) struct Draw {
    pub transform: Transform,
    pub grey: f32,
    pub alpha: f32,
}

struct Footprint {
    index: usize,
    offset: Vec2,
    presence: f32,
    arriving: bool,
    depth: f32,
    centre: Vec2,
    slot: Vec2,
    radius: f32,
    fraction: f32,
}

impl Footprint {
    fn left(&self) -> f32 {
        self.centre.x - self.radius
    }

    fn fit(&self, transform: &mut Transform) {
        if !self.arriving {
            let shift = self.offset * ((1.0 - self.fraction) * self.depth);
            transform.translation += Vec3::new(shift.x, 0.0, shift.y);
        }
        // Scaling Y would shift the projected centre after fitting.
        transform.scale.x *= self.fraction;
        transform.scale.z *= self.fraction;
    }
}

fn anchor_offset(id: u64, radius: f32) -> Vec2 {
    let index = usize::try_from(id).expect("file index");
    Vec2::from_angle(count(index) * GOLDEN_ANGLE) * (radius * 0.5)
}

pub(super) fn fit(simulation: &Simulation, draws: &mut Vec<Draw>) {
    let layout = simulation.layout();
    let (focus, distance) = simulation.planner_view();
    let glyph = simulation.theme().glyph_transform();
    let mut tiles: Vec<Vec<Footprint>> =
        (0..layout.repositories.len()).map(|_| Vec::new()).collect();
    draws.clear();
    for (id, file) in layout.files() {
        let dir = layout.dir(file.dir);
        let scale = file.draw_scale(dir);
        let (position, grey, alpha) = simulation.file_effect(id, file);
        if alpha > 0.0 && scale > 0.0 {
            // Make room at the destination while the file stays on its ray.
            let arriving = file.state == Presence::Arriving;
            let point = if arriving {
                let rise = simulation.repository_effect(dir.repository).2;
                super::ground(file.position) + Vec3::Y * rise
            } else {
                position
            };
            let depth = focus.y + distance - point.y - glyph.translation.y * scale;
            let radius = glyph.scale.x * scale * 0.5 / depth;
            tiles[dir.repository].push(Footprint {
                index: draws.len(),
                offset: anchor_offset(id, radius),
                presence: file.presence,
                arriving,
                depth,
                centre: (point.xz() - focus.xz()) / depth,
                slot: (layout.placed_slot(file) - focus.xz()) / depth,
                radius,
                fraction: 1.0,
            });
        }
        draws.push(Draw {
            transform: Transform::from_translation(position)
                .with_scale(Vec3::splat(scale)),
            grey,
            alpha,
        });
    }
    for mut tile in tiles {
        separate(&mut tile);
        for file in tile {
            if file.fraction < 1.0 {
                file.fit(&mut draws[file.index].transform);
            }
        }
    }
}

/// Files may cross at full width when their destination slots are separate.
fn separate(mut tile: &mut [Footprint]) {
    tile.sort_unstable_by(|a, b| a.left().total_cmp(&b.left()));
    while let Some((a, rest)) = tile.split_first_mut() {
        for b in &mut *rest {
            if b.left() >= a.centre.x + a.radius {
                break;
            }
            let gap = a.centre - b.centre;
            let span = a.radius + b.radius;
            if gap.abs().max_element() >= span {
                continue;
            }
            let offset = a.offset - b.offset;
            let fit = |gap: Vec2| {
                let anchors = gap + offset;
                let reach = Vec2::splat(span) + anchors.signum() * offset;
                (anchors.abs() / reach).max_element()
            };
            let fit = fit(gap).max(fit(a.slot - b.slot));
            let fraction = fit + (1.0 - a.presence.min(b.presence)) * (1.0 - fit);
            a.fraction = a.fraction.min(fraction);
            b.fraction = b.fraction.min(fraction);
        }
        tile = rest;
    }
}

#[cfg(test)]
fn square(index: usize, centre: Vec2) -> Footprint {
    Footprint {
        index,
        offset: anchor_offset(index as u64, 0.5),
        presence: 1.0,
        arriving: false,
        depth: 1.0,
        centre,
        slot: centre,
        radius: 0.5,
        fraction: 1.0,
    }
}

#[test]
fn overlapping_slots_keep_settled_files_distinct() {
    let mut tile = [square(0, Vec2::ZERO), square(1, Vec2::ZERO)];
    separate(&mut tile);
    let [a, b] = tile.map(|file| {
        let mut draw = Transform::IDENTITY;
        file.fit(&mut draw);
        assert!(draw.scale.x > 0.0);
        Rect::from_center_size(draw.translation.xz(), draw.scale.xz())
    });
    assert!(a.intersect(b).size().min_element() < 1e-6);
}

#[test]
fn neighbours_make_room_during_arrival_and_reclaim_it_during_fade() {
    let width = |presence, arriving| {
        let mut tile = [square(0, Vec2::ZERO), square(1, Vec2::ZERO)];
        tile[1].presence = presence;
        tile[1].arriving = arriving;
        separate(&mut tile);
        let mut draw = Transform::from_xyz(1.0, 2.0, 3.0);
        let ray = draw.translation;
        tile.iter()
            .find(|file| file.index == 1)
            .unwrap()
            .fit(&mut draw);
        if arriving {
            assert_eq!(draw.translation, ray);
        }
        assert_eq!(tile[0].fraction, tile[1].fraction);
        draw.scale.x
    };
    let full = width(1.0, false);
    assert!(full > 0.0 && full < 1.0);
    for arriving in [true, false] {
        assert_eq!(width(0.0, arriving), 1.0);
        assert_eq!(width(0.5, arriving), full.midpoint(1.0));
        assert_eq!(width(1.0, arriving), full);
    }
}
