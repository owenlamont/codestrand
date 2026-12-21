use bevy::{
    asset::embedded_asset,
    mesh::MeshVertexBufferLayoutRef,
    pbr::{MaterialPipeline, MaterialPipelineKey},
    prelude::*,
    reflect::TypePath,
    render::render_resource::{
        AsBindGroup, BlendComponent, BlendFactor, BlendOperation, BlendState,
        RenderPipelineDescriptor, SpecializedMeshPipelineError,
    },
    shader::ShaderRef,
};
use std::collections::{HashMap, hash_map::Entry};

pub(super) struct NeonPlugin;

impl Plugin for NeonPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "neon.wesl");
        app.add_plugins(MaterialPlugin::<RibbonMaterial>::default());
    }
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone, PartialEq)]
#[bind_group_data(bool)]
pub(super) struct RibbonMaterial {
    /// Glowing ribbons add a halo and keep the brightest segment at a junction;
    /// ink ribbons draw only the core, blended over the floor.
    pub(super) glow: bool,
    #[uniform(0)]
    tint: LinearRgba,
}

impl From<&RibbonMaterial> for bool {
    fn from(material: &RibbonMaterial) -> Self {
        material.glow
    }
}

impl Material for RibbonMaterial {
    fn vertex_shader() -> ShaderRef {
        "embedded://codestrand/scene/neon.wesl".into()
    }
    fn fragment_shader() -> ShaderRef {
        Self::vertex_shader()
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }
    fn specialize(
        _: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _: &MeshVertexBufferLayoutRef,
        key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        let glow = key.bind_group_data;
        if let Some(fragment) = &mut descriptor.fragment {
            fragment.entry_point = Some(if glow { "glow" } else { "ink" }.into());
        }
        if !glow {
            return Ok(());
        }
        let color = BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::Max,
        };
        for target in descriptor
            .fragment
            .iter_mut()
            .flat_map(|fragment| fragment.targets.iter_mut().flatten())
        {
            // The brightest segment wins at a junction, regardless of submission order.
            target.blend = Some(BlendState {
                color,
                alpha: color,
            });
        }
        Ok(())
    }
}

impl RibbonMaterial {
    /// A glowing ribbon brightens `color`; an ink ribbon draws it as given.
    pub fn new(color: Color, glow: bool, grey: f32, alpha: f32) -> Self {
        let color = color.to_srgba();
        let mut rgb = Vec3::new(color.red, color.green, color.blue);
        if glow {
            rgb = Vec3::splat(0.35) + 0.65 * rgb / rgb.max_element();
        }
        let luminance = rgb.dot(Vec3::new(0.2126, 0.7152, 0.0722));
        let rgb = rgb.lerp(Vec3::splat(luminance), grey);
        Self {
            glow,
            tint: Color::srgba(rgb.x, rgb.y, rgb.z, alpha).to_linear(),
        }
    }
}
// In core-width units, including the 1.70-width halo outside each side.
pub(super) const RADIUS: f32 = 2.2;

/// One ribbon material per repository and edge colour, updated in place as tiles fade.
#[derive(Default)]
pub(super) struct RibbonMaterials(HashMap<(usize, [u8; 4]), Handle<RibbonMaterial>>);

impl RibbonMaterials {
    pub(super) fn get(
        &mut self,
        materials: &mut Assets<RibbonMaterial>,
        repository: usize,
        color: Color,
        ribbon: RibbonMaterial,
    ) -> Handle<RibbonMaterial> {
        let key = (repository, color.to_srgba().to_u8_array());
        match self.0.entry(key) {
            Entry::Occupied(entry) => {
                let handle = entry.into_mut();
                if materials.get(&*handle) != Some(&ribbon) {
                    materials
                        .insert(handle.id(), ribbon)
                        .expect("live ribbon material");
                }
                handle.clone()
            }
            Entry::Vacant(entry) => entry.insert(materials.add(ribbon)).clone(),
        }
    }
}

pub(super) fn set_material(
    world: &mut World,
    entity: Entity,
    handle: Handle<RibbonMaterial>,
) {
    let mut edge = world.entity_mut(entity);
    let material = MeshMaterial3d(handle);
    if let Some(mut current) = edge.get_mut::<MeshMaterial3d<RibbonMaterial>>() {
        current.set_if_neq(material);
    } else {
        edge.remove::<(MeshMaterial3d<StandardMaterial>, super::LifecycleMaterial)>()
            .insert(material);
    }
}

// Median tile side and corresponding core width from the settled reference histories.
const REFERENCE_SIDE: f32 = 15.999_429;
const REFERENCE_CORE: f32 = 0.114_578_57;

pub(super) fn core_width(planner_side: f32, field_scale: f32) -> f32 {
    REFERENCE_CORE * (planner_side * field_scale / REFERENCE_SIDE).sqrt().sqrt()
        / field_scale
}

