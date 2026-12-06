use bevy::math::Vec2;
use proptest::prelude::{Just, Strategy};

use super::{Beam, BotTravel, Mappings, Options, Simulation, Target, Theme, TravelCap};
use crate::timeline::{FileChange, Identity, synthetic};

fn rapid_repositories(count: usize) -> Simulation {
    let rapid = (0..count).step_by(2).chain((0..count).rev().step_by(2));
    rapid_writes(count, rapid.collect())
}

/// One seed commit per repository, then one shared author writes to `rapid` in order.
fn rapid_writes(count: usize, rapid: Vec<usize>) -> Simulation {
    let seed = 0..count;
    let event = synthetic().remove(0);
    let events = seed
        .map(|repo| (repo, true))
        .chain(rapid.into_iter().map(|repo| (repo, false)))
        .enumerate()
        .map(|(index, (repo, seed))| {
            let mut event = event.clone();
            event.commit = format!("commit-{index}");
            event.seconds = i64::try_from(index).unwrap() * 86_400;
            event.author = if seed {
                Identity::new(
                    &format!("Seed {repo}"),
                    &format!("seed{repo}@test.invalid"),
                )
            } else {
                Identity::new("Rapid", "rapid@test.invalid")
            };
            let bot = Identity::new("GitHub Actions[bot]", "actions[bot]@test.invalid");
            if !seed && repo % 3 == 0 {
                event.co_authors = vec![event.author];
                event.author = bot;
            } else if !seed && repo % 3 == 1 {
                event.co_authors = vec![bot];
            }
            let phase = if seed { "seed" } else { "rapid" };
            event.changes = vec![FileChange {
                path: format!("{phase}/file.rs"),
                ..FileChange::default()
            }];
            let mut row = [event];
            crate::repositories::namespace(&mut row, repo);
            let [event] = row;
            event
        })
        .collect();
    let labels: Vec<_> = (0..count).map(|repo| format!("repo-{repo}")).collect();
    let options = Options {
        seconds_per_day: 0.02,
        max_idle_seconds: 0.05,
        travel_cap: TravelCap::Seconds(0.12),
        bot_travel: BotTravel::Fade,
        fragment_speed: 0.25,
        ..Options::default()
    };
    Simulation::with_repositories(
        events,
        &options,
        &Theme::neon(),
        &Mappings::default(),
        &labels,
    )
}

fn target_repository(simulation: &Simulation, beam: Beam) -> usize {
    let layout = simulation.layout();
    let dir = match beam.target {
        Target::File(id) => layout.file(id).unwrap().dir,
        Target::Dir(dir) => dir,
    };
    layout.dir(dir).repository
}

fn capped_motion_history(rows: &[(usize, &str, Option<&str>)]) -> Simulation {
    let template = synthetic().remove(0);
    let identity = |name: &str| {
        Identity::new(name, &format!("{}@test.invalid", name.to_ascii_lowercase()))
    };
    let events = rows
        .iter()
        .enumerate()
        .flat_map(|(index, &(repository, author, co_author))| {
            let mut event = template.clone();
            event.repository = repository;
            event.commit = format!("event-{index}");
            event.seconds = i64::try_from(index).unwrap() * 86_400;
            event.author = identity(author);
            if let Some(co_author) = co_author {
                event.co_authors.push(identity(co_author));
            }
            event.changes = vec![FileChange {
                path: format!("content/f{index}.rs"),
                ..FileChange::default()
            }];
            let mut row = [event];
            crate::repositories::namespace(&mut row, repository);
            row
        })
        .collect();
    let options = Options {
        seconds_per_day: 0.35,
        max_idle_seconds: 0.35,
        travel_cap: TravelCap::Seconds(0.45),
        fragment_speed: 0.35,
        ..Options::default()
    };
    Simulation::with_repositories(
        events,
        &options,
        &Theme::neon(),
        &Mappings::default(),
        &["one".to_owned(), "two".to_owned(), "three".to_owned()],
    )
}

