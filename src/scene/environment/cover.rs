use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use super::*;
use crate::{
    contributors::Mappings,
    model::{Options, framing},
    scene::{Frame, Playback},
    theme::Theme,
    tile_planner::{Space, Tile},
    timeline::{Event, FileChange, Identity, Kind},
};

#[derive(Clone)]
struct Observation {
    field: [Vec2; 4],
    exempt: bool,
    tiles: usize,
    tails: usize,
}

#[derive(Resource, Default)]
struct Audit(Arc<Mutex<BTreeMap<u32, Observation>>>);

#[derive(Resource)]
struct Gutters(Entity, Handle<Mesh>);

fn prepare_palette(world: &mut World) -> (Entity, Handle<Mesh>) {
    let environment = world.resource::<Environment>();
    let (plane, floor, ground, finish) = (
        environment.plane,
        environment.tile_floor.entity,
        environment.material.clone(),
        environment.tile_floor.material.clone(),
    );
    for (handle, color) in [
        (ground, Color::srgb(1.0, 0.0, 0.0)),
        (finish, Color::srgb(0.0, 0.0, 1.0)),
    ] {
        *world
            .resource_mut::<Assets<StandardMaterial>>()
            .get_mut(&handle)
            .unwrap() = StandardMaterial {
            base_color: color,
            unlit: true,
            ..default()
        };
    }
    if !world.contains_resource::<Gutters>() {
        let mesh = world.resource_mut::<Assets<Mesh>>().add(Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        ));
        let material =
            world
                .resource_mut::<Assets<StandardMaterial>>()
                .add(StandardMaterial {
                    base_color: Color::srgb(0.0, 1.0, 0.0),
                    unlit: true,
                    ..default()
                });
        let entity = crate::scene::spawn_in_field(
            world,
            (
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material),
                Transform::IDENTITY,
                NoFrustumCulling,
            ),
        )
        .id();
        world.insert_resource(Gutters(entity, mesh));
    }
    let (gutter_entity, gutter_mesh) = {
        let gutters = world.resource::<Gutters>();
        (gutters.0, gutters.1.clone())
    };
    for (entity, mut visibility) in world
        .query_filtered::<(Entity, &mut Visibility), Or<(With<Mesh3d>, With<Node>)>>()
        .iter_mut(world)
    {
        if ![plane, floor, gutter_entity].contains(&entity) {
            *visibility = Visibility::Hidden;
        }
    }
    let mut cameras = world.query_filtered::<Entity, With<SceneCamera>>();
    let camera_entity = cameras.single(world).unwrap();
    world
        .entity_mut(camera_entity)
        .remove::<(Skybox, bevy::post_process::bloom::Bloom)>();
    (camera_entity, gutter_mesh)
}

fn flat_palette(world: &mut World) {
    let (camera_entity, gutter_mesh) = prepare_palette(world);
    let simulation = &world.resource::<Playback>().0;
    let tails = simulation.repository_trails();
    let tiles: Vec<_> = (0..simulation.layout().repositories.len())
        .filter_map(|id| simulation.visible_repository_tile(id))
        .chain(tails.iter().map(|&(_, tile)| tile))
        .collect();
    let padding = Vec2::splat(4.0) / framing::VIEWPORT;
    let positions: Vec<_> = tiles
        .iter()
        .flat_map(|&tile| {
            let outer = Tile {
                low: tile.low - padding,
                high: tile.high + padding,
            };
            [
                Tile {
                    low: outer.low,
                    high: Vec2::new(tile.low.x, outer.high.y),
                },
                Tile {
                    low: Vec2::new(tile.high.x, outer.low.y),
                    high: outer.high,
                },
                Tile {
                    low: Vec2::new(tile.low.x, outer.low.y),
                    high: Vec2::new(tile.high.x, tile.low.y),
                },
                Tile {
                    low: Vec2::new(tile.low.x, tile.high.y),
                    high: Vec2::new(tile.high.x, outer.high.y),
                },
            ]
            .into_iter()
            .flat_map(|ring| crate::scene::glass_positions(Some(ring)))
        })
        .collect();
    let camera = world.get::<Camera>(camera_entity).unwrap();
    let pose = world.get::<GlobalTransform>(camera_entity).unwrap();
    let field = simulation.field_space();
    let bounds = Space::new(4.0, field.scale().recip()).field(framing::MARGIN);
    let polygon = bounds.ground().map(|point| {
        camera
            .world_to_viewport(
                pose,
                field.to_world(Vec3::new(point.x, GLASS_BOTTOM, point.y)),
            )
            .unwrap()
    });
    let archiving = (0..simulation.layout().repositories.len()).any(|id| {
        simulation.visible_repository_tile(id).is_some()
            && simulation.repository_effect(id).0 > 0.0
    });
    let observation = Observation {
        field: polygon,
        exempt: archiving || tiles.is_empty(),
        tiles: tiles.len() - tails.len(),
        tails: tails.len(),
    };
    let frame = world.resource::<Frame>().index;
    world
        .resource::<Audit>()
        .0
        .lock()
        .unwrap()
        .insert(frame, observation);
    let mut meshes = world.resource_mut::<Assets<Mesh>>();
    let mut mesh = meshes.get_mut(&gutter_mesh).unwrap();
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_NORMAL,
        vec![[0.0, 1.0, 0.0]; positions.len()],
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
}

