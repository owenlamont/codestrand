use proptest::prelude::*;

use super::layout::packing::reflow::motion_checks as checks;
use super::{Planned, RepositoryExit, Timeline};

fn plan(timeline: Timeline<'_>, gutter: f32) -> Result<Planned, super::Error> {
    super::plan(timeline, gutter, 2 * 1024 * 1024 * 1024, None)
}

#[test]
fn same_tick_services_keep_their_individual_waits() {
    let mut counts = vec![vec![4.0, 5.0, 6.0, 3.0, 2.0, 1.0]; 400];
    counts[0] = vec![6.0, 5.0, 4.0, 3.0, 2.0, 1.0];
    let commits = [3, 0].map(|repository| super::Service {
        tick: 62,
        repository,
    });
    let result = super::plan_with_services(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 6],
            archives: &[None; 6],
        },
        4.0,
        128 * 1024 * 1024,
        None,
        super::Services {
            commits: &commits,
            lifetime: 0,
            flight: 0,
        },
    )
    .unwrap();
    let pacing = result.plan.pacing();
    assert_eq!(pacing.service_tick(0, 62), 62);
    assert!(pacing.service_tick(1, 62) > 62);
    assert_eq!(pacing.service_tick(1, 62), pacing.layout_tick(62));
    checks::hard(&result.plan, result.plan.field(), 4.0, counts.len()).unwrap();
}

#[test]
fn zero_improvement_time_keeps_a_legal_baseline() {
    let mut counts = vec![vec![212.0, 115.0, 100.0, 189.0, 104.0]; 650];
    counts[70..240].fill(vec![212.0, 29.0, 100.0, 321.0, 104.0]);
    counts[240..].fill(vec![212.0, 0.0, 100.0, 321.0, 104.0]);
    let mut archives = [None; 5];
    archives[1] = Some(RepositoryExit {
        start: 100,
        end: 240,
    });
    let result = super::plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 5],
            archives: &archives,
        },
        4.0,
        1024 * 1024 * 1024,
        Some(std::time::Duration::ZERO),
    )
    .unwrap();
    checks::hard(&result.plan, result.plan.field(), 4.0, counts.len()).unwrap();
}

#[test]
fn a_repository_reopening_an_empty_field_covers_it_immediately() {
    let mut counts = vec![vec![1.0, 0.0]; 950];
    for row in &mut counts[120..] {
        row[0] = 0.0;
    }
    for row in &mut counts[791..] {
        row[1] = 1.0;
    }
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0), (700, 790)],
            archives: &[
                Some(RepositoryExit {
                    start: 120,
                    end: 360,
                }),
                None,
            ],
        },
        4.0,
    )
    .unwrap();
    let field = planned.plan.field();
    assert!(
        planned
            .plan
            .sample_source(700, &[])
            .tiles
            .iter()
            .all(Option::is_none)
    );
    for tick in 701..=790 {
        let frame = planned.plan.sample_source(tick, &[]);
        assert_eq!(frame.gutters[1], Some(field));
    }
}

#[test]
fn staggered_births_honour_individual_presentation_clocks() {
    let births = [(0, 0), (120, 210), (121, 211), (122, 212)];
    let mut counts = vec![vec![1.0, 0.0, 0.0, 0.0]; 301];
    for (repository, &(_, end)) in births.iter().enumerate().skip(1) {
        for row in &mut counts[end + 1..] {
            row[repository] = 1.0;
        }
    }
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &births,
            archives: &[None; 4],
        },
        4.0,
    )
    .unwrap();
    for (repository, &(start, _)) in births.iter().enumerate().skip(1) {
        assert!(planned.plan.sample_source(start, &[]).tiles[repository].is_none());
        assert!(
            planned
                .plan
                .sample_source(start + 1, &[(repository, 0)])
                .tiles[repository]
                .is_none()
        );
    }
    assert!(
        planned
            .plan
            .sample_source(300, &[])
            .tiles
            .iter()
            .all(Option::is_some)
    );
}

