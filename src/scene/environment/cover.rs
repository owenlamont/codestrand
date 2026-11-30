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
        environment.tile_floor,
        environment.material.clone(),
        environment.tile_material.clone(),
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

fn history(archive: bool) -> Simulation {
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
    for day in if archive { 17..80 } else { 5..24 } {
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
            repository_archived: vec![false, archive],
            repository_ends: vec![None; 2],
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
#[ignore = "requires a graphics adapter; local flat-palette cover proof"]
fn births_swaps_and_archives_leave_background_only_in_gutters() {
    let root =
        std::env::var_os("CODESTRAND_COVER_PROOF").expect("explicit proof directory");
    let root = std::path::PathBuf::from(root);
    std::fs::create_dir_all(&root).unwrap();
    for (name, archive) in [("swap", false), ("birth-archive", true)] {
        let simulation = history(archive);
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