fn background_pixels(image: &image::RgbImage, observation: &Observation) -> usize {
    if observation.exempt {
        return 0;
    }
    image
        .enumerate_pixels()
        .filter(|&(x, y, pixel)| {
            if pixel[0] < 240 || pixel[1] > 15 || pixel[2] > 15 {
                return false;
            }
            let point = Vec2::new(
                f32::from(u16::try_from(x).unwrap()) + 0.5,
                f32::from(u16::try_from(y).unwrap()) + 0.5,
            );
            let sides: Vec<_> = (0..4)
                .map(|i| {
                    let start = observation.field[i];
                    let edge = observation.field[(i + 1) % 4] - start;
                    edge.perp_dot(point - start) / edge.length()
                })
                .collect();
            sides.iter().all(|&distance| distance > 1.0)
                || sides.iter().all(|&distance| distance < -1.0)
        })
        .count()
}

fn history(archived: [bool; 2]) -> Simulation {
    const SHARED_ARCHIVE_DAY: i64 = 25;
    let archive = archived.contains(&true);
    let mut events = Vec::new();
    let writes = if archive {
        vec![(0, 0, 8), (1, 16, 1)]
    } else {
        vec![(0, 0, 100), (1, 0, 100), (1, 4, 16)]
    };
    for (repository, day, files) in writes {
        let offset = if !archive && day == 4 { 100 } else { 0 };
        let changes = (offset..offset + files)
            .map(|id| FileChange {
                path: format!("files/{id}.rs"),
                insertions: 1,
                ..default()
            })
            .collect();
        let mut event = Event::at(day * 86_400, changes);
        event.author = Identity::new(
            &format!("Author{repository}"),
            &format!("a{repository}@example.invalid"),
        );
        crate::repositories::namespace(std::slice::from_mut(&mut event), repository);
        events.push(event);
    }
    for day in match archived {
        [true, true] => 17..SHARED_ARCHIVE_DAY,
        [false, false] => 5..24,
        _ => 17..80,
    } {
        let repository = usize::from(day % 2 != 0 && (!archive || day <= 24));
        let mut event = Event::at(
            day * 86_400,
            vec![FileChange {
                path: "files/0.rs".into(),
                kind: Kind::Modified,
                insertions: 1,
                ..default()
            }],
        );
        event.author = Identity::new(
            &format!("Author{repository}"),
            &format!("a{repository}@example.invalid"),
        );
        crate::repositories::namespace(std::slice::from_mut(&mut event), repository);
        events.push(event);
    }
    let mut simulation = Simulation::with_repositories(
        events,
        &Options {
            seconds_per_day: if archive { 0.25 } else { 1.0 },
            max_idle_seconds: if archive { 0.25 } else { 5.0 },
            repository_archived: archived.into(),
            repository_ends: vec![
                (archived == [true; 2])
                    .then_some(SHARED_ARCHIVE_DAY * 86_400);
                2
            ],
            ..default()
        },
        &Theme::neon(),
        &Mappings::default(),
        &["One".into(), "Two".into()],
    );
    simulation.repository_boundary = crate::repositories::Boundary::Glass;
    simulation
}

