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

thread_local! {
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    static CAPTURED: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
    static EXCHANGES_DISABLED: Cell<bool> = const { Cell::new(false) };
    static FALLBACK_FORCED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    live_files: Vec<Vec<f32>>,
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
        live_files: timeline.live_files.to_vec(),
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

pub(crate) fn without_exchanges<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            EXCHANGES_DISABLED.set(self.0);
        }
    }
    let _restore = Restore(EXCHANGES_DISABLED.replace(true));
    run()
}

pub(crate) fn exchanges_enabled() -> bool {
    !EXCHANGES_DISABLED.get()
}

pub(crate) fn with_fallback<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FALLBACK_FORCED.set(self.0);
        }
    }
    let _restore = Restore(FALLBACK_FORCED.replace(true));
    run()
}

pub(crate) fn fallback_forced() -> bool {
    FALLBACK_FORCED.get()
        || std::env::var_os("CODESTRAND_FORCE_TILE_FALLBACK").is_some()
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
            live_files: &saved.live_files,
            births: &saved.births,
            archives: &saved.archives,
        },
        saved.gutter,
    )?;
    let elapsed = planning.elapsed();
    if let Some(path) = std::env::var_os("CODESTRAND_GEOMETRY_TRACE") {
        let mut writer = BufWriter::new(File::create(path)?);
        writeln!(writer, "growth={:?}", planned.growth)?;
        for tick in 0..saved.live_files.len() {
            writeln!(
                writer,
                "{tick}: {:?} {:?}",
                planned.plan.sample(tick, &[]),
                planned.plan.trails(tick)
            )?;
        }
        writer.flush()?;
    }
    super::layout::packing::reflow::lifecycle::checks::audited(
        &planned.plan,
        super::Space::new(saved.gutter, planned.growth)
            .field(super::model::framing::MARGIN),
        saved.gutter,
        &saved.live_files,
    )?;
    let timing = super::layout::packing::reflow::lifecycle::checks::history_timing(
        &planned.plan,
        Timeline {
            live_files: &saved.live_files,
            births: &saved.births,
            archives: &saved.archives,
        },
    )
    .is_err();
    eprintln!("fallback={:?} timing_degraded={timing}", planned.fallback);
    eprintln!(
        "count replay load={loaded:?} planning={elapsed:?} total={:?}",
        started.elapsed()
    );
    Ok(())
}