#[test]
fn the_first_birth_does_not_open_a_never_born_repository() {
    let counts = vec![vec![0.0, 1.0]; 121];
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(usize::MAX, usize::MAX), (30, 120)],
            archives: &[None; 2],
        },
        4.0,
    )
    .unwrap();
    assert!(
        planned
            .plan
            .sample_source(30, &[])
            .tiles
            .iter()
            .all(Option::is_none)
    );
    let arrived = planned.plan.sample_source(31, &[]);
    assert!(arrived.tiles[0].is_none());
    assert!(arrived.tiles[1].is_some());
}

#[test]
fn point_lifecycle_intervals_still_arrive_and_depart() {
    let counts = vec![vec![1.0; 2]; 301];
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0), (30, 30)],
            archives: &[
                None,
                Some(RepositoryExit {
                    start: 240,
                    end: 240,
                }),
            ],
        },
        4.0,
    )
    .unwrap();
    assert!(planned.plan.sample_source(30, &[]).tiles[1].is_none());
    assert!(planned.plan.sample_source(210, &[]).tiles[1].is_some());
    assert!(planned.plan.sample(planned.plan.last_tick()).tiles[1].is_none());
}

#[test]
fn a_second_repository_is_visible_before_its_first_service() {
    let mut counts = vec![vec![0.0, 0.0]; 1276];
    for row in &mut counts[30..] {
        row[0] = 8.0;
    }
    for row in &mut counts[179..] {
        row[1] = 1.0;
    }
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0), (88, 178)],
            archives: &[None, None],
        },
        0.0,
    )
    .unwrap();
    assert!(
        planned.plan.sample_source(179, &[]).tiles[1].is_some(),
        "{:?}",
        planned.plan
    );
}

fn audit_case(planned: &Planned, timeline: Timeline<'_>) -> anyhow::Result<()> {
    let field = planned.plan.field();
    checks::hard(&planned.plan, field, 4.0, timeline.live_items.len())
}

#[test]
#[ignore = "requires CODESTRAND_COUNT_REPLAY pointing to a captured count timeline"]
fn replay_count_timeline() {
    let directory =
        std::env::var_os("CODESTRAND_COUNT_REPLAY").expect("count timeline directory");
    super::diagnostics::replay(std::path::Path::new(&directory), false).unwrap();
}

/// [`super::property_config`] with a 10-second limit per case and 16 shrink steps,
/// unless `PROPTEST_TIMEOUT` or `PROPTEST_MAX_SHRINK_ITERS` sets them.
pub(super) fn configuration() -> proptest::test_runner::Config {
    let config = super::property_config(8);
    let set = |name| std::env::var_os(name).is_some();
    proptest::test_runner::Config {
        timeout: if set("PROPTEST_TIMEOUT") {
            config.timeout
        } else {
            10_000
        },
        max_shrink_iters: if set("PROPTEST_MAX_SHRINK_ITERS") {
            config.max_shrink_iters
        } else {
            16
        },
        ..config
    }
}

/// Most repositories a generated count timeline has, growing with `PROPTEST_CASES`.
fn repositories() -> usize {
    super::property_size(32, 4, 64)
}

/// Tile counts the two-row timelines draw from, reaching 256 at high case counts.
fn two_row_tiles(cases: u32) -> Vec<usize> {
    let most = (cases / 4).clamp(8, 256) as usize;
    std::iter::successors(Some(4_usize), |&count| Some(count * 2))
        .take_while(|&count| count <= most)
        .collect()
}

#[test]
fn two_row_timelines_reserve_large_tile_counts_for_scaled_runs() {
    assert_eq!(two_row_tiles(32), [4, 8]);
    assert_eq!(two_row_tiles(256).last(), Some(&64));
    assert_eq!(two_row_tiles(1024).last(), Some(&256));
}

