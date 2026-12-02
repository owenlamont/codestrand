use bevy::{color::ColorToComponents, mesh::VertexAttributeValues, prelude::*};

use super::{Playback, RepositoryGlass, repository_glass_material, titles};
use crate::model::framing;

#[derive(Resource, Default)]
struct TraceCursor(u64);

fn field_quads(vertices: &[[f32; 3]], to_field: bevy::math::DMat4) -> Vec<[f32; 4]> {
    vertices
        .as_chunks::<6>()
        .0
        .iter()
        .map(|vertices| {
            let points = vertices.map(|point| {
                let point = to_field
                    .transform_point3(Vec3::from_array(point).as_dvec3())
                    .as_vec3();
                framing::world_to_field(point.xz())
            });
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
        .collect()
}

pub(crate) fn drawn_geometry(world: &mut World) -> serde_json::Value {
    let previous = world
        .get_resource::<TraceCursor>()
        .map_or(0, |cursor| cursor.0);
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
            let to_field = simulation
                .field_space()
                .transform()
                .to_matrix()
                .as_dmat4()
                .inverse()
                * transform.to_matrix().as_dmat4();
            let quads = field_quads(vertices, to_field);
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
    let clock = simulation.inspect_clock(previous);
    let cursor = clock["layout"].as_u64().expect("layout tick");
    let record = serde_json::json!({"frame": world.resource::<super::Frame>().index,
        "commit": simulation.commit(), "clock": clock,
        "tiles": tiles, "labels": labels});
    world.insert_resource(TraceCursor(cursor));
    record
}

#[test]
fn parent_transform_does_not_add_mesh_trace_rounding() {
    let parent = Transform::from_scale(Vec3::splat(0.5848))
        .with_translation(Vec3::new(0.0, 0.0, 0.53));
    let global = GlobalTransform::from(parent);
    let transform =
        parent.to_matrix().as_dmat4().inverse() * global.to_matrix().as_dmat4();
    let left = crate::layout::packing::Tile {
        low: Vec2::new(1.057_707_5, -1.504_990_3),
        high: Vec2::new(1.388_818, 0.703_769_4),
    };
    let right = crate::layout::packing::Tile {
        low: Vec2::new(1.395_067_9, -1.504_990_3),
        high: Vec2::new(1.582_567_9, 1.504_990_3),
    };
    for tile in [left, right] {
        let vertices = super::glass_positions(Some(tile));
        assert_eq!(
            field_quads(&vertices, transform),
            field_quads(&vertices, bevy::math::DMat4::IDENTITY)
        );
    }
}
