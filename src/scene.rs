use std::collections::HashMap;

use bevy::{
    asset::RenderAssetUsages,
    camera::{Camera3dDepthLoadOp, Hdr, RenderTarget, visibility::RenderLayers},
    image::ImageSampler,
    prelude::*,
    render::{
        RenderPlugin,
        pipelined_rendering::PipelinedRenderingPlugin,
        render_resource::{Extent3d, TextureDimension, TextureFormat},
        view::{DebandDither, NoIndirectDrawing, Tonemapping},
    },
    ui::UiSystems,
    window::ExitCondition,
    winit::WinitPlugin,
};

use crate::{
    camera::PreviewCamera,
    layout::Layout,
    model::{self, Simulation},
    theme::Theme,
};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const LABELS: usize = 72;
const AVATAR_LAYER: usize = 1;

#[cfg(test)]
mod acceptance;
mod caption;
#[cfg(test)]
pub(crate) use acceptance::drawn_geometry;
#[cfg(test)]
mod collapse_tests;
mod environment;
#[cfg(test)]
mod file_sync_tests;
mod loading;
mod lod;
#[cfg(test)]
mod name_tests;
mod names;
mod navigation;
mod neon;
mod ordering;
mod settings;
#[cfg(test)]
mod static_tests;
mod styling;
mod titles;
pub(crate) use titles::minimum_sizes as minimum_title_sizes;

pub(super) use loading::{Loading, Selection};

#[derive(Resource)]
pub(super) struct Frame {
    pub index: u32,
    pub fps: u16,
}

#[derive(Resource)]
pub(super) struct Playback(pub Simulation);

#[derive(Resource, Default)]
struct PlanningWait(bool);

#[derive(Resource)]
pub(super) struct ScriptedCamera(pub Transform);

pub(super) fn font_atlas_limit_exceeded(world: &World) -> bool {
    world.resource::<styling::FontAtlasBudget>().exceeded
}

#[derive(Resource)]
struct SceneTarget(RenderTarget);

#[derive(Component)]
struct SceneCamera;

#[derive(Component)]
struct AvatarCamera;

#[derive(Resource)]
struct FieldRoot(Entity);

#[derive(Component)]
struct Label;

#[derive(Component)]
struct DiffSample;

#[derive(Component)]
struct Caption;

#[derive(Component)]
struct PortraitDisc;

#[derive(Component)]
struct PortraitFace;

#[derive(Component)]
struct RepositoryGlass(usize);

#[derive(Component)]
struct FileVisual {
    heat_material: Handle<StandardMaterial>,
    membership: Entity,
    glyph: Entity,
    glyph_kind: usize,
    glyph_name: Box<str>,
    glyph_theme: Option<crate::theme::ThemeName>,
    halo: Entity,
    author: Option<usize>,
}

#[derive(Resource)]
struct Palette {
    folder: Handle<Mesh>,
    cube: Handle<Mesh>,
    root_cube: Handle<Mesh>,
    directory_cubes: Vec<Vec<Handle<Mesh>>>,
    directory_folders: Vec<Vec<Handle<Mesh>>>,
    avatar_spheres: Vec<Handle<Mesh>>,
    avatar_discs: Vec<Handle<Mesh>>,
    disc: Handle<Mesh>,
    beam: Handle<Mesh>,
    segment_beams: Vec<Handle<Mesh>>,
    edge: Handle<StandardMaterial>,

    neon_ribbon: Handle<Mesh>,
    descending: Handle<StandardMaterial>,
    rising: Handle<StandardMaterial>,
    membership_mesh: Handle<Mesh>,
    directory_rings: Vec<Vec<Handle<Mesh>>>,
    activity_mesh: Handle<Mesh>,
    group_ring: Handle<Mesh>,
    tile: Option<(Handle<StandardMaterial>, Transform)>,
    glyph_mesh: Handle<Mesh>,
    glyphs: Vec<Handle<StandardMaterial>>,
    heat_glyphs: Vec<Vec<Handle<StandardMaterial>>>,
    glyph_textures: Vec<(crate::theme::ThemeName, Vec<Handle<Image>>)>,
    avatars: Vec<Handle<StandardMaterial>>,
    glass: Vec<Handle<StandardMaterial>>,
    directories: Vec<Vec<Handle<StandardMaterial>>>,
}

impl Palette {
    fn new(world: &mut World, theme: &Theme) -> Self {
        world.init_resource::<Assets<neon::RibbonMaterial>>();
        let mut meshes = world.resource_mut::<Assets<Mesh>>();
        let cube = meshes.add(Cuboid::default());
        let neon_ribbon = meshes.add(Plane3d::default().mesh().size(4.4, 1.0));
        let folder = meshes.add(folder_mesh());
        let disc = meshes.add(Circle::new(theme.avatar_radius));
        let beam = meshes.add(Cylinder::new(0.035, 1.0));
        let glyph_mesh = meshes.add(Rectangle::default());
        let ring = styling::ring_mesh(theme, theme.membership_radii);
        let membership_mesh = meshes.add(ring.clone());
        let activity_mesh = meshes.add(styling::ring_mesh(theme, theme.activity_radii));
        let group_ring = meshes.add(Annulus::new(0.9, 1.0));
        // Export sorts opaque mesh bins, but instances within a bin retain insertion order.
        let root_cube = meshes.add(Cuboid::default());
        let [avatar_spheres, avatar_discs, segment_beams] =
            Self::colour_meshes(&mut meshes, theme);
        let mut per_directory = |mesh: Mesh| -> Vec<Vec<Handle<Mesh>>> {
            let slots = theme.directories.iter();
            slots
                .map(|depths| depths.iter().map(|_| meshes.add(mesh.clone())).collect())
                .collect()
        };
        let directory_cubes = per_directory(Cuboid::default().into());
        let directory_folders = per_directory(folder_mesh());
        let directory_rings = per_directory(ring);
        let glyph_textures = Self::preload_glyphs(world, theme);
        let textures = &glyph_textures
            .iter()
            .find(|(name, _)| *name == theme.name)
            .expect("every registered theme has preloaded textures")
            .1;
        let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
        let glyphs: Vec<_> = textures
            .iter()
            .map(|texture| materials.add(glyph_material(theme, texture, 0)))
            .collect();
        let heat_glyphs = textures
            .iter()
            .map(|texture| {
                (1_u16..32)
                    .map(|bucket| materials.add(glyph_material(theme, texture, bucket)))
                    .collect()
            })
            .collect();
        let tile = theme
            .file_tile
            .as_ref()
            .map(|tile| (materials.add(tile.material.clone()), tile.transform));
        let edge = materials.add(theme.edge.clone());
        let descending = materials.add(theme.descending.clone());
        let rising = materials.add(theme.rising.clone());
        let avatars = theme
            .avatars
            .each_ref()
            .map(|material| materials.add(material.clone()))
            .to_vec();
        let glass = theme
            .glass
            .each_ref()
            .map(|material| materials.add(material.clone()))
            .to_vec();
        let directories = theme
            .directories
            .iter()
            .map(|depths| {
                depths
                    .iter()
                    .map(|material| materials.add(material.clone()))
                    .collect()
            })
            .collect();
        Self {
            folder,
            cube,
            root_cube,
            directory_cubes,
            directory_folders,
            avatar_spheres,
            avatar_discs,
            disc,
            beam,
            segment_beams,
            edge,
            neon_ribbon,
            descending,
            rising,
            membership_mesh,
            directory_rings,
            activity_mesh,
            group_ring,
            tile,
            glyph_mesh,
            glyphs,
            heat_glyphs,
            glyph_textures,
            avatars,
            glass,
            directories,
        }
    }

    fn preload_glyphs(
        world: &mut World,
        theme: &Theme,
    ) -> Vec<(crate::theme::ThemeName, Vec<Handle<Image>>)> {
        vec![(theme.name, raster_glyphs(theme).install(world))]
    }

    fn heat_glyph(&self, kind: usize, heat: f32) -> &Handle<StandardMaterial> {
        let bucket = (1_u16..32)
            .take_while(|bucket| heat >= (f32::from(*bucket) - 0.5) / 31.0)
            .count();
        if bucket == 0 {
            &self.glyphs[kind]
        } else {
            &self.heat_glyphs[kind][bucket - 1]
        }
    }

    fn directory(&self, slot: usize, depth: u16) -> &Handle<StandardMaterial> {
        Self::by_depth(&self.edge, &self.directories, slot, depth)
    }

    fn directory_edge_height(&self, slot: usize, depth: u16) -> f32 {
        let slot = slot % self.directories.len();
        let depths = &self.directories[slot];
        let rank = self.directories[..slot].iter().map(Vec::len).sum::<usize>()
            + usize::from(depth.saturating_sub(1)).min(depths.len() - 1);
        let count = self.directories.iter().map(Vec::len).sum::<usize>();
        // Separate coplanar edge tops by palette key rather than allocation order.
        0.01 * model::count_u32(u32::try_from(rank).expect("palette rank fits u32"))
            / model::count_u32(u32::try_from(count).expect("palette size fits u32"))
    }

    fn directory_cube(&self, slot: usize, depth: u16) -> &Handle<Mesh> {
        Self::by_depth(&self.root_cube, &self.directory_cubes, slot, depth)
    }

    fn colour_meshes(
        meshes: &mut Assets<Mesh>,
        theme: &Theme,
    ) -> [Vec<Handle<Mesh>>; 3] {
        [
            (theme.avatars.len(), styling::avatar_mesh(theme)),
            (theme.avatars.len(), Circle::new(theme.avatar_radius).into()),
            (styling::BEAM_SEGMENTS, Cylinder::new(0.035, 1.0).into()),
        ]
        .map(|(count, mesh)| (0..count).map(|_| meshes.add(mesh.clone())).collect())
    }

    fn directory_folder(&self, slot: usize, depth: u16) -> &Handle<Mesh> {
        Self::by_depth(&self.folder, &self.directory_folders, slot, depth)
    }

    fn membership_ring(&self, slot: usize, depth: u16) -> &Handle<Mesh> {
        Self::by_depth(&self.membership_mesh, &self.directory_rings, slot, depth)
    }

    fn by_depth<'a, T>(
        root: &'a T,
        slots: &'a [Vec<T>],
        slot: usize,
        depth: u16,
    ) -> &'a T {
        if depth == 0 {
            return root;
        }
        let depths = &slots[slot % slots.len()];
        &depths[usize::from(depth - 1).min(depths.len() - 1)]
    }
}

/// The material of a file glyph in heat bucket 1 to 31, or unheated in bucket 0.
fn glyph_material(
    theme: &Theme,
    texture: &Handle<Image>,
    bucket: u16,
) -> StandardMaterial {
    let mut material = StandardMaterial {
        base_color_texture: Some(texture.clone()),
        emissive_texture: theme.blackbody.then(|| texture.clone()),
        ..theme.glyph_material.clone()
    };
    if bucket > 0 {
        material.base_color = theme.heat_color(f32::from(bucket) / 31.0);
        material.emissive = theme.heat_emissive(f32::from(bucket) / 31.0);
    }
    material
}

#[derive(Default)]
struct DirectoryHues {
    slots: Vec<usize>,
    top_levels: usize,
}

fn folder_mesh() -> Mesh {
    let mut folder =
        Mesh::from(Cuboid::new(1.4, 0.1, 0.9)).translated_by(Vec3::Z * 0.1);
    folder
        .merge(
            &Mesh::from(Cuboid::new(0.55, 0.1, 0.2))
                .translated_by(Vec3::new(-0.425, 0.0, -0.45)),
        )
        .expect("folder parts share mesh attributes");
    folder
}

fn folder_transform(
    theme: &Theme,
    position: Vec2,
    scale: f32,
    weight: f32,
) -> Transform {
    let glyph = theme.glyph_transform();
    let surface = theme
        .geometry()
        .file_max
        .y
        .max(theme.directory_edge_height * 0.5)
        .max(theme.directory_node_scale.y * 0.5 - 0.05);
    Transform::from_translation(
        ground(position) + Vec3::Y * (surface + 0.015 + 0.005 * weight) * scale,
    )
    .with_scale(
        Vec3::new(glyph.scale.x / 1.4, 0.1, glyph.scale.y / 1.1) * scale * weight,
    )
}

impl DirectoryHues {
    fn sync(&mut self, layout: &Layout) {
        // Retired directories count too, so frame sampling cannot shift later hues.
        for index in self.slots.len()..layout.dir_count() {
            let slot = match layout.dir(index).parent {
                None => 0,
                Some(parent) if layout.dir(parent).parent.is_none() => {
                    let slot = self.top_levels;
                    self.top_levels += 1;
                    slot
                }
                Some(parent) => self.slots[parent],
            };
            self.slots.push(slot);
        }
    }
}

#[derive(Resource, Default)]
struct Pools {
    glyph_scale: model::glyph_scale::GlyphScale,
    sync_stamp: Option<SyncStamp>,
    lod: lod::Lod,
    names: names::Names,
    aggregates: Vec<Entity>,
    files: HashMap<u64, Entity>,
    beams: Vec<Entity>,
    directory_arrival_beams: Vec<model::Beam>,
    fragments: Vec<Entity>,
    edges: Vec<Entity>,
    neon_materials: Vec<Handle<neon::RibbonMaterial>>,
    directories: Vec<Entity>,
    hues: DirectoryHues,
    avatars: Vec<Entity>,
    groups: Vec<Entity>,
}

pub(super) fn reset_scene_pools(world: &mut World) {
    if let Some(pools) = world.remove_resource::<Pools>() {
        let Pools {
            glyph_scale: _,
            sync_stamp: _,
            lod: _,
            names: _,
            hues: _,
            aggregates,
            files,
            beams,
            directory_arrival_beams: _,
            fragments,
            edges,
            neon_materials: _,
            directories,
            avatars,
            groups,
        } = pools;
        for entity in [aggregates, beams, fragments, edges, directories, avatars]
            .into_iter()
            .flatten()
            .chain(files.into_values())
        {
            world.despawn(entity);
        }
        // Bevy queues these opaque meshes by entity identity on visibility changes.
        hide_rest(world, &groups, 0);
        world.insert_resource(Pools {
            groups,
            ..default()
        });
    }
    world.remove_resource::<GreyTextures>();
    styling::reset_pools(world);
    ordering::reset_draw_sequence(world);
}

#[derive(PartialEq)]
struct SyncStamp {
    screen: Option<neon::Screen>,
    seconds: model::Time,
    ray_view: Option<model::RayView>,
    theme: crate::theme::ThemeName,
    collapse: bool,
    rate: u32,
    detail: Vec<f32>,
    edge_detail: Vec<f32>,
    glyph: Vec<f32>,
    size: Vec<f32>,
    glyphs: Vec<usize>,
}

impl SyncStamp {
    fn matches(&self, simulation: &Simulation, lod: &lod::Lod) -> bool {
        self.screen == lod.screen
            && self.seconds == simulation.seconds()
            && self.ray_view == simulation.ray_view()
            && self.theme == simulation.theme().name
            && self.collapse == simulation.collapse_directories
            && self.rate == simulation.playback_multiplier().to_bits()
            && self.edge_detail == lod.edge_detail
            && self.detail == lod.detail
            && self.glyph == lod.glyph
            && self.size == lod.size
            && self.glyphs == lod.glyphs
    }

    fn new(simulation: &Simulation, lod: &lod::Lod) -> Self {
        Self {
            screen: lod.screen,
            seconds: simulation.seconds(),
            ray_view: simulation.ray_view(),
            theme: simulation.theme().name,
            collapse: simulation.collapse_directories,
            rate: simulation.playback_multiplier().to_bits(),
            detail: lod.detail.clone(),
            edge_detail: lod.edge_detail.clone(),
            glyph: lod.glyph.clone(),
            size: lod.size.clone(),
            glyphs: lod.glyphs.clone(),
        }
    }
}

#[derive(Component)]
struct LifecycleMaterial {
    original: Handle<StandardMaterial>,
    tinted: Handle<StandardMaterial>,
}

#[derive(Resource, Default)]
struct GreyTextures(HashMap<AssetId<Image>, Handle<Image>>);

fn grey_texture(world: &mut World, source: &Handle<Image>) -> Handle<Image> {
    world.init_resource::<GreyTextures>();
    if let Some(texture) = world.resource::<GreyTextures>().0.get(&source.id()) {
        return texture.clone();
    }
    let mut image = world
        .resource::<Assets<Image>>()
        .get(source)
        .expect("loaded lifecycle texture")
        .clone();
    if let Some(data) = &mut image.data {
        for pixel in data.as_chunks_mut::<4>().0 {
            let grey = u8::try_from(
                (u16::from(pixel[0]) * 54
                    + u16::from(pixel[1]) * 183
                    + u16::from(pixel[2]) * 19)
                    / 256,
            )
            .expect("weighted byte average");
            pixel[..3].fill(grey);
        }
    }
    let texture = world.resource_mut::<Assets<Image>>().add(image);
    world
        .resource_mut::<GreyTextures>()
        .0
        .insert(source.id(), texture.clone());
    texture
}

fn restore_lifecycle_materials(world: &mut World) -> bool {
    let updates: Vec<_> = world
        .query::<(Entity, &LifecycleMaterial, Option<&RenderLayers>)>()
        .iter(world)
        .map(|(entity, material, layers)| {
            (
                entity,
                material.original.clone(),
                layers != Some(&RenderLayers::layer(AVATAR_LAYER)),
            )
        })
        .collect();
    let restored = updates.iter().any(|(_, _, scene)| *scene);
    for (entity, handle, _) in updates {
        world.entity_mut(entity).insert(MeshMaterial3d(handle));
    }
    restored
}

/// Tints an entity that is greyed or partly faded; a fully present one keeps its material.
fn fade(world: &mut World, entity: Entity, grey: f32, alpha: f32) {
    if grey > 0.0 || alpha < 1.0 {
        lifecycle_material(world, entity, grey, alpha);
    }
}

fn lifecycle_material(world: &mut World, entity: Entity, grey: f32, alpha: f32) {
    let children = world
        .get::<Children>(entity)
        .map_or_default(|children| children.to_vec());
    for child in children {
        lifecycle_material(world, child, grey, alpha);
    }
    let Some(source) = world
        .get::<MeshMaterial3d<StandardMaterial>>(entity)
        .map(|m| m.0.clone())
    else {
        return;
    };
    let mut material = world
        .resource::<Assets<StandardMaterial>>()
        .get(&source)
        .expect("live material")
        .clone();
    let color = material.base_color.to_srgba();
    let luminance = 0.2126 * color.red + 0.7152 * color.green + 0.0722 * color.blue;
    material.base_color = Color::srgba(
        color.red + (luminance - color.red) * grey,
        color.green + (luminance - color.green) * grey,
        color.blue + (luminance - color.blue) * grey,
        color.alpha * alpha,
    );
    material.emissive *= 1.0 - grey;
    material.alpha_mode = AlphaMode::Blend;
    if grey > 0.5
        && let Some(texture) = &material.base_color_texture
    {
        material.base_color_texture = Some(grey_texture(world, texture));
    }
    let tinted = if let Some(previous) = world.get::<LifecycleMaterial>(entity) {
        previous.tinted.clone()
    } else {
        world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(material.clone())
    };
    *world
        .resource_mut::<Assets<StandardMaterial>>()
        .get_mut(&tinted)
        .expect("lifecycle material") = material;
    world.entity_mut(entity).insert((
        MeshMaterial3d(tinted.clone()),
        LifecycleMaterial {
            original: source,
            tinted,
        },
    ));
}

fn app(simulation: Simulation, title: String) -> App {
    let mut app = App::new();
    let theme = simulation.theme().clone();
    app.insert_resource(ClearColor(theme.clear))
        .insert_resource(Playback(simulation))
        .insert_resource(Title(title))
        .add_systems(Startup, setup);
    add_scene_systems(&mut app);
    app
}

/// Adds the systems that draw a planned simulation; each waits for `Playback`.
fn add_scene_systems(app: &mut App) {
    let label_system = labels
        .after(bevy::camera::CameraUpdateSystems)
        .after(bevy::transform::TransformSystems::Propagate)
        .before(UiSystems::Prepare)
        .before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate);
    app.init_resource::<Pools>()
        .init_resource::<GreyTextures>()
        .add_systems(PreUpdate, scale_ui.run_if(resource_exists::<Playback>))
        .add_systems(Update, animate.run_if(resource_exists::<Playback>))
        .add_systems(
            PostUpdate,
            (sync_avatar_camera, face_portraits)
                .chain()
                .before(bevy::camera::CameraUpdateSystems)
                .before(bevy::transform::TransformSystems::Propagate)
                .run_if(resource_exists::<Playback>),
        )
        .add_systems(PostUpdate, label_system.run_if(resource_exists::<Playback>))
        .init_resource::<styling::FontAtlasBudget>()
        .add_systems(
            PostUpdate,
            styling::reserve_font_atlases
                .in_set(UiSystems::PostLayout)
                .before(bevy::ui::widget::text_system)
                .before(bevy::asset::AssetEventSystems)
                .run_if(resource_exists::<bevy::text::ScaleCx>),
        );
}

#[derive(Resource)]
struct Title(String);

/// Opens the preview window at once and shows planning progress until `loading`
/// delivers the simulation; a planning error closes the window and is returned.
pub(super) fn preview(loading: Loading) -> anyhow::Result<()> {
    let failure = loading::Failure::default();
    let mut app = App::new();
    add_scene_systems(&mut app);
    app.insert_resource(loading)
        .insert_resource(failure.clone())
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Codestrand".to_owned(),
                resolution: (WIDTH, HEIGHT).into(),
                ..default()
            }),
            ..default()
        }))
        .add_plugins((ordering::StableTransparency, neon::NeonPlugin))
        .insert_resource(SceneTarget(RenderTarget::default()))
        .insert_resource(Frame {
            index: 0,
            fps: model::PREVIEW_FPS,
        })
        .add_plugins(settings::PreviewSettingsPlugin)
        .add_plugins(PreviewFrameRate)
        .add_systems(Startup, loading::show)
        .add_systems(loading::Loaded, setup)
        .add_systems(
            Update,
            loading::prepare
                .run_if(resource_exists::<loading::Preparing>)
                .before(loading::poll),
        )
        .add_systems(
            Update,
            loading::poll
                .run_if(resource_exists::<Loading>)
                .before(preview_clock),
        )
        .add_systems(
            Update,
            preview_clock
                .before(animate)
                .run_if(resource_exists::<Playback>)
                .run_if(not(resource_exists::<loading::Preparing>)),
        )
        .add_systems(
            Update,
            loading::waiting
                .after(preview_clock)
                .run_if(resource_exists::<Playback>),
        )
        .add_systems(
            Update,
            preview_camera
                .after(preview_clock)
                .before(animate)
                .run_if(resource_exists::<Playback>),
        );
    loading::track_renderer(&mut app);
    app.run();
    let error = failure
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    error.map_or(Ok(()), Err)
}

struct PreviewFrameRate;

impl Plugin for PreviewFrameRate {
    fn build(&self, app: &mut App) {
        app.add_plugins(bevy::diagnostic::FrameTimeDiagnosticsPlugin::default())
            .add_systems(Startup, spawn_frame_rate)
            .add_systems(Update, update_frame_rate);
    }
}

#[derive(Component)]
struct FrameRateText;

fn spawn_frame_rate(mut commands: Commands) {
    commands.spawn((
        FrameRateText,
        Text::new(""),
        TextFont::from_font_size(14.0),
        Visibility::Hidden,
        GlobalZIndex(100),
        Node {
            position_type: PositionType::Absolute,
            top: px(8),
            right: px(8),
            ..default()
        },
    ));
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Bevy extracts system parameters by value"
)]
fn update_frame_rate(
    keys: Res<ButtonInput<KeyCode>>,
    diagnostics: Res<bevy::diagnostic::DiagnosticsStore>,
    mut overlay: Single<(&mut Visibility, &mut Text), With<FrameRateText>>,
) {
    if keys.just_pressed(KeyCode::F12) {
        *overlay.0 = match *overlay.0 {
            Visibility::Hidden => Visibility::Visible,
            _ => Visibility::Hidden,
        };
    }
    if *overlay.0 == Visibility::Visible
        && let Some(fps) = diagnostics
            .get(&bevy::diagnostic::FrameTimeDiagnosticsPlugin::FPS)
            .and_then(bevy::diagnostic::Diagnostic::smoothed)
    {
        overlay.1.set_if_neq(Text::new(format!("{fps:.0} FPS")));
    }
}

#[cfg(test)]
#[test]
fn preview_frame_rate_starts_hidden_and_f12_toggles_it() {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::diagnostic::DiagnosticsPlugin,
        PreviewFrameRate,
    ))
    .init_resource::<ButtonInput<KeyCode>>();
    let visibility = |world: &mut World| {
        *world
            .query_filtered::<&Visibility, With<FrameRateText>>()
            .single(world)
            .unwrap()
    };
    app.update();
    assert_eq!(visibility(app.world_mut()), Visibility::Hidden);
    for expected in [Visibility::Visible, Visibility::Hidden] {
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::F12);
        app.update();
        assert_eq!(visibility(app.world_mut()), expected);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
    }
}

