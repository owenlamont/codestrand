"""Times drawings and moves, and lets them go unshared.

`shared_patch.py CHECKOUT`, after `patch.py time CHECKOUT` where that is wanted too.
"""

import sys
from pathlib import Path

from patch import REFITS, TIMED, replace

STARTS = """        let starts = (PART * attention / cost).to_usize();
"""
STARTS_FREE = f"""{STARTS}        if std::env::var_os("BENCH_UNSHARED").is_some() {{
            return self;
        }}
"""
DRAWN = """        let drawn = branches.drawn(points.as_deref());
"""
DRAWN_TIMED = """        let drawing = Instant::now();
        let drawn = branches.drawn(points.as_deref());
        let drawing = drawing.elapsed().as_secs_f64();
"""
BEST = """        let best = goals.iter().map(|goal| goal.0).fold(0.0, f32::max);
"""
BEST_LOGGED = f"""{BEST}        eprintln!(
            "DRAW {{}} {{}} {{}} {{}} {{}} {{:.4}} {{drawing:.6}} {{:.4}}",
            REPO.load(std::sync::atomic::Ordering::Relaxed),
            epoch.start,
            epoch.stop,
            scene.counts.len(),
            scene.counts.iter().sum::<usize>(),
            self.field.attention(self.tiles, epoch.start..epoch.stop),
            best * 13.3,
        );
"""
FLIES = """        scene.seat(&mut to, &held, deadline);
        let before = Some(journey.track.mark());
        let flies = self.fly(&mut journey.track, epoch, to, deadline, cut);
"""
FLIES_TIMED = """        let chosen = scene.target.glyph(&to) * 13.3;
        let seating = Instant::now();
        scene.seat(&mut to, &held, deadline);
        let before = Some(journey.track.mark());
        let seating = seating.elapsed().as_secs_f64();
        let flying = Instant::now();
        let flies = self.fly(&mut journey.track, epoch, to, deadline, cut);
        eprintln!(
            "MOVE {} {} {} {seating:.6} {:.6} {chosen:.4} {flies}",
            REPO.load(std::sync::atomic::Ordering::Relaxed),
            epoch.start,
            epoch.stop,
            flying.elapsed().as_secs_f64(),
        );
"""
PLANNER = """impl Planner<'_> {
    /// The poses for all of playback."""
REPO = f"""pub(super) static REPO: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

{PLANNER}"""
JOBS = """    for &Job { repo, planner } in jobs {
"""
JOBS_LOGGED = f"""{JOBS}        super::epoch::REPO.store(repo, std::sync::atomic::Ordering::Relaxed);
"""


def main() -> None:
    layout = Path(sys.argv[1]) / "src/layout"
    epoch = layout / "packing/refit/epoch.rs"
    schedule = layout / "packing/refit/schedule.rs"
    replace(layout / "planner/tree/arrange.rs", STARTS, STARTS_FREE)
    for old, new in (
        (DRAWN, DRAWN_TIMED),
        (BEST, BEST_LOGGED),
        (FLIES, FLIES_TIMED),
        (PLANNER, REPO),
    ):
        replace(epoch, old, new)
    replace(schedule, JOBS, JOBS_LOGGED)
    if TIMED not in schedule.read_text(encoding="utf-8"):
        replace(schedule, REFITS, TIMED)


if __name__ == "__main__":
    main()