#[test]
#[ignore = "requires a graphics adapter; renders flat-palette cover frames"]
fn births_swaps_and_archives_leave_background_only_in_gutters() {
    let scratch = tempfile::tempdir().unwrap();
    let root = std::env::var_os("CODESTRAND_COVER_PROOF")
        .map_or_else(|| scratch.path().to_path_buf(), std::path::PathBuf::from);
    std::fs::create_dir_all(&root).unwrap();
    for (name, archive) in [("swap", false), ("birth-archive", true)] {
        let simulation = history([false, archive]);
        let frames = simulation.frames(4).unwrap();
        let audit = Audit::default();
        let observations = Arc::clone(&audit.0);
        let (mut app, target) = crate::scene::headless(
            simulation,
            String::new(),
            4,
            crate::resolution::Resolution {
                width: 640,
                height: 360,
            },
        );
        app.insert_resource(audit).add_systems(
            PostUpdate,
            flat_palette.after(crate::scene::labels).before(
                bevy::camera::visibility::VisibilitySystems::VisibilityPropagate,
            ),
        );
        let directory = root.join(name);
        crate::export::prepare(&directory).unwrap();
        crate::export::render(&directory, (app, target), Some(frames), 4, None, None)
            .unwrap();
        let observations = observations.lock().unwrap();
        assert!(
            observations
                .values()
                .any(|row| !row.exempt && row.tiles == 2)
        );
        if archive {
            assert!(observations.values().any(|row| row.exempt && row.tiles > 0));
        } else {
            assert!(
                observations.values().any(|row| row.tails > 0),
                "fixture must exercise swap tails"
            );
        }
        for (&frame, observation) in observations.iter() {
            let path = directory.join(format!("frame-{frame:05}.png"));
            if frame >= frames {
                continue;
            }
            let image = image::open(path).unwrap().to_rgb8();
            assert_eq!(
                background_pixels(&image, observation),
                0,
                "{name} frame{frame}"
            );
        }
    }
}

#[test]
fn background_detector_rejects_an_interior_hole() {
    let observation = Observation {
        field: [
            Vec2::ZERO,
            Vec2::new(10.0, 0.0),
            Vec2::splat(10.0),
            Vec2::new(0.0, 10.0),
        ],
        exempt: false,
        tiles: 1,
        tails: 0,
    };
    let mut image = image::RgbImage::from_pixel(10, 10, image::Rgb([0, 0, 255]));
    assert_eq!(background_pixels(&image, &observation), 0);
    image.put_pixel(5, 5, image::Rgb([255, 0, 0]));
    assert_eq!(background_pixels(&image, &observation), 1);
}

const COLOR_POSES: [(Vec3, Vec3, Vec3); 6] = [
    (Vec3::new(0.0, 60.0, 0.0), Vec3::ZERO, Vec3::NEG_Z),
    (Vec3::new(24.0, 34.0, 51.0), Vec3::ZERO, Vec3::Y),
    (
        Vec3::new(55.0, 7.0, 48.0),
        Vec3::new(4.0, 0.0, -3.0),
        Vec3::Y,
    ),
    (
        Vec3::new(55.0, 7.0, 48.0),
        Vec3::new(-4.0, -4.0, 4.0),
        Vec3::Y,
    ),
    (
        Vec3::new(-55.0, 24.0, -50.0),
        Vec3::new(-3.0, 0.0, 4.0),
        Vec3::Y,
    ),
    (Vec3::new(-105.0, 16.0, 48.0), Vec3::ZERO, Vec3::Y),
];

fn color_pose(frame: u32) -> Transform {
    let (eye, focus, up) = COLOR_POSES[frame as usize / 2 % COLOR_POSES.len()];
    Transform::from_translation(eye).looking_at(focus, up)
}

