use super::*;
use crate::timeline::{Event, FileChange, Kind};

fn added(path: &str) -> FileChange {
    FileChange {
        path: path.into(),
        ..Default::default()
    }
}

fn fixture(events: Vec<Event>) -> (World, Palette, Pools, Simulation) {
    file_scene(Simulation::new(
        events,
        &model::Options::default(),
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
    ))
}

fn file_scene(mut simulation: Simulation) -> (World, Palette, Pools, Simulation) {
    simulation.advance_to(18, 30);
    let mut world = World::new();
    world.init_resource::<Assets<Mesh>>();
    world.init_resource::<Assets<Image>>();
    world.init_resource::<Assets<StandardMaterial>>();
    let palette = Palette::new(&mut world, simulation.theme());
    let mut pools = Pools::default();
    sync_files(&mut world, &palette, &mut pools, &simulation);
    (world, palette, pools, simulation)
}

#[test]
fn a_dense_neighbour_does_not_shrink_a_lone_file() {
    let mut events = vec![
        Event::at(0, vec![added("leaf.rs")]),
        Event::at(
            86_400,
            (0..16).map(|i| added(&format!("{i}/leaf.rs"))).collect(),
        ),
    ];
    crate::repositories::namespace(&mut events[..1], 0);
    crate::repositories::namespace(&mut events[1..], 1);
    let simulation = Simulation::with_repositories(
        events,
        &model::Options::default(),
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
        &["flat".into(), "nested".into()],
    );
    let (mut world, palette, mut pools, mut simulation) = file_scene(simulation);
    for second in [4, 12] {
        simulation.advance_to(second, 1);
        sync_files(&mut world, &palette, &mut pools, &simulation);
    }
    let layout = simulation.layout();
    let file = layout.file(0).unwrap();
    let local = file.draw_scale(layout);
    assert_eq!(layout.files().count(), 17);
    assert_eq!(
        world.get::<Transform>(pools.files[&0]).unwrap().scale,
        Vec3::splat(local)
    );
}

#[test]
fn files_keep_full_width_while_they_close_up() {
    let files: Vec<_> = (0..40).map(|i| added(&format!("src/{i}.rs"))).collect();
    let start = Event::at(0, files.clone());
    let mut files = files[1..39].to_vec();
    for file in &mut files {
        file.kind = Kind::Deleted;
    }
    let late = Event::at(20 * 86_400, Vec::new());
    let (mut world, palette, mut pools, mut simulation) =
        fixture(vec![start, Event::at(86_400, files), late]);
    let glyph = simulation.theme().glyph_transform();
    let mut gaps: Vec<f32> = Vec::new();
    let mut distinct = false;
    for frame in 36..simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        let layout = simulation.layout();
        sync_files(&mut world, &palette, &mut pools, &simulation);
        let (focus, distance) = simulation.planner_view();
        let [a, b] = [0, 39].map(|id| {
            let transform = world.get::<Transform>(pools.files[&id]).unwrap();
            let file = layout.file(id).unwrap();
            let scale = file.draw_scale(layout);
            if file.state != crate::layout::Presence::Arriving {
                assert_eq!(
                    transform.scale,
                    Vec3::splat(scale),
                    "file {id}, frame {frame}"
                );
            }
            let centre = transform.transform_point(glyph.translation) - focus;
            let depth = distance - centre.y;
            let width = glyph.scale.x * transform.scale.x / depth;
            Rect::from_center_size(centre.xz() / depth, Vec2::splat(width))
        });
        let overlap = a.intersect(b).size().min_element() > 0.0;
        let settled = [0, 39].map(|id| layout.file(id).unwrap().state);
        if settled == [crate::layout::Presence::Present; 2] {
            gaps.push(a.center().distance(b.center()) / a.width());
        }
        distinct = !overlap && a.width() > 0.0 && b.width() > 0.0;
    }
    let changes = gaps
        .windows(2)
        .filter(|pair| (pair[0] - pair[1]).abs() > 0.01);
    assert!(changes.count() > 5, "the survivors never move");
    assert!(distinct, "the survivors must settle in separate slots");
}