fn assert_produced(timeline: Timeline<'_>) {
    match plan(timeline, 4.0) {
        Ok(planned) => {
            checks::audited(
                &planned.plan,
                planned.plan.field(),
                4.0,
                timeline.live_items,
            )
            .unwrap();
            eprintln!(
                "TIMING degraded={}",
                checks::history_timing(&planned.plan, timeline).is_err()
            );
        }
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn overlapping_archives_cannot_remove_the_later_repository_early() {
    let mut counts = vec![vec![66.0, 35.0, 36.0, 21.0]; 1261];
    counts[120..480].fill(vec![66.0, 35.0, 36.0, 101.0]);
    counts[480..600].fill(vec![66.0, 0.0, 36.0, 101.0]);
    counts[600..].fill(vec![66.0, 0.0, 0.0, 101.0]);
    assert_produced(Timeline {
        live_items: &counts,
        births: &[(0, 0); 4],
        archives: &[
            None,
            Some(RepositoryExit {
                start: 240,
                end: 480,
            }),
            Some(RepositoryExit {
                start: 360,
                end: 600,
            }),
            None,
        ],
    });
}

#[test]
fn an_empty_new_tile_cannot_create_a_transfer_without_a_destination() {
    let mut counts = vec![vec![0.0, 99.0]; 1261];
    counts[120..240].fill(vec![18.0, 99.0]);
    counts[240..360].fill(vec![58.0, 99.0]);
    assert_produced(Timeline {
        live_items: &counts,
        births: &[(120, 210), (0, 0)],
        archives: &[None; 2],
    });
}

#[test]
fn a_pending_archive_does_not_skip_the_settle_deadline() {
    let mut counts = vec![vec![18.0, 35.0, 7.0]; 901];
    counts[120..600].fill(vec![18.0, 35.0, 336.0]);
    counts[600..].fill(vec![18.0, 0.0, 336.0]);
    assert_produced(Timeline {
        live_items: &counts,
        births: &[(0, 0); 3],
        archives: &[
            None,
            Some(RepositoryExit {
                start: 360,
                end: 600,
            }),
            None,
        ],
    });
}

#[test]
fn simultaneous_archives_leave_an_empty_field() {
    let mut counts = vec![vec![1.0; 4]; 901];
    counts[540..].fill(vec![0.0; 4]);
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 4],
            archives: &[Some(RepositoryExit {
                start: 300,
                end: 540,
            }); 4],
        },
        4.0,
    )
    .unwrap();
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
    assert!(
        planned
            .plan
            .sample(planned.plan.layout_tick(540))
            .tiles
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn simultaneous_births_keep_the_field_empty_until_they_arrive() {
    let mut counts = vec![vec![0.0; 4]; 901];
    counts[120..].fill(vec![1.0; 4]);
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(120, 210); 4],
            archives: &[None; 4],
        },
        4.0,
    )
    .unwrap();
    assert!(
        planned
            .plan
            .sample_source(0, &[])
            .tiles
            .iter()
            .all(Option::is_none)
    );
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
    assert!(
        planned
            .plan
            .sample_source(270, &[])
            .tiles
            .iter()
            .all(Option::is_some)
    );
}

#[test]
fn a_populated_birth_reaches_settled_entitlement() {
    let mut counts = vec![vec![1.0, 0.0, 6.0]; 1021];
    counts[120..].fill(vec![1.0, 13.0, 6.0]);
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0), (120, 210), (0, 0)],
            archives: &[None; 3],
        },
        4.0,
    )
    .unwrap();
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
}

#[test]
fn a_short_birth_can_settle_after_arriving() {
    let mut counts = vec![vec![1.0, 38.0]; 601];
    counts[30..].fill(vec![2.0, 39.0]);
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0), (0, 39)],
            archives: &[None; 2],
        },
        4.0,
    )
    .unwrap();
    assert!(planned.plan.sample_source(39, &[]).tiles[1].is_some());
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
}

#[test]
fn a_static_field_uses_geometry_constrained_entitlement() {
    let counts = vec![vec![68.0, 1.0, 52.0, 93.0, 36.0, 191.0]];
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 6],
            archives: &[None; 6],
        },
        4.0,
    )
    .unwrap();
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
}

#[test]
fn partition_floors_survive_coordinate_rounding() {
    let counts = vec![vec![392.0, 241.0, 201.0, 160.0, 9.0, 348.0]];
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 6],
            archives: &[None; 6],
        },
        4.0,
    )
    .unwrap();
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
}