#[test]
fn camera_poses_keep_floors_behind_glass_in_the_expected_pass() {
    for archive in [false, true] {
        let mut simulation = history([false, archive]);
        let mut world = World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<Mesh>>();
        let camera = world
            .spawn((
                SceneCamera,
                Projection::Perspective(default()),
                Transform::default(),
            ))
            .id();
        setup(&mut world, ThemeName::Neon, Handle::default());
        let mut saw_tail = false;
        let mut saw_fade = false;
        let mut saw_birth = false;
        let mut previous_count = 0;
        for frame in 0..simulation.frames(4).unwrap() {
            simulation.advance_to(frame, 4);
            let pose = color_pose(frame);
            *world.get_mut::<Transform>(camera).unwrap() = pose;
            place_tile_floor(&mut world, &simulation);

            let trails = simulation.repository_trails();
            saw_tail |= !trails.is_empty();
            let live = (0..2).filter_map(|index| {
                simulation
                    .visible_repository_tile(index)
                    .map(|tile| (index, tile))
            });
            let visible: Vec<_> = live.chain(trails).collect();
            saw_birth |= previous_count == 1 && visible.len() > 1;
            previous_count = visible.len();
            saw_fade |= check_projected_floors(&world, &simulation, pose, &visible);
        }
        if archive {
            assert!(saw_birth && saw_fade);
        } else {
            assert!(saw_tail);
        }
    }
}

fn check_projected_floors(
    world: &World,
    simulation: &Simulation,
    pose: Transform,
    visible: &[(usize, Tile)],
) -> bool {
    let env = world.resource::<Environment>();
    let materials = world.resource::<Assets<StandardMaterial>>();
    let meshes = world.resource::<Assets<Mesh>>();
    let field = simulation.field_space();
    let to_view = pose.compute_affine().inverse();
    let mut fading = false;
    for (floor, mode) in [
        (&env.tile_floor, AlphaMode::Opaque),
        (&env.fading_floor, AlphaMode::Blend),
    ] {
        let material = materials.get(&floor.material).unwrap();
        assert_eq!(material.alpha_mode, mode);
        assert_eq!(material.base_color, Color::srgb(0.02, 0.036, 0.06));
        let expected: Vec<_> = visible
            .iter()
            .filter_map(|&(index, tile)| {
                let alpha = simulation.repository_effect(index).1;
                (alpha > 0.0 && (alpha < 1.0) == (mode == AlphaMode::Blend))
                    .then_some((tile, alpha))
            })
            .collect();
        let visibility = world.get::<Visibility>(floor.entity).unwrap();
        if expected.is_empty() {
            assert_eq!(*visibility, Visibility::Hidden);
            continue;
        }
        assert_ne!(*visibility, Visibility::Hidden);
        fading |= mode == AlphaMode::Blend;
        let mesh = meshes.get(&floor.mesh).unwrap();
        let Some(VertexAttributeValues::Float32x3(positions)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("floor positions");
        };
        let Some(VertexAttributeValues::Float32x4(colors)) =
            mesh.attribute(Mesh::ATTRIBUTE_COLOR)
        else {
            panic!("floor colours");
        };
        assert_eq!(positions.len(), expected.len() * 6);
        assert_eq!(colors.len(), positions.len());
        for ((tile, alpha), (positions, colors)) in expected.into_iter().zip(
            positions
                .as_chunks::<6>()
                .0
                .iter()
                .zip(colors.as_chunks::<6>().0),
        ) {
            for ((floor, glass), color) in positions
                .iter()
                .zip(glass_positions(Some(tile)))
                .zip(colors)
            {
                let floor =
                    to_view.transform_point3(field.to_world(Vec3::from_array(*floor)));
                let glass =
                    to_view.transform_point3(field.to_world(Vec3::from_array(glass)));
                assert!((floor.normalize() - glass.normalize()).length() < 0.00001);
                assert!(floor.length() > glass.length());
                assert!((color[3] - alpha).abs() < f32::EPSILON);
            }
        }
    }
    fading
}

#[derive(Resource, Default)]
struct ColorAudit(Arc<Mutex<BTreeMap<u32, ColorFrame>>>);

struct ColorFrame {
    pose: Transform,
    samples: Vec<ColorSample>,
}

struct ColorSample {
    repository: usize,
    pixel: bevy::math::UVec2,
    expected: [u8; 3],
    fading: bool,
}