/// One file fills its tile, so it lands far larger than its contributor.
#[test]
fn a_large_file_grows_from_its_drawn_avatars_size_as_it_flies() {
    for partners in [0, 1] {
        let mut event = Event::at(0, vec![added("main.rs")]);
        event.co_authors = (0..partners)
            .map(|index| crate::timeline::Identity {
                name: format!("Partner {index}").into(),
                email: format!("{index}@example.com").into(),
            })
            .collect();
        let (mut world, palette, mut pools, mut simulation) = fixture(vec![event]);
        let theme = Theme::neon();
        let mut flying = 0;
        for frame in 0..600 {
            simulation.advance_to(frame, 60);
            sync_files(&mut world, &palette, &mut pools, &simulation);
            sync_activity(&mut world, &palette, &mut pools, &simulation);
            let layout = simulation.layout();
            let Some(file) = layout.file(0) else { continue };
            let circle = |scale: f32| scale * theme.membership_radii.y;
            let drawn =
                circle(world.get::<Transform>(pools.files[&0]).unwrap().scale.x);
            let landed = circle(file.draw_scale(layout));
            if file.state != crate::layout::Presence::Arriving {
                assert_eq!(drawn, landed);
                continue;
            }
            let avatar = &simulation.avatars()[file.arrival_author];
            let disc = world
                .get::<Transform>(pools.avatars[file.arrival_author])
                .unwrap()
                .scale
                .x
                * theme.avatar_radius
                / avatar.display_presence();
            assert!(disc < 0.5 * landed);
            let expected = disc + (landed - disc) * file.presence;
            assert!((drawn / expected - 1.0).abs() < 1e-3, "{partners} partners");
            flying += 1;
        }
        assert!(flying > 10);
    }
}

#[test]
fn glyph_cache_follows_theme_changes_and_reset() {
    let (mut world, palette, mut pools, mut simulation) =
        fixture(vec![Event::at(0, vec![added("main.rs")])]);
    let entity = pools.files[&0];
    let mut theme = crate::theme::ThemeName::Phosphor.build();
    theme.glyphs = &[];
    simulation.set_theme(theme);
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    assert_eq!(world.get::<FileVisual>(entity).unwrap().glyph_kind, 0);
    simulation.set_theme(Theme::neon());
    simulation.restart();
    simulation.advance_to(18, 30);
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    assert_eq!(
        world.get::<FileVisual>(entity).unwrap().glyph_kind,
        simulation.theme().glyph_kind("main.rs")
    );
    assert_ne!(world.get::<FileVisual>(entity).unwrap().glyph_kind, 0);
    world.get_mut::<FileVisual>(entity).unwrap().glyph_kind = 0;
    world.insert_resource(Playback(simulation));
    world.insert_resource(palette);
    switch_theme(&mut world, crate::theme::ThemeName::Neon);
    let palette = world.remove_resource::<Palette>().unwrap();
    let simulation = world.remove_resource::<Playback>().unwrap().0;
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    assert_eq!(
        world.get::<FileVisual>(entity).unwrap().glyph_kind,
        simulation.theme().glyph_kind("main.rs")
    );
}

#[test]
fn retention_removes_replaced_file_when_layout_counts_match() {
    let (mut world, palette, mut pools, mut simulation) = fixture(vec![
        Event::at(0, vec![added("a.rs"), added("b.rs")]),
        Event::at(
            86_400,
            vec![
                FileChange {
                    path: "a.rs".into(),
                    kind: Kind::Moved {
                        from: "b.rs".into(),
                    },
                    ..Default::default()
                },
                added("c.rs"),
            ],
        ),
    ]);
    let removed = pools.files[&0];
    let children = world.get::<Children>(removed).unwrap().to_vec();
    let count = pools.files.len();
    simulation.advance_to(90, 30);
    assert_eq!(simulation.layout().files().count(), count);
    assert!(simulation.layout().file(0).is_none());
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    assert_eq!(pools.files.len(), count);
    assert!(!pools.files.contains_key(&0));
    assert!(world.get_entity(removed).is_err());
    assert!(children.into_iter().all(|e| world.get_entity(e).is_err()));
}