pub(super) fn nominal_width(
    region: &crate::layout::RepositoryRegion,
    field_scale: f32,
) -> f32 {
    let side = region.tile.map_or_else(
        || (region.high - region.low).element_product().sqrt(),
        |tile| {
            tile.pixels().element_product().sqrt()
                * crate::model::framing::WORLD_UNITS_PER_REFERENCE_PIXEL
        },
    );
    core_width(side, field_scale)
}

struct EdgeRoom {
    nominal: f32,
    half: f32,
    files: Vec<(Vec2, usize)>,
}

impl EdgeRoom {
    fn width(&self, ends: [usize; 2], a: Vec2, b: Vec2, diameter: f32) -> f32 {
        let width = self.nominal.min(diameter);
        if width <= 0.0 || a == b {
            return 0.0;
        }
        let pad = self.half + RADIUS * width;
        let low = a.min(b) - pad;
        let high = a.max(b) + pad;
        let first = self.files.partition_point(|(p, _)| p.x < low.x);
        let edge = b - a;
        let extent = edge.abs() * 0.5;
        let norm = edge.abs().element_sum();
        let mut gap = f32::INFINITY;
        for &(p, owner) in &self.files[first..] {
            if p.x > high.x {
                break;
            }
            if p.y < low.y || p.y > high.y || ends.contains(&owner) {
                continue;
            }
            // Grow the square until it meets the segment. The separating axes
            // are the two sides and the edge normal. Leave room for the halo.
            let offset = p - a.midpoint(b);
            let axial = (offset.abs() - extent).max_element();
            let normal = edge.perp_dot(offset).abs() / norm;
            gap = gap.min(axial.max(normal) - self.half);
        }
        width.min(gap.max(0.0) / RADIUS)
    }
}

/// Child, parent and core width. Reserve the whole floor square during flight
/// and fading, so the edge is already clear when the file lands.
pub(crate) fn directory_edges(
    layout: &crate::layout::Layout,
    field_scale: f32,
) -> impl Iterator<Item = (usize, usize, f32)> + '_ {
    let mut rooms: Vec<_> = layout
        .repositories
        .iter()
        .map(|region| EdgeRoom {
            nominal: nominal_width(region, field_scale),
            half: 0.0,
            files: Vec::new(),
        })
        .collect();
    for (_, file) in layout.files() {
        let room = &mut rooms[layout.dir(file.dir).repository];
        room.half = 0.5 * crate::theme::GLYPH_WIDTH * file.draw_scale(layout);
        room.files.push((file.position, file.dir));
    }
    for room in &mut rooms {
        room.files.sort_unstable_by(|a, b| a.0.x.total_cmp(&b.0.x));
    }
    layout.dirs().filter_map(move |(index, dir)| {
        let parent = dir.parent?;
        let width = rooms[dir.repository].width(
            [index, parent],
            dir.position,
            layout.dir(parent).position,
            crate::theme::GLYPH_WIDTH * dir.scale,
        );
        Some((index, parent, width))
    })
}

#[cfg(test)]
pub(crate) fn core_radii(layout: &crate::layout::Layout, field_scale: f32) -> Vec<f64> {
    let mut radii = vec![0.0; layout.dir_count()];
    for (id, _, width) in directory_edges(layout, field_scale) {
        radii[id] = f64::from(width) * 0.5;
    }
    radii
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glow_stops_at_an_unrelated_file() {
        let room = EdgeRoom {
            nominal: 1.0,
            half: 0.5,
            files: vec![(Vec2::new(2.0, 0.0), 0), (Vec2::new(4.0, 1.0), 2)],
        };
        let line = Vec2::new(10.0, 0.0);
        let width = room.width([0, 1], Vec2::ZERO, line, 1.0);
        assert!(width > 0.0 && width * RADIUS <= 0.5);
        assert_eq!(
            room.width([0, 2], Vec2::ZERO, line, 1.0).to_bits(),
            1.0_f32.to_bits()
        );
    }

    #[test]
    fn neon_and_outrun_ribbons_brighten_a_distinct_tint_per_tile() {
        use crate::theme::ThemeName::{Neon, Outrun};
        use bevy::color::ColorToPacked;
        for (theme, period) in [(Neon.build(), 11), (Outrun.build(), 8)] {
            let tints: Vec<_> = (0..period).map(|i| theme.repository_tint(i)).collect();
            let distinct: std::collections::HashSet<_> = tints
                .iter()
                .map(|tint| tint.to_srgba().to_u8_array())
                .collect();
            assert_eq!(distinct.len(), period, "{:?}", theme.name);
            assert_eq!(theme.repository_tint(period), tints[0]);
            for tint in tints {
                let floor = tint.to_linear().to_vec3();
                let core = RibbonMaterial::new(tint, true, 0.0, 1.0).tint.to_vec3();
                assert!(
                    core.cmpge(floor).all()
                        && core.length_squared() > floor.length_squared()
                );
            }
        }
    }
}
