//! Reports how long large tiles stay well below their fair share in generated collections.

use rayon::prelude::*;

use super::paced::Program;
use super::{Layout, Space};
use crate::tile_planner::{Service, Services, Timeline};

const COMMIT_GAP: usize = 42;
const SAMPLE_STEP: usize = 10;

struct Collection {
    live_items: Vec<Vec<f32>>,
    births: Vec<(usize, usize)>,
    commits: Vec<Service>,
}

/// Repositories arrive one by one over the first half. Each grows at its own rate, and
/// older ones commit more often.
fn collection(seed: u64, repositories: usize) -> Collection {
    let mut state = seed;
    let mut random = |below: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(state >> 33).unwrap() % below
    };
    let ticks = 15 * repositories * COMMIT_GAP;
    let births: Vec<_> = (0..repositories)
        .map(|id| id * ticks / repositories / 2)
        .map(|start| (start, start + 90))
        .collect();
    let growth: Vec<_> = (0..repositories)
        .map(|_| [0.0, 2.0, 4.0, 8.0, 16.0, 45.0][random(6)])
        .collect();
    let mut row = vec![0.0; repositories];
    let mut live_items = Vec::with_capacity(ticks);
    let mut commits = Vec::new();
    for tick in 0..ticks {
        if let Some(born) = births.iter().position(|birth| birth.0 == tick) {
            row[born] = 5.0;
        }
        let live = births.iter().filter(|birth| birth.1 <= tick).count();
        if tick % COMMIT_GAP == 0 && live > 0 {
            let repository = random(live).min(random(live));
            row[repository] += growth[repository];
            commits.push(Service { tick, repository });
        }
        live_items.push(row.clone());
    }
    Collection {
        live_items,
        births,
        commits,
    }
}

/// Whether a tile with over 2% of the live items has under half its share of the field.
fn starves_a_large_tile(layout: &Layout, counts: &[f32]) -> bool {
    let live = || {
        layout
            .tiles
            .iter()
            .zip(counts)
            .filter_map(|(tile, count)| tile.map(|tile| (tile.area(), count)))
    };
    let area: f32 = live().map(|tile| tile.0).sum();
    let items: f32 = live().map(|tile| tile.1).sum();
    live().any(|(tile, count)| {
        let share = count / items;
        share > 0.02 && tile / area < share / 2.0
    })
}

#[test]
#[ignore = "reports a measurement; CODESTRAND_SHARE_REPOSITORIES sets the collection size"]
fn report_time_large_tiles_spend_below_half_their_share() {
    let repositories = std::env::var("CODESTRAND_SHARE_REPOSITORIES")
        .map_or(30, |count| count.parse().unwrap());
    let starved: Vec<_> = (1..=8)
        .into_par_iter()
        .map(|seed| {
            let Collection {
                live_items,
                births,
                commits,
            } = collection(seed, repositories);
            let mut space = Space::new(16.0 / 9.0, 1.0);
            space.motion.max_reorder_lag = u32::MAX;
            let plan = Program::compile_with_services(
                Timeline {
                    live_items: &live_items,
                    births: &births,
                    archives: &vec![None; repositories],
                },
                space,
                1 << 30,
                None,
                Services {
                    commits: &commits,
                    lifetime: 158,
                    flight: 55,
                },
            )
            .unwrap();
            let samples = (0..plan.last_tick()).step_by(SAMPLE_STEP);
            let total = samples.len();
            let starved = samples
                .filter(|&tick| {
                    let source = plan.source_tick(tick).min(live_items.len() - 1);
                    starves_a_large_tile(&plan.sample(tick), &live_items[source])
                })
                .count();
            100 * starved / total
        })
        .collect();
    println!("percent of playback, one figure per seed: {starved:?}");
}
