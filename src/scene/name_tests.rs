use super::*;
use proptest::strategy::Strategy as _;

#[test]
fn oblique_names_stay_tangent_to_the_projected_portrait() {
    let mut sim = Simulation::new(
        crate::timeline::synthetic(),
        &model::Options::default(),
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
    );
    sim.advance_to(60, 60);
    let avatar = sim.avatars().iter().find(|a| a.presence > 0.0).unwrap();
    let label = sim
        .labels()
        .into_iter()
        .find(|l| l.kind == model::LabelKind::Avatar)
        .unwrap();
    for offset in [Vec3::new(0.0, 20.0, 0.0), Vec3::new(4.0, 1.4, 7.5)] {
        let transform = GlobalTransform::from(
            Transform::from_translation(avatar.position + offset)
                .looking_at(avatar.position, Vec3::NEG_Z),
        );
        let camera = Camera {
            computed: bevy::camera::ComputedCameraValues {
                clip_from_view: bevy::math::proj::perspective_infinite_reverse(
                    model::framing::FOV,
                    1280.0 / 720.0,
                    0.1,
                ),
                target_info: Some(bevy::camera::RenderTargetInfo {
                    physical_size: UVec2::new(1280, 720),
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        };
        let point = project_avatar_name(
            &camera,
            &transform,
            &sim,
            avatar,
            avatar.position,
            &label,
        )
        .unwrap();
        let body = camera
            .world_to_viewport(&transform, avatar.position)
            .unwrap();
        let radius = sim.theme().avatar_radius
            * avatar.presence
            * sim.scale()
            * sim.avatar_disc_scale()
            * avatar.projection_scale
            * avatar.lifecycle_scale;
        let edge = camera
            .world_to_viewport(&transform, avatar.position + transform.right() * radius)
            .unwrap();
        let rect = model::label_rect(
            point,
            &label.text,
            label.scale,
            sim.theme().label_height,
        );
        let gap = body.distance(body.clamp(rect.min, rect.max)) - body.distance(edge);
        assert!((gap - 2.0).abs() < 0.001, "portrait gap={gap}");
    }
}

#[test]
fn bundled_plex_shapes_accents_and_cyrillic() {
    let (app, font) = font_app(Fonts::Bundled);
    assert_name_glyphs(
        app,
        &font,
        ["Fernando Pérez-García", "João Moreno", "Кириллица"],
    );
}

#[test]
fn system_font_fallback_shapes_installed_scripts() {
    let (mut app, font) = font_app(Fonts::System);
    if cfg!(target_os = "linux") {
        let mut cx = app.world_mut().resource_mut::<bevy::text::FontCx>();
        let noto = cx.collection.family_id("Noto Sans Devanagari").is_some()
            && cx.collection.family_id("Noto Sans CJK SC").is_some();
        if !noto {
            assert!(
                std::env::var_os("CODESTRAND_REQUIRE_SYSTEM_FONTS").is_none(),
                "install fonts-noto-core and fonts-noto-cjk"
            );
            eprintln!(
                "system-script shaping skipped: Noto Devanagari/CJK fonts absent"
            );
            return;
        }
    }
    assert_name_glyphs(
        app,
        &font,
        ["Ελληνικά", "ε\u{301}", "ῳ", "अभिजीत बोडस", "中文"],
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Fonts {
    Bundled,
    System,
}

fn font_app(environment: Fonts) -> (App, TextFont) {
    use bevy::text::{FontCx, TextPlugin};
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::asset::AssetPlugin::default(),
        TextPlugin,
    ));
    app.world_mut().resource_mut::<FontCx>().collection =
        fontique::Collection::new(fontique::CollectionOptions {
            system_fonts: environment == Fonts::System,
            ..Default::default()
        });
    let plex = app
        .world_mut()
        .resource_mut::<Assets<Font>>()
        .add(Font::from_bytes(
            include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf").to_vec(),
        ));
    app.update();
    let font = TextFont {
        font: styling::label_font(Handle::default(), plex),
        ..TextFont::from_font_size(14.0)
    };
    (app, font)
}

fn assert_name_glyphs(
    mut app: App,
    font: &TextFont,
    texts: impl IntoIterator<Item = &'static str>,
) {
    use bevy::text::*;
    let world = app.world_mut();
    let fonts = world.remove_resource::<Assets<Font>>().unwrap();
    let mut cx = world.remove_resource::<FontCx>().unwrap();
    for text in texts {
        let mut computed = ComputedTextBlock::default();
        TextPipeline::default()
            .update_buffer(
                &fonts,
                [(
                    Entity::PLACEHOLDER,
                    0,
                    TextElement::Text {
                        text,
                        font,
                        color: Color::WHITE,
                        line_height: LineHeight::default(),
                        letter_spacing: LetterSpacing::default(),
                    },
                )]
                .into_iter(),
                LineBreak::NoWrap,
                Justify::Left,
                TextBounds::UNBOUNDED,
                1.0,
                &mut computed,
                &mut cx,
                &mut LayoutCx::default(),
                Vec2::new(1280.0, 720.0),
                RemSize::default(),
            )
            .unwrap();
        let glyphs: Vec<_> = computed
            .buffer()
            .lines()
            .flat_map(|line| line.runs())
            .flat_map(|run| {
                run.clusters()
                    .flat_map(|cluster| cluster.glyphs())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_ne!(glyphs.len(), 0);
        assert!(
            glyphs.iter().all(|glyph| glyph.id != 0),
            "missing glyph in {text}"
        );
    }
}

#[test]
fn close_names_cannot_cover_the_caption_or_heading() {
    for (viewport, y) in [
        (Vec2::new(1280.0, 720.0), 0.0),
        (Vec2::new(1280.0, 720.0), 690.0),
        (Vec2::new(1280.0, 720.0), 700.0),
        (Vec2::new(1920.0, 1080.0), 700.0),
        (Vec2::new(960.0, 540.0), 24.0),
    ] {
        let chosen = place_labels(
            vec![(
                model::Label {
                    repository: None,
                    target: Some(model::Target::File(0)),
                    changed_by: None,
                    position: Vec3::ZERO,
                    text: "file-ignores.md".into(),
                    kind: model::LabelKind::Detail,
                    scale: 0.7,
                    opacity: 1.0,
                    priority: 0.0,
                },
                Vec2::new(200.0, y),
                1.0,
            )],
            &mut names::Places::default(),
            model::Time::ZERO,
            20.0,
            viewport,
        );
        assert!(
            chosen.is_empty(),
            "label at y={y} covers frame text in {viewport}"
        );
    }
}

fn fixture() -> Simulation {
    let mut events = crate::timeline::synthetic();
    events.truncate(1);
    let change = events[0].changes[0].clone();
    events[0].changes = (0..90)
        .map(|index| crate::timeline::FileChange {
            path: format!("tree/branch{index}/leaf{index}.rs"),
            kind: crate::timeline::Kind::Added,
            ..change.clone()
        })
        .collect();
    let mut sim = Simulation::new(
        events,
        &model::Options::default(),
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
    );
    sim.advance_to(3600, 60);
    sim
}

fn view(rotation: Quat) -> names::View {
    let camera =
        Transform::from_translation(rotation * Vec3::Z * 100.0).with_rotation(rotation);
    names::View {
        clip_from_world: bevy::math::proj::orthographic(
            -100.0, 100.0, -100.0, 100.0, 0.1, 1000.0,
        ) * camera.to_matrix().inverse(),
        viewport: Vec2::splat(1_000_000.0),
    }
}

fn collect(sim: &Simulation, view: &names::View) -> Vec<(model::Label, Vec2, f32)> {
    let mut names = names::Names::default();
    names.sample(sim, view);
    sim.labels_with_names(&names.targets, std::iter::empty())
        .into_iter()
        .chain(names.labels)
        .map(|label| {
            let ndc = view.clip_from_world.project_point3(label.position);
            let point = (ndc.truncate() * Vec2::new(1.0, -1.0) + Vec2::ONE)
                * view.viewport
                * 0.5;
            (label, point, 0.0)
        })
        .collect()
}

#[test]
fn close_names_survive_expired_activity_and_camera_rotation() {
    let sim = fixture();
    for rotation in [
        Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
        Quat::from_rotation_x(-1.0) * Quat::from_rotation_z(0.7),
    ] {
        let view = view(rotation);
        let labels = collect(&sim, &view);
        assert!(labels.iter().any(|(label, ..)| label.text == "leaf89.rs"));
        assert!(labels.iter().any(|(label, ..)| label.text == "branch89/"));
        assert_eq!(
            labels
                .iter()
                .filter(|(l, ..)| l.text == "leaf89.rs")
                .count(),
            1
        );
    }
}

#[test]
fn a_changed_file_can_keep_its_name_after_its_commit() {
    let sim = fixture();
    let (id, file) = sim.layout().files().next().unwrap();
    let names = |lingering: Option<model::Target>| {
        sim.labels_with_names(&BTreeSet::new(), lingering.into_iter())
            .iter()
            .filter(|label| label.text == file.name())
            .count()
    };
    assert_eq!(names(None), 0);
    assert_eq!(names(Some(model::Target::File(id))), 1);
}

#[test]
fn close_names_bypass_both_landmark_and_renderer_caps() {
    let sim = fixture();
    let view = view(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2));
    let labels = place_labels(
        collect(&sim, &view),
        &mut names::Places::default(),
        model::Time::ZERO,
        sim.theme().label_height,
        view.viewport,
    );
    let files = labels
        .iter()
        .filter(|(l, ..)| l.text.starts_with("leaf"))
        .count();
    let directories = labels
        .iter()
        .filter(|(l, ..)| l.text.starts_with("branch"))
        .count();
    assert_eq!(files, 90);
    assert_eq!(directories, 90);
}

fn close_view(center: Vec3, scale: f32) -> (names::View, Vec3) {
    let rotation = Quat::from_rotation_x(-26.0_f32.to_radians());
    let offset_scale = scale.max((crate::camera::EYE_FLOOR - center.y) / 1.25);
    let eye = center + Vec3::new(0.0, 1.25, 1.98) * offset_scale;
    let camera = Transform::from_translation(eye).with_rotation(rotation);
    let view = names::View {
        clip_from_world: bevy::math::proj::perspective_infinite_reverse(
            std::f32::consts::FRAC_PI_4,
            1280.0 / 720.0,
            0.1,
        ) * camera.to_matrix().inverse(),
        viewport: Vec2::new(1280.0, 720.0),
    };
    (view, eye)
}

#[test]
fn a_directory_has_no_name_until_its_first_file_lands() {
    let mut events = crate::timeline::synthetic();
    events.truncate(1);
    events[0].changes.truncate(1);
    events[0].changes[0].path = "src/nested/first.rs".into();
    events[0].changes[0].kind = crate::timeline::Kind::Added;
    let mut sim = Simulation::new(
        events,
        &model::Options::default(),
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
    );
    let mut checked = false;
    for frame in 0..600 {
        sim.advance_to(frame, 60);
        let Some((index, dir)) = sim.layout().dirs().find(|(_, d)| d.depth == 2) else {
            continue;
        };
        let (view, _) = close_view(ground(dir.position), dir.drawn_scale());
        let mut names = names::Names::default();
        names.sample(&sim, &view);
        let has_name = names.targets.contains(&model::Target::Dir(index));
        assert_eq!(has_name, dir.has_landed_file, "frame {frame}");
        checked |= !dir.has_landed_file;
        if has_name {
            assert!(
                checked,
                "the directory landed before it was observed in flight"
            );
            return;
        }
    }
    panic!("the directory was never named");
}

#[test]
fn an_emptied_directory_name_fades_with_its_edge() {
    use crate::timeline::{Event, FileChange, Kind};
    let change = |path: &str, kind| FileChange {
        path: path.into(),
        kind,
        insertions: 1,
        removals: 0,
        samples: Vec::new(),
    };
    let sources = |kind: Kind| {
        ["src/a", "src/b"]
            .map(|path| change(path, kind.clone()))
            .to_vec()
    };
    let mut first = sources(Kind::Added);
    first.push(change("root", Kind::Added));
    let mut sim = Simulation::new(
        vec![
            Event::at(0, first),
            Event::at(86_400, sources(Kind::Deleted)),
        ],
        &model::Options {
            seconds_per_day: 6.0,
            max_idle_seconds: 6.0,
            ..model::Options::default()
        },
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
    );
    let mut shown = Vec::new();
    for frame in 0..model::frames_for(sim.duration(), 60).unwrap() {
        sim.advance_to(frame, 60);
        let Some((index, dir)) = sim.layout().dirs().find(|(_, d)| d.name() == "src")
        else {
            continue;
        };
        let (view, _) = close_view(ground(dir.position), dir.drawn_scale());
        let mut names = names::Names::default();
        names.sample(&sim, &view);
        if !dir.has_landed_file {
            continue;
        }
        let presence = sim.layout().edge_presence()[index];
        for labels in [&names.labels, &sim.labels()] {
            let name = labels.iter().find(|label| label.text == "src/");
            let opacity = name.map_or(0.0, |label| label.opacity);
            assert!((opacity - presence).abs() < 0.002, "frame {frame}");
        }
        shown.push(presence);
    }
    assert!(shown.is_sorted_by(|a, b| a >= b && a - b < 0.05));
    assert!(shown[0] > 0.99 && shown[shown.len() - 1] < 0.02);
}

#[test]
fn review_directory_bounds_include_visible_sides() {
    let sim = fixture();
    let (index, dir) = sim.layout().dirs().find(|(_, d)| d.depth > 0).unwrap();
    let center = ground(dir.position) - Vec3::Y * 0.05;
    let (view, eye) = close_view(center, dir.drawn_scale());
    let half = sim.theme().directory_label_box * dir.drawn_scale() * 0.5;
    let mut low = Vec2::splat(f32::INFINITY);
    let mut high = Vec2::splat(f32::NEG_INFINITY);
    for x in [-half.x, half.x] {
        for y in [-half.y, half.y] {
            for z in [-half.z, half.z] {
                let ndc = view
                    .clip_from_world
                    .project_point3(center + Vec3::new(x, y, z));
                assert!(
                    ndc.x.abs() < 1.0
                        && ndc.y.abs() < 1.0
                        && ndc.z > 0.0
                        && ndc.z < 1.0
                );
                let p = ndc.truncate() * view.viewport * 0.5;
                low = low.min(p);
                high = high.max(p);
            }
        }
    }
    let pixels = (high - low).min_element();
    let mut names = names::Names::default();
    names.sample(&sim, &view);
    println!(
        "directory={} scale={} eye={eye:?} cube_footprint={pixels}px permanent={}",
        dir.name(),
        dir.drawn_scale(),
        names.targets.contains(&model::Target::Dir(index))
    );
    assert!(pixels > 48.0);
    assert!(
        names.targets.contains(&model::Target::Dir(index)),
        "visible directory above threshold has no permanent name"
    );
}

#[test]
fn tilted_camera_measures_the_flat_file_footprint() {
    let sim = fixture();
    let (id, file) = sim.layout().files().next().unwrap();
    let scale = file.draw_scale(sim.layout());
    let glyph = sim.theme().glyph_transform();
    let (point, _, _) = sim.file_effect(id, file);
    let center = point + glyph.translation * scale;
    let rotation = Quat::from_rotation_x(-15.0_f32.to_radians());
    let camera = Transform::from_translation(center + rotation * Vec3::Z * 10.0)
        .with_rotation(rotation);
    let view = names::View {
        clip_from_world: bevy::math::proj::orthographic(
            -2.0 * scale,
            2.0 * scale,
            -2.0 * scale,
            2.0 * scale,
            0.1,
            1000.0,
        ) * camera.to_matrix().inverse(),
        viewport: Vec2::splat(720.0),
    };
    let mut names = names::Names::default();
    names.sample(&sim, &view);
    assert!(
        !names.targets.contains(&model::Target::File(id)),
        "foreshortened flat glyph should be below the 48px name threshold"
    );
}

const NAME_PIECES: &[&str] = &[
    "a",
    "Z",
    "W",
    "m",
    "7",
    " ",
    ".",
    "-",
    "_",
    "é",
    "ß",
    "ñ",
    "e\u{301}",
    "漢",
    "字",
    "🚀",
    "👩\u{200d}💻",
    "🇦🇺",
    "👍🏽",
    "ש",
    "ל",
    "م",
    "Ω",
    "WWWW",
];

/// Drawn width of a label's box at scale 1 with `font`: its laid-out text, 3 px of
/// padding a side and `border` px of border a side.
fn drawn_label_width(
    (fonts, cx): (&Assets<Font>, &mut bevy::text::FontCx),
    font: &TextFont,
    text: &str,
    border: f32,
) -> f32 {
    use bevy::text::*;
    let mut computed = ComputedTextBlock::default();
    TextPipeline::default()
        .update_buffer(
            fonts,
            [(
                Entity::PLACEHOLDER,
                0,
                TextElement::Text {
                    text,
                    font,
                    color: Color::WHITE,
                    line_height: LineHeight::default(),
                    letter_spacing: LetterSpacing::default(),
                },
            )]
            .into_iter(),
            LineBreak::NoWrap,
            Justify::Left,
            TextBounds::UNBOUNDED,
            1.0,
            &mut computed,
            cx,
            &mut LayoutCx::default(),
            Vec2::new(1280.0, 720.0),
            RemSize::default(),
        )
        .unwrap();
    computed.buffer().full_width().ceil() + 2.0 * (3.0 + border)
}

fn assert_bundled_label_widths(
    shown: &str,
    scales: &[f32],
) -> Result<(), proptest::test_runner::TestCaseError> {
    let (mut app, _) = font_app(Fonts::Bundled);
    let world = app.world_mut();
    let mut fonts = world.remove_resource::<Assets<Font>>().unwrap();
    let mut cx = world.remove_resource::<bevy::text::FontCx>().unwrap();
    let plex = fonts.add(Font::from_bytes(
        include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf").to_vec(),
    ));
    let primaries = [
        ("Fira Mono", Handle::default()),
        ("IBM Plex Mono", plex.clone()),
        (
            "Share Tech Mono",
            fonts.add(Font::from_bytes(
                include_bytes!("../../assets/fonts/ShareTechMono-Regular.ttf").to_vec(),
            )),
        ),
        (
            "Fraunces",
            fonts.add(Font::from_bytes(
                include_bytes!("../../assets/fonts/Fraunces[SOFT,WONK,opsz,wght].ttf")
                    .to_vec(),
            )),
        ),
    ];
    let upper = shown.to_uppercase();
    for (family, primary) in primaries {
        let font = TextFont {
            font: styling::label_font(primary, plex.clone()),
            ..TextFont::from_font_size(14.0)
        };
        for text in [shown, &upper] {
            let base = drawn_label_width((&fonts, &mut cx), &font, text, 2.0);
            for &scale in scales {
                let estimate =
                    model::label_rect(Vec2::ZERO, shown, scale, 20.0).width();
                let drawn = base * scale;
                proptest::prop_assert!(
                    estimate >= drawn,
                    "{family} {text:?} at {scale}: estimate {estimate} < drawn {drawn}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn atlas_wide_contributor_letters_fit_the_estimated_label() {
    assert_bundled_label_widths("WWWWWWWWWWWWWWWW", &[0.5, 12.0 / 14.0, 1.0, 2.0])
        .unwrap();
}

#[test]
fn shaped_contributor_label_wider_than_its_estimate_fits_the_planned_box() {
    use bevy::{
        picking::{InteractionPlugin, PickingPlugin},
        text::TextLayoutInfo,
        ui::UiPlugin,
    };

    let (mut app, mut font) = font_app(Fonts::Bundled);
    app.add_plugins((
        bevy::input::InputPlugin,
        UiPlugin,
        PickingPlugin,
        InteractionPlugin,
    ))
    .init_asset::<Image>()
    .init_asset::<TextureAtlasLayout>();
    add_scene_systems(&mut app);
    let theme = Theme::neon();
    let point = Vec2::new(100.75, 200.25);
    let scale = 0.75;
    let text = "WWWWWWWWWWWWWWWW";
    let planned = model::label_rect(point, text, scale, theme.label_height);
    let world = app.world_mut();
    let camera = world
        .spawn(Camera {
            computed: bevy::camera::ComputedCameraValues {
                target_info: Some(bevy::camera::RenderTargetInfo {
                    physical_size: UVec2::new(1280, 720),
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        })
        .id();
    grow_labels(world, 1, &theme, camera);
    let chosen = model::Label {
        repository: None,
        target: None,
        changed_by: None,
        position: Vec3::ZERO,
        text: text.to_owned(),
        kind: model::LabelKind::Avatar,
        scale,
        opacity: 1.0,
        priority: 1.0,
    };
    sync_labels(world, vec![(chosen, point, 1.0)], &theme);
    let label = world
        .query_filtered::<Entity, With<Label>>()
        .single(world)
        .unwrap();
    // A larger bundled font gives reproducible oversized glyphs on every host.
    font.font_size = bevy::text::FontSize::Px(42.0);
    world.entity_mut(label).insert(font);

    for _ in 0..2 {
        app.update();
        let world = app.world();
        let layout = world.get::<TextLayoutInfo>(label).unwrap();
        let node = world.get::<ComputedNode>(label).unwrap();
        let transform = *world.get::<UiGlobalTransform>(label).unwrap();
        assert_eq!(layout.glyphs.len(), 16);
        assert!(layout.size.x * scale > planned.width());
        assert!(transform.transform_vector2(Vec2::X).length() > 0.0);
        assert!(transform.transform_vector2(Vec2::X).length() < scale);
        assert_eq!(
            transform.transform_vector2(Vec2::X).length(),
            transform.transform_vector2(Vec2::Y).length(),
        );
        let planned = planned.inflate(0.001);
        let origin = node.content_box().min;
        for glyph in &layout.glyphs {
            let ink = Rect::from_center_size(
                origin + glyph.position,
                glyph.atlas_info.rect.size(),
            );
            assert!(planned.contains(transform * ink.min));
            assert!(planned.contains(transform * ink.max));
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config {
        failure_persistence: None,
        ..crate::tile_planner::property_config(16)
    })]

    /// The label width placement estimates covers the box the text pipeline lays out
    /// with every bundled font, bevelled border and small capitals, for shown names.
    #[test]
    fn estimated_label_width_covers_the_laid_out_label(
        pieces in proptest::collection::vec(
            proptest::prop_oneof![
                15 => proptest::sample::select(NAME_PIECES).prop_map(str::to_owned),
                1 => (255_usize..=512).prop_map(|marks| format!("a{}", "\u{301}".repeat(marks))),
            ],
            1..=crate::tile_planner::property_size(16, 12, 48),
        ),
        scale in 0.5_f32..=2.0,
    ) {
        let name = pieces.concat();
        let shown = crate::display_name::contributor(&name);
        assert_bundled_label_widths(&shown, &[0.5, scale, 2.0])?;
    }
}

/// One large directory whose tree is redrawn smaller as 26 more join it, then changes.
fn growing_tree() -> Simulation {
    use crate::timeline::{Event, FileChange, Kind};
    let commit = |day: i64, directories: std::ops::Range<usize>, kind: Kind| {
        let files = directories.flat_map(|directory| {
            let kind = kind.clone();
            (0..4).map(move |file| FileChange {
                path: format!("dir{directory}/{directory}-{file}.rs"),
                kind: kind.clone(),
                insertions: 1,
                removals: 0,
                samples: Vec::new(),
            })
        });
        Event::at(day * 86_400, files.collect())
    };
    Simulation::new(
        vec![
            commit(0, 0..1, Kind::Added),
            commit(1, 1..3, Kind::Added),
            commit(2, 3..27, Kind::Added),
            commit(3, 0..1, Kind::Modified),
        ],
        &model::Options {
            seconds_per_day: 6.0,
            max_idle_seconds: 6.0,
            ..model::Options::default()
        },
        &Theme::neon(),
        &crate::contributors::Mappings::default(),
    )
}

#[test]
fn overview_names_follow_drawn_directory_size_through_every_redraw() {
    let mut sim = growing_tree();
    let mut names = names::Names::default();
    let mut shown = std::collections::BTreeSet::new();
    let mut switches = std::collections::BTreeMap::<_, Vec<u32>>::new();
    for frame in 0..=model::frames_for(sim.duration(), 60).unwrap() {
        sim.advance_to(frame, 60);
        let (focus, distance) = sim.planner_view();
        let camera =
            Transform::from_translation(focus + model::view_direction() * distance)
                .looking_at(focus, Vec3::NEG_Z);
        let view = names::View {
            clip_from_world: bevy::math::proj::perspective_infinite_reverse(
                model::framing::FOV,
                1280.0 / 720.0,
                0.1,
            ) * camera.to_matrix().inverse(),
            viewport: Vec2::new(1280.0, 720.0),
        };
        names.sample(&sim, &view);
        let pixels = 360.0 / ((model::framing::FOV * 0.5).tan() * distance);
        for (index, dir) in sim.layout().dirs().filter(|(_, dir)| dir.depth > 0) {
            let target = model::Target::Dir(index);
            let labelled = names.targets.contains(&target);
            let width = 2.0 * dir.radius() * pixels;
            assert!(
                !labelled || width > 44.0,
                "frame {frame}: {} is named on a {width} px node",
                dir.path
            );
            if labelled != shown.contains(&target) {
                switches.entry(target).or_default().push(frame);
            }
        }
        shown.clone_from(&names.targets);
    }
    let switches: Vec<_> = switches.into_values().collect();
    assert!(
        !switches.is_empty(),
        "no directory was large enough to name"
    );
    assert!(
        switches.iter().all(|frames| frames.len() == 2),
        "each name appears once and leaves once: {switches:?}"
    );
}

#[test]
fn close_file_names_sit_just_below_their_icons_after_a_redraw() {
    let mut sim = growing_tree();
    sim.advance_to(model::frames_for(sim.duration(), 60).unwrap(), 60);
    let view = view(Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2));
    let mut names = names::Names::default();
    names.sample(&sim, &view);
    for (id, file) in sim.layout().files() {
        let label = names.labels.iter().find(|label| label.text == file.name());
        let offset = label.unwrap().position - sim.file_effect(id, file).0;
        let icon = file.draw_scale(sim.layout());
        assert!(offset.z > 0.0 && offset.length() < 0.5 * icon);
    }
}

#[test]
fn changed_file_names_sit_just_below_their_icons_after_a_redraw() {
    let mut sim = growing_tree();
    let mut checked = 0;
    for frame in 0..=model::frames_for(sim.duration(), 60).unwrap() {
        sim.advance_to(frame, 60);
        if sim.commit() < 4 {
            continue;
        }
        for label in sim.labels() {
            let mut files = sim.layout().files();
            let Some((id, file)) = files.find(|(_, file)| file.name() == label.text)
            else {
                continue;
            };
            let offset = label.position - sim.file_effect(id, file).0;
            let icon = file.draw_scale(sim.layout());
            assert!(offset.z > 0.0 && offset.length() < 0.5 * icon);
            checked += 1;
        }
    }
    assert!(checked > 0, "no changed file was named");
}