#[test]
fn hidden_halo_stays_untouched_and_updates_when_glowing() {
    let (mut world, palette, mut pools, mut simulation) =
        fixture(vec![Event::at(0, vec![added("main.rs")])]);
    let halo = world.get::<FileVisual>(pools.files[&0]).unwrap().halo;
    simulation.advance_to(600, 30);
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    assert_eq!(world.get::<Visibility>(halo), Some(&Visibility::Hidden));
    world.clear_trackers();
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    assert!(!world.entity(halo).get_ref::<Mesh3d>().unwrap().is_changed());
    simulation.advance_to(18, 30);
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    let file = simulation.layout().file(0).unwrap();
    let level = styling::activity_level(file.activity);
    assert_eq!(world.get::<Visibility>(halo), Some(&Visibility::Inherited));
    assert_eq!(
        world.get::<Mesh3d>(halo).unwrap().0,
        palette.activity_rings[level]
    );
}

#[test]
fn an_activity_ring_thickens_inwards_and_never_leaves_the_file_circle() {
    for name in crate::theme::ThemeName::ALL {
        let theme = name.build();
        let reach = |mesh: &Mesh| {
            let points = mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap();
            let radii = points.as_float3().unwrap().iter().map(|&[x, y, _]| {
                if theme.round_rings() {
                    x.hypot(y)
                } else {
                    x.abs().max(y.abs())
                }
            });
            radii.fold((f32::MAX, 0.0_f32), |(low, high), r| {
                (low.min(r), high.max(r))
            })
        };
        let (_, circle) = reach(&styling::ring_mesh(&theme, theme.membership_radii));
        let rings: Vec<_> = styling::activity_rings(&theme).iter().map(reach).collect();
        assert!(rings.iter().all(|(_, outer)| (outer - circle).abs() < 1e-5));
        assert!(rings.is_sorted_by(|cooler, hotter| cooler.0 > hotter.0));
    }
    assert_eq!([0.03, 0.5, 1.0].map(styling::activity_level), [0, 15, 31]);
}

#[test]
fn unchanged_file_and_structure_transforms_do_not_change() {
    let (mut world, palette, mut pools, simulation) =
        fixture(vec![Event::at(0, vec![added("src/main.rs")])]);
    sync_names(&mut world, &mut pools, &simulation);
    sync_structure(&mut world, &palette, &mut pools, &simulation);
    let entities: Vec<_> = pools.files.values().chain(&pools.edges).copied().collect();
    world.clear_trackers();
    sync_names(&mut world, &mut pools, &simulation);
    sync_files(&mut world, &palette, &mut pools, &simulation);
    sync_structure(&mut world, &palette, &mut pools, &simulation);
    for entity in entities {
        assert!(
            !world
                .entity(entity)
                .get_ref::<Transform>()
                .unwrap()
                .is_changed(),
            "{entity}"
        );
    }
}

/// Two repositories that each gain a file on alternate days, so every day after the
/// first two reflows their tiles.
fn alternating_growth(days: i64) -> Simulation {
    let events = (0..days)
        .map(|day| {
            let mut row = [Event::at(day * 86_400, vec![added(&format!("{day}.rs"))])];
            crate::repositories::namespace(&mut row, usize::from(day % 2 == 1));
            let [event] = row;
            event
        })
        .collect();
    Simulation::with_repositories(
        events,
        &model::Options::default(),
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
        &["first".into(), "second".into()],
    )
}

/// Tile events read while syncing the scene to `frame`.
fn tile_events_read_by_sync(simulation: &mut Simulation, frame: u32) -> usize {
    simulation.advance_to(frame, 60);
    let mut world = World::new();
    world.init_resource::<Assets<Mesh>>();
    world.init_resource::<Assets<Image>>();
    world.init_resource::<Assets<StandardMaterial>>();
    let palette = Palette::new(&mut world, simulation.theme());
    let mut pools = Pools::default();
    let before = crate::tile_planner::events_visited();
    sync_frame(&mut world, &palette, &mut pools, simulation, true);
    crate::tile_planner::events_visited() - before
}

#[test]
fn scene_sync_reads_no_more_tile_events_for_a_longer_remaining_history() {
    let [mut short, mut long] = [6, 60].map(alternating_growth);
    assert!(long.tile_motions() >= 5 * short.tile_motions());
    let frame = 90;
    assert_eq!(
        tile_events_read_by_sync(&mut short, frame),
        tile_events_read_by_sync(&mut long, frame)
    );
}
