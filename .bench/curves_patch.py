"""Logs the search curve of every drawing: `curves_patch.py CHECKOUT`."""

import sys
from pathlib import Path

from patch import REFITS, TIMED, replace

LOOP = """        let starts = self.starts(held.is_some());
        let mut idle = 0;
        let mut turn = 0;
        while idle < most && !expired(self.deadline) {
"""
LOOP_LOGGED = """        let starts = self.starts(held.is_some());
        let mut idle = 0;
        let mut turn = 0;
        let began = Instant::now();
        let mut curve = Curve::default();
        let mut shown = None;
        let least = std::env::var("BENCH_LEAST").map_or(0, |n| n.parse().unwrap());
        curve.bests.push(best[0].clone());
        let more = |idle: usize, turn: usize| match batches {
            Some(batches) => turn < batches * size,
            None => (idle < most && !expired(today)) || turn < least * size,
        };
        while more(idle, turn) && !expired(self.deadline) {
"""
FOUND = """                let found = found.unwrap_or_default().into_iter();
                found.filter(certified).collect::<Vec<_>>()
            });
            let batch: Vec<_> = batch.collect();
            best.extend(batch.into_iter().flatten());
"""
FOUND_LOGGED = """                let found = found.unwrap_or_default().into_iter();
                let found = found.filter(certified).collect::<Vec<_>>();
                (found, started.elapsed().as_secs_f64())
            });
            let batch: Vec<_> = batch.collect();
            for (found, seconds) in &batch {
                if curve.tried.len() < 2 * size {
                    let across = |found: &&Arrangement| self.across(found);
                    let least =
                        found.iter().min_by(|a, b| across(a).total_cmp(&across(b)));
                    curve.tried.push((least.cloned(), *seconds));
                }
            }
            best.extend(batch.into_iter().flat_map(|(found, _)| found));
"""
START = """                let found = self.started(&tree, start, held, &best, turn);
"""
END = """                idle + 1
            };
        }
        best
"""
END_LOGGED = """                idle + 1
            };
            if self.across(&best[0]) < before {
                curve.bests.push(best[0].clone());
            }
            let seconds = began.elapsed().as_secs_f64();
            curve.batches.push((curve.bests.len() - 1, seconds));
            if shown.is_none() && (idle >= most || expired(today)) {
                curve.today = curve.batches.len();
                shown = Some(best.clone());
            }
        }
        if shown.is_none() {
            curve.today = curve.batches.len();
        }
        let used = curve.today.checked_sub(1).map_or(0.0, |k| curve.batches[k].1);
        curve.extra = (began.elapsed().as_secs_f64() - used).max(0.0);
        CURVE.set(curve);
        shown.unwrap_or(best)
"""
DRAWN = """    pub(in crate::layout) fn drawn(
        &self,
        held: Option<&[Option<Vec2>]>,
    ) -> Vec<Arrangement> {
"""
DRAWN_LOGGED = """    pub(in crate::layout) fn drawn(
        &self,
        held: Option<&[Option<Vec2>]>,
    ) -> Vec<Arrangement> {
        self.cores(held);
        let extra = std::env::var("BENCH_EXTRA_S").map_or(0.0, |s| s.parse().unwrap());
        let extra = std::time::Duration::from_secs_f64(extra);
        let extended = Branches {
            deadline: self.deadline.map(|end| end + extra),
            ..*self
        };
        extended.searched(held, self.deadline, None)
    }

    /// Times three batches of every sixth drawing on one, two and four threads.
    fn cores(&self, held: Option<&[Option<Vec2>]>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        if std::env::var_os("BENCH_CORES").is_none()
            || self.counts.len() == 1
            || NEXT.fetch_add(1, Ordering::Relaxed) % 6 != 0
        {
            return;
        }
        let free = Branches {
            deadline: None,
            ..*self
        };
        for threads in [1, 2, 4, 4, 2, 1] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads);
            let pool = pool.build().unwrap();
            let began = Instant::now();
            pool.install(|| free.searched(held, None, Some(3)));
            eprintln!(
                "CORES dirs={} files={} threads={threads} seconds={:.6}",
                self.counts.len(),
                self.counts.iter().sum::<usize>(),
                began.elapsed().as_secs_f64()
            );
        }
    }

    fn searched(
        &self,
        held: Option<&[Option<Vec2>]>,
        today: Option<Instant>,
        batches: Option<usize>,
    ) -> Vec<Arrangement> {
"""
ONE = """        if self.counts.len() == 1 {
            return best;
        }
"""
ONE_LOGGED = """        if self.counts.len() == 1 {
            CURVE.set(Curve {
                bests: vec![best[0].clone()],
                ..Curve::default()
            });
            return best;
        }
"""
STORE = """/// The best drawing after each batch of one search.
#[derive(Default)]
pub(in crate::layout) struct Curve {
    pub(in crate::layout) bests: Vec<Arrangement>,
    /// The best so far and the seconds taken by the end of each batch.
    pub(in crate::layout) batches: Vec<(usize, f64)>,
    /// The batches after which the unchanged search stops.
    pub(in crate::layout) today: usize,
    /// The seconds spent beyond that.
    pub(in crate::layout) extra: f64,
    /// The best drawing and the seconds on one thread of each of the first starts.
    pub(in crate::layout) tried: Vec<(Option<Arrangement>, f64)>,
}

thread_local! {
    pub(in crate::layout) static CURVE: std::cell::RefCell<Curve> =
        std::cell::RefCell::default();
}

/// How long to look for a better drawing, beside the time limit.
"""
GOALS = """        let goals = branches.drawn(points.as_deref()).into_iter().map(|found| {
"""
GOALS_LOGGED = """        let drawn = branches.drawn(points.as_deref());
        let curve = CURVE.take();
        let deadline =
            deadline.map(|end| end + Duration::from_secs_f64(curve.extra));
        self.report(&curve, &scene, epoch, held.is_some());
        let goals = drawn.into_iter().map(|found| {
"""
FLIES = """        let flies = self.fly(&mut journey.track, epoch, to, deadline);
"""
FLIES_LOGGED = """        let flying = Instant::now();
        let flies = self.fly(&mut journey.track, epoch, to, deadline);
        eprintln!(
            "FLY repo={} start={} seconds={:.6} flies={flies}",
            REPO.load(std::sync::atomic::Ordering::Relaxed),
            epoch.start,
            flying.elapsed().as_secs_f64()
        );
"""
PLANNER = """impl Planner<'_> {
    /// The poses for all of playback."""