#[test]
fn a_visible_contributor_never_steps_above_travel_speed() {
    struct Sample {
        position: super::Vec3,
        presence: f32,
        repository: usize,
        anchor: Option<(super::slots::Dock, super::Vec3)>,
    }
    let mut simulation = capped_motion_history(&[
        (0, "Ada", Some("Choi")),
        (1, "Ben", Some("Dara")),
        (2, "Choi", Some("Ada")),
        (0, "Ada", None),
        (2, "Choi", Some("Dara")),
        (0, "Ben", None),
        (1, "Ben", None),
        (1, "Ben", None),
        (2, "Dara", Some("Ada")),
    ]);
    let maximum = simulation.state.avatar_max_speed
        * super::framing::WORLD_UNITS_PER_REFERENCE_PIXEL
        / 60.0;
    let mut previous = Vec::<Sample>::new();
    for frame in 0..=simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        let mut next = Vec::new();
        for (author, avatar) in simulation.avatars().iter().enumerate() {
            let gutter = simulation.layout().repositories[avatar.repository].gutter;
            let dock = avatar.slot.as_ref().map(|slot| slot.dock);
            if let Some(before) = previous.get(author)
                && before.presence > 0.001
                && avatar.presence > 0.001
                && avatar.position.distance(before.position) > maximum + 0.0005
            {
                let step = avatar.position - before.position;
                let carried = before
                    .anchor
                    .zip(gutter)
                    .filter(|_| before.repository == avatar.repository)
                    .map(|((old, anchor), tile)| {
                        super::slots::world(old.on_network(tile)) - anchor
                    });
                assert!(
                    carried
                        .is_some_and(|delta| step.distance(delta) <= maximum + 0.0005),
                    "{} exceeded travel speed at {frame}: {step:?}, carried {carried:?}",
                    avatar.name
                );
            }
            let casting_dock = simulation
                .state
                .casting_ring_seat(author)
                .map(|(ring, _)| ring.dock)
                .or_else(|| avatar.transmitting.then_some(dock).flatten());
            let anchor = casting_dock
                .zip(gutter)
                .map(|(dock, tile)| (dock, super::slots::world(dock.on_network(tile))));
            next.push(Sample {
                position: avatar.position,
                presence: avatar.presence,
                repository: avatar.repository,
                anchor,
            });
        }
        previous = next;
    }
}

#[test]
fn a_capped_walk_avoids_a_parked_contributor() {
    let mut simulation = capped_motion_history(&[
        (0, "Ada", None),
        (1, "Ben", None),
        (2, "Choi", None),
        (0, "Ben", None),
        (2, "Dara", Some("Choi")),
        (2, "Choi", None),
        (1, "Ada", Some("Dara")),
        (2, "Dara", None),
        (0, "Ada", None),
    ]);
    let mut audit = super::occlusion::Audit::default();
    for frame in 0..=simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        audit.observe(&simulation);
        assert_eq!(audit.parked_avatar_observations, 0, "frame {frame}");
    }
}

#[test]
fn arrival_rays_end_when_a_contributor_transfers() {
    let mut simulation = rapid_repositories(4);
    let mut arrivals = 0;
    for frame in 0..=simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        let files = simulation.file_arrival_beams();
        let directories = crate::scene::directory_rays_for_test(&simulation);
        for beam in files.chain(directories) {
            arrivals += 1;
            let avatar = &simulation.avatars()[beam.author];
            assert_eq!(
                avatar.repository,
                target_repository(&simulation, beam),
                "frame {frame}, {} still emits an arrival ray to the previous repository",
                avatar.name,
            );
        }
    }
    assert!(arrivals > 0);
}

