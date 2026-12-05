use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::Path,
    time::Instant,
};

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};

use super::{Error, RepositoryExit, Timeline};

pub(crate) fn nearest_two_tile_share(size: glam::DVec2, gap: f64, desired: f64) -> f64 {
    let error = |share: f64| {
        (share / desired - 1.0)
            .abs()
            .max(((1.0 - share) / (1.0 - desired) - 1.0).abs())
    };
    [0, 1]
        .into_iter()
        .flat_map(|axis| {
            (1_u32..100_000).filter_map(move |step| {
                let mut first = size - glam::DVec2::splat(gap);
                let mut second = first;
                let cut = size[axis] * f64::from(step) / 100_000.0;
                first[axis] = cut - gap;
                second[axis] = size[axis] - cut - gap;
                if [first, second].iter().any(|side| {
                    side.min_element() < 16.0
                        || !(0.5..=5.0).contains(&(side.x / side.y))
                }) {
                    return None;
                }
                let area = first.element_product();
                let other = second.element_product();
                (area >= other).then_some(area / (area + other))
            })
        })
        .min_by(|a, b| error(*a).total_cmp(&error(*b)))
        .expect("two-tile oracle has a legal split")
}

thread_local! {
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    static CAPTURED: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    live_items: Vec<Vec<f32>>,
    births: Vec<(usize, usize)>,
    archives: Vec<Option<RepositoryExit>>,
    gutter: f32,
}

pub(crate) fn capturing() -> bool {
    CAPTURING.get()
}

pub(crate) fn record(timeline: Timeline<'_>, gutter: f32) -> bool {
    let output = std::env::var_os("CODESTRAND_COUNT_CAPTURE");
    if !capturing() && output.is_none() {
        return false;
    }
    let snapshot = Snapshot {
        live_items: timeline.live_items.to_vec(),
        births: timeline.births.to_vec(),
        archives: timeline.archives.to_vec(),
        gutter,
    };
    if let Some(output) = output {
        save(&snapshot, Path::new(&output)).expect("write captured count timeline");
    } else {
        CAPTURED.set(Some(snapshot));
    }
    true
}

pub(crate) fn capture(
    specification: &Path,
    run: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            CAPTURING.set(false);
            CAPTURED.set(None);
        }
    }
    ensure!(!capturing(), "nested count capture");
    let spec: serde_json::Value =
        serde_json::from_reader(BufReader::new(File::open(specification)?))?;
    let output = Path::new(
        spec["output"]
            .as_str()
            .context("capture output directory")?,
    );
    let _restore = Restore;
    CAPTURING.set(true);
    let result = run();
    match result {
        Err(error)
            if matches!(error.downcast_ref::<Error>(), Some(Error::Captured)) => {}
        other => {
            other?;
            anyhow::bail!("no count timeline captured");
        }
    }
    let saved = CAPTURED.take().context("captured count timeline")?;
    save(&saved, output)
}

fn save(snapshot: &Snapshot, output: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(output)?;
    let mut writer = BufWriter::new(File::create(output.join("counts.json"))?);
    serde_json::to_writer(&mut writer, snapshot)?;
    writer.flush()?;
    Ok(())
}

pub(crate) fn replay(directory: &Path, _verify: bool) -> anyhow::Result<()> {
    let started = Instant::now();
    let path = directory.join("counts.json");
    ensure!(
        path.is_file(),
        "count-only replay needs counts.json; legacy geometry snapshots must be converted explicitly"
    );
    let saved: Snapshot = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let loaded = started.elapsed();
    let planning = Instant::now();
    let planned = super::plan(
        Timeline {
            live_items: &saved.live_items,
            births: &saved.births,
            archives: &saved.archives,
        },
        saved.gutter,
        2 * 1024 * 1024 * 1024,
        None,
    )?;
    let elapsed = planning.elapsed();
    if let Some(path) = std::env::var_os("CODESTRAND_GEOMETRY_TRACE") {
        let mut writer = BufWriter::new(File::create(path)?);
        writeln!(writer, "growth={:?}", planned.growth)?;
        for tick in 0..=planned.plan.last_tick() {
            writeln!(
                writer,
                "{tick}: {:?} {:?}",
                planned.plan.sample(tick),
                planned.plan.trails(tick)
            )?;
        }
        writer.flush()?;
    }
    super::layout::packing::reflow::motion_checks::audited(
        &planned.plan,
        planned.plan.field(),
        saved.gutter,
        &saved.live_items,
    )?;
    let timing = super::layout::packing::reflow::motion_checks::history_timing(
        &planned.plan,
        Timeline {
            live_items: &saved.live_items,
            births: &saved.births,
            archives: &saved.archives,
        },
    )
    .is_err();
    eprintln!("timing_degraded={timing}");
    eprintln!(
        "count replay load={loaded:?} planning={elapsed:?} total={:?}",
        started.elapsed()
    );
    Ok(())
}