pub(super) fn headless(
    simulation: Simulation,
    title: String,
    fps: u16,
    resolution: crate::resolution::Resolution,
) -> (App, Handle<Image>) {
    let mut app = app(simulation, title);
    app.add_plugins(
        DefaultPlugins
            .set(WindowPlugin {
                primary_window: None,
                exit_condition: ExitCondition::DontExit,
                ..default()
            })
            .set(RenderPlugin {
                synchronous_pipeline_compilation: true,
                ..default()
            })
            // Adapter details would bury export progress; RUST_LOG still raises it.
            .set(bevy::log::LogPlugin {
                level: bevy::log::Level::WARN,
                ..default()
            })
            .disable::<WinitPlugin>()
            .disable::<PipelinedRenderingPlugin>(),
    );
    app.add_plugins((ordering::StableTransparency, neon::NeonPlugin));
    let mut image = Image::new_target_texture(
        u32::from(resolution.width),
        u32::from(resolution.height),
        TextureFormat::Rgba8UnormSrgb,
        None,
    );
    image.asset_usage = RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD;
    let target = app.world_mut().resource_mut::<Assets<Image>>().add(image);
    app.insert_resource(ExportResolution(resolution))
        .insert_resource(SceneTarget(target.clone().into()))
        .insert_resource(Frame { index: 0, fps });
    (app, target)
}

#[derive(Resource)]
struct ExportResolution(crate::resolution::Resolution);

fn scale_ui(
    windows: Query<&Window>,
    export: Option<Res<ExportResolution>>,
    settings: Option<Res<settings::Settings>>,
    mut scale: ResMut<UiScale>,
) {
    let settings = settings.map(Res::into_inner);
    let height = windows.iter().next().map_or_else(
        || export.map_or(720.0, |size| f32::from(size.0.height)),
        |window| {
            settings.map_or_else(
                || window.height(),
                |settings| settings.logical_height(window),
            )
        },
    );
    let next = crate::resolution::ui_scale(height);
    if scale.0.to_bits() != next.to_bits() {
        scale.0 = next;
    }
}

fn camera_ui_scale(camera: &Camera) -> f32 {
    crate::resolution::ui_scale(
        camera.logical_viewport_size().map_or(720.0, |size| size.y),
    )
}

fn reference_viewport(camera: &Camera) -> Vec2 {
    camera
        .logical_viewport_size()
        .unwrap_or(model::framing::VIEWPORT)
        / camera_ui_scale(camera)
}

fn project_point(
    camera: &Camera,
    transform: &GlobalTransform,
    point: Vec3,
) -> Option<Vec2> {
    let origin = camera.logical_viewport_rect()?.min;
    Some(
        (camera.world_to_viewport(transform, point).ok()? - origin)
            / camera_ui_scale(camera),
    )
}

#[cfg(test)]
mod scaling_tests {
    use super::*;

    #[test]
    fn window_resize_and_display_scaling_keep_720_ui_rows() {
        let mut app = App::new();
        app.init_resource::<UiScale>().add_systems(Update, scale_ui);
        let entity = app.world_mut().spawn(Window::default()).id();
        for (width, height) in [
            (1280, 720),
            (1920, 1080),
            (3840, 2160),
            (2560, 1600),
            (3440, 1440),
            (5120, 1440),
        ] {
            for dpi in [1.0, 1.25, 1.5, 2.0] {
                let mut window = app.world_mut().get_mut::<Window>(entity).unwrap();
                window.resolution.set_scale_factor(dpi);
                window.resolution.set_physical_resolution(width, height);
                app.update();
                let scale = app.world().resource::<UiScale>().0;
                let camera = Camera {
                    computed: bevy::camera::ComputedCameraValues {
                        target_info: Some(bevy::camera::RenderTargetInfo {
                            physical_size: UVec2::new(width, height),
                            scale_factor: dpi,
                        }),
                        ..default()
                    },
                    ..default()
                };
                assert!((camera_ui_scale(&camera) - scale).abs() < 0.001);
                assert!((reference_viewport(&camera).y - 720.0).abs() < 0.001);
                let window = app.world().get::<Window>(entity).unwrap();
                assert!((window.height() / scale - 720.0).abs() < 0.001);
                let physical_height = window.height() * dpi;
                assert!((scale * dpi - physical_height / 720.0).abs() < 0.001);
                assert!(
                    (window.width() / scale / 720.0 - window.width() / window.height())
                        .abs()
                        < 0.001
                );
            }
        }
    }

    #[test]
    fn export_uses_the_same_ui_scale_as_a_window() {
        let mut app = App::new();
        app.init_resource::<UiScale>().add_systems(Update, scale_ui);
        app.insert_resource(ExportResolution("3840x2160".parse().unwrap()));
        app.update();
        assert_eq!(app.world().resource::<UiScale>().0, 3.0);
    }
}

fn setup_field(world: &mut World) {
    let field = world.resource::<Playback>().0.field_space();
    let root = world.spawn((field.transform(), Visibility::default())).id();
    world.insert_resource(FieldRoot(root));
}

fn setup(world: &mut World) {
    let target = world.resource::<SceneTarget>().0.clone();
    let exporting = matches!(&target, RenderTarget::Image(_));
    let mut camera = world.spawn((
        Camera3d::default(),
        Hdr,
        target.clone(),
        Tonemapping::None,
        DebandDither::Disabled,
        Transform::from_xyz(6.0, 9.5, 12.0).looking_at(Vec3::ZERO, Vec3::NEG_Z),
        SceneCamera,
    ));
    // Indirect GPU compaction can reorder translucent instances within a batch.
    if exporting {
        camera.insert(NoIndirectDrawing);
    }
    let camera = camera.id();
    let mut avatar_camera = world.spawn((
        Camera3d {
            depth_load_op: Camera3dDepthLoadOp::Clear(0.0),
            ..default()
        },
        Hdr,
        Camera {
            order: 1,
            clear_color: ClearColorConfig::None,
            ..default()
        },
        target,
        RenderLayers::layer(AVATAR_LAYER),
        Tonemapping::None,
        DebandDither::Disabled,
        AvatarCamera,
    ));
    if exporting {
        avatar_camera.insert(NoIndirectDrawing);
    }
    setup_field(world);
    let theme = world.resource::<Playback>().0.theme().clone();
    let palette = Palette::new(world, &theme);
    repository_regions(world);
    titles::setup(world);
    environment::setup(world, theme.name, palette.glyph_mesh.clone());
    world.insert_resource(palette);
    let repository_labels = world.resource::<Playback>().0.layout().repositories.len();
    grow_labels(world, LABELS, &theme, camera);
    for _ in 0..crate::diff_samples::PER_COMMIT {
        world.spawn((
            Text::new(""),
            TextFont::from_font_size(24.0),
            UiTransform::default(),
            TextColor(theme.diff_added),
            BackgroundColor(theme.diff_background()),
            theme.label_shadow,
            TextLayout::new(Justify::Left, bevy::text::LineBreak::NoWrap),
            Node {
                position_type: PositionType::Absolute,
                ..default()
            },
            ZIndex(1),
            Visibility::Hidden,
            UiTargetCamera(camera),
            DiffSample,
        ));
    }
    setup_caption(world, camera, repository_labels);
    world.init_resource::<Assets<Font>>();
    styling::setup(world, &theme);
}

fn setup_caption(world: &mut World, camera: Entity, repository_labels: usize) {
    if repository_labels > 0 {
        heading(
            world,
            camera,
            "CODESTRAND",
            crate::model::caption::HEADING_LEFT,
            0.0,
            crate::model::caption::HEADING_SIZE,
        );
    } else {
        let title = world.resource::<Title>().0.clone();
        heading(world, camera, "CODESTRAND", 28.0, 28.0, 30.0);
        heading(world, camera, &title, 28.0, 68.0, 16.0);
    }
    caption::setup(world, camera);
}
fn repository_glass_material(theme: &Theme, index: usize) -> StandardMaterial {
    StandardMaterial {
        base_color: theme.repository_tint(index),
        alpha_mode: AlphaMode::Blend,
        unlit: true,
        ..default()
    }
}
fn recolor_repository_regions(world: &mut World, theme: &Theme) {
    let regions: Vec<_> = world
        .query::<(
            &RepositoryGlass,
            &MeshMaterial3d<StandardMaterial>,
            Option<&LifecycleMaterial>,
        )>()
        .iter(world)
        .map(|(region, material, lifecycle)| {
            let base = lifecycle.map_or(&material.0, |fade| &fade.original);
            (region.0, base.clone())
        })
        .collect();
    let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
    for (index, handle) in regions {
        *materials
            .get_mut(&handle)
            .expect("repository glass material") =
            repository_glass_material(theme, index);
    }
}

fn glass_positions(tile: Option<crate::layout::packing::Tile>) -> Vec<[f32; 3]> {
    let corners = tile
        .map_or([Vec2::ZERO; 4], crate::layout::packing::Tile::corners)
        .map(model::framing::field_to_world);
    [0, 1, 2, 0, 2, 3]
        .map(|i| [corners[i].x, model::framing::GLASS_BOTTOM, corners[i].y])
        .to_vec()
}