fn color_camera(mut commands: Commands, frame: Res<Frame>) {
    commands.insert_resource(crate::scene::ScriptedCamera(color_pose(
        frame.into_inner().index,
    )));
}

fn paint_tile_colors(world: &mut World, opacity: &[f32]) {
    let environment = world.resource::<Environment>();
    let plane = environment.plane;
    let floor = environment.tile_floor.entity;
    let fading = environment.fading_floor.entity;
    let ground = environment.material.clone();
    let finish = environment.tile_floor.material.clone();
    let fade = environment.fading_floor.material.clone();
    let mut privileged = vec![plane, floor, fading];
    let glass: Vec<_> = world
        .query::<(
            Entity,
            &crate::scene::RepositoryGlass,
            &MeshMaterial3d<StandardMaterial>,
        )>()
        .iter(world)
        .map(|(entity, region, material)| {
            privileged.push(entity);
            (region.0, material.0.clone())
        })
        .collect();
    let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
    for (handle, color) in [
        (ground, LinearRgba::RED),
        (finish, LinearRgba::BLUE),
        (fade, LinearRgba::BLUE),
    ] {
        let mut material = materials.get_mut(&handle).unwrap();
        material.base_color = color.into();
        material.base_color_texture = None;
    }
    for (repository, handle) in glass {
        let color = LinearRgba::new(
            if repository == 0 { 0.0 } else { 1.0 },
            1.0,
            0.0,
            opacity[repository] * 0.5,
        );
        materials.get_mut(&handle).unwrap().base_color = color.into();
    }
    for (entity, mut visibility) in world
        .query_filtered::<(Entity, &mut Visibility), Or<(With<Mesh3d>, With<Node>)>>()
        .iter_mut(world)
    {
        if !privileged.contains(&entity) {
            *visibility = Visibility::Hidden;
        }
    }
}

fn interior_pixel(
    camera: &Camera,
    pose: &GlobalTransform,
    field: framing::FieldSpace,
    tile: Tile,
) -> Option<bevy::math::UVec2> {
    let project = |point| {
        let point = framing::field_to_world(point);
        let point = field.to_world(Vec3::new(point.x, GLASS_BOTTOM, point.y));
        camera.world_to_viewport(pose, point).ok()
    };
    let centre = project(tile.low.midpoint(tile.high))?;
    if centre.cmplt(Vec2::splat(2.0)).any()
        || centre
            .cmpge(camera.logical_viewport_size()? - Vec2::splat(2.0))
            .any()
    {
        return None;
    }
    let [a, b, c, d] = tile.corners().map(project);
    let corners = [a?, b?, c?, d?];
    for index in 0..corners.len() {
        let start = corners[index];
        let edge = corners[(index + 1) % corners.len()] - start;
        if edge.perp_dot(centre - start).abs() <= 2.0 * edge.length() {
            return None;
        }
    }
    Some(centre.as_uvec2())
}

fn sample_tile_colors(world: &mut World) {
    let simulation = &world.resource::<Playback>().0;
    let opacity: Vec<_> = (0..simulation.layout().repositories.len())
        .map(|index| simulation.repository_effect(index).1)
        .collect();
    paint_tile_colors(world, &opacity);
    let camera_entity = world
        .query_filtered::<Entity, With<SceneCamera>>()
        .single(world)
        .unwrap();
    world
        .entity_mut(camera_entity)
        .remove::<(Skybox, bevy::post_process::bloom::Bloom)>();
    let camera = world.get::<Camera>(camera_entity).unwrap();
    let pose = world.get::<GlobalTransform>(camera_entity).unwrap();
    let simulation = &world.resource::<Playback>().0;
    let field = simulation.field_space();
    let tiles = (0..opacity.len())
        .filter_map(|index| {
            simulation
                .visible_repository_tile(index)
                .map(|tile| (index, tile))
        })
        .chain(simulation.repository_trails());
    let mut samples = Vec::new();
    for (repository, tile) in tiles {
        let Some(pixel) = interior_pixel(camera, pose, field, tile) else {
            continue;
        };
        let alpha = opacity[repository];
        let tint_alpha = alpha * 0.5;
        let expected = LinearRgba::new(
            (1.0 - alpha) * (1.0 - tint_alpha)
                + if repository == 0 { 0.0 } else { tint_alpha },
            tint_alpha,
            alpha * (1.0 - tint_alpha),
            1.0,
        );
        let [r, g, b, _] = Srgba::from(expected).to_u8_array();
        samples.push(ColorSample {
            repository,
            pixel,
            expected: [r, g, b],
            fading: alpha > 0.0 && alpha < 1.0,
        });
    }
    let frame = world.resource::<Frame>().index;
    let pose = pose.compute_transform();
    world
        .resource::<ColorAudit>()
        .0
        .lock()
        .unwrap()
        .insert(frame, ColorFrame { pose, samples });
}

