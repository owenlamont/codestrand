//! Instruction counts of fixed tile-planning workloads under Valgrind; Linux only.

#[cfg(target_os = "linux")]
use codestrand_tile_planner_tests::{
    MotionOptions, RepositoryExit, Services, Timeline, plan_with_head_sizes,
};
#[cfg(target_os = "linux")]
use gungraun::{library_benchmark, library_benchmark_group, main};
#[cfg(target_os = "linux")]
use std::hint::black_box;

/// Plans on the calling thread alone, which Callgrind measures and where work stealing
/// cannot change the count.
#[cfg(target_os = "linux")]
fn plan(
    live_items: &[Vec<f32>],
    births: &[(usize, usize)],
    archives: &[Option<RepositoryExit>],
    max_reorder_lag: u32,
) -> usize {
    let timeline = Timeline {
        live_items,
        births,
        archives,
    };
    let motion = MotionOptions {
        max_reorder_lag,
        ..MotionOptions::default()
    };
    rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .use_current_thread()
        .build()
        .unwrap()
        .install(|| {
            plan_with_head_sizes(
                timeline,
                4.0,
                128 << 20,
                None,
                Services::default(),
                &[],
                motion,
            )
            .unwrap()
            .plan
            .last_tick()
        })
}

#[cfg(target_os = "linux")]
#[library_benchmark]
fn eight_tiles_reverse_order() -> usize {
    let opening: Vec<f32> = (1..=8_u8).rev().map(f32::from).collect();
    let reversed: Vec<f32> = opening.iter().rev().copied().collect();
    let mut rows = vec![reversed; 12];
    rows[0] = opening;
    black_box(plan(&rows, &[(0, 0); 8], &[None; 8], 2))
}

#[cfg(target_os = "linux")]
#[library_benchmark]
fn six_repositories_grow_in_turn() -> usize {
    let rows: Vec<Vec<f32>> = (0..600_u16)
        .map(|tick| {
            (0..6_u16)
                .map(|repository| {
                    let born = 60 * repository;
                    if tick < born {
                        0.0
                    } else {
                        f32::from(1 + (tick - born) / 60)
                    }
                })
                .collect()
        })
        .collect();
    let births: Vec<_> = (0..6)
        .map(|repository| (repository * 60, repository * 60))
        .collect();
    black_box(plan(&rows, &births, &[None; 6], u32::MAX))
}

#[cfg(target_os = "linux")]
library_benchmark_group!(
    name = planning,
    benchmarks = [eight_tiles_reverse_order, six_repositories_grow_in_turn]
);

#[cfg(target_os = "linux")]
main!(library_benchmark_groups = planning);

#[cfg(not(target_os = "linux"))]
fn main() {}