#[test]
fn arrivals_keep_their_ray_during_contributor_transfers() {
    let mut simulation = rapid_repositories(4);
    let mut file_flights = 0;
    let mut directory_flights = 0;
    for frame in 0..=simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        for (id, file) in simulation.layout().arriving_files() {
            let dir = simulation.layout().dir(file.dir);
            let to = super::ground(file.position)
                + super::Vec3::Y * simulation.repository_effect(dir.repository).2;
            let (beam, progress) = simulation.arrival_beam(
                Target::File(id),
                file.arrival_author,
                to,
                file.presence,
                file.flight,
                file.arrival_revision,
            );
            let flight_end = file.flight.map_or(1.0, |_| super::ARRIVAL_FLIGHT);
            if progress > 0.0 && progress < flight_end {
                file_flights += 1;
                assert!(beam.is_some(), "file {id} has no ray at frame {frame}");
            }
        }
        for (index, dir) in simulation.layout().dirs() {
            let to = super::ground(dir.position)
                + super::Vec3::Y * simulation.repository_effect(dir.repository).2;
            let flight_end = dir
                .arrival
                .and_then(|arrival| arrival.flight)
                .map_or(1.0, |_| super::ARRIVAL_FLIGHT);
            if let Some((beam, progress)) = simulation.directory_arrival(index, to)
                && progress > 0.0
                && progress < flight_end
            {
                directory_flights += 1;
                assert!(
                    beam.is_some(),
                    "directory {index} has no ray at frame {frame}"
                );
            }
        }
    }
    assert!(file_flights > 0);
    assert!(directory_flights > 0);
}

#[test]
fn a_new_directory_waits_for_a_contributor_fading_in() {
    let template = synthetic().remove(0);
    let mover = Identity::new("Relay[bot]", "relay@test.invalid");
    let seed = Identity::new("Seed", "seed@test.invalid");
    let mut events = Vec::new();
    for (index, (repository, author, path, kind)) in [
        (0, mover.clone(), "source.rs", crate::timeline::Kind::Added),
        (1, seed, "original.rs", crate::timeline::Kind::Added),
        (
            1,
            mover,
            "new/renamed.rs",
            crate::timeline::Kind::Moved {
                from: "original.rs".to_owned(),
            },
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut event = template.clone();
        event.commit = format!("commit-{index}");
        event.seconds = i64::try_from(index).unwrap() * 86_400;
        event.author = author;
        event.changes = vec![FileChange {
            path: path.to_owned(),
            kind,
            ..FileChange::default()
        }];
        let mut row = [event];
        crate::repositories::namespace(&mut row, repository);
        events.extend(row);
    }
    let options = Options {
        seconds_per_day: 0.3,
        max_idle_seconds: 0.3,
        travel_cap: TravelCap::Seconds(0.12),
        bot_travel: BotTravel::Fade,
        ..Options::default()
    };
    let mut simulation = Simulation::with_repositories(
        events,
        &options,
        &Theme::neon(),
        &Mappings::default(),
        &["origin".to_owned(), "destination".to_owned()],
    );

    let mut observed_flight = false;
    for frame in 0..=simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        for (index, directory) in simulation.layout().dirs() {
            if !directory.path.ends_with("/new") {
                continue;
            }
            if let Some((beam, progress)) =
                simulation.directory_arrival(index, super::ground(directory.position))
                && progress > 0.0
                && progress < 1.0
            {
                observed_flight = true;
                assert!(beam.is_some(), "directory has no ray at frame {frame}");
            }
        }
    }
    assert!(observed_flight);
}

#[test]
fn commit_pulse_waits_for_the_displayed_contributor_to_reach_the_gutter() {
    let mut simulation = Simulation::new(
        vec![synthetic().remove(0)],
        &Options::default(),
        &Theme::neon(),
        &Mappings::default(),
    );
    simulation.advance_to(60, 60);
    assert!(!simulation.beams().is_empty());
    let gutter = simulation.layout().repositories[0].gutter.unwrap();
    let rect = super::travel::field_rect(gutter);
    simulation.state.avatars[0].position =
        super::slots::world(rect.max + Vec2::splat(50.0));
    assert!(simulation.beams().is_empty());
}