#[test]
fn density_adjustments_cannot_drift_past_the_settle_backstop() {
    let mut counts = vec![vec![11.0, 64.0, 1.0, 36.0]; 1381];
    for (tick, repository, count) in [(240, 3, 282.0), (360, 1, 295.0), (480, 3, 381.0)]
    {
        for row in &mut counts[tick..] {
            row[repository] = count;
        }
    }
    match plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 4],
            archives: &[None; 4],
        },
        4.0,
    ) {
        Ok(planned) => {
            checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
        }
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn an_archive_following_a_deletion_cannot_delay_the_backstop() {
    let mut counts = vec![vec![37.0, 6.0, 75.0, 24.0, 97.0]; 1501];
    for (tick, repository, count) in [
        (120, 3, 1.0),
        (240, 2, 155.0),
        (360, 1, 41.0),
        (480, 4, 0.0),
    ] {
        for row in &mut counts[tick..] {
            row[repository] = count;
        }
    }
    let archives = [
        None,
        None,
        None,
        None,
        Some(RepositoryExit {
            start: 600,
            end: 840,
        }),
    ];
    match plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 5],
            archives: &archives,
        },
        4.0,
    ) {
        Ok(planned) => {
            checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
        }
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn populating_a_skeleton_keeps_swap_tails_disjoint() {
    let mut counts = vec![vec![5.0, 0.0]; 901];
    counts[240..].fill(vec![5.0, 25.0]);
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0), (120, 210)],
            archives: &[None; 2],
        },
        4.0,
    )
    .unwrap();
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
}

#[test]
fn hundreds_of_equal_repositories_have_a_certified_cover() {
    let repositories = 193;
    let counts = vec![vec![1.0; repositories]];
    let births = vec![(0, 0); repositories];
    let archives = vec![None; repositories];
    let timeline = Timeline {
        live_items: &counts,
        births: &births,
        archives: &archives,
    };
    let planned = plan(timeline, 4.0).unwrap();
    checks::audited(&planned.plan, planned.plan.field(), 4.0, &counts).unwrap();
}

struct History {
    counts: Vec<Vec<f32>>,
    births: Vec<(usize, usize)>,
    archives: Vec<Option<RepositoryExit>>,
}

impl History {
    /// A generated history; each change is `(repository, kind, count)` and lands
    /// 120 ticks after the one before.
    fn changing(initial: &[u16], changes: &[(u8, u8, u16)]) -> Self {
        let end = 900 + changes.len() * 120;
        let first: Vec<_> = initial.iter().map(|&value| f32::from(value)).collect();
        let mut counts = vec![first; end + 1];
        let mut births: Vec<_> = initial
            .iter()
            .map(|&value| {
                if value == 0 {
                    (usize::MAX, usize::MAX)
                } else {
                    (0, 0)
                }
            })
            .collect();
        let mut archives = vec![None; initial.len()];
        for (step, &(repository, kind, value)) in changes.iter().enumerate() {
            let id = usize::from(repository) % initial.len();
            let tick = 120 + step * 120;
            if archives[id].is_some() {
                continue;
            }
            if births[id].0 == usize::MAX {
                births[id] = (tick, tick + 90);
            }
            let (from, count) = match kind {
                0 => {
                    archives[id] = Some(RepositoryExit {
                        start: tick as u64,
                        end: (tick + 240) as u64,
                    });
                    (tick + 240, 0.0)
                }
                1 => (tick, 0.0),
                2 => (tick, 1.0),
                _ => (tick, f32::from(value)),
            };
            for row in &mut counts[from..] {
                row[id] = count;
            }
        }
        Self {
            counts,
            births,
            archives,
        }
    }

    fn timeline(&self) -> Timeline<'_> {
        Timeline {
            live_items: &self.counts,
            births: &self.births,
            archives: &self.archives,
        }
    }
}

/// One count timeline for the planner, drawn from the shapes earlier properties each
/// covered on their own.
#[derive(Debug)]
enum CountCase {
    /// One row of counts held for the whole timeline.
    Static(Vec<u16>),
    /// Births, growth, deletions and archives every 120 ticks, with one repository's
    /// services, a reorder lag, an edge speed and an optional one-nanosecond budget.
    Changing {
        initial: Vec<u16>,
        changes: Vec<(u8, u8, u16)>,
        lag: u32,
        speed: f32,
        visit: u8,
        instant: bool,
    },
    /// Two rows of counts for `repositories` tiles, so every tile may move at once.
    TwoRows(Vec<u16>, usize),
    /// Four tiles reordering under unbounded lag while services land on `targets`.
    Reorder { targets: Vec<usize>, recover: bool },
    /// Two tiles inverting under unbounded lag with a service during the resize.
    Resize(u16),
}

