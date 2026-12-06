use super::*;

#[derive(Component)]
struct RibbonWitness;

#[derive(Component)]
struct JoinedFrame(bool);

#[derive(Resource, Default)]
struct Samples(Arc<Mutex<BTreeMap<u32, [UVec2; 10]>>>);

const FLOOR: [u8; 3] = [71, 0, 59];

fn spawn_witness(world: &mut World) {
    let palette = world.resource::<crate::scene::Palette>();
    let mesh = palette.neon_ribbon.clone();
    let material = world
        .resource_mut::<Assets<crate::scene::neon::RibbonMaterial>>()
        .add(crate::scene::neon::RibbonMaterial::new(
            crate::theme::neon_tint(0),
            true,
            0.0,
            1.0,
        ));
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
    for (center, angle, width) in [
        (Vec3::ZERO, 0.0, 3.0),
        (
            Vec3::new(13.0, 0.0, -7.0),
            std::f32::consts::FRAC_PI_2,
            0.30,
        ),
    ] {
        world.spawn((
            RibbonWitness,
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            Transform::from_translation(center)
                .with_rotation(Quat::from_rotation_y(angle))
                .with_scale(Vec3::new(width, 0.01, 8.0 + 4.4 * width)),
        ));
    }
    for width in [0.08, 0.16] {
        world.spawn((
            JoinedFrame(width > 0.08),
            RibbonWitness,
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            Transform::from_xyz(-13.0, 0.0, -7.0).with_scale(Vec3::new(
                width,
                0.01,
                4.4 * width,
            )),
        ));
    }
    let joint = Vec3::Z * 4.0;
    let tip = joint + Vec3::new(-8.0, 0.0, 6.0);
    world.spawn((
        RibbonWitness,
        JoinedFrame(true),
        Mesh3d(mesh),
        MeshMaterial3d(material),
        Transform::from_translation(joint.midpoint(tip))
            .looking_at(tip, Vec3::Y)
            .with_scale(Vec3::new(3.0, 0.01, joint.distance(tip) + 4.4 * 3.0)),
    ));
}

fn isolate_ribbon(world: &mut World) {
    if world
        .query_filtered::<Entity, With<RibbonWitness>>()
        .iter(world)
        .next()
        .is_none()
    {
        spawn_witness(world);
    }
    let joined = world.resource::<Frame>().index % 2 == 1;
    for (phase, mut visibility) in world
        .query::<(&JoinedFrame, &mut Visibility)>()
        .iter_mut(world)
    {
        *visibility = if phase.0 == joined {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
    for mut visibility in world.query_filtered::<&mut Visibility,
        (Without<RibbonWitness>, Or<(With<Mesh3d>, With<Node>)>)>().iter_mut(world) {
        *visibility = Visibility::Hidden;
    }
    let (camera, pose) = world
        .query_filtered::<(&Camera, &GlobalTransform), With<SceneCamera>>()
        .single(world)
        .unwrap();
    if camera.logical_viewport_size().is_some() {
        let samples = [
            (0.0, 0.0),
            (2.5, 0.0),
            (9.0, 0.0),
            (10.0, -7.0),
            (16.0, -7.0),
            (13.0, -7.0),
            (0.0, 4.0),
            (-5.6, 8.2),
            (2.6, 5.5),
            (-13.0, -7.0),
        ]
        .map(|(x, z)| {
            camera
                .world_to_viewport(pose, Vec3::new(x, 0.005, z))
                .unwrap()
                .as_uvec2()
        });
        let frame = world.resource::<Frame>().index;
        world
            .resource::<Samples>()
            .0
            .lock()
            .unwrap()
            .insert(frame, samples);
    }
}

fn tip_energy(image: &image::RgbImage, tip: UVec2) -> f32 {
    let floor = Color::srgb_u8(0, FLOOR[1], 0).to_linear().green;
    let mut energy = 0.0;
    for y in tip.y - 3..=tip.y + 3 {
        for x in tip.x - 3..=tip.x + 3 {
            let green = image.get_pixel(x, y)[1];
            energy += (Color::srgb_u8(0, green, 0).to_linear().green - floor).max(0.0);
        }
    }
    energy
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
        let [core, halo, floor, _, _, thin, joint, arm, overlap, _] =
            points.map(|p| image.get_pixel(p.x, p.y).0);
        if frame % 2 == 1 {
            let single =
                image::open(directory.join(format!("frame-{:05}.png", frame - 1)))
                    .unwrap()
                    .to_rgb8();
            // Doubling a subpixel tip's diameter quadruples the area emitting light.
            let small = tip_energy(&single, points[9]);
            let large = tip_energy(&image, points[9]);
            assert!(
                small > 0.0 && (2.5..=6.0).contains(&(large / small)),
                "frame {frame}: tip energy {small} -> {large}"
            );
            let p = points[8];
            let isolated = single.get_pixel(p.x, p.y).0;
            assert!(
                overlap
                    .iter()
                    .zip(isolated)
                    .all(|(&a, b)| a.abs_diff(b) <= 2),
                "frame {frame}: joined {overlap:?}, isolated {isolated:?}"
            );
            assert!(
                arm[1] > 220 && arm[2] > 210,
                "frame {frame} angled arm {arm:?}"
            );
        }
        if frame / 2 == 0 {
            assert!(core[1] >= 245 && core[2] >= 235, "overhead core {core:?}");
        }
        let low = points[3].min(points[4]).saturating_sub(UVec2::ONE);
        let high = points[3].max(points[4]) + UVec2::ONE;
        assert!(
            core[1] > 220 && core[2] > 210 && core[0] < 100,
            "frame {frame} core {core:?}"
        );
        assert!(
            halo[1] > floor[1] + 8 && halo[1] < core[1] - 8,
            "frame {frame} halo {halo:?}"
        );
        assert!(thin[1] > floor[1] + 8, "frame {frame} thin centre {thin:?}");
        assert!(
            joint[1] > 220 && joint[2] > 210,
            "frame {frame} joint {joint:?}"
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