proptest::proptest! {
    #![proptest_config(crate::tile_planner::property_config(4))]

    #[test]
    fn visible_rays_stay_local_over_whole_playback(
        (count, rapid) in (2..=crate::tile_planner::property_size(4, 8, 48)).prop_flat_map(|count| {
            (Just(count), proptest::collection::vec(0..count, count..=2 * count))
        }),
    ) {
        let mut simulation = rapid_writes(count, rapid);
        let last_frame = simulation.frames(60).unwrap();
        simulation.audit_visible_rays(last_frame).unwrap();
    }
}

impl Simulation {
    pub(crate) fn audit_visible_rays(
        &mut self,
        last_frame: u32,
    ) -> anyhow::Result<usize> {
        let simulation = self;
        let mut observed = 0;
        let mut crossing = None;
        let mut detached = None;
        for frame in 0..=last_frame {
            simulation.prepare_frame(frame, 60, true)?;
            simulation.advance_to(frame, 60);
            let arrivals = simulation.file_arrival_beams();
            let directories = crate::scene::directory_rays_for_test(simulation);
            for beam in simulation
                .beams()
                .into_iter()
                .chain(arrivals)
                .chain(directories)
            {
                observed += 1;
                let repository = target_repository(simulation, beam);
                let avatar = &simulation.avatars()[beam.author];
                let from = super::slots::field_point(beam.from);
                let to = super::slots::field_point(beam.to);
                let crossed = simulation
                    .layout()
                    .repositories
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != repository)
                    .find_map(|(other, region)| {
                        let interior =
                            super::travel::field_rect(region.tile?).inflate(-0.01);
                        (interior.size().cmpgt(Vec2::ZERO).all()
                            && super::slots::segment(from, to, interior))
                        .then_some(other)
                    });
                if let Some(other) = crossed {
                    crossing.get_or_insert((frame, beam.author, repository, other));
                }
                let gutter =
                    simulation.layout().repositories[repository].gutter.unwrap();
                if avatar.repository != repository
                    || avatar.presence <= 0.0
                    || !super::travel::field_rect(gutter)
                        .inflate(simulation.state.avatar_radius())
                        .contains(super::slots::field_point(avatar.position))
                {
                    detached.get_or_insert((frame, beam.author, repository));
                }
                let radius = simulation.state.geometry.avatar_radius
                    * simulation.scale()
                    * simulation.avatar_disc_scale()
                    * avatar.projection_scale
                    * avatar.lifecycle_scale
                    * avatar.presence;
                let sources = simulation
                    .state
                    .pulses
                    .iter()
                    .filter(|pulse| pulse.author == beam.author)
                    .filter_map(|pulse| pulse.source)
                    .chain(
                        avatar
                            .ring_arrivals
                            .iter()
                            .map(|flight| super::RaySource::Ring(flight.lead)),
                    );
                assert!(
                    beam.from == avatar.position
                        || (beam.from.distance(avatar.position) - radius).abs() < 0.001
                        || sources
                            .filter_map(|source| simulation
                                .state
                                .ray_source_ring(source))
                            .any(|(centre, rim)| (beam.from.distance(centre) - rim)
                                .abs()
                                < 0.001)
                );
            }
        }
        assert!(observed > 0);
        assert_eq!(
            crossing, None,
            "(frame, author, target repository, crossed tile)"
        );
        assert_eq!(detached, None, "(frame, author, target repository)");
        Ok(observed)
    }
}