fn count_cases() -> impl Strategy<Value = CountCase> {
    let repositories = repositories();
    prop_oneof![
        2 => prop::collection::vec(1_u16..=400, 1..=repositories).prop_map(CountCase::Static),
        4 => (
            prop::collection::vec(0_u16..=100, 1..=repositories),
            prop::collection::vec((any::<u8>(), 0_u8..=4, 0_u16..=400), 0..=6),
            prop::sample::select(vec![1, 5, u32::MAX]),
            prop::sample::select(vec![0.25_f32, 1.0, 2.0]),
            any::<u8>(),
            any::<bool>(),
        )
            .prop_map(|(initial, changes, lag, speed, visit, instant)| CountCase::Changing {
                initial,
                changes,
                lag,
                speed,
                visit,
                instant,
            }),
        2 => prop::sample::select(two_row_tiles(super::property_config(32).cases))
            .prop_flat_map(|count| {
                (prop::collection::vec(1_u16..100, 2 * count), Just(count))
            })
            .prop_map(|(counts, repositories)| CountCase::TwoRows(counts, repositories)),
        1 => (prop::collection::vec(0_usize..4, 70..96), any::<bool>())
            .prop_map(|(targets, recover)| CountCase::Reorder { targets, recover }),
        1 => (25_u16..50).prop_map(CountCase::Resize),
    ]
}

/// Plans a changing history with one repository's services and checks its certified
/// geometry, its edge speed on every tick and that every tile lands before it ends.
fn check_changing(
    history: &History,
    (lag, speed, visit, instant): (u32, f32, u8, bool),
) -> Result<(), TestCaseError> {
    let timeline = history.timeline();
    let motion = super::MotionOptions {
        max_reorder_lag: lag,
        speed: super::MotionSpeed(speed),
        ..Default::default()
    };
    let repository = usize::from(visit) % timeline.births.len();
    let end = timeline.archives[repository].map_or(timeline.live_items.len(), |exit| {
        usize::try_from(exit.start).unwrap()
    });
    let commits: Vec<_> = (1..end)
        .step_by(10)
        .map(|tick| super::Service { tick, repository })
        .filter(|_| timeline.births[repository].0 == 0)
        .collect();
    let services = super::Services {
        commits: &commits,
        flight: 12,
        lifetime: 24,
    };
    let budget = instant.then_some(std::time::Duration::from_nanos(1));
    let planned =
        super::plan_with_options(timeline, 4.0, 2 << 30, budget, services, motion)
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
    audit_case(&planned, timeline)
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
    let mut previous = planned.plan.sample(0);
    for tick in 1..=planned.plan.last_tick() {
        let frame = planned.plan.sample(tick);
        let edges = previous.tiles.iter().zip(&frame.tiles);
        for (before, after) in edges.filter_map(|(a, b)| a.zip(*b)) {
            let travel = (before.low - after.low)
                .abs()
                .max((before.high - after.high).abs());
            let pixels = travel * super::model::framing::VIEWPORT * 0.5;
            prop_assert!(pixels.max_element() <= motion.speed.jump_px());
        }
        previous = frame;
    }
    let last = planned.plan.last_tick();
    prop_assert!(planned.plan.source_tick(last) >= timeline.live_items.len() - 1);
    for (_, landed) in planned.plan.motion_intervals() {
        prop_assert!(landed < last, "{} is no rest before {}", landed, last);
    }
    Ok(())
}

/// Two rows for `repositories` tiles plan a certified schedule; up to 16 tiles, the
/// final layout also keeps every tile, the aspect limits, columns descending in width and
/// tiles descending in area within each column.
fn check_two_rows(counts: &[u16], repositories: usize) -> Result<(), TestCaseError> {
    let rows: Vec<Vec<f32>> = counts
        .chunks(repositories)
        .map(|row| row.iter().map(|&count| f32::from(count)).collect())
        .collect();
    let births = vec![(0, 0); repositories];
    let archives = vec![None; repositories];
    let timeline = Timeline {
        live_items: &rows,
        births: &births,
        archives: &archives,
    };
    let planned =
        plan(timeline, 4.0).map_err(|error| TestCaseError::fail(error.to_string()))?;
    audit_case(&planned, timeline)
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
    if repositories > 16 {
        return Ok(());
    }
    let last = planned
        .plan
        .sample(planned.plan.layout_tick(planned.plan.source_end));
    prop_assert_eq!(last.tiles.iter().flatten().count(), repositories);
    for tile in last.tiles.iter().flatten() {
        prop_assert!((0.5 - 1e-5..=5.0 + 1e-5).contains(&tile.ground_aspect()));
    }
    checks::width_then_area_order(&last)
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
    Ok(())
}

