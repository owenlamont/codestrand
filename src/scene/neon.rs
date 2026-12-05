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
pub(super) const EDGE_FLOOR_PIXELS: f32 = 2.0;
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

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Screen {
    pub clip: Mat4,
    pub half_viewport: Vec2,
}

impl Screen {
    #[cfg(test)]
    pub fn perspective(eye: Vec3, target: Vec3, fov: f32, half_viewport: Vec2) -> Self {
        let up = if eye.xz() == target.xz() {
            Vec3::Z
        } else {
            Vec3::Y
        };
        Self {
            clip: Projection::Perspective(PerspectiveProjection {
                fov,
                aspect_ratio: half_viewport.x / half_viewport.y,
                ..default()
            })
            .get_clip_from_view()
                * Transform::from_translation(eye)
                    .looking_at(target, up)
                    .to_matrix()
                    .inverse(),
            half_viewport,
        }
    }

    pub fn region_projection(
        self,
        region: &crate::layout::RepositoryRegion,
    ) -> (f32, f32, f32) {
        let (low, high) = region.tile.map_or((region.low, region.high), |tile| {
            let [a, _, b, _] = tile.ground();
            (a.min(b), a.max(b))
        });
        self.tile_projection(low, high)
    }

    fn tile_projection(self, low: Vec2, high: Vec2) -> (f32, f32, f32) {
        let corners = [
            low,
            Vec2::new(high.x, low.y),
            high,
            Vec2::new(low.x, high.y),
        ]
        .map(|p| self.clip * Vec4::new(p.x, 0.0, p.y, 1.0));
        let Some((polygon, len)) =
            super::names::clip_quad(corners, &super::names::CLIP_PLANES)
        else {
            return (0.0, 0.0, 0.0);
        };
        let mut nearest = f32::INFINITY;
        let mut pixels = [Vec2::ZERO; super::names::MAX_CLIPPED_VERTICES];
        for (pixel, p) in pixels.iter_mut().zip(&polygon[..len]) {
            nearest = nearest.min(p.w);
            *pixel = p.xy() / p.w * self.half_viewport;
        }
        (
            self.clip.row(1).truncate().length() * self.half_viewport.y / nearest,
            minimum_width(&pixels[..len]),
            pixels[1..len]
                .windows(2)
                .map(|pair| {
                    (pair[0] - pixels[0]).perp_dot(pair[1] - pixels[0]).abs() * 0.5
                })
                .sum(),
        )
    }

    fn clipped_segment(self, from: Vec3, to: Vec3) -> Option<[Vec4; 2]> {
        let [mut a, mut b] = [from, to].map(|point| self.clip * point.extend(1.0));
        for plane in super::names::CLIP_PLANES {
            let (da, db) = (plane.dot(a), plane.dot(b));
            if da < 0.0 && db < 0.0 {
                return None;
            }
            if (da < 0.0) != (db < 0.0) {
                let intersection = a.lerp(b, da / (da - db));
                if da < 0.0 {
                    a = intersection;
                } else {
                    b = intersection;
                }
            }
        }
        Some([a, b])
    }

    pub fn edge_length(self, from: Vec2, to: Vec2) -> f32 {
        self.clipped_segment(super::ground(from), super::ground(to))
            .map_or(0.0, |ends| {
                let [a, b] = ends.map(|p| p.xy() / p.w * self.half_viewport);
                a.distance(b)
            })
    }

    pub fn ribbon_floor(self, from: Vec3, to: Vec3, rise: f32, height: f32) -> f32 {
        // The vertex shader draws at local y = 0.5 above the raised edge transform.
        let surface = Vec3::Y * (rise + 0.5 * height);
        let normal = Vec3::Y.cross(to - from).normalize_or_zero();
        let across = self.clip * normal.extend(0.0);
        let Some([a, b]) = self.clipped_segment(from + surface, to + surface) else {
            return 0.0;
        };
        let ndc = |v: Vec4| v.truncate().truncate() / v.w;
        let tangent = ((ndc(b) - ndc(a)) * self.half_viewport).normalize_or_zero();
        // Perspective derivative perpendicular to the projected centreline, at its far end.
        let far = if a.w > b.w { a } else { b };
        let derivative = (across.truncate().truncate() - ndc(far) * across.w)
            * self.half_viewport
            / far.w;
        let pixels_per_unit = tangent.perp_dot(derivative).abs();
        if pixels_per_unit > f32::EPSILON {
            EDGE_FLOOR_PIXELS / pixels_per_unit
        } else {
            0.0
        }
    }
}