#[test]
fn transmitting_tiles_wait_for_their_last_arrival() {
    type Berth = (super::Vec3, super::slots::Dock);
    let mut simulation = rapid_repositories(4);
    let mut previous: Vec<(super::Vec3, f32, usize, Option<Berth>)> = Vec::new();
    let mut observed = 0;
    let mut carried = 0;
    let mut previous_tiles = Vec::new();
    let mut rejected_early_motion = 0;
    let mut previous_flights = std::collections::BTreeSet::new();
    for frame in 0..=simulation.frames(60).unwrap() {
        simulation.advance_to(frame, 60);
        let files = simulation.file_arrival_beams();
        let directories = crate::scene::directory_rays_for_test(&simulation);
        let flights: Vec<_> = files.chain(directories).collect();
        for beam in &flights {
            if !previous_flights.contains(&(beam.author, beam.target)) {
                continue;
            }
            let avatar = &simulation.avatars()[beam.author];
            let tile = simulation.layout().repositories[avatar.repository].tile;
            if let Some(&before) = previous_tiles.get(avatar.repository) {
                assert_eq!(before, tile, "transmitting tile moved at frame {frame}");
                if let Some(mut moved) = tile {
                    moved.low.x += 1.0 / 640.0;
                    assert_ne!(before, Some(moved), "early-motion negative control");
                    rejected_early_motion += 1;
                }
            }
            let Some(&(position, presence, repository, anchor)) =
                previous.get(beam.author)
            else {
                continue;
            };
            let movement = avatar.position - position;
            if movement.length_squared() > 1e-8 {
                let (point, dock) = anchor.expect("a moving transmitter has a berth");
                let gutter =
                    simulation.layout().repositories[repository].gutter.unwrap();
                let expected = super::slots::world(dock.on_network(gutter)) - point;
                assert_eq!(avatar.repository, repository);
                assert_eq!(avatar.slot.as_ref().unwrap().dock, dock);
                assert!(
                    movement.distance(expected) < 1e-4,
                    "frame {frame}: {} moved relative to their berth",
                    avatar.name
                );
                carried += 1;
            }
            assert!(
                avatar.presence >= presence,
                "frame {frame}: {} faded",
                avatar.name
            );
            observed += 1;
        }
        previous_flights = flights
            .iter()
            .map(|beam| (beam.author, beam.target))
            .collect();
        previous.clear();
        previous_tiles = simulation
            .layout()
            .repositories
            .iter()
            .map(|region| region.tile)
            .collect();
        previous.extend(simulation.avatars().iter().map(|avatar| {
            let region = &simulation.layout().repositories[avatar.repository];
            let anchor =
                avatar
                    .slot
                    .as_ref()
                    .zip(region.gutter)
                    .map(|(slot, gutter)| {
                        (super::slots::world(slot.dock.on_network(gutter)), slot.dock)
                    });
            (avatar.position, avatar.presence, avatar.repository, anchor)
        }));
    }
    assert!(observed > 0);
    assert_eq!(carried, 0);
    assert!(rejected_early_motion > 0);
}

fn isolated_swap_history() -> Simulation {
    use crate::timeline::Kind;
    let event = |repository, day: i64, changes| {
        let mut event = synthetic().remove(0);
        event.seconds = day * 86_400;
        event.author = Identity::new(
            &format!("Author {repository}"),
            &format!("a{repository}@test.invalid"),
        );
        event.changes = changes;
        crate::repositories::namespace(std::slice::from_mut(&mut event), repository);
        event
    };
    let seed = |count| {
        (0..count)
            .map(|id| FileChange {
                path: format!("old/{id}.rs"),
                ..FileChange::default()
            })
            .collect()
    };
    let mut events = vec![
        event(0, 0, seed(50)),
        event(1, 0, seed(30)),
        event(2, 0, seed(20)),
        event(
            0,
            20,
            (0..50)
                .flat_map(|id| {
                    [
                        FileChange {
                            path: format!("old/{id}.rs"),
                            kind: Kind::Deleted,
                            ..FileChange::default()
                        },
                        FileChange {
                            path: format!("new/{id}.rs"),
                            ..FileChange::default()
                        },
                    ]
                })
                .collect(),
        ),
        event(
            2,
            20,
            (20..40)
                .map(|id| FileChange {
                    path: format!("old/{id}.rs"),
                    ..FileChange::default()
                })
                .collect(),
        ),
    ];
    let build = |events| {
        Simulation::with_repositories(
            events,
            &Options {
                seconds_per_day: 1.0,
                max_idle_seconds: 30.0,
                ..Options::default()
            },
            &Theme::neon(),
            &Mappings::default(),
            &["A".into(), "B".into(), "C".into()],
        )
    };
    let mut arrival = events.remove(3);
    events.push(event(
        1,
        20,
        (10..30)
            .map(|id| FileChange {
                path: format!("old/{id}.rs"),
                kind: Kind::Deleted,
                ..FileChange::default()
            })
            .collect(),
    ));
    let baseline = build(events.clone());
    let swap = (0..baseline.end_tick())
        .find(|&tick| baseline.packing.exchanging(baseline.clock.rows(tick).0, 1))
        .expect("B and C swap in their column");
    let growth = baseline.schedule.commit_ticks().last().unwrap();
    let source_delay = baseline.clock.rows(swap).1 - baseline.clock.rows(growth).1;
    assert_eq!(
        baseline.packing_sample(swap, None).unwrap().0[0].tile,
        baseline
            .packing_sample(baseline.end_tick(), None)
            .unwrap()
            .0[0]
            .tile,
        "A's column must stay fixed through B/C's swap"
    );
    arrival.seconds = events.last().unwrap().seconds
        + i64::try_from(source_delay).unwrap() * (86_400 / 60);
    events.push(arrival);
    build(events)
}