REPORT = """pub(super) static REPO: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

impl Planner<'_> {
    /// Sizes in pixels of a view 1,920 wide, as the replays print them.
    fn report(&self, curve: &Curve, scene: &Scene, epoch: Epoch, held: bool) {
        const VIEW: f32 = 13.3;
        const PITCH: f32 = 0.69;
        let shown = |found: &Arrangement| {
            let pose = scene.goal(found.clone(), None, None);
            VIEW * scene.target.glyph(&pose)
        };
        let sizes: Vec<_> = curve.bests.iter().map(shown).collect();
        let tried = curve.tried.iter().map(|(found, seconds)| {
            let size = found.as_ref().map_or(0.0, shown);
            format!("[{:.2},{size:.3}]", seconds * 1000.0)
        });
        let tried: Vec<_> = tried.collect();
        let tile = scene.target.tile.pixels();
        let files: usize = scene.counts.iter().sum();
        let pad = scene.target.pad;
        let sized = |half: Vec2| VIEW * scene.target.fit((-half, half));
        // Files packed without gaps into a box of the tile's own shape.
        let area = files.to_f32().unwrap() * 4.0 * pad.x * pad.y;
        let tall = (area / scene.aspect()).sqrt() / 2.0;
        let bound = sized(Vec2::new(tall * scene.aspect(), tall));
        // The best grid of all files at their usual spacing, with no directories.
        let grid = (1..=files.max(1)).map(|columns| {
            let half = |n: usize| (n.to_f32().unwrap() - 1.0) / 2.0 * PITCH;
            let rows = files.max(1).div_ceil(columns);
            sized(Vec2::new(half(columns), half(rows)) + pad)
        });
        let grid = grid.fold(0.0, f32::max);
        let px = curve.batches.iter().map(|&(best, _)| sizes[best]);
        let px: Vec<_> = px.map(|size| format!("{size:.3}")).collect();
        let ms = curve.batches.iter().map(|&(_, seconds)| seconds * 1000.0);
        let ms: Vec<_> = ms.map(|ms| format!("{ms:.1}")).collect();
        eprintln!(
            "CURVE {{\\"repo\\":{},\\"start\\":{},\\"stop\\":{},\\"dirs\\":{},\\"files\\":{files},\\
             \\"held\\":{held},\\"today\\":{},\\"bound\\":{bound:.3},\\"grid\\":{grid:.3},\\
             \\"rows\\":{:.3},\\"ms\\":[{}],\\"px\\":[{}],\\
             \\"tile\\":[{:.1},{:.1}],\\"tried\\":[{}]}}",
            REPO.load(std::sync::atomic::Ordering::Relaxed),
            epoch.start,
            epoch.stop,
            scene.counts.len(),
            curve.today,
            sizes[0],
            ms.join(","),
            px.join(","),
            tile.x,
            tile.y,
            tried.join(","),
        );
    }

    /// The poses for all of playback."""