proptest! {
    #![proptest_config(proptest::test_runner::Config {
        cases: super::property_config(32).cases,
        ..configuration()
    })]

    /// Every count timeline plans a certified schedule; services keep their due ticks
    /// under unbounded lag, even while a served tile resizes.
    #[test]
    fn count_timelines_plan_certified_schedules(case in count_cases()) {
        use super::layout::packing::reflow::paced::tests::{four_tile_reorder, inversion_with_services};
        match case {
            CountCase::Static(counts) => {
                let live = vec![counts.iter().map(|&count| f32::from(count)).collect()];
                let births = vec![(0, 0); counts.len()];
                let archives = vec![None; counts.len()];
                let timeline = Timeline { live_items: &live, births: &births, archives: &archives };
                let planned = plan(timeline, 4.0).map_err(|error| TestCaseError::fail(error.to_string()))?;
                audit_case(&planned, timeline).map_err(|error| TestCaseError::fail(error.to_string()))?;
            }
            CountCase::Changing { initial, changes, lag, speed, visit, instant } => {
                check_changing(&History::changing(&initial, &changes), (lag, speed, visit, instant))?;
            }
            CountCase::TwoRows(counts, repositories) => check_two_rows(&counts, repositories)?,
            CountCase::Reorder { targets, recover } => {
                let plan = four_tile_reorder(u32::MAX, recover, &targets);
                for index in 0..targets.len() {
                    prop_assert_eq!(plan.pacing().service_tick(index, index + 1), index + 1);
                }
            }
            CountCase::Resize(count) => {
                let mut rows = vec![vec![f32::from(count), 10.0]; 100];
                rows[0][0] = 11.0;
                let plan = inversion_with_services(u32::MAX, &rows, &[62]);
                prop_assert!(plan.motion_intervals().any(|(start, end)| start <= 62 && 62 < end));
                prop_assert_eq!(plan.pacing().service_tick(0, 62), 62);
            }
        }
    }
}

fn assert_certified(history: &History) {
    let planned = plan(history.timeline(), 4.0).unwrap();
    audit_case(&planned, history.timeline()).unwrap();
}

#[test]
fn a_repository_born_with_one_file_is_certified() {
    assert_certified(&History::changing(&[9, 0], &[(1, 2, 0)]));
}

#[test]
fn repositories_emptied_beside_one_never_born_are_certified() {
    let changes = [(0, 2, 0), (0, 3, 36), (0, 1, 0), (2, 2, 0), (2, 1, 0)];
    assert_certified(&History::changing(&[0, 0, 36], &changes));
}

#[test]
fn an_archive_after_a_repository_empties_and_refills_is_certified() {
    let changes = [
        (2, 2, 0),
        (1, 1, 0),
        (2, 1, 0),
        (2, 3, 144),
        (3, 3, 227),
        (0, 0, 0),
    ];
    assert_certified(&History::changing(&[97, 25, 60, 34], &changes));
}

#[test]
fn forty_five_unequal_repositories_have_a_certified_cover() {
    let counts = [
        87, 8, 10, 50, 71, 55, 8, 90, 49, 46, 92, 40, 85, 46, 6, 79, 33, 37, 13, 23,
        69, 45, 60, 23, 89, 33, 24, 28, 12, 76, 72, 70, 89, 42, 10, 51, 36, 26, 77, 7,
        59, 43, 15, 79, 55,
    ];
    assert_certified(&History::changing(&counts, &[]));
}

#[test]
fn an_archive_arriving_mid_motion_keeps_cover() {
    let mut counts = vec![vec![13.0, 82.0, 88.0, 13.0, 1.0]; 1141];
    for row in &mut counts[360..] {
        row[4] = 0.0;
    }
    for row in &mut counts[480..] {
        row[0] = 0.0;
    }
    let exit = |start| {
        Some(RepositoryExit {
            start,
            end: start + 240,
        })
    };
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 5],
            archives: &[exit(240), None, None, None, exit(120)],
        },
        4.0,
    )
    .unwrap();
    checks::hard(&planned.plan, planned.plan.field(), 4.0, counts.len()).unwrap();
}