fn repository_regions(world: &mut World) {
    let simulation = &world.resource::<Playback>().0;
    if !matches!(
        simulation.repository_boundary,
        crate::repositories::Boundary::Glass
    ) {
        return;
    }
    let regions = simulation.layout().repositories.clone();
    let trails = simulation.repository_trails();
    for (index, region) in regions.iter().enumerate() {
        let material =
            repository_glass_material(world.resource::<Playback>().0.theme(), index);
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(material);
        let mut positions = glass_positions(region.tile);
        for &(_, tail) in trails.iter().filter(|(repository, _)| *repository == index) {
            positions.extend(glass_positions(Some(tail)));
        }
        let normals = vec![[0.0, 1.0, 0.0]; positions.len()];
        let mesh = Mesh::new(
            bevy::render::render_resource::PrimitiveTopology::TriangleList,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
        let mesh = world.resource_mut::<Assets<Mesh>>().add(mesh);
        spawn_in_field(
            world,
            (
                RepositoryGlass(index),
                Mesh3d(mesh),
                MeshMaterial3d(material),
                Transform::IDENTITY,
                bevy::camera::visibility::NoFrustumCulling,
                if region.live {
                    Visibility::Visible
                } else {
                    Visibility::Hidden
                },
            ),
        );
    }
}
fn heading(
    world: &mut World,
    camera: Entity,
    text: &str,
    left: f32,
    top: f32,
    size: f32,
) -> Entity {
    let heading_color = world.resource::<Playback>().0.theme().heading;
    world
        .spawn((
            Text::new(text),
            TextFont::from_font_size(size),
            TextColor(heading_color),
            Node {
                position_type: PositionType::Absolute,
                left: px(left),
                top: px(top),
                ..default()
            },
            UiTargetCamera(camera),
        ))
        .id()
}

fn preview_clock(
    world: &mut World,
    mut started: Local<bool>,
    mut elapsed: Local<std::time::Duration>,
    mut pending: Local<Option<std::time::Duration>>,
    mut looping: Local<bool>,
) {
    preview_theme(world);
    let keys = world.resource::<ButtonInput<KeyCode>>();
    let factor = if keys.just_pressed(KeyCode::BracketRight) {
        Some(2.0)
    } else if keys.just_pressed(KeyCode::BracketLeft) {
        Some(0.5)
    } else {
        None
    };
    if let Some(factor) = factor {
        world.resource_mut::<Playback>().0.change_rate(factor);
    }
    let multiplier = world.resource::<Playback>().0.playback_multiplier();
    // The update that first has a simulation also carries the time spent planning it.
    let delta = if std::mem::replace(&mut *started, true) {
        world.resource::<Time<Real>>().delta().mul_f32(multiplier)
    } else {
        std::time::Duration::ZERO
    };
    let mut next = pending.unwrap_or(*elapsed + delta);
    let fps = world.resource::<Frame>().fps;
    if !ready_preview(world, model::preview_frame(next, fps), fps) {
        *pending = Some(next);
        return;
    }
    let frames = world
        .resource::<Playback>()
        .0
        .frames(fps)
        .unwrap_or(u32::MAX);
    let period_nanos = (u128::from(frames) * 1_000_000_000).div_ceil(u128::from(fps));
    if world.resource::<Playback>().0.planning_complete()
        && next.as_nanos() >= period_nanos
    {
        next = std::time::Duration::from_nanos(
            u64::try_from(next.as_nanos() % period_nanos)
                .expect("loop period fits in u64 nanoseconds"),
        );
        *looping = true;
        if !ready_preview(world, model::preview_frame(next, fps), fps) {
            *pending = Some(next);
            return;
        }
    }
    if std::mem::take(&mut *looping) {
        world.resource_mut::<Playback>().0.restart();
        reset_scene_pools(world);
    }
    *pending = None;
    *elapsed = next;
    world.resource_mut::<Frame>().index = model::preview_frame(*elapsed, fps);
}

fn preview_direction(
    keys: &ButtonInput<KeyCode>,
) -> Option<crate::theme::ThemeDirection> {
    if keys.just_pressed(KeyCode::Period) {
        Some(crate::theme::ThemeDirection::Next)
    } else if keys.just_pressed(KeyCode::Comma) {
        Some(crate::theme::ThemeDirection::Previous)
    } else {
        None
    }
}

#[derive(Resource)]
struct PendingTheme {
    name: crate::theme::ThemeName,
    task: bevy::tasks::Task<(RasterGlyphs, environment::Textures)>,
}

struct RasterGlyphs {
    images: Vec<Image>,
    indices: Vec<usize>,
}

impl RasterGlyphs {
    fn install(self, world: &mut World) -> Vec<Handle<Image>> {
        let mut assets = world.resource_mut::<Assets<Image>>();
        let handles: Vec<_> = self
            .images
            .into_iter()
            .map(|image| assets.add(image))
            .collect();
        self.indices
            .into_iter()
            .map(|index| handles[index].clone())
            .collect()
    }
}

fn raster_glyphs(theme: &Theme) -> RasterGlyphs {
    let mut shared = HashMap::new();
    let mut images = Vec::new();
    let indices = theme
        .glyphs
        .iter()
        .map(|glyph| {
            let svg = theme.glyph_svg(glyph.svg);
            *shared.entry(svg).or_insert_with_key(|svg| {
                let index = images.len();
                images.push(themed_glyph_image(svg, theme));
                index
            })
        })
        .collect();
    RasterGlyphs { images, indices }
}

fn preview_theme(world: &mut World) {
    // A settings request made while a theme is rasterizing is dropped, like a key press.
    let requested = world
        .remove_resource::<settings::RequestedTheme>()
        .map(|request| request.0);
    if let Some(mut pending) = world.get_resource_mut::<PendingTheme>() {
        if let Some((glyphs, textures)) =
            bevy::tasks::futures::check_ready(&mut pending.task)
        {
            let name = pending.name;
            let handles = glyphs.install(world);
            world
                .resource_mut::<Palette>()
                .glyph_textures
                .push((name, handles));
            environment::install(world, name, textures);
            world.remove_resource::<PendingTheme>();
            switch_theme(world, name);
        }
        return;
    }
    let current = world.resource::<Playback>().0.theme().name;
    let Some(name) = preview_direction(world.resource::<ButtonInput<KeyCode>>())
        .map(|direction| current.cycle(direction))
        .or(requested)
        .filter(|name| *name != current)
    else {
        return;
    };
    if world.contains_resource::<PreviewCamera>()
        && !world
            .resource::<Palette>()
            .glyph_textures
            .iter()
            .any(|(loaded, _)| *loaded == name)
    {
        let task = bevy::tasks::AsyncComputeTaskPool::get().spawn(async move {
            let theme = name.build();
            (raster_glyphs(&theme), environment::Textures::raster(name))
        });
        world.insert_resource(PendingTheme { name, task });
        return;
    }
    switch_theme(world, name);
}

fn cache_glyphs(world: &mut World, theme: &Theme) {
    world.resource_scope(|world, mut palette: Mut<Palette>| {
        if !palette
            .glyph_textures
            .iter()
            .any(|(name, _)| *name == theme.name)
        {
            palette
                .glyph_textures
                .extend(Palette::preload_glyphs(world, theme));
        }
    });
}

fn reshape_meshes(world: &mut World, palette: &Palette, theme: &Theme) {
    let faces: Vec<_> = world
        .query_filtered::<&Mesh3d, With<PortraitFace>>()
        .iter(world)
        .map(|mesh| mesh.0.clone())
        .collect();
    let mut meshes = world.resource_mut::<Assets<Mesh>>();
    let mut reshape = |handles: &mut dyn Iterator<Item = &Handle<Mesh>>, mesh: Mesh| {
        for handle in handles {
            *meshes
                .get_mut(handle)
                .expect("palette meshes remain allocated") = mesh.clone();
        }
    };
    reshape(
        &mut palette.avatar_spheres.iter(),
        styling::avatar_mesh(theme),
    );
    reshape(
        &mut std::iter::once(&palette.disc)
            .chain(&palette.avatar_discs)
            .chain(&faces),
        Circle::new(theme.avatar_radius).into(),
    );
    reshape(
        &mut std::iter::once(&palette.membership_mesh)
            .chain(palette.directory_rings.iter().flatten()),
        styling::ring_mesh(theme, theme.membership_radii),
    );
    reshape(
        &mut std::iter::once(&palette.activity_mesh),
        styling::ring_mesh(theme, theme.activity_radii),
    );
}

pub(super) fn switch_theme(world: &mut World, name: crate::theme::ThemeName) {
    let theme = name.build();
    cache_glyphs(world, &theme);
    world.resource_mut::<Playback>().0.set_theme(theme.clone());
    for mut visual in world.query::<&mut FileVisual>().iter_mut(world) {
        visual.glyph_theme = None;
    }
    world.resource_scope(|world, palette: Mut<Palette>| {
        reshape_meshes(world, &palette, &theme);
        let replacements = [
            (&palette.edge, &theme.edge),
            (&palette.descending, &theme.descending),
            (&palette.rising, &theme.rising),
        ]
        .into_iter()
        .chain(palette.avatars.iter().zip(&theme.avatars))
        .chain(palette.glass.iter().zip(&theme.glass))
        .chain(
            palette
                .directories
                .iter()
                .flatten()
                .zip(theme.directories.iter().flatten()),
        );
        let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
        for (handle, replacement) in replacements {
            *materials
                .get_mut(handle)
                .expect("palette material remains allocated") = replacement.clone();
        }
        if let (Some((handle, _)), Some(tile)) = (&palette.tile, &theme.file_tile) {
            *materials
                .get_mut(handle)
                .expect("palette tile material remains allocated") =
                tile.material.clone();
        }
        let textures = &palette
            .glyph_textures
            .iter()
            .find(|(name, _)| *name == theme.name)
            .expect("every registered theme has preloaded textures")
            .1;
        for (handles, texture) in palette.heat_glyphs.iter().zip(textures) {
            for (bucket, handle) in (1_u16..32).zip(handles) {
                *world
                    .resource_mut::<Assets<StandardMaterial>>()
                    .get_mut(handle)
                    .expect("heat bucket") = glyph_material(&theme, texture, bucket);
            }
        }
        for (handle, texture) in palette.glyphs.iter().zip(textures) {
            *world
                .resource_mut::<Assets<StandardMaterial>>()
                .get_mut(handle)
                .expect("palette glyph material remains allocated") =
                glyph_material(&theme, texture, 0);
        }
    });
    recolor_repository_regions(world, &theme);
    world.insert_resource(ClearColor(theme.clear));
    environment::apply(world, name);
    if world.contains_resource::<styling::Styles>() {
        styling::apply(world, &theme);
    }
    recolor_text(world, &theme);
}

fn recolor_text(world: &mut World, theme: &Theme) {
    for mut color in world
        .query_filtered::<&mut TextColor, (
            Without<Label>,
            Without<DiffSample>,
            Without<settings::SettingsText>,
        )>()
        .iter_mut(world)
    {
        color.0 = theme.heading;
    }
    for mut shadow in world
        .query_filtered::<&mut TextShadow, With<Label>>()
        .iter_mut(world)
    {
        *shadow = theme.label_shadow;
    }
}

fn themed_glyph_image(svg: &str, theme: &Theme) -> Image {
    let mut image = glyph_image(svg, theme.raster_settings());
    if let Some(ink) = theme.glyph_ink {
        let pixels = image.data.as_mut().expect("glyph pixels");
        let mut offset = 0;
        for level in 0..image.texture_descriptor.mip_level_count {
            let size = u32::from(theme.glyph_texture.size) >> level;
            let length = usize::try_from(size * size * 4).expect("small glyph");
            let mip = &mut pixels[offset..offset + length];
            let source = image::RgbaImage::from_raw(size, size, mip.to_vec())
                .expect("glyph dimensions");
            let glow = image::imageops::blur(&source, 1.5);
            for (pixel, blurred) in
                mip.as_chunks_mut::<4>().0.iter_mut().zip(glow.pixels())
            {
                let luminance = (54 * u32::from(pixel[0])
                    + 183 * u32::from(pixel[1])
                    + 19 * u32::from(pixel[2]))
                    / 256;
                let strength = 48 + 207 * luminance / 255;
                for (channel, tint) in pixel[..3].iter_mut().zip(ink) {
                    *channel = u8::try_from(u32::from(tint) * strength / 255)
                        .expect("tinted channel fits in a byte");
                }
                pixel[3] = pixel[3].max(blurred[3] / 2);
            }
            offset += length;
        }
    }
    image
}

fn preview_camera(world: &mut World, mut navigation: Local<navigation::State>) {
    let input = navigation.read(world);
    let dt = world.resource::<Time<Real>>().delta_secs();
    world.resource_scope(|world, mut camera: Mut<PreviewCamera>| {
        let projection = camera_projection(world);
        let simulation = &world.resource::<Playback>().0;
        let view = projection.map_or_else(
            || simulation.world_view(),
            |(fov, viewport)| simulation.view_for_projection(fov, viewport),
        );
        camera.update_in_field(
            &input,
            view,
            simulation.avatars(),
            simulation.field_space(),
            dt,
        );
        let (eye, _) = camera.pose();
        let mut query = world.query_filtered::<&mut Transform, With<SceneCamera>>();
        if let Ok(mut transform) = query.single_mut(world) {
            *transform =
                Transform::from_translation(eye).with_rotation(camera.rotation());
        }
    });
    environment::place_ground(world);
    world.resource_scope(|world, playback: Mut<Playback>| {
        environment::place_tile_floor(world, &playback.0);
    });
}

pub(super) fn animate(world: &mut World) {
    let waiting = world
        .get_resource::<PlanningWait>()
        .is_some_and(|wait| wait.0);
    let restored = restore_lifecycle_materials(world);
    let frame = world.resource::<Frame>();
    let (index, fps) = (frame.index, frame.fps);
    world.resource_scope(|world, mut playback: Mut<Playback>| {
        if !waiting {
            playback.0.advance_to(index, fps);
        }
        let camera = place_camera(world, &playback.0);
        let eye = playback.0.field_space().to_planner(camera.translation);
        playback
            .0
            .set_ray_view(model::RayView::new(eye, *camera.forward()));
        world.resource_scope(|world, palette: Mut<Palette>| {
            world.resource_scope(|world, mut pools: Mut<Pools>| {
                let simulation = &playback.0;
                environment::place_ground(world);
                sync_lod(world, &mut pools, simulation);
                if restored
                    || !pools
                        .sync_stamp
                        .as_ref()
                        .is_some_and(|stamp| stamp.matches(simulation, &pools.lod))
                {
                    sync_files(world, &palette, &mut pools, simulation);
                    sync_structure(world, &palette, &mut pools, simulation);
                    pools.sync_stamp = Some(SyncStamp::new(simulation, &pools.lod));
                }
                sync_activity(world, &palette, &mut pools, simulation);
                sync_repository_regions(world, simulation);
                environment::place_tile_floor(world, simulation);
                titles::sync(world, simulation);
            });
        });
    });
}

fn sync_lod(world: &mut World, pools: &mut Pools, simulation: &Simulation) {
    let layout = simulation.layout();
    let (focus, distance) = simulation.world_view();
    let (mut eye, mut focus) = world.get_resource::<PreviewCamera>().map_or(
        (focus + model::view_direction() * distance, focus),
        PreviewCamera::pose,
    );
    if let Some(camera) = world.get_resource::<ScriptedCamera>() {
        eye = camera.0.translation;
        focus = eye + *camera.0.forward();
    }
    if let Ok(pose) = world
        .query_filtered::<&Transform, With<SceneCamera>>()
        .single(world)
    {
        eye = pose.translation;
        focus = eye + *pose.forward();
    }
    let height = 720.0;
    let fov = world
        .query_filtered::<&Projection, With<SceneCamera>>()
        .iter(world)
        .next()
        .and_then(|projection| match projection {
            Projection::Perspective(perspective) => Some(perspective.fov),
            _ => None,
        })
        .unwrap_or(std::f32::consts::FRAC_PI_4);
    let seconds = if world.contains_resource::<PreviewCamera>() {
        model::Time::ZERO
            + world
                .get_resource::<Time<Real>>()
                .map_or(0.0, Time::elapsed_secs)
    } else {
        simulation.seconds()
    };
    let view = world
        .query_filtered::<(&Camera, &Transform, &Projection), With<SceneCamera>>()
        .single(world)
        .ok()
        .map(|(camera, transform, projection)| {
            let view = names::View {
                clip_from_world: projection.get_clip_from_view()
                    * transform.to_matrix().inverse()
                    * simulation.field_space().transform().to_matrix(),
                viewport: reference_viewport(camera),
            };
            let screen = (simulation.theme().name == crate::theme::ThemeName::Neon)
                .then(|| neon::Screen {
                    clip: view.clip_from_world,
                    half_viewport: camera
                        .physical_viewport_size()
                        .map_or(view.viewport, UVec2::as_vec2)
                        * 0.5,
                });
            (view, screen)
        });
    pools.lod.screen = view.as_ref().and_then(|(_, screen)| *screen);

    if simulation.collapse_directories {
        let field = simulation.field_space();
        pools.lod.sample_clocks(
            layout,
            simulation.seconds(),
            seconds,
            lod::View {
                eye: field.to_planner(eye),
                focus: field.to_planner(focus),
                height,
                fov,
            },
            field.scale(),
        );
    } else {
        pools.lod.disable(layout);
    }
    if let Some((view, _)) = view {
        pools.names.sample(simulation, &view);
        pools.lod.expand_names(layout, &pools.names.targets);
    }
    if let Some(screen) = pools.lod.screen {
        pools.glyph_scale.sample(simulation);
        pools.lod.fade_subpixel(
            layout,
            &pools.glyph_scale,
            simulation.theme().glyph_transform().scale.x,
            screen,
        );
    }
}

fn sync_repository_regions(world: &mut World, simulation: &Simulation) {
    let trails = simulation.repository_trails();
    let mut query = world.query::<(&RepositoryGlass, &Mesh3d, &mut Visibility)>();
    let updates: Vec<_> = query
        .iter_mut(world)
        .map(|(RepositoryGlass(index), mesh, mut visibility)| {
            let tile = simulation.visible_repository_tile(*index);
            *visibility = if tile.is_some() {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
            let mut positions = glass_positions(tile);
            for &(_, tail) in
                trails.iter().filter(|(repository, _)| repository == index)
            {
                positions.extend(glass_positions(Some(tail)));
            }
            (mesh.0.clone(), positions)
        })
        .collect();
    let mut meshes = world.resource_mut::<Assets<Mesh>>();
    for (handle, positions) in updates {
        if let Some(mut mesh) = meshes.get_mut(&handle) {
            mesh.insert_attribute(
                Mesh::ATTRIBUTE_NORMAL,
                vec![[0.0, 1.0, 0.0]; positions.len()],
            );
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        }
    }

    let entities: Vec<_> = world
        .query::<(Entity, &RepositoryGlass)>()
        .iter(world)
        .map(|(entity, glass)| (entity, glass.0))
        .collect();
    for (entity, repository) in entities {
        let (grey, alpha, _) = simulation.repository_effect(repository);

        fade(world, entity, grey, alpha);
    }
}
fn sync_files(
    world: &mut World,
    palette: &Palette,
    pools: &mut Pools,
    simulation: &Simulation,
) {
    let layout = simulation.layout();
    pools.glyph_scale.sample(simulation);
    pools.hues.sync(layout);
    let mut seen = 0;
    for (id, file) in layout.files() {
        let detail = pools.lod.detail[file.dir];
        if detail == 0.0 {
            if let Some(&entity) = pools.files.get(&id) {
                seen += 1;
                set_visible(world, entity, false);
            }
            continue;
        }
        let entity = *pools.files.entry(id).or_insert_with(|| {
            spawn_file(world, palette, simulation.theme(), file.name())
        });
        seen += 1;
        let (position, grey, alpha) = simulation.file_effect(id, file);
        set_visible(world, entity, alpha > 0.0);
        if let Some(mut transform) = world.get_mut::<Transform>(entity) {
            let dir = layout.dir(file.dir);
            let nominal = pools.glyph_scale.scale(dir.repository, dir.scale);
            let ratio = if dir.scale > 0.0 {
                nominal / dir.scale
            } else {
                1.0
            };
            transform.set_if_neq(
                Transform::from_translation(position)
                    .with_scale(Vec3::splat(file.draw_scale(dir) * detail * ratio)),
            );
        }
        let visual = world
            .get::<FileVisual>(entity)
            .expect("file entities are visuals");
        let (halo, current, membership) =
            (visual.halo, visual.author, visual.membership);
        let heat_material = visual.heat_material.clone();
        let glyph = visual.glyph;
        let glyph_kind = if visual.glyph_name.as_ref() != file.name()
            || visual.glyph_theme != Some(simulation.theme().name)
        {
            let glyph_kind = simulation.theme().glyph_kind(file.name());
            let mut visual = world
                .get_mut::<FileVisual>(entity)
                .expect("file entities are visuals");
            visual.glyph_kind = glyph_kind;
            visual.glyph_name = file.name().into();
            visual.glyph_theme = Some(simulation.theme().name);
            glyph_kind
        } else {
            visual.glyph_kind
        };
        let material = palette.heat_glyph(glyph_kind, file.heat);
        if heat_material != *material {
            set_material(world, glyph, material);
            world
                .get_mut::<FileVisual>(entity)
                .expect("file visual")
                .heat_material = material.clone();
        }
        let (slot, depth) = (pools.hues.slots[file.dir], layout.dir(file.dir).depth);
        set_mesh(world, membership, palette.membership_ring(slot, depth));
        set_material(world, membership, palette.directory(slot, depth));
        let glowing = if simulation.theme().blackbody {
            file.heat > 0.3
        } else {
            file.activity > 0.03
        };
        if glowing && current != Some(file.author) {
            world.entity_mut(halo).insert(MeshMaterial3d(
                palette.glass[file.author % palette.glass.len()].clone(),
            ));
            world
                .get_mut::<FileVisual>(entity)
                .expect("file entities are visuals")
                .author = Some(file.author);
        }
        if glowing && let Some(mut transform) = world.get_mut::<Transform>(halo) {
            let grow = 1.0 + simulation.theme().activity_growth * file.activity;
            *transform = simulation.theme().activity_transform;
            transform.scale *= Vec3::new(grow, grow, 1.0);
        }
        set_visible(world, halo, glowing);
        if alpha > 0.0 {
            fade(world, entity, grey, alpha);
        }
    }
    if seen != pools.files.len() {
        let mut removed: Vec<_> = pools
            .files
            .keys()
            .copied()
            .filter(|id| layout.file(*id).is_none())
            .collect();
        removed.sort_unstable();
        for id in removed {
            world.despawn(pools.files.remove(&id).expect("removed file is pooled"));
        }
    }
}

fn glyph_image(svg: &str, settings: crate::theme::GlyphTexture) -> Image {
    assert!(
        settings.size.is_power_of_two(),
        "glyph size is a positive power of two"
    );
    assert!(
        (0.0..0.5).contains(&settings.padding),
        "glyph padding leaves space for artwork"
    );
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default())
        .expect("vendored SVG glyphs are valid");
    let probe_size = settings.size.max(32);
    let probe_scale =
        f32::from(probe_size) / tree.size().width().max(tree.size().height());
    let mut probe =
        resvg::tiny_skia::Pixmap::new(u32::from(probe_size), u32::from(probe_size))
            .expect("glyph probe dimensions fit memory");
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(probe_scale, probe_scale),
        &mut probe.as_mut(),
    );
    let mut low = (probe_size, probe_size);
    let mut high = (0, 0);
    for (index, pixel) in probe.pixels().iter().enumerate() {
        if pixel.alpha() == 0 {
            continue;
        }
        let x =
            u16::try_from(index % usize::from(probe_size)).expect("probe column fits");
        let y = u16::try_from(index / usize::from(probe_size)).expect("probe row fits");
        low = (low.0.min(x), low.1.min(y));
        high = (high.0.max(x + 1), high.1.max(y + 1));
    }
    assert!(
        high.0 > low.0 && high.1 > low.1,
        "glyph has visible artwork"
    );
    let bounds = Rect::from_corners(
        Vec2::new(f32::from(low.0), f32::from(low.1)) / probe_scale,
        Vec2::new(f32::from(high.0), f32::from(high.1)) / probe_scale,
    );
    let levels = if settings.mipmaps {
        settings.size.ilog2() + 1
    } else {
        1
    };
    let mut pixels = Vec::new();
    for level in 0..levels {
        let size = settings.size >> level;
        let extent = f32::from(size);
        let scale = extent * (1.0 - 2.0 * settings.padding)
            / bounds.width().max(bounds.height());
        let transform = resvg::tiny_skia::Transform::from_row(
            scale,
            0.0,
            0.0,
            scale,
            (extent - bounds.width() * scale) * 0.5 - bounds.min.x * scale,
            (extent - bounds.height() * scale) * 0.5 - bounds.min.y * scale,
        );
        let mut pixmap =
            resvg::tiny_skia::Pixmap::new(u32::from(size), u32::from(size))
                .expect("glyph texture dimensions fit memory");
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        for pixel in pixmap.pixels() {
            let color = pixel.demultiply();
            pixels.extend_from_slice(&[
                color.red(),
                color.green(),
                color.blue(),
                color.alpha(),
            ]);
        }
    }
    let size = u32::from(settings.size);
    let mut image = Image::new_uninit(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.sampler = ImageSampler::linear();
    image.data = Some(pixels);
    image
}

fn spawn_file(
    world: &mut World,
    palette: &Palette,
    theme: &Theme,
    name: &str,
) -> Entity {
    let glyph_kind = theme.glyph_kind(name);
    let heat_material = palette.glyphs[glyph_kind].clone();
    let membership = world
        .spawn((
            Mesh3d(palette.membership_mesh.clone()),
            MeshMaterial3d(palette.edge.clone()),
            theme.membership_transform,
        ))
        .id();
    let glyph = world
        .spawn((
            Mesh3d(palette.glyph_mesh.clone()),
            MeshMaterial3d(heat_material.clone()),
            theme.glyph_transform(),
        ))
        .id();
    let halo = world
        .spawn((
            Mesh3d(palette.activity_mesh.clone()),
            MeshMaterial3d(palette.glass[0].clone()),
            theme.activity_transform,
            Visibility::Hidden,
        ))
        .id();
    let mut children = vec![membership, glyph, halo];
    if let Some((material, transform)) = &palette.tile {
        children.push(
            world
                .spawn((
                    Mesh3d(palette.cube.clone()),
                    MeshMaterial3d(material.clone()),
                    *transform,
                ))
                .id(),
        );
    }
    spawn_in_field(
        world,
        (
            Transform::default(),
            Visibility::default(),
            FileVisual {
                heat_material,
                membership,
                glyph,
                glyph_kind,
                glyph_name: name.into(),
                glyph_theme: Some(theme.name),
                halo,
                author: None,
            },
        ),
    )
    .add_children(&children)
    .id()
}

fn standard_edge_width(
    simulation: &Simulation,
    pools: &Pools,
    dir: &crate::layout::Dir,
    field_scale: f32,
) -> f32 {
    let width = simulation.theme().directory_edge_width(dir.depth)
        * pools.glyph_scale.scale(dir.repository, dir.scale);
    if dir.depth <= 2
        && let Some(tile) = simulation.layout().repositories[dir.repository].tile
    {
        let pixels = tile.pixels() * field_scale;
        let span = pixels.element_product().sqrt();
        let small_tile = ((320.0 - span) / 90.0).clamp(0.0, 1.0);
        let target_width: f32 = if dir.depth == 1 { 4.0 } else { 2.5 };
        let floor = target_width.min(pixels.min_element() / 8.0)
            * model::framing::WORLD_UNITS_PER_REFERENCE_PIXEL;
        width + small_tile * (floor - width).max(0.0)
    } else {
        width
    }
}

fn edge_transform(
    from: Vec3,
    to: Vec3,
    rise: f32,
    width: f32,
    height: f32,
    neon: bool,
) -> Transform {
    let delta = to - from;
    let length = if neon {
        delta.length() + 2.0 * neon::RADIUS * width
    } else {
        delta.length()
    };
    Transform::from_translation(from.midpoint(to) + Vec3::Y * rise)
        .looking_to(delta.normalize_or(Vec3::Z), Vec3::Y)
        .with_scale(Vec3::new(width, height, length))
}

fn sync_directory_edges(
    world: &mut World,
    palette: &Palette,
    pools: &mut Pools,
    simulation: &Simulation,
) {
    let layout = simulation.layout();
    let field_scale = simulation.field_space().scale();
    let neon = simulation.theme().name == crate::theme::ThemeName::Neon;
    let mut tile_widths: Vec<_> = if neon {
        layout
            .repositories
            .iter()
            .map(|region| neon::nominal_width(region, field_scale))
            .collect()
    } else {
        Vec::new()
    };
    pools.glyph_scale.sample(simulation);
    let edges: Vec<_> = layout
        .dirs()
        .filter_map(|(index, dir)| {
            let parent_index = dir.parent?;
            let detail = pools.lod.incoming_edge(index, parent_index);
            if !dir.has_landed_file || detail == 0.0 {
                return None;
            }
            let parent = layout.dir(parent_index);
            let height =
                palette.directory_edge_height(pools.hues.slots[index], dir.depth);
            let from = ground(parent.position) + Vec3::Y * (height - 0.05);
            let to = ground(dir.position) + Vec3::Y * (height - 0.05);
            let width_factor = if neon {
                if let Some(screen) = pools.lod.screen {
                    let rise = simulation.repository_effect(dir.repository).2;
                    let floor = screen.ribbon_floor(
                        from,
                        to,
                        rise,
                        simulation.theme().directory_edge_height,
                    );
                    tile_widths[dir.repository] =
                        tile_widths[dir.repository].max(floor);
                }
                detail
            } else {
                standard_edge_width(simulation, pools, dir, field_scale) * detail
            };
            Some((
                from,
                to,
                (pools.hues.slots[index], dir.depth),
                width_factor,
                dir.repository,
            ))
        })
        .flat_map(|(from, to, key, width, repository)| {
            styling::edge_segments(simulation.theme(), from, to)
                .into_iter()
                .map(move |(a, b)| (a, b, key, width, repository))
        })
        .collect();
    if neon {
        neon::sync_materials(world, simulation, &mut pools.neon_materials);
    }
    let pool = grow(
        world,
        &mut pools.edges,
        edges.len(),
        &palette.root_cube,
        &palette.edge,
    );
    for (entity, (from, to, (slot, depth), width, repository)) in
        pool.iter().zip(&edges)
    {
        let width = if neon {
            tile_widths[*repository] * width
        } else {
            *width
        };
        let (grey, alpha, rise) = simulation.repository_effect(*repository);
        if let Some(mut transform) = world.get_mut::<Transform>(*entity) {
            transform.set_if_neq(edge_transform(
                *from,
                *to,
                rise,
                width,
                simulation.theme().directory_edge_height,
                neon,
            ));
        }
        set_visible(world, *entity, true);
        if neon {
            set_mesh(world, *entity, &palette.neon_ribbon);
            neon::set_material(world, *entity, &pools.neon_materials[*repository]);
        } else {
            neon::restore_standard_material(world, *entity, &palette.edge);
            set_directory_mesh_and_material(world, *entity, palette, *slot, *depth);
            fade(world, *entity, grey, alpha);
        }
    }
    hide_rest(world, pool, edges.len());
}

fn sync_structure(
    world: &mut World,
    palette: &Palette,
    pools: &mut Pools,
    simulation: &Simulation,
) {
    let layout = simulation.layout();
    pools.directory_arrival_beams.clear();
    pools.hues.sync(layout);
    sync_directory_edges(world, palette, pools, simulation);
    let dirs: Vec<_> = layout.dirs().collect();
    let pool = grow(
        world,
        &mut pools.directories,
        dirs.len(),
        &palette.root_cube,
        &palette.edge,
    );
    for (entity, &(index, dir)) in pool.iter().zip(&dirs) {
        let slot = pools.hues.slots[index];
        set_mesh(world, *entity, palette.directory_cube(slot, dir.depth));
        let mut material = palette.directory(slot, dir.depth);
        let (grey, alpha, rise) = simulation.repository_effect(dir.repository);
        let detail = pools.lod.detail[index];
        let mut node_scale = dir.scale * detail;
        if dir.parent.is_none()
            && let Some(&width) = pools.lod.root_width.get(dir.repository)
            && width > 0.0
        {
            node_scale =
                node_scale.max(width / simulation.theme().directory_node_scale.x);
            material = palette.directory(dir.repository, 1);
        }
        set_material(world, *entity, material);
        let target = ground(dir.position).with_y(rise - 0.05);
        let pose = directory_arrival_position(
            simulation,
            &mut pools.directory_arrival_beams,
            index,
            target,
            node_scale > 0.0,
        );
        if let Some((position, size)) = pose
            && let Some(mut transform) = world.get_mut::<Transform>(*entity)
        {
            transform.set_if_neq(Transform::from_translation(position).with_scale(
                simulation.theme().directory_node_scale * node_scale * size,
            ));
        }
        let represented_by_edge = simulation.theme().name
            == crate::theme::ThemeName::Neon
            && dir.has_landed_file
            && dir
                .parent
                .is_some_and(|parent| pools.lod.incoming_edge(index, parent) > 0.0);
        set_visible(
            world,
            *entity,
            node_scale > 0.0 && pose.is_some() && !represented_by_edge,
        );
        fade(world, *entity, grey, alpha);
    }
    hide_rest(world, pool, dirs.len());
    let glyphs = &pools.lod.glyphs;
    let pool = grow(
        world,
        &mut pools.aggregates,
        glyphs.len(),
        &palette.folder,
        &palette.edge,
    );
    for (&entity, &index) in pool.iter().zip(glyphs) {
        let dir = layout.dir(index);
        let slot = pools.hues.slots[index];
        set_mesh(world, entity, palette.directory_folder(slot, dir.depth));
        set_material(world, entity, palette.directory(slot, dir.depth));
        let (grey, alpha, rise) = simulation.repository_effect(dir.repository);
        let mut folder = folder_transform(
            simulation.theme(),
            dir.position,
            pools.lod.size[index],
            pools.lod.glyph[index],
        );
        folder.translation.y += rise;
        let pose = directory_arrival_position(
            simulation,
            &mut pools.directory_arrival_beams,
            index,
            folder.translation,
            true,
        );
        if let Some((position, size)) = pose
            && let Some(mut transform) = world.get_mut::<Transform>(entity)
        {
            folder.translation = position;
            folder.scale *= size;
            transform.set_if_neq(folder);
        }
        set_visible(world, entity, pose.is_some());
        fade(world, entity, grey, alpha);
    }
    hide_rest(world, pool, glyphs.len());
    if world.contains_resource::<styling::Styles>() {
        styling::sync_territories(world, palette, &pools.hues.slots, simulation);
    }
}

fn directory_arrival_position(
    simulation: &Simulation,
    beams: &mut Vec<model::Beam>,
    index: usize,
    target: Vec3,
    visible: bool,
) -> Option<(Vec3, f32)> {
    let Some((beam, position, progress)) = simulation.directory_arrival(index, target)
    else {
        return Some((target, 1.0));
    };
    let beam = beam?;
    if visible {
        beams.push(beam);
    }
    Some((position, 0.15 + 0.85 * progress))
}

#[cfg(test)]
pub(super) fn directory_rays_for_test(simulation: &Simulation) -> Vec<model::Beam> {
    let mut beams = Vec::new();
    for (index, dir) in simulation.layout().dirs() {
        let rise = simulation.repository_effect(dir.repository).2;
        let _ = directory_arrival_position(
            simulation,
            &mut beams,
            index,
            ground(dir.position).with_y(rise - 0.05),
            true,
        );
    }
    beams
}

fn set_material(
    world: &mut World,
    entity: Entity,
    material: &Handle<StandardMaterial>,
) {
    if world
        .get::<MeshMaterial3d<StandardMaterial>>(entity)
        .is_some_and(|current| current.0 != *material)
    {
        world
            .entity_mut(entity)
            .insert(MeshMaterial3d(material.clone()));
    }
}

fn set_directory_mesh_and_material(
    world: &mut World,
    entity: Entity,
    palette: &Palette,
    slot: usize,
    depth: u16,
) {
    set_mesh(world, entity, palette.directory_cube(slot, depth));
    set_material(world, entity, palette.directory(slot, depth));
}

fn set_mesh(world: &mut World, entity: Entity, mesh: &Handle<Mesh>) {
    world
        .get_mut::<Mesh3d>(entity)
        .expect("palette-coloured entities have meshes")
        .set_if_neq(Mesh3d(mesh.clone()));
}

fn attach_portrait(
    world: &mut World,
    palette: &Palette,
    entity: Entity,
    avatar: &model::Avatar,
) {
    if let Some(portrait) = &avatar.portrait {
        let mut image = Image::new_uninit(
            Extent3d {
                width: 128,
                height: 128,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        );
        let mut pixels = portrait.pixels.clone();
        let mut level = image::RgbaImage::from_raw(128, 128, portrait.pixels.clone())
            .expect("portrait pixels are 128 by 128 RGBA");
        while level.width() > 1 {
            level = image::imageops::resize(
                &level,
                level.width() / 2,
                level.height() / 2,
                image::imageops::FilterType::Triangle,
            );
            pixels.extend_from_slice(level.as_raw());
        }
        image.texture_descriptor.mip_level_count = 8;
        image.data = Some(pixels);
        image.sampler = ImageSampler::linear();
        let texture = world.resource_mut::<Assets<Image>>().add(image);
        let material =
            world
                .resource_mut::<Assets<StandardMaterial>>()
                .add(StandardMaterial {
                    base_color_texture: Some(texture),
                    unlit: true,
                    alpha_mode: AlphaMode::Mask(0.5),
                    ..default()
                });
        let mut meshes = world.resource_mut::<Assets<Mesh>>();
        let disc = meshes
            .get(&palette.disc)
            .expect("palette portrait mesh remains allocated")
            .clone();
        let disc = meshes.add(disc);
        let face = world
            .spawn((
                Mesh3d(disc),
                MeshMaterial3d(material),
                Transform::from_xyz(0.0, 0.0, 0.002).with_scale(Vec3::splat(0.9)),
                RenderLayers::layer(AVATAR_LAYER),
                PortraitFace,
            ))
            .id();
        world
            .entity_mut(entity)
            .insert(PortraitDisc)
            .add_child(face);
    }
}

fn sync_activity(
    world: &mut World,
    palette: &Palette,
    pools: &mut Pools,
    simulation: &Simulation,
) {
    let avatars = simulation.avatars();
    while pools.avatars.len() < avatars.len() {
        let index = pools.avatars.len();
        let colour = index % palette.avatars.len();
        let entity = spawn_in_field(
            world,
            (
                Mesh3d(if avatars[index].portrait.is_some() {
                    palette.avatar_discs[colour].clone()
                } else {
                    palette.avatar_spheres[colour].clone()
                }),
                MeshMaterial3d(palette.avatars[colour].clone()),
                Transform::default(),
                Visibility::Hidden,
                RenderLayers::layer(AVATAR_LAYER),
                PortraitDisc,
            ),
        )
        .id();
        attach_portrait(world, palette, entity, &avatars[index]);
        pools.avatars.push(entity);
    }
    let scales = simulation.member_scales();
    let groups = simulation.groups();
    let rotation = world
        .query_filtered::<&Transform, With<SceneCamera>>()
        .single(world)
        .map_or_else(
            |_| Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            |camera| camera.rotation,
        );
    let mut rings = vec![None; avatars.len()];
    for &(lead, centre, rim, opacity) in &groups {
        if opacity > 0.0 {
            rings[lead] = Some((centre, rim));
        }
    }
    for (index, &entity) in pools.avatars.iter().enumerate() {
        let avatar = avatars.get(index);
        let presence = avatar.map_or(0.0, model::Avatar::display_presence);
        if let (Some(avatar), Some(mut transform)) =
            (avatar, world.get_mut::<Transform>(entity))
        {
            transform.translation = group_avatar_position(
                avatar.position,
                rings[simulation.avatar_group_lead(index)],
                rotation,
            );
            transform.scale = Vec3::splat(
                (presence
                    * simulation.scale()
                    * simulation.avatar_disc_scale()
                    * scales[index]
                    * avatar.projection_scale)
                    * avatar.lifecycle_scale.max(0.001),
            );
        }
        set_visible(world, entity, presence > 0.0);
        if let Some(avatar) = avatar {
            fade(world, entity, avatar.grey, presence);
        }
    }
    sync_groups(world, palette, pools, simulation.theme(), &groups);
    styling::beams(world, palette, pools, simulation);
    sync_fragments(world, palette, pools, simulation);
}

fn group_avatar_position(
    position: Vec3,
    ring: Option<(Vec3, f32)>,
    rotation: Quat,
) -> Vec3 {
    let Some((centre, rim)) = ring else {
        return position;
    };
    let offset = position - centre;
    if offset.length_squared() > rim * rim {
        return position;
    }
    centre + rotation * Vec3::new(offset.x, -offset.z, 0.0)
}

/// Rings each parked group of a commit's contributors in its author's colour.
fn sync_groups(
    world: &mut World,
    palette: &Palette,
    pools: &mut Pools,
    theme: &Theme,
    groups: &[(usize, Vec3, f32, f32)],
) {
    while pools.groups.len() < groups.len() {
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        let entity = spawn_in_field(
            world,
            (
                Mesh3d(palette.group_ring.clone()),
                MeshMaterial3d(material),
                Transform::default(),
                Visibility::Hidden,
                RenderLayers::layer(AVATAR_LAYER),
                PortraitDisc,
            ),
        )
        .id();
        pools.groups.push(entity);
    }
    for (&entity, &(author, centre, rim, opacity)) in pools.groups.iter().zip(groups) {
        let handle = world
            .get::<MeshMaterial3d<StandardMaterial>>(entity)
            .unwrap()
            .0
            .clone();
        let mut material = theme.avatars[author % theme.avatars.len()].clone();
        material.base_color = material
            .base_color
            .with_alpha(material.base_color.alpha() * opacity);
        material.alpha_mode = AlphaMode::Blend;
        *world
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&handle)
            .unwrap() = material;
        if let Some(mut transform) = world.get_mut::<Transform>(entity) {
            transform.translation = centre;
            transform.scale = Vec3::splat(rim);
        }
        set_visible(world, entity, true);
    }
    hide_rest(world, &pools.groups, groups.len());
}

fn sync_fragments(
    world: &mut World,
    palette: &Palette,
    pools: &mut Pools,
    simulation: &Simulation,
) {
    let fragments = simulation.fragments_for_detail(|dir| pools.lod.detail[dir]);
    let mut pool = std::mem::take(&mut pools.fragments);
    while pool.len() < fragments.len() {
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(simulation.theme().descending.clone());
        pool.push(
            spawn_in_field(
                world,
                (
                    Mesh3d(palette.cube.clone()),
                    MeshMaterial3d(material),
                    Transform::default(),
                    Visibility::default(),
                ),
            )
            .id(),
        );
    }
    for (entity, fragment) in pool.iter().zip(&fragments) {
        let mut material = if fragment.rising {
            simulation.theme().rising.clone()
        } else {
            simulation.theme().descending.clone()
        };
        material.base_color = material.base_color.with_alpha(fragment.alpha);
        material.alpha_mode = AlphaMode::Blend;
        let handle = world
            .get::<MeshMaterial3d<StandardMaterial>>(*entity)
            .unwrap()
            .0
            .clone();
        *world
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&handle)
            .unwrap() = material;
        if let Some(mut transform) = world.get_mut::<Transform>(*entity) {
            *transform = Transform::from_translation(fragment.position).with_scale(
                Vec3::new(0.12, 0.035, 0.2)
                    * (fragment.scale * simulation.scale().sqrt()).max(0.001),
            );
        }
        set_visible(world, *entity, fragment.scale > 0.0);
    }
    hide_rest(world, &pool, fragments.len());
    pools.fragments = pool;
}