#[test]
#[ignore = "requires a graphics adapter"]
fn oblique_camera_keeps_tile_colors_through_birth_swap_and_archive() {
    let root = tempfile::tempdir().unwrap();
    for (name, archive) in [("swap", false), ("birth-archive", true)] {
        let simulation = history([archive; 2]);
        let fps = 4;
        let frames = simulation.frames(fps).unwrap();
        let audit = ColorAudit::default();
        let observations = Arc::clone(&audit.0);
        let resolution = crate::resolution::Resolution {
            width: 640,
            height: 360,
        };
        let (mut app, target) =
            crate::scene::headless(simulation, String::new(), fps, resolution);
        app.insert_resource(audit)
            .add_systems(Update, color_camera.before(crate::scene::animate))
            .add_systems(
                PostUpdate,
                sample_tile_colors.after(crate::scene::labels).before(
                    bevy::camera::visibility::VisibilitySystems::VisibilityPropagate,
                ),
            );
        let directory = root.path().join(name);
        crate::export::prepare(&directory).unwrap();
        crate::export::render(&directory, (app, target), Some(frames), fps, None, None)
            .unwrap();
        let mut sampled_poses: Vec<(Transform, usize)> = Vec::new();
        let mut saw_overlapping_fades = false;
        for (&frame, ColorFrame { pose, samples }) in
            observations.lock().unwrap().iter()
        {
            if samples.is_empty() {
                continue;
            }
            match sampled_poses.iter_mut().find(|(sampled, _)| {
                sampled.translation.abs_diff_eq(pose.translation, 1e-5)
                    && sampled.rotation.abs_diff_eq(pose.rotation, 1e-5)
            }) {
                Some((_, count)) => *count += samples.len(),
                None => sampled_poses.push((*pose, samples.len())),
            }
            let fading_tiles = [0, 1].map(|repository| {
                samples
                    .iter()
                    .any(|sample| sample.repository == repository && sample.fading)
            });
            assert!(
                archive || fading_tiles == [false; 2],
                "{name} frame {frame}"
            );
            let image = image::open(directory.join(format!("frame-{frame:05}.png")))
                .unwrap()
                .to_rgb8();
            for sample in samples {
                let actual = image.get_pixel(sample.pixel.x, sample.pixel.y).0;
                assert!(
                    actual
                        .into_iter()
                        .zip(sample.expected)
                        .all(|(a, e)| a.abs_diff(e) <= 4),
                    "{name} frame {frame}, fading tiles {fading_tiles:?}, pose {pose:?}, \
                     tile {} at {}: {actual:?} vs {:?}",
                    sample.repository,
                    sample.pixel,
                    sample.expected,
                );
            }
            saw_overlapping_fades |= fading_tiles == [true; 2];
        }
        let same_eye_poses = sampled_poses
            .iter()
            .filter(|(pose, _)| pose.translation.abs_diff_eq(COLOR_POSES[2].0, 1e-5))
            .count();
        assert_eq!(
            same_eye_poses, 2,
            "{name} must sample both same-eye rotations"
        );
        assert_eq!(sampled_poses.len(), COLOR_POSES.len(), "{sampled_poses:?}");
        assert!(
            sampled_poses.iter().all(|(_, count)| *count >= 2),
            "{sampled_poses:?}"
        );
        assert_eq!(saw_overlapping_fades, archive, "{name} overlapping fades");
    }
}

mod neon;
