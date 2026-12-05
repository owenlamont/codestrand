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

pub(super) struct NeonPlugin;

impl Plugin for NeonPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "neon.wesl");
        app.add_plugins(MaterialPlugin::<RibbonMaterial>::default());
    }
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone, PartialEq)]
pub(super) struct RibbonMaterial {
    #[uniform(0)]
    tint: LinearRgba,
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
        _: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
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
    pub fn for_tile(index: usize, grey: f32, alpha: f32) -> Self {
        let tint = crate::theme::neon_tint(index).to_srgba();
        let peak = tint.red.max(tint.green).max(tint.blue);
        let bright = |channel| 0.35 + 0.65 * channel / peak;
        let rgb = Vec3::new(bright(tint.red), bright(tint.green), bright(tint.blue));
        let luminance = rgb.dot(Vec3::new(0.2126, 0.7152, 0.0722));
        let rgb = rgb.lerp(Vec3::splat(luminance), grey);
        Self {
            tint: Color::srgba(rgb.x, rgb.y, rgb.z, alpha).to_linear(),
        }
    }
}
// In core-width units, including the 1.70-width halo outside each side.
pub(super) const RADIUS: f32 = 2.2;

pub(super) fn sync_materials(
    world: &mut World,
    simulation: &crate::model::Simulation,
    handles: &mut Vec<Handle<RibbonMaterial>>,
) {
    let mut materials = world.resource_mut::<Assets<RibbonMaterial>>();
    for repository in 0..simulation.layout().repositories.len() {
        let (grey, alpha, _) = simulation.repository_effect(repository);
        let tint = RibbonMaterial::for_tile(repository, grey, alpha);
        if let Some(handle) = handles.get(repository) {
            if materials.get(handle) != Some(&tint) {
                materials
                    .insert(handle.id(), tint)
                    .expect("live ribbon material");
            }
        } else {
            handles.push(materials.add(tint));
        }
    }
}

pub(super) fn set_material(
    world: &mut World,
    entity: Entity,
    handle: &Handle<RibbonMaterial>,
) {
    let mut edge = world.entity_mut(entity);
    let material = MeshMaterial3d(handle.clone());
    if let Some(mut current) = edge.get_mut::<MeshMaterial3d<RibbonMaterial>>() {
        current.set_if_neq(material);
    } else {
        edge.remove::<(MeshMaterial3d<StandardMaterial>, super::LifecycleMaterial)>()
            .insert(material);
    }
}

pub(super) fn restore_standard_material(
    world: &mut World,
    entity: Entity,
    default: &Handle<StandardMaterial>,
) {
    let mut edge = world.entity_mut(entity);
    if edge.contains::<MeshMaterial3d<RibbonMaterial>>() {
        edge.remove::<MeshMaterial3d<RibbonMaterial>>()
            .insert(MeshMaterial3d(default.clone()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ribbon_brightens_its_own_repository_tint() {
        for index in 0..11 {
            let floor = crate::theme::neon_tint(index).to_linear().to_vec3();
            let core = RibbonMaterial::for_tile(index, 0.0, 1.0).tint.to_vec3();
            assert!(
                core.cmpge(floor).all()
                    && core.length_squared() > floor.length_squared()
            );
            assert_eq!(
                RibbonMaterial::for_tile(index + 11, 0.0, 1.0)
                    .tint
                    .to_vec3(),
                core
            );
        }
    }
}