fn place_camera(world: &mut World, simulation: &Simulation) -> Transform {
    let exporting = world.contains_resource::<ExportResolution>();
    let (focus, distance) = camera_projection(world).map_or_else(
        || simulation.world_view(),
        |(fov, viewport)| {
            if exporting {
                simulation.overview_for_projection(fov, viewport)
            } else {
                simulation.view_for_projection(fov, viewport)
            }
        },
    );
    let fitted = PreviewCamera::new((focus, distance));
    let camera = world.get_resource::<PreviewCamera>().unwrap_or(&fitted);
    let (eye, _) = camera.pose();
    let pose = world.get_resource::<ScriptedCamera>().map_or_else(
        || Transform::from_translation(eye).with_rotation(camera.rotation()),
        |camera| camera.0,
    );
    let mut query =
        world.query_filtered::<(&mut Transform, &mut Projection), With<SceneCamera>>();
    if let Ok((mut transform, mut projection)) = query.single_mut(world) {
        *transform = pose;
        if let Projection::Perspective(perspective) = &mut *projection {
            perspective.far = (distance * 4.0).max(1000.0);
        }
    }
    pose
}

fn camera_projection(world: &mut World) -> Option<(f32, Vec2)> {
    let mut query = world.query_filtered::<(&Camera, &Projection), With<SceneCamera>>();
    query.single(world).ok().and_then(|(camera, projection)| {
        let Projection::Perspective(projection) = projection else {
            return None;
        };
        Some((projection.fov, reference_viewport(camera)))
    })
}

fn spawn_in_field(world: &mut World, bundle: impl Bundle) -> EntityWorldMut<'_> {
    let root = world.get_resource::<FieldRoot>().map(|root| root.0);
    let mut entity = world.spawn(bundle);
    if let Some(root) = root {
        entity.insert(ChildOf(root));
    }
    entity
}

fn grow<'a>(
    world: &mut World,
    pool: &'a mut Vec<Entity>,
    needed: usize,
    mesh: &Handle<Mesh>,
    material: &Handle<StandardMaterial>,
) -> &'a [Entity] {
    while pool.len() < needed {
        pool.push(
            spawn_in_field(
                world,
                (
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(material.clone()),
                    Transform::default(),
                    Visibility::Hidden,
                ),
            )
            .id(),
        );
    }
    pool
}

fn hide_rest(world: &mut World, pool: &[Entity], used: usize) {
    for &entity in &pool[used.min(pool.len())..] {
        set_visible(world, entity, false);
    }
}

fn set_visible(world: &mut World, entity: Entity, visible: bool) {
    let wanted = if visible {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    if let Some(mut visibility) = world.get_mut::<Visibility>(entity)
        && *visibility != wanted
    {
        *visibility = wanted;
    }
}

fn place_beam(world: &mut World, entity: Entity, from: Vec3, to: Vec3, width: f32) {
    let delta = to - from;
    if let Some(mut transform) = world.get_mut::<Transform>(entity) {
        *transform = Transform::from_translation((from + to) * 0.5)
            .with_rotation(Quat::from_rotation_arc(
                Vec3::Y,
                delta.normalize_or(Vec3::Y),
            ))
            .with_scale(Vec3::new(
                width.max(0.001),
                delta.length().max(0.001),
                width.max(0.001),
            ));
    }
    set_visible(world, entity, width > 0.0);
}

fn ground(point: Vec2) -> Vec3 {
    Vec3::new(point.x, 0.0, point.y)
}

#[cfg(test)]
pub(super) fn assert_birth_visibility_for_test(
    simulation: Simulation,
    repository: usize,
    arrival: u32,
) {
    let mut world = World::new();
    world.insert_resource(Playback(simulation));
    world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
    world.insert_resource(Title("birth".into()));
    world.insert_resource(Frame { index: 0, fps: 60 });
    world.init_resource::<Pools>();
    world.init_resource::<Assets<Mesh>>();
    world.init_resource::<Assets<Image>>();
    world.init_resource::<Assets<StandardMaterial>>();
    setup(&mut world);
    let mut displayed = 0;
    for index in 0..=arrival + 120 {
        world.resource_mut::<Frame>().index = index;
        animate(&mut world);
        let pools = world.resource::<Pools>();
        let layout = world.resource::<Playback>().0.layout();
        let visible = |entity: Entity| {
            world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
                && world
                    .get::<Transform>(entity)
                    .is_some_and(|transform| transform.scale.abs().min_element() > 0.0)
        };
        let files = layout
            .files()
            .filter(|(id, file)| {
                layout.dir(file.dir).repository == repository
                    && pools.files.get(id).is_some_and(|&entity| visible(entity))
            })
            .count();
        let dirs = pools
            .directories
            .iter()
            .zip(layout.dirs())
            .filter(|(entity, (_, dir))| {
                dir.repository == repository && visible(**entity)
            })
            .count();
        if index < arrival {
            assert_eq!(
                (files, dirs),
                (0, 0),
                "early content: repo={repository} tick={index} service={arrival}"
            );
        } else {
            displayed += files;
        }
    }
    assert!(displayed > 0);
}

#[cfg(test)]
fn pane_visibility_views(
    tile: crate::layout::packing::Tile,
) -> [(&'static str, Transform); 4] {
    let [a, _, b, _] = tile.ground();
    let size = (b - a).abs();
    let center = ground(a.midpoint(b)).with_y(model::framing::GLASS_BOTTOM);
    let eye =
        |x, height, z| center + Vec3::new(x * size.x, height * size.y, z * size.y);
    [
        (
            "overview",
            Transform::from_translation(eye(0.0, 3.0, 0.0))
                .looking_at(center, Vec3::NEG_Z),
        ),
        (
            "zoom",
            Transform::from_translation(eye(0.0, 0.35, 0.0))
                .looking_at(center, Vec3::NEG_Z),
        ),
        (
            "oblique",
            Transform::from_translation(eye(-0.34, 0.22, 0.32))
                .looking_at(center, Vec3::Y),
        ),
        (
            "low",
            Transform::from_translation(eye(-0.34, 0.07, 0.0))
                .looking_at(center, Vec3::Y),
        ),
    ]
}

fn grow_labels(world: &mut World, needed: usize, theme: &Theme, camera: Entity) {
    let existing = world
        .query_filtered::<Entity, With<Label>>()
        .iter(world)
        .count();
    if existing >= needed {
        return;
    }
    let font = world
        .query_filtered::<&TextFont, With<Label>>()
        .iter(world)
        .next()
        .cloned()
        .unwrap_or_else(|| TextFont::from_font_size(14.0));
    for _ in existing..needed {
        world.spawn((
            Text::new(""),
            font.clone(),
            TextColor(theme.label),
            BackgroundColor(theme.label_background()),
            theme.label_border(),
            Node {
                position_type: PositionType::Absolute,
                padding: UiRect::axes(px(3.0), px(1.0)),
                border: UiRect::all(px(
                    if theme.label_style == crate::theme::LabelStyle::Bevelled {
                        2.0
                    } else {
                        0.0
                    },
                )),
                ..default()
            },
            theme.label_shadow,
            ZIndex::default(),
            Visibility::Hidden,
            UiTargetCamera(camera),
            Label,
        ));
    }
}

fn place_labels(
    mut wanted: Vec<(model::Label, Vec2, f32)>,
    height: f32,
    viewport: Vec2,
) -> Vec<(model::Label, Vec2, f32)> {
    wanted.retain(|(label, ..)| {
        label.opacity
            > if label.kind == model::LabelKind::Avatar {
                0.0
            } else {
                0.001
            }
    });
    wanted.sort_by(|(a, ..), (b, ..)| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| b.priority.total_cmp(&a.priority))
    });
    let mut placed: Vec<Rect> = Vec::new();
    let mut chosen = Vec::new();
    let mut optional = 0;
    for (label, point, distance) in wanted {
        let limited = matches!(
            label.kind,
            model::LabelKind::Landmark | model::LabelKind::Activity
        );
        if limited && optional == LABELS {
            continue;
        }
        let rect = model::label_rect(point, &label.text, label.scale, height);
        if rect.min.y < model::caption::BAR_HEIGHT + model::caption::BUFFER
            || (rect.max.y > model::caption::MULTI_TOP - model::caption::BUFFER
                && rect.min.y
                    < model::caption::MULTI_TOP
                        + model::caption::BAR_HEIGHT
                        + model::caption::BUFFER)
            || (label.kind != model::LabelKind::Detail
                && (rect.min.x < 0.0
                    || rect.min.y < 0.0
                    || rect.max.x > viewport.x
                    || rect.max.y > viewport.y))
            || (!matches!(
                label.kind,
                model::LabelKind::Avatar | model::LabelKind::Detail
            ) && placed.iter().any(|other| !other.intersect(rect).is_empty()))
        {
            continue;
        }
        placed.push(rect);
        optional += usize::from(limited);
        chosen.push((label, point, distance));
    }
    chosen.sort_by(|(a, _, a_distance), (b, _, b_distance)| {
        let a_avatar = a.kind == model::LabelKind::Avatar;
        let b_avatar = b.kind == model::LabelKind::Avatar;
        a_avatar
            .cmp(&b_avatar)
            .then_with(|| a.priority.total_cmp(&b.priority))
            .then_with(|| b_distance.total_cmp(a_distance))
    });
    chosen
}
fn sync_labels(
    world: &mut World,
    chosen: Vec<(model::Label, Vec2, f32)>,
    theme: &Theme,
) {
    let overlay = world
        .query_filtered::<Entity, With<AvatarCamera>>()
        .single(world)
        .ok();
    let scene = world
        .query_filtered::<Entity, With<SceneCamera>>()
        .single(world)
        .ok();
    let mut query = world.query_filtered::<(
        &mut Text,
        &mut Node,
        &mut Visibility,
        &mut TextColor,
        &mut ZIndex,
        &mut UiTransform,
        &mut BackgroundColor,
        &mut BorderColor,
        &mut TextShadow,
        Option<&mut UiTargetCamera>,
    ), With<Label>>();
    let (emphasis_color, landmark_color) = (theme.label_emphasis, theme.label_landmark);
    let mut chosen = chosen.into_iter();
    for (
        index,
        (
            mut text,
            mut node,
            mut visibility,
            mut color,
            mut z_index,
            mut transform,
            mut background,
            mut border,
            mut shadow,
            target,
        ),
    ) in query.iter_mut(world).enumerate()
    {
        if let Some((label, point, _)) = chosen.next() {
            if let Some(mut target) = target
                && let Some(camera) = if label.kind == model::LabelKind::Avatar {
                    overlay
                } else {
                    scene
                }
            {
                target.set_if_neq(UiTargetCamera(camera));
            }
            z_index.set_if_neq(ZIndex(
                i32::try_from(index).expect("label pool fits in i32"),
            ));
            let opacity = label.opacity;
            // Bevy retains an atlas per raster size, so ease geometry around the top-left.
            transform.set_if_neq(UiTransform {
                scale: Vec2::splat(label.scale),
                translation: Val2::all(percent(50.0 * (label.scale - 1.0))),
                ..default()
            });
            let backing = if label.kind == model::LabelKind::Detail {
                theme.detail_label_background()
            } else {
                theme.label_background()
            };
            background.set_if_neq(BackgroundColor(
                backing.with_alpha(backing.alpha() * opacity),
            ));
            border.set_if_neq(faded_label_border(theme, opacity));
            let wanted_shadow = theme
                .label_shadow
                .color
                .with_alpha(theme.label_shadow.color.alpha() * opacity);
            if shadow.color != wanted_shadow {
                shadow.color = wanted_shadow;
            }
            let emphasis = label.kind != model::LabelKind::Landmark;
            let label = if theme.label_style == crate::theme::LabelStyle::SmallCaps {
                label.text.to_uppercase()
            } else {
                label.text
            };
            if text.0 != label {
                text.0 = label;
            }
            if node.left != px(point.x) || node.top != px(point.y) {
                node.left = px(point.x);
                node.top = px(point.y);
            }
            let wanted = if emphasis {
                emphasis_color.with_alpha(emphasis_color.alpha() * opacity)
            } else {
                landmark_color.with_alpha(landmark_color.alpha() * opacity)
            };
            if color.0 != wanted {
                color.0 = wanted;
            }
            visibility.set_if_neq(Visibility::Inherited);
        } else {
            visibility.set_if_neq(Visibility::Hidden);
        }
    }
}

fn faded_label_border(theme: &Theme, opacity: f32) -> BorderColor {
    let mut border = theme.label_border();
    for color in [
        &mut border.top,
        &mut border.right,
        &mut border.bottom,
        &mut border.left,
    ] {
        color.set_alpha(color.alpha() * opacity);
    }
    border
}

fn label_fits_pane(rect: Rect, pane: &names::ProjectedQuad) -> bool {
    let pane = pane.points();
    let edges = || {
        pane.iter()
            .copied()
            .zip(pane.iter().copied().cycle().skip(1))
    };
    let area: f32 = edges()
        .map(|(a, b)| (a - pane[0]).perp_dot(b - pane[0]))
        .sum();
    let corners = [
        rect.min,
        Vec2::new(rect.max.x, rect.min.y),
        rect.max,
        Vec2::new(rect.min.x, rect.max.y),
    ];
    area != 0.0
        && edges().all(|(a, b)| {
            corners
                .iter()
                .all(|&corner| (b - a).perp_dot(corner - a) * area.signum() >= 0.0)
        })
}

fn projected_panes(
    simulation: &Simulation,
    camera: &Camera,
    transform: &GlobalTransform,
) -> Vec<Option<names::ProjectedQuad>> {
    if !matches!(
        simulation.repository_boundary,
        crate::repositories::Boundary::Glass
    ) {
        return Vec::new();
    }
    let Some(viewport) = camera.logical_viewport_size() else {
        return Vec::new();
    };
    let half = viewport / (2.0 * camera_ui_scale(camera));
    let clip_from_world = camera.clip_from_view() * transform.to_matrix().inverse();
    simulation
        .layout()
        .repositories
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let tile = simulation.visible_repository_tile(index)?;
            let corners = tile.ground().map(|point| {
                clip_from_world
                    * ground(point)
                        .with_y(model::framing::GLASS_BOTTOM)
                        .extend(1.0)
            });
            let mut pane = names::project_quad(corners, &names::DEPTH_PLANES)?;
            pane.map(|point| (Vec2::ONE + point * Vec2::new(1.0, -1.0)) * half);
            Some(pane)
        })
        .collect()
}

fn label_camera(world: &mut World) -> Option<(Camera, GlobalTransform)> {
    let (camera, transform) = world
        .query_filtered::<(&Camera, &GlobalTransform), With<SceneCamera>>()
        .single(world)
        .ok()?;
    let field = world.resource::<Playback>().0.field_space();
    Some((
        camera.clone(),
        GlobalTransform::from(
            field.transform().to_matrix().inverse() * transform.to_matrix(),
        ),
    ))
}

fn labels(world: &mut World) {
    let Some((camera, transform)) = label_camera(world) else {
        return;
    };
    diff_samples(world, &camera, &transform);
    let playback = world.resource::<Playback>();
    let geometry = playback.0.theme();
    let lod = &world.resource::<Pools>().lod;
    let panes = projected_panes(&playback.0, &camera, &transform);
    let mut avatars = playback
        .0
        .avatars()
        .iter()
        .enumerate()
        .filter(|(_, avatar)| avatar.presence > 0.0);
    let wanted = playback
        .0
        .labels_with_names(
            |index| {
                lod.detail.get(index).is_none_or(|&weight| weight > 0.0)
                    || lod.glyph.get(index).is_some_and(|&weight| weight > 0.0)
            },
            &world.resource::<Pools>().names.targets,
        )
        .into_iter()
        .chain(world.resource::<Pools>().names.labels.iter().cloned())
        .filter_map(|mut label| {
            let physical_height = camera
                .physical_viewport_size()
                .map_or(720.0, |size| model::count_u32(size.y));
            let pixels_per_ui_unit = physical_height / reference_viewport(&camera).y;
            label.scale = label.kind.font_scale() / pixels_per_ui_unit;
            let (point, anchor) = if label.kind == model::LabelKind::Avatar {
                let (index, avatar) = avatars.next()?;
                if avatar.display_presence() <= 0.0 {
                    return None;
                }
                label.opacity *= avatar.display_presence() / avatar.presence;
                let position = world
                    .resource::<Pools>()
                    .avatars
                    .get(index)
                    .and_then(|&entity| world.get::<Transform>(entity))
                    .map_or(avatar.position, |pose| pose.translation);
                (
                    project_avatar_name(
                        &camera,
                        &transform,
                        &playback.0,
                        avatar,
                        position,
                        &label,
                    )?,
                    position,
                )
            } else {
                (
                    project_point(&camera, &transform, label.position)?,
                    label.position,
                )
            };
            if let Some(pane) = label.repository.and_then(|index| panes.get(index)) {
                let rect = model::label_rect(
                    point,
                    &label.text,
                    label.scale,
                    geometry.label_height,
                );
                if !label_fits_pane(rect, pane.as_ref()?) {
                    return None;
                }
            }
            let distance = transform.translation().distance_squared(anchor);
            Some((label, point, distance))
        });
    let chosen = place_labels(
        wanted.collect(),
        geometry.label_height,
        reference_viewport(&camera),
    );
    let theme = geometry.clone();
    let points: Vec<_> = chosen
        .iter()
        .map(|(label, point, _)| (*point, label.opacity))
        .collect();
    let camera_entity = world
        .query_filtered::<Entity, With<SceneCamera>>()
        .single(world)
        .expect("scene camera");
    if world.contains_resource::<styling::Styles>() {
        styling::leaders(world, &points, &theme, camera_entity);
    }
    grow_labels(world, chosen.len(), &theme, camera_entity);
    sync_labels(world, chosen, &theme);
    caption::update(world);
}

fn project_avatar_name(
    camera: &Camera,
    transform: &GlobalTransform,
    simulation: &Simulation,
    avatar: &model::Avatar,
    position: Vec3,
    label: &model::Label,
) -> Option<Vec2> {
    let body = project_point(camera, transform, position)?;
    let radius = simulation.theme().avatar_radius
        * avatar.display_presence()
        * simulation.scale()
        * simulation.avatar_disc_scale()
        * avatar.projection_scale
        * avatar.lifecycle_scale.max(0.001);
    let edge = project_point(camera, transform, position + transform.right() * radius)?;
    let size = model::label_rect(
        Vec2::ZERO,
        &label.text,
        label.scale,
        simulation.theme().label_height,
    )
    .size();
    Some(avatar.label_rect(body, size, body.distance(edge) + 2.0).min)
}

fn diff_samples(world: &mut World, camera: &Camera, transform: &GlobalTransform) {
    let playback = &world.resource::<Playback>().0;
    let theme = playback.theme();
    let sample_shadow = theme.label_shadow;
    let sample_backing = theme.diff_background();

    let mut replacements = Vec::new();
    let wanted: Vec<_> = playback
        .diff_lines_for_detail(|dir| world.resource::<Pools>().lod.detail[dir])
        .into_iter()
        .filter_map(|line| {
            let point = project_point(camera, transform, line.position)?;
            let top = project_point(
                camera,
                transform,
                line.position + transform.up() * (0.07 * line.scale),
            )?;
            let projected = point.distance(top);
            let visibility = crate::diff_samples::sample_visibility(
                projected,
                playback.diff_text_distance,
            ) * line.detail;
            if visibility == 0.0 {
                return None;
            }
            let size = projected.clamp(14.0, 20.0);
            let color = if line.sample.added {
                theme.diff_added
            } else {
                theme.diff_removed
            };
            let prefix = if line.sample.added { '+' } else { '-' };
            let text: String = line.sample.text.chars().take(88).collect();
            let columns = f32::from(
                u8::try_from(text.chars().count() + 2)
                    .expect("snippet is capped at 88 characters"),
            );
            let scale = Vec2::splat(size / 24.0);
            let extent = Vec2::new(columns * 24.0 * 0.6, 24.0 * 1.2);
            let origin = point - extent * 0.5;
            replacements.push((line.fragment, visibility));
            Some((
                format!("{prefix} {text}"),
                origin,
                scale,
                extent,
                color.with_alpha((line.alpha * 4.0).min(1.0) * visibility),
            ))
        })
        .collect();
    let fragments = world.resource::<Pools>().fragments.clone();
    for (index, opacity) in replacements {
        let entity = fragments[index];
        let handle = world
            .get::<MeshMaterial3d<StandardMaterial>>(entity)
            .unwrap()
            .0
            .clone();
        {
            let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
            let mut material = materials.get_mut(&handle).unwrap();
            material.base_color = material
                .base_color
                .with_alpha(material.base_color.alpha() * (1.0 - opacity));
            material.alpha_mode = AlphaMode::Blend;
        }
        set_visible(world, entity, opacity < 1.0);
    }
    sync_diff_samples(world, wanted, sample_shadow, sample_backing);
}

