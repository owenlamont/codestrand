use anyhow::{Context, Result, ensure};
use codestrand_tile_planner_tests::{
    MotionOptions, MotionSpeed, RepositoryExit, Service, Services, Timeline, plan_with_options,
};
use serde_json::{Value, from_value, json};
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::PathBuf,
    time::{Duration, Instant},
};

const WINDOW: usize = 10 * 60 * 60;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().context("input path")?;
    let extent = args.next().context("input extent")?;
    let directory = PathBuf::from(args.next().context("output directory")?);
    let proof = args.next().is_some();
    ensure!(std::mem::size_of::<usize>() == 8);
    let mut lines = BufReader::new(File::open(path)?).lines();
    let header: Value = serde_json::from_str(&lines.next().context("header")??)?;
    let full: usize = from_value(header["ticks"].clone())?;
    ensure!(full >= WINDOW);
    let ticks = match extent.to_str() {
        Some("full") => full,
        Some("prefix") => WINDOW,
        _ => anyhow::bail!("expected full or prefix"),
    };
    let mut rows: Vec<Vec<f32>> = Vec::with_capacity(ticks);
    for line in lines {
        let (i, counts): (usize, Vec<f32>) = serde_json::from_str(&line?)?;
        if i >= ticks {
            break;
        }
        if let Some(prior) = rows.last() {
            ensure!(i >= rows.len());
            rows.resize(i, prior.clone());
        }
        ensure!(i == rows.len());
        rows.push(counts);
    }
    rows.resize(ticks, rows.last().context("no counts")?.clone());
    let mut births: Vec<(usize, usize)> = from_value(header["births"].clone())?;
    let exits: Vec<Option<(u64, u64)>> = from_value(header["archives"].clone())?;
    let mut archives: Vec<_> = exits
        .into_iter()
        .map(|interval| interval.map(|(start, end)| RepositoryExit { start, end }))
        .collect();
    let input: Vec<(usize, usize)> = from_value(header["services"].clone())?;
    let mut commits: Vec<_> = input
        .into_iter()
        .map(|(tick, repository)| Service { tick, repository })
        .collect();
    if ticks < full {
        for pair in &mut births {
            if pair.0 >= ticks {
                *pair = (usize::MAX, usize::MAX);
            } else {
                pair.1 = pair.1.min(ticks - 1);
            }
        }
        let cutoff = u64::try_from(ticks)?;
        for exit in &mut archives {
            if let Some(interval) = exit {
                if interval.start >= cutoff {
                    *exit = None;
                } else {
                    interval.end = interval.end.min(cutoff - 1);
                }
            }
        }
        commits.retain(|c| c.tick < ticks);
    }
    let timeline = Timeline {
        live_items: &rows,
        births: &births,
        archives: &archives,
    };
    let services = Services {
        commits: &commits,
        lifetime: from_value(header["lifetime"].clone())?,
        flight: from_value(header["flight"].clone())?,
    };
    let motion = MotionOptions {
        max_reorder_lag: u32::MAX,
        overdue_commits: 1,
        stable_commits: 4,
        speed: MotionSpeed(1.0),
        pause_ticks: 0,
        ..MotionOptions::default()
    };
    ensure!(
        header["motion"]
            == json!({"lag": motion.max_reorder_lag, "overdue": motion.overdue_commits,
        "stable": motion.stable_commits, "speed": motion.speed.0, "pause":motion.pause_ticks,
        "hold":motion.order_hold_ticks}),
        "nondefault motion"
    );
    ensure!(header["look_ahead"] == 600);
    let limit = from_value(header["limit"].clone())?;
    let gap = from_value(header["gap"].clone())?;
    let threads = rayon::current_num_threads();
    ensure!(threads == 4);
    eprintln!(
        "input {ticks} ticks, {} services, {threads} threads, {motion:?}",
        commits.len()
    );
    let start = Instant::now();
    let actual = plan_with_options(
        timeline,
        gap,
        limit,
        Some(Duration::from_secs(5)),
        services,
        motion,
    )?;
    let elapsed = start.elapsed();
    if ticks == full {
        ensure!(actual.growth == from_value::<f32>(header["growth"].clone())?);
    }
    let status = std::fs::read_to_string("/proc/self/status")?;
    let peak_kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|line| line.split_whitespace().next())
        .context("Linux high water mark")?
        .parse()?;
    let plan = actual.plan;
    let cost = plan.search_cost;
    let playback_end = plan.last_tick();
    let pacing = plan.pacing();
    let early = commits
        .iter()
        .enumerate()
        .filter(|(i, c)| pacing.service_tick(*i, c.tick) < WINDOW)
        .count();
    println!(
        "{}",
        json!({"source_ticks":ticks,"repositories":births.len(),"commits":commits.len(),
        "services_10m":early,"source_10m":plan.source_tick(WINDOW-1),
        "plan_ns":u64::try_from(elapsed.as_nanos())?, "last_tick":playback_end,
        "expanded":cost.expanded, "searches":cost.searches, "limit_hits":cost.limit_hits,
        "worst_event_seconds":plan.worst_planning.as_secs_f64(), "growth":actual.growth,
        "retained_bytes":plan.retained_bytes(), "peak_kib":peak_kib, "threads":threads})
    );
    ensure!(cost.limit_hits == 0, "non-deterministic time limit hit");
    plan.write_schedule(&directory.join("schedule.bin"), &commits)?;
    if proof {
        ensure!(playback_end + 1 >= WINDOW);
        plan.write_frames(&directory.join("frames-10m.bin"), 0..WINDOW)?;
    }
    Ok(())
}
