use bevy::{color::ColorToComponents, mesh::VertexAttributeValues, prelude::*};

use super::{Playback, RepositoryGlass, repository_glass_material, titles};
use crate::model::framing;

pub(crate) fn drawn_geometry(world: &mut World) -> serde_json::Value {
    let labels = titles::drawn_labels(world);
    let mut query = world.query::<(
        &RepositoryGlass,
        &Mesh3d,
        &MeshMaterial3d<StandardMaterial>,
        &GlobalTransform,
        &Visibility,
    )>();
    let simulation = &world.resource::<Playback>().0;
    let meshes = world.resource::<Assets<Mesh>>();
    let materials = world.resource::<Assets<StandardMaterial>>();
    let tiles: Vec<_> = query
        .iter(world)
        .filter_map(|(glass, mesh, material, transform, visibility)| {
            if *visibility == Visibility::Hidden {
                return None;
            }
            let mesh = meshes.get(&mesh.0)?;
            let VertexAttributeValues::Float32x3(vertices) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)?
            else {
                return None;
            };
            let quads: Vec<_> = vertices
                .as_chunks::<6>()
                .0
                .iter()
                .map(|vertices| {
                    let points: Vec<_> = vertices
                        .iter()
                        .map(|&point| {
                            let point = simulation.field_space().to_planner(
                                transform.transform_point(Vec3::from_array(point)),
                            );
                            framing::world_to_field(point.xz())
                        })
                        .collect();
                    let low = points
                        .iter()
                        .copied()
                        .fold(Vec2::splat(f32::INFINITY), Vec2::min);
                    let high = points
                        .iter()
                        .copied()
                        .fold(Vec2::splat(f32::NEG_INFINITY), Vec2::max);
                    [low.x, low.y, high.x, high.y]
                })
                .collect();
            let material = materials.get(&material.0)?;
            let expected = repository_glass_material(simulation.theme(), glass.0);
            Some(serde_json::json!({
                "id": glass.0, "label": simulation.layout().repositories[glass.0].label,
                "quads": quads, "color": material.base_color.to_srgba().to_f32_array(),
                "expected_color": expected.base_color.to_srgba().to_f32_array(),
                "effect": simulation.repository_effect(glass.0),
            }))
        })
        .collect();
    serde_json::json!({"frame": world.resource::<super::Frame>().index,
        "commit": simulation.commit(), "clock": simulation.inspect_clock(),
        "tiles": tiles, "labels": labels})
}