fn sync_diff_samples(
    world: &mut World,
    wanted: Vec<(String, Vec2, Vec2, Vec2, Color)>,
    sample_shadow: TextShadow,
    sample_backing: Color,
) {
    let mut wanted = wanted.into_iter();
    let mut query = world.query_filtered::<(
        &mut Text,
        &mut Node,
        &mut UiTransform,
        &mut TextColor,
        &mut TextShadow,
        &mut Visibility,
        Option<&mut BackgroundColor>,
    ), With<DiffSample>>();
    for (
        mut text,
        mut node,
        mut ui_transform,
        mut color,
        mut shadow,
        mut visibility,
        background,
    ) in query.iter_mut(world)
    {
        if let Some((value, point, scale, extent, ink)) = wanted.next() {
            text.set_if_neq(Text::new(value));
            node.left = px(point.x);
            node.top = px(point.y);
            node.width = px(extent.x);
            node.height = px(extent.y);
            ui_transform.scale = scale;
            color.set_if_neq(TextColor(ink));
            if let Some(mut background) = background {
                let backing = sample_backing;
                background.set_if_neq(BackgroundColor(
                    backing.with_alpha(backing.alpha() * ink.alpha()),
                ));
            }
            *shadow = sample_shadow;
            shadow.color = shadow.color.with_alpha(shadow.color.alpha() * ink.alpha());
            visibility.set_if_neq(Visibility::Inherited);
        } else {
            visibility.set_if_neq(Visibility::Hidden);
        }
    }
}

fn sync_avatar_camera(world: &mut World) {
    let Ok((transform, projection)) = world
        .query_filtered::<(&Transform, &Projection), With<SceneCamera>>()
        .single(world)
    else {
        return;
    };
    let (transform, projection) = (*transform, projection.clone());
    for (mut avatar_transform, mut avatar_projection) in world
        .query_filtered::<(&mut Transform, &mut Projection), With<AvatarCamera>>()
        .iter_mut(world)
    {
        *avatar_transform = transform;
        *avatar_projection = projection.clone();
    }
}

fn face_portraits(world: &mut World) {
    let rotation = world
        .query_filtered::<&Transform, With<SceneCamera>>()
        .single(world)
        .map(|transform| transform.rotation)
        .ok();
    if let Some(rotation) = rotation {
        for mut transform in world
            .query_filtered::<&mut Transform, With<PortraitDisc>>()
            .iter_mut(world)
        {
            transform.rotation = rotation;
        }
    }
}

