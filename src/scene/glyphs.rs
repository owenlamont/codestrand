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
    id: u64,
    depth: f32,
    centre: Vec2,
    radius: f32,
    fraction: f32,
}

impl Footprint {
    fn left(&self) -> f32 {
        self.centre.x - self.radius
    }

    // Pin each file to a different point inside its square, even at a shared centre.
    fn anchor_offset(&self) -> Vec2 {
        let index = usize::try_from(self.id).expect("file index");
        Vec2::from_angle(count(index) * GOLDEN_ANGLE) * (self.radius * 0.5)
    }

    fn fit(&self, transform: &mut Transform) {
        let shift = self.anchor_offset() * ((1.0 - self.fraction) * self.depth);
        transform.translation += Vec3::new(shift.x, 0.0, shift.y);
        // Scaling Y would shift the projected centre after fitting.
        transform.scale.x *= self.fraction;
        transform.scale.z *= self.fraction;
    }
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
        if file.state == Presence::Present && alpha > 0.0 && scale > 0.0 {
            let depth = focus.y + distance - position.y - glyph.translation.y * scale;
            tiles[dir.repository].push(Footprint {
                index: draws.len(),
                id,
                depth,
                centre: (position.xz() - focus.xz()) / depth,
                radius: glyph.scale.x * scale * 0.5 / depth,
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

/// Shrink overlapping squares towards fixed anchors so crossing files never swap
/// sides abruptly. Each smaller square stays inside all its previous bounds.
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
            let offset = a.anchor_offset() - b.anchor_offset();
            let anchors = gap + offset;
            // Along either axis, the facing edges meet after growing by the anchor gap.
            let reach = Vec2::splat(span) + anchors.signum() * offset;
            let fraction = (anchors.abs() / reach).max_element();
            a.fraction = a.fraction.min(fraction);
            b.fraction = b.fraction.min(fraction);
        }
        tile = rest;
    }
}

#[test]
fn crossing_files_keep_moving_smoothly_through_a_shared_centre() {
    let mut previous = None;
    for step in -50_i16..=50 {
        let x = f32::from(step) / 100.0;
        let mut tile = [x, -x, 2.0]
            .into_iter()
            .enumerate()
            .map(|(index, x)| Footprint {
                index,
                id: index as u64,
                depth: 1.0,
                centre: Vec2::X * x,
                radius: 0.5,
                fraction: 1.0,
            })
            .collect::<Vec<_>>();
        separate(&mut tile);
        let mut files = [Transform::IDENTITY; 3];
        for file in &tile {
            let transform = &mut files[file.index];
            transform.translation.x = file.centre.x;
            file.fit(transform);
        }
        let [a, b, neighbour] = files;
        assert_eq!(neighbour, Transform::from_xyz(2.0, 0.0, 0.0));
        let gap = (a.translation - b.translation).xz().abs().max_element();
        assert!(gap + 1e-6 >= a.scale.x.midpoint(b.scale.x));
        assert!(a.scale.x > 0.0 && b.scale.x > 0.0);
        if let Some(last) = previous {
            assert!(a.translation.distance(last) < 0.04);
        }
        previous = Some(a.translation);
    }
}