#[test]
fn an_archived_tile_collapses_away_from_the_neighbour_above_it() {
    let first = [
        50.0, 50.0, 96.0, 93.0, 87.0, 81.0, 2.0, 63.0, 77.0, 3.0, 54.0,
    ];
    let mut counts = vec![first.to_vec(); 1141];
    for row in &mut counts[120..] {
        row[6] = 51.0;
    }
    for row in &mut counts[480..] {
        row[0] = 0.0;
    }
    let mut archives = [None; 11];
    archives[0] = Some(RepositoryExit {
        start: 240,
        end: 480,
    });
    let planned = plan(
        Timeline {
            live_items: &counts,
            births: &[(0, 0); 11],
            archives: &archives,
        },
        4.0,
    )
    .unwrap();
    checks::hard(&planned.plan, planned.plan.field(), 4.0, counts.len()).unwrap();
}

/// The search opens the right column's lower tile into an empty column on its left;
/// the tile must land on that side, or the next resize sweeps the tiles through each
/// other.
#[test]
fn a_tile_opening_into_an_empty_left_column_lands_there() {
    check_changing(
        &History::changing(&[75, 4, 75], &[(96, 0, 248), (99, 1, 267)]),
        (u32::MAX, 0.25, 30, true),
    )
    .unwrap();
}

#[test]
/// Repository 1 empties to the smallest tile, then a column closes over it; the close
/// used to squeeze it below the minimum side.
fn a_column_close_keeps_a_tiny_neighbour_above_the_minimum_side() {
    check_changing(
        &History::changing(
            &[13, 57, 84, 95, 33, 77, 17, 83],
            &[
                (241, 1, 53),
                (204, 0, 217),
                (203, 1, 317),
                (110, 1, 26),
                (75, 0, 182),
                (125, 4, 34),
            ],
        ),
        (5, 2.0, 14, false),
    )
    .unwrap();
}

/// Two liquid swaps run at once; each head floats inside its own glass, and the gutter
/// around it lies under that glass rather than cut off from the field's edge.
#[test]
fn concurrent_liquid_swaps_keep_visible_gutters_connected() {
    let counts = [
        18, 14, 39, 6, 42, 58, 3, 26, 47, 90, 59, 27, 1, 17, 22, 7, 61, 84, 21, 17, 48,
        60, 28, 61, 68, 82, 62, 39, 33, 74, 44, 49,
    ];
    check_two_rows(&counts, 16).unwrap();
}

/// An archive and a birth interrupt a reorder; the interrupted layout used to settle a
/// tile taller than the 2:1 cap.
#[test]
fn an_interrupted_reorder_settles_inside_the_aspect_caps() {
    check_changing(
        &History::changing(
            &[38, 15, 59, 50, 4, 17, 9, 38],
            &[
                (12, 0, 285),
                (85, 2, 161),
                (137, 0, 160),
                (87, 0, 143),
                (35, 4, 389),
                (158, 2, 260),
            ],
        ),
        (u32::MAX, 2.0, 217, false),
    )
    .unwrap();
}