fn ready_preview(world: &mut World, frame: u32, fps: u16) -> bool {
    if world
        .get_resource::<loading::Failure>()
        .is_some_and(|failure| {
            failure
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        })
    {
        return false;
    }
    let result = world
        .resource_mut::<Playback>()
        .0
        .prepare_frame(frame, fps, false);
    let ready = match result {
        Ok(ready) => ready,
        Err(error) => {
            loading::fail(world, error);
            false
        }
    };
    world.get_resource_or_init::<PlanningWait>().0 = !ready;
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripted_pose_reaches_scene_and_avatar_camera() {
        let simulation = Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let pose =
            Transform::from_xyz(2.0, 12.0, 0.0).looking_at(Vec3::ZERO, Vec3::NEG_Z);
        let mut world = World::new();
        world.insert_resource(ScriptedCamera(pose));
        let scene = world
            .spawn((SceneCamera, Transform::default(), Projection::default()))
            .id();
        let avatar = world
            .spawn((AvatarCamera, Transform::default(), Projection::default()))
            .id();
        place_camera(&mut world, &simulation);
        sync_avatar_camera(&mut world);
        assert_eq!(*world.get::<Transform>(scene).unwrap(), pose);
        assert_eq!(*world.get::<Transform>(avatar).unwrap(), pose);
    }

    #[test]
    fn lifecycle_greys_texture_pixels_once_and_restores_the_original_material() {
        let mut world = World::new();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let mut image = Image::new_uninit(
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        image.data = Some(vec![255, 0, 0, 255]);
        let source = world.resource_mut::<Assets<Image>>().add(image);
        let material =
            world
                .resource_mut::<Assets<StandardMaterial>>()
                .add(StandardMaterial {
                    base_color_texture: Some(source.clone()),
                    ..default()
                });
        let entity = world.spawn(MeshMaterial3d(material.clone())).id();
        lifecycle_material(&mut world, entity, 1.0, 0.5);
        let grey = grey_texture(&mut world, &source);
        assert_eq!(grey_texture(&mut world, &source), grey);
        let pixels = world
            .resource::<Assets<Image>>()
            .get(&grey)
            .unwrap()
            .data
            .as_ref()
            .unwrap();
        assert_eq!(pixels, &[53, 53, 53, 255]);
        let tinted = &world
            .get::<MeshMaterial3d<StandardMaterial>>(entity)
            .unwrap()
            .0;
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(tinted)
                .unwrap()
                .base_color
                .alpha(),
            0.5
        );
        restore_lifecycle_materials(&mut world);
        assert_eq!(
            world
                .get::<MeshMaterial3d<StandardMaterial>>(entity)
                .unwrap()
                .0,
            material
        );
    }

    #[test]
    fn flat_files_stay_upright_while_portraits_follow_the_camera() {
        for name in crate::theme::ThemeName::ALL {
            let theme = name.build();
            assert_eq!(
                theme.glyph_transform().scale.x,
                theme.glyph_transform().scale.y
            );
            let histories = (0..5)
                .map(|index| {
                    let mut events = crate::timeline::synthetic();
                    crate::repositories::namespace(&mut events, index);
                    events
                })
                .collect();
            let simulation = Simulation::with_repositories(
                crate::repositories::merge(histories),
                &model::Options::default(),
                &theme,
                &crate::contributors::Mappings::default(),
                &(0..5)
                    .map(|index| format!("repo-{index}"))
                    .collect::<Vec<_>>(),
            );
            let mut app = app(simulation, "flat glyph test".to_owned());
            let world = app.world_mut();
            world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
            world.insert_resource(Frame {
                index: 180,
                fps: 30,
            });
            world.init_resource::<Assets<Mesh>>();
            world.init_resource::<Assets<Image>>();
            world.init_resource::<Assets<StandardMaterial>>();
            setup(world);
            animate(world);
            let camera = world
                .query_filtered::<Entity, With<SceneCamera>>()
                .single(world)
                .unwrap();
            let portrait = world.spawn((PortraitDisc, Transform::default())).id();
            for rotation in [
                Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                Quat::from_euler(EulerRot::YXZ, 0.7, -0.3, 0.4),
            ] {
                world.get_mut::<Transform>(camera).unwrap().rotation = rotation;
                world.run_schedule(PostUpdate);
                assert!(
                    world
                        .get::<Transform>(portrait)
                        .unwrap()
                        .rotation
                        .abs_diff_eq(rotation, 1e-6)
                );
                let mut count = 0;
                for (visual, parent) in
                    world.query::<(&FileVisual, &Transform)>().iter(world)
                {
                    let child = world.get::<Transform>(visual.glyph).unwrap();
                    let basis = parent.rotation * child.rotation;
                    assert!(
                        basis.abs_diff_eq(theme.glyph_transform().rotation, 1e-6),
                        "{name:?}: file basis {basis:?}"
                    );
                    assert!((basis * Vec3::Z).abs_diff_eq(Vec3::Y, 1e-6));
                    assert!((basis * Vec3::Y).abs_diff_eq(Vec3::NEG_Z, 1e-6));
                    count += 1;
                }
                assert!(count > 0);
            }
        }
    }
    #[test]
    fn glyph_clearance_tracks_rings_and_transformed_tiles() {
        for (tile, expected) in [
            (None, 0.05),
            (
                Some(
                    Transform::from_xyz(0.0, 0.4, 0.0)
                        .with_scale(Vec3::new(0.8, 0.2, 0.8)),
                ),
                0.515,
            ),
            (
                Some(
                    Transform::from_xyz(0.0, 0.4, 0.0)
                        .with_scale(Vec3::new(0.8, 0.2, 0.8))
                        .with_rotation(Quat::from_rotation_z(
                            std::f32::consts::FRAC_PI_2,
                        )),
                ),
                0.815,
            ),
        ] {
            let mut theme = Theme::neon();
            theme.file_tile = tile.map(|transform| crate::theme::FileTile {
                material: StandardMaterial::default(),
                transform,
            });
            let mut world = World::new();
            world.init_resource::<Assets<Mesh>>();
            world.init_resource::<Assets<Image>>();
            world.init_resource::<Assets<StandardMaterial>>();
            let palette = Palette::new(&mut world, &theme);
            let parent = spawn_file(&mut world, &palette, &theme, "unknown");
            let glyph = world.get::<FileVisual>(parent).unwrap().glyph;
            let transform = world.get::<Transform>(glyph).unwrap();
            assert!(
                (transform.translation.y - expected).abs() < 1e-6,
                "glyph height {} should be {expected}",
                transform.translation.y
            );
            let bounds = theme.geometry();
            assert!(bounds.file_min.y <= transform.translation.y);
            assert!(bounds.file_max.y >= transform.translation.y);
        }
    }

    fn assert_sample_layout(world: &World, text: Entity, pixels: f32) {
        assert_eq!(
            world.get::<Text>(text).unwrap().0,
            format!("+ {}", "€".repeat(88))
        );
        let scale = world.get::<UiTransform>(text).unwrap().scale;
        assert_eq!(scale.x, scale.y);
        assert!(
            scale.y * 24.0 >= 14.0,
            "diff text is smaller than 14 pixels"
        );
        let width = 90.0 * 24.0 * 0.6 * scale.x;
        assert!((width - 90.0 * pixels.clamp(14.0, 20.0) * 0.6).abs() < 0.02);
    }

    #[test]
    fn changing_crowd_scale_keeps_label_raster_sizes_bounded() {
        let mut world = World::new();
        let entity = world
            .spawn((
                Text::new(""),
                TextFont::from_font_size(14.0),
                Node::default(),
                TextColor::default(),
                ZIndex::default(),
                BackgroundColor::default(),
                BorderColor::default(),
                TextShadow::default(),
                Label,
            ))
            .id();
        let theme = Theme::neon();
        let mut sizes = std::collections::HashSet::new();
        for tick in 0_u16..12_000 {
            let scale = 0.72 + 0.28 * f32::from(tick % 1000) / 999.0;
            sync_labels(
                &mut world,
                vec![(
                    model::Label {
                        repository: None,
                        position: Vec3::ZERO,
                        text: "Contributor".to_owned(),
                        kind: model::LabelKind::Avatar,
                        scale,
                        opacity: 1.0,
                        priority: 1.0,
                    },
                    Vec2::new(100.0, 200.0),
                    0.0,
                )],
                &theme,
            );
            let bevy::text::FontSize::Px(size) =
                world.get::<TextFont>(entity).unwrap().font_size
            else {
                panic!("label raster size must remain in pixels");
            };
            sizes.insert(size.to_bits());
            assert_eq!(size, 14.0);
            let transform = world.get::<UiTransform>(entity).unwrap();
            assert_eq!(transform.scale, Vec2::splat(scale));
            assert_eq!(
                transform.translation,
                Val2::all(percent(50.0 * (scale - 1.0)))
            );
        }
        assert_eq!(sizes, std::collections::HashSet::from([14.0_f32.to_bits()]));
    }

    #[test]
    fn rendered_glass_vertices_project_to_the_partition_throughout_playback() {
        use bevy::camera::{CameraProjection, PerspectiveProjection};
        let histories = (0..3)
            .map(|index| {
                let mut events = crate::timeline::synthetic();
                for event in &mut events {
                    event.seconds += i64::try_from(index).unwrap() * 86_400 * 4;
                }
                crate::repositories::namespace(&mut events, index);
                events
            })
            .collect();
        let mut simulation = Simulation::with_repositories(
            crate::repositories::merge(histories),
            &model::Options {
                seconds_per_day: 0.05,
                max_idle_seconds: 0.1,
                ..default()
            },
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
            &["One".into(), "Two".into(), "Three".into()],
        );
        simulation.repository_boundary = crate::repositories::Boundary::Glass;
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.insert_resource(Playback(simulation));
        repository_regions(&mut world);
        let mut simulation = world.remove_resource::<Playback>().unwrap().0;
        let projection = PerspectiveProjection {
            fov: model::framing::FOV,
            aspect_ratio: 16.0 / 9.0,
            ..default()
        };
        let camera = Transform::from_translation(
            model::view_direction() * model::framing::DISTANCE,
        )
        .looking_at(Vec3::ZERO, Vec3::NEG_Z);
        let clip = projection.get_clip_from_view() * camera.to_matrix().inverse();
        for frame in
            (0..model::frames_for(simulation.duration(), 60).unwrap()).step_by(7)
        {
            simulation.advance_to(frame, 60);
            sync_repository_regions(&mut world, &simulation);
            let mut query = world.query::<(&RepositoryGlass, &Mesh3d, &Visibility)>();
            for (glass, mesh, visibility) in query.iter(&world) {
                let region = &simulation.layout().repositories[glass.0];
                assert_eq!(*visibility == Visibility::Visible, region.tile.is_some());
                let Some(tile) = simulation.visible_repository_tile(glass.0) else {
                    continue;
                };
                let mesh = world.resource::<Assets<Mesh>>().get(&mesh.0).unwrap();
                let bevy::mesh::VertexAttributeValues::Float32x3(vertices) =
                    mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap()
                else {
                    panic!("glass positions");
                };
                let expected = tile.corners();
                for (vertex, index) in vertices.iter().zip([0, 1, 2, 0, 2, 3]) {
                    let projected = clip.project_point3(Vec3::from_array(*vertex));
                    let expected = model::framing::project_at(
                        model::framing::field_to_world(expected[index]),
                        model::framing::GLASS_BOTTOM,
                    );
                    assert!((projected.truncate() - expected).length() < 2e-6);
                }
            }
        }
    }

    #[test]
    fn one_world_camera_frames_small_and_large_zero_gutter_fields() {
        use bevy::camera::CameraProjection;

        let tiles = |count| {
            let mut histories = Vec::new();
            for index in 0..count {
                let mut initial = crate::timeline::synthetic().remove(0);
                initial.seconds = 0;
                initial.changes.truncate(1);
                let mut later = initial.clone();
                later.seconds = 86_400;
                let mut events = vec![initial, later];
                crate::repositories::namespace(&mut events, index);
                histories.push(events);
            }
            let mut simulation = Simulation::with_repositories(
                crate::repositories::merge(histories),
                &model::Options {
                    start: count,
                    commits: 1,
                    gutter: 0.0,
                    ..default()
                },
                &Theme::neon(),
                &crate::contributors::Mappings::default(),
                &(0..count)
                    .map(|index| format!("Repo {index}"))
                    .collect::<Vec<_>>(),
            );
            simulation.repository_boundary = crate::repositories::Boundary::Glass;
            assert_eq!(
                simulation
                    .layout()
                    .repositories
                    .iter()
                    .filter(|region| region.tile.is_some())
                    .count(),
                count
            );
            assert_eq!(
                simulation.world_view(),
                (Vec3::ZERO, model::framing::DISTANCE)
            );
            let scale = simulation.field_space().scale();
            let mut app = App::new();
            app.add_plugins(bevy::transform::TransformPlugin);
            let world = app.world_mut();
            world.init_resource::<Assets<Mesh>>();
            world.init_resource::<Assets<StandardMaterial>>();
            world.insert_resource(Playback(simulation));
            setup_field(world);
            repository_regions(world);
            app.update();
            let world = app.world_mut();
            let mut query = world.query::<(&Mesh3d, &GlobalTransform)>();
            let vertices: Vec<_> = query
                .iter(world)
                .flat_map(|(mesh, transform)| {
                    let mesh = world.resource::<Assets<Mesh>>().get(&mesh.0).unwrap();
                    let bevy::mesh::VertexAttributeValues::Float32x3(vertices) =
                        mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap()
                    else {
                        panic!("glass positions");
                    };
                    vertices.iter().map(|point| {
                        transform.transform_point(Vec3::from_array(*point))
                    })
                })
                .collect();
            assert_eq!(vertices.len(), count * 6);
            (scale, vertices)
        };

        let (small_scale, small) = tiles(1);
        let (large_scale, large) = tiles(128);
        assert_eq!(small_scale, 1.0);
        assert!(
            large_scale < 1.0,
            "large scene must grow in planner coordinates"
        );
        let camera =
            Transform::from_xyz(0.0, 60.0, 0.0).looking_at(Vec3::ZERO, Vec3::NEG_Z);
        let projection = bevy::camera::PerspectiveProjection {
            fov: model::framing::FOV,
            aspect_ratio: 16.0 / 9.0,
            ..default()
        };
        let clip = projection.get_clip_from_view() * camera.to_matrix().inverse();
        let project = |points: Vec<Vec3>| {
            points.into_iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(min, max), point| {
                    let point = clip.project_point3(point);
                    (min.min(point), max.max(point))
                },
            )
        };
        let (small_min, small_max) = project(small);
        let (large_min, large_max) = project(large);
        assert!(small_min.xy().abs_diff_eq(large_min.xy(), 0.002));
        assert!(small_max.xy().abs_diff_eq(large_max.xy(), 0.002));
    }

    #[test]
    fn glass_is_spawned_only_for_the_glass_boundary() {
        use crate::repositories::Boundary;
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.insert_resource(Playback(Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        )));
        let mut panes = |boundary| {
            world.resource_mut::<Playback>().0.repository_boundary = boundary;
            repository_regions(&mut world);
            world.query::<&RepositoryGlass>().iter(&world).count()
        };
        assert_eq!(panes(Boundary::None), 0);
        assert_eq!(panes(Boundary::Glass), 1);
    }

    #[test]
    fn repository_glass_follows_every_theme_without_moving_regions() {
        let mut events = crate::timeline::synthetic();
        crate::repositories::namespace(&mut events, 0);
        let mut simulation = Simulation::with_repositories(
            events,
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
            &["first".into(), "second".into()],
        );
        simulation.repository_boundary = crate::repositories::Boundary::Glass;
        let mut world = World::new();
        world.insert_resource(Playback(simulation));
        world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
        world.insert_resource(Title("test".into()));
        world.init_resource::<Pools>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        setup(&mut world);
        let (entity, transform, handle) = world
            .query_filtered::<(Entity, &Transform, &MeshMaterial3d<StandardMaterial>), With<RepositoryGlass>>()
            .iter(&world)
            .next()
            .map(|(entity, transform, material)| (entity, *transform, material.0.clone()))
            .unwrap();
        for name in crate::theme::ThemeName::ALL {
            switch_theme(&mut world, name);
            let theme = name.build();
            let material = world
                .resource::<Assets<StandardMaterial>>()
                .get(&handle)
                .unwrap();
            let expected = repository_glass_material(&theme, 0);
            assert_eq!(material.base_color, expected.base_color);
            assert_eq!(material.alpha_mode, expected.alpha_mode);
            assert_eq!(world.get::<Transform>(entity), Some(&transform));
        }
    }

    #[test]
    fn repository_glass_blends_without_writing_depth_in_every_theme() {
        for name in crate::theme::ThemeName::ALL {
            let theme = name.build();
            let material = repository_glass_material(&theme, 1);
            assert_eq!(material.alpha_mode, AlphaMode::Blend, "{name:?}");
            let expected = if name == crate::theme::ThemeName::Neon {
                Color::srgb_u8(0x17, 0x43, 0xac).with_alpha(0.30)
            } else {
                theme.glass[1].base_color.with_alpha(0.055)
            };
            assert_eq!(material.base_color, expected);
        }
    }
    #[test]
    fn preview_switch_loads_uncached_art_off_thread_before_applying_theme() {
        bevy::tasks::AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::new);
        let simulation = Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let camera = PreviewCamera::new(simulation.world_view());
        let mut world = World::new();
        world.insert_resource(Playback(simulation));
        world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
        world.insert_resource(Title("test".to_owned()));
        world.insert_resource(camera);
        world.init_resource::<Pools>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<ButtonInput<KeyCode>>();
        setup(&mut world);
        assert_eq!(world.resource::<Palette>().glyph_textures.len(), 1);
        world
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Period);
        preview_theme(&mut world);
        world.resource_mut::<ButtonInput<KeyCode>>().reset_all();
        assert!(world.contains_resource::<PendingTheme>());
        assert_eq!(
            world.resource::<Playback>().0.theme().name,
            crate::theme::ThemeName::Neon
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while world.contains_resource::<PendingTheme>() {
            assert!(
                std::time::Instant::now() < deadline,
                "theme worker timed out"
            );
            preview_theme(&mut world);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            world.resource::<Playback>().0.theme().name,
            crate::theme::ThemeName::Phosphor
        );
        assert_eq!(world.resource::<Palette>().glyph_textures.len(), 2);
        assert_eq!(world.resource::<Playback>().0.seconds(), 0.0);
    }

    #[test]
    fn samples_replace_prisms_and_restore_them_when_zooming_out() {
        check_sample_crossfade(
            1.0,
            &[
                (4.0, 1.0, 0.0),
                (10.0, 1.0, 0.5),
                (16.0, 1.0, 1.0),
                (10.0, 1.0, 0.5),
                (4.0, 1.0, 0.0),
            ],
        );
        check_sample_crossfade(
            4.0,
            &[
                (2.5, 1.0, 0.5),
                (4.0, 1.0, 1.0),
                (4.0, 0.5, 0.5),
                (4.0, 0.0, 0.0),
                (4.0, 1.0, 1.0),
                (1.0, 1.0, 0.0),
            ],
        );
    }

    fn check_sample_crossfade(distance: f32, cases: &[(f32, f32, f32)]) {
        let mut events = crate::timeline::synthetic();
        events.truncate(1);
        events[0].changes.truncate(1);
        events[0].changes[0].insertions = 7;
        events[0].changes[0].removals = 0;
        events[0].changes[0].samples = vec![crate::diff_samples::Sample {
            added: true,
            text: "€".repeat(120),
        }];
        let mut simulation = Simulation::new(
            events,
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        simulation.advance_to(45, 60);
        simulation.diff_text_distance = distance;
        let line = simulation.diff_lines().pop().unwrap();
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &Theme::neon());
        let text = world
            .spawn((
                Text::new(""),
                Node::default(),
                UiTransform::default(),
                TextColor::default(),
                Theme::neon().label_shadow,
                Visibility::Hidden,
                DiffSample,
            ))
            .id();
        world.insert_resource(Playback(simulation));
        for &(pixels, detail, opacity) in cases {
            let mut pools = world.remove_resource::<Pools>().unwrap_or_default();
            pools.lod.detail =
                vec![detail; world.resource::<Playback>().0.layout().dir_count()];
            world.resource_scope(|world, playback: Mut<Playback>| {
                sync_activity(world, &palette, &mut pools, &playback.0);
            });
            let prism = pools.fragments[line.fragment];
            world.insert_resource(pools);
            let extent = 0.07 * line.scale * 360.0 / pixels;
            let camera = Camera {
                computed: bevy::camera::ComputedCameraValues {
                    clip_from_view: bevy::math::proj::orthographic(
                        -extent, extent, -extent, extent, 0.1, 100.0,
                    ),
                    target_info: Some(bevy::camera::RenderTargetInfo {
                        physical_size: UVec2::splat(1000),
                        scale_factor: 1.0,
                    }),
                    ..default()
                },
                ..default()
            };
            diff_samples(
                &mut world,
                &camera,
                &GlobalTransform::from_translation(line.position + Vec3::Z * 10.0),
            );
            let handle = &world
                .get::<MeshMaterial3d<StandardMaterial>>(prism)
                .unwrap()
                .0;
            let material = world
                .resource::<Assets<StandardMaterial>>()
                .get(handle)
                .unwrap();
            assert!(
                (material.base_color.alpha() - line.alpha * (1.0 - opacity)).abs()
                    < 0.0001
            );
            assert_eq!(
                world.get::<Visibility>(prism) == Some(&Visibility::Hidden),
                opacity >= 1.0
            );
            if opacity > 0.0 {
                for alpha in [
                    world.get::<TextColor>(text).unwrap().0.alpha(),
                    world.get::<TextShadow>(text).unwrap().color.alpha(),
                ] {
                    assert!(
                        (alpha - (line.alpha * 4.0).min(1.0) * opacity).abs() < 0.0001
                    );
                }
                assert_sample_layout(&world, text, pixels);
                assert_eq!(world.get::<Visibility>(text), Some(&Visibility::Inherited));
            } else {
                assert_eq!(world.get::<Visibility>(text), Some(&Visibility::Hidden));
            }
        }
    }

    #[test]
    fn playback_starts_at_frame_zero_however_long_planning_took() {
        let simulation = Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let (_progress, updates) =
            crate::progress::Progress::channel(std::time::Duration::ZERO);
        let worker = std::thread::spawn(move || Ok((simulation, "Fixture".to_owned())));
        let mut world = World::new();
        let (_, selections) = std::sync::mpsc::channel();
        world.insert_resource(Loading::new(
            updates,
            selections,
            worker,
            std::time::Instant::now(),
        ));
        world.insert_resource(Frame { index: 0, fps: 30 });
        world.init_resource::<ButtonInput<KeyCode>>();
        world.init_resource::<Time<Real>>();
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::ZERO);
        world.add_schedule(Schedule::new(loading::Loaded));
        for _ in 0..2_000 {
            loading::poll(&mut world);
            if world.contains_resource::<loading::Preparing>() {
                loading::build_scene_for_test(&mut world);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let clock = world.register_system(preview_clock);
        for (millis, frame) in [(1_000, 0), (100, 3)] {
            world
                .resource_mut::<Time<Real>>()
                .update_with_duration(std::time::Duration::from_millis(millis));
            world.run_system(clock).unwrap();
            assert_eq!(world.resource::<Frame>().index, frame);
        }
    }

    #[test]
    fn preview_loop_preserves_overshoot_across_multiple_cycles() {
        let mut simulation = Simulation::new(
            crate::timeline::synthetic().into_iter().take(1).collect(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        assert_eq!(simulation.duration(), 3.0);
        simulation.change_rate(8.0);
        let mut app = App::new();
        app.insert_resource(Playback(simulation))
            .insert_resource(Frame { index: 0, fps: 30 })
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<Time<Real>>()
            .add_systems(Update, preview_clock);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::ZERO);
        let mut total = std::time::Duration::ZERO;
        let deltas = [
            400_000_000,
            1_250_000_000,
            225_000_000,
            1_000_000,
            4_000_000,
        ]
        .into_iter()
        .chain(std::iter::repeat_n(33_333_333, 200));
        app.update();
        for nanos in deltas {
            let delta = std::time::Duration::from_nanos(nanos);
            total += delta.mul_f32(8.0);
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .update_with_duration(delta);
            app.update();
            let remainder = std::time::Duration::from_nanos(
                u64::try_from(total.as_nanos() % 3_000_000_000).unwrap(),
            );
            let expected = model::preview_frame(remainder, 30);
            let world = app.world_mut();
            let frame = world.resource::<Frame>().index;
            assert_eq!(frame, expected, "total timeline time: {total:?}");
            world.resource_mut::<Playback>().0.advance_to(frame, 30);
            assert_eq!(
                world.resource::<Playback>().0.seconds(),
                model::tick_time(u64::from(expected) * 2),
            );
        }
    }

    #[test]
    fn preview_clock_stalls_without_skipping_or_wrapping_unplanned_history() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let release = Arc::new(AtomicBool::new(false));
        let gate = release.clone();
        let hook: model::streaming::WindowHook = Arc::new(move |index, _| {
            if index != 1 {
                return;
            }
            for _ in 0..2000 {
                if gate.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("test did not release planning worker");
        });
        let simulation = model::streaming::tests::fixture_with(
            false,
            Some(hook),
            model::TravelCap::Seconds(0.4),
        );
        let initial_duration = simulation.duration();
        let mut world = World::new();
        world.insert_resource(Playback(simulation));
        world.insert_resource(Frame { index: 0, fps: 60 });
        world.init_resource::<ButtonInput<KeyCode>>();
        world.init_resource::<ButtonInput<MouseButton>>();
        world.init_resource::<bevy::input::mouse::AccumulatedMouseScroll>();
        world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
        world.insert_resource(Title("Waiting fixture".to_owned()));
        world.init_resource::<Pools>();
        world.init_resource::<GreyTextures>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        setup(&mut world);
        let view = world.resource::<Playback>().0.world_view();
        world.insert_resource(PreviewCamera::new(view));
        world.spawn((Window::default(), bevy::window::PrimaryWindow));
        world.init_resource::<Time<Real>>();
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::ZERO);
        let clock = world.register_system(preview_clock);
        let camera = world.register_system(preview_camera);
        world.run_system(clock).unwrap();
        let waiting_frame = initial_duration.ticks(true) + 3;
        let delay = std::time::Duration::from_millis(waiting_frame * 1_000 / 60 + 1);
        let waiting_frame = model::preview_frame(delay, 60);
        for delta in [
            delay,
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(60),
        ] {
            world
                .resource_mut::<Time<Real>>()
                .update_with_duration(delta);
            world.run_system(clock).unwrap();
            assert_eq!(world.resource::<Frame>().index, 0);
            assert!(world.resource::<PlanningWait>().0);
            let before = world.resource::<PreviewCamera>().pose();
            world
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(KeyCode::KeyD);
            world.run_system(camera).unwrap();
            animate(&mut world);
            assert_ne!(world.resource::<PreviewCamera>().pose(), before);
            assert_eq!(world.resource::<Frame>().index, 0);
            assert_eq!(world.resource::<Playback>().0.seconds(), model::Time::ZERO);
            world
                .resource_mut::<ButtonInput<KeyCode>>()
                .release(KeyCode::KeyD);
        }
        release.store(true, Ordering::Release);
        for _ in 0..2000 {
            world.run_system(clock).unwrap();
            if !world.resource::<PlanningWait>().0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!world.resource::<PlanningWait>().0);
        assert_eq!(world.resource::<Frame>().index, waiting_frame);
        assert!(world.resource::<Playback>().0.duration() > initial_duration);
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::from_millis(17));
        world.run_system(clock).unwrap();
        assert_eq!(world.resource::<Frame>().index, waiting_frame + 1);
    }

    #[test]
    fn preview_surfaces_route_failure_and_worker_panic() {
        for panic in [false, true] {
            let hook: model::streaming::WindowHook =
                std::sync::Arc::new(move |index, sim| {
                    if index == 1 {
                        assert!(!panic, "forced preview worker panic");
                        sim.force_unrouteable_test();
                    }
                });
            let simulation = model::streaming::tests::fixture_with(
                false,
                Some(hook),
                model::TravelCap::None,
            );
            let mut world = World::new();
            world.insert_resource(Playback(simulation));
            world.init_resource::<Messages<AppExit>>();
            for _ in 0..2000 {
                ready_preview(&mut world, 600, 60);
                if world.contains_resource::<loading::Failure>() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let failure = world.resource::<loading::Failure>().0.lock().unwrap();
            let error = failure.as_ref().unwrap().to_string();
            assert!(
                error.contains(if panic {
                    "forced preview worker panic"
                } else {
                    "no route for commit"
                }),
                "{error}"
            );
            assert!(!world.resource::<Messages<AppExit>>().is_empty());
        }
    }

    fn rewind_preview_world(simulation: Simulation) -> World {
        let mut world = World::new();
        world.insert_resource(Playback(simulation));
        world.insert_resource(Frame { index: 0, fps: 60 });
        world.init_resource::<ButtonInput<KeyCode>>();
        world.init_resource::<ButtonInput<MouseButton>>();
        world.init_resource::<bevy::input::mouse::AccumulatedMouseScroll>();
        world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
        world.insert_resource(Title("Loop fixture".to_owned()));
        world.init_resource::<Pools>();
        world.init_resource::<GreyTextures>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        setup(&mut world);
        let view = world.resource::<Playback>().0.world_view();
        world.insert_resource(PreviewCamera::new(view));
        world.spawn((Window::default(), bevy::window::PrimaryWindow));
        world.init_resource::<Time<Real>>();
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::ZERO);
        world
    }

    #[test]
    fn a_directory_edge_waits_for_its_first_file_to_land() {
        let mut event = crate::timeline::synthetic().remove(0);
        event.changes.truncate(1);
        event.changes[0].path = "src/nested/first.rs".into();
        event.changes[0].kind = crate::timeline::Kind::Added;
        let mut simulation = Simulation::new(
            vec![event],
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        simulation.collapse_directories = false;
        let frames = simulation.frames(60).unwrap();
        let mut world = rewind_preview_world(simulation);
        let mut saw_flight = false;
        for frame in 0..frames {
            world.resource_mut::<Frame>().index = frame;
            animate(&mut world);
            let rendered_edges = world
                .resource::<Pools>()
                .edges
                .iter()
                .filter(|&&entity| {
                    world.get::<Visibility>(entity) == Some(&Visibility::Inherited)
                })
                .count();
            let layout = world.resource::<Playback>().0.layout();
            let Some((_, file)) = layout.files().next() else {
                continue;
            };
            if file.state == crate::layout::Presence::Present {
                assert_eq!(rendered_edges, 2);
                let dir = layout.dir(file.dir);
                let pools = world.resource::<Pools>();
                let palette = world.resource::<Palette>();
                let region = &layout.repositories[dir.repository];
                let tile = region.tile.unwrap();
                let nominal = neon::core_width(
                    tile.pixels().element_product().sqrt()
                        * model::framing::WORLD_UNITS_PER_REFERENCE_PIXEL,
                    world.resource::<Playback>().0.field_space().scale(),
                );
                let width = world.get::<Transform>(pools.edges[0]).unwrap().scale.x;
                for &edge in &pools.edges {
                    assert_eq!(
                        world.get::<Transform>(edge).unwrap().scale.x.to_bits(),
                        width.to_bits()
                    );
                    assert_eq!(
                        world.get::<Mesh3d>(edge).unwrap().0,
                        palette.neon_ribbon
                    );
                    assert_eq!(
                        world
                            .get::<MeshMaterial3d<neon::RibbonMaterial>>(edge)
                            .unwrap()
                            .0,
                        pools.neon_materials[dir.repository]
                    );
                    assert!(world.get::<Transform>(edge).unwrap().scale.x >= nominal);
                }
                for (&entity, (_, dir)) in pools.directories.iter().zip(layout.dirs()) {
                    assert_eq!(
                        world.get::<Visibility>(entity) == Some(&Visibility::Hidden),
                        dir.parent.is_some()
                    );
                }
                check_tile_width_during_collapse(&mut world);
                assert!(saw_flight);
                return;
            }
            saw_flight |= file.presence > 0.0;
            assert_eq!(rendered_edges, 0, "frame {frame}");
        }
        panic!("the file never landed");
    }

    fn check_tile_width_during_collapse(world: &mut World) {
        let playback = world.remove_resource::<Playback>().unwrap();
        let palette = world.remove_resource::<Palette>().unwrap();
        let mut pools = world.remove_resource::<Pools>().unwrap();
        // Force the screen floor to dominate and foreshorten the two branches differently.
        let target = world.get::<Transform>(pools.edges[0]).unwrap().translation;
        pools.lod.screen = Some(neon::Screen::perspective(
            target + Vec3::new(8.0, 9.0, 14.0),
            target,
            1.2,
            Vec2::ONE,
        ));
        sync_directory_edges(world, &palette, &mut pools, &playback.0);
        let [trunk, branch] = pools.edges[..] else {
            panic!("expected a trunk and branch")
        };
        let width = |world: &World, edge| world.get::<Transform>(edge).unwrap().scale.x;
        let full = width(world, trunk);
        assert!(full >= 2.0);
        assert_eq!(full.to_bits(), width(world, branch).to_bits());
        let (_, leaf) = playback.0.layout().files().next().unwrap();
        pools.lod.edge_detail[leaf.dir] = 0.5;
        sync_directory_edges(world, &palette, &mut pools, &playback.0);
        assert_eq!(full.to_bits(), width(world, trunk).to_bits());
        assert_eq!((full * 0.5).to_bits(), width(world, branch).to_bits());
    }

    #[test]
    fn a_new_directory_is_hidden_until_its_arrival_ray_can_launch() {
        let mut first = crate::timeline::synthetic().remove(0);
        first.changes.truncate(1);
        let mut shared = first.clone();
        shared.seconds += 86_400;
        shared.commit = "shared".into();
        shared.changes[0].path = "src/first.rs".into();
        shared.co_authors.push(crate::timeline::Identity {
            name: b"Pair".to_vec(),
            email: b"pair@example.invalid".to_vec(),
        });
        let mut simulation = Simulation::new(
            vec![first, shared],
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        simulation.collapse_directories = false;
        let frames = simulation.frames(60).unwrap();
        let mut world = rewind_preview_world(simulation);
        let mut waited = false;
        for frame in 0..frames {
            world.resource_mut::<Frame>().index = frame;
            animate(&mut world);
            let layout = world.resource::<Playback>().0.layout();
            let Some((ordinal, (index, dir))) = layout
                .dirs()
                .enumerate()
                .find(|(_, (_, dir))| dir.path.ends_with("/src"))
            else {
                continue;
            };
            assert!(dir.arrival.is_some());
            let pools = world.resource::<Pools>();
            let visible = world.get::<Visibility>(pools.directories[ordinal])
                == Some(&Visibility::Inherited);
            let on_ray = pools
                .directory_arrival_beams
                .iter()
                .any(|beam| beam.target == model::Target::Dir(index));
            assert_eq!(visible, on_ray, "frame {frame}");
            if on_ray {
                assert!(waited, "the ring should need a prelude");
                return;
            }
            waited = true;
        }
        panic!("the directory never launched");
    }

    #[test]
    fn coauthor_avatars_keep_their_offsets_in_the_camera_facing_circle() {
        let mut event = crate::timeline::synthetic().remove(0);
        event.co_authors.push(crate::timeline::Identity {
            name: b"Pair".to_vec(),
            email: b"pair@example.invalid".to_vec(),
        });
        let mut simulation = Simulation::new(
            vec![event],
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let frame = (0..simulation.frames(60).unwrap())
            .find(|&frame| {
                simulation.advance_to(frame, 60);
                simulation
                    .groups()
                    .first()
                    .is_some_and(|ring| ring.3 >= 1.0)
            })
            .expect("an established shared circle");
        let centre = simulation.groups()[0].1;
        let ground_offsets: Vec<_> = simulation
            .avatars()
            .iter()
            .map(|avatar| avatar.position - centre)
            .collect();
        let mut world = rewind_preview_world(simulation);
        world.resource_mut::<Frame>().index = frame;
        for rotation in [
            Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            Quat::from_rotation_y(0.75) * Quat::from_rotation_x(-0.15),
        ] {
            world.insert_resource(ScriptedCamera(Transform::from_rotation(rotation)));
            animate(&mut world);
            for (&entity, offset) in world
                .resource::<Pools>()
                .avatars
                .iter()
                .zip(&ground_offsets)
            {
                let translation = world.get::<Transform>(entity).unwrap().translation;
                let on_circle = rotation.inverse() * (translation - centre);
                assert!(
                    on_circle.abs_diff_eq(Vec3::new(offset.x, -offset.z, 0.0), 1e-4),
                    "{on_circle:?}"
                );
            }
        }
    }

    #[test]
    fn an_outrun_switch_during_tile_fade_survives_rewind() {
        let mut simulation = Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        simulation.repository_boundary = crate::repositories::Boundary::Glass;
        let mut world = rewind_preview_world(simulation);
        let tile = world
            .query_filtered::<Entity, With<RepositoryGlass>>()
            .single(&world)
            .unwrap();
        world.resource_mut::<Frame>().index = 240;
        animate(&mut world);
        let reused = world.resource::<Pools>().edges[0];
        assert_eq!(
            world.get::<Mesh3d>(reused).unwrap().0,
            world.resource::<Palette>().neon_ribbon
        );
        fade(&mut world, tile, 0.7, 0.4);
        switch_theme(&mut world, crate::theme::ThemeName::Outrun);
        animate(&mut world);
        let palette = world.resource::<Palette>();
        assert!(
            palette
                .directory_cubes
                .iter()
                .flatten()
                .any(|mesh| mesh == &world.get::<Mesh3d>(reused).unwrap().0)
        );
        assert!(
            world
                .get::<MeshMaterial3d<neon::RibbonMaterial>>(reused)
                .is_none()
        );
        world.resource_mut::<Playback>().0.restart();
        reset_scene_pools(&mut world);
        animate(&mut world);
        let material = &world
            .get::<MeshMaterial3d<StandardMaterial>>(tile)
            .unwrap()
            .0;
        let materials = world.resource::<Assets<StandardMaterial>>();
        let outrun = crate::theme::ThemeName::Outrun.build();
        assert_eq!(
            materials.get(material).unwrap().base_color,
            repository_glass_material(&outrun, 0).base_color
        );
    }

    #[test]
    fn grey_portrait_cache_stays_flat_across_preview_rewinds() {
        let mut events = crate::timeline::synthetic();
        events.truncate(1);
        events[0].contributor = Some(crate::contributors::Contributor {
            bot: None,
            key: crate::contributors::Key::Config(0),
            name: "Portrait".to_owned(),
            email: Vec::new(),
            accounts: default(),
            portrait: Some(std::sync::Arc::new(crate::avatars::Portrait {
                pixels: vec![255; 128 * 128 * 4],
            })),
        });
        let theme = Theme::neon();
        let mut simulation = Simulation::new(
            events,
            &model::Options::default(),
            &theme,
            &crate::contributors::Mappings::default(),
        );
        simulation.advance_to(30, 30);
        let avatar = simulation.avatars()[0].clone();
        let mut world = rewind_preview_world(simulation);
        let palette = Palette::new(&mut world, &theme);

        for _ in 0..10 {
            let entity = world.spawn(Transform::default()).id();
            attach_portrait(&mut world, &palette, entity, &avatar);
            world.resource_mut::<Pools>().avatars.push(entity);
            fade(&mut world, entity, 1.0, 1.0);
            assert_eq!(world.resource::<GreyTextures>().0.len(), 1);
            reset_scene_pools(&mut world);
        }
    }

    #[test]
    fn preview_loop_resets_scene_pools() {
        use std::time::Duration;

        let simulation = model::streaming::tests::fixture_with(
            true,
            None,
            model::TravelCap::Seconds(0.4),
        );
        let mut world = rewind_preview_world(simulation);
        let mut clock = Schedule::default();
        clock.add_systems(preview_clock);
        clock.run(&mut world);
        animate(&mut world);
        let stale = [(); 7].map(|()| world.spawn_empty().id());
        let stale_styles = styling::seed_replay_pools(&mut world);
        {
            let mut pools = world.resource_mut::<Pools>();
            pools.aggregates.push(stale[0]);
            pools.files.insert(u64::MAX, stale[1]);
            pools.beams.push(stale[2]);
            pools.fragments.push(stale[3]);
            pools.edges.push(stale[4]);
            pools.directories.push(stale[5]);
            pools.avatars.push(stale[6]);
            pools.lod.detail.push(0.5);
            pools.names.targets.insert(model::Target::File(0));
            pools.hues.slots.push(1);
        }
        let last = world.resource::<Playback>().0.frames(60).unwrap();
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(Duration::from_nanos(
                (u64::from(last) * 1_000_000_000).div_ceil(60),
            ));
        clock.run(&mut world);
        assert_eq!(world.resource::<Frame>().index, 0);
        let pools = world.resource::<Pools>();
        let empty = [] as [Entity; 0];
        assert_eq!(pools.aggregates, empty);
        assert!(pools.files.is_empty());
        assert_eq!(pools.beams, empty);
        assert_eq!(pools.fragments, empty);
        assert_eq!(pools.edges, empty);
        assert_eq!(pools.directories, empty);
        assert_eq!(pools.avatars, empty);
        assert_eq!(pools.groups, empty);
        assert_eq!(pools.lod.detail, [] as [f32; 0]);
        assert!(pools.names.targets.is_empty());
        assert_eq!(pools.hues.slots, [] as [usize; 0]);
        assert!(pools.sync_stamp.is_none());
        assert!(
            stale
                .into_iter()
                .chain(stale_styles)
                .all(|entity| world.get_entity(entity).is_err())
        );
    }

    #[test]
    fn preview_loop_preserves_coplanar_ring_draw_order() {
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let theme = Theme::neon();
        let palette = Palette::new(&mut world, &theme);
        let rings = [(0, Vec3::ZERO, 1.0, 0.5), (1, Vec3::X, 1.0, 1.0)];
        let mut pools = Pools::default();
        sync_groups(&mut world, &palette, &mut pools, &theme, &rings);

        let queue_order = |world: &World, pools: &Pools| {
            let mut entities = pools.groups.clone();
            entities.sort_unstable();
            entities
                .iter()
                .map(|&entity| {
                    world
                        .get::<MeshMaterial3d<StandardMaterial>>(entity)
                        .unwrap()
                        .0
                        .id()
                })
                .collect::<Vec<_>>()
        };
        let first = pools.groups[0];
        let handle = &world
            .get::<MeshMaterial3d<StandardMaterial>>(first)
            .unwrap()
            .0;
        let materials = world.resource::<Assets<StandardMaterial>>();
        assert_eq!(
            materials.get(handle).unwrap().base_color.alpha(),
            theme.avatars[0].base_color.alpha() * 0.5
        );
        assert_eq!(world.get::<Transform>(first).unwrap().scale, Vec3::ONE);

        let first_pass = queue_order(&world, &pools);
        world.insert_resource(pools);
        reset_scene_pools(&mut world);
        let mut pools = world.remove_resource::<Pools>().unwrap();
        // Cycle enough entities for Bevy to make the freed IDs available again.
        for _ in 0..129 {
            let transient = world.spawn_empty().id();
            world.despawn(transient);
        }
        for &entity in &pools.groups {
            assert_eq!(world.get::<Visibility>(entity), Some(&Visibility::Hidden));
        }
        sync_groups(&mut world, &palette, &mut pools, &theme, &rings);
        assert_eq!(queue_order(&world, &pools), first_pass);
    }

    #[test]
    fn streamed_preview_rewind_keeps_animation_nonblocking() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        };
        use std::time::{Duration, Instant};

        let generations = Arc::new(AtomicUsize::new(0));
        let blocked = Arc::new(AtomicBool::new(false));
        let (release, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let worker_generations = generations.clone();
        let worker_blocked = blocked.clone();
        let hook: model::streaming::WindowHook = Arc::new(move |index, _| {
            if index == 0 && worker_generations.fetch_add(1, Ordering::Relaxed) > 0 {
                worker_blocked.store(
                    gate.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .is_err(),
                    Ordering::Relaxed,
                );
            }
        });
        let simulation = model::streaming::tests::fixture_with(
            false,
            Some(hook),
            model::TravelCap::Seconds(0.4),
        );
        let first_duration = simulation.duration();
        let mut world = rewind_preview_world(simulation);
        let mut schedule = Schedule::default();
        schedule.add_systems((preview_clock, animate, preview_camera).chain());
        schedule.run(&mut world);
        let initial = model::streaming::tests::visible(&world.resource::<Playback>().0);
        world
            .resource_mut::<Playback>()
            .0
            .prepare_frame(u32::MAX, 60, true)
            .unwrap();
        let playback = &world.resource::<Playback>().0;
        assert!(playback.duration() > first_duration);
        let last = playback.frames(60).unwrap() - 1;
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(Duration::from_nanos(
                (u64::from(last) * 1_000_000_000).div_ceil(60),
            ));
        schedule.run(&mut world);
        assert_eq!(world.resource::<Frame>().index, last);
        let finished =
            model::streaming::tests::visible(&world.resource::<Playback>().0);
        let camera = world.resource::<PreviewCamera>().pose();
        world
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyD);
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(Duration::from_nanos(16_666_667));
        schedule.run(&mut world);
        assert!(
            !blocked.load(Ordering::Relaxed),
            "animation blocked on the pending rewind"
        );
        assert!(world.resource::<PlanningWait>().0);
        assert_eq!(world.resource::<Frame>().index, last);
        assert_eq!(
            model::streaming::tests::visible(&world.resource::<Playback>().0),
            finished
        );
        assert_ne!(world.resource::<PreviewCamera>().pose(), camera);
        world
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::KeyD);
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while world.resource::<PlanningWait>().0 && Instant::now() < deadline {
            world
                .resource_mut::<Time<Real>>()
                .update_with_duration(Duration::ZERO);
            schedule.run(&mut world);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !world.resource::<PlanningWait>().0,
            "rewind did not complete"
        );
        assert_eq!(world.resource::<Frame>().index, 0);
        assert_eq!(
            model::streaming::tests::visible(&world.resource::<Playback>().0),
            initial
        );
        assert_eq!(generations.load(Ordering::Relaxed), 2);
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(Duration::from_nanos(16_666_667));
        schedule.run(&mut world);
        assert_eq!(world.resource::<Frame>().index, 1);
        assert_eq!(generations.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn streamed_preview_clock_repeats_the_complete_simulation_loop() {
        let simulation = model::streaming::tests::fixture_with(
            false,
            None,
            model::TravelCap::Seconds(0.4),
        );
        let mut world = World::new();
        world.insert_resource(Playback(simulation));
        world.insert_resource(Frame { index: 0, fps: 60 });
        world.init_resource::<ButtonInput<KeyCode>>();
        world.init_resource::<Time<Real>>();
        world
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::ZERO);
        let clock = world.register_system(preview_clock);
        world.run_system(clock).unwrap();
        let mut expected = Vec::new();
        let mut loops = 0;
        let mut previous = 0;
        for _ in 0..4000 {
            let frame = world.resource::<Frame>().index;
            world.resource_mut::<Playback>().0.advance_to(frame, 60);
            let visible =
                model::streaming::tests::visible(&world.resource::<Playback>().0);
            if frame < previous {
                loops += 1;
            }
            if loops == 2 {
                break;
            }
            if loops == 0 {
                expected.push(visible);
            } else {
                assert_eq!(visible, expected[frame as usize], "loop frame {frame}");
            }
            previous = frame;
            world
                .resource_mut::<Time<Real>>()
                .update_with_duration(std::time::Duration::from_nanos(16_666_667));
            world.run_system(clock).unwrap();
            for _ in 0..2000 {
                if !world.resource::<PlanningWait>().0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
                world
                    .resource_mut::<Time<Real>>()
                    .update_with_duration(std::time::Duration::ZERO);
                world.run_system(clock).unwrap();
            }
            assert!(!world.resource::<PlanningWait>().0);
        }
        assert_eq!(loops, 2);
    }

    #[test]
    fn avatars_use_a_later_depth_cleared_pass_with_the_same_view() {
        let mut events = crate::timeline::synthetic();
        events.truncate(2);
        crate::contributors::Mappings::default().apply(&mut events);
        events[0].contributor = Some(crate::contributors::Contributor {
            bot: None,
            key: crate::contributors::Key::Config(0),
            name: "Portrait".to_owned(),
            email: Vec::new(),
            accounts: default(),
            portrait: Some(std::sync::Arc::new(crate::avatars::Portrait {
                pixels: vec![255; 128 * 128 * 4],
            })),
        });
        events[1].seconds = events[0].seconds;
        let simulation = Simulation::new(
            events,
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let mut world = World::new();
        world.insert_resource(Playback(simulation));
        world.insert_resource(SceneTarget(Handle::<Image>::default().into()));
        world.insert_resource(Title("test".to_owned()));
        world.insert_resource(Frame { index: 30, fps: 30 });
        world.init_resource::<Pools>();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        setup(&mut world);
        animate(&mut world);
        sync_avatar_camera(&mut world);
        let scene = world
            .query_filtered::<Entity, With<SceneCamera>>()
            .single(&world)
            .unwrap();
        let overlay = world
            .query_filtered::<Entity, With<AvatarCamera>>()
            .single(&world)
            .unwrap();
        assert!(
            world.entity(scene).contains::<Hdr>()
                && world.entity(overlay).contains::<Hdr>()
        );
        assert!(
            world.get::<Camera>(overlay).unwrap().order
                > world.get::<Camera>(scene).unwrap().order
        );
        assert!(matches!(
            world.get::<Camera>(overlay).unwrap().clear_color,
            ClearColorConfig::None
        ));
        assert!(matches!(
            world.get::<Camera3d>(overlay).unwrap().depth_load_op,
            Camera3dDepthLoadOp::Clear(0.0)
        ));
        assert_eq!(
            world.get::<Transform>(scene),
            world.get::<Transform>(overlay)
        );
        assert_eq!(
            world.get::<RenderTarget>(scene).unwrap().as_image(),
            world.get::<RenderTarget>(overlay).unwrap().as_image()
        );
        let layer = RenderLayers::layer(AVATAR_LAYER);
        assert_eq!(world.get::<RenderLayers>(overlay), Some(&layer));
        let pools = world.resource::<Pools>();
        assert_eq!(pools.avatars.len(), 2);
        for &avatar in &pools.avatars {
            assert_eq!(world.get::<RenderLayers>(avatar), Some(&layer));
        }
        let portrait = pools.avatars[0];
        let face = world.get::<Children>(portrait).unwrap()[0];
        assert_eq!(world.get::<RenderLayers>(face), Some(&layer));
        assert!(world.get::<Children>(pools.avatars[1]).is_none());
        for &beam in &pools.beams {
            assert!(world.get::<RenderLayers>(beam).is_none());
        }
        let changed =
            Transform::from_xyz(12.0, 18.0, -6.0).looking_at(Vec3::ZERO, Vec3::NEG_Z);
        world.entity_mut(scene).insert((
            changed,
            Projection::Perspective(PerspectiveProjection {
                fov: 0.8,
                ..default()
            }),
        ));
        sync_avatar_camera(&mut world);
        assert_eq!(world.get::<Transform>(overlay), Some(&changed));
        let Projection::Perspective(projection) =
            world.get::<Projection>(overlay).unwrap()
        else {
            panic!("avatar camera must use the scene projection");
        };
        assert_eq!(projection.fov, 0.8);
        assert_labels_stay_below_avatars_without_redundant_updates(&mut world, scene);
        assert_switches_preserve_playback_and_portraits(&mut world, scene, face);
    }

    fn assert_face_mesh_follows_theme_privately(world: &World, face: Entity) {
        let face_mesh = &world.get::<Mesh3d>(face).unwrap().0;
        let shared = &world.resource::<Palette>().disc;
        let meshes = world.resource::<Assets<Mesh>>();
        assert_ne!(face_mesh, shared);
        let positions = |mesh: &Handle<Mesh>| {
            let mesh = meshes.get(mesh).unwrap();
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
                .and_then(|values| values.as_float3())
                .map(<[_]>::to_vec)
        };
        assert_eq!(positions(face_mesh), positions(shared));
    }

    fn assert_switches_preserve_playback_and_portraits(
        world: &mut World,
        scene: Entity,
        face: Entity,
    ) {
        let layer = RenderLayers::layer(AVATAR_LAYER);
        assert_eq!(world.resource::<Palette>().glyph_textures.len(), 1);
        let initial = world.resource::<Playback>().0.theme().name;
        for name in crate::theme::ThemeName::ALL {
            switch_theme(world, name);
        }
        switch_theme(world, initial);
        world.init_resource::<ButtonInput<KeyCode>>();
        let transforms: Vec<_> = world
            .query::<(Entity, &Transform)>()
            .iter(world)
            .map(|(entity, transform)| (entity, *transform))
            .collect();
        let positions: Vec<_> = world
            .resource::<Playback>()
            .0
            .layout()
            .files()
            .map(|(id, file)| (id, file.position))
            .collect();
        let seconds = world.resource::<Playback>().0.seconds();
        let starts = world.resource::<Playback>().0.scheduled_starts().to_vec();
        let portrait_material = world
            .get::<MeshMaterial3d<StandardMaterial>>(face)
            .unwrap()
            .0
            .clone();
        let portrait_texture = world
            .resource::<Assets<StandardMaterial>>()
            .get(&portrait_material)
            .unwrap()
            .base_color_texture
            .clone();
        for key in
            std::iter::repeat_n(KeyCode::Period, crate::theme::ThemeName::ALL.len())
                .chain(std::iter::repeat_n(
                    KeyCode::Comma,
                    crate::theme::ThemeName::ALL.len(),
                ))
        {
            let asset_counts = (
                world.resource::<Assets<Mesh>>().len(),
                world.resource::<Assets<Image>>().len(),
                world.resource::<Assets<StandardMaterial>>().len(),
            );
            world.resource_mut::<ButtonInput<KeyCode>>().press(key);
            preview_theme(world);
            world.resource_mut::<ButtonInput<KeyCode>>().reset_all();
            assert_eq!(world.resource::<Playback>().0.seconds(), seconds);
            assert_eq!(world.resource::<Playback>().0.scheduled_starts(), starts);
            assert_eq!(world.resource::<Playback>().0.playback_multiplier(), 1.0);
            assert_eq!(world.resource::<Frame>().index, 30);
            for &(entity, transform) in &transforms {
                assert_eq!(world.get::<Transform>(entity), Some(&transform));
            }
            assert_eq!(
                world
                    .resource::<Playback>()
                    .0
                    .layout()
                    .files()
                    .map(|(id, file)| (id, file.position))
                    .collect::<Vec<_>>(),
                positions
            );
            assert_eq!(
                (
                    world.resource::<Assets<Mesh>>().len(),
                    world.resource::<Assets<Image>>().len(),
                    world.resource::<Assets<StandardMaterial>>().len()
                ),
                asset_counts
            );
            assert_eq!(
                world
                    .resource::<Assets<StandardMaterial>>()
                    .get(&portrait_material)
                    .unwrap()
                    .base_color_texture,
                portrait_texture
            );
            assert_eq!(world.get::<RenderLayers>(face), Some(&layer));
            assert_face_mesh_follows_theme_privately(world, face);
            assert_theme_textures(world);
            assert_theme_materials(world);
            assert_labels_stay_below_avatars_without_redundant_updates(world, scene);
            let caption = world
                .query_filtered::<&Text, With<Caption>>()
                .single(world)
                .unwrap();
            assert!(
                caption
                    .0
                    .contains(world.resource::<Playback>().0.theme().name.title())
            );
            assert_fresh_file_uses_theme(world);
            for &(entity, transform) in &transforms {
                world.entity_mut(entity).insert(transform);
            }
        }
    }

    fn assert_fresh_file_uses_theme(world: &mut World) {
        let (id, old) = world
            .resource::<Pools>()
            .files
            .iter()
            .next()
            .map(|(id, entity)| (*id, *entity))
            .unwrap();
        world.resource_mut::<Pools>().files.remove(&id);
        animate(world);
        let fresh = world.resource::<Pools>().files[&id];
        assert_ne!(fresh, old);
        let visual = world.get::<FileVisual>(fresh).unwrap();
        let material = world
            .get::<MeshMaterial3d<StandardMaterial>>(visual.glyph)
            .unwrap();
        let theme = world.resource::<Playback>().0.theme();
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(&material.0)
                .unwrap()
                .base_color,
            world
                .resource::<Assets<StandardMaterial>>()
                .get(
                    world.resource::<Palette>().heat_glyph(
                        visual.glyph_kind,
                        world
                            .resource::<Playback>()
                            .0
                            .layout()
                            .file(id)
                            .unwrap()
                            .heat
                    )
                )
                .unwrap()
                .base_color
        );
        assert_eq!(
            world.get::<Transform>(visual.glyph),
            Some(&theme.glyph_transform())
        );
        let palette = world.resource::<Palette>();
        let textures = &palette
            .glyph_textures
            .iter()
            .find(|(name, _)| *name == theme.name)
            .unwrap()
            .1;
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(&material.0)
                .unwrap()
                .base_color_texture
                .as_ref(),
            Some(&textures[visual.glyph_kind])
        );
        let halo = world
            .get::<MeshMaterial3d<StandardMaterial>>(visual.halo)
            .unwrap();
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(&halo.0)
                .unwrap()
                .base_color,
            theme.glass[visual.author.unwrap_or(0) % theme.glass.len()].base_color
        );
        world.despawn(fresh);
        world.resource_mut::<Pools>().files.insert(id, old);
    }

    #[test]
    fn punctuation_selects_the_expected_direction() {
        for (key, expected) in [
            (KeyCode::Comma, crate::theme::ThemeDirection::Previous),
            (KeyCode::Period, crate::theme::ThemeDirection::Next),
        ] {
            let mut keys = ButtonInput::default();
            keys.press(key);
            assert_eq!(preview_direction(&keys), Some(expected));
        }
    }

    fn assert_theme_materials(world: &World) {
        let palette = world.resource::<Palette>();
        let theme = world.resource::<Playback>().0.theme();
        let materials = world.resource::<Assets<StandardMaterial>>();
        assert_eq!(world.resource::<ClearColor>().0, theme.clear);
        for (handle, expected) in [
            (&palette.edge, &theme.edge),
            (&palette.descending, &theme.descending),
            (&palette.rising, &theme.rising),
        ]
        .into_iter()
        .chain(palette.avatars.iter().zip(&theme.avatars))
        .chain(palette.glass.iter().zip(&theme.glass))
        .chain(
            palette
                .directories
                .iter()
                .flatten()
                .zip(theme.directories.iter().flatten()),
        ) {
            assert_eq!(
                materials.get(handle).unwrap().base_color,
                expected.base_color
            );
        }
    }

    fn assert_theme_textures(world: &World) {
        let palette = world.resource::<Palette>();
        let textures = &palette
            .glyph_textures
            .iter()
            .find(|(name, _)| *name == world.resource::<Playback>().0.theme().name)
            .unwrap()
            .1;
        for (handles, texture) in palette.heat_glyphs.iter().zip(textures) {
            for (bucket, handle) in (1_u16..32).zip(handles) {
                let material = world
                    .resource::<Assets<StandardMaterial>>()
                    .get(handle)
                    .unwrap();
                assert_eq!(
                    material.base_color,
                    world
                        .resource::<Playback>()
                        .0
                        .theme()
                        .heat_color(f32::from(bucket) / 31.0)
                );
                assert_eq!(material.base_color_texture.as_ref(), Some(texture));
            }
        }
        for (material, texture) in palette.glyphs.iter().zip(textures) {
            assert_eq!(
                world
                    .resource::<Assets<StandardMaterial>>()
                    .get(material)
                    .unwrap()
                    .base_color_texture
                    .as_ref(),
                Some(texture)
            );
        }
    }

    fn assert_labels_stay_below_avatars_without_redundant_updates(
        world: &mut World,
        scene: Entity,
    ) {
        let portrait_label = world
            .resource::<Playback>()
            .0
            .labels()
            .into_iter()
            .filter(|label| label.kind == model::LabelKind::Avatar)
            .max_by(|a, b| a.opacity.total_cmp(&b.opacity))
            .unwrap();
        *world.get_mut::<GlobalTransform>(scene).unwrap() =
            GlobalTransform::from_translation(portrait_label.position - Vec3::Z * 50.0);
        world.get_mut::<Camera>(scene).unwrap().computed =
            bevy::camera::ComputedCameraValues {
                clip_from_view: Mat4::from_scale(Vec3::splat(0.01)),
                target_info: Some(bevy::camera::RenderTargetInfo {
                    physical_size: UVec2::new(WIDTH, HEIGHT),
                    scale_factor: 1.0,
                }),
                ..default()
            };
        labels(world);
        let expected_name = if world.resource::<Playback>().0.theme().label_style
            == crate::theme::LabelStyle::SmallCaps
        {
            portrait_label.text.to_uppercase()
        } else {
            portrait_label.text.clone()
        };
        let mut label_query = world
            .query_filtered::<(&Text, &Visibility, &UiTargetCamera), With<Label>>();
        assert!(label_query.iter(world).any(|(text, visibility, _)| {
            text.0 == expected_name && *visibility == Visibility::Inherited
        }));
        let overlay = world
            .query_filtered::<Entity, With<AvatarCamera>>()
            .single(world)
            .unwrap();
        for (text, _, target) in label_query.iter(world) {
            let contributor = world
                .resource::<Playback>()
                .0
                .avatars()
                .iter()
                .any(|a| text.0 == a.name || text.0 == a.name.to_uppercase());
            assert_eq!(target.0, if contributor { overlay } else { scene });
        }
        world.clear_trackers();
        labels(world);
        let mut changed_labels = world.query_filtered::<Entity, (
            With<Label>,
            Or<(
                Changed<Text>,
                Changed<Node>,
                Changed<Visibility>,
                Changed<TextColor>,
                Changed<TextFont>,
                Changed<UiTransform>,
                Changed<BackgroundColor>,
                Changed<BorderColor>,
                Changed<TextShadow>,
                Changed<ZIndex>,
                Changed<UiTargetCamera>,
            )>,
        )>();
        assert_eq!(changed_labels.iter(world).count(), 0);
    }

    #[test]
    fn preview_keys_change_rate_without_seeking_and_loop_at_the_new_rate() {
        let simulation = Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let mut app = App::new();
        app.insert_resource(Playback(simulation))
            .insert_resource(Frame { index: 0, fps: 60 })
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<Time<Real>>()
            .add_systems(Update, preview_clock);
        for millis in [0, 750] {
            app.world_mut()
                .resource_mut::<Time<Real>>()
                .update_with_duration(std::time::Duration::from_millis(millis));
            app.update();
        }
        assert_eq!(app.world().resource::<Frame>().index, 45);
        app.world_mut()
            .resource_mut::<Playback>()
            .0
            .advance_to(45, 60);
        let seconds = app.world().resource::<Playback>().0.seconds();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::BracketRight);
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::ZERO);
        app.update();
        assert_eq!(app.world().resource::<Frame>().index, 45);
        assert_eq!(app.world().resource::<Playback>().0.seconds(), seconds);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::from_millis(100));
        app.update();
        assert_eq!(app.world().resource::<Frame>().index, 57);
        assert_eq!(app.world().resource::<Playback>().0.seconds(), seconds);
        assert!(
            app.world()
                .resource::<Playback>()
                .0
                .caption()
                .contains("2x")
        );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .reset_all();
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .update_with_duration(std::time::Duration::from_secs(30));
        app.update();
        assert_eq!(app.world().resource::<Frame>().index, 87);
        assert_eq!(app.world().resource::<Playback>().0.commit(), 0);
        assert_eq!(
            app.world().resource::<Playback>().0.scheduled_starts(),
            model::schedule::Schedule::new(&crate::timeline::synthetic(), 0.5, 1.0)
                .starts
        );
        assert!(
            app.world()
                .resource::<Playback>()
                .0
                .caption()
                .contains("2x")
        );
    }

    fn projected_label(
        text: &str,
        kind: model::LabelKind,
        point: Vec2,
        distance: f32,
    ) -> (model::Label, Vec2, f32) {
        (
            model::Label {
                repository: None,
                text: text.to_owned(),
                kind,
                position: Vec3::ZERO,
                scale: 1.0,
                opacity: 1.0,
                priority: 0.0,
            },
            point,
            distance,
        )
    }

    #[test]
    fn directory_labels_fit_panes_across_camera_angles() {
        let mut simulation = Simulation::two_synthetic_repositories();
        simulation.repository_boundary = crate::repositories::Boundary::Glass;
        let tile = simulation.visible_repository_tile(0).unwrap();
        let [a, _, b, _] = tile.ground();
        let camera = Camera {
            computed: bevy::camera::ComputedCameraValues {
                clip_from_view: Projection::Perspective(
                    bevy::camera::PerspectiveProjection::default(),
                )
                .get_clip_from_view(),
                target_info: Some(bevy::camera::RenderTargetInfo {
                    physical_size: UVec2::new(1280, 720),
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        };
        for (angle, transform) in pane_visibility_views(tile) {
            let transform = GlobalTransform::from(transform);
            let center = project_point(
                &camera,
                &transform,
                ground(a.midpoint(b)).with_y(model::framing::GLASS_BOTTOM),
            )
            .unwrap();
            let rect = model::label_rect(center, "src/", 1.0, 20.0);
            let panes = projected_panes(&simulation, &camera, &transform);
            let pane = panes[0]
                .as_ref()
                .unwrap_or_else(|| panic!("{angle}: visible pane was discarded"));
            assert!(
                label_fits_pane(rect, pane),
                "{angle}: src/ fits within the pane"
            );
            assert!(
                !label_fits_pane(
                    Rect::from_center_size(center, Vec2::splat(4000.0)),
                    pane
                ),
                "{angle}: oversized label spills outside the pane"
            );
        }
    }

    #[test]
    fn detail_backings_follow_the_theme_and_fade() {
        for name in [
            crate::theme::ThemeName::RetroDesktop,
            crate::theme::ThemeName::Atlas,
        ] {
            let theme = name.build();
            let mut world = World::new();
            let camera = world.spawn_empty().id();
            grow_labels(&mut world, 1, &theme, camera);
            let mut label = projected_label(
                "detail",
                model::LabelKind::Detail,
                Vec2::splat(100.0),
                1.0,
            );
            label.0.opacity = 0.5;
            sync_labels(&mut world, vec![label], &theme);
            let backing = world
                .query_filtered::<&BackgroundColor, With<Label>>()
                .single(&world)
                .unwrap();
            let expected = theme.label_background();
            assert_eq!(backing.0, expected.with_alpha(expected.alpha() * 0.5));
        }
    }

    #[test]
    fn optional_names_yield_even_when_detail_is_supplied_last() {
        for optional in [model::LabelKind::Landmark, model::LabelKind::Activity] {
            let point = Vec2::splat(100.0);
            let chosen = place_labels(
                vec![
                    projected_label("optional", optional, point, 1.0),
                    projected_label("detail", model::LabelKind::Detail, point, 1.0),
                ],
                20.0,
                Vec2::new(1280.0, 720.0),
            );
            assert_eq!(chosen.len(), 1);
            assert_eq!(chosen[0].0.text, "detail");
        }
    }

    #[test]
    fn overlapping_avatar_names_survive_in_far_to_near_order() {
        let point = Vec2::splat(100.0);
        let chosen = place_labels(
            vec![
                projected_label("near", model::LabelKind::Avatar, point, 4.0),
                projected_label("far", model::LabelKind::Avatar, point, 25.0),
            ],
            20.0,
            Vec2::new(1280.0, 720.0),
        );
        assert_eq!(
            chosen
                .iter()
                .map(|(label, ..)| label.text.as_str())
                .collect::<Vec<_>>(),
            ["far", "near"]
        );
        assert_eq!(chosen[0].1, chosen[1].1);
    }

    #[test]
    fn directory_and_activity_labels_still_declutter_around_names() {
        let point = Vec2::splat(100.0);
        let separate = Vec2::splat(300.0);
        let chosen = place_labels(
            vec![
                projected_label(
                    "blocked directory",
                    model::LabelKind::Landmark,
                    point,
                    1.0,
                ),
                projected_label(
                    "blocked activity",
                    model::LabelKind::Activity,
                    point,
                    1.0,
                ),
                projected_label("name", model::LabelKind::Avatar, point, 25.0),
                projected_label("directory", model::LabelKind::Landmark, separate, 1.0),
                projected_label("activity", model::LabelKind::Activity, separate, 1.0),
                projected_label(
                    "visible activity",
                    model::LabelKind::Activity,
                    Vec2::splat(500.0),
                    1.0,
                ),
            ],
            20.0,
            Vec2::new(1280.0, 720.0),
        );
        assert_eq!(
            chosen
                .iter()
                .map(|(label, ..)| label.text.as_str())
                .collect::<Vec<_>>(),
            ["directory", "visible activity", "name"]
        );
    }

    #[test]
    fn label_bounds_capacity_and_equal_distance_order_stay_stable() {
        let mut wanted = vec![projected_label(
            "outside",
            model::LabelKind::Avatar,
            Vec2::splat(-1.0),
            1.0,
        )];
        wanted.extend((0..=LABELS).map(|index| {
            projected_label(
                &index.to_string(),
                model::LabelKind::Avatar,
                Vec2::new(
                    10.0 + f32::from(u16::try_from(index % 16).unwrap()) * 70.0,
                    100.0 + f32::from(u16::try_from(index / 16).unwrap()) * 30.0,
                ),
                1.0,
            )
        }));
        let chosen = place_labels(wanted, 20.0, Vec2::new(1280.0, 720.0));
        assert_eq!(chosen.len(), LABELS + 1);
        assert_eq!(chosen[0].0.text, "0");
        assert_eq!(chosen[LABELS].0.text, LABELS.to_string());
        let mut world = World::new();
        let camera = world.spawn_empty().id();
        let theme = Theme::neon();
        grow_labels(&mut world, LABELS, &theme, camera);
        grow_labels(&mut world, chosen.len(), &theme, camera);
        sync_labels(&mut world, chosen, &theme);
        let visible: Vec<_> = world
            .query_filtered::<(&Text, &Visibility), With<Label>>()
            .iter(&world)
            .filter(|(_, visibility)| **visibility != Visibility::Hidden)
            .map(|(text, _)| text.0.clone())
            .collect();
        assert_eq!(visible.len(), LABELS + 1);
        assert!(visible.contains(&LABELS.to_string()));
    }

    #[test]
    fn optional_labels_keep_their_own_bounded_allowance() {
        let wanted = (0..100_u16)
            .map(|i| {
                projected_label(
                    "x",
                    model::LabelKind::Activity,
                    Vec2::new(
                        10.0 + f32::from(i % 20) * 60.0,
                        100.0 + f32::from(i / 20) * 40.0,
                    ),
                    1.0,
                )
            })
            .collect();
        assert_eq!(
            place_labels(wanted, 20.0, Vec2::new(1280.0, 720.0)).len(),
            LABELS
        );
    }

    #[test]
    fn svg_glyphs_render_into_complete_colour_mip_chains() {
        for glyph in Theme::neon().glyphs {
            let image = glyph_image(glyph.svg, Theme::neon().glyph_texture);
            assert_eq!((image.width(), image.height()), (256, 256));
            assert_eq!(image.texture_descriptor.mip_level_count, 9);
            assert_eq!(image.data.as_ref().expect("glyph pixels").len(), 349_524);
            assert_eq!(
                image.texture_descriptor.format,
                TextureFormat::Rgba8UnormSrgb
            );
        }
        let theme = Theme::neon();
        let rust = glyph_image(
            theme.glyphs[theme.glyph_kind("main.rs")].svg,
            theme.glyph_texture,
        );
        assert!(
            rust.data
                .expect("Rust pixels")
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] > pixel[1]
                    && pixel[1] > pixel[2]
                    && pixel[3] == 255)
        );
    }

    #[test]
    fn every_theme_shows_the_file_type_and_forge_shows_its_colours() {
        let glyph = |theme: &Theme, file| {
            let svg = theme.glyph_svg(theme.glyphs[theme.glyph_kind(file)].svg);
            themed_glyph_image(&svg, theme).data.expect("glyph pixels")
        };
        for name in crate::theme::ThemeName::ALL {
            let theme = name.build();
            assert_ne!(
                glyph(&theme, "main.rs"),
                glyph(&theme, "main.py"),
                "{name:?}"
            );
        }
        let forge = crate::theme::ThemeName::Forge.build();
        let colours = |pixels: Vec<u8>| {
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|pixel| [pixel[0], pixel[1], pixel[2]])
                .collect::<Vec<_>>()
        };
        for (left, right) in [("App.jsx", "App.tsx"), ("main.go", "go.mod")] {
            assert_ne!(
                colours(glyph(&forge, left)),
                colours(glyph(&forge, right)),
                "{left} and {right}"
            );
        }
    }

    #[test]
    fn cold_forge_glyphs_stay_below_the_bloom_threshold() {
        let forge = crate::theme::ThemeName::Forge.build();
        let threshold = forge.bloom().expect("Forge blooms").prefilter.threshold;
        let glow = forge.glyph_material.emissive;
        let brightest = forge
            .glyphs
            .iter()
            .flat_map(|glyph| {
                let image = themed_glyph_image(&forge.glyph_svg(glyph.svg), &forge);
                let pixels = image.data.expect("glyph pixels");
                let colours = pixels.as_chunks::<4>().0.iter();
                colours
                    .flat_map(|pixel| pixel[..3].to_vec())
                    .collect::<Vec<_>>()
            })
            .max()
            .expect("glyph pixels");
        let texel = LinearRgba::from(Color::srgb_u8(brightest, brightest, brightest));
        assert!(texel.red * glow.red.max(glow.green).max(glow.blue) < threshold);
    }

    #[test]
    fn svg_texture_settings_control_resolution_mips_and_straight_alpha() {
        let mut settings = Theme::neon().glyph_texture;
        settings.size = 8;
        settings.mipmaps = false;
        settings.padding = 0.0;
        let image = glyph_image(
            r##"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 16 16">
            <path d="M0 0h24v24H0z"/>
            <path d="M1 1h14v14H1z" fill="#ff0000" opacity="0.5"/></svg>"##,
            settings,
        );
        assert_eq!((image.width(), image.height()), (8, 8));
        assert_eq!(image.texture_descriptor.mip_level_count, 1);
        let pixels = image.data.expect("SVG pixels");
        assert_eq!(pixels.len(), 8 * 8 * 4);
        assert_eq!(&pixels[..4], &[255, 0, 0, 128]);
    }

    #[test]
    fn theme_can_choose_different_art_tint_and_tiles() {
        let mut theme = Theme::neon();
        theme.glyphs = &theme.glyphs[..1];
        theme.glyph_material.base_color = Color::BLACK;
        theme.file_tile = Some(crate::theme::FileTile {
            material: StandardMaterial {
                base_color: Color::WHITE,
                unlit: true,
                ..default()
            },
            transform: Transform::from_xyz(0.0, 0.05, 0.0)
                .with_scale(Vec3::new(0.46, 0.06, 0.58)),
        });
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &theme);
        let entity = spawn_file(&mut world, &palette, &theme, "main.rs");
        let children = world.get::<Children>(entity).expect("file children");
        assert_eq!(children.len(), 4);
        let tile = *children.last().expect("tile child");
        assert_eq!(
            world.get::<Transform>(tile),
            Some(&theme.file_tile.as_ref().expect("tile style").transform)
        );
        let material = world
            .resource::<Assets<StandardMaterial>>()
            .get(&palette.glyphs[0])
            .expect("palette glyph material remains allocated");
        assert_eq!(material.base_color, Color::BLACK);
        assert_eq!(palette.glyphs.len(), 1);
    }

    #[test]
    fn subtree_slots_include_retired_directories_and_survive_reappearance() {
        let mut layout = Layout::planned_paths(
            &[
                "early/deep/a.rs",
                "later/a.rs",
                "later/deeper/b.rs",
                "new/a.rs",
            ],
            0,
        );
        layout.add("early/deep/a.rs", 0.0, 0);
        layout.settle(120, 1.0 / 60.0);
        layout.remove("early/deep/a.rs", 0.0, 0);
        layout.settle(120, 1.0 / 60.0);
        layout.add("later/a.rs", 0.0, 0);
        let mut hues = DirectoryHues::default();
        hues.sync(&layout);
        assert_eq!(hues.slots, [0, 0, 0, 1, 1, 2]);
        assert_eq!(layout.dirs().count(), 2);

        layout.add("early/deep/b.rs", 0.0, 0);
        layout.add("later/deeper/b.rs", 0.0, 0);
        layout.add("new/a.rs", 0.0, 0);
        hues.sync(&layout);
        assert_eq!(hues.slots, [0, 0, 0, 1, 1, 2]);

        let mut rewind = Layout::planned_paths(
            &[
                "early/deep/a.rs",
                "later/a.rs",
                "later/deeper/b.rs",
                "new/a.rs",
            ],
            0,
        );
        rewind.add("early/deep/a.rs", 0.0, 0);
        hues.sync(&rewind);
        rewind.add("later/a.rs", 0.0, 0);
        hues.sync(&rewind);
        assert_eq!(&hues.slots[..rewind.dir_count()], &[0, 0, 0, 1, 1, 2]);
    }

    #[test]
    fn arriving_files_and_directory_follow_visible_rays() {
        let mut event = crate::timeline::synthetic().remove(0);
        event.changes = ["src/a.rs", "src/b.rs"]
            .map(|path| crate::timeline::FileChange {
                path: path.to_owned(),
                kind: crate::timeline::Kind::Added,
                ..Default::default()
            })
            .into();
        let mut edit = event.clone();
        edit.changes[0].kind = crate::timeline::Kind::Modified;
        edit.changes.truncate(1);
        let theme = Theme::neon();
        let mut simulation = Simulation::new(
            vec![event, edit.clone(), edit],
            &model::Options::default(),
            &theme,
            &crate::contributors::Mappings::default(),
        );
        simulation.repository_boundary = crate::repositories::Boundary::Glass;
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &theme);
        let mut pools = Pools::default();
        let mut flight_frames = 0;
        for frame in 0..simulation.frames(60).unwrap() {
            simulation.advance_to(frame, 60);
            let layout = simulation.layout();
            let flights: Vec<_> = layout
                .files()
                .filter(|(_, f)| {
                    f.state == crate::layout::Presence::Arriving && f.presence > 0.0
                })
                .collect();
            if flights.is_empty() {
                continue;
            }
            flight_frames += 1;
            sync_lod(&mut world, &mut pools, &simulation);
            sync_files(&mut world, &palette, &mut pools, &simulation);
            sync_structure(&mut world, &palette, &mut pools, &simulation);
            styling::beams(&mut world, &palette, &mut pools, &simulation);
            let source = simulation.avatars()[0].position;
            let directory = layout.dir(flights[0].1.dir);
            let arrivals = flights
                .iter()
                .map(|(id, file)| {
                    (pools.files[id], ground(file.position), file.presence)
                })
                .chain([(
                    pools.directories[1],
                    ground(directory.position) - Vec3::Y * 0.05,
                    flights[0].1.presence,
                )]);
            for (entity, target, progress) in arrivals {
                let drawn = pools.beams.iter().any(|&beam| {
                    let transform = world.get::<Transform>(beam).unwrap();
                    let axis = transform.rotation * Vec3::Y * (transform.scale.y * 0.5);
                    let material = &world
                        .get::<MeshMaterial3d<StandardMaterial>>(beam)
                        .unwrap()
                        .0;
                    world.get::<Visibility>(beam) != Some(&Visibility::Hidden)
                        && transform.translation.distance(source.midpoint(target))
                            < 1e-4
                        && (transform.translation + axis).distance(target) < 1e-4
                        && world
                            .resource::<Assets<StandardMaterial>>()
                            .get(material)
                            .unwrap()
                            .base_color
                            .alpha()
                            > 0.0
                });
                assert!(drawn, "missing ray to {target} at frame {frame}");
                let position = world.get::<Transform>(entity).unwrap().translation;
                assert!(
                    position.distance(source.lerp(target, progress)) < 1e-4,
                    "off ray at frame {frame}: {position} toward {target}"
                );
            }
        }
        assert!(flight_frames >= 35);
    }

    #[test]
    fn a_crowded_commit_draws_one_shared_arrival_ray() {
        let mut event = crate::timeline::synthetic().remove(0);
        event.changes = (0..30)
            .map(|index| crate::timeline::FileChange {
                path: format!("src/file{index}.rs"),
                kind: crate::timeline::Kind::Added,
                ..Default::default()
            })
            .collect();
        let theme = Theme::neon();
        let mut simulation = Simulation::new(
            vec![event],
            &model::Options::default(),
            &theme,
            &crate::contributors::Mappings::default(),
        );
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &theme);
        let mut pools = Pools::default();
        simulation.advance_to(60, 60);
        assert_eq!(simulation.layout().arriving_files().count(), 30);
        sync_lod(&mut world, &mut pools, &simulation);
        sync_structure(&mut world, &palette, &mut pools, &simulation);
        styling::beams(&mut world, &palette, &mut pools, &simulation);
        assert_eq!(
            pools
                .beams
                .iter()
                .filter(|&&entity| {
                    world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
                })
                .count(),
            1
        );
    }

    #[test]
    fn structure_reuses_slots_across_depth_growth_pool_reuse_and_rewind() {
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let theme = crate::theme::ThemeName::Phosphor.build();
        let palette = Palette::new(&mut world, &theme);
        let materials = world.resource::<Assets<StandardMaterial>>().len();
        let mut pools = Pools::default();
        let mut simulation = Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &theme,
            &crate::contributors::Mappings::default(),
        );
        for frame in [0, 18, 120, 240, 0, 240] {
            simulation.advance_to(frame, 30);
            sync_lod(&mut world, &mut pools, &simulation);
            sync_files(&mut world, &palette, &mut pools, &simulation);
            sync_structure(&mut world, &palette, &mut pools, &simulation);
            assert_eq!(
                world.resource::<Assets<StandardMaterial>>().len(),
                materials
            );
            for (&entity, (index, dir)) in
                pools.directories.iter().zip(simulation.layout().dirs())
            {
                assert_eq!(
                    &world.get::<Mesh3d>(entity).unwrap().0,
                    palette.directory_cube(pools.hues.slots[index], dir.depth),
                );
                assert_eq!(
                    &world
                        .get::<MeshMaterial3d<StandardMaterial>>(entity)
                        .expect("pooled nodes have materials")
                        .0,
                    palette.directory(pools.hues.slots[index], dir.depth),
                );
                assert_ne!(world.get::<Visibility>(entity), Some(&Visibility::Hidden));
            }
            for (&entity, (index, dir)) in pools.edges.iter().zip(
                simulation
                    .layout()
                    .dirs()
                    .filter(|(_, dir)| dir.parent.is_some()),
            ) {
                assert_eq!(
                    &world.get::<Mesh3d>(entity).unwrap().0,
                    palette.directory_cube(pools.hues.slots[index], dir.depth),
                );
                assert_eq!(
                    &world
                        .get::<MeshMaterial3d<StandardMaterial>>(entity)
                        .expect("pooled edges have materials")
                        .0,
                    palette.directory(pools.hues.slots[index], dir.depth),
                );
            }
            for &entity in &pools.directories[simulation.layout().dirs().count()..] {
                assert_eq!(world.get::<Visibility>(entity), Some(&Visibility::Hidden));
            }
        }
        assert_eq!(palette.directory(0, 0), &palette.edge);
        assert_eq!(palette.directory_cube(0, 0), &palette.root_cube);
        assert_eq!(
            palette.directory_cube(0, u16::MAX),
            palette.directory_cube(0, 4)
        );
        assert_eq!(
            palette.directory_cube(0, 1),
            palette.directory_cube(theme.directories.len(), 1)
        );
        assert_eq!(palette.directory(0, u16::MAX), palette.directory(0, 4));
        assert_eq!(
            palette.directory(0, 1),
            palette.directory(theme.directories.len(), 1)
        );
    }

    #[test]
    fn directory_meshes_survive_tinting_and_theme_switches() {
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let theme = Theme::neon();
        let palette = Palette::new(&mut world, &theme);
        let slot_meshes = |palette: &Palette| -> Vec<_> {
            [
                &palette.root_cube,
                &palette.membership_mesh,
                &palette.folder,
            ]
            .into_iter()
            .chain(palette.directory_cubes.iter().flatten())
            .chain(palette.directory_rings.iter().flatten())
            .chain(palette.directory_folders.iter().flatten())
            .chain(&palette.avatar_spheres)
            .chain(&palette.avatar_discs)
            .chain(&palette.segment_beams)
            .map(Handle::id)
            .collect()
        };
        let handles = slot_meshes(&palette);
        let unique: std::collections::HashSet<_> = handles.iter().copied().collect();
        assert_eq!(handles.len(), unique.len());
        assert!(!unique.contains(&palette.cube.id()));
        let entity = world
            .spawn((
                Mesh3d(palette.root_cube.clone()),
                MeshMaterial3d(palette.edge.clone()),
            ))
            .id();
        for (slot, depth) in [(0, 0), (1, 1), (1, u16::MAX), (0, 0)] {
            set_directory_mesh_and_material(&mut world, entity, &palette, slot, depth);
            let mesh = world.get::<Mesh3d>(entity).unwrap().0.clone();
            assert_eq!(&mesh, palette.directory_cube(slot, depth));
            world.clear_trackers();
            set_directory_mesh_and_material(&mut world, entity, &palette, slot, depth);
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<Mesh3d>()
                    .unwrap()
                    .is_changed()
            );
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<MeshMaterial3d<StandardMaterial>>()
                    .unwrap()
                    .is_changed()
            );
            lifecycle_material(&mut world, entity, 0.25, 0.5);
            assert_eq!(world.get::<Mesh3d>(entity).unwrap().0, mesh);
            assert_ne!(
                &world
                    .get::<MeshMaterial3d<StandardMaterial>>(entity)
                    .unwrap()
                    .0,
                palette.directory(slot, depth)
            );
            assert!(restore_lifecycle_materials(&mut world));
            assert_eq!(world.get::<Mesh3d>(entity).unwrap().0, mesh);
        }
        world.insert_resource(Playback(Simulation::new(
            crate::timeline::synthetic(),
            &model::Options::default(),
            &theme,
            &crate::contributors::Mappings::default(),
        )));
        world.insert_resource(palette);
        switch_theme(&mut world, crate::theme::ThemeName::Phosphor);
        let palette = world.resource::<Palette>();
        assert_eq!(handles, slot_meshes(palette));
        assert_eq!(world.get::<Mesh3d>(entity).unwrap().0, palette.root_cube);
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(&palette.edge)
                .unwrap()
                .base_color,
            world.resource::<Playback>().0.theme().edge.base_color
        );
    }

    #[test]
    fn directory_edge_layers_separate_colours_without_growing_with_history() {
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &Theme::neon());
        let mut heights = Vec::new();
        for slot in 0..palette.directories.len() {
            for depth in 1..=4 {
                let height = palette.directory_edge_height(slot, depth);
                assert!((0.0..0.01).contains(&height));
                assert!(!heights.contains(&height));
                heights.push(height);
                assert_eq!(
                    height,
                    palette.directory_edge_height(
                        slot + palette.directories.len() * 100_000,
                        depth
                    )
                );
            }
            assert_eq!(
                palette.directory_edge_height(slot, 4),
                palette.directory_edge_height(slot, u16::MAX)
            );
        }
    }

    #[test]
    fn renamed_files_switch_icons_without_replacing_the_file() {
        use crate::timeline::{Event, FileChange, Kind};

        let paths = ["file.rs", "file.py", "unknown.xyz", "Dockerfile"];
        let events: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                Event::at(
                    86_400 * i64::try_from(index).expect("small fixture"),
                    vec![FileChange {
                        path: (*path).to_owned(),
                        kind: if index == 0 {
                            Kind::Added
                        } else {
                            Kind::Moved {
                                from: paths[index - 1].to_owned(),
                            }
                        },
                        insertions: 0,
                        removals: 0,
                        samples: Vec::new(),
                    }],
                )
            })
            .collect();
        let mut simulation = Simulation::new(
            events,
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &Theme::neon());
        let material_count = world.resource::<Assets<StandardMaterial>>().len();
        let image_count = world.resource::<Assets<Image>>().len();
        let mut pools = Pools::default();
        let mut original = None;
        for (frame, name) in [
            (18, paths[0]),
            (33, paths[1]),
            (48, paths[2]),
            (63, paths[3]),
            (18, paths[0]),
        ] {
            simulation.advance_to(frame, 30);
            sync_lod(&mut world, &mut pools, &simulation);
            sync_files(&mut world, &palette, &mut pools, &simulation);
            let entity = pools.files[&0];
            assert_eq!(*original.get_or_insert(entity), entity);
            let visual = world.get::<FileVisual>(entity).expect("file visual");
            let kind = simulation.theme().glyph_kind(name);
            assert_eq!(visual.glyph_kind, kind);
            assert_eq!(
                world
                    .get::<MeshMaterial3d<StandardMaterial>>(visual.glyph)
                    .expect("palette glyph material remains allocated")
                    .0,
                visual.heat_material
            );
            assert_eq!(
                world.get::<Transform>(visual.glyph),
                Some(&simulation.theme().glyph_transform())
            );
            assert_eq!(
                world.get::<Children>(entity).expect("file children").len(),
                3
            );
            assert_eq!(
                world.resource::<Assets<StandardMaterial>>().len(),
                material_count
            );
            assert_eq!(world.resource::<Assets<Image>>().len(), image_count);
        }
    }

    #[test]
    fn collapsed_files_restore_visibility_after_zoom_and_theme_switch() {
        let events = crate::timeline::synthetic();
        let simulation = Simulation::new(
            events.clone(),
            &model::Options {
                start: events.len(),
                ..default()
            },
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &Theme::neon());
        let mut pools = Pools::default();
        world.insert_resource(Time::<Real>::default());
        sync_lod(&mut world, &mut pools, &simulation);
        sync_files(&mut world, &palette, &mut pools, &simulation);
        let (focus, distance) = simulation.world_view();
        let mut fallback = lod::Lod::default();
        fallback.sample(
            simulation.layout(),
            simulation.seconds().lossy_secs_f32(),
            lod::View {
                eye: focus + model::view_direction() * distance,
                focus,
                height: 720.0,
                fov: std::f32::consts::FRAC_PI_4,
            },
        );
        assert_eq!(pools.lod.detail, fallback.detail);
        assert_eq!(pools.lod.glyph, fallback.glyph);
        assert_eq!(pools.lod.size, fallback.size);
        world.insert_resource(PreviewCamera::new((Vec3::ZERO, 1.0)));
        world
            .resource_mut::<Time<Real>>()
            .advance_by(std::time::Duration::from_secs(1));
        sync_lod(&mut world, &mut pools, &simulation);
        sync_files(&mut world, &palette, &mut pools, &simulation);
        assert_eq!(pools.files.len(), simulation.layout().files().count());
        world.insert_resource(PreviewCamera::new((Vec3::ZERO, 200.0)));
        world
            .resource_mut::<Time<Real>>()
            .advance_by(std::time::Duration::from_secs(1));
        sync_lod(&mut world, &mut pools, &simulation);
        sync_files(&mut world, &palette, &mut pools, &simulation);
        assert!(pools.lod.glyph.iter().any(|&weight| weight > 0.0));
        let hidden: Vec<_> = pools
            .files
            .values()
            .copied()
            .filter(|&entity| {
                world.get::<Visibility>(entity) == Some(&Visibility::Hidden)
            })
            .collect();
        assert_ne!(hidden, []);
        world.insert_resource(palette);
        world.insert_resource(Playback(simulation));
        switch_theme(&mut world, crate::theme::ThemeName::Phosphor);
        let palette = world.remove_resource::<Palette>().unwrap();
        let simulation = world.remove_resource::<Playback>().unwrap().0;
        world.insert_resource(PreviewCamera::new((Vec3::ZERO, 1.0)));
        world
            .resource_mut::<Time<Real>>()
            .advance_by(std::time::Duration::from_secs(1));
        sync_lod(&mut world, &mut pools, &simulation);
        sync_files(&mut world, &palette, &mut pools, &simulation);
        assert_eq!(pools.files.len(), simulation.layout().files().count());
        assert!(
            hidden.iter().all(|&entity| world.get::<Visibility>(entity)
                == Some(&Visibility::Inherited))
        );
        for &entity in &hidden {
            let visual = world.get::<FileVisual>(entity).unwrap();
            let material = world
                .resource::<Assets<StandardMaterial>>()
                .get(&visual.heat_material)
                .unwrap();
            let textures = &palette
                .glyph_textures
                .iter()
                .find(|(name, _)| *name == crate::theme::ThemeName::Phosphor)
                .unwrap()
                .1;
            assert_eq!(
                material.base_color_texture.as_ref(),
                Some(&textures[visual.glyph_kind])
            );
            assert_eq!(
                world.get::<Transform>(visual.glyph),
                Some(&simulation.theme().glyph_transform())
            );
        }
        sync_structure(&mut world, &palette, &mut pools, &simulation);
        assert!(pools.aggregates.iter().all(
            |&entity| world.get::<Visibility>(entity) == Some(&Visibility::Hidden)
        ));
    }

    #[test]
    fn membership_rings_follow_subtree_moves_and_keep_file_icons() {
        use crate::timeline::{Event, FileChange, Kind};

        let events = vec![
            Event::at(
                0,
                vec![FileChange {
                    path: "alpha/a.rs".to_owned(),
                    kind: Kind::Added,
                    insertions: 1,
                    removals: 0,
                    samples: Vec::new(),
                }],
            ),
            Event::at(
                86_400,
                vec![FileChange {
                    path: "beta/a.rs".to_owned(),
                    kind: Kind::Moved {
                        from: "alpha/a.rs".to_owned(),
                    },
                    insertions: 0,
                    removals: 0,
                    samples: Vec::new(),
                }],
            ),
        ];
        let mut simulation = Simulation::new(
            events,
            &model::Options::default(),
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        let mut world = World::new();
        world.init_resource::<Assets<Mesh>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<StandardMaterial>>();
        let palette = Palette::new(&mut world, &Theme::neon());
        let materials = world.resource::<Assets<StandardMaterial>>().len();
        let mut pools = Pools::default();
        for (frame, slot) in [(18, 0), (45, 1), (18, 0), (45, 1)] {
            simulation.advance_to(frame, 30);
            sync_lod(&mut world, &mut pools, &simulation);
            sync_files(&mut world, &palette, &mut pools, &simulation);
            assert_eq!(pools.files.len(), 1);
            let entity = pools.files[&0];
            let visual = world.get::<FileVisual>(entity).expect("file has a visual");
            assert_eq!(
                &world
                    .get::<MeshMaterial3d<StandardMaterial>>(visual.membership)
                    .expect("membership ring material")
                    .0,
                palette.directory(slot, 1),
            );
            assert_eq!(
                &world
                    .get::<Mesh3d>(visual.membership)
                    .expect("membership ring mesh")
                    .0,
                palette.membership_ring(slot, 1),
            );
            assert_eq!(
                world
                    .get::<MeshMaterial3d<StandardMaterial>>(visual.glyph)
                    .expect("file icon material")
                    .0,
                visual.heat_material
            );
            assert_eq!(
                world.resource::<Assets<StandardMaterial>>().len(),
                materials,
            );
        }
    }

    #[test]
    fn cold_scene_does_not_mutate_materials() {
        use bevy::asset::{AssetApp, AssetEvent, AssetPlugin};
        let mut events = crate::timeline::synthetic();
        events.truncate(1);
        events[0].changes = (0..3000)
            .map(|id| crate::timeline::FileChange {
                path: format!("files/f{id}.rs"),
                kind: crate::timeline::Kind::Added,
                insertions: 10,
                removals: 0,
                ..default()
            })
            .collect();
        let mut simulation = Simulation::new(
            events,
            &model::Options {
                heat_half_life: 0.01,
                ..default()
            },
            &Theme::neon(),
            &crate::contributors::Mappings::default(),
        );
        simulation.advance_to(60, 60);
        assert_eq!(simulation.layout().files().count(), 3000);
        assert!(
            simulation
                .layout()
                .files()
                .all(|(_, file)| file.heat < 0.001)
        );
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .init_asset::<Image>()
            .init_asset::<StandardMaterial>();
        let palette = Palette::new(app.world_mut(), &Theme::neon());
        let mut pools = Pools::default();
        sync_lod(app.world_mut(), &mut pools, &simulation);
        sync_files(app.world_mut(), &palette, &mut pools, &simulation);
        app.update();
        app.world_mut()
            .resource_mut::<Messages<AssetEvent<StandardMaterial>>>()
            .clear();
        let material_count = app.world().resource::<Assets<StandardMaterial>>().len();
        let mut mutations = 0;
        for _ in 0..60 {
            sync_lod(app.world_mut(), &mut pools, &simulation);
            sync_files(app.world_mut(), &palette, &mut pools, &simulation);
            app.update();
            mutations += app
                .world_mut()
                .resource_mut::<Messages<AssetEvent<StandardMaterial>>>()
                .drain()
                .filter(|event| matches!(event, AssetEvent::Modified { .. }))
                .count();
        }
        println!(
            "3000 files, 60 unchanged cold frames: {mutations} material modifications; {material_count} allocated materials"
        );
        assert_eq!(mutations, 0);
    }
}
