use super::*;

#[derive(Component)]
struct RibbonWitness;

#[derive(Component)]
struct OverlappingRibbon;

#[derive(Resource, Default)]
struct Samples(Arc<Mutex<BTreeMap<u32, [UVec2; 5]>>>);

const FLOOR: [u8; 3] = [71, 6, 59];

fn isolate_ribbon(world: &mut World) {
    if world
        .query_filtered::<Entity, With<RibbonWitness>>()
        .iter(world)
        .next()
        .is_none()
    {
        let palette = world.resource::<crate::scene::Palette>();
        let mesh = palette.neon_ribbon.clone();
        let material = world
            .resource_mut::<Assets<crate::scene::neon::RibbonMaterial>>()
            .add(crate::scene::neon::RibbonMaterial::for_tile(0, 0.0, 1.0));
        let floor_mesh = world
            .resource_mut::<Assets<Mesh>>()
            .add(Plane3d::default().mesh().size(1000.0, 1000.0));
        let [r, g, b] = FLOOR;
        let floor_material =
            world
                .resource_mut::<Assets<StandardMaterial>>()
                .add(StandardMaterial {
                    base_color: Color::srgb_u8(r, g, b),
                    unlit: true,
                    ..default()
                });
        world.spawn((
            RibbonWitness,
            Mesh3d(floor_mesh),
            MeshMaterial3d(floor_material),
            Transform::from_xyz(0.0, -0.1, 0.0),
        ));
        for (z, width) in [(0.0, 3.0), (6.0, 0.035)] {
            world.spawn((
                RibbonWitness,
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material.clone()),
                Transform::from_xyz(0.0, 0.0, z).with_scale(Vec3::new(
                    width,
                    0.01,
                    8.0 + 4.4 * width,
                )),
            ));
        }
        world.spawn((
            RibbonWitness,
            OverlappingRibbon,
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::from_scale(Vec3::new(3.0, 0.01, 8.0 + 4.4 * 3.0)),
        ));
    }
    let duplicate = world.resource::<Frame>().index % 2 == 1;
    *world
        .query_filtered::<&mut Visibility, With<OverlappingRibbon>>()
        .single_mut(world)
        .unwrap() = if duplicate {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
    for mut visibility in world.query_filtered::<&mut Visibility,
        (Without<RibbonWitness>, Or<(With<Mesh3d>, With<Node>)>)>().iter_mut(world) {
        *visibility = Visibility::Hidden;
    }
    let (camera, pose) = world
        .query_filtered::<(&Camera, &GlobalTransform), With<SceneCamera>>()
        .single(world)
        .unwrap();
    if camera.logical_viewport_size().is_some() {
        let samples = [(0.0, 0.0), (2.5, 0.0), (9.0, 0.0), (0.0, 5.0), (0.0, 9.0)].map(
            |(x, z)| {
                camera
                    .world_to_viewport(pose, Vec3::new(x, 0.005, z))
                    .unwrap()
                    .as_uvec2()
            },
        );
        let frame = world.resource::<Frame>().index;
        world
            .resource::<Samples>()
            .0
            .lock()
            .unwrap()
            .insert(frame, samples);
    }
}

#[test]
#[ignore = "requires a graphics adapter"]
fn oblique_camera_keeps_neon_core_halo_and_floor_distinct() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("ribbon");
    let samples = Samples::default();
    let observations = Arc::clone(&samples.0);
    let frames = u32::try_from(COLOR_POSES.len() * 2).unwrap();
    let resolution = crate::resolution::Resolution {
        width: 640,
        height: 360,
    };
    let (mut app, target) =
        crate::scene::headless(history([false; 2]), String::new(), 4, resolution);
    app.insert_resource(samples)
        .add_systems(Update, color_camera.before(crate::scene::animate))
        .add_systems(
            PostUpdate,
            isolate_ribbon.after(crate::scene::labels).before(
                bevy::camera::visibility::VisibilitySystems::VisibilityPropagate,
            ),
        );
    crate::export::prepare(&directory).unwrap();
    crate::export::render(&directory, (app, target), Some(frames), 4, None, None)
        .unwrap();
    let observations = observations.lock().unwrap();
    assert_eq!(observations.len(), frames as usize);
    for (&frame, &points) in observations.iter() {
        let image = image::open(directory.join(format!("frame-{frame:05}.png")))
            .unwrap()
            .to_rgb8();
        let [core, halo, floor, _, _] = points.map(|p| image.get_pixel(p.x, p.y).0);
        if frame % 2 == 1 {
            let single =
                image::open(directory.join(format!("frame-{:05}.png", frame - 1)))
                    .unwrap()
                    .to_rgb8();
            assert!(
                image.as_raw() == single.as_raw(),
                "overlapping ribbon changed frame {frame}"
            );
        }
        let low = points[3].min(points[4]).saturating_sub(UVec2::ONE);
        let high = points[3].max(points[4]) + UVec2::ONE;
        assert!(
            core[1] >= 245 && core[2] >= 235 && core[0] < 100,
            "frame {frame} core {core:?}"
        );
        assert!(
            halo[1] > floor[1] + 8 && halo[1] < core[1] - 8,
            "frame {frame} halo {halo:?}"
        );
        assert_eq!(floor, FLOOR, "frame {frame}");
        assert!(
            (low.y..=high.y).all(|y| (low.x..=high.x).all(|x| image
                .get_pixel(x, y)
                .0
                .into_iter()
                .zip(FLOOR)
                .all(|(c, f)| c.saturating_add(2) >= f))),
            "frame {frame} dark fringe"
        );
    }
}