OPENS = """        opens.push(self.exit);
        let mut journey"""
OPENS_LOGGED = """        opens.push(self.exit);
        eprintln!(
            "SPANS repo={} spans={}",
            REPO.load(std::sync::atomic::Ordering::Relaxed),
            opens.len() - 1
        );
        let mut journey"""
JOBS = """    for &Job { repo, planner } in jobs {
"""
JOBS_LOGGED = """    let only = std::env::var("BENCH_ONLY").ok();
    let only: Option<Vec<usize>> =
        only.map(|list| list.split(',').map(|n| n.parse().unwrap()).collect());
    let quick = std::env::var_os("BENCH_QUICK").is_some();
    for &Job { repo, planner } in jobs {
        if only.as_ref().is_some_and(|only| !only.contains(&repo)) {
            continue;
        }
        super::epoch::REPO.store(repo, std::sync::atomic::Ordering::Relaxed);
        let limit = Duration::from_millis(10);
        let planner = Planner {
            limit: if quick { Some(limit) } else { planner.limit },
            ..planner
        };
"""


def main() -> None:
    layout = Path(sys.argv[1]) / "src/layout"
    arrange = layout / "planner/tree/arrange.rs"
    epoch = layout / "packing/refit/epoch.rs"
    schedule = layout / "packing/refit/schedule.rs"
    replace(arrange, STORE.rsplit("\n", 2)[1] + "\n", STORE)
    for old, new in (
        (DRAWN, DRAWN_LOGGED),
        (ONE, ONE_LOGGED),
        (LOOP, LOOP_LOGGED),
        (START, f"                let started = Instant::now();\n{START}"),
        (FOUND, FOUND_LOGGED),
        (END, END_LOGGED),
    ):
        replace(arrange, old, new)
    names = "use arrange::{Arrangement, Branches};"
    replace(
        layout / "planner/tree.rs",
        names,
        names.replace("Branches", "Branches, CURVE").replace("CURVE", "CURVE, Curve"),
    )
    replace(
        layout / "planner.rs",
        "tree::{Arrangement, Branches, ",
        "tree::{Arrangement, Branches, CURVE, Curve, ",
    )
    replace(
        epoch,
        "planner::{Arrangement, Branches, expired}",
        "planner::{Arrangement, Branches, CURVE, Curve, expired}",
    )
    for old, new in (
        (GOALS, GOALS_LOGGED),
        (FLIES, FLIES_LOGGED),
        (PLANNER, REPORT),
        (OPENS, OPENS_LOGGED),
    ):
        replace(epoch, old, new)
    replace(schedule, JOBS, JOBS_LOGGED)
    replace(schedule, REFITS, TIMED)


if __name__ == "__main__":
    main()