#[test]
fn arrivals_land_while_another_repository_moves() {
    let mut simulation = isolated_swap_history();
    let mut previous_tiles = Vec::new();
    let mut previous_flights = std::collections::BTreeSet::new();
    let mut landings = 0;
    let mut landing_ticks = std::collections::BTreeSet::new();
    let mut swap_ticks = std::collections::BTreeSet::new();
    let end = simulation.frames(60).unwrap();
    for frame in 0..=end {
        simulation.advance_to(frame, 60);
        let layout = simulation.layout();
        let swapping = simulation
            .packing
            .exchanging(simulation.clock.rows(u64::from(frame)).0, 1);
        if swapping {
            swap_ticks.insert(frame);
        }
        let mut flights = std::collections::BTreeSet::new();
        for (id, file) in layout.files() {
            let repository = layout.dir(file.dir).repository;
            if repository != 0 {
                continue;
            }
            let (_, progress) = simulation.arrival_beam(
                Target::File(id),
                file.arrival_author,
                super::ground(file.position),
                file.presence,
                file.flight,
                file.arrival_revision,
            );
            let finish = if file.flight.is_some() {
                super::ARRIVAL_FLIGHT
            } else {
                1.0
            };
            let key = (id, file.arrival_revision);
            if progress > 0.0 && progress < finish {
                flights.insert(key);
            } else if progress >= finish && previous_flights.contains(&key) {
                landing_ticks.insert(frame);
                let other_moves = layout
                    .repositories
                    .iter()
                    .zip(&previous_tiles)
                    .enumerate()
                    .any(|(other, (region, before))| {
                        other != repository && region.tile != *before
                    });
                if other_moves && swapping {
                    assert_eq!(
                        layout.repositories[repository].tile,
                        previous_tiles[repository]
                    );
                    landings += 1;
                }
            }
        }
        previous_flights = flights;
        previous_tiles = layout
            .repositories
            .iter()
            .map(|region| region.tile)
            .collect();
    }
    let service =
        u32::try_from(simulation.schedule.commit_ticks().last().unwrap()).unwrap();
    let flight_end = service + u32::try_from(super::schedule::arrival_ticks()).unwrap();
    assert!(
        swap_ticks.range(service..flight_end).next().is_some(),
        "A flight window {service}..{flight_end} missed B/C swap {:?}..{:?}",
        swap_ticks.first(),
        swap_ticks.last()
    );
    assert!(
        landings > 0,
        "no arrival during swap: landings={landing_ticks:?}, swap={:?}..{:?}, services={:?}",
        swap_ticks.first(),
        swap_ticks.last(),
        simulation.schedule.commit_ticks().collect::<Vec<_>>()
    );
    simulation.audit_visible_rays(end).unwrap();
}
