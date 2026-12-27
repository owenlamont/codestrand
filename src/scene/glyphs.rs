use bevy::prelude::*;

use crate::model::Simulation;

#[derive(Clone, Copy)]
pub(super) struct Draw {
    pub transform: Transform,
    pub grey: f32,
    pub alpha: f32,
}

pub(super) fn fit(simulation: &Simulation, draws: &mut Vec<Draw>) {
    let layout = simulation.layout();
    let discs = simulation.disc_scales();
    draws.clear();
    for (id, file) in layout.files() {
        let scale = simulation.file_scale(file, &discs);
        let (position, grey, alpha) = simulation.file_effect(id, file);
        draws.push(Draw {
            transform: Transform::from_translation(position)
                .with_scale(Vec3::splat(scale)),
            grey,
            alpha,
        });
    }
}