fn minimum_width(polygon: &[Vec2]) -> f32 {
    // A convex polygon's narrowest enclosing strip has one side along an edge.
    polygon
        .iter()
        .zip(polygon.iter().cycle().skip(1))
        .filter_map(|(&a, &b)| {
            let direction = (b - a).try_normalize()?;
            Some(
                polygon
                    .iter()
                    .map(|&p| direction.perp_dot(p - a).abs())
                    .fold(0.0, f32::max),
            )
        })
        .reduce(f32::min)
        .unwrap_or(0.0)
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

    #[test]
    fn camera_pose_sweep_keeps_two_pixels_across_directory_edges() {
        for eye in [
            Vec3::new(0.0, 20.0, 0.01),
            Vec3::new(6.0, 12.0, 18.0),
            Vec3::new(-16.0, 5.0, 10.0),
        ] {
            for half_viewport in [Vec2::new(640.0, 360.0), Vec2::new(320.0, 240.0)] {
                let screen = Screen::perspective(eye, Vec3::ZERO, 0.8, half_viewport);
                let from = Vec3::new(-1.0, 0.0, 2.0);
                for to in [Vec3::X, Vec3::NEG_Z, Vec3::new(-2.0, 0.0, 3.0)] {
                    assert_floor(screen, from, to, 0.0);
                    assert_floor(screen, from, to, 1.5);
                }
            }
        }
    }
    #[test]
    fn offscreen_edges_do_not_widen_a_low_close_view() {
        let eye = Vec3::Y * 2.0;
        let screen = Screen::perspective(
            eye,
            eye - Vec3::Z,
            std::f32::consts::FRAC_PI_2,
            Vec2::splat(100.0),
        );
        let floor = |x, z| {
            screen.ribbon_floor(
                Vec3::new(x, 0.0, z),
                Vec3::new(x + 2.0, 0.0, z),
                0.0,
                0.1,
            )
        };
        let near = floor(0.0, -10.0);
        let distant = floor(0.0, -40.0);
        assert!(near > 0.0 && distant > 10.0 * near);
        let offscreen = floor(100.0, -40.0);
        assert_eq!(near.max(offscreen).to_bits(), near.to_bits());

        // Both endpoints are outside but the segment crosses the viewport.
        let crossing = screen.ribbon_floor(
            Vec3::new(-60.0, 0.0, -40.0),
            Vec3::new(60.0, 0.0, -40.0),
            0.0,
            0.1,
        );
        assert!((crossing - distant).abs() < 0.001);
    }

    fn assert_floor(screen: Screen, from: Vec3, to: Vec3, rise: f32) {
        let project =
            |p| screen.clip.project_point3(p).truncate() * screen.half_viewport;
        let height = 0.2;
        let width = screen.ribbon_floor(from, to, rise, height);
        let from = from + Vec3::Y * (rise + height / 2.0);
        let to = to + Vec3::Y * (rise + height / 2.0);
        let offset = Vec3::Y.cross(to - from).normalize() * width * 0.5;
        let tangent = (project(to) - project(from)).normalize();
        let widths = [from, from.midpoint(to), to].map(|p| {
            tangent
                .perp_dot(project(p + offset) - project(p - offset))
                .abs()
        });
        assert!(widths.iter().all(|&px| px >= 1.999), "{widths:?}");
        assert!(widths.into_iter().reduce(f32::min).unwrap() < 2.01);
    }
}