/// Plans `start` and then each `(tick, repository, count)` commit under unlimited lag. A
/// repository that starts empty is born at its first commit. Returns the largest share
/// of the field `repository` holds at rest beyond its share of the items.
fn peak_excess(
    start: &[f32],
    changes: &[(usize, usize, f32)],
    repository: usize,
) -> f32 {
    let end = changes.last().unwrap().0 + 800;
    let mut counts = vec![start.to_vec(); end];
    let mut births = vec![(0, 0); start.len()];
    let mut commits = Vec::new();
    for &(tick, id, count) in changes {
        if counts[tick - 1][id] < 1.0 {
            births[id] = (tick - 91, tick - 1);
        }
        for row in &mut counts[tick..] {
            row[id] = count;
        }
        commits.push(super::Service {
            tick,
            repository: id,
        });
    }
    let timeline = Timeline {
        live_items: &counts,
        births: &births,
        archives: &vec![None; start.len()],
    };
    let services = super::Services {
        commits: &commits,
        lifetime: 158,
        flight: 55,
    };
    let motion = super::MotionOptions {
        max_reorder_lag: u32::MAX,
        ..Default::default()
    };
    let planned =
        super::plan_with_options(timeline, 4.0, 2 << 30, None, services, motion)
            .unwrap();
    audit_case(&planned, timeline).unwrap();
    let share = |values: Vec<f32>| values[repository] / values.iter().sum::<f32>();
    let moving: Vec<_> = planned.plan.motion_intervals().collect();
    (0..=planned.plan.last_tick())
        .step_by(6)
        .filter(|tick| {
            !moving
                .iter()
                .any(|(start, end)| (start..end).contains(&tick))
        })
        .map(|tick| {
            let tiles = planned.plan.sample(tick).tiles;
            let row = &counts[planned.plan.source_tick(tick).min(end - 1)];
            let area = |tile: &Option<super::Tile>| {
                tile.map_or(0.0, |tile| tile.pixels().element_product())
            };
            let live = |(count, tile): (&f32, &Option<super::Tile>)| {
                tile.map_or(0.0, |_| count.max(1.0))
            };
            share(tiles.iter().map(area).collect())
                - share(row.iter().zip(&tiles).map(live).collect())
        })
        .fold(0.0, f32::max)
}

#[test]
fn a_birth_beside_a_tiny_tile_joins_its_column() {
    let peak = peak_excess(&[595.0, 547.0, 1.0, 0.0], &[(300, 3, 3.0)], 3);
    assert!(peak < 0.1, "peak excess {peak}");
}

#[test]
fn a_birth_joins_the_last_column_when_the_target_moves_a_large_tile_out_of_it() {
    let start = [340.0, 270.0, 261.0, 63.0, 11.0, 1.0, 0.0];
    let peak = peak_excess(&start, &[(300, 6, 1.0)], 6);
    assert!(peak < 0.1, "peak excess {peak}");
}

/// The target gives the second-largest tile its own column. Reaching for it one move at
/// a time used to leave the newborn alone in a column, twice.
#[test]
fn a_growing_large_tile_never_leaves_a_tiny_one_alone_in_a_column() {
    let start = [320.0, 288.0, 12.0, 4.0, 2.0, 2.0, 0.0];
    let changes = [
        (300, 6, 2.0),
        (430, 1, 323.0),
        (456, 4, 2.0),
        (612, 1, 402.0),
        (794, 1, 448.0),
    ];
    let peak = peak_excess(&start, &changes, 6);
    assert!(peak < 0.1, "peak excess {peak}");
}

/// The shrunken tile's own share error is large whatever the widths, and used to decide
/// them.
#[test]
fn a_birth_keeps_the_largest_tile_near_its_share_when_another_has_shrunk() {
    let start = [1086.0, 422.0, 366.0, 210.0, 60.0, 60.0, 40.0, 27.0, 0.0];
    let peak = peak_excess(&start, &[(205, 3, 15.0), (300, 8, 2.0)], 0);
    assert!(peak < 0.1, "peak excess {peak}");
}

/// Two small tiles share the last column when the target drops to two columns; moving
/// them out one at a time used to leave the other alone.
#[test]
fn a_draining_column_never_holds_one_tiny_tile() {
    let start = [212.0, 88.0, 82.0, 49.0, 6.0, 1.0, 0.0];
    let changes = [
        (300, 6, 1.0),
        (392, 2, 79.0),
        (484, 4, 6.0),
        (576, 0, 170.0),
        (668, 2, 94.0),
        (760, 4, 8.0),
        (852, 5, 1.0),
        (944, 2, 93.0),
        (1036, 1, 89.0),
        (1128, 5, 1.0),
        (1220, 3, 41.0),
        (1312, 3, 48.0),
        (1404, 1, 109.0),
        (1496, 3, 60.0),
        (1588, 4, 8.0),
        (1680, 4, 8.0),
        (1772, 3, 65.0),
        (1864, 1, 114.0),
        (1956, 4, 8.0),
        (2048, 1, 127.0),
    ];
    let peak = peak_excess(&start, &changes, 6);
    assert!(peak < 0.1, "peak excess {peak}");
}
